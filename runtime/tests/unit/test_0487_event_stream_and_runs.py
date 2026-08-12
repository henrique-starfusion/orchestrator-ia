"""Issue #17: workspace event stream, durable Run, and heartbeat pruning."""

from __future__ import annotations

import json
import sqlite3
import subprocess
import sys
from pathlib import Path

from orchestrator_runtime.config import load_config
from orchestrator_runtime.events import EventType, RuntimeEvent, workspace_id_from_path
from orchestrator_runtime.mcp.tools import OrchestratorMcpTools
from orchestrator_runtime.tasks.models import TaskRecord
from orchestrator_runtime.tasks.repository import TaskRepository
from orchestrator_runtime.tasks.service import TaskService
from orchestrator_runtime.tasks.state_machine import TaskState


ROOT = Path(__file__).resolve().parents[3]
MIGRATION = ROOT / "package" / "migrations" / "event_sequence_0487.py"
PROTOCOL_ROOT = ROOT / "packages" / "protocol"

EXISTING_EVENT_TYPES = {
    "task_created",
    "state_changed",
    "plan_created",
    "routing_decided",
    "agent_started",
    "agent_output",
    "agent_completed",
    "agent_progress",
    "loop_progress",
    "agent_repair",
    "test_started",
    "test_completed",
    "validation_started",
    "validation_completed",
    "correction_requested",
    "documentation_started",
    "documentation_completed",
    "memory_updated",
    # 0.4.88 (Issue #18) — namespace subtask_*: cada estágio do laço vira uma
    # subtarefa encadeada e emite o próprio evento.
    "subtask_created",
    "subtask_ready",
    "subtask_started",
    "subtask_completed",
    "subtask_failed",
    "subtask_skipped",
    "subtask_cancelled",
    "task_completed",
    "task_failed",
    "task_incomplete",
    "task_cancelled",
    "task_queued",
}


def _repo(tmp_path: Path) -> TaskRepository:
    return TaskRepository(str(tmp_path / "orchestrator.db"))


def _event(
    workspace_id: str,
    *,
    event_id: str | None = None,
    event_type: EventType = EventType.AGENT_OUTPUT,
    timestamp: str = "2026-08-12T12:00:00+00:00",
) -> RuntimeEvent:
    values = {
        "workspace_id": workspace_id,
        "type": event_type,
        "timestamp": timestamp,
        "data": {"summary": event_id or event_type.value},
    }
    if event_id is not None:
        values["id"] = event_id
    return RuntimeEvent.model_validate(values)


def test_runtime_event_adds_optional_identity_and_sequence_fields() -> None:
    event = RuntimeEvent(type=EventType.TASK_CREATED)

    assert event.id
    assert event.sequence is None
    assert event.workspace_id is None
    assert event.session_id is None
    assert event.run_id is None
    assert event.task_id is None
    assert event.agent_run_id is None
    assert {item.value for item in EventType} == EXISTING_EVENT_TYPES


