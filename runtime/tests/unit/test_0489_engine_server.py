"""0.4.89 - Engine Server multi-workspace (Issue #22 / F4 do epico #13)."""

from __future__ import annotations

import asyncio
import json
import os
import subprocess
import threading
import time
import urllib.request
import warnings
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

warnings.filterwarnings(
    "ignore",
    message="Using `httpx` with `starlette.testclient` is deprecated",
)

from starlette.testclient import TestClient
from typer.main import get_command
from typer.testing import CliRunner

from orchestrator_runtime import cli
from orchestrator_runtime.config import load_config
from orchestrator_runtime.events import EventType, RuntimeEvent
from orchestrator_runtime.server.app import create_app
from orchestrator_runtime.server.host import EngineHost
from orchestrator_runtime.tasks.models import TaskRecord
from orchestrator_runtime.tasks.state_machine import TaskState


ROOT = Path(__file__).resolve().parents[3]


def _workspace(tmp_path: Path, name: str) -> Path:
    root = tmp_path / name
    (root / ".orchestrator" / "runtime").mkdir(parents=True)
    return root


def _token(registration) -> str:
    return json.loads(registration.token_path.read_text(encoding="utf-8"))["token"]


def _headers(workspace_id: str, token: str) -> dict[str, str]:
    return {
        "Authorization": f"Bearer {token}",
        "X-Orchestrator-Workspace": workspace_id,
    }


def test_server_command_is_additive_and_preserves_run_surface() -> None:
    commands = get_command(cli.app).commands

    assert {"run", "mcp", "server"} <= set(commands)
    server_options = {
        option
        for parameter in commands["server"].params
        for option in getattr(parameter, "opts", [])
    }
    run_options = {
        option
        for parameter in commands["run"].params
        for option in getattr(parameter, "opts", [])
    }
    assert {"--workspace", "--port", "--pipe"} <= server_options
    assert {"--prompt", "--project", "--json", "--fake-agents"} <= run_options


