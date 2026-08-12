"""Deterministic registry and JSON Schema rendering for the protocol."""

from __future__ import annotations

import json
from pathlib import Path

from pydantic import BaseModel

from orchestrator_runtime.events import RuntimeEvent
from orchestrator_runtime.protocol.models import (
    AgentRun,
    Approval,
    Artifact,
    Diagnostic,
    Diff,
    FileChange,
    Handshake,
    Iteration,
    Memory,
    Message,
    RoutingDecision,
    Run,
    Session,
    Subtask,
    TestRun,
    ValidationIssue,
    ValidationRound,
    Workspace,
    Worktree,
)
from orchestrator_runtime.protocol.version import PROTOCOL_VERSION
from orchestrator_runtime.tasks.models import OrchestrationPlan, TaskRecord


SCHEMA_MODELS: dict[str, type[BaseModel]] = {
    "agent_run": AgentRun,
    "approval": Approval,
    "artifact": Artifact,
    "diagnostic": Diagnostic,
    "diff": Diff,
    "event": RuntimeEvent,
    "file_change": FileChange,
    "handshake": Handshake,
    "iteration": Iteration,
    "memory": Memory,
    "message": Message,
    "plan": OrchestrationPlan,
    "routing_decision": RoutingDecision,
    "run": Run,
    "session": Session,
    "subtask": Subtask,
    "task": TaskRecord,
    "test_run": TestRun,
    "validation_issue": ValidationIssue,
    "validation_round": ValidationRound,
    "workspace": Workspace,
    "worktree": Worktree,
}

SCHEMA_TITLES = {
    name: "".join(part.capitalize() for part in name.split("_"))
    for name in SCHEMA_MODELS
}
SCHEMA_TITLES.update({"event": "Event", "plan": "Plan", "task": "Task"})


def schema_for(name: str, model: type[BaseModel]) -> dict:
    schema = model.model_json_schema(mode="serialization")
    schema["$schema"] = "https://json-schema.org/draft/2020-12/schema"
    schema["$id"] = (
        "https://starfusion.com.br/orchestrator/protocol/"
        f"{PROTOCOL_VERSION}/{name}.json"
    )
    schema["title"] = SCHEMA_TITLES[name]
    schema["x-protocol-version"] = PROTOCOL_VERSION
    return schema


def render_schema_files() -> dict[str, str]:
    return {
        f"{name}.json": json.dumps(
            schema_for(name, SCHEMA_MODELS[name]),
            ensure_ascii=False,
            indent=2,
            sort_keys=True,
        )
        + "\n"
        for name in sorted(SCHEMA_MODELS)
    }


def write_schema_files(output_dir: Path) -> None:
    output_dir.mkdir(parents=True, exist_ok=True)
    rendered = render_schema_files()
    for stale in output_dir.glob("*.json"):
        if stale.name not in rendered:
            stale.unlink()
    for filename, content in rendered.items():
        (output_dir / filename).write_text(content, encoding="utf-8", newline="\n")
