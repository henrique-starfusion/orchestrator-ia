#Requires -Version 5.1
# Migration 0.4.88 -> 0.4.89
#
# Issue #22 / F4 - Engine Server HTTP/WebSocket multi-workspace.
#
# Nenhuma tabela global e criada e nenhum banco existente precisa ser migrado.
# Cada workspace conserva seu proprio orchestrator.db; as novas politicas sao
# carregadas com defaults quando ausentes.
param()
Write-Host '[OK] Migration 0.4.88-to-0.4.89 applied.'
