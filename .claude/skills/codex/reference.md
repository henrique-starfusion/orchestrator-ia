# Referencia do Codex CLI para Claude

Referencia local para chamadas a partir de Claude/Cursor. Versao verificada: `codex-cli 0.144.1` em 12/07/2026.

Fonte primaria nesta maquina: `codex --help` e `codex <comando> --help`.
Fontes oficiais uteis:

- Codex CLI reference: https://developers.openai.com/codex/cli/reference
- Non-interactive mode: https://developers.openai.com/codex/noninteractive
- Skills: https://developers.openai.com/codex/skills
- Image generation: https://developers.openai.com/api/docs/guides/image-generation
- Responses image generation tool: https://developers.openai.com/api/docs/guides/tools-image-generation

## Comandos seguros para Claude usar por padrao

```bash
codex --version
codex --help
codex exec --help
codex exec -s read-only -C "<repo>" "<prompt>"
codex exec -s workspace-write -C "<repo>" "<prompt>"
codex review --uncommitted "<instrucoes de review>"
codex review --base main "<instrucoes de review>"
codex exec review --uncommitted "<instrucoes de review>"
codex doctor --summary --ascii
codex mcp list
```

## Catalogo completo de comandos locais

| Comando | Status para Claude | Uso |
|---|---|---|
| `codex [PROMPT]` | Evitar | Abre CLI interativo/TUI; nao e adequado para outro agente automatizar. |
| `codex exec` (`codex e`) | Recomendado | Executa Codex nao interativamente para analise, implementacao, automacao e pipelines. |
| `codex exec resume` | Cautela | Continua sessao nao interativa por id ou `--last`; use somente quando a sessao anterior for conhecida. |
| `codex exec review` | Recomendado | Review nao interativo dentro de `exec`. |
| `codex review` | Recomendado | Review nao interativo de uncommitted, base branch ou commit. |
| `codex login` | Administrativo | Gerencia login; pode usar `status`, `--with-api-key`, `--with-access-token`, `--device-auth`. Nao usar para coletar secrets. |
| `codex login status` | Seguro | Mostra status de login. |
| `codex logout` | Administrativo/destrutivo | Remove credenciais armazenadas; use apenas a pedido do usuario. |
| `codex mcp` | Cautela | Gerencia servidores MCP. |
| `codex mcp list` | Seguro | Lista servidores MCP configurados. |
| `codex mcp get` | Seguro | Mostra configuracao de um servidor MCP. |
| `codex mcp add` | Administrativo | Adiciona MCP; altera config. |
| `codex mcp remove` | Administrativo | Remove MCP; altera config. |
| `codex mcp login` | Administrativo | Autentica MCP. |
| `codex mcp logout` | Administrativo | Remove autenticacao MCP. |
| `codex plugin` | Administrativo | Gerencia plugins. |
| `codex plugin list` | Seguro | Lista plugins disponiveis/instalados conforme marketplace. |
| `codex plugin add` | Administrativo | Instala plugin. |
| `codex plugin remove` | Administrativo | Remove plugin. |
| `codex plugin marketplace` | Administrativo | Gerencia marketplaces de plugins. |
| `codex mcp-server` | Servidor | Inicia Codex como servidor MCP stdio; nao usar em chamadas normais. |
| `codex app-server` | Experimental | App server/protocolo; uso avancado. |
| `codex app-server daemon` | Experimental | Gerencia daemon do app-server. |
| `codex app-server proxy` | Experimental | Proxy stdio para app-server. |
| `codex app-server generate-ts` | Experimental | Gera bindings TypeScript do protocolo. |
| `codex app-server generate-json-schema` | Experimental | Gera JSON Schema do protocolo. |
| `codex remote-control` | Experimental | Controle remoto do app-server. |
| `codex remote-control start` | Experimental | Inicia daemon com remote control. |
| `codex remote-control stop` | Experimental | Para daemon. |
| `codex remote-control pair` | Experimental | Gera codigo de pareamento temporario. |
| `codex app` | Interativo | Abre Codex Desktop/instalador; nao usar de Claude salvo pedido explicito. |
| `codex completion [shell]` | Administrativo | Gera completions para `bash`, `elvish`, `fish`, `powershell` ou `zsh`. |
| `codex update` | Administrativo | Atualiza Codex; use apenas a pedido do usuario. |
| `codex doctor` | Recomendado para diagnostico | Diagnostica instalacao, config, auth e runtime. |
| `codex sandbox` | Avancado | Executa comandos no sandbox Codex; use so para diagnostico controlado. |
| `codex debug` | Avancado | Ferramentas de debug. |
| `codex debug models` | Avancado | Renderiza catalogo bruto de modelos em JSON. |
| `codex debug app-server` | Avancado | Debug do app server. |
| `codex debug prompt-input` | Avancado | Renderiza prompt model-visible em JSON. |
| `codex apply` (`codex a`) | Cautela | Aplica diff de task Codex Cloud/local por `git apply`; revisar antes. |
| `codex resume` | Evitar | Retoma sessao interativa; nao usar de outro agente salvo pedido explicito. |
| `codex archive` | Administrativo | Arquiva sessao salva. |
| `codex delete` | Destrutivo | Exclui sessao salva; `--force` exige UUID. |
| `codex unarchive` | Administrativo | Desarquiva sessao salva. |
| `codex fork` | Evitar | Fork de sessao interativa; use apenas a pedido. |
| `codex cloud` | Experimental/cautela | Gerencia tasks Codex Cloud. |
| `codex cloud exec` | Experimental/cautela | Envia nova task Cloud sem TUI. |
| `codex cloud status` | Seguro | Mostra status de task Cloud. |
| `codex cloud list` | Seguro | Lista tasks Cloud. |
| `codex cloud apply` | Cautela | Aplica diff de task Cloud localmente. |
| `codex cloud diff` | Seguro | Mostra diff unificado de task Cloud. |
| `codex exec-server` | Experimental | Servico standalone exec-server. |
| `codex features` | Administrativo | Inspeciona/altera feature flags. |
| `codex features list` | Seguro | Lista features e estado efetivo. |
| `codex features enable` | Administrativo | Habilita feature no config. |
| `codex features disable` | Administrativo | Desabilita feature no config. |
| `codex help` | Seguro | Ajuda geral ou por subcomando. |

