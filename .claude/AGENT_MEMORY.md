# AGENT_MEMORY — Plataforma Orquestrador

## Ordem padrão de leitura

1. `.wolf/STATUS.md` — estado da quest atual e próxima.
2. `CLAUDE.md` / `AGENTS.md` na raiz.
3. `.claude/skills/platform-patterns/SKILL.md` — padrões da plataforma.
4. Rule da camada afetada em `.claude/rules/`.
5. `docs/<área>.md` (ex.: `docs/testes.md`, `docs/arquitetura.md`, `docs/protocol.md`).

## Decisões consolidadas

- O agente padrão do Claude Code neste repositório é `orquestrador`
  (`.claude/settings.json:2`).
- Fluxo de trabalho: Issue no GitHub → branch própria → PR para `develop`.
- **Bump de versão é conjunto** — os seis pontos ficam sempre iguais (hoje `0.4.89`):
  `VERSION`, `package.json:3`, `runtime/pyproject.toml:7`,
  `runtime/src/orchestrator_runtime/__init__.py:3`,
  `package/template/.orchestrator/VERSION` e `package/checksums.json`; mais
  `CHANGELOG.md` e a migration `package/migrations/<from>-to-<to>.ps1`
  (padrão observado em `package/migrations/0.4.88-to-0.4.89.ps1`).
- `package/template/` é o template versionado que o instalador propaga; a pasta
  `.orchestrator/` é a instalação viva no projeto de destino — não existe na
  árvore deste repositório.
- **Não existe `.codegraph/` neste repositório** — use Read/Grep/Glob; consulte
  `.wolf/anatomy.md` antes de abrir arquivo grande.

## Armadilhas recorrentes

- `-Encoding UTF8` é obrigatório também na **leitura** em PowerShell 5.1: sem ele o
  PS decodifica bytes UTF-8 como ANSI (CP1252) e a regravação sai com dupla
  codificação (`scripts/Generate-Adapters.ps1:63-68`).
- `npm test` **não** roda pytest: é a suíte PowerShell (`tests/Run-AllTests.ps1`). A
  suíte Python precisa ser chamada explicitamente com `npm run test:runtime`
  (`docs/testes.md:8-15`).
- Fronteiras de import do engine são verificadas por teste — quebrá-las faz
  `runtime/tests/unit/test_0485_engine_internal_boundaries.py` falhar.

## Validações preferidas

- `npm test` — instalador, adaptadores, protocolo gerado, detecção de agentes,
  hooks e legacy (`docs/testes.md:8`).
- `npm run test:runtime` — runtime Python via pytest (`docs/testes.md:9`).
- `npm run protocol:test` — gate do contrato do protocolo (`package.json`, script
  `protocol:test`).

## Commit e fronteiras

- Ao concluir tarefa de execução: commitar e dar push apenas dos caminhos da
  própria tarefa. **Nunca** `git add -A`, `git add .` ou `git commit -a`. Mensagem
  em pt-BR, push na branch corrente. Tarefa de só análise/revisão não commita.
- Operação git destrutiva ou global (`reset --hard`, `checkout -- .`, `clean`,
  `stash`, `rebase`, troca de branch) é proibida sem confirmação explícita do dono
  — o guard `.claude/hooks/bash-guard.mjs` bloqueia essas chamadas.
- `.claude/` inteiro é ignorado pelo git (`.gitignore:3` = `/.claude/`): o que for
  apagado aqui **não** é recuperável pelo histórico.
