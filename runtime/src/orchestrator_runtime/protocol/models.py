"""Canonical Pydantic models for public protocol entities.

Existing task, plan, and event models stay canonical in their runtime modules.
This module covers persisted row-backed entities and the additive entities
approved for the Engine/Client boundary.
"""

from __future__ import annotations

from datetime import datetime, timezone
from typing import Any, Literal
from uuid import uuid4

from pydantic import BaseModel, Field

from orchestrator_runtime.protocol.version import PROTOCOL_VERSION


def _new_id() -> str:
    return uuid4().hex


def _utcnow() -> str:
    return datetime.now(timezone.utc).isoformat()


class Workspace(BaseModel):
    id: str = Field(default_factory=_new_id)
    path: str
    name: str | None = None
    created_at: str = Field(default_factory=_utcnow)
    updated_at: str = Field(default_factory=_utcnow)
    metadata: dict[str, Any] = Field(default_factory=dict)


class Session(BaseModel):
    id: str = Field(default_factory=_new_id)
    workspace_id: str
    title: str = ""
    created_at: str = Field(default_factory=_utcnow)
    updated_at: str = Field(default_factory=_utcnow)
    metadata: dict[str, Any] = Field(default_factory=dict)


class Message(BaseModel):
    id: str = Field(default_factory=_new_id)
    session_id: str
    role: str
    content: str
    created_at: str = Field(default_factory=_utcnow)
    metadata: dict[str, Any] = Field(default_factory=dict)


class Run(BaseModel):
    id: str = Field(default_factory=_new_id)
    workspace_id: str
    session_id: str | None = None
    task_ids: list[str] = Field(default_factory=list)
    status: str = "pending"
    created_at: str = Field(default_factory=_utcnow)
    started_at: str | None = None
    finished_at: str | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)


class Subtask(BaseModel):
    """Estágio do laço como subtarefa encadeada (0.4.88, Issue #18).

    `stage` vazio identifica a subtarefa de fan-out (decomposição horizontal,
    por arquivo), que não pertence a cadeia nenhuma.
    """

    id: int | None = None
    task_id: str
    role: str
    description: str
    status: str = "pending"
    payload: dict[str, Any] = Field(default_factory=dict)
    stage: str | None = None
    position: int | None = None
    depends_on: int | None = None
    attempt: int = 1
    replaces_id: int | None = None
    started_at: str | None = None
    finished_at: str | None = None
    agent_run_id: int | None = None


class AgentRun(BaseModel):
    id: int | None = None
    task_id: str
    role: str
    agent: str
    model: str | None = None
    command: list[str] = Field(default_factory=list)
    cwd: str | None = None
    started_at: str | None = None
    finished_at: str | None = None
    exit_code: int | None = None
    timed_out: bool = False
    stdout: str = ""
    stderr: str = ""
    status: str = "unknown"
    changed_files: list[str] = Field(default_factory=list)


class Iteration(BaseModel):
    id: int | None = None
    task_id: str
    iteration: int
    score: float | None = None
    status: str | None = None
    notes: dict[str, Any] = Field(default_factory=dict)


class ValidationRound(BaseModel):
    id: int | None = None
    task_id: str
    iteration: int = 0
    status: str
    score: float | None = None
    payload: dict[str, Any] = Field(default_factory=dict)


class ValidationIssue(BaseModel):
    id: int | None = None
    task_id: str
    issue_id: str
    severity: str
    description: str
    resolved: bool = False


class TestRun(BaseModel):
    id: int | None = None
    task_id: str
    command: str
    category: str
    exit_code: int | None = None
    duration_s: float | None = None
    stdout: str = ""
    stderr: str = ""
    status: str = "unknown"
    discovery_source: str | None = None
    failure_kind: str | None = None


class RoutingDecision(BaseModel):
    id: int | None = None
    task_id: str
    strategy: str | None = None
    decision: dict[str, Any] = Field(default_factory=dict)


class Memory(BaseModel):
    id: int | None = None
    task_id: str | None = None
    kind: str
    content: str
    meta: dict[str, Any] = Field(default_factory=dict)
    created_at: str = Field(default_factory=_utcnow)


class Artifact(BaseModel):
    id: int | None = None
    task_id: str
    kind: str
    path: str
    meta: dict[str, Any] = Field(default_factory=dict)


class Approval(BaseModel):
    id: str = Field(default_factory=_new_id)
    task_id: str
    question: str
    options: list[str] = Field(default_factory=list)
    status: str = "pending"
    decision: str | None = None
    reason: str | None = None
    requested_at: str = Field(default_factory=_utcnow)
    resolved_at: str | None = None


class FileChange(BaseModel):
    path: str
    status: str = "modified"
    previous_path: str | None = None


class Diff(BaseModel):
    task_id: str
    files: list[FileChange] = Field(default_factory=list)
    patch: str | None = None


class Worktree(BaseModel):
    subtask_id: str
    path: str
    base_commit: str
    task_id: str | None = None
    status: str | None = None


class Diagnostic(BaseModel):
    code: str
    message: str
    severity: str = "info"
    source: str | None = None
    data: dict[str, Any] = Field(default_factory=dict)


class Handshake(BaseModel):
    protocol_version: Literal[PROTOCOL_VERSION] = PROTOCOL_VERSION
    runtime_version: str
    code_fingerprint: str
    capabilities: list[str] = Field(default_factory=list)
