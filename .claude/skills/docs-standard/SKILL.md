---
name: docs-standard
description: Padrão de escrita de documentação técnica deste repositório — READMEs, guias, runbooks, referências de CLI/MCP e registro de decisão. Use ao criar/editar `.md`, escrever runbook, atualizar `docs/` ou registrar decisão técnica. Carregue `platform-patterns` antes.
---

# docs-standard

**Carregue [`../platform-patterns/SKILL.md`](../platform-patterns/SKILL.md)
primeiro** (mapa de camadas, fronteiras críticas e regra de carga). A régua
completa de política documental está em
[`../../../docs/documentation-policy.md`](../../../docs/documentation-policy.md).

## Gate documental

**Hard rule:** toda tarefa avalia impacto documental antes da conclusão
(`docs/documentation-policy.md:3`). O ciclo de task tem estado próprio para
isso — `UPDATING_DOCUMENTATION`, entre `VALIDATING` e `CONSOLIDATING`. Concluir
sem avaliar o impacto documental é reprovar o gate, não economizar tempo.

## Fonte da verdade e Wiki derivada

- `docs/` neste repositório é a **fonte da verdade** da documentação
  (`docs/documentation-policy.md:7-10`).
- A Wiki do GitHub é publicação **derivada**: cada arquivo Markdown de `docs/`
  gera uma página, e `docs/README.md` também serve de base para a página `Home`
  e seu índice completo (`docs/documentation-policy.md:7-10`).
- Edição manual feita direto na Wiki **não é autoritativa** e será sobrescrita
  pela próxima sincronização; a mudança durável vai em `docs/` e é revisada no
  repositório de código (`docs/documentation-policy.md:12-14`).
- Sincronização atual é manual, via `scripts/Publish-Wiki.ps1`
  (`docs/documentation-policy.md:16-25`); o publicador só faz commit/push na
  Wiki quando existe mudança real. O workflow de Actions está preservado e
  desabilitado (`docs/documentation-policy.md:27-35`).

## Checklist da camada (alto sinal)

- **Evidência obrigatória:** cada afirmação técnica cita `arquivo:linha` real.
  `docs/arquitetura.md:3` é o padrão da casa — "componentes reais, com
  evidência de arquivo ou símbolo em cada afirmação". Sem verificar, não
  afirme; registre a dúvida.
- **Metadados** no rodapé: **versão semântica** + **data** (`DD/MM/AAAA`);
  subir a versão quando o conteúdo muda, não só a data.
- **Estrutura:** TL;DR ou visão geral no topo; índice quando houver muitas
  seções; seção **Referências** ao final.
- **Não duplicar** fonte-da-verdade — **linkar**, não copiar; nunca incluir
  exemplo ou comando que não funciona.
- **Links relativos** dentro de `docs/`, para que a conversão da Wiki funcione.
- **Idioma pt-BR**, frases completas, rótulos em **negrito**; copyright
  **2026** em docs novos.
- **Ao mudar a versão do pacote**, os docs que citam a versão entram no bump
  conjunto — hoje `docs/README.md:4` e `docs/protocol.md:66,72`. Ver
  `platform-patterns` seção 7.

**Versão:** 3.0.0 · **Última atualização:** 12/08/2026 · Copyright © 2026 StarFusion.
