# MCP Integration — Orquestrador IA Multiagente

Status: **runtime Rust por stdio**. Para acesso a modelos, configure o ai-host em `~/.orchestrator-ia/ai-host.env`. MCP por HTTP, `mcp status`, `mcp doctor`, `task create`, `task run` e `cursor configure`, `verify` e `print-config` ainda não estão disponíveis na CLI. Consulte a [referência da CLI](cli-reference.md) para localizar o binário.

## Diagrama

```mermaid
flowchart LR
  User[Usuario no Cursor] --> Front[Modelo do chat\nfront controller]
  Front -->|MCP tools| MCP[orchestrator-ia]
  MCP --> Runtime[Runtime Rust / SQLite]
  Runtime --> Host[ai-host]
  Runtime --> Tests[Testes]
  Runtime --> Docs[Documentation gate]
  MCP -->|status/result| Front
  Front --> User
```

## Servir

```bash
orchestrator mcp serve --transport stdio
orchestrator health
```

`mcp serve` sem `--transport` também usa stdio. As configurações existentes não precisam ser regravadas. Compare `orchestrator version --json` com a ferramenta `orchestrator_handshake` para conferir se o processo MCP usa o mesmo binário.

## Cursor

Em `orchestrator init` / `install` / `update`, o MCP é configurado **por padrão só no projeto** (`.cursor/mcp.json`, `CursorMcpScope=project`). Use `--cursor-mcp-scope user|both` para também gravar `~/.cursor/mcp.json`. Use `--skip-cursor` para pular.

O instalador registra `orchestrator mcp serve` com o projeto do workspace. Para consultar o catálogo de modelos, use `orchestrator agents --json` (equivalente à ferramenta `orchestrator_agents`).

Ver também: [`cursor-front-controller.md`](cursor-front-controller.md), [`mcp-tool-reference.md`](mcp-tool-reference.md).
