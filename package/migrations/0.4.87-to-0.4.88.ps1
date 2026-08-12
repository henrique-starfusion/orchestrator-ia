#Requires -Version 5.1
# Migration 0.4.87 -> 0.4.88
#
# Issue #18 (F3b) - cada estagio do laco vira subtarefa encadeada: a tabela
# subtasks ganha ordem, dependencia, tentativa, relogio e referencia ao
# AgentRun. Colunas entram NULLABLE de proposito - o runtime antigo pode ainda
# estar no ar inserindo sem elas. Direction=Down reconstroi a forma legada e
# recusa a volta se ja houver cadeia gravada.
[CmdletBinding()]
param(
    [string]$ProjectPath,
    [string]$PackageRoot,
    [string]$FromVersion,
    [string]$ToVersion,
    [switch]$DryRun,
    [ValidateSet('Up', 'Down')]
    [string]$Direction = 'Up',
    [string]$DatabasePath
)

$ErrorActionPreference = 'Stop'

if ([string]::IsNullOrWhiteSpace($DatabasePath)) {
    if ([string]::IsNullOrWhiteSpace($ProjectPath)) {
        Write-Host '[SKIP] Migration 0.4.87-to-0.4.88: ProjectPath vazio.'
        exit 0
    }
    $DatabasePath = Join-Path $ProjectPath '.orchestrator/data/orchestrator.db'
}
if (-not (Test-Path -LiteralPath $DatabasePath)) {
    Write-Host '[SKIP] Migration 0.4.87-to-0.4.88: DB ainda nao existe.'
    exit 0
}
if ($DryRun) {
    Write-Host ("[DRY-RUN] subtasks migration {0}: {1}" -f $Direction, $DatabasePath)
    exit 0
}

$helper = Join-Path $PSScriptRoot 'subtask_chain_0488.py'
$python = Get-Command python -ErrorAction SilentlyContinue
if ($null -eq $python) {
    throw 'Python 3.11+ nao encontrado para migrar subtasks.'
}
& $python.Source $helper --database $DatabasePath --direction $Direction.ToLowerInvariant()
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
Write-Host ("[OK] Migration 0.4.87-to-0.4.88 {0}." -f $Direction)
