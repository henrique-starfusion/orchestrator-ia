---
name: platform-patterns
description: Skill obrigatória e PRIMEIRA a carregar em QUALQUER tarefa neste repositório — implementar, refatorar, corrigir, revisar, testar, configurar ou documentar. Consolida o produto orquestrador: runtime Python, CLI Node, servidor MCP, instalador PowerShell, protocolo canônico, template da frota, duas suítes de teste independentes e bump conjunto de versão. Carregue mesmo que a tarefa pareça pequena; depois carregue a rule da camada.
---

# platform-patterns

## 1. Obrigatória primeiro

Carregue esta skill **antes** de qualquer trabalho neste repositório, mesmo em
tarefa pequena. Depois carregue a **rule da camada** que a tarefa toca (tabela
da seção 3). Esta skill é o mapa; a rule é a restrição executável.

## 2. O que é este repositório

`bootstrap-agents` é **ao mesmo tempo** duas coisas (`docs/repo-layout.md:3-6`):

1. o **pacote de distribuição** `@starfusion/orchestrator`;
2. um **workspace dogfood** — instalação local em `.orchestrator/`, ignorada
   pelo git (`docs/repo-layout.md:6`, `docs/repo-layout.md:58`).

Consequência prática: quase toda mudança tem duas faces — o que vai para o
pacote e o que a instalação local passa a ver. Ver seção 8.

## 3. Camadas e dono

Mapa de componentes em `docs/arquitetura.md:5-81`.

| Pasta / arquivo | Papel | Agente | Rule |
|---|---|---|---|
| `bin/orchestrator.js` | Wrapper Node, único binário do npm; roteia para instalador ou runtime (`docs/arquitetura.md:83-90`) | `cli_node_engineer` | `quality_and_security.mdc` |
| `runtime/src/orchestrator_runtime/` | Engine Python — `tasks/service.py`, `planning`, `routing`, `validation`, `testing`, `memory`, `execution` (`docs/arquitetura.md:27-37`) | `runtime_python_engineer` | `runtime_python.mdc` |
| `runtime/src/orchestrator_runtime/mcp/server.py` | Servidor MCP FastMCP `orchestrator-ia` (`docs/arquitetura.md:16`) | `runtime_python_engineer` | `runtime_python.mdc` |
| `runtime/src/orchestrator_runtime/cli.py` | CLI Typer do runtime (`docs/arquitetura.md:17`) | `runtime_python_engineer` | `runtime_python.mdc` |
| `runtime/src/orchestrator_runtime/agents/` | Adapters de CLI — `base_adapters.py`, `process.py`, subprocess para `claude`, `codex`, `gemini`, `kimi`, `opencode` (`docs/arquitetura.md:39-43`) | `runtime_python_engineer` | `runtime_python.mdc` |
| `scripts/*.ps1`, `install.ps1` | Instalador PowerShell — `Install-Orchestrator.ps1`, `Generate-Adapters.ps1`, `Detect-Agents.ps1`, `Propagate-OrchestratorUpdate.ps1` (`docs/arquitetura.md:20-25`) | `installer_ps_engineer` | `installer_powershell.mdc` |
| `package/template/` | Template canônico versionado + adaptadores por vendor (`docs/repo-layout.md:32-33`) | `installer_ps_engineer` | `template_and_fleet.mdc` |
| `packages/protocol/` | Contrato canônico gerado e compilado em TypeScript estrito | `runtime_python_engineer` | `runtime_python.mdc` |
| `tests/`, `runtime/tests/` | As duas suítes (seção 6) | `qa_test_engineer` | `quality_and_security.mdc` |
| `docs/` | Fonte da verdade da documentação (seção 9) | `tech_writer_docs` | `documentation_standards.mdc`, `tech_writer_docs.mdc` |
| `VERSION`, `CHANGELOG.md`, `package/migrations/` | Versão e migração entre releases (seção 7) | `release_manager` | `version_bump.mdc` |
| Segredos, sandbox, tokens, superfície de execução | Risco de segurança em qualquer camada | `security_engineer` | `quality_and_security.mdc` |
| Estado no disco — `.orchestrator/data/orchestrator.db`, `runtime/results/`, `memory/`, `config/*.json` (`docs/arquitetura.md:45-50`) | Instalação viva; nunca é fonte da verdade do pacote | — | `template_and_fleet.mdc` |

