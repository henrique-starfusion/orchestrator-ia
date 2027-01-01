# Referência da CLI — Orquestrador IA Multiagente

Três formas de entrada:

1. **npm:** `npx @starfusion/orchestrator` / `orchestrator` / `mao`
2. **PowerShell:** `get.ps1`
3. **Wrapper local:** `orchestrator-ia.bat`

A partir de **0.2.0**, a CLI tem duas camadas:

| Camada | Comandos | Backend |
|---|---|---|
| Installer | `install`, `update`, `verify`, `repair`, `uninstall`, `status`, `route`, `dispatch`, `global-tools` | PowerShell |
| Runtime | `run`, `task list/status/result/logs/artifacts/watch/cancel/resume`, `agents`, `health` | Rust |
| Gerenciamento do runtime | `runtime install`, `runtime status` | Node |
| Engine Server | `server` | Rust, HTTP/WebSocket local |
| MCP | `mcp serve` (stdio) | Rust |

O runtime usa o ai-host configurado em `~/.orchestrator-ia/ai-host.env` para acessar modelos. Não há fallback para Python. A CLI procura o binário em `ORCHESTRATOR_RUNTIME_BIN`, em `runtime-rs/target/release` do pacote e em `~/.orchestrator-ia/bin`, nessa ordem. Um caminho explícito inválido interrompe a busca. No clone, compile com `cargo build --release` em `runtime-rs`. O nome é `orchestrator-runtime-rs` (`.exe` no Windows).

---

## Instalar e conferir o runtime em Rust

```sh
orchestrator runtime install --build
orchestrator runtime status
```

O pacote inclui `Cargo.toml`, `Cargo.lock` e as fontes do runtime. Sem opção,
`runtime install` baixa o binário quando o manifesto do pacote lista um para a
versão, o sistema e a arquitetura atuais; caso contrário, tenta compilar se
houver Cargo. `--download` exige um binário publicado. O manifesto inicial
não lista nenhum. O download usa HTTPS e confere tamanho e SHA-256 antes de
executar o arquivo. Falha de download não faz o comando tentar compilar.

`--build` usa Cargo em uma pasta temporária e pode baixar dependências de
compilação. `--from <arquivo>` instala um executável local, sem baixar nada.
Nos três casos, o comando confere a versão do binário contra `Cargo.toml` antes
da troca e preserva a configuração do ai-host. Reinicie os clientes MCP após a troca.
O código 4 indica que não há binário publicado quando o download é exigido, ou
que também não há Cargo no modo automático. Argumentos inválidos retornam 2.

`runtime status` mostra caminho, versão, impressão digital e estado da configuração
do ai-host, sem revelar seus valores. Se você usa `get.ps1` e não tem `orchestrator`
no PATH, use o comando com `node` e o caminho do pacote mostrado pelo instalador.

## MCP / Cursor

```bash
orchestrator mcp serve --transport stdio
orchestrator health
```

`task create`, `task run`, MCP por HTTP, `mcp status`, `mcp doctor` e `cursor configure`, `verify` e `print-config` ainda não estão disponíveis no runtime Rust. Esses comandos saem com código 5; com `--json`, stdout contém `error: not_available` e `command`. Configurações MCP existentes com `mcp serve` ou `mcp serve --transport stdio` continuam funcionando.

Installer: Cursor MCP do **projeto** roda por padrão em `init`/`install`/`update` (`--cursor-mcp-scope project`). Use `--cursor-mcp-scope user|both` para também gravar `~/.cursor/mcp.json`.

```bash
orchestrator init
orchestrator update --skip-cursor              # nao tocar no MCP do Cursor
orchestrator update --cursor-mcp-scope user    # so global
orchestrator update --discover                 # (pacote) achar projetos com .orchestrator
orchestrator update --no-propagate             # (pacote) nao atualizar registrados
```

---

## Engine Server

```bash
orchestrator server --workspace D:\projetos\app --port 8766
orchestrator server --workspace D:\projetos\a --workspace D:\projetos\b --port 8766
```

