"""Eventos estruturados do runtime."""

from __future__ import annotations

import sys
from datetime import datetime, timezone
from enum import Enum
from pathlib import Path
from typing import Any
from uuid import uuid4

from pydantic import BaseModel, Field


class EventType(str, Enum):
    TASK_CREATED = "task_created"
    STATE_CHANGED = "state_changed"
    PLAN_CREATED = "plan_created"
    ROUTING_DECIDED = "routing_decided"
    AGENT_STARTED = "agent_started"
    AGENT_OUTPUT = "agent_output"
    AGENT_COMPLETED = "agent_completed"
    # 0.4.28 — heartbeat do CLI: prova de vida durante EXECUTING
    AGENT_PROGRESS = "agent_progress"
    # 0.4.73 — heartbeat do LOOP: prova de vida TAMBEM no vao entre agentes
    # (consolidacao, memoria, gate de documentacao), onde nenhum CLI esta no ar
    # e o `agent_progress` nao existe. Prova que o processo dono vive, NAO que o
    # trabalho anda — por isso o reaper o ignora (ver `_idle_seconds`).
    LOOP_PROGRESS = "loop_progress"
    # 0.4.63 — CLI do agente diagnosticado como quebrado (install) ou sem
    # credencial (auth), e o que o runtime fez a respeito
    AGENT_REPAIR = "agent_repair"
    TEST_STARTED = "test_started"
    TEST_COMPLETED = "test_completed"
    VALIDATION_STARTED = "validation_started"
    VALIDATION_COMPLETED = "validation_completed"
    CORRECTION_REQUESTED = "correction_requested"
    DOCUMENTATION_STARTED = "documentation_started"
    DOCUMENTATION_COMPLETED = "documentation_completed"
    MEMORY_UPDATED = "memory_updated"
    # 0.4.88 — namespace subtask_*: cada estágio do laço é uma subtarefa
    # encadeada, e o painel precisa VER qual está executando (Issue #18)
    SUBTASK_CREATED = "subtask_created"
    SUBTASK_READY = "subtask_ready"
    SUBTASK_STARTED = "subtask_started"
    SUBTASK_COMPLETED = "subtask_completed"
    SUBTASK_FAILED = "subtask_failed"
    SUBTASK_SKIPPED = "subtask_skipped"
    SUBTASK_CANCELLED = "subtask_cancelled"
    TASK_COMPLETED = "task_completed"
    TASK_FAILED = "task_failed"
    TASK_INCOMPLETE = "task_incomplete"
    TASK_CANCELLED = "task_cancelled"
    TASK_QUEUED = "task_queued"


class RuntimeEvent(BaseModel):
    id: str = Field(default_factory=lambda: uuid4().hex)
    sequence: int | None = None
    workspace_id: str | None = None
    session_id: str | None = None
    run_id: str | None = None
    task_id: str | None = None
    agent_run_id: str | None = None
    timestamp: str = Field(
        default_factory=lambda: datetime.now(timezone.utc).isoformat()
    )
    type: EventType
    role: str | None = None
    agent: str | None = None
    data: dict[str, Any] = Field(default_factory=dict)


def workspace_id_from_path(path: str | Path) -> str:
    """Stable workspace identity shared by tasks, runs, and events."""
    return str(Path(path).resolve()).replace("\\", "/").casefold()


class EventBus:
    """Emite eventos para stdout e callbacks."""

    def __init__(self, verbose: bool = True) -> None:
        self.verbose = verbose
        self._handlers: list = []
        self.history: list[RuntimeEvent] = []

    def on(self, handler) -> None:
        self._handlers.append(handler)

    def emit(self, event: RuntimeEvent) -> RuntimeEvent:
        self.history.append(event)
        if self.verbose:
            role = f" role={event.role}" if event.role else ""
            agent = f" agent={event.agent}" if event.agent else ""
            extra = ""
            if event.data:
                summary = event.data.get("summary") or event.data.get("to") or ""
                if summary:
                    extra = f" {summary}"
            # stderr: nunca poluir stdout (MCP stdio = JSON-RPC)
            print(f"[{event.type.value}]{role}{agent}{extra}", file=sys.stderr, flush=True)
        for handler in self._handlers:
            handler(event)
        return event