Transversal: `software_engineer` para mudança que cruza camadas;
`orquestrador` para triagem e despacho; `git_workflow.mdc` e
`openwolf.md` valem em toda tarefa.

<!-- verificar com o dono: a coluna "Rule" acima é a associação mais natural
entre pasta e rule, mas o conteúdo definitivo das rules está sendo escrito em
paralelo; confirmar `packages/protocol/**` e `tests/**` quando as rules
estiverem fechadas. -->

## 4. Ciclo de uma task

**Dezessete estados** em `TaskState` (`tasks/state_machine.py:10-27`, citado em
`docs/fluxo-de-execucao.md:8-14`):

```text
RECEIVED, QUEUED, ANALYZING, RETRIEVING_MEMORY, PLANNING, SELECTING_AGENTS,
EXECUTING, TESTING, VALIDATING, CORRECTING, UPDATING_DOCUMENTATION,
CONSOLIDATING, COMPLETED, INCOMPLETE, FAILED, WAITING_FOR_USER, CANCELLED
```

**Terminais são só quatro** — `TERMINAL_STATES` em
`tasks/state_machine.py:30-35`: `COMPLETED`, `INCOMPLETE`, `FAILED`,
`CANCELLED`. `WAITING_FOR_USER` **não** é terminal: `can_resume` devolve
`state not in TERMINAL_STATES` (`tasks/state_machine.py:181-182`).

Caminho feliz (`docs/fluxo-de-execucao.md:26-50`):

```text
RECEIVED → ANALYZING → RETRIEVING_MEMORY → PLANNING → SELECTING_AGENTS
  → EXECUTING → TESTING → VALIDATING → UPDATING_DOCUMENTATION
  → CONSOLIDATING → COMPLETED
```

Desvios reais: `RECEIVED → QUEUED` quando o workspace está ocupado (e volta
quando libera); `VALIDATING → CORRECTING → EXECUTING` em nova iteração;
`CONSOLIDATING → INCOMPLETE` quando o gate reprova.

Transições permitidas em `ALLOWED_TRANSITIONS`
(`tasks/state_machine.py:37-135`), checadas em `assert_transition`
(`tasks/state_machine.py:171-178`). Transição para o mesmo estado é no-op
explícito (`tasks/state_machine.py:172-173`), para não derrubar retry de MCP ou
duplo resume.

<!-- verificar com o dono: docs/fluxo-de-execucao.md:20-24 aponta
assert_transition na linha 136 e can_resume em 146-147 de
tasks/state_machine.py; hoje são 171 e 181. Os números do doc estão defasados e
precisam de correção em docs/. -->

<!-- verificar com o dono: docs/testes.md:4 declara as duas suítes em
package.json:38-42; hoje essas linhas são "keywords" e os scripts estão em
package.json:46-52 (test/test:runtime/test:all em 47-49). Doc defasado. -->

## 5. Fronteiras internas do engine

Verificadas por grafo de imports AST, não por convenção. Regras em
`runtime/tests/unit/test_0485_engine_internal_boundaries.py:13-81`:

- `engine.core` (`tasks`, `planning`, `routing`, `execution`) só é importado
  dentro de si ou por `engine.protocol`, `engine.server` e `engine.cli`.
- `engine.agents`, `engine.memory` e `engine.persistence` (`tasks.repository`,
  `memory.database`) só são importados dentro de si ou por `engine.core`.
- `engine.server`, `engine.cli` e `engine.mcp` são folhas: **nenhuma** outra
  boundary interna pode importá-los.
- `engine.protocol` é importável por `core`, `persistence` e pelas interfaces
  públicas `server`, `cli` e `mcp`.

Violações legadas só passam se estiverem listadas e justificadas em
`EXISTING_BOUNDARY_EXCEPTIONS` (linha 85) — e o teste também falha quando uma
exceção deixa de corresponder a uma violação real (linhas 83-84).

## 6. Duas suítes de teste

Duas suítes **independentes**, declaradas em `package.json:47-49`:

| Script | Comando | Cobre |
|---|---|---|
| `npm test` | `powershell -NoProfile -ExecutionPolicy Bypass -File tests/Run-AllTests.ps1` | Instalador, adaptadores, protocolo gerado, detecção de agentes, hooks, legacy |
| `npm run test:runtime` | `python -m pytest -q runtime/tests` | Runtime Python |
| `npm run test:all` | os dois em sequência | Tudo |

