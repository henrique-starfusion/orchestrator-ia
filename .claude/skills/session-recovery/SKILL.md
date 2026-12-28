---
name: session-recovery
description: Retomada segura de sessão após compact, estouro de contexto ou continuação ("This session is being continued..."). Use SEMPRE que a sessão nascer de um resumo de contexto, quando o usuário pedir para "retomar" ou "ver o que foi perdido", ou após interrupção longa. Evita refazer trabalho já entregue e perder trabalho já feito.
---

# session-recovery

Auditoria de 02/07/2026: 129 compacts em 3 semanas, 14 sessões nascidas de continuação e retrabalho real ("veja se foi perdido, refaça"). Esta skill existe para que a retomada **verifique o estado real antes de agir**.

## Quando ativar

- Primeira mensagem contém "This session is being continued from a previous conversation".
- Ocorreu compact no meio de uma implementação.
- Usuário pede para retomar plano/brainstorm interrompido ou desconfia que algo se perdeu.

## Checklist obrigatório (nesta ordem, ANTES de qualquer Edit)

1. **Plano é a fonte da verdade, não o resumo.** Se existir plano em `.claude/plans/`, releia-o (o resumo de compact perde detalhes e pode estar errado). Sem plano → reconstrua a lista de entregas a partir da última mensagem do usuário.
2. **`git status` + `git diff --stat`:** o que JÁ está no disco? Mudanças não commitadas podem conter o trabalho "perdido" — nunca assuma que precisa refazer.
3. **Verifique cada entrega citada no resumo com Grep no código real** (símbolo, rota, componente). Resumo diz "implementado" ≠ está no disco; resumo omite ≠ não existe.
4. **Cheque `.wolf/memory.md` (últimas linhas) e `.wolf/buglog.json`** para ações e fixes recentes da sessão anterior.
5. **Separe o terreno:** mudanças no `git status` que não são da sua tarefa = frente paralela — não toque (regra de execução paralela do CLAUDE.md).
6. **Só então** liste ao usuário: feito ✅ / pendente ⬜ / divergente ⚠️ — e continue do primeiro pendente real.

## Anti-patterns

- ❌ Refazer arquivo inteiro porque o resumo não o menciona (gera reversão de trabalho bom).
- ❌ Confiar em "todos os testes passavam" do resumo — reexecute a validação relevante.
- ❌ Reeditar com base em conteúdo de arquivo lembrado do contexto anterior — sempre `Read` de novo (37% dos erros de tool do período foram Edit com estado velho).
- ❌ Retomar brainstorm/plano recriando do zero — continue o documento existente.

## Prevenção (para a próxima sessão)

- Trabalho >1 dia → plano `.md` versionado com fases e critérios de aceite (skill `writing-plans`).
- Encerrar fase = registrar estado no plano (o que está no disco, o que falta) — não confiar no compact.

**Versão:** 1.0.0 · **Última atualização:** 02/07/2026 · Copyright © 2026 StarFusion.