Um processo atende vários workspaces. Requests/queries usam HTTP e o stream
durável usa WebSocket, sempre em `127.0.0.1`. Cada workspace recebe token
efêmero próprio em `.orchestrator/runtime/engine-server.json`; o token é enviado
como `Authorization: Bearer ...` junto de `X-Orchestrator-Workspace`.

`--port 0` solicita porta efêmera. `--pipe` está reservado para o adapter futuro
e não ativa named pipe nesta versão. O daemon fecha após o timeout ocioso
configurado ou por shutdown explícito; nenhum disconnect de janela o encerra, e
shutdown é recusado enquanto houver trabalho ativo.

---

## Runtime

```bash
orchestrator run --prompt "Crie modulo soma com testes e docs"
orchestrator run --background --prompt "..."
orchestrator task status <id>
orchestrator task list
orchestrator task cancel <id>
orchestrator task resume <id>
orchestrator task logs <id>
orchestrator task artifacts <id>
```

`orchestrator resume <id>` e `orchestrator cancel <id>` são atalhos para
`orchestrator task resume <id>` e `orchestrator task cancel <id>`.

Opções de `run`: `--project`, `--max-iterations`, `--timeout`, `--planner`, `--executor`, `--validator`, `--json`, `--background`, `--no-queue` e `--scope <caminho>` (repetível). A CLI aceita `--profile balanced` e `--verbose` por compatibilidade; outros perfis e opções como `--dry-run`, `--loop` e `--fake-agents` são recusados.

```bash
orchestrator run --background --scope src/auth --scope docs --prompt "Documente a autenticação em docs"
```

Cada caminho deve ser relativo à raiz do projeto. Caminhos absolutos, letras de unidade, segmentos `..` e valores vazios são recusados antes de criar a tarefa. O caminho não precisa existir.

No runtime Rust, inclua `"max_parallel_tasks": 2` no objeto existente em `.orchestrator/config/policies.json`. Em um projeto com as pastas `src` e `docs`, execute:

```sh
orchestrator run --background --scope src --prompt "Revise as mensagens de erro em src"
orchestrator run --background --scope docs --prompt "Atualize o guia de contribuição em docs"
```

Se ambas ainda estiverem em execução, podem rodar juntas porque os escopos declarados são disjuntos. Uma tarefa sem escopo declarado roda sozinha. Sem a chave, ou com valor `1`, a fila continua serial. No teto `1`, o motivo da espera na fila é `project_limit`, com ou sem escopo declarado.

As suítes de base e de cada volta são executadas por uma tarefa de cada vez no projeto. Use `orchestrator task status <id> --text` ou `orchestrator task watch <id>` para ver a espera e a tarefa que bloqueia. Em JSON, `wait_reason` distingue `test_suites` (trava ocupada) de `neighbor_writing` (espera antes de repetir uma suíte). A espera pode ser cancelada e conta no prazo total da tarefa, mas não no prazo da suíte. Uma falha nova sob possível interferência de outra tarefa pode ser repetida uma vez. O `run` em primeiro plano identifica a repetição e mostra seu resultado; se a falha persistir, continua bloqueante. A gravação do identificador de quem detém a trava é informativa: se falhar, a suíte ainda roda sob a trava. A comparação registra se a base foi coletada durante a escrita de uma vizinha.

`task status` e `task result` mostram `scope` e `scope_origin` em JSON (padrão) ou uma linha de escopo com `--text`. A origem é `declared`, `inferred` ou `unknown`. As ferramentas de edição recusam escritas cujo caminho resolvido esteja fora do escopo declarado; o escopo inferido não limita escritas. O shell não é bloqueado nem revertido. Desvios detectados pelo Git são avisados na saída do comando para o agente, no status, no resultado e ao validador, sem reprovação automática. Essa detecção não cobre arquivos ignorados pelo Git.

### Decidir sobre o escopo

Se o executor ou corretor informar `scope_needed` com caminhos válidos fora do escopo, a tarefa espera uma decisão sem gastar a volta. `run`, `task status` e `task result` mostram a pergunta, as opções e os caminhos (`scope_paths` em JSON). A resposta retoma o plano e os arquivos já alterados, sem renovar o prazo. Também é possível cancelar a tarefa durante a espera.

