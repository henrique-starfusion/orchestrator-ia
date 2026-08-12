#Requires -Version 5.1
# Migration 0.4.86 -> 0.4.87
#
# Issue #17 - workspace event sequence, idempotent event id, durable Run, and
# terminal heartbeat pruning. Direction=Down rebuilds the legacy task_events
# shape, so the migration can be proved reversible against a pre-0.4.87 DB.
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
        Write-Host '[SKIP] Migration 0.4.86-to-0.4.87: ProjectPath vazio.'
        exit 0
    }
    $DatabasePath = Join-Path $ProjectPath '.orchestrator/data/orchestrator.db'
}
if (-not (Test-Path -LiteralPath $DatabasePath)) {
    Write-Host '[SKIP] Migration 0.4.86-to-0.4.87: DB ainda nao existe.'
    exit 0
}
if ($DryRun) {
    Write-Host ("[DRY-RUN] task_events migration {0}: {1}" -f $Direction, $DatabasePath)
    exit 0
}

$helper = Join-Path $PSScriptRoot 'event_sequence_0487.py'
$python = Get-Command python -ErrorAction SilentlyContinue
if ($null -eq $python) {
    throw 'Python 3.11+ nao encontrado para migrar task_events.'
}
& $python.Source $helper --database $DatabasePath --direction $Direction.ToLowerInvariant()
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
Write-Host ("[OK] Migration 0.4.86-to-0.4.87 {0}." -f $Direction)
