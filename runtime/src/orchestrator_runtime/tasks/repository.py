"""Repositório de tarefas e eventos."""

from __future__ import annotations

import logging
from datetime import datetime, timezone
from typing import Any

from sqlalchemy import func, select
from sqlalchemy.orm import Session

from orchestrator_runtime.errors import SubtaskChainError
from orchestrator_runtime.events import (
    EventType,
    RuntimeEvent,
    workspace_id_from_path,
)
from orchestrator_runtime.memory.database import (
    AgentPerformanceRow,
    AgentProcessRow,
    AgentRunRow,
    ArtifactRow,
    DocumentationUpdateRow,
    MemoryRow,
    MessageRow,
    RoutingDecisionRow,
    RunRow,
    SessionRow,
    StrategyPerformanceRow,
    SubtaskRow,
    TaskEventRow,
    TaskIterationRow,
    TaskRow,
    TestRunRow,
    ValidationIssueRow,
    ValidationRoundRow,
    create_session_factory,
    dumps,
    loads,
)
from orchestrator_runtime.protocol.models import Message, Run, Session as ProtocolSession
from orchestrator_runtime.tasks.models import (
    AcceptanceCriterion,
    TaskConstraints,
    TaskRecord,
)
from orchestrator_runtime.tasks.state_machine import (
    STAGE_BY_TASK_STATE,
    STAGE_ENTRY_STATES,
    SUBTASK_TERMINAL_STATES,
    SubtaskState,
    TaskState,
    TERMINAL_STATES,
    assert_subtask_transition,
    assert_transition,
)

_log = logging.getLogger(__name__)


