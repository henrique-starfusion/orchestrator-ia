"""Bootstrap do transporte TCP do Engine Server."""

from __future__ import annotations

import asyncio
import socket
from pathlib import Path

import uvicorn

from orchestrator_runtime.config import load_config
from orchestrator_runtime.server.app import create_app
from orchestrator_runtime.server.host import EngineHost


def serve(
    *,
    workspaces: list[Path] | None = None,
    port: int | None = None,
    pipe: str | None = None,
) -> None:
    """Serve HTTP/WS em loopback; named pipe permanece adapter futuro."""
    if pipe:
        raise ValueError(
            "--pipe esta reservado para transporte futuro; use --port no Engine Server atual"
        )
    roots = [Path(path).resolve() for path in (workspaces or [Path.cwd()])]
    config = load_config(roots[0])
    host = EngineHost(
        global_max_parallel_tasks=config.limits.engine_server_global_max_parallel_tasks,
        idle_timeout_seconds=config.limits.engine_server_idle_timeout_seconds,
    )
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind(("127.0.0.1", int(8766 if port is None else port)))
    listener.listen(128)
    actual_port = int(listener.getsockname()[1])
    host.publish_endpoint(f"http://127.0.0.1:{actual_port}")
    try:
        for root in roots:
            host.register_workspace(root)
    except Exception:
        listener.close()
        host.close(force=True)
        raise

    async def run() -> None:
        server = uvicorn.Server(
            uvicorn.Config(
                create_app(host),
                host="127.0.0.1",
                port=actual_port,
                log_level="info",
                access_log=False,
            )
        )

        async def monitor_lifecycle() -> None:
            while not server.should_exit:
                if host.shutdown_requested or host.idle_shutdown_due():
                    server.should_exit = True
                    return
                await asyncio.sleep(0.25)

        monitor = asyncio.create_task(monitor_lifecycle())
        try:
            await server.serve(sockets=[listener])
        finally:
            monitor.cancel()
            await asyncio.gather(monitor, return_exceptions=True)
            host.close(force=True)

    asyncio.run(run())
