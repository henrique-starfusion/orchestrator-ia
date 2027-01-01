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

## Acompanhar tarefas pelo MCP

Envie `scope: ["src/auth", "docs"]` em `orchestrator_run` para declarar os caminhos que a tarefa pode alterar. `orchestrator_status` e `orchestrator_result` mostram o escopo efetivo em `scope` e a origem em `scope_origin` (`declared`, `inferred` ou `unknown`). As ferramentas de edição recusam escritas cujo caminho resolvido esteja fora do escopo declarado. O shell não é bloqueado nem revertido, mas o runtime avisa sobre desvios detectados pelo Git. Citar ou exigir um caminho no objetivo não amplia o escopo: declare-o em `scope` ou encaminhe a aprovação do usuário quando a tarefa perguntar. No runtime Rust, com `max_parallel_tasks` maior que `1`, escopos declarados disjuntos podem executar ao mesmo tempo. Consulte `wait_reason` em `orchestrator_status` para distinguir teto do projeto (`project_limit`), conflito de escopo (`scope_overlap`), falta de escopo declarado (`undeclared_scope`) e teto global (`global_limit`). Durante os testes, `test_suites` indica espera pela trava de suítes do projeto e `neighbor_writing` indica espera pela vizinha antes de repetir uma suíte. O campo `blocked_by` identifica a outra tarefa quando conhecida.

Após `orchestrator_run`, chame `orchestrator_status` com `task_id` e `wait_seconds: 50`. Na chamada seguinte, envie também o `cursor` devolvido para não perder mudanças entre consultas. Não faça consultas em sequência sem espera.

`wait_seconds` aceita inteiros de 0 a 50 (padrão 0). A espera termina quando muda o estado, o estágio ou a volta, quando a tarefa para ou pede uma resposta, ou quando o prazo acaba. Sinais de vida e passos comuns não encerram a espera. Com espera ou cursor, a resposta é curta; use `details: true` para incluir a cadeia e os últimos passos. Sem esses parâmetros, a resposta mantém o formato anterior.

Em `WAITING_FOR_USER`, se `resume_pending` for verdadeiro, a resposta já foi recebida: continue acompanhando com `orchestrator_status`, sem pedir que o usuário responda novamente. Caso contrário, mostre a pergunta e as opções recebidas de `orchestrator_status` ou `orchestrator_result`. Para decisões de escopo, mostre também `scope_paths`. A decisão é do usuário: não escolha nem envie uma opção por ele. Encaminhe somente a resposta que ele der usando `orchestrator_message`.

Se `orchestrator_run` informar em `warning` que a tarefa pode cair com a sessão, use `orchestrator_resume` caso isso aconteça.

## Cursor

Em `orchestrator init` / `install` / `update`, o MCP é configurado **por padrão só no projeto** (`.cursor/mcp.json`, `CursorMcpScope=project`). Use `--cursor-mcp-scope user|both` para também gravar `~/.cursor/mcp.json`. Use `--skip-cursor` para pular.

O instalador registra `orchestrator mcp serve` com o projeto do workspace. Para consultar o catálogo de modelos, use `orchestrator agents --json` (equivalente à ferramenta `orchestrator_agents`).

Ver também: [`cursor-front-controller.md`](cursor-front-controller.md), [`mcp-tool-reference.md`](mcp-tool-reference.md).