class TaskRepository:
    def __init__(self, db_path: str) -> None:
        self._Session = create_session_factory(db_path)

    def session(self) -> Session:
        return self._Session()

    @staticmethod
    def _criterion_from_raw(raw: Any) -> AcceptanceCriterion:
        if isinstance(raw, AcceptanceCriterion):
            return raw
        data = dict(raw or {})
        if "kind" not in data and "check" not in data:
            kind = AcceptanceCriterion.infer_kind_from_description(
                str(data.get("description") or "")
            )
            data["kind"] = kind.value
            data["check"] = {"kind": kind.value, "params": {}}
        return AcceptanceCriterion.model_validate(data)

    def _to_row(self, task: TaskRecord) -> TaskRow:
        return TaskRow(
            id=task.id,
            prompt=task.prompt,
            project_path=task.project_path,
            task_type=task.task_type,
            languages_json=dumps(task.languages),
            risk=task.risk,
            complexity=task.complexity,
            requirements_json=dumps(task.requirements),
            acceptance_criteria_json=dumps(
                [c.model_dump(mode="json") for c in task.acceptance_criteria]
            ),
            constraints_json=dumps(task.constraints.model_dump()),
            status=task.status.value,
            plan_json=dumps(task.plan) if task.plan is not None else None,
            analysis_json=dumps(task.analysis) if task.analysis is not None else None,
            documentation_review_json=(
                dumps(task.documentation_review)
                if task.documentation_review is not None
                else None
            ),
            iteration=task.iteration,
            last_score=task.last_score,
            cancel_requested=1 if task.cancel_requested else 0,
            error=task.error,
        )

    def _from_row(self, row: TaskRow) -> TaskRecord:
        criteria_raw = loads(row.acceptance_criteria_json, [])
        return TaskRecord(
            id=row.id,
            prompt=row.prompt,
            project_path=row.project_path,
            task_type=row.task_type or "implementation",
            languages=loads(row.languages_json, []),
            risk=row.risk or "medium",
            complexity=row.complexity or "medium",
            requirements=loads(row.requirements_json, []),
            acceptance_criteria=[
                self._criterion_from_raw(c) for c in criteria_raw
            ],
            constraints=TaskConstraints.model_validate(
                loads(row.constraints_json, {})
            ),
            status=TaskState(row.status),
            plan=loads(row.plan_json),
            analysis=loads(row.analysis_json),
            documentation_review=loads(row.documentation_review_json),
            iteration=row.iteration or 0,
            last_score=row.last_score,
            cancel_requested=bool(row.cancel_requested),
            error=row.error,
            created_at=(
                row.created_at.isoformat()
                if row.created_at
                else datetime.now(timezone.utc).isoformat()
            ),
            updated_at=(
                row.updated_at.isoformat()
                if row.updated_at
                else datetime.now(timezone.utc).isoformat()
            ),
        )

    def create(self, task: TaskRecord) -> TaskRecord:
        with self.session() as s:
            s.add(self._to_row(task))
            self._sync_default_run(s, task)
            s.commit()
        return task

    @staticmethod
    def _run_from_row(row: RunRow) -> Run:
        return Run(
            id=row.id,
            workspace_id=row.workspace_id,
            session_id=row.session_id,
            task_ids=loads(row.task_ids_json, []),
            status=row.status,
            created_at=row.created_at,
            started_at=row.started_at,
            finished_at=row.finished_at,
            metadata=loads(row.meta_json, {}),
        )

    @staticmethod
    def _sync_default_run(s: Session, task: TaskRecord) -> RunRow:
        row = s.get(RunRow, task.id)
        if row is None:
            row = RunRow(
                id=task.id,
                workspace_id=workspace_id_from_path(task.project_path),
                session_id=None,
                task_ids_json=dumps([task.id]),
                status=task.status.value,
                created_at=task.created_at,
                meta_json="{}",
            )
            s.add(row)
        row.status = task.status.value
        if task.status not in {TaskState.RECEIVED, TaskState.QUEUED} and not row.started_at:
            row.started_at = task.updated_at
        if task.status in TERMINAL_STATES:
            row.finished_at = task.updated_at
        return row

    def save_run(self, run: Run) -> Run:
        with self.session() as s:
            row = s.get(RunRow, run.id)
            if row is None:
                row = RunRow(id=run.id)
                s.add(row)
            row.workspace_id = run.workspace_id
            row.session_id = run.session_id
            row.task_ids_json = dumps(run.task_ids)
            row.status = run.status
            row.created_at = run.created_at
            row.started_at = run.started_at
            row.finished_at = run.finished_at
            row.meta_json = dumps(run.metadata)
            s.commit()
        return run

    def get_run(self, run_id: str) -> Run | None:
        with self.session() as s:
            row = s.get(RunRow, run_id)
            return self._run_from_row(row) if row else None

    def list_runs(self, workspace_id: str, *, limit: int = 50) -> list[Run]:
        with self.session() as s:
            rows = s.scalars(
                select(RunRow)
                .where(RunRow.workspace_id == workspace_id)
                .order_by(RunRow.created_at.desc())
                .limit(limit)
            ).all()
            return [self._run_from_row(row) for row in rows]

    def get(self, task_id: str) -> TaskRecord | None:
        with self.session() as s:
            row = s.get(TaskRow, task_id)
            return self._from_row(row) if row else None

    def list_tasks(self, limit: int = 50) -> list[TaskRecord]:
        with self.session() as s:
            rows = s.scalars(
                select(TaskRow).order_by(TaskRow.created_at.desc()).limit(limit)
            ).all()
            return [self._from_row(r) for r in rows]

    def save_session(self, session: ProtocolSession) -> ProtocolSession:
        """Create or update a persisted Engine conversation session."""
        with self.session() as s:
            row = s.get(SessionRow, session.id)
            if row is None:
                row = SessionRow(id=session.id)
                s.add(row)
            row.workspace_id = session.workspace_id
            row.title = session.title
            row.created_at = session.created_at
            row.updated_at = session.updated_at
            row.meta_json = dumps(session.metadata)
            s.commit()
        return session

    @staticmethod
    def _session_from_row(row: SessionRow) -> ProtocolSession:
        return ProtocolSession(
            id=row.id,
            workspace_id=row.workspace_id,
            title=row.title or "",
            created_at=row.created_at,
            updated_at=row.updated_at,
            metadata=loads(row.meta_json, {}),
        )

    def get_session(self, session_id: str) -> ProtocolSession | None:
        with self.session() as s:
            row = s.get(SessionRow, session_id)
            return self._session_from_row(row) if row else None

    def list_sessions(
        self, workspace_id: str, *, limit: int = 50
    ) -> list[ProtocolSession]:
        with self.session() as s:
            rows = s.scalars(
                select(SessionRow)
                .where(SessionRow.workspace_id == workspace_id)
                .order_by(SessionRow.updated_at.desc())
                .limit(limit)
            ).all()
            return [self._session_from_row(row) for row in rows]

    def save_message(self, message: Message) -> Message:
        """Create or update a persisted message in an existing session."""
        with self.session() as s:
            if s.get(SessionRow, message.session_id) is None:
                raise ValueError(f"session not found: {message.session_id}")
            row = s.get(MessageRow, message.id)
            if row is None:
                row = MessageRow(id=message.id)
                s.add(row)
            row.session_id = message.session_id
            row.role = message.role
            row.content = message.content
            row.created_at = message.created_at
            row.meta_json = dumps(message.metadata)
            s.commit()
        return message

    @staticmethod
    def _message_from_row(row: MessageRow) -> Message:
        return Message(
            id=row.id,
            session_id=row.session_id,
            role=row.role,
            content=row.content,
            created_at=row.created_at,
            metadata=loads(row.meta_json, {}),
        )

    def list_messages(self, session_id: str, *, limit: int = 100) -> list[Message]:
        with self.session() as s:
            rows = s.scalars(
                select(MessageRow)
                .where(MessageRow.session_id == session_id)
                .order_by(MessageRow.created_at.asc(), MessageRow.id.asc())
                .limit(limit)
            ).all()
            return [self._message_from_row(row) for row in rows]

    # 0.4.19 — workspace task queue helpers
    def list_queued(self, project_path: str) -> list[TaskRecord]:
        """Return QUEUED tasks for project_path ordered FIFO by created_at."""
        with self.session() as s:
            rows = s.scalars(
                select(TaskRow)
                .where(TaskRow.status == TaskState.QUEUED.value)
                .where(TaskRow.project_path == project_path)
                .order_by(TaskRow.created_at.asc())
            ).all()
            return [self._from_row(r) for r in rows]

    # Task nestes estados está EXECUTANDO: não é terminal, não está em QUEUED nem
    # em RECEIVED (esses dois ainda não começaram).
    ACTIVE_STATUSES: frozenset[TaskState] = frozenset(
        {
            TaskState.ANALYZING,
            TaskState.RETRIEVING_MEMORY,
            TaskState.PLANNING,
            TaskState.SELECTING_AGENTS,
            TaskState.EXECUTING,
            TaskState.TESTING,
            TaskState.VALIDATING,
            TaskState.CORRECTING,
            TaskState.UPDATING_DOCUMENTATION,
            TaskState.CONSOLIDATING,
            TaskState.WAITING_FOR_USER,
        }
    )

    def list_active_executions(
        self, project_path: str, *, limit: int = 50
    ) -> list[TaskRecord]:
        """TODAS as tasks executando no projeto, mais antiga primeiro.

        0.4.74 — a admissão de concorrência precisa do conjunto, não do primeiro:
        para decidir se uma task nova pode entrar é preciso comparar o escopo dela
        com o de CADA uma que já está rodando.
        """
        with self.session() as s:
            rows = s.scalars(
                select(TaskRow)
                .where(TaskRow.project_path == project_path)
                .where(
                    TaskRow.status.in_([st.value for st in self.ACTIVE_STATUSES])
                )
                .order_by(TaskRow.created_at.asc())
                .limit(limit)
            ).all()
            return [self._from_row(r) for r in rows]

    def find_active_execution(self, project_path: str) -> TaskRecord | None:
        """A task executando há mais tempo no projeto, ou None."""
        ativas = self.list_active_executions(project_path, limit=1)
        return ativas[0] if ativas else None

    def save(self, task: TaskRecord) -> TaskRecord:
        task.updated_at = datetime.now(timezone.utc).isoformat()
        with self.session() as s:
            row = s.get(TaskRow, task.id)
            if row is None:
                s.add(self._to_row(task))
            else:
                # 0.4.24 — nunca ressuscitar task terminal com objeto stale em memória
                # (bug-022: cancel no DB + save do loop sobrescrevia CANCELLED → VALIDATING).
                try:
                    db_status = TaskState(row.status)
                except ValueError:
                    db_status = None
                if db_status in TERMINAL_STATES and task.status not in TERMINAL_STATES:
                    task.status = db_status
                    task.cancel_requested = True
                    if row.error and not task.error:
                        task.error = row.error
                if row.cancel_requested and not task.cancel_requested:
                    task.cancel_requested = True

                row.prompt = task.prompt
                row.project_path = task.project_path
                row.task_type = task.task_type
                row.languages_json = dumps(task.languages)
                row.risk = task.risk
                row.complexity = task.complexity
                row.requirements_json = dumps(task.requirements)
                row.acceptance_criteria_json = dumps(
                    [c.model_dump(mode="json") for c in task.acceptance_criteria]
                )
                row.constraints_json = dumps(task.constraints.model_dump())
                row.status = task.status.value
                row.plan_json = dumps(task.plan) if task.plan is not None else None
                row.analysis_json = (
                    dumps(task.analysis) if task.analysis is not None else None
                )
                row.documentation_review_json = (
                    dumps(task.documentation_review)
                    if task.documentation_review is not None
                    else None
                )
                row.iteration = task.iteration
                row.last_score = task.last_score
                row.cancel_requested = 1 if task.cancel_requested else 0
                row.error = task.error
                row.updated_at = datetime.now(timezone.utc)
            self._sync_default_run(s, task)
            s.commit()
        return task

    def transition(
        self,
        task: TaskRecord,
        new_state: TaskState,
        *,
        reason: str,
        agent: str | None = None,
        evidence: dict[str, Any] | None = None,
        error: str | None = None,
    ) -> TaskRecord:
        # Releitura: status autoritativo é o DB (cancel paralelo / outra thread).
        fresh = self.get(task.id)
        if fresh is not None:
            task.status = fresh.status
            task.cancel_requested = fresh.cancel_requested or task.cancel_requested
            if fresh.error and not task.error:
                task.error = fresh.error
        if task.status in TERMINAL_STATES and new_state != task.status:
            # Não levantar InvalidTransitionError (virava task.error opaco) —
            # sinaliza abort limpo para o loop.
            from orchestrator_runtime.errors import CancelledError

            raise CancelledError(
                f"task {task.id} já terminal ({task.status.value}); "
                f"ignorado {new_state.value} ({reason})"
            )
        if task.status == new_state:
            return task  # idempotent: same-state is a no-op, no event emitted
        assert_transition(task.status, new_state)
        previous = task.status
        # 0.4.88 — a INVARIANTE do terminal é fechada ANTES de a task virar
        # terminal: se `close_chain` falhar, a transição não acontece e a task
        # segue viva. Fechar depois de gravar deixava a janela em que a task já
        # estava terminal com subtarefa RUNNING — exatamente o que a invariante
        # proíbe. `close_chain` é idempotente (linha já terminal é pulada), então
        # um cancelamento concorrente que fechou a cadeia primeiro não quebra.
        if new_state in TERMINAL_STATES:
            self.close_chain(task.id, final_state=new_state)
        task.status = new_state
        if error:
            task.error = error
        self.save(task)
        if task.status != new_state:
            # save() (0.4.24) reverteu para o estado terminal do DB: um cancel
            # concorrente venceu a corrida entre a releitura (linha ~245) e a
            # gravação. Sem este guard o evento STATE_CHANGED era emitido para
            # uma transição que NÃO aconteceu (eventos zumbis do bug-022) e o
            # loop seguia como se tivesse avançado.
            from orchestrator_runtime.errors import CancelledError

            raise CancelledError(
                f"task {task.id} terminou como {task.status.value} durante "
                f"{previous.value} -> {new_state.value}; transição descartada"
            )
        self.add_event(
            RuntimeEvent(
                task_id=task.id,
                type=EventType.STATE_CHANGED,
                agent=agent,
                data={
                    "from": previous.value,
                    "to": new_state.value,
                    "reason": reason,
                    "evidence": evidence or {},
                    "error": error,
                    "summary": f"{previous.value} -> {new_state.value}",
                },
            )
        )
        # 0.4.88 — a cadeia de subtarefas anda no MESMO funil da transição: é o
        # único ponto por onde todo estágio passa, inclusive cancelamento e
        # falha. Erro de escrituração da cadeia não derruba a task (ela é
        # observabilidade), mas o FECHAMENTO no terminal, sim — e ele já rodou
        # ANTES da gravação, acima.
        if task.status in TERMINAL_STATES:
            self.prune_terminal_heartbeats(task.id)
        else:
            try:
                self.advance_chain(task.id, new_state)
            except Exception as exc:  # noqa: BLE001
                _log.warning(
                    "chain advance falhou em %s -> %s: %s",
                    task.id,
                    new_state.value,
                    exc,
                )
        return task

    @staticmethod
    def _event_from_row(row: TaskEventRow) -> dict[str, Any]:
        return {
            "id": row.event_id,
            "sequence": row.sequence,
            "workspace_id": row.workspace_id,
            "session_id": row.session_id,
            "run_id": row.run_id,
            "task_id": row.task_id,
            "agent_run_id": row.agent_run_id,
            "timestamp": row.timestamp,
            "type": row.type,
            "role": row.role,
            "agent": row.agent,
            "data": loads(row.data_json, {}),
        }

    @staticmethod
    def _hydrate_event(event: RuntimeEvent, row: TaskEventRow) -> RuntimeEvent:
        event.id = row.event_id
        event.sequence = int(row.sequence)
        event.workspace_id = row.workspace_id
        event.session_id = row.session_id
        event.run_id = row.run_id
        event.task_id = row.task_id
        event.agent_run_id = row.agent_run_id
        return event

    def add_event(self, event: RuntimeEvent) -> RuntimeEvent:
        """Persist once and allocate a gapless sequence inside the workspace."""
        with self.session() as s:
            # SQLite has no SELECT FOR UPDATE. BEGIN IMMEDIATE serializes the
            # max(sequence)+1 allocation across processes before it is read.
            s.connection().exec_driver_sql("BEGIN IMMEDIATE")
            existing = s.scalar(
                select(TaskEventRow).where(TaskEventRow.event_id == event.id)
            )
            if existing is not None:
                s.commit()
                return self._hydrate_event(event, existing)

            workspace_id = event.workspace_id
            task = None
            if workspace_id is None and event.task_id is not None:
                task = s.get(TaskRow, event.task_id)
                if task is not None:
                    workspace_id = workspace_id_from_path(task.project_path)
            elif event.task_id is not None:
                task = s.get(TaskRow, event.task_id)
            if workspace_id is None:
                s.rollback()
                raise ValueError("workspace_id is required when task_id cannot resolve it")

            sequence = int(
                s.scalar(
                    select(func.coalesce(func.max(TaskEventRow.sequence), 0) + 1)
                    .where(TaskEventRow.workspace_id == workspace_id)
                )
                or 1
            )
            row = TaskEventRow(
                event_id=event.id,
                sequence=sequence,
                workspace_id=workspace_id,
                session_id=event.session_id,
                run_id=event.run_id or (event.task_id if task is not None else None),
                task_id=event.task_id,
                agent_run_id=event.agent_run_id,
                timestamp=event.timestamp,
                type=event.type.value,
                role=event.role,
                agent=event.agent,
                data_json=dumps(event.data),
            )
            s.add(row)
            s.commit()
            return self._hydrate_event(event, row)

    def list_events(self, task_id: str) -> list[dict[str, Any]]:
        with self.session() as s:
            rows = s.scalars(
                select(TaskEventRow)
                .where(TaskEventRow.task_id == task_id)
                .order_by(TaskEventRow.sequence.asc())
            ).all()
            return [self._event_from_row(row) for row in rows]

    def subscribe(
        self,
        workspace_id: str,
        since_sequence: int = 0,
        *,
        limit: int = 500,
    ) -> list[dict[str, Any]]:
        """Replay the exact durable workspace suffix after `since_sequence`."""
        with self.session() as s:
            rows = s.scalars(
                select(TaskEventRow)
                .where(TaskEventRow.workspace_id == workspace_id)
                .where(TaskEventRow.sequence > int(since_sequence))
                .order_by(TaskEventRow.sequence.asc())
                .limit(limit)
            ).all()
            return [self._event_from_row(row) for row in rows]

    def list_events_since(
        self, task_id: str, after_id: int = 0, *, limit: int = 500
    ) -> list[dict[str, Any]]:
        """Eventos com id > `after_id`, em ordem, com o id incluído.

        0.4.75 — `list_events` devolve a task inteira e sem id, então quem
        acompanha ao vivo não tem como pedir "só o que chegou depois". Sem isso,
        cada sessão da frota escrevia seu próprio laço de `sleep` + `grep` em
        shell — e três deles acabaram vigiando a mesma task no trustsafe.
        """
        with self.session() as s:
            rows = s.scalars(
                select(TaskEventRow)
                .where(TaskEventRow.task_id == task_id)
                .where(TaskEventRow.sequence > int(after_id))
                .order_by(TaskEventRow.sequence.asc())
                .limit(limit)
            ).all()
            return [self._event_from_row(row) for row in rows]

    def last_event(
        self,
        task_id: str,
        *,
        types: tuple[str, ...] | None = None,
        exclude_types: tuple[str, ...] | None = None,
    ) -> dict[str, Any] | None:
        """Evento mais recente da task, opcionalmente filtrado por tipo.

        Existe para não fazer `list_events` (a task inteira) só para olhar o
        último sinal: o `status` é o evento mais frequente da frota.
        """
        stmt = select(TaskEventRow).where(TaskEventRow.task_id == task_id)
        if types:
            stmt = stmt.where(TaskEventRow.type.in_(list(types)))
        if exclude_types:
            stmt = stmt.where(TaskEventRow.type.notin_(list(exclude_types)))
        with self.session() as s:
            row = s.scalars(
                stmt.order_by(TaskEventRow.sequence.desc()).limit(1)
            ).first()
            if row is None:
                return None
            return self._event_from_row(row)

    def prune_terminal_heartbeats(self, task_id: str) -> dict[str, dict[str, Any]]:
        """Compact terminal heartbeats to one audited summary per heartbeat type."""
        heartbeat_types = (
            EventType.AGENT_PROGRESS.value,
            EventType.LOOP_PROGRESS.value,
        )
        summaries: dict[str, dict[str, Any]] = {}
        with self.session() as s:
            s.connection().exec_driver_sql("BEGIN IMMEDIATE")
            rows = s.scalars(
                select(TaskEventRow)
                .where(TaskEventRow.task_id == task_id)
                .where(TaskEventRow.type.in_(heartbeat_types))
                .order_by(TaskEventRow.sequence.asc())
            ).all()
            for event_type in heartbeat_types:
                typed = [row for row in rows if row.type == event_type]
                if not typed:
                    continue
                if len(typed) == 1:
                    existing = loads(typed[0].data_json, {})
                    if existing.get("heartbeat_pruned") is True:
                        summaries[event_type] = existing
                        continue

                parsed: list[datetime] = []
                for row in typed:
                    try:
                        parsed.append(datetime.fromisoformat(row.timestamp.replace("Z", "+00:00")))
                    except ValueError:
                        pass
                intervals = [
                    max(0.0, (current - previous).total_seconds())
                    for previous, current in zip(parsed, parsed[1:])
                ]
                summary = {
                    "heartbeat_pruned": True,
                    "pruned_count": len(typed),
                    "max_interval_seconds": max(intervals, default=0.0),
                    "first_timestamp": typed[0].timestamp,
                    "last_timestamp": typed[-1].timestamp,
                    "sequence_start": typed[0].sequence,
                    "sequence_end": typed[-1].sequence,
                    "summary": f"{event_type}: {len(typed)} heartbeats compacted",
                }
                keeper = typed[-1]
                keeper.data_json = dumps(summary)
                keeper.role = None
                keeper.agent = None
                for row in typed[:-1]:
                    s.delete(row)
                summaries[event_type] = summary
            s.commit()
        return summaries

    def last_event_at(
        self, task_id: str, *, exclude_types: tuple[str, ...] | None = None
    ) -> str | None:
        """Timestamp do evento mais recente da task (sinal de vida barato).

        bug-096 — `updated_at` só muda em transição de estado; o heartbeat de
        30s é EVENTO. Sem olhar aqui, o reaper enxerga uma task trabalhando há
        40 min como "parada".

        `exclude_types` existe para o reaper: o heartbeat do loop (0.4.73) prova
        que o PROCESSO vive, não que o trabalho anda — contá-lo como progresso
        cegaria a detecção de silêncio.
        """
        evt = self.last_event(task_id, exclude_types=exclude_types)
        return None if evt is None else str(evt["timestamp"])

    def add_agent_run(self, **kwargs: Any) -> int:
        """Grava o run e devolve o id — a subtarefa RUNNING referencia ele."""
        with self.session() as s:
            row = AgentRunRow(**kwargs)
            s.add(row)
            s.commit()
            return int(row.id)

    # 0.4.88 — o AgentRun nasce ANTES do agente rodar, para a subtarefa RUNNING
    # já apontar quem a executa. Só o desfecho entra aqui, no fim.
    def finish_agent_run(self, row_id: int, **fields: Any) -> None:
        with self.session() as s:
            row = s.get(AgentRunRow, int(row_id))
            if row is None:
                return
            for name, value in fields.items():
                setattr(row, name, value)
            s.commit()

    # bug-119 — registro DURAVEL do CLI lancado. `agent_runs` so existe depois
    # que o processo termina; enquanto ele vive, isto e a unica coisa que outro
    # processo consegue ler.
    def add_agent_process(self, **kwargs: Any) -> int:
        with self.session() as s:
            row = AgentProcessRow(**kwargs)
            s.add(row)
            s.commit()
            return int(row.id)

    def finish_agent_process(self, row_id: int, finished_at: str) -> None:
        """Fecha o registro na saida do processo: fechado nunca vira candidato."""
        with self.session() as s:
            row = s.get(AgentProcessRow, int(row_id))
            if row is None or row.finished_at:
                return
            row.finished_at = finished_at
            s.commit()

    def list_agent_processes(
        self, project_path: str, *, only_open: bool = False
    ) -> list[dict[str, Any]]:
        with self.session() as s:
            stmt = select(AgentProcessRow).where(
                AgentProcessRow.project_path == project_path
            )
            if only_open:
                stmt = stmt.where(
                    AgentProcessRow.finished_at.is_(None),
                    AgentProcessRow.reaped_at.is_(None),
                )
            rows = s.scalars(stmt.order_by(AgentProcessRow.id.asc())).all()
            return [
                {
                    "id": int(r.id),
                    "task_id": r.task_id,
                    "project_path": r.project_path,
                    "role": r.role,
                    "agent": r.agent,
                    "pid": int(r.pid or 0),
                    "image": r.image,
                    "create_time": float(r.create_time or 0.0),
                    "owner_pid": int(r.owner_pid or 0),
                    "started_at": r.started_at,
                    "finished_at": r.finished_at,
                    "reaped_at": r.reaped_at,
                }
                for r in rows
            ]

    def claim_agent_process(self, row_id: int, reaped_at: str) -> bool:
        """Reivindica a linha para ceifa. ``False`` = outro poller chegou antes.

        A checagem e a escrita acontecem na MESMA transacao; com WAL +
        `busy_timeout` (0.4.74) o segundo escritor espera e le o `reaped_at` ja
        gravado. E isso que faz a ceifa ser idempotente entre pollers.
        """
        with self.session() as s:
            row = s.get(AgentProcessRow, int(row_id))
            if row is None or row.reaped_at or row.finished_at:
                return False
            row.reaped_at = reaped_at
            row.finished_at = reaped_at
            s.commit()
            return True

    def changed_files_reported(self, task_id: str) -> list[str]:
        """Arquivos que os agentes DESTA task relataram ter mudado (0.4.74).

        Base da detecção de desvio de escopo. Não vem de `git status`: com duas
        tasks na mesma árvore o git não sabe de quem é cada arquivo — só o
        registro por run sabe.
        """
        with self.session() as s:
            rows = s.scalars(
                select(AgentRunRow.changed_files_json).where(
                    AgentRunRow.task_id == task_id
                )
            ).all()
        arquivos: list[str] = []
        for bruto in rows:
            for item in loads(bruto, []) or []:
                if item:
                    arquivos.append(str(item))
        return arquivos

    def list_recent_agent_runs(self, agent: str, limit: int = 5) -> list[dict[str, Any]]:
        """Runs mais recentes de um agente (qualquer task) — circuit breaker
        do bug-070: binário vivo + serviço morto (opencode ~8s server error).

        Só runs FECHADOS: desde a 0.4.88 a linha nasce quando o agente é lançado,
        e uma linha ainda aberta (ou órfã de um runtime morto) não é veredito
        sobre a saúde do agente."""
        with self.session() as s:
            rows = s.scalars(
                select(AgentRunRow)
                .where(AgentRunRow.agent == agent)
                .where(AgentRunRow.finished_at.isnot(None))
                .order_by(AgentRunRow.id.desc())
                .limit(limit)
            ).all()
            return [
                {
                    "status": r.status,
                    "exit_code": r.exit_code,
                    "timed_out": r.timed_out,
                    "started_at": r.started_at,
                    "finished_at": r.finished_at,
                }
                for r in rows
            ]

    # 0.4.61 — a tabela `subtasks` existia desde o primeiro schema e NUNCA
    # recebeu uma linha: sem fan-out não havia o que gravar. Com escrita
    # paralela ela vira o registro de quem escreveu o quê, e por que um patch
    # não entrou.
    def add_subtask(
        self,
        task_id: str,
        *,
        role: str,
        description: str,
        status: str = "pending",
        payload: dict[str, Any] | None = None,
    ) -> None:
        with self.session() as s:
            s.add(
                SubtaskRow(
                    task_id=task_id,
                    role=role,
                    description=description,
                    status=status,
                    payload_json=dumps(payload or {}),
                )
            )
            s.commit()

    def list_subtasks(self, task_id: str) -> list[dict[str, Any]]:
        with self.session() as s:
            rows = s.scalars(
                select(SubtaskRow)
                .where(SubtaskRow.task_id == task_id)
                .order_by(SubtaskRow.id)
            ).all()
            return [
                {
                    "role": r.role,
                    "description": r.description,
                    "status": r.status,
                    "payload": loads(r.payload_json, {}),
                }
                for r in rows
            ]

    # -----------------------------------------------------------------
    # 0.4.88 (Issue #18) — cadeia de subtarefas: cada estágio do laço é uma
    # subtarefa própria, encadeada pela dependência. Antes disto o estágio era
    # só um ESTADO da linha da task: quem olhava o painel via uma linha
    # trocando de rótulo, sem saber o que fechou nem o que falta.
    # -----------------------------------------------------------------
    _SUBTASK_EVENTS: dict[SubtaskState, EventType] = {
        SubtaskState.PENDING: EventType.SUBTASK_CREATED,
        SubtaskState.READY: EventType.SUBTASK_READY,
        SubtaskState.RUNNING: EventType.SUBTASK_STARTED,
        SubtaskState.DONE: EventType.SUBTASK_COMPLETED,
        SubtaskState.FAILED: EventType.SUBTASK_FAILED,
        SubtaskState.SKIPPED: EventType.SUBTASK_SKIPPED,
        SubtaskState.CANCELLED: EventType.SUBTASK_CANCELLED,
    }

    @staticmethod
    def _subtask_from_row(row: SubtaskRow) -> dict[str, Any]:
        return {
            "id": int(row.id),
            "task_id": row.task_id,
            "stage": row.stage,
            "role": row.role,
            "description": row.description,
            "status": row.status,
            "position": None if row.position is None else int(row.position),
            "depends_on": None if row.depends_on is None else int(row.depends_on),
            "attempt": int(row.attempt or 1),
            "replaces_id": None if row.replaces_id is None else int(row.replaces_id),
            "started_at": row.started_at,
            "finished_at": row.finished_at,
            "agent_run_id": (
                None if row.agent_run_id is None else int(row.agent_run_id)
            ),
            "payload": loads(row.payload_json, {}),
        }

    @staticmethod
    def _chain_rows(s: Session, task_id: str) -> list[SubtaskRow]:
        return list(
            s.scalars(
                select(SubtaskRow)
                .where(SubtaskRow.task_id == task_id)
                .where(SubtaskRow.stage.isnot(None))
                .order_by(SubtaskRow.position.asc(), SubtaskRow.id.asc())
            ).all()
        )

    @staticmethod
    def _set_subtask_state(
        row: SubtaskRow, new: SubtaskState, *, when: str, error: str | None = None
    ) -> None:
        assert_subtask_transition(SubtaskState(row.status), new)
        row.status = new.value
        if new is SubtaskState.RUNNING and not row.started_at:
            row.started_at = when
        if new in SUBTASK_TERMINAL_STATES and not row.finished_at:
            row.finished_at = when
        if error:
            payload = loads(row.payload_json, {}) or {}
            payload["error"] = str(error)[:500]
            row.payload_json = dumps(payload)

    def _emit_subtask_events(
        self, entries: list[tuple[dict[str, Any], SubtaskState]]
    ) -> None:
        """Eventos SÓ depois do commit: `add_event` abre a própria transação."""
        for snapshot, state in entries:
            event_type = self._SUBTASK_EVENTS.get(state)
            if event_type is None:
                continue
            run_id = snapshot.get("agent_run_id")
            self.add_event(
                RuntimeEvent(
                    task_id=snapshot["task_id"],
                    type=event_type,
                    role=snapshot.get("role"),
                    agent_run_id=None if run_id is None else str(run_id),
                    data={
                        "subtask_id": snapshot["id"],
                        "stage": snapshot["stage"],
                        "position": snapshot["position"],
                        "depends_on": snapshot["depends_on"],
                        "attempt": snapshot["attempt"],
                        "status": snapshot["status"],
                        "summary": f"subtarefa {snapshot['stage']}: {state.value}",
                    },
                )
            )

    def create_chain(
        self,
        task_id: str,
        stages: list[dict[str, Any]],
        *,
        loop: str | None = None,
    ) -> list[dict[str, Any]]:
        """Cria a cadeia do laço. Idempotente: cadeia existente é devolvida."""
        with self.session() as s:
            existing = self._chain_rows(s, task_id)
            if existing:
                return [self._subtask_from_row(r) for r in existing]
            # A dependência é de ESTÁGIO, não de linha: as etapas do laço que
            # dividem o mesmo estágio são irmãs (andam juntas) e todas dependem
            # da última linha do estágio anterior. Encadear irmã em irmã travaria
            # a segunda em PENDING, porque READY exige a dependência em DONE.
            previous_stage_last: int | None = None
            current_stage: str | None = None
            stage_ids: list[int] = []
            created: list[dict[str, Any]] = []
            for position, spec in enumerate(stages, start=1):
                stage_name = str(spec["stage"])
                if stage_name != current_stage:
                    if stage_ids:
                        previous_stage_last = stage_ids[-1]
                    current_stage = stage_name
                    stage_ids = []
                payload = dict(spec.get("payload") or {})
                if loop and "loop" not in payload:
                    payload["loop"] = loop
                row = SubtaskRow(
                    task_id=task_id,
                    role=str(spec["role"]),
                    description=str(spec["description"]),
                    status=SubtaskState.PENDING.value,
                    payload_json=dumps(payload),
                    stage=stage_name,
                    position=position,
                    depends_on=previous_stage_last,
                    attempt=1,
                )
                s.add(row)
                s.flush()
                stage_ids.append(int(row.id))
                created.append(self._subtask_from_row(row))
            s.commit()
        for snapshot in created:
            self.add_event(
                RuntimeEvent(
                    task_id=task_id,
                    type=EventType.SUBTASK_CREATED,
                    role=snapshot["role"],
                    data={
                        "subtask_id": snapshot["id"],
                        "stage": snapshot["stage"],
                        "position": snapshot["position"],
                        "depends_on": snapshot["depends_on"],
                        "loop": loop,
                        "summary": (
                            f"subtarefa {snapshot['stage']} criada "
                            f"({snapshot['position']}/{len(created)})"
                        ),
                    },
                )
            )
        return created

    def list_chain(self, task_id: str) -> list[dict[str, Any]]:
        with self.session() as s:
            return [self._subtask_from_row(r) for r in self._chain_rows(s, task_id)]

    def get_subtask(self, subtask_id: int) -> dict[str, Any] | None:
        with self.session() as s:
            row = s.get(SubtaskRow, int(subtask_id))
            return None if row is None else self._subtask_from_row(row)

    def running_subtasks(self, task_id: str) -> list[dict[str, Any]]:
        with self.session() as s:
            return [
                self._subtask_from_row(r)
                for r in self._chain_rows(s, task_id)
                if r.status == SubtaskState.RUNNING.value
            ]

    @staticmethod
    def _previous_stage_row(
        s: Session, rows: list[SubtaskRow], row: SubtaskRow
    ) -> SubtaskRow | None:
        """Última linha do ESTÁGIO imediatamente anterior na cadeia.

        Anterior por estágio, não por posição: as etapas do laço que dividem o
        mesmo estágio são irmãs e nenhuma delas depende da outra.
        """
        earlier = [
            other
            for other in rows
            if other.position is not None
            and row.position is not None
            and int(other.position) < int(row.position)
            and other.stage != row.stage
        ]
        if not earlier:
            return None
        previous_position = max(int(other.position) for other in earlier)
        previous_stage = next(
            other.stage
            for other in earlier
            if int(other.position) == previous_position
        )
        candidates = [other for other in earlier if other.stage == previous_stage]
        return max(candidates, key=lambda other: int(other.id))

    @staticmethod
    def _current_group(rows: list[SubtaskRow], stage: str) -> list[SubtaskRow]:
        """Tentativa mais recente do estágio — todas as irmãs, em ordem."""
        do_estagio = [r for r in rows if r.stage == stage]
        if not do_estagio:
            return []
        ultima = max(int(r.attempt or 1) for r in do_estagio)
        grupo = [r for r in do_estagio if int(r.attempt or 1) == ultima]
        grupo.sort(key=lambda r: (int(r.position or 0), int(r.id)))
        return grupo

    def _mark_ready(self, s: Session, row: SubtaskRow) -> bool:
        """READY só acontece com a subtarefa anterior em DONE."""
        if SubtaskState(row.status) is not SubtaskState.PENDING:
            return False
        if row.depends_on is not None:
            dependency = s.get(SubtaskRow, int(row.depends_on))
            estado = None if dependency is None else dependency.status
            if estado != SubtaskState.DONE.value:
                raise SubtaskChainError(
                    f"subtarefa {row.id} ({row.stage}) não pode ficar READY: "
                    f"dependência {row.depends_on} está {estado or 'ausente'}, "
                    "não DONE"
                )
        self._set_subtask_state(
            row, SubtaskState.READY, when=datetime.now(timezone.utc).isoformat()
        )
        return True

    def _new_attempt(
        self, s: Session, rows: list[SubtaskRow], row: SubtaskRow
    ) -> SubtaskRow:
        """Retentativa NÃO reabre a que falhou: nasce subtarefa nova."""
        previous = self._previous_stage_row(s, rows, row)
        novo = SubtaskRow(
            task_id=row.task_id,
            role=row.role,
            description=row.description,
            status=SubtaskState.PENDING.value,
            payload_json=row.payload_json,
            stage=row.stage,
            position=row.position,
            depends_on=None if previous is None else int(previous.id),
            attempt=int(row.attempt or 1) + 1,
            replaces_id=int(row.id),
        )
        s.add(novo)
        s.flush()
        return novo

    def _new_attempt_group(
        self, s: Session, rows: list[SubtaskRow], grupo: list[SubtaskRow]
    ) -> list[SubtaskRow]:
        """Retentativa do estágio INTEIRO: cada irmã ganha uma linha nova."""
        return [self._new_attempt(s, rows, row) for row in grupo]

    @staticmethod
    def _runtime_executor(row: SubtaskRow) -> str:
        payload = loads(row.payload_json or "{}")
        return str(
            (payload if isinstance(payload, dict) else {}).get("executor")
            or "orchestrator_runtime.tasks.service"
        )

    def _open_runtime_agent_run(
        self, s: Session, row: SubtaskRow, *, now: str
    ) -> int:
        """Abre o AgentRun lógico antes de a subtarefa virar RUNNING."""
        if row.agent_run_id is not None:
            return int(row.agent_run_id)
        executor = self._runtime_executor(row)
        run = AgentRunRow(
            task_id=row.task_id,
            role=row.role,
            agent="runtime",
            command_json=dumps(["internal", executor]),
            started_at=now,
            status="running",
        )
        s.add(run)
        s.flush()
        row.agent_run_id = int(run.id)
        return int(run.id)

    @staticmethod
    def _finish_linked_agent_run(
        s: Session,
        row: SubtaskRow,
        *,
        status: str,
        finished_at: str,
        error: str | None = None,
    ) -> None:
        if row.agent_run_id is None:
            return
        run = s.get(AgentRunRow, int(row.agent_run_id))
        if run is None or run.finished_at is not None:
            return
        run.status = status
        run.finished_at = finished_at
        if error and not run.stderr:
            run.stderr = error

    def _open_group(
        self,
        s: Session,
        grupo: list[SubtaskRow],
        *,
        now: str,
        pending: list[tuple[dict[str, Any], SubtaskState]],
    ) -> None:
        """READY (se a dependência permitir) e RUNNING para o estágio inteiro."""
        for row in grupo:
            if self._mark_ready(s, row):
                pending.append((self._subtask_from_row(row), SubtaskState.READY))
            self._open_runtime_agent_run(s, row, now=now)
            self._set_subtask_state(row, SubtaskState.RUNNING, when=now)
            pending.append((self._subtask_from_row(row), SubtaskState.RUNNING))

    def advance_chain(
        self, task_id: str, state: TaskState
    ) -> dict[str, Any] | None:
        """Fecha o estágio em execução e abre o do novo estado da task."""
        stage = STAGE_BY_TASK_STATE.get(state)
        if stage is None or state not in STAGE_ENTRY_STATES:
            return None
        pending: list[tuple[dict[str, Any], SubtaskState]] = []
        started: dict[str, Any] | None = None
        with self.session() as s:
            rows = self._chain_rows(s, task_id)
            if not rows:
                return None
            now = datetime.now(timezone.utc).isoformat()
            running = [r for r in rows if r.status == SubtaskState.RUNNING.value]
            if any(r.stage == stage for r in running):
                return None  # mesmo estágio, outro estado da task: nada muda
            for row in running:
                self._finish_linked_agent_run(
                    s, row, status="completed", finished_at=now
                )
                self._set_subtask_state(row, SubtaskState.DONE, when=now)
                pending.append((self._subtask_from_row(row), SubtaskState.DONE))
            grupo = self._current_group(rows, stage)
            if not grupo:
                s.commit()
                self._emit_subtask_events(pending)
                return None
            # O estágio abre INTEIRO — com laço ele carrega uma linha por etapa
            # declarada, e o executor cumpre o roteiro numa passada só.
            if any(
                SubtaskState(r.status) in SUBTASK_TERMINAL_STATES for r in grupo
            ):
                grupo = self._new_attempt_group(
                    s, self._chain_rows(s, task_id), grupo
                )
                for row in grupo:
                    pending.append(
                        (self._subtask_from_row(row), SubtaskState.PENDING)
                    )
            self._open_group(s, grupo, now=now, pending=pending)
            started = self._subtask_from_row(grupo[0])
            s.commit()
        self._emit_subtask_events(pending)
        return started

    def fail_running_subtask(
        self, task_id: str, *, error: str
    ) -> dict[str, Any] | None:
        """Marca o estágio em execução como FAILED (rejeição de infra)."""
        pending: list[tuple[dict[str, Any], SubtaskState]] = []
        with self.session() as s:
            rows = self._chain_rows(s, task_id)
            running = [r for r in rows if r.status == SubtaskState.RUNNING.value]
            if not running:
                return None
            now = datetime.now(timezone.utc).isoformat()
            for row in running:
                self._finish_linked_agent_run(
                    s,
                    row,
                    status="failed",
                    finished_at=now,
                    error=error,
                )
                self._set_subtask_state(
                    row, SubtaskState.FAILED, when=now, error=error
                )
                pending.append((self._subtask_from_row(row), SubtaskState.FAILED))
            s.commit()
        self._emit_subtask_events(pending)
        return pending[-1][0]

    def begin_agent_runs(
        self,
        task_id: str,
        *,
        role: str,
        agent: str,
        model: str | None,
        command_json: str,
        cwd: str,
        started_at: str,
    ) -> list[int]:
        """CLI assume UM AgentRun exclusivo por subtarefa RUNNING.

        `_open_group` já abriu runs lógicos atômicos. A primeira execução troca
        a identidade `runtime` pela do CLI real; nova execução no mesmo estágio
        preserva o grupo anterior e abre uma tentativa nova inteira.
        """
        pending: list[tuple[dict[str, Any], SubtaskState]] = []
        with self.session() as s:
            rows = self._chain_rows(s, task_id)
            running = [r for r in rows if r.status == SubtaskState.RUNNING.value]
            if not running:
                return []
            running.sort(key=lambda r: (int(r.position or 0), int(r.id)))
            linked = [
                None
                if row.agent_run_id is None
                else s.get(AgentRunRow, int(row.agent_run_id))
                for row in running
            ]
            claimed = any(run is not None and run.agent != "runtime" for run in linked)
            if claimed:
                now = datetime.now(timezone.utc).isoformat()
                for row in running:
                    error = f"nova tentativa do estágio {row.stage}"
                    self._finish_linked_agent_run(
                        s,
                        row,
                        status="failed",
                        finished_at=now,
                        error=error,
                    )
                    self._set_subtask_state(
                        row, SubtaskState.FAILED, when=now, error=error
                    )
                    pending.append(
                        (self._subtask_from_row(row), SubtaskState.FAILED)
                    )
                running = self._new_attempt_group(
                    s, self._chain_rows(s, task_id), running
                )
                for row in running:
                    pending.append(
                        (self._subtask_from_row(row), SubtaskState.PENDING)
                    )
                self._open_group(s, running, now=started_at, pending=pending)

            run_ids: list[int] = []
            for row in running:
                run_id = self._open_runtime_agent_run(s, row, now=started_at)
                run = s.get(AgentRunRow, run_id)
                if run is None:  # pragma: no cover - flush acima garante a linha
                    raise SubtaskChainError(
                        f"AgentRun {run_id} da subtarefa {row.id} não existe"
                    )
                run.role = role
                run.agent = agent
                run.model = model
                run.command_json = command_json
                run.cwd = cwd
                run.started_at = started_at
                run.status = "running"
                run_ids.append(run_id)
            if len(run_ids) != len(set(run_ids)):
                raise SubtaskChainError(
                    f"subtarefas RUNNING de {task_id} compartilham AgentRun: {run_ids}"
                )
            s.commit()
        self._emit_subtask_events(pending)
        return run_ids

    @staticmethod
    def _clone_agent_run(s: Session, template: AgentRunRow) -> AgentRunRow:
        clone = AgentRunRow(
            task_id=template.task_id,
            role=template.role,
            agent=template.agent,
            model=template.model,
            command_json=template.command_json,
            cwd=template.cwd,
            started_at=template.started_at,
            finished_at=template.finished_at,
            exit_code=template.exit_code,
            timed_out=template.timed_out,
            stdout=template.stdout,
            stderr=template.stderr,
            status=template.status,
            changed_files_json=template.changed_files_json,
        )
        s.add(clone)
        s.flush()
        return clone

    def attach_agent_run(
        self, task_id: str, agent_run_id: int
    ) -> dict[str, Any] | None:
        """Compatibilidade: liga um run sem jamais compartilhar seu ID.

        Para grupos paralelos, a primeira irmã usa o run informado e cada irmã
        adicional recebe clone próprio. Nova chamada abre tentativa nova.
        """
        pending: list[tuple[dict[str, Any], SubtaskState]] = []
        with self.session() as s:
            template = s.get(AgentRunRow, int(agent_run_id))
            if template is None or template.task_id != task_id:
                raise SubtaskChainError(
                    f"AgentRun {agent_run_id} não pertence à task {task_id}"
                )
            rows = self._chain_rows(s, task_id)
            running = [r for r in rows if r.status == SubtaskState.RUNNING.value]
            if not running:
                return None
            running.sort(key=lambda r: (int(r.position or 0), int(r.id)))
            if any(int(row.agent_run_id or 0) == int(agent_run_id) for row in running):
                return self._subtask_from_row(running[0])

            linked = [
                None
                if row.agent_run_id is None
                else s.get(AgentRunRow, int(row.agent_run_id))
                for row in running
            ]
            placeholders = all(
                run is not None and run.agent == "runtime" for run in linked
            )
            now = datetime.now(timezone.utc).isoformat()
            if not placeholders:
                for row in running:
                    error = (
                        f"nova tentativa do estágio {row.stage}: "
                        f"AgentRun {row.agent_run_id} substituído"
                    )
                    self._finish_linked_agent_run(
                        s,
                        row,
                        status="failed",
                        finished_at=now,
                        error=error,
                    )
                    self._set_subtask_state(
                        row,
                        SubtaskState.FAILED,
                        when=now,
                        error=error,
                    )
                    pending.append(
                        (self._subtask_from_row(row), SubtaskState.FAILED)
                    )
                running = self._new_attempt_group(
                    s, self._chain_rows(s, task_id), running
                )
                for row in running:
                    pending.append(
                        (self._subtask_from_row(row), SubtaskState.PENDING)
                    )
                self._open_group(s, running, now=now, pending=pending)

            placeholder_ids = {
                int(row.agent_run_id)
                for row in running
                if row.agent_run_id is not None
            }
            assigned: list[int] = []
            for index, row in enumerate(running):
                run = template if index == 0 else self._clone_agent_run(s, template)
                row.agent_run_id = int(run.id)
                assigned.append(int(run.id))
            if len(assigned) != len(set(assigned)):
                raise SubtaskChainError(
                    f"subtarefas RUNNING de {task_id} compartilham AgentRun: {assigned}"
                )
            for placeholder_id in placeholder_ids - set(assigned):
                placeholder = s.get(AgentRunRow, placeholder_id)
                if placeholder is not None and placeholder.agent == "runtime":
                    s.delete(placeholder)
            s.commit()
            atual = self._subtask_from_row(running[0])
        self._emit_subtask_events(pending)
        return atual

    def close_chain(
        self, task_id: str, *, final_state: TaskState
    ) -> list[dict[str, Any]]:
        """Fecha a cadeia inteira: nenhuma subtarefa fica RUNNING no terminal."""
        pending: list[tuple[dict[str, Any], SubtaskState]] = []
        with self.session() as s:
            rows = self._chain_rows(s, task_id)
            if not rows:
                return []
            now = datetime.now(timezone.utc).isoformat()
            for row in rows:
                estado = SubtaskState(row.status)
                if estado in SUBTASK_TERMINAL_STATES:
                    continue
                if estado is SubtaskState.RUNNING:
                    alvo = {
                        TaskState.COMPLETED: SubtaskState.DONE,
                        TaskState.CANCELLED: SubtaskState.CANCELLED,
                    }.get(final_state, SubtaskState.FAILED)
                else:
                    # COMPLETED sem passar pelo estágio = estágio não aplicável
                    # a este run (ex.: premissa incorreta encerra em EXECUTING).
                    alvo = (
                        SubtaskState.SKIPPED
                        if final_state == TaskState.COMPLETED
                        else SubtaskState.CANCELLED
                    )
                if estado is SubtaskState.RUNNING:
                    run_status = {
                        SubtaskState.DONE: "completed",
                        SubtaskState.CANCELLED: "cancelled",
                    }.get(alvo, "failed")
                    self._finish_linked_agent_run(
                        s,
                        row,
                        status=run_status,
                        finished_at=now,
                        error=(
                            None
                            if alvo is SubtaskState.DONE
                            else f"task {final_state.value}"
                        ),
                    )
                self._set_subtask_state(
                    row,
                    alvo,
                    when=now,
                    # Estágio que fechou bem não recebe "erro": só quem foi
                    # interrompido pelo desfecho da task carrega o motivo.
                    error=(
                        None
                        if alvo is SubtaskState.DONE
                        else f"task {final_state.value}"
                    ),
                )
                pending.append((self._subtask_from_row(row), alvo))
            s.commit()
            restantes = [
                int(r.id)
                for r in self._chain_rows(s, task_id)
                if r.status == SubtaskState.RUNNING.value
            ]
        if restantes:
            raise SubtaskChainError(
                f"task {task_id} chegou a {final_state.value} com subtarefas "
                f"ainda RUNNING: {restantes}"
            )
        self._emit_subtask_events(pending)
        return [snapshot for snapshot, _ in pending]

    def add_test_run(self, **kwargs: Any) -> None:
        with self.session() as s:
            s.add(TestRunRow(**kwargs))
            s.commit()

    def last_validation_round(self, task_id: str) -> dict[str, Any] | None:
        """Última rodada de validação (bug-089: quem observa precisa saber se
        houve veredito independente ou só o determinístico)."""
        with self.session() as s:
            row = s.scalars(
                select(ValidationRoundRow)
                .where(ValidationRoundRow.task_id == task_id)
                .order_by(ValidationRoundRow.id.desc())
                .limit(1)
            ).first()
            if row is None:
                return None
            return {
                "iteration": row.iteration,
                "status": row.status,
                "score": row.score,
                "payload": loads(row.payload_json, {}) or {},
            }

    def add_validation_round(self, **kwargs: Any) -> None:
        with self.session() as s:
            s.add(ValidationRoundRow(**kwargs))
            s.commit()

    def add_validation_issue(self, **kwargs: Any) -> None:
        with self.session() as s:
            s.add(ValidationIssueRow(**kwargs))
            s.commit()

    def add_routing_decision(self, task_id: str, strategy: str, decision: dict) -> None:
        with self.session() as s:
            s.add(
                RoutingDecisionRow(
                    task_id=task_id,
                    strategy=strategy,
                    decision_json=dumps(decision),
                )
            )
            s.commit()

    def add_iteration(self, task_id: str, iteration: int, score: float | None, status: str, notes: dict) -> None:
        with self.session() as s:
            s.add(
                TaskIterationRow(
                    task_id=task_id,
                    iteration=iteration,
                    score=score,
                    status=status,
                    notes_json=dumps(notes),
                )
            )
            s.commit()

    def add_artifact(self, task_id: str, kind: str, path: str, meta: dict | None = None) -> None:
        with self.session() as s:
            s.add(
                ArtifactRow(
                    task_id=task_id,
                    kind=kind,
                    path=path,
                    meta_json=dumps(meta or {}),
                )
            )
            s.commit()

    def list_artifacts(self, task_id: str) -> list[dict[str, Any]]:
        with self.session() as s:
            rows = s.scalars(
                select(ArtifactRow).where(ArtifactRow.task_id == task_id)
            ).all()
            return [
                {"kind": r.kind, "path": r.path, "meta": loads(r.meta_json, {})}
                for r in rows
            ]

    def save_documentation_update(self, task_id: str, payload: dict[str, Any]) -> None:
        with self.session() as s:
            s.add(
                DocumentationUpdateRow(
                    task_id=task_id,
                    required=1 if payload.get("required", True) else 0,
                    reason=payload.get("reason", ""),
                    files_updated_json=dumps(payload.get("files_updated", [])),
                    files_reviewed_json=dumps(payload.get("files_reviewed", [])),
                    validation=payload.get("validation", "pending"),
                    payload_json=dumps(payload),
                )
            )
            s.commit()

    def save_memory(self, kind: str, content: str, task_id: str | None = None, meta: dict | None = None) -> None:
        with self.session() as s:
            s.add(
                MemoryRow(
                    task_id=task_id,
                    kind=kind,
                    content=content,
                    meta_json=dumps(meta or {}),
                )
            )
            s.commit()

    def search_memories(
        self, query: str, limit: int = 5, kind: str | None = None
    ) -> list[dict[str, Any]]:
        q = query.lower()
        with self.session() as s:
            stmt = select(MemoryRow).order_by(MemoryRow.id.desc())
            if kind is not None:
                stmt = stmt.where(MemoryRow.kind == kind)
            rows = s.scalars(stmt.limit(100)).all()
            scored = []
            for r in rows:
                text = (r.content or "").lower()
                score = sum(1 for token in q.split() if token and token in text)
                if score:
                    scored.append((score, r))
            scored.sort(key=lambda x: x[0], reverse=True)
            return [
                {
                    "id": r.id,
                    "kind": r.kind,
                    "content": r.content,
                    "meta": loads(r.meta_json, {}),
                    "task_id": r.task_id,
                }
                for _, r in scored[:limit]
            ]

    def update_agent_performance(self, agent: str, success: bool, duration_s: float, score: float | None = None) -> None:
        with self.session() as s:
            row = s.scalars(
                select(AgentPerformanceRow).where(AgentPerformanceRow.agent == agent)
            ).first()
            if row is None:
                row = AgentPerformanceRow(agent=agent, runs=0, successes=0, failures=0, avg_duration_s=0.0)
                s.add(row)
            row.runs = (row.runs or 0) + 1
            if success:
                row.successes = (row.successes or 0) + 1
            else:
                row.failures = (row.failures or 0) + 1
            prev = row.avg_duration_s or 0.0
            row.avg_duration_s = prev + (duration_s - prev) / row.runs
            if score is not None:
                row.last_score = score
            s.commit()

    def update_strategy_performance(self, strategy: str, success: bool, score: float | None = None) -> None:
        with self.session() as s:
            row = s.scalars(
                select(StrategyPerformanceRow).where(
                    StrategyPerformanceRow.strategy == strategy
                )
            ).first()
            if row is None:
                row = StrategyPerformanceRow(
                    strategy=strategy, runs=0, successes=0, failures=0, avg_score=0.0
                )
                s.add(row)
            row.runs = (row.runs or 0) + 1
            if success:
                row.successes = (row.successes or 0) + 1
            else:
                row.failures = (row.failures or 0) + 1
            if score is not None:
                prev = row.avg_score or 0.0
                row.avg_score = prev + (score - prev) / row.runs
            s.commit()