Exigir ou citar um caminho no pedido não amplia o escopo. Declare-o com `--scope` ou aprove a ampliação quando a tarefa perguntar. O exemplo em PowerShell exige um índice na raiz, mas inicialmente só declara `src/`.

```powershell
orchestrator run --scope src --prompt "Crie src/a.txt e gere também um índice na raiz do projeto."
$taskId = Read-Host 'ID da tarefa exibido pelo run'
orchestrator task status $taskId --text
$resposta = Read-Host 'Ampliar o escopo ou Manter o escopo'
orchestrator task resume $taskId --message $resposta
```

Só `Ampliar o escopo` acrescenta os caminhos, sem distinguir maiúsculas de minúsculas nem espaços nas pontas. `Manter o escopo` ou outro texto não muda o escopo. A resposta chega ao executor e ao validador. O validador não exige a parte recusada, que é listada no relatório final. Se o agente voltar a pedir apenas caminhos já recusados e tiver feito alterações, a tarefa segue para testes e validação. Sem alterações, termina como `INCOMPLETE`. Caminhos diferentes podem motivar outra pergunta, até o limite de duas perguntas de escopo por tarefa.

No runtime Rust, `orchestrator task result <id>` inclui `changed_files` para tarefas canceladas, inclusive quando o executor caiu ou recebeu Ctrl+C em primeiro plano depois de escrever, mas antes de responder. Se o ponto de retomada estiver ilegível, `warnings` informa que não foi possível identificar os arquivos alterados. O aviso também aparece em `task result --text`, no MCP (`orchestrator_result`) e no resultado HTTP (`GET /v1/tasks/{id}/result`).

Use `task status <id> --text` para ver a cadeia de estágios em texto, com uma
linha por estágio e a tentativa atual. A saída padrão de `task status` é JSON;
os campos `chain` e `current_stage` descrevem a cadeia e o estágio ativo.

Exemplo executável em PowerShell, usando a task mais recente:

```powershell
$taskId = (orchestrator task list --json | ConvertFrom-Json)[0].id
orchestrator task status $taskId
```

No `task list` em texto, o prompt vira preview de uma linha, limitado a 72 caracteres, cortado entre palavras e marcado com `…`. Use `task list --json` para obter o prompt integral. Desde 0.4.7, stdout/stdin/stderr do runtime usam UTF-8 explícito, inclusive em pipes Windows iniciados sob CP1252.

`orchestrator version` lê `VERSION`. `version --json` também consulta o binário e retorna `version`, `runtime_version` e `code_fingerprint`. Compare o fingerprint com o de `orchestrator_handshake` para detectar um servidor MCP antigo. Se o binário não for encontrado, o launcher sai com código 4.

---

## One-liner (projeto atual)

```bash
npx --yes github:henrique-starfusion/orchestrator-ia#latest init
```

```powershell
gh api -H "Accept: application/vnd.github.raw" "repos/henrique-starfusion/orchestrator-ia/contents/get.ps1?ref=latest" | iex
```

```bash
orchestrator init
mao init
```

---

## Invocação local

```bat
orchestrator-ia.bat <comando> [opções]
```

```powershell
.\get.ps1 <comando> [opções]
.\scripts\Install-Orchestrator.ps1 <comando> [opções]
```

### Projeto-alvo

| Parâmetro | Alias | Descrição |
|---|---|---|
| `-ProjectPath <caminho>` | `-Project` | Raiz do repositório alvo. Padrão: diretório atual |

Exemplos:

```bash
orchestrator init
orchestrator verify --project C:\dev\meu-app
```

```bat
orchestrator-ia.bat install -ProjectPath C:\dev\meu-app
orchestrator-ia.bat verify -Project C:\dev\meu-app
```

```powershell
.\get.ps1 init -ProjectPath C:\dev\meu-app
```

---

## Comandos

### `global-tools`

Instala/configura no **perfil do usuário** (Claude, Cursor, `~/.agents`, npm global): Context7, Playwright, Superpowers, etc. Veja [`global-tools.md`](global-tools.md).

```bash
orchestrator global-tools
orchestrator init --skip-global-tools
```

### `update`

Atualiza a estrutura `.orchestrator/` do projeto atual (comando principal de manutenção).

