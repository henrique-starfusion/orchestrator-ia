# Skills deste repositório

Índice humano. O runtime não lê este arquivo — ele cataloga apenas
`SKILL.md` (`runtime/src/orchestrator_runtime/skills/discovery.py:125`, que faz
`rglob("SKILL.md")`).

## Índice

- `platform-patterns` — padrões executáveis da plataforma orquestrador; **carregar primeiro** em qualquer tarefa, depois a rule da camada.
- `docs-standard` — padrão de escrita de documentação e o gate documental de `docs/`.
- `codex` — delegar análise, implementação ou revisão ao Codex CLI via `codex exec`.
- `codegraph` — usar CodeGraph para localizar código e mapear impacto, quando `.codegraph/` existir.
- `claude-cli` — chamar Claude Code CLI em modo não interativo a partir de outro agente.
- `session-recovery` — retomar contexto após compact ou continuação de sessão.
- `graphify` — transformar qualquer entrada em grafo de conhecimento. Trigger `/graphify`; nome e trigger são **imutáveis** (`.claude/CLAUDE.md:2`).

## Uso

- Carregar `platform-patterns` primeiro; depois a skill ou rule da camada.
- Skill é para **ler** quando relevante, não apenas citar.
- O `skill_id` vem do campo `name:` do frontmatter, que tem precedência sobre o
  caminho (`skills/discovery.py:79-90`). Manter `name:` igual ao nome do
  diretório evita ambiguidade.
- O runtime descobre skills em vários diretórios do projeto, nesta ordem —
  `.orchestrator/skills`, `.claude/skills`, `.codex/skills`, `.kimi-code/skills`,
  `.gemini/skills`, `.agents/skills` — e depois nos equivalentes sob o home do
  usuário (`skills/discovery.py:54-76`). O primeiro `skill_id` visto vence; os
  seguintes com o mesmo id são ignorados (`skills/discovery.py:132-134`).
- Usar CodeGraph só quando `.codegraph/` existir na raiz. Hoje **não existe**
  neste repositório.

**Versão:** 2.0.0 · **Última atualização:** 12/08/2026 · Copyright © 2026 StarFusion.