## Flags globais mais importantes

| Flag | Uso |
|---|---|
| `-C`, `--cd <DIR>` | Define a raiz de trabalho do agente. Use sempre em chamadas de outro agente. |
| `-s`, `--sandbox <mode>` | `read-only`, `workspace-write` ou `danger-full-access`; neste repo use `workspace-write` para edicao normal e evite `danger-full-access`. |
| `-a`, `--ask-for-approval <policy>` | `untrusted`, `on-request` ou `never`; evite `never` em comandos com escrita salvo automacao controlada. |
| `-m`, `--model <MODEL>` | Define modelo apenas para aquela chamada. |
| `-i`, `--image <FILE>` | Anexa imagens ao prompt inicial; e entrada visual, nao geracao nativa de imagem. |
| `--search` | Habilita web search nativo para contexto atual. |
| `-c`, `--config <key=value>` | Override pontual de config TOML. |
| `-p`, `--profile <PROFILE>` | Carrega perfil de config. |
| `--add-dir <DIR>` | Adiciona diretorio gravavel junto ao workspace principal. Use com cautela. |
| `--enable <FEATURE>` / `--disable <FEATURE>` | Liga/desliga feature flag para a invocacao. |
| `--strict-config` | Falha se a config tiver campos desconhecidos. |
| `--oss` / `--local-provider <lmstudio|ollama>` | Usa provider local open-source. |
| `--no-alt-screen` | Evita tela alternativa na TUI; pouco util em chamadas Claude -> Codex. |
| `-h`, `--help` | Ajuda. |
| `-V`, `--version` | Versao. |
| `--dangerously-bypass-approvals-and-sandbox` | Proibido por padrao. |
| `--dangerously-bypass-hook-trust` | Proibido por padrao. |

## Flags uteis de `codex exec`

| Flag | Uso |
|---|---|
| `--ephemeral` | Nao persiste session files. |
| `--json` | Emite eventos JSONL no stdout. |
| `-o`, `--output-last-message <FILE>` | Salva a ultima mensagem do agente. |
| `--output-schema <FILE>` | Exige resposta final conforme JSON Schema. |
| `--color <always|never|auto>` | Controla cor de output. |
| `--skip-git-repo-check` | Permite rodar fora de repo Git. |
| `--ignore-user-config` | Nao carrega `$CODEX_HOME/config.toml`; usar raramente. |
| `--ignore-rules` | Nao carrega `.rules`; proibido por padrao neste repo. |

## Flags uteis de review

| Flag | Uso |
|---|---|
| `--uncommitted` | Revisa staged, unstaged e untracked. |
| `--base <BRANCH>` | Revisa diff contra branch base. |
| `--commit <SHA>` | Revisa commit especifico. |
| `--title <TITLE>` | Titulo exibido no resumo de review. |

## Receitas de desenvolvimento