def test_run_command_keeps_direct_task_service_behavior(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    calls: list[tuple[str, dict[str, Any]]] = []

    class Service:
        async def run_prompt(self, prompt: str, **kwargs: Any) -> TaskRecord:
            calls.append((prompt, kwargs))
            return TaskRecord(
                prompt=prompt,
                project_path=str(tmp_path),
                status=TaskState.COMPLETED,
            )

        def join_background(self) -> int:
            return 0

        def auth_blockers(self, _task_id: str) -> list[dict[str, Any]]:
            return []

    monkeypatch.setattr(cli, "build_service", lambda *args, **kwargs: Service())

    result = CliRunner().invoke(
        cli.app,
        ["run", "--prompt", "comportamento legado", "--project", str(tmp_path), "--json"],
    )

    assert result.exit_code == 0, result.output
    assert calls == [
        (
            "comportamento legado",
            {
                "profile": "balanced",
                "max_iterations": None,
                "timeout": None,
                "planner": None,
                "executor": None,
                "validator": None,
                "dry_run": False,
                "scope": [],
            },
        )
    ]


def test_mcp_serve_still_delegates_to_existing_server(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    from orchestrator_runtime.mcp import server as mcp_server

    calls: list[dict[str, Any]] = []
    monkeypatch.setattr(mcp_server, "serve", lambda **kwargs: calls.append(kwargs))

    result = CliRunner().invoke(
        cli.app,
        [
            "mcp",
            "serve",
            "--transport",
            "stdio",
            "--project",
            str(tmp_path),
        ],
    )

    assert result.exit_code == 0, result.output
    assert calls == [
        {
            "transport": "stdio",
            "host": "127.0.0.1",
            "port": 8765,
            "workspace": tmp_path,
            "fake_agents": None,
        }
    ]


def test_server_command_calls_new_host_without_using_help(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    import orchestrator_runtime.server as engine_server

    workspace = _workspace(tmp_path, "cli-workspace")
    calls: list[dict[str, Any]] = []
    monkeypatch.setattr(engine_server, "serve", lambda **kwargs: calls.append(kwargs))

    result = CliRunner().invoke(
        cli.app,
        ["server", "--workspace", str(workspace), "--port", "9123"],
    )

    assert result.exit_code == 0, result.output
    assert calls == [
        {
            "workspaces": [workspace],
            "port": 9123,
            "pipe": None,
        }
    ]


def test_named_pipe_option_is_reserved_with_actionable_error(tmp_path: Path) -> None:
    workspace = _workspace(tmp_path, "pipe")

    result = CliRunner().invoke(
        cli.app,
        ["server", "--workspace", str(workspace), "--pipe", "orch-test"],
    )

    assert result.exit_code == 2
    assert "reservado" in result.output
    assert "--port" in result.output


def test_engine_server_limits_have_defaults_and_policy_overrides(tmp_path: Path) -> None:
    workspace = _workspace(tmp_path, "config")

    defaults = load_config(workspace, fake_agents=True)
    assert defaults.limits.engine_server_global_max_parallel_tasks == 4
    assert defaults.limits.engine_server_idle_timeout_seconds == 1800

    config_dir = workspace / ".orchestrator" / "config"
    config_dir.mkdir(parents=True)
    (config_dir / "policies.json").write_text(
        json.dumps(
            {
                "engine_server_global_max_parallel_tasks": 7,
                "engine_server_idle_timeout_seconds": 45,
            }
        ),
        encoding="utf-8",
    )
    configured = load_config(workspace, fake_agents=True)

    assert configured.limits.engine_server_global_max_parallel_tasks == 7
    assert configured.limits.engine_server_idle_timeout_seconds == 45


def test_workspace_token_cannot_command_another_workspace(tmp_path: Path) -> None:
    workspace_a = _workspace(tmp_path, "a")
    workspace_b = _workspace(tmp_path, "b")
    host = EngineHost(global_max_parallel_tasks=2, idle_timeout_seconds=60)
    registration_a = host.register_workspace(workspace_a)
    registration_b = host.register_workspace(workspace_b)

    with TestClient(create_app(host)) as client:
        denied = client.get(
            "/v1/tasks",
            headers=_headers(registration_b.workspace.id, _token(registration_a)),
        )
        allowed = client.get(
            "/v1/tasks",
            headers=_headers(registration_b.workspace.id, _token(registration_b)),
        )

    host.close()
    assert denied.status_code == 403
    assert denied.json()["error"] == "workspace_token_scope_mismatch"
    assert allowed.status_code == 200


def test_workspace_token_cannot_issue_global_shutdown(tmp_path: Path) -> None:
    host = EngineHost(global_max_parallel_tasks=1, idle_timeout_seconds=60)
    registration = host.register_workspace(_workspace(tmp_path, "shutdown"))
    workspace_token = _token(registration)
    control_path = registration.control_token_path
    assert control_path is not None
    control_token = json.loads(control_path.read_text(encoding="utf-8"))["token"]

    with TestClient(create_app(host)) as client:
        denied = client.post(
            "/v1/shutdown",
            headers={"X-Orchestrator-Control-Token": workspace_token},
        )
        accepted = client.post(
            "/v1/shutdown",
            headers={"X-Orchestrator-Control-Token": control_token},
        )

    assert denied.status_code == 403
    assert accepted.status_code == 202
    assert host.shutdown_requested
    host.close()


def test_token_file_is_private_and_each_workspace_owns_a_database(tmp_path: Path) -> None:
    host = EngineHost(global_max_parallel_tasks=2, idle_timeout_seconds=60)
    registration_a = host.register_workspace(_workspace(tmp_path, "a"))
    registration_b = host.register_workspace(_workspace(tmp_path, "b"))

    runtime_a = host.runtime(registration_a.workspace.id)
    runtime_b = host.runtime(registration_b.workspace.id)

    assert registration_a.token_path != registration_b.token_path
    assert _token(registration_a) != _token(registration_b)
    assert host.token_file_is_restricted(registration_a.token_path)
    assert host.token_file_is_restricted(registration_b.token_path)
    assert runtime_a.service.config.db_path != runtime_b.service.config.db_path
    assert runtime_a.service.repo._Session.kw["bind"] is not runtime_b.service.repo._Session.kw["bind"]
    host.close()


class _FakeService:
    def __init__(
        self,
        path: Path,
        *,
        tracker: "_ConcurrencyTracker",
        workspace_limit: int,
        fail: bool = False,
    ) -> None:
        self.config = SimpleNamespace(
            project_path=path,
            db_path=path / ".orchestrator" / "data" / "orchestrator.db",
            limits=SimpleNamespace(max_parallel_tasks=workspace_limit),
        )
        self.tracker = tracker
        self.fail = fail
        self.background_submit = None

    def set_background_submit(self, callback) -> None:
        self.background_submit = callback

    async def run_task(self, task_id: str) -> SimpleNamespace:
        self.tracker.enter(self.config.project_path.name, task_id)
        try:
            if self.fail:
                raise RuntimeError(f"crash:{self.config.project_path.name}")
            await asyncio.to_thread(self.tracker.release.wait)
            return SimpleNamespace(id=task_id, status=TaskState.COMPLETED)
        finally:
            self.tracker.leave(self.config.project_path.name, task_id)


class _ConcurrencyTracker:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.release = threading.Event()
        self.two_active = threading.Event()
        self.active = 0
        self.active_by_workspace: dict[str, int] = {}
        self.max_active = 0
        self.max_by_workspace: dict[str, int] = {}
        self.completed: list[str] = []

    def enter(self, workspace: str, task_id: str) -> None:
        with self.lock:
            self.active += 1
            self.active_by_workspace[workspace] = self.active_by_workspace.get(workspace, 0) + 1
            self.max_active = max(self.max_active, self.active)
            self.max_by_workspace[workspace] = max(
                self.max_by_workspace.get(workspace, 0),
                self.active_by_workspace[workspace],
            )
            if self.active >= 2:
                self.two_active.set()

    def leave(self, workspace: str, task_id: str) -> None:
        with self.lock:
            self.active -= 1
            self.active_by_workspace[workspace] -= 1
            self.completed.append(task_id)


def test_scheduler_respects_global_ceiling_and_workspace_quota(tmp_path: Path) -> None:
    tracker = _ConcurrencyTracker()

    def factory(path: Path, background_submit=None):
        service = _FakeService(path, tracker=tracker, workspace_limit=1)
        service.set_background_submit(background_submit)
        return service

    host = EngineHost(
        global_max_parallel_tasks=2,
        idle_timeout_seconds=60,
        service_factory=factory,
    )
    registration_a = host.register_workspace(_workspace(tmp_path, "a"))
    registration_b = host.register_workspace(_workspace(tmp_path, "b"))

    host.schedule(registration_a.workspace.id, "a-1")
    host.schedule(registration_a.workspace.id, "a-2")
    host.schedule(registration_b.workspace.id, "b-1")

    assert tracker.two_active.wait(2), host.activity_snapshot()
    assert tracker.max_active == 2
    assert tracker.max_by_workspace == {"a": 1, "b": 1}

    tracker.release.set()
    assert host.wait_for_idle(3)
    assert sorted(tracker.completed) == ["a-1", "a-2", "b-1"]
    host.close()


def test_workspace_crash_isolated_and_other_workspace_keeps_running(tmp_path: Path) -> None:
    tracker = _ConcurrencyTracker()
    tracker.release.set()

    def factory(path: Path, background_submit=None):
        service = _FakeService(
            path,
            tracker=tracker,
            workspace_limit=1,
            fail=path.name == "broken",
        )
        service.set_background_submit(background_submit)
        return service

    host = EngineHost(
        global_max_parallel_tasks=2,
        idle_timeout_seconds=60,
        service_factory=factory,
    )
    broken = host.register_workspace(_workspace(tmp_path, "broken"))
    healthy = host.register_workspace(_workspace(tmp_path, "healthy"))

    host.schedule(broken.workspace.id, "broken-task")
    assert host.wait_for_idle(2)
    host.schedule(healthy.workspace.id, "healthy-task")
    assert host.wait_for_idle(2)

    assert "crash:broken" in (host.runtime(broken.workspace.id).last_error or "")
    assert "healthy-task" in tracker.completed
    assert host.dispatcher_alive
    host.close()


def test_websocket_replays_then_streams_new_event_via_subscribe(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    host = EngineHost(global_max_parallel_tasks=2, idle_timeout_seconds=60)
    registration = host.register_workspace(_workspace(tmp_path, "stream"))
    runtime = host.runtime(registration.workspace.id)
    first = runtime.service.bus.emit(
        RuntimeEvent(
            type=EventType.TEST_STARTED,
            data={"summary": "durable-before-connect"},
        )
    )
    calls: list[int] = []
    original_subscribe = runtime.service.subscribe

    def recording_subscribe(since_sequence: int = 0, **kwargs: Any):
        calls.append(since_sequence)
        return original_subscribe(since_sequence, **kwargs)

    monkeypatch.setattr(runtime.service, "subscribe", recording_subscribe)

    with TestClient(create_app(host)) as client:
        with client.websocket_connect(
            "/v1/events?since_sequence=0",
            headers=_headers(registration.workspace.id, _token(registration)),
        ) as websocket:
            replayed = websocket.receive_json()
            second = runtime.service.bus.emit(
                RuntimeEvent(
                    type=EventType.TEST_COMPLETED,
                    data={"summary": "live-after-connect"},
                )
            )
            streamed = websocket.receive_json()

    assert replayed["id"] == first.id
    assert replayed["sequence"] == first.sequence
    assert streamed["id"] == second.id
    assert streamed["sequence"] == second.sequence
    assert calls[0] == 0
    assert first.sequence in calls
    host.close()


def test_idle_shutdown_never_fires_while_work_is_running(tmp_path: Path) -> None:
    tracker = _ConcurrencyTracker()

    def factory(path: Path, background_submit=None):
        service = _FakeService(path, tracker=tracker, workspace_limit=1)
        service.set_background_submit(background_submit)
        return service

    host = EngineHost(
        global_max_parallel_tasks=1,
        idle_timeout_seconds=0.05,
        service_factory=factory,
    )
    registration = host.register_workspace(_workspace(tmp_path, "idle"))
    host.schedule(registration.workspace.id, "long-task")
    deadline = time.monotonic() + 2
    while tracker.active == 0 and time.monotonic() < deadline:
        time.sleep(0.01)

    time.sleep(0.08)
    assert not host.idle_shutdown_due()

    tracker.release.set()
    assert host.wait_for_idle(2)
    time.sleep(0.08)
    assert host.idle_shutdown_due()
    host.close()


def test_real_server_binds_loopback_serves_http_and_stops_explicitly(tmp_path: Path) -> None:
    workspace = _workspace(tmp_path, "real-server")
    config_dir = workspace / ".orchestrator" / "config"
    config_dir.mkdir(parents=True)
    (config_dir / "policies.json").write_text(
        json.dumps(
            {
                "engine_server_global_max_parallel_tasks": 2,
                "engine_server_idle_timeout_seconds": 30,
            }
        ),
        encoding="utf-8",
    )
    token_path = workspace / ".orchestrator" / "runtime" / "engine-server.json"
    control_path = workspace / ".orchestrator" / "runtime" / "engine-server-control.json"
    process = subprocess.Popen(
        [
            "node",
            str(ROOT / "bin" / "orchestrator.js"),
            "server",
            "--workspace",
            str(workspace),
            "--port",
            "0",
        ],
        cwd=tmp_path,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    try:
        deadline = time.monotonic() + 10
        while not token_path.is_file() and time.monotonic() < deadline:
            if process.poll() is not None:
                break
            time.sleep(0.05)
        assert token_path.is_file(), process.communicate(timeout=2)
        token_data = json.loads(token_path.read_text(encoding="utf-8"))
        endpoint = token_data["endpoint"]
        assert endpoint.startswith("http://127.0.0.1:")

        with urllib.request.urlopen(f"{endpoint}/v1/engine", timeout=5) as response:
            health = json.loads(response.read().decode("utf-8"))
        assert health["handshake"]["runtime_version"]
        assert "multi_workspace" in health["handshake"]["capabilities"]

        control_token = json.loads(control_path.read_text(encoding="utf-8"))["token"]
        request = urllib.request.Request(
            f"{endpoint}/v1/shutdown",
            data=b"{}",
            method="POST",
            headers={"X-Orchestrator-Control-Token": control_token},
        )
        with urllib.request.urlopen(request, timeout=5) as response:
            assert response.status == 202
        assert process.wait(timeout=10) == 0
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)


@pytest.mark.skipif(os.name != "nt", reason="ACL integration is Windows-specific")
def test_private_token_file_has_no_inherited_windows_acl(tmp_path: Path) -> None:
    host = EngineHost(global_max_parallel_tasks=1, idle_timeout_seconds=60)
    registration = host.register_workspace(_workspace(tmp_path, "acl"))

    acl = host.token_file_acl(registration.token_path)

    assert acl["restricted"] is True
    assert acl["inherited_entries"] == []
    host.close()
