---
name: claude-cli
description: Chamar Claude Code CLI em modo nao interativo para segunda opiniao read-only, planejamento ou revisao. Use principalmente a partir de Cursor/Codex; em Claude, use apenas quando o usuario pedir explicitamente chamada externa ao Claude CLI.
---

# Claude Code CLI

Use `claude -p` / `claude --print` para chamadas nao interativas. Nunca use `claude` puro dentro de outro agente: ele abre sessao interativa.

Versao local verificada em 12/07/2026: `2.1.196 (Claude Code)`.

## Receita segura

```powershell
claude -p --agent architect_solutions --output-format json --no-session-persistence --permission-mode plan --tools "Read,Grep,Glob" --append-system-prompt "Voce esta sendo chamado por outro agente como revisor read-only. Nao edite arquivos. Responda em pt-BR. Respeite AGENTS.md, CLAUDE.md e CodeGraph." "<prompt>"
```

## Regras

- Use `--permission-mode plan` e ferramentas somente leitura para analise.
- Nao use `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions` ou `--permission-mode bypassPermissions`.
- Nao use `--continue`/`--resume` salvo pedido explicito do usuario.
- Se precisar permitir edicao por Claude chamado de outro agente, prefira worktree isolada e escopo de arquivos fechado.
- Sempre resuma a resposta do Claude e valide contra o codigo vivo; nao aceite como verdade automatica.

## Codex

No Codex, prefira o wrapper versionado:

```powershell
.codex/scripts/claude-readonly.ps1 -Prompt "<prompt>"
```