Antes, atualize o CLI se estiver instalado via npm global:

```bash
npm install -g github:henrique-starfusion/orchestrator-ia#latest
```

Ou rode o update direto com npx (baixa a tip de `develop`):

```bash
npx --yes github:henrique-starfusion/orchestrator-ia#latest update
```

Com o CLI no PATH:

```bash
orchestrator update
orchestrator update --force
```

```bat
orchestrator-ia.bat update -ProjectPath C:\dev\meu-app
```

```powershell
.\get.ps1 update
```

Fluxo:

1. Preflight
2. Sync do pacote via git (quando `PackageRoot` for clone)
3. `Update-Orchestrator.ps1` — migrations (se houver) + template + manifest
4. Detect-Agents + Generate-Adapters
5. Install-Tools (salvo `-SkipTools`)
6. Install-GlobalTools (salvo `-SkipGlobalTools`) — MCPs/plugins/skills no perfil do usuário
6. Validate + relatório (`Mode=update`)

Versões iguais: sincroniza **somente o que falta** (aditivo).  
Pacote mais novo: backup + upgrade de VERSION.  
Com `-Force`, o update reaplica arquivos gerenciados, preserva arquivos `user-owned` existentes e acrescenta chaves ausentes ao JSON válido em modo `merge`.

`upgrade` é alias de `update`.

---

### `init` / `install`

`init` é alias de `install` (padrão OpenWolf/Graphify).

Instala ou completa o ambiente `.orchestrator/` no projeto-alvo.

```bat
orchestrator-ia.bat install -ProjectPath C:\dev\meu-app
```

**Etapas:** preflight → lock → migração legada (se aplicável) → template → manifest → detect agents → adaptadores → tools → MCPs (opt-in) → validação → updates (opt-in) → probes → relatório.

**Padrão:** probes de agentes **desabilitados** (registro skip). Use `-RunSmokeTest` para ativar.

---

### `verify`

Validação somente leitura — não altera arquivos gerenciados.

```bat
orchestrator-ia.bat verify -ProjectPath C:\dev\meu-app
```

Executa: preflight → Validate-Orchestrator → Validate-Hooks.

Útil em CI ou após clone do repositório.

---

### `upgrade`

Atualiza workspace quando a versão do pacote é **maior** que `.orchestrator/VERSION`.

```bat
orchestrator-ia.bat upgrade -ProjectPath C:\dev\meu-app
orchestrator-ia.bat upgrade -ProjectPath C:\dev\meu-app -Force
orchestrator-ia.bat upgrade -DryRun
```

| Situação | Resultado |
|---|---|
| Versões iguais | Informa e sai 0 (salvo `-Force`) |
| Pacote > workspace | Backup + Copy-TemplateTree + Apply-Manifest + sync VERSION |
| Workspace > pacote | Exit 6 |
| Comparação inválida | Exit 1 (use `-Force` para continuar) |

---

### `repair`

Restaura arquivos gerenciados ausentes ou inconsistentes.

```bat
orchestrator-ia.bat repair -ProjectPath C:\dev\meu-app
orchestrator-ia.bat repair -DryRun
```

Reaplica arquivos gerenciados, restaura JSON vazio ou inválido em modo `merge` e preserva configurações válidas e arquivos `user-owned` existentes.

---

### `uninstall`

Remove arquivos listados no manifest (exceto `user-owned`). Sempre cria backup em `.orchestrator/backups/` antes de remover.

```bat
orchestrator-ia.bat uninstall -ProjectPath C:\dev\meu-app
orchestrator-ia.bat uninstall -Force
```

| Flag | Efeito |
|---|---|
| `-Force` | Remove diretório `.orchestrator/` inteiro após processar manifest |
| `-DryRun` | Lista o que seria removido |

Adaptadores na raiz do projeto (`.claude/`, `CLAUDE.md`, etc.) **não** são removidos automaticamente.

---

### `status`

Resumo do workspace:

```bat
orchestrator-ia.bat status -ProjectPath C:\dev\meu-app
```

Exibe:

- Caminho do projeto
- Versão do pacote e do workspace
- Agentes `available` (de `detected.json`)
- Contagem de tools (de `tools/registry.json`)

