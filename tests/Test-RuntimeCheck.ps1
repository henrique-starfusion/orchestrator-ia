#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

. (Join-Path $PSScriptRoot 'Test-Helpers.ps1')
$root = New-TestProjectDirectory
$repo = Get-TestRepoRoot
$pkg = Join-Path $root 'package-copy'
$project = Join-Path $root 'workspace'
$profile = Join-Path $root 'profile'
$names = @('HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'ORCHESTRATOR_RUNTIME_BIN', 'ORCHESTRATOR_PROJECTS_REGISTRY', 'ORCHESTRATOR_SKIP_PACKAGE_SYNC', 'ORCHESTRATOR_PROPAGATING', 'PSModuleAnalysisCachePath')
$previous = @{}
foreach ($name in $names) { $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }

try {
    foreach ($dir in @($pkg, $project, $profile)) {
        New-Item -ItemType Directory -Path $dir | Out-Null
    }
    foreach ($entry in @('bin', 'scripts', 'package', 'VERSION', 'package.json')) {
        Copy-Item -LiteralPath (Join-Path $repo $entry) -Destination $pkg -Recurse
    }
    $source = Join-Path $pkg 'runtime-rs'
    New-Item -ItemType Directory -Path $source | Out-Null
    $manifest = Join-Path $source 'Cargo.toml'
    Copy-Item -LiteralPath (Join-Path $repo 'runtime-rs/Cargo.toml') -Destination $manifest
    $env:PSModuleAnalysisCachePath = Join-Path $root 'ModuleAnalysisCache'
    $env:HOME = $profile
    $env:USERPROFILE = $profile
    $env:APPDATA = Join-Path $profile 'AppData/Roaming'
    $env:LOCALAPPDATA = Join-Path $profile 'AppData/Local'
    foreach ($dir in @($env:APPDATA, $env:LOCALAPPDATA)) {
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
    }
    $env:ORCHESTRATOR_RUNTIME_BIN = ''
    $env:ORCHESTRATOR_PROJECTS_REGISTRY = Join-Path $root 'registry.json'
    $env:ORCHESTRATOR_SKIP_PACKAGE_SYNC = '1'
    $env:ORCHESTRATOR_PROPAGATING = ''
    $shell = (Get-Process -Id $PID).Path
    $installer = Join-Path $pkg 'scripts/Install-Orchestrator.ps1'
    foreach ($action in @('install', 'update')) {
        $output = & $shell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $installer $action `
            -PackageRoot $pkg -ProjectPath $project -NonInteractive -SkipAgentUpdates -SkipAgentProbes `
            -SkipTools -SkipToolInit -SkipGlobalTools -SkipCursor -SkipLegacyCleanup -NoPropagate
        $code = $LASTEXITCODE
        $log = $output -join "`n"
        if ($code -ne 0 -or $log -notmatch '\[AVISO\] Runtime Rust.*runtime install') {
            throw "$action did not finish with a non-fatal runtime warning (exit $code): $log"
        }
    }

    . (Join-Path $pkg 'scripts/Orchestrator.Common.ps1')
    $node = (Get-Command node -CommandType Application | Select-Object -First 1).Source
    $env:ORCHESTRATOR_RUNTIME_BIN = $node
    $mismatch = Show-RuntimeBinaryStatus -PackageRoot $pkg 6>&1 | Out-String -Width 4096
    if ($mismatch -notmatch '\[AVISO\] Runtime Rust.*runtime install.*ORCHESTRATOR_RUNTIME_BIN') {
        throw "Expected a warning about the incompatible override: $mismatch"
    }
    $nodeVersion = (& $node --version).Trim().TrimStart('v')
    Set-Content -LiteralPath $manifest -Encoding UTF8 -Value @('[package]', "version = `"$nodeVersion`"")
    $compatible = Show-RuntimeBinaryStatus -PackageRoot $pkg 6>&1 | Out-String
    if ($compatible.Trim()) { throw "Unexpected warning with a compatible runtime: $compatible" }
    Write-Host '[OK] Runtime check warns on install/update and accepts a compatible executable.'
}
finally {
    foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process') }
    Remove-TestProjectDirectory -Path $root
}
