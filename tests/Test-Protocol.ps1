#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

. (Join-Path $PSScriptRoot 'Test-Helpers.ps1')

$TestName = 'Test-Protocol'
$exitCode = 1

try {
    $repoRoot = Get-TestRepoRoot
    $protocolRoot = Join-Path $repoRoot 'packages\protocol'
    $npm = Get-Command npm.cmd -ErrorAction SilentlyContinue
    if (-not $npm) {
        $npm = Get-Command npm -ErrorAction Stop
    }

    & $npm.Source --prefix $protocolRoot test
    $protocolCode = $LASTEXITCODE
    Assert-Test -Condition ($protocolCode -eq 0) -Message (
        'protocol contract tests exited with code {0}' -f $protocolCode
    )

    $schemaCount = @(Get-ChildItem -LiteralPath (Join-Path $protocolRoot 'schemas') -Filter '*.json' -File).Count
    $typeFiles = @(Get-ChildItem -LiteralPath (Join-Path $protocolRoot 'src') -Filter '*.ts' -File)
    Assert-Test -Condition ($schemaCount -eq 22) -Message ('schema count = {0}, expected 22' -f $schemaCount)
    Assert-Test -Condition ($typeFiles.Count -eq 23) -Message ('generated TS count = {0}, expected 23' -f $typeFiles.Count)
    foreach ($typeFile in $typeFiles) {
        $content = Get-Content -LiteralPath $typeFile.FullName -Raw -Encoding UTF8
        Assert-Test -Condition ($content -match 'GENERATED FILE\. DO NOT EDIT\.') -Message (
            'TypeScript source is not generated: {0}' -f $typeFile.Name
        )
    }

    Write-Host ('PASS: {0}' -f $TestName) -ForegroundColor Green
    $exitCode = 0
}
catch {
    Write-Host ('FAIL: {0} - {1}' -f $TestName, $_.Exception.Message) -ForegroundColor Red
}

exit $exitCode