**Armadilha (`docs/testes.md:12-15`):** a descoberta de testes do próprio
runtime, aplicada a este repositório, acha `package.json` e propõe `npm test`
(`testing/discovery.py:63-66`) — ou seja, **só** a suíte PowerShell. `npm test`
**não** roda pytest. A suíte Python precisa ser chamada explicitamente. Ao
mexer no runtime, rode `npm run test:all` ou pelo menos `test:runtime`.

`Test-Protocol.ps1`, dentro de `npm test`, chama
`npm --prefix packages/protocol test`, que compara os artefatos gerados e
compila TypeScript estrito. O pytest `test_0486_protocol_contract.py` faz o
sentido inverso: valida as mesmas fixtures com Pydantic e falha se os schemas
comitados divergirem dos modelos canônicos (`docs/testes.md:17-23`).

## 7. Bump conjunto de versão

Mudança no pacote, runtime ou instalador **não entrega sem bump semver**.
Default é **PATCH**, salvo pedido de minor/major. Versão atual: `0.4.89`.

Os oito caminhos que precisam andar juntos:

1. `VERSION:1`
2. `package/template/.orchestrator/VERSION:1`
3. `package.json:3`
4. `runtime/pyproject.toml:7`
5. `runtime/src/orchestrator_runtime/__init__.py:3`
6. `CHANGELOG.md` — nova seção no topo (`CHANGELOG.md:5`)
7. `package/migrations/<anterior>-to-<nova>.ps1` (ex.: `package/migrations/0.4.88-to-0.4.89.ps1`)
8. docs que citam a versão atual — hoje `docs/README.md:4` e `docs/protocol.md:66,72`

Checklist canônico e ordem de commit/propagação em `version_bump.mdc`.

## 8. Template vs instalação viva

- `package/template/` é o **template canônico versionado** que o instalador
  copia (`docs/repo-layout.md:32`); é ele que vira release e alcança a frota.
- `.orchestrator/` na raiz é a **instalação dogfood deste repo**
  (`docs/repo-layout.md:58`), ignorada pelo git — editar ali não muda o produto
  e é perdido no próximo `update`.
- Mudança que precisa chegar aos projetos consumidores vai no template, entra
  no bump e é propagada; nunca só na instalação viva.

Detalhe operacional em `template_and_fleet.mdc`.

## 9. Documentação

- `docs/` neste repositório é a **fonte da verdade**
  (`docs/documentation-policy.md:7-10`).
- A Wiki do GitHub é **derivada**: cada `.md` de `docs/` gera uma página e
  `docs/README.md` alimenta a `Home`. Edição feita direto na Wiki não é
  autoritativa e é sobrescrita na próxima sincronização
  (`docs/documentation-policy.md:12-14`).
- **Hard rule:** toda tarefa avalia impacto documental antes da conclusão
  (`docs/documentation-policy.md:3`), no estado `UPDATING_DOCUMENTATION`.

Régua de escrita em `docs-standard` e `documentation_standards.mdc`.

## 10. Fronteiras críticas

Exigem aval do dono antes de merge/deploy:

- `package/manifest.json` e `package/checksums.json` — contrato e integridade
  do que o instalador copia.
- `package/migrations/**` — script de migração entre versões instaladas.
- `package/template/**` — o que a frota inteira passa a receber.
- **Bump conjunto de versão** (os 8 caminhos da seção 7).
- `packages/protocol/**` — contrato canônico consumido dos dois lados.
- **Fronteiras de import do engine** (seção 5) — incluindo qualquer nova
  entrada em `EXISTING_BOUNDARY_EXCEPTIONS`.
- Nome do arquivo `.claude/agents/orquestrador.md` — casado com
  `"agent": "orquestrador"` em `.claude/settings.json:2`; renomear quebra a
  sessão.
- `.claude/skills/graphify/**` — nome e trigger `/graphify` são imutáveis
  (referenciados por `.claude/CLAUDE.md`).
- `scripts/Uninstall-Orchestrator.ps1` e
  `scripts/Propagate-OrchestratorUpdate.ps1` — agem em máquinas e projetos
  fora deste repositório.

## 11. Regras de sobrevivência

- Cada afirmação técnica precisa de `arquivo:linha` verificado; o que não dá
  para verificar vira pergunta ao dono, não suposição.
- `.claude/` inteira é ignorada pelo git (`.gitignore:3`): `git status` não
  mostra mudanças aqui e elas não viajam no pacote.

**Versão:** 1.0.0 · **Última atualização:** 12/08/2026 · Copyright © 2026 StarFusion.
