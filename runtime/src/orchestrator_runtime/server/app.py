"""Aplicacao HTTP/WebSocket fina sobre :class:`EngineHost`."""

from __future__ import annotations

import asyncio
from typing import Any

from pydantic import BaseModel, Field, ValidationError
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse
from starlette.routing import Route, WebSocketRoute
from starlette.websockets import WebSocket, WebSocketDisconnect

from orchestrator_runtime import __version__
from orchestrator_runtime.diagnostics import code_fingerprint
from orchestrator_runtime.errors import TaskNotFoundError
from orchestrator_runtime.protocol import Handshake
from orchestrator_runtime.server.host import (
    EngineHost,
    WorkspaceAuthenticationError,
    WorkspaceOperationError,
)


class TaskRequest(BaseModel):
    objective: str = Field(min_length=1, max_length=100_000)
    profile: str = "balanced"
    maximum_iterations: int | None = None
    maximum_duration_seconds: int | None = None
    planner: str | None = None
    executor: str | None = None
    validator: str | None = None
    dry_run: bool = False
    scope: list[str] = Field(default_factory=list)


def _bearer(headers) -> str | None:  # noqa: ANN001
    value = headers.get("authorization", "")
    prefix = "Bearer "
    return value[len(prefix) :].strip() if value.startswith(prefix) else None


def _runtime_for_request(host: EngineHost, request: Request):
    return host.authenticate(
        request.headers.get("x-orchestrator-workspace", ""),
        _bearer(request.headers),
    )


def _error_response(exc: Exception) -> JSONResponse:
    if isinstance(exc, WorkspaceAuthenticationError):
        return JSONResponse({"error": exc.code}, status_code=403)
    if isinstance(exc, ValidationError):
        return JSONResponse({"error": "invalid_request", "details": exc.errors()}, status_code=422)
    if isinstance(exc, WorkspaceOperationError):
        if isinstance(exc.cause, TaskNotFoundError):
            return JSONResponse({"error": "task_not_found"}, status_code=404)
        return JSONResponse(
            {
                "error": "workspace_operation_failed",
                "workspace_id": exc.workspace_id,
                "detail": str(exc.cause),
            },
            status_code=500,
        )
    if isinstance(exc, (KeyError, ValueError)):
        return JSONResponse({"error": "invalid_request", "detail": str(exc)}, status_code=400)
    return JSONResponse({"error": "engine_error", "detail": str(exc)}, status_code=500)