---

### `analyze`

Diagnóstico combinado:

```bat
orchestrator-ia.bat analyze -ProjectPath C:\dev\meu-app
```

Executa Detect-Environment, Detect-Agents e Validate-Orchestrator.

---

### `skills`

Lista IDs registrados em `.orchestrator/skills/registry.json`:

```bat
orchestrator-ia.bat skills -ProjectPath C:\dev\meu-app
```

Exit 1 se o registro estiver ausente.

### `route` / `dispatch`

Resolvem `task_class` → modelo e despacham prompt ao CLI do agente:

```bash
orchestrator route --task-class docs --client claude --json
orchestrator dispatch --task-class docs --client claude --prompt "Atualize o README"
```

O despacho monta a linha de comando a partir do perfil declarativo `.orchestrator/agents/profiles/<client>.json` (subcomando não-interativo, flag de prompt, timeout); sem o perfil, o comando falha instruindo `orchestrator update`. `--dry-run` imprime a linha planejada sem executar — funciona mesmo com o CLI ausente do PATH. Perfis `verified: false` geram `[AVISO]`. Cliente `cursor` é `ide-client`: não executa CLI; orienta uso de `orchestrator run` / MCP (`dispatch --client cursor` está deprecado).

A execução é sempre acompanhada: a saída do agente filho é transmitida ao vivo no console (`  > ` stdout, `  ! ` stderr), com heartbeat `[INFO]` a cada 30s. Ao atingir o timeout o processo é finalizado e a saída parcial é preservada. No `orchestrator dispatch`, o timeout vem de `timeout_default_s` do profile (template: 2400s para CLIs de escrita). No `orchestrator run` / MCP, o runtime aplica `policies.agent_timeout_by_role` capped pelo tempo restante de `maximum_duration_seconds` — **não** use só `maximum_duration_seconds` esperando alongar cada agente. Além de `result.txt` e `model-choice.json`, todo despacho grava `runtime/results/<stamp>-<task_class>-status.json` com `status` (`completed|failed|timeout`), `exit_code` e `duration_s` — registro durável para outras sessões verificarem falha. Falha imprime `[ERRO]` e retorna exit code ≠ 0; nunca rode dispatch em segundo plano sem acompanhar até o fim.

---

## Opções globais (install)

| Parâmetro | Tipo | Descrição |
|---|---|---|
| `-DryRun` | switch | Simula; não grava lock nem copia arquivos |
| `-Force` | switch | Sobrescreve `managed` e `generated`, preserva `user-owned` e valores existentes no JSON válido em modo `merge` e força a migração legada. |
| `-NonInteractive` | switch | Reservado para automação |
| `-PackageRoot` | string | Raiz do pacote orchestrator-ia (padrão: pai de `scripts/`) |

### Agentes

| Parâmetro | Descrição |
|---|---|
| `-UpdateAgents` | (compat) Etapa de update de CLIs — **padrão ON desde 0.4.17** |
| `-SkipAgentUpdates` | Pula `Update-Agents.ps1` |
| `-InstallMissingAgents` | **Não implementado** — aparece como limitação no relatório |
| `-SkipAgentProbes` | Força skip de probes (padrão implícito sem smoke test) |
| `-RunSmokeTest` | Ativa probes somente leitura (`--help`) |

### Ferramentas

| Parâmetro | Descrição |
|---|---|
| `-SkipTools` | Pula `Install-Tools.ps1` |
| `-RefreshTools` | Tenta consultar/atualizar OpenWolf (npm) e Graphify (uv) |
| `-InitTools` | Força `openwolf init` + `graphify install --project` |
| `-SkipToolInit` | Detecta tools sem inicializar no projeto |

### MCP

| Parâmetro | Descrição |
|---|---|
| `-ConfigureMcps` | Registra Context7 desabilitado em `mcp/registry.json` |

### Legado / testes

| Parâmetro | Descrição |
|---|---|
| `-SkipLegacyCleanup` | Pula limpeza de legado (padrão: limpeza `safe` ativa) |
| `-LegacyCleanupMode` | `safe` \| `aggressive` \| `report-only` |
| `-KeepLegacyBackup` | Mantém backup de legado (sempre criado sob `.orchestrator/backups/`) |
| `legacy scan\|cleanup\|status\|restore` | Comandos dedicados de legado |
| `-RunProjectTests` | **Não implementado** — limitação registrada no relatório |

