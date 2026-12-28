"""Issue #16: canonical Pydantic -> JSON Schema -> TypeScript protocol."""

from __future__ import annotations

import json
from pathlib import Path

from orchestrator_runtime.events import RuntimeEvent
from orchestrator_runtime.mcp.server import create_fastmcp_server
from orchestrator_runtime.mcp.tools import OrchestratorMcpTools
from orchestrator_runtime.protocol import (
    PROTOCOL_VERSION,
    Message,
    SCHEMA_MODELS,
    Session,
    render_schema_files,
)
from orchestrator_runtime.tasks.models import TaskRecord
from orchestrator_runtime.tasks.repository import TaskRepository


ROOT = Path(__file__).resolve().parents[3]
PROTOCOL_ROOT = ROOT / "packages" / "protocol"

EXPECTED_ENTITIES = {
    "agent_run",
    "approval",
    "artifact",
    "diagnostic",
    "diff",
    "event",
    "file_change",
    "handshake",
    "iteration",
    "memory",
    "message",
    "plan",
    "routing_decision",
    "run",
    "session",
    "subtask",
    "task",
    "test_run",
    "validation_issue",
    "validation_round",
    "workspace",
    "worktree",
}


def _fixture(name: str) -> dict:
    path = PROTOCOL_ROOT / "fixtures" / f"{name}.valid.json"
    return json.loads(path.read_text(encoding="utf-8"))


def test_protocol_registry_covers_every_issue_entity() -> None:
    assert set(SCHEMA_MODELS) == EXPECTED_ENTITIES
    assert PROTOCOL_VERSION == "1.0.0"


def test_committed_schemas_match_canonical_pydantic_models() -> None:
    expected = render_schema_files()
    schema_dir = PROTOCOL_ROOT / "schemas"
    actual_names = (
        {path.name for path in schema_dir.glob("*.json")}
        if schema_dir.is_dir()
        else set()
    )
    assert actual_names == set(expected), (
        "committed protocol schema set diverged; run "
        "npm --prefix packages/protocol run generate"
    )
    for filename, content in expected.items():
        assert (schema_dir / filename).read_text(encoding="utf-8") == content, (
            f"{filename} diverged from its Pydantic model; run "
            "npm --prefix packages/protocol run generate"
        )


def test_shared_fixtures_validate_with_python_models() -> None:
    event = RuntimeEvent.model_validate(_fixture("event"))
    task = TaskRecord.model_validate(_fixture("task"))
    assert event.task_id == task.id
    assert event.type.value == "task_created"


def test_session_and_message_are_persisted_by_engine_repository(project: Path) -> None:
    repo = TaskRepository(str(project / ".orchestrator" / "data" / "orchestrator.db"))
    session = Session(
        workspace_id="workspace-fixture",
        title="Protocol fixture conversation",
    )
    message = Message(
        session_id=session.id,
        role="user",
        content="Implement Issue #16",
    )

    repo.save_session(session)
    repo.save_message(message)

    assert repo.get_session(session.id) == session
    assert repo.list_sessions("workspace-fixture") == [session]
    assert repo.list_messages(session.id) == [message]


def test_protocol_version_is_present_in_handshake(project: Path) -> None:
    tools = OrchestratorMcpTools(
        default_workspace=project,
        fake_agents=True,
        verbose=False,
    )
    handshake = tools.handshake()
    health = tools.health()

    assert handshake["protocol_version"] == PROTOCOL_VERSION
    assert health["handshake"] == handshake
    assert health["handshake"]["protocol_version"] == "1.0.0"


async def test_versioned_handshake_is_registered_as_mcp_tool(project: Path) -> None:
    server, _tools = create_fastmcp_server(project, fake_agents=True)
    names = {tool.name for tool in await server.list_tools()}
    assert "orchestrator_handshake" in names
