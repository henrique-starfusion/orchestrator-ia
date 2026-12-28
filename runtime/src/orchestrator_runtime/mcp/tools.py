"""Tools MCP — fachada fina sobre TaskService (sem duplicar workflow)."""

from __future__ import annotations

import asyncio
import concurrent.futures
import logging
import os
import sys
from pathlib import Path
from typing import Any, Coroutine, TypeVar

from orchestrator_runtime.agents.base import AgentRequest
from orchestrator_runtime.agents.process import is_child_agent, redact
from orchestrator_runtime.config import load_config, resolve_default_workspace
from orchestrator_runtime.mcp.errors import McpError, McpSecurityError
from orchestrator_runtime.mcp.schemas import (
    AnalyzeInput,
    CancelInput,
    DelegateInput,
    EventsInput,
    MemorySearchInput,
    MessageInput,
    ResumeInput,
    RunInput,
    TaskIdInput,
)
from orchestrator_runtime.protocol import Handshake
from orchestrator_runtime.tasks.models import TaskRecord
from orchestrator_runtime.tasks.service import TaskService, build_service
from orchestrator_runtime.tasks.state_machine import TaskState, can_resume


BLOCKED_ROLES_FOR_CURSOR = {"planner", "executor", "tester", "validator", "corrector"}
WRITE_ROLES = {"executor", "corrector", "tester"}
MAX_PROMPT_CHARS = 100_000
_LOG = logging.getLogger("orchestrator_runtime.mcp")
T = TypeVar("T")


def _run_coro(coro: Coroutine[Any, Any, T]) -> T:
    """Executa coroutine sem quebrar se já houver event loop (MCP async)."""
    try:
        asyncio.get_running_loop()
    except RuntimeError:
        return asyncio.run(coro)
    with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
        return pool.submit(asyncio.run, coro).result()


def _bg_log(context: str, exc: BaseException) -> None:
    msg = f"[orchestrator-mcp] {context}: {exc}"
    _LOG.exception(msg)
    print(msg, file=sys.stderr)