---

## Comportamento de Update-Agents (padrão ON desde 0.4.17)

Em `install` e `update`, o pipeline chama `Update-Agents.ps1` automaticamente (opt-out: `-SkipAgentUpdates` / `--skip-agent-updates`).

Para cada agente `available` (exceto IDE: cursor/kiro):

1. Subcomando nativo quando existir: `claude update`, `codex update`, `kimi update`, `gemini update`
2. Fallback por `installation_method`:
   - **npm** → `npm install -g <pacote>` (`Get-AgentNpmPackageMap`)
   - **chocolatey** → `choco upgrade <id> -y` (ex.: opencode)
   - **scoop** → `scoop update <app>`
3. `-Force` também tenta fallbacks npm/choco/scoop mesmo se o method detectado for outro

Depois do update, `Detect-Agents.ps1` roda de novo para refrescar `detected.json`.

Ordem no pipeline (idêntica em `install` e `update`): `Detect-Agents` → `Update-Agents` → `Detect-Agents` (re-detect) → `Generate-Adapters` → … → `Validate-Orchestrator`.

Falhas são **avisos** — não abortam o install. Relatório: `.orchestrator/runtime/reports/agent-updates.json`.

Pacotes npm mapeados: `@anthropic-ai/claude-code`, `@openai/codex`, `@google/gemini-cli`, `opencode-ai`, `@qwen-code/qwen-code`, `@github/copilot`, `aider`, `@continuedev/cli`.

---

## Comportamento de `-ConfigureMcps`

Adiciona ou atualiza entrada **Context7** em `.orchestrator/mcp/registry.json`:

- `enabled: false` por padrão
- `command: npx`, `args: ["-y", "@upstash/context7-mcp"]`
- `recommended: true`

Use `-Force` para sobrescrever entrada existente.

---

## Comportamento de probes

| Cenário | Probes |
|---|---|
| `install` (padrão) | Skip (`SkipAgentProbes`) |
| `install -RunSmokeTest` | Executa `--help` por agente available (timeout 30s) |
| `install -SkipAgentProbes` | Skip explícito |

Resultado em `.orchestrator/agents/probe-results.json`.

---

## Exit codes

| Código | Quando |
|---|---|
| 0 | Sucesso |
| 1 | Erro de execução, preflight, validação ou comparação inválida (upgrade) |
| 2 | Comando ou argumento inválido |
| 3 | Tarefa à espera de resposta |
| 4 | ai-host não respondeu; no wrapper `orchestrator`, também indica que o runtime ou o PowerShell necessário não foi encontrado |
| 5 | Comando indisponível no runtime Rust |
| 6 | `.orchestrator/VERSION` > `VERSION` do pacote |
| 130 | Operação interrompida por Ctrl+C |

---

## Exemplos práticos

### Primeira instalação mínima

```bat
orchestrator-ia.bat install -ProjectPath C:\dev\novo-projeto
```

### Instalação completa com opt-ins

```bat
orchestrator-ia.bat install ^
  -ProjectPath C:\dev\novo-projeto ^
  -ConfigureMcps ^
  -UpdateAgents ^
  -RunSmokeTest
```

### Simular upgrade

```bat
orchestrator-ia.bat upgrade -ProjectPath C:\dev\projeto -DryRun
```

### Validar ambiente existente

```bat
orchestrator-ia.bat verify -ProjectPath C:\dev\projeto
```

### Reparar após remoção acidental

```bat
orchestrator-ia.bat repair -ProjectPath C:\dev\projeto
```

---

## Relatório de instalação

Gerado em:

```text
.orchestrator/runtime/reports/installation-report.md
```

Inclui agentes detectados, adaptadores, tools e **limitações** (flags reservadas não implementadas).

---

## Ver também

- [`installer-architecture.md`](installer-architecture.md)
- [`legacy-migration.md`](legacy-migration.md)
- [`troubleshooting.md`](troubleshooting.md)
