# API overview

Status: **implementado** (CLI + MCP + Engine HTTP/WebSocket) · Docker/remoto: **planejado**

| Superfície | Entrada |
|---|---|
| CLI runtime | `orchestrator run` / `task *` |
| MCP stdio/HTTP | `orchestrator mcp serve` |
| Engine HTTP/WebSocket | `orchestrator server --workspace <path> --port <n>` |
| Cursor | `.cursor/mcp.json` → tools acima |

O Engine Server liga somente em `127.0.0.1`. HTTP cobre handshake, registro de
workspace, criação/listagem/status/cancelamento de task, replay de eventos e
shutdown. WebSocket `/v1/events?since_sequence=N` reproduz o sufixo durável e
continua entregando eventos novos.

Rotas de workspace exigem:

```text
Authorization: Bearer <token de .orchestrator/runtime/engine-server.json>
X-Orchestrator-Workspace: <workspace_id>
```

Token tem escopo de um único workspace. Shutdown global usa o token separado de
`engine-server-control.json` e é recusado enquanto existir trabalho ativo.