### Segunda opiniao tecnica

```bash
codex exec -s read-only -C "<repo>" "Atue como revisor tecnico. Nao edite arquivos. Analise <tema> e responda com achados priorizados, evidencias e recomendacoes."
```

### Implementacao em app

```bash
codex exec -s workspace-write -C "<repo>" "Implemente <feature>. Altere somente <paths>. Siga AGENTS.md. Use CodeGraph antes de buscas amplas quando .codegraph/ existir. Rode <testes>. Resuma diff e validacao."
```

### Testes

```bash
codex exec -s workspace-write -C "<repo>" "Crie testes para <modulo>. Nao altere codigo de producao salvo se necessario para testabilidade e explique. Rode <comando de teste>."
```

### Documentacao

```bash
codex exec -s workspace-write -C "<repo>" "Atualize <doc>. Nao altere codigo. Use somente fatos verificaveis no repo. Mantenha tom objetivo."
```

### Review

```bash
codex review --uncommitted "Priorize bugs, regressao, seguranca, concorrencia, dados, performance e testes faltantes."
```

## Receitas com imagens

### Analisar screenshot ou mock

```bash
codex exec -s read-only -C "<repo>" -i "<imagem.png>" "Compare a imagem com a UI em <path>. Nao edite. Aponte divergencias visuais, responsividade e acessibilidade."
```

### Gerar asset por codigo

```bash
codex exec -s workspace-write -C "<repo>" "Crie um asset SVG/CSS/canvas em <path> para <objetivo>. Nao use imagens externas sem licenca. Inclua preview/teste se existir padrao no repo."
```

### Preparar script de imagem por IA

```bash
codex exec -s workspace-write -C "<repo>" "Crie um script para gerar <asset> via API de imagens da OpenAI. Use OPENAI_API_KEY via env var, nao imprima secrets, salve saida em <path>, documente custo/parametros e nao execute sem confirmacao."
```

Observacao: `--image` fornece imagem de entrada para Codex. Gerar ou editar bitmap por IA exige ferramenta/API de imagem disponivel e autorizacao de custo. A documentacao oficial atual cobre Image API e Responses API com ferramenta `image_generation`.

## Regras deste repositorio

Gerais:

- `workspace-write` para execucao, edicao de codigo, docs, testes, scripts, assets ou configuracao quando Claude delegar escrita ao Codex; `read-only` apenas para analise/review sem edicao.
- Nunca usar `danger-full-access` ou flags `--dangerously-*`.
- Se `.codegraph/` existir, instrua Codex a usar CodeGraph antes de `grep`/leitura ampla. Hoje **nao existe** `.codegraph/` na raiz deste repositorio.
- Evitar execucao simultanea nos mesmos arquivos.
- Validar toda saida com diff e testes proporcionais.
- Nao coletar, imprimir ou mover secrets.
- Para tarefas longas, pedir resumo com: arquivos alterados, comandos rodados, testes, riscos e pendencias.

Especificas da plataforma orquestrador — inclua no prompt sempre que delegar escrita:

- **Bump conjunto de versao.** Mudanca em pacote, runtime ou instalador exige subir a versao semver em oito lugares que andam juntos: `VERSION:1`, `package/template/.orchestrator/VERSION:1`, `package.json:3`, `runtime/pyproject.toml:7`, `runtime/src/orchestrator_runtime/__init__.py:3`, nova secao no topo de `CHANGELOG.md`, `package/migrations/<anterior>-to-<nova>.ps1` e os docs que citam a versao (`docs/README.md:4`, `docs/protocol.md:66`). Instrua Codex a nao entregar fix de runtime sem bump.
- **Duas suites de teste independentes** (`package.json:47-49`). `npm test` roda **apenas** a suite PowerShell (`tests/Run-AllTests.ps1`); o runtime Python precisa de `npm run test:runtime` (`python -m pytest -q runtime/tests`), ou `npm run test:all` para os dois. Se o prompt disser so "rode os testes", Codex vai rodar `npm test` e nao vai exercitar o Python — seja explicito.
- **Template vs instalacao viva.** `package/template/` e o template canonico versionado que vira release; `.orchestrator/` na raiz e a instalacao dogfood local, ignorada pelo git. Mudanca que precisa alcancar os projetos consumidores vai no template. Instrua Codex a nunca editar `.orchestrator/` esperando efeito no produto.
- **Fronteiras internas do engine** sao verificadas por grafo de imports AST em `runtime/tests/unit/test_0485_engine_internal_boundaries.py`. Um import novo entre pacotes do runtime pode quebrar o teste mesmo compilando.
