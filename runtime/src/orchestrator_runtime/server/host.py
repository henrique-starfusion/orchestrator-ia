"""Hospedeiro multi-workspace do Engine, sem logica de negocio de tasks."""

from __future__ import annotations

import asyncio
import hashlib
import hmac
import json
import os
import secrets
import subprocess
import threading
import time
from collections import deque
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

from orchestrator_runtime.events import workspace_id_from_path
from orchestrator_runtime.protocol import Workspace
from orchestrator_runtime.tasks.service import TaskService, build_service


class WorkspaceAuthenticationError(PermissionError):
    """Token ausente ou fora do workspace ao qual foi emitido."""

    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


class WorkspaceOperationError(RuntimeError):
    """Falha confinada a uma instancia de TaskService."""

    def __init__(self, workspace_id: str, cause: Exception) -> None:
        super().__init__(f"workspace {workspace_id}: {cause}")
        self.workspace_id = workspace_id
        self.cause = cause


@dataclass(frozen=True)
class WorkspaceRegistration:
    workspace: Workspace
    token_path: Path
    control_token_path: Path | None = None


@dataclass
class WorkspaceRuntime:
    workspace: Workspace
    path: Path
    service: TaskService
    token_digest: str
    token_path: Path
    last_error: str | None = None


ServiceFactory = Callable[..., TaskService]


def _digest(token: str) -> str:
    return hashlib.sha256(token.encode("utf-8")).hexdigest()


def _default_service_factory(
    path: Path,
    *,
    background_submit: Callable[[str, str], None] | None = None,
) -> TaskService:
    return build_service(
        path,
        verbose=False,
        background_submit=background_submit,
    )