def test_sequence_is_gapless_per_workspace_when_events_interleave(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    events = [
        _event("workspace-a", event_id="a-1"),
        _event("workspace-b", event_id="b-1"),
        _event("workspace-a", event_id="a-2"),
        _event("workspace-b", event_id="b-2"),
        _event("workspace-a", event_id="a-3"),
    ]

    persisted = [repo.add_event(event) for event in events]

    assert [event.sequence for event in persisted if event.workspace_id == "workspace-a"] == [1, 2, 3]
    assert [event.sequence for event in persisted if event.workspace_id == "workspace-b"] == [1, 2]
    assert [event["sequence"] for event in repo.subscribe("workspace-a")] == [1, 2, 3]
    assert [event["sequence"] for event in repo.subscribe("workspace-b")] == [1, 2]


def test_subscribe_since_sequence_returns_exactly_missing_events(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    for index in range(1, 6):
        repo.add_event(_event("workspace-a", event_id=f"event-{index}"))

    missing = repo.subscribe("workspace-a", since_sequence=2)

    assert [event["id"] for event in missing] == ["event-3", "event-4", "event-5"]
    assert [event["sequence"] for event in missing] == [3, 4, 5]


def test_reemitting_same_id_is_idempotent_and_does_not_consume_sequence(
    tmp_path: Path,
) -> None:
    repo = _repo(tmp_path)
    original = _event("workspace-a", event_id="stable-id")
    duplicate = original.model_copy(deep=True)

    first = repo.add_event(original)
    second = repo.add_event(duplicate)
    following = repo.add_event(_event("workspace-a", event_id="next-id"))

    assert first.sequence == 1
    assert second.sequence == 1
    assert following.sequence == 2
    assert [event["id"] for event in repo.subscribe("workspace-a")] == [
        "stable-id",
        "next-id",
    ]


def test_event_bus_persists_every_emitted_event_at_the_common_choke_point(
    project: Path,
) -> None:
    service = TaskService(load_config(project, fake_agents=True), verbose=False)
    task = service.create_task("persist bus event")
    event = RuntimeEvent(
        task_id=task.id,
        type=EventType.PLAN_CREATED,
        data={"summary": "bus-only"},
    )

    service.bus.emit(event)

    matching = [
        item
        for item in service.repo.list_events(task.id)
        if item["id"] == event.id
    ]
    assert len(matching) == 1
    assert matching[0]["workspace_id"]
    assert matching[0]["run_id"] == task.id
    assert matching[0]["sequence"] == event.sequence


def test_taskless_bus_event_inherits_service_workspace(project: Path) -> None:
    service = TaskService(load_config(project, fake_agents=True), verbose=False)
    event = RuntimeEvent(
        type=EventType.TEST_STARTED,
        data={"summary": "workspace maintenance"},
    )

    service.bus.emit(event)

    assert event.sequence == 1
    assert event.workspace_id
    assert event.task_id is None
    assert event.run_id is None
    assert [item["id"] for item in service.subscribe()] == [event.id]


def test_mcp_events_replays_from_workspace_sequence(project: Path) -> None:
    tools = OrchestratorMcpTools(
        default_workspace=project,
        fake_agents=True,
        verbose=False,
    )
    service = tools._service()
    task = service.create_task("mcp event replay")
    first = RuntimeEvent(
        task_id=task.id,
        type=EventType.AGENT_OUTPUT,
        data={"summary": "first"},
    )
    second = RuntimeEvent(
        task_id=task.id,
        type=EventType.AGENT_OUTPUT,
        data={"summary": "second"},
    )
    service.bus.emit(first)
    service.bus.emit(second)

    replay = tools.events(
        {
            "task_id": task.id,
            "since_sequence": first.sequence,
            "limit": 100,
        }
    )

    assert [event["id"] for event in replay["events"]] == [second.id]
    assert [event["sequence"] for event in replay["events"]] == [second.sequence]
    assert replay["next_sequence"] == second.sequence


def test_task_create_and_transition_persist_default_run(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    task = TaskRecord(prompt="run entity", project_path=str(tmp_path))

    repo.create(task)
    created = repo.get_run(task.id)
    assert created is not None
    assert created.id == task.id
    assert created.task_ids == [task.id]
    assert created.status == TaskState.RECEIVED.value
    assert created.workspace_id

    repo.transition(task, TaskState.COMPLETED, reason="done")

    completed = repo.get_run(task.id)
    assert completed is not None
    assert completed.status == TaskState.COMPLETED.value
    assert completed.finished_at is not None


def test_terminal_pruning_keeps_timeline_events_and_heartbeat_audit(
    tmp_path: Path,
) -> None:
    repo = _repo(tmp_path)
    task = TaskRecord(prompt="prune", project_path=str(tmp_path))
    repo.create(task)
    protected = [
        EventType.VALIDATION_STARTED,
        EventType.VALIDATION_COMPLETED,
        EventType.AGENT_REPAIR,
        EventType.TASK_CREATED,
        EventType.TASK_COMPLETED,
    ]
    repo.add_event(RuntimeEvent(task_id=task.id, type=EventType.STATE_CHANGED))
    for event_type in protected:
        repo.add_event(RuntimeEvent(task_id=task.id, type=event_type))
    for seconds in (0, 2, 9):
        repo.add_event(
            RuntimeEvent(
                task_id=task.id,
                type=EventType.AGENT_PROGRESS,
                timestamp=f"2026-08-12T12:00:{seconds:02d}+00:00",
            )
        )
    for seconds in (1, 6):
        repo.add_event(
            RuntimeEvent(
                task_id=task.id,
                type=EventType.LOOP_PROGRESS,
                timestamp=f"2026-08-12T12:01:{seconds:02d}+00:00",
            )
        )

    repo.transition(task, TaskState.COMPLETED, reason="terminal")
    events = repo.list_events(task.id)

    event_types = [event["type"] for event in events]
    for event_type in protected:
        assert event_types.count(event_type.value) == 1
    assert event_types.count(EventType.STATE_CHANGED.value) == 2

    summaries = {
        event["type"]: event["data"]
        for event in events
        if event["type"] in {
            EventType.AGENT_PROGRESS.value,
            EventType.LOOP_PROGRESS.value,
        }
    }
    assert summaries[EventType.AGENT_PROGRESS.value]["pruned_count"] == 3
    assert summaries[EventType.AGENT_PROGRESS.value]["max_interval_seconds"] == 7.0
    assert summaries[EventType.LOOP_PROGRESS.value]["pruned_count"] == 2
    assert summaries[EventType.LOOP_PROGRESS.value]["max_interval_seconds"] == 5.0


def _create_legacy_event_database(path: Path) -> None:
    with sqlite3.connect(path) as connection:
        connection.executescript(
            """
            CREATE TABLE tasks (
                id VARCHAR(32) PRIMARY KEY,
                project_path TEXT NOT NULL
            );
            CREATE TABLE task_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id VARCHAR(32) NOT NULL,
                timestamp VARCHAR(64) NOT NULL,
                type VARCHAR(64) NOT NULL,
                role VARCHAR(64),
                agent VARCHAR(64),
                data_json TEXT DEFAULT '{}'
            );
            INSERT INTO tasks(id, project_path) VALUES
                ('task-a', 'C:/workspace/a'),
                ('task-b', 'C:/workspace/b');
            INSERT INTO task_events(task_id, timestamp, type, data_json) VALUES
                ('task-a', '2026-08-12T12:00:00+00:00', 'task_created', '{}'),
                ('task-b', '2026-08-12T12:00:01+00:00', 'task_created', '{}'),
                ('task-a', '2026-08-12T12:00:02+00:00', 'state_changed', '{}'),
                ('task-b', '2026-08-12T12:00:03+00:00', 'state_changed', '{}');
            """
        )


def _columns(path: Path) -> list[tuple]:
    with sqlite3.connect(path) as connection:
        return connection.execute("PRAGMA table_info(task_events)").fetchall()


def _legacy_rows(path: Path) -> list[tuple]:
    with sqlite3.connect(path) as connection:
        return connection.execute(
            "SELECT id, task_id, timestamp, type, role, agent, data_json "
            "FROM task_events ORDER BY id"
        ).fetchall()


def test_event_sequence_migration_round_trip_restores_original_database(
    tmp_path: Path,
) -> None:
    database = tmp_path / "legacy.db"
    _create_legacy_event_database(database)
    original_columns = _columns(database)
    original_rows = _legacy_rows(database)

    subprocess.run(
        [sys.executable, str(MIGRATION), "--database", str(database), "--direction", "up"],
        check=True,
        cwd=ROOT,
    )
    with sqlite3.connect(database) as connection:
        migrated = connection.execute(
            "SELECT workspace_id, sequence FROM task_events ORDER BY id"
        ).fetchall()
    assert migrated == [
        (workspace_id_from_path("C:/workspace/a"), 1),
        (workspace_id_from_path("C:/workspace/b"), 1),
        (workspace_id_from_path("C:/workspace/a"), 2),
        (workspace_id_from_path("C:/workspace/b"), 2),
    ]

    subprocess.run(
        [sys.executable, str(MIGRATION), "--database", str(database), "--direction", "down"],
        check=True,
        cwd=ROOT,
    )

    assert _columns(database) == original_columns
    assert _legacy_rows(database) == original_rows


def test_committed_event_protocol_exposes_new_optional_fields() -> None:
    schema = json.loads((PROTOCOL_ROOT / "schemas" / "event.json").read_text(encoding="utf-8"))
    source = (PROTOCOL_ROOT / "src" / "event.ts").read_text(encoding="utf-8")

    properties = schema["properties"]
    assert {
        "id",
        "sequence",
        "workspace_id",
        "session_id",
        "run_id",
        "task_id",
        "agent_run_id",
    } <= set(properties)
    assert "task_id" not in schema["required"]
    assert set(schema["$defs"]["EventType"]["enum"]) == EXISTING_EVENT_TYPES
    assert "sequence?:" in source
    assert "workspace_id?:" in source
    assert "run_id?:" in source
