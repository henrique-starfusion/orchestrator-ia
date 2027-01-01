# Operação

Comandos verificados contra `bin/orchestrator.js` e `bin/runtime.js` (roteamento),
`scripts/Install-Orchestrator.ps1` (instalador) e `runtime-rs/src/main.rs` (runtime).

## Pré-requisitos

- **Node 18 ou superior**.
- **Runtime Rust**, sem fallback para Python. Use `orchestrator runtime install`
  para baixar quando houver um binário publicado ou compilar quando houver Cargo.
  Use `--build` para forçar a compilação ou `--from` para instalar um binário local.
  `install` e `update` avisam se faltar um binário, mas não baixam nem compilam
  automaticamente. Veja a
  [referência da CLI](cli-reference.md#instalar-e-conferir-o-runtime-em-rust).
- **ai-host** configurado em `~/.orchestrator-ia/ai-host.env` para acessar modelos.
- **PowerShell 5.1 ou superior** para o instalador
  (`scripts/Install-Orchestrator.ps1:1`).

## Preparar e publicar binários do runtime Rust

**A publicação exige autorização do dono do projeto a cada versão e torna o
binário público.** O script abaixo só prepara arquivos locais; não cria tag ou
release e não envia nada.

1. Obtenha a autorização para a versão que será publicada.
2. Compile o runtime em modo release. Antes de publicar, verifique se o binário
   contém caminhos pessoais da máquina de compilação.
3. No sistema e na arquitetura do binário, sem emulação, execute
   `node scripts/prepare-runtime-release.js --binary <arquivo> --out <pasta>`.
   O script confere a versão e registra o nome, o tamanho e o SHA-256 da cópia
   em `runtime-binaries.json`. Prepare os sistemas em sequência para preservar
   as entradas já registradas para a mesma versão.
4. Revise o manifesto e, somente com a autorização, crie a tag
   `runtime-v<versão do Cargo.toml>` e a release com os arquivos preparados.
5. Baixe os arquivos da release sem login e confira tamanho e SHA-256 contra o
   manifesto. Só então distribua o pacote com o manifesto atualizado; a ordem
   inversa pode causar HTTP 404 para usuários.

Não substitua um arquivo já publicado: pacotes distribuídos guardam o hash
anterior. Publique correções em uma nova versão autorizada. O SHA-256 protege
contra a troca do arquivo na release, mas não substitui uma assinatura digital.
O binário não tem assinatura digital.

## Instalar num projeto

```bash
orchestrator init            # alias de install, definido por mapCommand
orchestrator install
```

O que o install faz, além de criar `.orchestrator/`: detecta os CLIs no PATH,
sonda as flags que cada um aceita, gera os adaptadores por vendor, repara hooks
e valida o resultado. A sequência está detalhada em `arquitetura.md`, camada 2.

Opções que mudam o escopo (mapeadas por `parseArgs` em `bin/orchestrator.js`):

| Flag | Efeito |
|---|---|
| `--dry-run` | Simula sem escrever |
| `--force` | Sobrescreve arquivos existentes |
| `--skip-agent-updates` | Não atualiza os CLIs de agente |
| `--skip-agent-probes` | Não sonda flags dos CLIs |
| `--init-tools` | Inicializa OpenWolf e Graphify (opt-in) |
| `--global-tools` | Instala MCPs, plugins e skills no perfil do usuário (opt-in) |
| `--configure-cursor-mcp` | Registra o MCP no Cursor |
| `--legacy-cleanup-mode safe\|aggressive\|report-only` | Modo da limpeza de configuração legada |

## Verificar e reparar

```bash
orchestrator verify     # Detect-Environment + Validate-Orchestrator + Validate-Hooks
orchestrator status
orchestrator repair
orchestrator version --json
```

`verify` valida a instalação. `orchestrator version` lê o arquivo `VERSION`.
`version --json` consulta também a identidade do binário Rust e devolve
`version`, `runtime_version` e `code_fingerprint`. Compare o fingerprint com o
retornado por `orchestrator_handshake` para detectar um processo MCP antigo.

## Atualizar

```bash
orchestrator update              # no projeto
orchestrator update --force
orchestrator update --no-propagate
orchestrator update --discover
```

Rodando no workspace do **pacote**, o update propaga para os projetos
registrados (`Propagate-OrchestratorUpdate.ps1`). Opt-out: `--no-propagate`.
Com `--discover`, o script varre as raízes de descoberta em busca de
diretórios com `.orchestrator/` e os registra antes de propagar
(`Propagate-OrchestratorUpdate.ps1:34-51`).

O registro da frota fica em
`%LOCALAPPDATA%\StarFusion\orchestrator\projects.json`
(`Orchestrator.Common.ps1:1088-1094`), com override pela variável
`ORCHESTRATOR_PROJECTS_REGISTRY`. Fixtures mortas em `Temp` são podadas antes
da propagação (`Prune-OrchestratorProjectRegistry`,
`Propagate-OrchestratorUpdate.ps1:31`).

## Rodar uma task

```bash
orchestrator run --prompt "<atividade com critérios de aceitação>"
orchestrator run --prompt "..." --executor codex --validator claude
orchestrator run --background --prompt "..."
```

`run` aceita `--project`, `--max-iterations`, `--timeout`, `--planner`,
`--executor`, `--validator`, `--json`, `--background`, `--no-queue` e `--scope` (repetível).
`--profile balanced` e `--verbose` são aceitos por compatibilidade. Outros
perfis e opções como `--loop`, `--dry-run` e `--fake-agents` são
recusados explicitamente. Em primeiro plano, Ctrl+C cancela a tarefa e retorna
130. Em segundo plano, `run` retorna após submeter a tarefa; use `task watch`
para acompanhá-la.

Em Windows, o validador **codex** do runtime Rust é chamado pelo ai-host, não por uma CLI Codex local.

## Acompanhar uma task

```bash
orchestrator task list                 # id, estado e prévia do prompt
orchestrator task status <task_id>     # JSON com estado, iteração, score, plano
orchestrator task logs <task_id>       # todos os eventos persistidos
orchestrator task artifacts <task_id>  # saídas gravadas em disco
```

Subcomandos disponíveis: `status`, `list`, `result`, `logs`, `artifacts`,
`watch`, `cancel` e `resume`. Use `task watch <task_id>` para acompanhar até o
fim. Para automação, use `--json` nas consultas em vez de analisar a saída de
texto. Pelo MCP, consulte `orchestrator_status` e `orchestrator_events`.

## Cancelar

```bash
orchestrator task cancel <task_id>
```

O runtime Rust registra o cancelamento como `CANCELLED`. Se outro processo
estiver executando a tarefa, ele detecta o cancelamento no próximo passo.

## Retomar

```bash
orchestrator task resume <task_id>
```

Use `resume` para uma tarefa interrompida, pausada por indisponibilidade do
ai-host ou à espera de uma resposta. Para enviar a resposta pela CLI, use
`orchestrator task resume <task_id> --message "..."`. Pelo MCP, use
`orchestrator_message`.

## Servidor MCP

```bash
orchestrator mcp serve                 # stdio, o transporte padrão
orchestrator health
orchestrator agents --json
```

Ainda indisponíveis: `task create`, `task run`, `mcp serve --transport http`,
`mcp status`, `mcp doctor` e `cursor configure`, `verify` e `print-config`.
Esses comandos saem com código 5 sem iniciar o runtime. A configuração MCP
existente por stdio continua funcionando.

## Quando parece travado

Se a tarefa parece parada, confira nesta ordem:

1. Rode `orchestrator task status <task_id>` para ver o estado, o estágio ativo
   e a cadeia de subtarefas. Se estiver em `QUEUED`, confira `blocked_by` e
   `queue_position` antes de investigar a execução.
2. Use `orchestrator task watch <task_id> --verbose` para acompanhar o progresso
   e os sinais de vida. `orchestrator task logs <task_id>` mostra os eventos
   persistidos.
3. Se a tarefa pausou por indisponibilidade do ai-host, confira
   `orchestrator health`. Quando o serviço voltar, use `task resume <task_id>`.
4. Se estiver em `WAITING_FOR_USER`, envie a resposta com `task resume <task_id>
   --message "..."`. Se realmente precisar interromper o trabalho, use
   `task cancel <task_id>`.

## Onde olhar cada evidência

| Pergunta | Onde |
|---|---|
| O que o agente respondeu? | `.orchestrator/runtime/results/<task_id>/<papel>-<agente>.txt` |
| Qual comando foi disparado? | Tabela `agent_runs`, coluna `command_json` |
| Quais testes rodaram? | Tabela `test_runs`, incluindo as linhas de baseline com `discovery_source` prefixado por `baseline:` |
| Por que reprovou? | Tabelas `validation_rounds` e `validation_issues` |
| O que ficou aprendido? | `.orchestrator/memory/learnings/<task_id>.md` e memórias com `kind=learning` |
| Que patch não entrou (fan-out)? | `.orchestrator/runtime/patches/<task_id>/<sub>.patch` e tabela `subtasks` |

## Desinstalar

```bash
orchestrator uninstall
```

Encaminha para `scripts/Uninstall-Orchestrator.ps1` pelo mesmo caminho de
instalador (`main` e `runInstaller` em `bin/orchestrator.js`).