class OrchestratorMcpTools:
    """Camada de transporte MCP → TaskService."""

    def __init__(
        self,
        *,
        default_workspace: Path | None = None,
        fake_agents: bool | None = None,
        verbose: bool = False,
        mcp_wait_timeout_s: int = 120,
    ) -> None:
        self.default_workspace = resolve_default_workspace(default_workspace)
        allow_fake = bool(os.environ.get("PYTEST_CURRENT_TEST")) or os.environ.get(
            "ORCHESTRATOR_ALLOW_FAKE_AGENTS", ""
        ).lower() in {"1", "true", "yes"}
        env_fake = os.environ.get("ORCHESTRATOR_FAKE_AGENTS", "").lower() in {
            "1",
            "true",
            "yes",
        }
        if fake_agents is None:
            self.fake_agents = env_fake and allow_fake
        else:
            # Construtor explícito (testes) sempre honrado; env só com allow
            self.fake_agents = bool(fake_agents)
        self.verbose = verbose
        self.mcp_wait_timeout_s = mcp_wait_timeout_s
        self._services: dict[str, TaskService] = {}

    def _resolve_workspace(self, workspace: str | None) -> Path:
        raw = Path(workspace) if workspace else self.default_workspace
        if not raw.is_absolute():
            raw = (self.default_workspace / raw).resolve()
        else:
            raw = raw.resolve()
        if not raw.is_dir():
            raise McpSecurityError(f"workspace inexistente: {raw}")
        in_allowlist = False
        try:
            raw.relative_to(self.default_workspace)
            in_allowlist = True
        except ValueError:
            in_allowlist = False
        if not in_allowlist:
            raise McpSecurityError(
                f"workspace fora da allowlist: {raw} (cwd={self.default_workspace})"
            )
        if not (raw / ".orchestrator").is_dir():
            raise McpSecurityError(
                f".orchestrator/ ausente em {raw}; rode orchestrator install"
            )
        return raw

    def _service(self, workspace: str | None = None) -> TaskService:
        root = self._resolve_workspace(workspace)
        key = str(root)
        if key not in self._services:
            self._services[key] = build_service(
                root, fake_agents=self.fake_agents, verbose=self.verbose
            )
        return self._services[key]

    def _selected_agents_for_task(
        self, service: TaskService, task: TaskRecord
    ) -> dict[str, str]:
        """Mapa role→agent a partir do plano ou overrides/MVP."""
        plan = task.plan or {}
        roles = plan.get("roles") or {}
        if roles.get("planner") and roles.get("executor") and roles.get("validator"):
            return {
                "planner": str(roles["planner"]),
                "executor": str(roles["executor"]),
                "validator": str(roles["validator"]),
            }
        steps = plan.get("steps") or []
        from_steps = {
            str(s.get("role")): str(s.get("agent"))
            for s in steps
            if s.get("role") in {"planner", "executor", "validator"} and s.get("agent")
        }
        if len(from_steps) >= 3:
            return from_steps
        c = task.constraints
        planner = c.planner or (service.registry.prefer_mvp_order("planner") or ["claude"])[0]
        executor = c.executor or (service.registry.prefer_mvp_order("executor") or ["codex"])[0]
        validator = c.validator or (
            service.registry.prefer_mvp_order("validator") or ["claude"]
        )[0]
        if validator == executor:
            for alt in service.registry.prefer_mvp_order("validator"):
                if alt != executor:
                    validator = alt
                    break
        return {"planner": planner, "executor": executor, "validator": validator}

    def _selected_models_for_task(
        self, service: TaskService, task: TaskRecord, agents: dict[str, str]
    ) -> dict[str, str | None]:
        task_type = task.task_type or "implementation"
        if isinstance(task.analysis, dict) and task.analysis.get("task_type"):
            task_type = str(task.analysis["task_type"])
        out: dict[str, str | None] = {}
        for role, agent in agents.items():
            model, _flag = service.router.resolve_model(agent, task_type, role=role)
            out[role] = model
        return out

    @staticmethod
    def _model_from_events(
        events: list[dict[str, Any]],
        *,
        agent: str | None,
        role: str | None,
    ) -> str | None:
        """Último model em agent_started/completed para agent/role."""
        for e in reversed(events):
            et = str(e.get("type") or "").lower()
            if et not in {"agent_started", "agent_completed"}:
                continue
            if agent and e.get("agent") and e.get("agent") != agent:
                continue
            if role and e.get("role"):
                erole = e.get("role")
                if role == "executor" and erole in {"executor", "corrector"}:
                    pass
                elif erole != role:
                    continue
            data = e.get("data") or {}
            model = data.get("model")
            if model:
                return str(model)
        return None

    @staticmethod
    def _active_role_for_status(status_value: str) -> str | None:
        mapping = {
            "PLANNING": "planner",
            "SELECTING_AGENTS": "planner",
            "EXECUTING": "executor",
            "CORRECTING": "executor",
            "VALIDATING": "validator",
            "TESTING": "tester",
        }
        return mapping.get(status_value)

    def handshake(self) -> dict[str, Any]:
        """Versioned application handshake shared by every transport."""
        from orchestrator_runtime import __version__ as runtime_version
        from orchestrator_runtime.diagnostics import code_fingerprint

        fp = code_fingerprint()
        return Handshake(
            runtime_version=runtime_version,
            code_fingerprint=fp["sha256_16"],
            capabilities=["events", "mcp", "messages", "runs", "sessions", "tasks"],
        ).model_dump(mode="json")

    def health(self) -> dict[str, Any]:
        handshake = self.handshake()
        warnings: list[str] = []
        try:
            service = self._service()
        except Exception as exc:  # noqa: BLE001
            return {
                "status": "unavailable",
                "handshake": handshake,
                "runtime": {"error": str(exc)},
                "manager_model": {},
                "agents": [],
                "warnings": [str(exc)],
            }
        agents = []
        for st in service.registry.list_statuses():
            agents.append(st.model_dump())
            if st.id != "cursor" and not st.available:
                warnings.append(f"agent unavailable: {st.id}")
        mgr = service.config.manager
        db_ok = service.config.db_path.parent.is_dir()
        status = "healthy"
        if not db_ok:
            status = "degraded"
            warnings.append("data dir missing")
        if not any(a.get("available") for a in agents if a.get("id") != "cursor"):
            status = "degraded"
            warnings.append("no CLI workers available")
        from orchestrator_runtime import __version__ as runtime_version
        from orchestrator_runtime.diagnostics import code_fingerprint

        fp = code_fingerprint()
        if fp.get("modules_stale"):
            status = "degraded" if status == "healthy" else status
            warnings.append(
                "runtime modules stale vs disk; reload MCP server / Cursor"
            )
        return {
            "status": status,
            "handshake": handshake,
            "runtime": {
                "version": runtime_version,
                "project_path": str(service.config.project_path),
                "db_path": str(service.config.db_path),
                "db_exists": service.config.db_path.is_file(),
                "code_fingerprint": fp["sha256_16"],
                "disk_fingerprint": fp.get("disk_sha256_16"),
                "modules_stale": bool(fp.get("modules_stale")),
                "features": fp["features"],
                "module_path": fp["module_path"],
            },
            "manager_model": {
                "provider": mgr.provider,
                "enabled": mgr.enabled,
            },
            "agents": agents,
            "warnings": warnings,
            "message": (
                f"healthy={status} version={runtime_version} "
                f"fingerprint={fp['sha256_16']}"
                + (
                    f" disk={fp.get('disk_sha256_16')} STALE"
                    if fp.get("modules_stale")
                    else ""
                )
            ),
        }

    def analyze(self, payload: dict[str, Any]) -> dict[str, Any]:
        data = AnalyzeInput.model_validate(payload)
        if len(data.objective) > MAX_PROMPT_CHARS:
            raise McpSecurityError("objective exceeds max size")
        service = self._service(data.workspace)

        async def _go():
            from orchestrator_runtime.tasks.models import TaskRecord

            analysis = await service.manager.analyze_task(data.objective)
            ephemeral = TaskRecord(
                prompt=data.objective,
                project_path=str(service.config.project_path),
                acceptance_criteria=analysis.acceptance_criteria,
            )
            try:
                plan = await service.manager.select_strategy(ephemeral, analysis)
                return analysis, plan.roles, plan.strategy
            except Exception:  # noqa: BLE001
                return analysis, {}, "execute_review_repair"

        analysis, roles, strategy = _run_coro(_go())
        warnings: list[str] = []
        if isinstance(roles, dict):
            if roles.get("validator") and roles.get("validator") == roles.get("executor"):
                warnings.append("validator_equals_executor")
            elif roles.get("validator") and roles.get("executor"):
                warnings.append("independent_validation_ok")
            if (
                roles.get("validator")
                and roles.get("planner")
                and roles.get("validator") == roles.get("planner")
            ):
                warnings.append("validator_equals_planner")
        return {
            "task_type": analysis.task_type,
            "complexity": analysis.complexity,
            "risk": analysis.risk,
            "languages": analysis.languages,
            "requirements": analysis.requirements,
            "unknowns": [],
            "acceptance_criteria": [c.model_dump(mode="json") for c in analysis.acceptance_criteria],
            "recommended_strategy": strategy,
            "recommended_roles": roles,
            "confidence": 0.75,
            "read_only": True,
            "warnings": warnings,
            "message": (
                f"Análise: type={analysis.task_type} complexity={analysis.complexity}; "
                f"{len(analysis.acceptance_criteria)} ACs; "
                f"roles={roles}"
            ),
        }

    def agents(self) -> dict[str, Any]:
        service = self._service()
        items = []
        for st in service.registry.list_statuses():
            adapter = service.registry.get(st.id)
            caps = adapter.capabilities().model_dump() if adapter else {}
            items.append({**st.model_dump(), "capabilities": caps})
        return {"agents": items}

    def delegate(self, payload: dict[str, Any]) -> dict[str, Any]:
        data = DelegateInput.model_validate(payload)
        if data.agent == "cursor" or data.role in BLOCKED_ROLES_FOR_CURSOR and data.agent == "cursor":
            raise McpSecurityError("cursor nao pode ser worker")
        if data.agent == "cursor":
            raise McpSecurityError("cursor nao pode ser worker")
        if len(data.objective) > MAX_PROMPT_CHARS:
            raise McpSecurityError("objective exceeds max size")
        if is_child_agent():
            raise McpSecurityError("recursao bloqueada (ORCHESTRATOR_CHILD_AGENT)")

        if data.read_only and data.role in WRITE_ROLES:
            raise McpSecurityError(
                f"read_only=true bloqueia role de escrita: {data.role}"
            )

        service = self._service(data.workspace)
        adapter = service.registry.get(data.agent)
        if adapter is None:
            raise McpError(f"agente desconhecido: {data.agent}")
        status = adapter.detect()
        if not status.available or not adapter.capabilities().executable:
            raise McpError(f"agente indisponivel: {data.agent}")
        caps = adapter.capabilities()
        if data.role not in caps.roles and data.role != "corrector":
            raise McpSecurityError(
                f"role {data.role} nao suportado por {data.agent}"
            )

        task = service.create_task(
            f"[delegate:{data.role}] {data.objective}",
            dry_run=False,
            max_iterations=1,
            timeout=data.timeout_seconds,
        )
        model = data.model
        model_flag = None
        if not model:
            model, model_flag = service.router.resolve_model(
                data.agent, "implementation", role=data.role
            )
        request = AgentRequest(
            role=data.role,
            prompt=data.objective,
            model=model,
            model_flag=model_flag,
            cwd=str(service.config.project_path),
            timeout_s=data.timeout_seconds,
        )
        result = _run_coro(adapter.run(request))
        summary = redact((result.stdout or "")[-1200:])
        service.repo.add_agent_run(
            task_id=task.id,
            role=data.role,
            agent=data.agent,
            model=model,
            command_json=__import__("json").dumps(result.command),
            cwd=result.cwd,
            started_at=result.started_at,
            finished_at=result.finished_at,
            exit_code=result.exit_code,
            timed_out=1 if result.timed_out else 0,
            stdout=redact(result.stdout[-8000:]),
            stderr=redact(result.stderr[-4000:]),
            status=result.status,
            changed_files_json=__import__("json").dumps(result.changed_files),
        )
        # Finaliza a task delegada — sem isso ela fica órfã em RECEIVED no DB.
        if result.timed_out:
            final_state, final_reason = TaskState.INCOMPLETE, "delegate timeout"
        elif result.status == "completed":
            final_state, final_reason = TaskState.COMPLETED, "delegate completed"
        else:
            final_state, final_reason = TaskState.FAILED, f"delegate {result.status}"
        service.repo.transition(
            task,
            final_state,
            reason=final_reason,
            agent=data.agent,
            error=(
                redact((result.stderr or "")[:500])
                if final_state != TaskState.COMPLETED
                else None
            ),
        )
        warnings = [
            "exit_code_0_not_quality_proof",
            "delegate_is_single_role_not_full_workflow",
        ]
        if data.read_only:
            warnings.append("read_only_enforced")
        return {
            "run_id": f"{task.id}:{data.role}:{data.agent}",
            "task_id": task.id,
            "status": result.status,
            "agent": data.agent,
            "role": data.role,
            "summary": summary[:500] or f"{data.agent}/{data.role} finished",
            "artifacts": result.changed_files,
            "warnings": warnings,
            "unresolved_issues": [],
            "exit_code": result.exit_code,
            "read_only": data.read_only,
        }

    def run(self, payload: dict[str, Any]) -> dict[str, Any]:
        data = RunInput.model_validate(payload)
        if len(data.objective) > MAX_PROMPT_CHARS:
            raise McpSecurityError("objective exceeds max size")
        for name in (data.planner, data.executor, data.validator):
            if name == "cursor":
                raise McpSecurityError("cursor nao pode ser worker")
        if data.constraints.allow_network:
            raise McpSecurityError(
                "allow_network=true bloqueado pela politica MCP (rede desabilitada)"
            )
        if data.constraints.allow_dependency_install:
            raise McpSecurityError("install de dependencias bloqueado pela politica MCP")

        # Overrides explícitos têm precedência mesmo com routing=automatic
        planner = data.planner
        executor = data.executor
        validator = data.validator

        if data.fake_agents:
            raise McpSecurityError(
                "fake_agents nao permitido via MCP; use CLI --fake-agents em CI "
                "ou ORCHESTRATOR_ALLOW_FAKE_AGENTS=1"
            )

        # 0.4.24 — MCP stale: recusar run (evita hang/modelos errados).
        allow_stale = os.environ.get(
            "ORCHESTRATOR_ALLOW_STALE_MCP", ""
        ).lower() in {"1", "true", "yes"}
        try:
            from orchestrator_runtime.diagnostics import code_fingerprint

            fp = code_fingerprint()
            if fp.get("modules_stale") and not allow_stale:
                return {
                    "task_id": None,
                    "status": "FAILED",
                    "warnings": ["mcp_modules_stale"],
                    "error": (
                        "MCP modules stale: processo carregou runtime antigo "
                        f"(fingerprint={fp.get('sha256_16')}) vs disco "
                        f"({fp.get('disk_sha256_16')}). "
                        "Recarregue o servidor MCP / Cursor e tente de novo. "
                        "Opt-out emergencial: ORCHESTRATOR_ALLOW_STALE_MCP=1."
                    ),
                    "message": (
                        "Orquestrador recusou run — MCP stale. "
                        "Reload Cursor/MCP obrigatório."
                    ),
                    "next_poll_after_seconds": 0,
                }
        except Exception:  # noqa: BLE001
            pass

        service = self._service(data.workspace)
        prev_fake = service.config.fake_agents

        task = service.create_task(
            data.objective,
            profile=data.profile,
            max_iterations=data.constraints.maximum_iterations,
            timeout=data.constraints.maximum_duration_seconds,
            planner=planner,
            executor=executor,
            validator=validator,
        )

        # 0.4.19 — workspace ocupado: enfileira e retorna QUEUED (sem thread).
        busy = service._busy_task_id(task.project_path, exclude_id=task.id)
        if busy and not data.wait:
            queued = service._enqueue_task(task, blocked_by=busy)
            pos = service.status(queued.id).get("queue_position")
            return {
                "task_id": queued.id,
                "status": TaskState.QUEUED.value,
                "queue_position": pos,
                "blocked_by": busy,
                "warnings": [],
                "message": (
                    f"Orquestrador na fila — task={queued.id} | "
                    f"pos={pos} | blocked_by={busy}. "
                    "Aguarda a task ativa terminar; poll orchestrator_status."
                ),
                "status_resource": f"orchestrator://tasks/{queued.id}",
                "events_resource": f"orchestrator://tasks/{queued.id}/events",
                "next_poll_after_seconds": 5,
                "poll_hint": {
                    "status": "orchestrator_status",
                    "events": "orchestrator_events",
                    "result": "orchestrator_result",
                },
            }

        if data.wait:
            try:

                async def _wait():
                    return await asyncio.wait_for(
                        service.run_task(task.id),
                        timeout=min(
                            self.mcp_wait_timeout_s,
                            data.constraints.maximum_duration_seconds,
                        ),
                    )

                done = _run_coro(_wait())
                return {
                    "task_id": done.id,
                    "status": done.status.value,
                    "message": f"Tarefa terminou em {done.status.value}",
                    "status_resource": f"orchestrator://tasks/{done.id}",
                    "events_resource": f"orchestrator://tasks/{done.id}/events",
                    "next_poll_after_seconds": 0,
                    "error": done.error,
                }
            except asyncio.TimeoutError:
                return {
                    "task_id": task.id,
                    "status": "EXECUTING",
                    "message": (
                        "Timeout MCP de espera; continue com orchestrator_status "
                        f"(poll a cada 5s; task_id={task.id})"
                    ),
                    "status_resource": f"orchestrator://tasks/{task.id}",
                    "events_resource": f"orchestrator://tasks/{task.id}/events",
                    "next_poll_after_seconds": 5,
                }
            finally:
                service.config.fake_agents = prev_fake

        # async: start in background thread
        def _bg() -> None:
            try:
                asyncio.run(service.run_task(task.id))
            except Exception as exc:  # noqa: BLE001
                _bg_log(f"run_task {task.id}", exc)
                try:
                    t = service.get(task.id)
                    if t.status not in {
                        TaskState.COMPLETED,
                        TaskState.FAILED,
                        TaskState.CANCELLED,
                        TaskState.INCOMPLETE,
                    }:
                        service.repo.transition(
                            t,
                            TaskState.FAILED,
                            reason="background error",
                            error=str(exc),
                        )
                except Exception as mark_exc:  # noqa: BLE001
                    _bg_log(f"mark_failed {task.id}", mark_exc)

        import threading

        threading.Thread(target=_bg, daemon=True).start()
        selected_agents = self._selected_agents_for_task(service, task)
        selected_models = self._selected_models_for_task(service, task, selected_agents)
        agents_msg = " | ".join(
            f"{role}={selected_agents.get(role)}/{selected_models.get(role) or '?'}"
            for role in ("planner", "executor", "validator")
        )
        stale_msg = ""
        warnings: list[str] = []
        try:
            from orchestrator_runtime.diagnostics import code_fingerprint

            if code_fingerprint().get("modules_stale"):
                warnings.append("mcp_modules_stale")
                stale_msg = (
                    " [AVISO: runtime MCP em memória difere do disco — "
                    "recarregue o servidor MCP/Cursor]"
                )
        except Exception:  # noqa: BLE001
            pass
        return {
            "task_id": task.id,
            "status": "RECEIVED",
            "warnings": warnings,
            "message": (
                f"Orquestrador iniciado — task={task.id} | {agents_msg}. "
                "Poll orchestrator_status; use orchestrator_events para detalhe; "
                "só declare sucesso após orchestrator_result."
                f"{stale_msg}"
            ),
            "selected_agents": selected_agents,
            "selected_models": selected_models,
            "status_resource": f"orchestrator://tasks/{task.id}",
            "events_resource": f"orchestrator://tasks/{task.id}/events",
            "next_poll_after_seconds": 5,
            "poll_hint": {
                "status": "orchestrator_status",
                "events": "orchestrator_events",
                "result": "orchestrator_result",
            },
        }

    def status(self, payload: dict[str, Any]) -> dict[str, Any]:
        data = TaskIdInput.model_validate(payload)
        service = self._service()
        task = service.get(data.task_id)
        events = service.logs(data.task_id)
        progress = [
            {
                "type": e.get("type"),
                "summary": (e.get("data") or {}).get("summary")
                or (e.get("data") or {}).get("to")
                or e.get("type"),
                "role": e.get("role"),
                "agent": e.get("agent"),
                "model": (e.get("data") or {}).get("model"),
            }
            for e in events[-12:]
        ]
        last = events[-1] if events else {}
        last_data = last.get("data") or {}
        selected_agents = self._selected_agents_for_task(service, task)
        selected_models = self._selected_models_for_task(service, task, selected_agents)

        active_role = self._active_role_for_status(task.status.value)
        if active_role == "tester":
            active_agent = "runtime"
            active_model = None
            active_provider = "runtime"
        elif active_role:
            active_agent = selected_agents.get(active_role) or last.get("agent")
            active_provider = active_agent
            active_model = self._model_from_events(
                events, agent=active_agent, role=active_role
            ) or selected_models.get(active_role)
        else:
            active_agent = last.get("agent")
            active_role = last.get("role")
            active_provider = active_agent
            active_model = self._model_from_events(
                events, agent=active_agent, role=active_role
            ) or (last_data.get("model") and str(last_data.get("model")))

        blocking = []
        if isinstance(task.analysis, dict):
            blocking = list(task.analysis.get("blocking_issues") or [])
        if task.error:
            blocking.append({"type": "error", "detail": task.error})

        requires_input = task.status == TaskState.WAITING_FOR_USER
        terminal = task.status.value in {
            "COMPLETED",
            "FAILED",
            "INCOMPLETE",
            "CANCELLED",
        }
        message_parts = [f"Estado: {task.status.value}"]
        if task.iteration:
            message_parts.append(f"iter={task.iteration}")
        if active_provider and active_role:
            part = f"provider={active_provider} role={active_role}"
            if active_model:
                part += f" model={active_model}"
            message_parts.append(part)
        elif last.get("agent"):
            part = f"ultimo={last.get('agent')}/{last.get('role')}"
            if last_data.get("model"):
                part += f" model={last_data.get('model')}"
            message_parts.append(part)
        if last_data.get("summary"):
            message_parts.append(str(last_data.get("summary")))
        if task.error:
            message_parts.append(f"erro={task.error}")
        session_digest = (
            task.analysis.get("session_digest")
            if isinstance(task.analysis, dict)
            else None
        )
        if terminal and session_digest:
            message_parts.append(
                "terminal — retenha só o session_digest + learning_path "
                "(descarte histórico de polls)"
            )
        # 0.4.73 — quem consome esta superfície é um agente decidindo se espera
        # ou cancela. A pergunta "travou?" tem que estar na mensagem, não só num
        # campo que ele pode não ler.
        live = {}
        if not terminal:
            live = (service._live_note(task.id) or {}).get("live") or {}
            if live.get("summary"):
                vivo = {True: "pid vivo", False: "pid MORTO", None: "pid ?"}[
                    live.get("pid_alive")
                ]
                sufixo = f"(sinal há {live.get('signal_age_s')}s, {vivo})"
                # 0.4.74 — quando o último evento JÁ é o sinal de vida, o resumo
                # dele saía duas vezes na `message`. A idade e o estado do pid
                # entram sempre: são a parte que responde "travou?".
                if live["summary"] == last_data.get("summary"):
                    message_parts.append(sufixo)
                else:
                    message_parts.append(f"{live['summary']} {sufixo}")
            message_parts.append("poll orchestrator_status / orchestrator_events")

        queue_position = None
        blocked_by = None
        if task.status == TaskState.QUEUED:
            st = service.status(task.id)
            queue_position = st.get("queue_position")
            blocked_by = st.get("blocked_by")
            message_parts.insert(
                1,
                f"fila pos={queue_position} blocked_by={blocked_by}",
            )

        out = {
            "task_id": task.id,
            "status": task.status.value,
            "current_state": task.status.value,
            "current_iteration": task.iteration,
            "selected_agents": selected_agents,
            "selected_models": selected_models,
            "active_agent": active_agent,
            "active_provider": active_provider,
            "active_role": active_role,
            "active_model": active_model,
            "progress": progress,
            "blocking_issues": blocking,
            "documentation": task.documentation_review or {},
            "started_at": task.created_at,
            "updated_at": task.updated_at,
            "requires_input": requires_input,
            "live": live,
            "error": task.error,
            "queue_position": queue_position,
            "blocked_by": blocked_by,
            "session_digest": session_digest,
            "message": " | ".join(message_parts),
            "next_poll_after_seconds": 0 if terminal else 5,
            "acceptance_criteria": [
                c.model_dump() if hasattr(c, "model_dump") else c
                for c in (task.acceptance_criteria or [])
            ],
        }
        if requires_input:
            out["question"] = (task.analysis or {}).get("user_question") or (
                "Runtime aguarda decisão humana"
            )
            out["options"] = (task.analysis or {}).get("user_options") or []
            out["risk"] = task.risk
        return out

    def events(self, payload: dict[str, Any]) -> dict[str, Any]:
        data = EventsInput.model_validate(payload)
        service = self._service()
        cursor = data.since_sequence
        if cursor is None:
            cursor = data.after_event_id
        cursor = max(0, int(cursor or 0))
        rows = service.repo.list_events_since(
            data.task_id,
            cursor,
            limit=data.limit,
        )
        compact = []
        for event in rows:
            compact.append(
                {
                    "id": event.get("id"),
                    "event_id": event.get("sequence"),
                    "sequence": event.get("sequence"),
                    "workspace_id": event.get("workspace_id"),
                    "session_id": event.get("session_id"),
                    "run_id": event.get("run_id"),
                    "task_id": event.get("task_id"),
                    "agent_run_id": event.get("agent_run_id"),
                    "type": event.get("type"),
                    "role": event.get("role"),
                    "agent": event.get("agent"),
                    "timestamp": event.get("timestamp"),
                    "summary": (event.get("data") or {}).get("summary")
                    or (event.get("data") or {}).get("to")
                    or event.get("type"),
                }
            )
        next_sequence = int(rows[-1]["sequence"]) if rows else cursor
        return {
            "task_id": data.task_id,
            "events": compact,
            "next_sequence": next_sequence,
            "next_event_id": next_sequence,
        }

    def result(self, payload: dict[str, Any]) -> dict[str, Any]:
        data = TaskIdInput.model_validate(payload)
        service = self._service()
        task = service.get(data.task_id)
        arts = service.artifacts(data.task_id)
        analysis = task.analysis if isinstance(task.analysis, dict) else {}
        digest = analysis.get("session_digest")
        learning_saved = bool(digest)
        learning_path = f".orchestrator/memory/learnings/{task.id}.md"
        # bug-095 — agente sem credencial é problema do DONO, não do runtime:
        # nenhum reparo automático resolve. Vai no payload terminal (o que o
        # chat de fato lê) e também em `message`, para cliente que só mostra ela.
        auth_blockers = service.auth_blockers(task.id)
        message = (
            "Tarefa terminal. Retenha apenas session_digest + learning_path; "
            "descarte o histórico verboso de polls/eventos."
        )
        if auth_blockers:
            message = f"{service.auth_action_text(auth_blockers)}\n{message}"
        return {
            "task_id": task.id,
            "status": task.status.value,
            "summary": analysis.get("summary") or task.prompt[:240],
            # 0.4.14 — digest compacto: o cliente IDE deve DESCARTAR o histórico
            # verboso de polls e reter apenas este digest + os paths de memória.
            "session_digest": digest,
            "context_compaction": {
                "keep": ["session_digest", "learning_path"],
                "discard": "verbose poll/events history after terminal",
                "learning_path": learning_path,
            },
            "plan": task.plan,
            "agents": (task.plan or {}).get("roles") or {},
            "changes": [a for a in arts if a.get("kind") == "agent_output"],
            "tests": "see runtime DB test_runs",
            "validation": {"last_score": task.last_score},
            "documentation": task.documentation_review,
            "memory": {
                "episode_saved": task.status.value
                in {"COMPLETED", "INCOMPLETE", "FAILED", "CANCELLED"},
                "learning_saved": learning_saved,
                "learning_path": learning_path if learning_saved else None,
            },
            "remaining_issues": [
                f"{b['agent']} sem credencial"
                + (f" (papel {b['role']})" if b["role"] else "")
                + f": rode `{b['command']}`"
                for b in auth_blockers
            ],
            "agent_auth_required": auth_blockers,
            # 0.4.68 — registro único do que o runtime aceitou degradar.
            "degradations": service.degradations(task.id),
            "action_required": (
                service.auth_action_text(auth_blockers) if auth_blockers else None
            ),
            "error": task.error,
            "message": message,
        }

    def cancel(self, payload: dict[str, Any]) -> dict[str, Any]:
        data = CancelInput.model_validate(payload)
        service = self._service()
        reason = (data.reason or "").strip() or "cancel requested via MCP"
        task = service.cancel(data.task_id, reason=reason)
        return {
            "task_id": task.id,
            "status": task.status.value,
            "reason": reason,
            "error": task.error,
        }

    def resume(self, payload: dict[str, Any]) -> dict[str, Any]:
        data = ResumeInput.model_validate(payload)
        service = self._service()
        task = service.get(data.task_id)
        if data.instruction:
            # stash instruction in analysis
            analysis = dict(task.analysis or {})
            analysis["resume_instruction"] = data.instruction
            task.analysis = analysis
            service.repo.save(task)
        if not can_resume(task.status):
            return {
                "task_id": task.id,
                "status": task.status.value,
                "message": "tarefa terminal; nao pode resume",
            }
        import threading

        def _bg() -> None:
            try:
                asyncio.run(service.resume(data.task_id))
            except Exception as exc:  # noqa: BLE001
                _bg_log(f"resume {data.task_id}", exc)
                try:
                    t = service.get(data.task_id)
                    if t.status not in {
                        TaskState.COMPLETED,
                        TaskState.FAILED,
                        TaskState.CANCELLED,
                        TaskState.INCOMPLETE,
                    }:
                        service.repo.transition(
                            t,
                            TaskState.FAILED,
                            reason="background resume error",
                            error=str(exc),
                        )
                except Exception as mark_exc:  # noqa: BLE001
                    _bg_log(f"mark_failed resume {data.task_id}", mark_exc)

        threading.Thread(target=_bg, daemon=True).start()
        return {
            "task_id": task.id,
            "status": task.status.value,
            "message": (
                "resume iniciado; poll orchestrator_status "
                f"(task_id={task.id})"
            ),
            "next_poll_after_seconds": 5,
            "error": task.error,
        }

    def message(self, payload: dict[str, Any]) -> dict[str, Any]:
        data = MessageInput.model_validate(payload)
        service = self._service()
        task = service.get(data.task_id)
        if task.status != TaskState.WAITING_FOR_USER:
            raise McpError(
                f"tarefa nao esta WAITING_FOR_USER (atual={task.status.value})"
            )
        analysis = dict(task.analysis or {})
        analysis["user_message"] = data.message
        task.analysis = analysis
        service.repo.save(task)
        # Não transiciona aqui: o resume reentra o pipeline via
        # WAITING_FOR_USER -> ANALYZING dentro do _execute_loop.
        import threading

        def _bg() -> None:
            try:
                asyncio.run(service.resume(data.task_id))
            except Exception as exc:  # noqa: BLE001
                _bg_log(f"message/resume {data.task_id}", exc)

        threading.Thread(target=_bg, daemon=True).start()
        return {
            "task_id": task.id,
            "status": "RESUMING",
            "message": (
                "mensagem aceita; workflow retomado — "
                "poll orchestrator_status"
            ),
            "next_poll_after_seconds": 5,
        }

    def memory_search(self, payload: dict[str, Any]) -> dict[str, Any]:
        data = MemorySearchInput.model_validate(payload)
        service = self._service(data.workspace)
        hits = service.repo.search_memories(data.query, limit=data.limit)
        if data.types:
            hits = [h for h in hits if h.get("kind") in data.types]
        # privacy: truncate content
        safe = []
        for h in hits:
            safe.append(
                {
                    "kind": h.get("kind"),
                    "task_id": h.get("task_id"),
                    "content": redact(str(h.get("content", ""))[:400]),
                }
            )
        return {"query": data.query, "results": safe}