def create_app(host: EngineHost) -> Starlette:
    async def engine_info(_request: Request) -> JSONResponse:
        fingerprint = code_fingerprint()
        handshake = Handshake(
            runtime_version=__version__,
            code_fingerprint=fingerprint["sha256_16"],
            capabilities=[
                "http",
                "websocket",
                "multi_workspace",
                "workspace_scoped_tokens",
                "durable_event_replay",
            ],
        )
        return JSONResponse(
            {
                "handshake": handshake.model_dump(mode="json"),
                "activity": host.activity_snapshot(),
            }
        )

    async def register_workspace(request: Request) -> JSONResponse:
        try:
            payload = await request.json()
            registration = host.register_workspace(payload["path"])
            return JSONResponse(
                {
                    "workspace": registration.workspace.model_dump(mode="json"),
                    "token_file": str(registration.token_path),
                },
                status_code=201,
            )
        except Exception as exc:  # noqa: BLE001 - fronteira HTTP
            return _error_response(exc)

    async def list_workspaces(request: Request) -> JSONResponse:
        try:
            runtime = _runtime_for_request(host, request)
            return JSONResponse(
                {"workspaces": [runtime.workspace.model_dump(mode="json")]}
            )
        except Exception as exc:  # noqa: BLE001
            return _error_response(exc)

    async def create_task(request: Request) -> JSONResponse:
        try:
            runtime = _runtime_for_request(host, request)
            data = TaskRequest.model_validate(await request.json())
            task = host.invoke(
                runtime.workspace.id,
                lambda service: service.create_task(
                    data.objective,
                    profile=data.profile,
                    max_iterations=data.maximum_iterations,
                    timeout=data.maximum_duration_seconds,
                    planner=data.planner,
                    executor=data.executor,
                    validator=data.validator,
                    dry_run=data.dry_run,
                    scope=data.scope,
                ),
            )
            host.schedule(runtime.workspace.id, task.id, name="request")
            return JSONResponse(task.model_dump(mode="json"), status_code=202)
        except Exception as exc:  # noqa: BLE001
            return _error_response(exc)

    async def list_tasks(request: Request) -> JSONResponse:
        try:
            runtime = _runtime_for_request(host, request)
            rows = host.invoke(
                runtime.workspace.id,
                lambda service: service.list_tasks(limit=50),
            )
            return JSONResponse(
                {"tasks": [task.model_dump(mode="json") for task in rows]}
            )
        except Exception as exc:  # noqa: BLE001
            return _error_response(exc)

    async def task_status(request: Request) -> JSONResponse:
        try:
            runtime = _runtime_for_request(host, request)
            status = host.invoke(
                runtime.workspace.id,
                lambda service: service.status(request.path_params["task_id"]),
            )
            return JSONResponse(status)
        except Exception as exc:  # noqa: BLE001
            return _error_response(exc)

    async def cancel_task(request: Request) -> JSONResponse:
        try:
            runtime = _runtime_for_request(host, request)
            payload: dict[str, Any] = await request.json()
            task = host.invoke(
                runtime.workspace.id,
                lambda service: service.cancel(
                    request.path_params["task_id"],
                    reason=str(payload.get("reason") or "cancel requested by Engine Client"),
                ),
            )
            return JSONResponse(task.model_dump(mode="json"))
        except Exception as exc:  # noqa: BLE001
            return _error_response(exc)

    async def replay_events(request: Request) -> JSONResponse:
        try:
            runtime = _runtime_for_request(host, request)
            since = max(0, int(request.query_params.get("since_sequence", "0")))
            events = host.invoke(
                runtime.workspace.id,
                lambda service: service.subscribe(
                    since,
                    workspace_id=runtime.workspace.id,
                    limit=500,
                ),
            )
            return JSONResponse({"events": events})
        except Exception as exc:  # noqa: BLE001
            return _error_response(exc)

    async def shutdown(request: Request) -> JSONResponse:
        try:
            host.authenticate_control(request.headers.get("x-orchestrator-control-token"))
            if not host.request_shutdown():
                return JSONResponse({"error": "work_active"}, status_code=409)
            return JSONResponse({"status": "shutting_down"}, status_code=202)
        except Exception as exc:  # noqa: BLE001
            return _error_response(exc)

    async def websocket_events(websocket: WebSocket) -> None:
        origin = websocket.headers.get("origin")
        if origin and not (
            origin.startswith("vscode-webview://")
            or origin.startswith("http://127.0.0.1")
            or origin.startswith("http://localhost")
        ):
            await websocket.close(code=1008, reason="origin_not_allowed")
            return
        try:
            runtime = host.authenticate(
                websocket.headers.get("x-orchestrator-workspace", ""),
                _bearer(websocket.headers),
            )
        except WorkspaceAuthenticationError as exc:
            await websocket.close(code=1008, reason=exc.code)
            return
        cursor = max(0, int(websocket.query_params.get("since_sequence", "0")))
        await websocket.accept()
        try:
            while not host.shutdown_requested:
                events = await asyncio.to_thread(
                    host.invoke,
                    runtime.workspace.id,
                    lambda service: service.subscribe(
                        cursor,
                        workspace_id=runtime.workspace.id,
                        limit=500,
                    ),
                )
                for event in events:
                    await websocket.send_json(event)
                    cursor = max(cursor, int(event["sequence"]))
                try:
                    message = await asyncio.wait_for(websocket.receive(), timeout=0.05)
                    if message["type"] == "websocket.disconnect":
                        break
                except TimeoutError:
                    pass
        except WebSocketDisconnect:
            pass

    return Starlette(
        routes=[
            Route("/v1/engine", engine_info, methods=["GET"]),
            Route("/v1/workspaces", register_workspace, methods=["POST"]),
            Route("/v1/workspaces", list_workspaces, methods=["GET"]),
            Route("/v1/tasks", create_task, methods=["POST"]),
            Route("/v1/tasks", list_tasks, methods=["GET"]),
            Route("/v1/tasks/{task_id}", task_status, methods=["GET"]),
            Route("/v1/tasks/{task_id}/cancel", cancel_task, methods=["POST"]),
            Route("/v1/events", replay_events, methods=["GET"]),
            Route("/v1/shutdown", shutdown, methods=["POST"]),
            WebSocketRoute("/v1/events", websocket_events),
        ]
    )
