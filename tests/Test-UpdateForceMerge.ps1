#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

. (Join-Path $PSScriptRoot 'Test-Helpers.ps1')
. (Join-Path (Get-TestScriptsRoot) 'Orchestrator.Common.ps1')

$testName = 'Test-UpdateForceMerge'
$project = $null
$exitCode = 1

try {
    $packageRoot = Get-TestRepoRoot
    $project = New-TestProjectDirectory
    Copy-TemplateTree -ProjectPath $project -PackageRoot $packageRoot | Out-Null
    Apply-Manifest -ProjectPath $project -PackageRoot $packageRoot | Out-Null
    Sync-WorkspaceVersion -ProjectPath $project -Version (Get-PackageVersion -PackageRoot $packageRoot) | Out-Null

    $policiesPath = Get-OrchestratorPath -ProjectPath $project -RelativePath 'config/policies.json'
    $modelsPath = Get-OrchestratorPath -ProjectPath $project -RelativePath 'config/models.json'
    $policies = Get-JsonFileContent -Path $policiesPath
    $policies.agent_timeout_by_role.tester = 1200
    $policies.PSObject.Properties.Remove('max_plan_continuations')
    Write-JsonFile -Path $policiesPath -Object $policies -Depth 100

    $models = Get-JsonFileContent -Path $modelsPath
    $models.clients.codex.models.balanced = 'modelo-do-usuario'
    Write-JsonFile -Path $modelsPath -Object $models -Depth 100

    $managedPath = 'rules/nunca-supor.md'
    $unlistedPath = 'skills/choose-model/SKILL.md'
    foreach ($relativePath in @($managedPath, $unlistedPath)) {
        Set-Content -LiteralPath (Get-OrchestratorPath -ProjectPath $project -RelativePath $relativePath) -Value 'conteudo alterado'
    }

    $updateCode = Invoke-TestScript -ScriptName 'Update-Orchestrator.ps1' -Arguments @{
        ProjectPath = $project
        PackageRoot = $packageRoot
        Force       = $true
        SkipBackup  = $true
    }
    Assert-Test -Condition ($updateCode -eq 0) -Message 'update -Force deve concluir com sucesso'

    $policies = Get-JsonFileContent -Path $policiesPath
    $models = Get-JsonFileContent -Path $modelsPath
    Assert-Test -Condition ($policies.agent_timeout_by_role.tester -eq 1200) -Message ('update -Force deve preservar tester=1200; encontrado {0}' -f $policies.agent_timeout_by_role.tester)
    Assert-Test -Condition ($models.clients.codex.models.balanced -eq 'modelo-do-usuario') -Message 'update -Force deve preservar o modelo escolhido pelo usuario'

    $templateRoot = Join-Path $packageRoot 'package/template'
    $templatePolicies = Get-JsonFileContent -Path (Get-OrchestratorPath -ProjectPath $templateRoot -RelativePath 'config/policies.json')
    Assert-Test -Condition ($null -ne $policies.PSObject.Properties['max_plan_continuations']) -Message 'update -Force deve adicionar a chave ausente'
    Assert-Test -Condition ($policies.max_plan_continuations -eq $templatePolicies.max_plan_continuations) -Message 'A chave adicionada deve receber o valor do template'

    foreach ($relativePath in @($managedPath, $unlistedPath)) {
        $expectedHash = Get-TestFileSha256 -Path (Get-OrchestratorPath -ProjectPath $templateRoot -RelativePath $relativePath)
        $actualHash = Get-TestFileSha256 -Path (Get-OrchestratorPath -ProjectPath $project -RelativePath $relativePath)
        Assert-Test -Condition ($actualHash -eq $expectedHash) -Message ('update -Force deve reaplicar o template em {0}' -f $relativePath)
    }

    $fixturePackage = Join-Path $project 'fixture-package'
    $fixtureProject = Join-Path $project 'fixture-project'
    $fixtureTemplate = Join-Path $fixturePackage 'package/template/.orchestrator'
    New-Item -ItemType Directory -Path $fixtureTemplate, $fixtureProject -Force | Out-Null
    $version = Get-PackageVersion -PackageRoot $packageRoot
    Set-Content -LiteralPath (Join-Path $fixturePackage 'VERSION') -Value $version

    $entries = foreach ($file in @('settings.json', 'invalid.json', 'empty.json', 'missing.json', 'owned.txt', 'managed.txt')) {
        $mode = switch ($file) {
            'owned.txt' { 'user-owned' }
            'managed.txt' { 'managed' }
            default { 'merge' }
        }
        $content = if ($mode -eq 'merge') { '{"value":1,"added":true}' } else { 'template' }
        Set-Content -LiteralPath (Join-Path $fixtureTemplate $file) -Value $content
        @{ source = "template/.orchestrator/$file"; destination = ".orchestrator/$file"; mode = $mode }
    }
    Write-JsonFile -Path (Join-Path $fixturePackage 'package/manifest.json') -Object @{ files = @($entries) }

    Copy-TemplateTree -ProjectPath $fixtureProject -PackageRoot $fixturePackage | Out-Null
    Sync-WorkspaceVersion -ProjectPath $fixtureProject -Version $version | Out-Null
    $ownedPath = Get-OrchestratorPath -ProjectPath $fixtureProject -RelativePath 'owned.txt'
    Set-Content -LiteralPath $ownedPath -Value 'conteudo do usuario'
    $ownedHash = Get-TestFileSha256 -Path $ownedPath
    $fixtureUpdate = @{ ProjectPath = $fixtureProject; PackageRoot = $fixturePackage; Force = $true; SkipBackup = $true }
    $updateCode = Invoke-TestScript -ScriptName 'Update-Orchestrator.ps1' -Arguments $fixtureUpdate
    Assert-Test -Condition ($updateCode -eq 0) -Message 'update -Force do pacote temporario deve concluir'
    Assert-Test -Condition ((Get-TestFileSha256 -Path $ownedPath) -eq $ownedHash) -Message 'update -Force deve preservar user-owned byte a byte'

    Remove-Item -LiteralPath $ownedPath
    $updateCode = Invoke-TestScript -ScriptName 'Update-Orchestrator.ps1' -Arguments $fixtureUpdate
    Assert-Test -Condition ($updateCode -eq 0) -Message 'update -Force deve concluir com user-owned ausente'
    Assert-Test -Condition ((Get-TestFileSha256 -Path $ownedPath) -eq (Get-TestFileSha256 -Path (Join-Path $fixtureTemplate 'owned.txt'))) -Message 'update -Force deve criar user-owned ausente'

    Set-Content -LiteralPath $ownedPath -Value 'conteudo do usuario'
    $settingsPath = Get-OrchestratorPath -ProjectPath $fixtureProject -RelativePath 'settings.json'
    Set-Content -LiteralPath $settingsPath -Value '{"value":2}'
    Set-Content -LiteralPath (Get-OrchestratorPath -ProjectPath $fixtureProject -RelativePath 'invalid.json') -Value '{invalid'
    Clear-Content -LiteralPath (Get-OrchestratorPath -ProjectPath $fixtureProject -RelativePath 'empty.json')
    Remove-Item -LiteralPath (Get-OrchestratorPath -ProjectPath $fixtureProject -RelativePath 'missing.json')
    Set-Content -LiteralPath (Get-OrchestratorPath -ProjectPath $fixtureProject -RelativePath 'managed.txt') -Value 'alterado'

    $repairCode = Invoke-TestScript -ScriptName 'Repair-Orchestrator.ps1' -Arguments @{ ProjectPath = $fixtureProject; PackageRoot = $fixturePackage }
    Assert-Test -Condition ($repairCode -eq 0) -Message 'repair deve concluir com configuracoes ausentes ou invalidas'
    $settings = Get-JsonFileContent -Path $settingsPath
    Assert-Test -Condition ($settings.value -eq 2 -and $settings.added -eq $true) -Message 'repair deve acrescentar chaves e preservar valores'
    Assert-Test -Condition ((Get-TestFileSha256 -Path $ownedPath) -eq $ownedHash) -Message 'repair deve preservar user-owned byte a byte'
    foreach ($file in @('invalid.json', 'empty.json', 'missing.json', 'managed.txt')) {
        $expected = Get-TestFileSha256 -Path (Join-Path $fixtureTemplate $file)
        $actual = Get-TestFileSha256 -Path (Get-OrchestratorPath -ProjectPath $fixtureProject -RelativePath $file)
        Assert-Test -Condition ($actual -eq $expected) -Message ('repair deve restaurar {0}' -f $file)
    }

    Write-Host ('PASS: {0}' -f $testName) -ForegroundColor Green
    $exitCode = 0
}
catch {
    Write-Host ('FAIL: {0} - {1}' -f $testName, $_.Exception.Message) -ForegroundColor Red
}
finally {
    if ($project) { Remove-TestProjectDirectory -Path $project }
}

exit $exitCode
