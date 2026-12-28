// .claude/hooks/bash-guard.mjs — Guard de PreToolUse para a tool Bash (criado 02/07/2026, auditoria de sessões).
// Bloqueia padrões que causaram perda de trabalho ou erro recorrente:
// 1. Sintaxe cmd.exe ("cd /d") no Git Bash — 11 falhas no período auditado.
// 2. Git destrutivo/global em worktree compartilhada (stash, reset --hard, checkout -- ., clean -f,
//    add -A, commit -a, rebase).
// 3. CLIs aninhados interativos ou inseguros (codex/claude sem modo não interativo, bypasses).
// Saída: exit 2 + stderr = bloqueia a chamada e devolve a orientação ao Claude.
// Copyright (c) 2026 StarFusion.

import { readFileSync } from "node:fs";

let input = "";
try {
    input = readFileSync(0, "utf-8");
} catch {
    process.exit(0);
}

let cmd = "";
try {
    cmd = (JSON.parse(input).tool_input?.command ?? "").toString();
} catch {
    process.exit(0);
}

const rules = [
    {
        re: /\bcd\s+\/d\b/i,
        msg: "Bloqueado: 'cd /d' é sintaxe cmd.exe — a tool Bash é Git Bash (POSIX). Use cd \"D:/caminho\" com aspas e barras normais.",
    },
    {
        re: /\bgit\s+stash\b(?!\s+(list|show))/,
        msg: "Bloqueado: 'git stash' em worktree compartilhada recolhe o trabalho de outras frentes (gotcha 06/06/2026). Peça confirmação explícita ao usuário. 'git stash list/show' são permitidos.",
    },
    {
        re: /\bgit\s+reset\s+--hard\b/,
        msg: "Bloqueado: 'git reset --hard' descarta mudanças não commitadas de TODAS as frentes. Peça confirmação explícita ao usuário.",
    },
    {
        re: /\bgit\s+checkout\s+--\s+\.(\s|$)/,
        msg: "Bloqueado: 'git checkout -- .' reverte a worktree inteira, inclusive trabalho de outras frentes. Reverta apenas caminhos específicos e com confirmação do usuário.",
    },
    {
        re: /\bgit\s+clean\b.*-[a-z]*f/i,
        msg: "Bloqueado: 'git clean -f' apaga arquivos não rastreados de todas as frentes. Peça confirmação explícita ao usuário.",
    },
    {
        re: /\bgit\s+add\s+(-A|--all|\.)(\s|$)/,
        msg: "Bloqueado: 'git add -A/.' pode misturar frentes paralelas num commit. Adicione caminhos específicos da SUA tarefa (git add <arquivo>...).",
    },
    {
        re: /\bgit\s+commit\b.*(\s-a\b|\s--all\b)/,
        msg: "Bloqueado: 'git commit -a' inclui mudanças de outras frentes. Faça stage explícito só dos arquivos da sua tarefa.",
    },
    {
        re: /\bgit\s+rebase\b(?!\s+--(abort|continue|skip))/,
        msg: "Bloqueado: 'git rebase' em worktree compartilhada exige confirmação explícita do usuário.",
    },
    {
        re: /(^|[;&|]\s*)codex(?:\.cmd|\.exe)?\s*$/i,
        msg: "Bloqueado: 'codex' puro abre TUI interativa. Use `codex exec`.",
    },
    {
        re: /\bcodex(?:\.cmd|\.exe)?\s+(resume|fork|app|cloud)\b/i,
        msg: "Bloqueado: subcomando Codex interativo a partir do Claude. Use somente `codex exec` ou `codex exec review`.",
    },
    {
        re: /\bcodex(?:\.cmd|\.exe)?\s+exec\b.*(--dangerously-bypass-approvals-and-sandbox|--dangerously-bypass-hook-trust|-s\s+danger-full-access|--sandbox\s+danger-full-access)\b/i,
        msg: "Bloqueado: Codex com bypass ou danger-full-access não é permitido neste repo. Use `-s read-only` ou `-s workspace-write` escopado.",
    },
    {
        re: /(^|[;&|]\s*)claude(?:\.cmd|\.exe)?\s*$/i,
        msg: "Bloqueado: 'claude' puro abre sessão interativa. Use `claude -p` apenas quando explicitamente necessário.",
    },
    {
        re: /\bclaude(?:\.cmd|\.exe)?\s+(?!(?:-p|--print|-v|--version|-h|--help)\b)/i,
        msg: "Bloqueado: chamada Claude aninhada deve usar modo não interativo (`claude -p` ou `--print`).",
    },
    {
        re: /\bclaude(?:\.cmd|\.exe)?.*(--dangerously-skip-permissions|--allow-dangerously-skip-permissions|--permission-mode\s+bypassPermissions)\b/i,
        msg: "Bloqueado: bypass de permissões do Claude não é permitido em chamada aninhada.",
    },
];

for (const { re, msg } of rules) {
    if (re.test(cmd)) {
        process.stderr.write(msg + "\n");
        process.exit(2);
    }
}
process.exit(0);