class EngineHost:
    """Registro, autenticacao, cotas e ciclo de vida do processo Engine."""

    TOKEN_FILE = "engine-server.json"
    CONTROL_FILE = "engine-server-control.json"

    def __init__(
        self,
        *,
        global_max_parallel_tasks: int,
        idle_timeout_seconds: float,
        service_factory: ServiceFactory | None = None,
    ) -> None:
        self.global_max_parallel_tasks = max(1, int(global_max_parallel_tasks))
        self.idle_timeout_seconds = float(idle_timeout_seconds)
        self._service_factory = service_factory or _default_service_factory
        self._runtimes: dict[str, WorkspaceRuntime] = {}
        self._endpoint: str | None = None
        self._control_digest: str | None = None
        self._control_path: Path | None = None
        self._condition = threading.Condition(threading.RLock())
        self._queues: dict[str, deque[tuple[str, str]]] = {}
        self._round_robin: deque[str] = deque()
        self._pending: set[tuple[str, str]] = set()
        self._running: set[tuple[str, str]] = set()
        self._running_by_workspace: dict[str, int] = {}
        self._running_global = 0
        self._last_activity = time.monotonic()
        self._stopping = False
        self._shutdown_requested = False
        self._dispatcher = threading.Thread(
            target=self._dispatch_loop,
            daemon=True,
            name="orchestrator-engine-dispatcher",
        )
        self._dispatcher.start()

    @property
    def dispatcher_alive(self) -> bool:
        return self._dispatcher.is_alive()

    @property
    def shutdown_requested(self) -> bool:
        with self._condition:
            return self._shutdown_requested

    def register_workspace(self, path: str | Path) -> WorkspaceRegistration:
        root = Path(path).resolve()
        if not root.is_dir():
            raise ValueError(f"workspace inexistente: {root}")
        orchestrator_root = root / ".orchestrator"
        if not orchestrator_root.is_dir():
            raise ValueError(f".orchestrator/ ausente em {root}")
        (orchestrator_root / "runtime").mkdir(parents=True, exist_ok=True)
        (orchestrator_root / "data").mkdir(parents=True, exist_ok=True)
        workspace_id = workspace_id_from_path(root)

        with self._condition:
            current = self._runtimes.get(workspace_id)
            if current is not None:
                self._touch_locked()
                return WorkspaceRegistration(
                    workspace=current.workspace,
                    token_path=current.token_path,
                    control_token_path=self._control_path,
                )

        token = secrets.token_urlsafe(32)

        def background_submit(task_id: str, name: str = "background") -> None:
            self.schedule(workspace_id, task_id, name=name)

        service = self._service_factory(
            root,
            background_submit=background_submit,
        )
        setter = getattr(service, "set_background_submit", None)
        if callable(setter):
            setter(background_submit)
        workspace = Workspace(
            id=workspace_id,
            path=str(root),
            name=root.name,
        )
        token_path = orchestrator_root / "runtime" / self.TOKEN_FILE
        runtime = WorkspaceRuntime(
            workspace=workspace,
            path=root,
            service=service,
            token_digest=_digest(token),
            token_path=token_path,
        )

        with self._condition:
            if workspace_id in self._runtimes:
                return self.register_workspace(root)
            self._runtimes[workspace_id] = runtime
            self._queues[workspace_id] = deque()
            self._running_by_workspace[workspace_id] = 0
            self._write_token_file(runtime, token)
            control_path: Path | None = None
            if self._control_digest is None:
                control_token = secrets.token_urlsafe(32)
                self._control_digest = _digest(control_token)
                control_path = orchestrator_root / "runtime" / self.CONTROL_FILE
                self._control_path = control_path
                self._write_private_json(
                    control_path,
                    {
                        "token": control_token,
                        "scope": "daemon-control",
                        "pid": os.getpid(),
                        "endpoint": self._endpoint,
                    },
                )
            self._touch_locked()
            return WorkspaceRegistration(
                workspace=workspace,
                token_path=token_path,
                control_token_path=control_path,
            )

    def runtime(self, workspace_id: str) -> WorkspaceRuntime:
        with self._condition:
            runtime = self._runtimes.get(workspace_id)
        if runtime is None:
            raise KeyError(f"workspace nao registrado: {workspace_id}")
        return runtime

    def authenticate(self, workspace_id: str, token: str | None) -> WorkspaceRuntime:
        try:
            runtime = self.runtime(workspace_id)
        except KeyError as exc:
            raise WorkspaceAuthenticationError("workspace_not_registered") from exc
        if not token:
            raise WorkspaceAuthenticationError("workspace_token_required")
        if not hmac.compare_digest(runtime.token_digest, _digest(token)):
            raise WorkspaceAuthenticationError("workspace_token_scope_mismatch")
        self.touch()
        return runtime

    def authenticate_control(self, token: str | None) -> None:
        if not token or self._control_digest is None:
            raise WorkspaceAuthenticationError("control_token_required")
        if not hmac.compare_digest(self._control_digest, _digest(token)):
            raise WorkspaceAuthenticationError("control_token_mismatch")
        self.touch()

    def invoke(self, workspace_id: str, operation: Callable[[TaskService], Any]) -> Any:
        runtime = self.runtime(workspace_id)
        self.touch()
        try:
            return operation(runtime.service)
        except Exception as exc:  # noqa: BLE001 - fronteira de isolamento do host
            runtime.last_error = f"{type(exc).__name__}: {exc}"
            raise WorkspaceOperationError(workspace_id, exc) from exc

    def schedule(self, workspace_id: str, task_id: str, *, name: str = "request") -> bool:
        self.runtime(workspace_id)
        key = (workspace_id, str(task_id))
        with self._condition:
            if self._stopping:
                raise RuntimeError("engine host encerrando")
            if key in self._pending or key in self._running:
                return False
            queue = self._queues[workspace_id]
            queue.append((str(task_id), name))
            self._pending.add(key)
            if workspace_id not in self._round_robin:
                self._round_robin.append(workspace_id)
            self._touch_locked()
            self._condition.notify_all()
            return True

    def _dispatch_loop(self) -> None:
        while True:
            with self._condition:
                job = self._next_job_locked()
                while job is None and not self._stopping:
                    self._condition.wait(timeout=0.5)
                    job = self._next_job_locked()
                if self._stopping:
                    return
                workspace_id, task_id, name = job
            threading.Thread(
                target=self._run_job,
                args=(workspace_id, task_id, name),
                daemon=True,
                name=f"orch-engine-{name}-{task_id[:8]}",
            ).start()

    def _next_job_locked(self) -> tuple[str, str, str] | None:
        if self._running_global >= self.global_max_parallel_tasks:
            return None
        checked = len(self._round_robin)
        while checked:
            checked -= 1
            workspace_id = self._round_robin.popleft()
            queue = self._queues.get(workspace_id)
            if not queue:
                continue
            runtime = self._runtimes[workspace_id]
            workspace_limit = max(
                1,
                int(runtime.service.config.limits.max_parallel_tasks or 1),
            )
            if self._running_by_workspace[workspace_id] >= workspace_limit:
                self._round_robin.append(workspace_id)
                continue
            task_id, name = queue.popleft()
            if queue:
                self._round_robin.append(workspace_id)
            key = (workspace_id, task_id)
            self._pending.discard(key)
            self._running.add(key)
            self._running_global += 1
            self._running_by_workspace[workspace_id] += 1
            return workspace_id, task_id, name
        return None

    def _run_job(self, workspace_id: str, task_id: str, _name: str) -> None:
        runtime = self.runtime(workspace_id)
        try:
            asyncio.run(runtime.service.run_task(task_id))
        except Exception as exc:  # noqa: BLE001 - crash fica no workspace
            runtime.last_error = f"{type(exc).__name__}: {exc}"
        finally:
            key = (workspace_id, task_id)
            with self._condition:
                self._running.discard(key)
                self._running_global -= 1
                self._running_by_workspace[workspace_id] -= 1
                self._touch_locked()
                self._condition.notify_all()

    def wait_for_idle(self, timeout_seconds: float) -> bool:
        deadline = time.monotonic() + max(0.0, float(timeout_seconds))
        with self._condition:
            while self._running_global or self._pending:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return False
                self._condition.wait(timeout=remaining)
            return True

    def activity_snapshot(self) -> dict[str, Any]:
        with self._condition:
            return {
                "global_limit": self.global_max_parallel_tasks,
                "running_global": self._running_global,
                "running_by_workspace": dict(self._running_by_workspace),
                "pending": len(self._pending),
                "workspaces": len(self._runtimes),
            }

    def touch(self) -> None:
        with self._condition:
            self._touch_locked()

    def _touch_locked(self) -> None:
        self._last_activity = time.monotonic()

    def idle_shutdown_due(self) -> bool:
        with self._condition:
            if self.idle_timeout_seconds < 0:
                return False
            if self._running_global or self._pending:
                return False
            return time.monotonic() - self._last_activity >= self.idle_timeout_seconds

    def request_shutdown(self) -> bool:
        with self._condition:
            if self._running_global or self._pending:
                return False
            self._shutdown_requested = True
            self._condition.notify_all()
            return True

    def publish_endpoint(self, endpoint: str) -> None:
        self._endpoint = endpoint
        with self._condition:
            runtimes = list(self._runtimes.values())
            control_path = self._control_path
        for runtime in runtimes:
            data = json.loads(runtime.token_path.read_text(encoding="utf-8"))
            data["endpoint"] = endpoint
            self._write_private_json(runtime.token_path, data)
        if control_path and control_path.is_file():
            data = json.loads(control_path.read_text(encoding="utf-8"))
            data["endpoint"] = endpoint
            self._write_private_json(control_path, data)

    def _write_token_file(self, runtime: WorkspaceRuntime, token: str) -> None:
        self._write_private_json(
            runtime.token_path,
            {
                "token": token,
                "scope": "workspace",
                "workspace_id": runtime.workspace.id,
                "workspace_path": runtime.workspace.path,
                "pid": os.getpid(),
                "endpoint": self._endpoint,
            },
        )

    def _write_private_json(self, path: Path, payload: dict[str, Any]) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        try:
            os.chmod(path, 0o600)
            if os.name == "nt":
                account = subprocess.run(
                    ["whoami"],
                    check=True,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                ).stdout.strip()
                if not account:
                    raise RuntimeError("whoami nao retornou a conta atual")
                subprocess.run(
                    [
                        "icacls",
                        str(path),
                        "/inheritance:r",
                        "/grant:r",
                        f"{account}:(F)",
                    ],
                    check=True,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                )
        except Exception:
            path.unlink(missing_ok=True)
            raise

    def token_file_acl(self, path: Path) -> dict[str, Any]:
        if os.name != "nt":
            mode = path.stat().st_mode & 0o777
            return {
                "restricted": mode & 0o077 == 0,
                "inherited_entries": [],
                "mode": oct(mode),
            }
        result = subprocess.run(
            ["icacls", str(path)],
            check=True,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        inherited = [line.strip() for line in result.stdout.splitlines() if "(I)" in line]
        return {
            "restricted": not inherited,
            "inherited_entries": inherited,
            "raw": result.stdout,
        }

    def token_file_is_restricted(self, path: Path) -> bool:
        return bool(self.token_file_acl(path)["restricted"])

    def close(self, *, force: bool = False) -> None:
        with self._condition:
            busy = bool(self._running_global or self._pending)
            if busy and not force:
                raise RuntimeError("engine possui trabalho ativo")
            self._stopping = True
            token_paths = [runtime.token_path for runtime in self._runtimes.values()]
            control_path = self._control_path
            self._condition.notify_all()
        self._dispatcher.join(timeout=2)
        for path in token_paths:
            path.unlink(missing_ok=True)
        if control_path:
            control_path.unlink(missing_ok=True)
