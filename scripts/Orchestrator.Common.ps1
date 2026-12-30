#Requires -Version 5.1
<#
.SYNOPSIS
    Shared helpers for orchestrator installer scripts (PowerShell 5.1 compatible).
#>
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-PackageRoot {
    param(
        [string]$PackageRoot
    )

    if (-not [string]::IsNullOrWhiteSpace($PackageRoot)) {
        return (Resolve-Path -LiteralPath $PackageRoot).Path
    }

    $scriptsRoot = $PSScriptRoot
    if ([string]::IsNullOrWhiteSpace($scriptsRoot)) {
        throw 'Unable to determine package root: PSScriptRoot is empty.'
    }

    return (Resolve-Path -LiteralPath (Join-Path $scriptsRoot '..')).Path
}

function Get-ProjectRoot {
    param(
        [string]$ProjectPath
    )

    if (-not [string]::IsNullOrWhiteSpace($ProjectPath)) {
        return (Resolve-Path -LiteralPath $ProjectPath).Path
    }

    return (Get-Location).Path
}

function Get-OrchestratorRoot {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath
    )

    return (Join-Path (Get-ProjectRoot -ProjectPath $ProjectPath) '.orchestrator')
}

function Read-PackageVersion {
    param(
        [Parameter(Mandatory = $true)]
        [string]$PackageRoot
    )

    $versionFile = Join-Path $PackageRoot 'VERSION'
    if (-not (Test-Path -LiteralPath $versionFile)) {
        $versionFile = Join-Path $PackageRoot 'package\template\.orchestrator\VERSION'
    }

    if (-not (Test-Path -LiteralPath $versionFile)) {
        return $null
    }

    return ((Get-Content -LiteralPath $versionFile -Raw -Encoding UTF8).Trim())
}

function Read-WorkspaceVersion {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath
    )

    $versionFile = Join-Path (Get-OrchestratorRoot -ProjectPath $ProjectPath) 'VERSION'
    if (-not (Test-Path -LiteralPath $versionFile)) {
        return $null
    }

    return ((Get-Content -LiteralPath $versionFile -Raw -Encoding UTF8).Trim())
}

function Compare-SemVer {
    param(
        [AllowNull()]
        [string]$Left,
        [AllowNull()]
        [string]$Right
    )

    if ([string]::IsNullOrWhiteSpace($Left) -or [string]::IsNullOrWhiteSpace($Right)) {
        return 'invalid'
    }

    $parseLeft = $null
    $parseRight = $null
    $leftOk = [System.Version]::TryParse($Left.Trim(), [ref]$parseLeft)
    $rightOk = [System.Version]::TryParse($Right.Trim(), [ref]$parseRight)

    if (-not $leftOk -or -not $rightOk) {
        if ($Left.Trim() -eq $Right.Trim()) { return 'equal' }
        return 'invalid'
    }

    if ($parseLeft -eq $parseRight) { return 'equal' }
    if ($parseLeft -lt $parseRight) { return 'older' }
    return 'newer'
}

function Ensure-Directory {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path
    )

    if (-not (Test-Path -LiteralPath $Path)) {
        $null = New-Item -ItemType Directory -Force -Path $Path
    }

    return (Resolve-Path -LiteralPath $Path).Path
}

function Get-FileSha256 {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path
    )

    if (-not (Test-Path -LiteralPath $Path)) {
        return $null
    }

    $hash = Get-FileHash -LiteralPath $Path -Algorithm SHA256
    return $hash.Hash.ToLowerInvariant()
}

function Write-OrchestratorLog {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath,
        [Parameter(Mandatory = $true)]
        [string]$Message,
        [string]$Level = 'INFO',
        [string]$LogFile
    )

    $validationsDir = Join-Path (Get-OrchestratorRoot -ProjectPath $ProjectPath) 'runtime\validations'
    Ensure-Directory -Path $validationsDir | Out-Null

    if ([string]::IsNullOrWhiteSpace($LogFile)) {
        $timestamp = Get-Date -Format 'yyyyMMdd-HHmmss'
        $LogFile = Join-Path $validationsDir ("orchestrator-{0}-{1}.log" -f $timestamp, (Get-Random -Minimum 1000 -Maximum 9999))
    }

    $line = '[{0}] [{1}] {2}' -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Level, $Message
    Add-Content -LiteralPath $LogFile -Value $line -Encoding UTF8
    return $LogFile
}

function Get-InstallationLockPath {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath
    )

    return (Join-Path (Get-OrchestratorRoot -ProjectPath $ProjectPath) 'runtime\install.lock')
}

function New-InstallationLock {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath
    )

    $runtimeDir = Join-Path (Get-OrchestratorRoot -ProjectPath $ProjectPath) 'runtime'
    Ensure-Directory -Path $runtimeDir | Out-Null

    $lockPath = Get-InstallationLockPath -ProjectPath $ProjectPath
    if (Test-Path -LiteralPath $lockPath) {
        throw ('Installation lock already exists: {0}' -f $lockPath)
    }

    $lockBody = @{
        pid        = $PID
        started_at = (Get-Date).ToString('o')
        host       = $env:COMPUTERNAME
    } | ConvertTo-Json -Compress

    Set-Content -LiteralPath $lockPath -Value $lockBody -Encoding UTF8
    return $lockPath
}

function Remove-InstallationLock {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath
    )

    $lockPath = Get-InstallationLockPath -ProjectPath $ProjectPath
    if (Test-Path -LiteralPath $lockPath) {
        Remove-Item -LiteralPath $lockPath -Force
    }
}

function Test-InstallationLockAvailable {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath
    )

    $lockPath = Get-InstallationLockPath -ProjectPath $ProjectPath
    return (-not (Test-Path -LiteralPath $lockPath))
}

function Import-Manifest {
    param(
        [Parameter(Mandatory = $true)]
        [string]$PackageRoot
    )

    $manifestPath = Join-Path $PackageRoot 'package\manifest.json'
    if (-not (Test-Path -LiteralPath $manifestPath)) {
        throw ('Manifest not found: {0}' -f $manifestPath)
    }

    $raw = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8
    return ($raw | ConvertFrom-Json)
}

function Get-ManagedChecksumRecord {
    param(
        [Parameter(Mandatory = $true)]
        [string]$PackageRoot,
        [Parameter(Mandatory = $true)]
        [string]$RelativePath
    )

    $checksumPath = Join-Path $PackageRoot 'package\checksums.json'
    if (-not (Test-Path -LiteralPath $checksumPath)) {
        return $null
    }

    $checksums = Get-Content -LiteralPath $checksumPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($null -eq $checksums.files) {
        return $null
    }

    $normalized = $RelativePath -replace '\\', '/'
    foreach ($entry in $checksums.files) {
        if ($entry.path -eq $normalized) {
            return $entry
        }
    }

    return $null
}

function Test-IsJsonObject {
    param($Value)
    return ($Value -is [System.Management.Automation.PSCustomObject])
}

function Merge-JsonObjectAdditive {
    <#
    .SYNOPSIS
      Copia para $Existing apenas as chaves que o template tem e o destino nao.
      NUNCA sobrescreve valor existente do usuario. Recursivo em objetos.
    .OUTPUTS
      [bool] $true se algo foi adicionado.
    #>
    param(
        [Parameter(Mandatory = $true)]$Template,
        [Parameter(Mandatory = $true)]$Existing
    )

    $changed = $false
    foreach ($prop in $Template.PSObject.Properties) {
        $name = $prop.Name
        if (-not $Existing.PSObject.Properties[$name]) {
            $Existing | Add-Member -NotePropertyName $name -NotePropertyValue $prop.Value -Force
            $changed = $true
            continue
        }
        $templateValue = $prop.Value
        $existingValue = $Existing.$name
        if ((Test-IsJsonObject $templateValue) -and (Test-IsJsonObject $existingValue)) {
            if (Merge-JsonObjectAdditive -Template $templateValue -Existing $existingValue) {
                $changed = $true
            }
        }
    }
    return $changed
}

function Test-JsonFileReadable {
    param([Parameter(Mandatory = $true)][string]$Path)

    $raw = Get-Content -LiteralPath $Path -Raw -Encoding UTF8 -ErrorAction Stop
    if ([string]::IsNullOrWhiteSpace($raw)) { return $false }

    try {
        $raw | ConvertFrom-Json -ErrorAction Stop | Out-Null
        return $true
    }
    catch {
        return $false
    }
}

function Merge-JsonFileAdditive {
    <#
    .SYNOPSIS
      bug-003: mode=merge so pulava o arquivo existente, entao chaves NOVAS do
      template (ex.: model_flag de opencode/gemini, stale_received_ttl_hours)
      nunca chegavam a projetos ja instalados. Agora o update injeta as chaves
      ausentes preservando todos os valores do usuario.
    #>
    param(
        [Parameter(Mandatory = $true)][string]$TemplatePath,
        [Parameter(Mandatory = $true)][string]$DestinationPath,
        [switch]$DryRun
    )

    if ([IO.Path]::GetExtension($DestinationPath).ToLowerInvariant() -ne '.json') {
        return $false
    }
    $template = Get-JsonFileContent -Path $TemplatePath
    $existing = Get-JsonFileContent -Path $DestinationPath
    if ($null -eq $template -or $null -eq $existing) { return $false }
    if (-not (Test-IsJsonObject $template) -or -not (Test-IsJsonObject $existing)) {
        return $false
    }

    $merged = Merge-JsonObjectAdditive -Template $template -Existing $existing
    if (-not $merged) {
        # Sem chaves novas: ainda assim normaliza arquivo gravado com BOM por
        # versoes anteriores (quebrava migrations que leem com utf-8 puro).
        $head = New-Object byte[] 3
        try {
            $fs = [System.IO.File]::OpenRead($DestinationPath)
            try { $read = $fs.Read($head, 0, 3) } finally { $fs.Dispose() }
        }
        catch { $read = 0 }
        $hasBom = ($read -eq 3 -and $head[0] -eq 0xEF -and $head[1] -eq 0xBB -and $head[2] -eq 0xBF)
        if (-not $hasBom) { return $false }
        if ($DryRun.IsPresent) {
            Write-Host ("[DRY-RUN] normalizaria BOM -> {0}" -f $DestinationPath)
            return $false
        }
        Write-JsonFile -Path $DestinationPath -Object $existing -Depth 12
        return $false
    }
    if ($DryRun.IsPresent) {
        Write-Host ("[DRY-RUN] merge aditivo -> {0}" -f $DestinationPath)
        return $true
    }
    Write-JsonFile -Path $DestinationPath -Object $existing -Depth 12
    return $true
}

function Copy-ManagedFile {
    param(
        [Parameter(Mandatory = $true)]
        [string]$SourcePath,
        [Parameter(Mandatory = $true)]
        [string]$DestinationPath,
        [ValidateSet('managed', 'merge', 'user-owned', 'generated', 'runtime')]
        [string]$Mode = 'managed',
        [switch]$Force,
        [switch]$DryRun
    )

    $destExists = Test-Path -LiteralPath $DestinationPath

    switch ($Mode) {
        'user-owned' {
            if ($destExists) {
                return @{ action = 'skipped_user_owned'; copied = $false }
            }
        }
        'merge' {
            if ($destExists) {
                $mergedKeys = Merge-JsonFileAdditive -TemplatePath $SourcePath -DestinationPath $DestinationPath -DryRun:$DryRun
                if ($mergedKeys) {
                    return @{ action = 'merged_new_keys'; copied = $false }
                }
                return @{ action = 'skipped_merge'; copied = $false }
            }
        }
        'generated' {
            if ($destExists -and -not $Force.IsPresent) {
                return @{ action = 'skipped_generated'; copied = $false }
            }
        }
        'runtime' {
            if ($destExists -and -not $Force.IsPresent) {
                return @{ action = 'skipped_runtime'; copied = $false }
            }
        }
        'managed' {
            if ($destExists -and -not $Force.IsPresent) {
                return @{ action = 'skipped_managed_exists'; copied = $false }
            }
        }
    }

    if (-not (Test-Path -LiteralPath $SourcePath)) {
        throw ('Source file not found: {0}' -f $SourcePath)
    }

    $destParent = Split-Path -Parent $DestinationPath
    if (-not [string]::IsNullOrWhiteSpace($destParent)) {
        Ensure-Directory -Path $destParent | Out-Null
    }

    if ($DryRun.IsPresent) {
        return @{ action = 'dry_run_copy'; copied = $false; source = $SourcePath; destination = $DestinationPath }
    }

    Copy-Item -LiteralPath $SourcePath -Destination $DestinationPath -Force
    return @{ action = 'copied'; copied = $true; source = $SourcePath; destination = $DestinationPath }
}

function Apply-Manifest {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath,
        [Parameter(Mandatory = $true)]
        [string]$PackageRoot,
        [switch]$Force,
        [switch]$RefreshManaged,
        [switch]$DryRun
    )

    $manifest = Import-Manifest -PackageRoot $PackageRoot
    $projectRoot = Get-ProjectRoot -ProjectPath $ProjectPath
    $results = New-Object System.Collections.Generic.List[object]

    foreach ($entry in $manifest.files) {
        $sourceRelative = $entry.source
        $destRelative = $entry.destination
        $mode = $entry.mode

        $sourcePath = Join-Path $PackageRoot ('package\' + ($sourceRelative -replace '/', '\'))
        $destPath = Join-Path $projectRoot ($destRelative -replace '/', '\')

        if (-not (Test-Path -LiteralPath $sourcePath)) {
            throw ('Manifest source missing: {0}' -f $sourcePath)
        }

        $shouldCopy = $true
        $destExists = Test-Path -LiteralPath $destPath

        if ($mode -eq 'user-owned' -and $destExists) {
            $shouldCopy = $false
        }
        elseif ($mode -eq 'merge' -and $destExists) {
            $shouldCopy = $false
            # bug-003: injeta chaves novas do template sem tocar nos valores do usuario.
            $mergedKeys = Merge-JsonFileAdditive -TemplatePath $sourcePath -DestinationPath $destPath -DryRun:$DryRun
            if ($mergedKeys) {
                $results.Add([pscustomobject]@{
                        destination = $destRelative
                        mode        = $mode
                        action      = 'merged_new_keys'
                    }) | Out-Null
                continue
            }
        }
        elseif ($mode -eq 'managed' -and $destExists -and -not $Force.IsPresent `
                -and -not $RefreshManaged.IsPresent) {
            # 'managed' = arquivo do PACOTE. Sem RefreshManaged o update so copiava
            # quando ausente, entao toda correcao de CONTEUDO ficava presa no
            # template (guard, profiles, skills nunca chegavam aos projetos ja
            # instalados). O update passa a atualiza-los; user-owned e merge
            # seguem protegidos.
            $shouldCopy = $false
        }
        elseif (($mode -eq 'generated' -or $mode -eq 'runtime') -and $destExists -and -not $Force.IsPresent) {
            $shouldCopy = $false
        }

        if (-not $shouldCopy) {
            $results.Add([pscustomobject]@{
                    destination = $destRelative
                    mode        = $mode
                    action      = 'skipped'
                }) | Out-Null
            continue
        }

        $copyParams = @{
            SourcePath      = $sourcePath
            DestinationPath = $destPath
            Mode            = [string]$mode
        }
        if ($Force.IsPresent) { $copyParams.Force = $true }
        # Copy-ManagedFile refaz a checagem de 'managed existente' por conta
        # propria; sem repassar o Force aqui, a decisao do RefreshManaged acima
        # era descartada na segunda camada e o arquivo continuava sem atualizar.
        if ($RefreshManaged.IsPresent -and $mode -eq 'managed') { $copyParams.Force = $true }
        if ($DryRun.IsPresent) { $copyParams.DryRun = $true }
        try {
            $copyResult = Copy-ManagedFile @copyParams
        }
        catch {
            throw ('Copy failed for {0}: {1}' -f $destRelative, $_.Exception.Message)
        }
        $results.Add([pscustomobject]@{
                destination = $destRelative
                mode        = $mode
                action      = $copyResult.action
                copied      = $copyResult.copied
            }) | Out-Null
    }

    return $results.ToArray()
}

function Copy-TemplateTree {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath,
        [Parameter(Mandatory = $true)]
        [string]$PackageRoot,
        [switch]$Force,
        [switch]$DryRun
    )

    $sourceRoot = Join-Path $PackageRoot 'package\template\.orchestrator'
    $destRoot = Get-OrchestratorRoot -ProjectPath $ProjectPath

    if (-not (Test-Path -LiteralPath $sourceRoot)) {
        throw ('Template root not found: {0}' -f $sourceRoot)
    }

    $modeByDestination = @{}
    if ($Force.IsPresent) {
        $manifest = Import-Manifest -PackageRoot $PackageRoot
        foreach ($entry in $manifest.files) {
            $modeByDestination[($entry.destination -replace '\\', '/')] = $entry.mode
        }
    }

    Ensure-Directory -Path $destRoot | Out-Null
    $copied = 0
    $skipped = 0

    Get-ChildItem -LiteralPath $sourceRoot -Recurse -File -Force | ForEach-Object {
        $relative = $_.FullName.Substring($sourceRoot.Length).TrimStart('\', '/')
        $destPath = Join-Path $destRoot $relative
        $destExists = Test-Path -LiteralPath $destPath

        if ($destExists) {
            $key = '.orchestrator/' + ($relative -replace '\\', '/')
            $mode = $modeByDestination[$key]
            if (-not $Force.IsPresent -or $mode -eq 'user-owned') {
                $skipped++
                return
            }

            if ($mode -eq 'merge') {
                # Leave existing content for Apply-Manifest, except broken JSON.
                if ([IO.Path]::GetExtension($destPath) -ne '.json' -or
                    (Test-JsonFileReadable -Path $destPath)) {
                    $skipped++
                    return
                }
                if (-not $DryRun.IsPresent) {
                    Write-Host ('[AVISO] Restaurando JSON invalido ou vazio: {0}' -f $destPath)
                }
            }
        }

        if ($DryRun.IsPresent) {
            $copied++
            return
        }

        $parent = Split-Path -Parent $destPath
        if (-not [string]::IsNullOrWhiteSpace($parent)) {
            Ensure-Directory -Path $parent | Out-Null
        }

        Copy-Item -LiteralPath $_.FullName -Destination $destPath -Force
        $copied++
    }

    return @{ copied = $copied; skipped = $skipped }
}

function Test-ShouldExcludeFromOrchestratorBackup {
    param(
        [Parameter(Mandatory = $true)]
        [string]$RelativePath
    )

    $normalized = ($RelativePath -replace '\\', '/').TrimStart([char]'/', [char]'\')
    if ($normalized -eq 'backups' -or $normalized.StartsWith('backups/', [System.StringComparison]::Ordinal)) {
        return $true
    }

    return $false
}

function Copy-BackupTree {
    param(
        [Parameter(Mandatory = $true)]
        [string]$SourceRoot,
        [Parameter(Mandatory = $true)]
        [string]$DestinationRoot,
        [Parameter(Mandatory = $true)]
        [string]$RootRelative
    )

    $excludeBackups = ($RootRelative -replace '\\', '/') -eq '.orchestrator'

    Get-ChildItem -LiteralPath $SourceRoot -Recurse -Force | ForEach-Object {
        $relative = $_.FullName.Substring($SourceRoot.Length).TrimStart('\', '/')
        if ($excludeBackups -and (Test-ShouldExcludeFromOrchestratorBackup -RelativePath $relative)) {
            return
        }

        $destPath = Join-Path $DestinationRoot $relative
        if ($_.PSIsContainer) {
            Ensure-Directory -Path $destPath | Out-Null
            return
        }

        $parent = Split-Path -Parent $destPath
        if (-not [string]::IsNullOrWhiteSpace($parent)) {
            Ensure-Directory -Path $parent | Out-Null
        }

        Copy-Item -LiteralPath $_.FullName -Destination $destPath -Force
    }
}

function New-BackupBundle {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath,
        [Parameter(Mandatory = $true)]
        [string[]]$Paths,
        [string]$Label = 'manual'
    )

    $orchestratorRoot = Get-OrchestratorRoot -ProjectPath $ProjectPath
    $timestamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $backupRoot = Join-Path $orchestratorRoot ("backups\{0}-{1}" -f $timestamp, $Label)
    Ensure-Directory -Path $backupRoot | Out-Null

    $projectRoot = Get-ProjectRoot -ProjectPath $ProjectPath
    $manifestEntries = New-Object System.Collections.Generic.List[object]

    foreach ($relative in $Paths) {
        $normalized = $relative -replace '/', '\'
        $sourcePath = Join-Path $projectRoot $normalized
        if (-not (Test-Path -LiteralPath $sourcePath)) {
            continue
        }

        $destPath = Join-Path $backupRoot $normalized
        $parent = Split-Path -Parent $destPath
        if (-not [string]::IsNullOrWhiteSpace($parent)) {
            Ensure-Directory -Path $parent | Out-Null
        }

        $rootRelative = ($relative -replace '\\', '/').TrimEnd([char]'/')
        $sha256 = $null
        $itemType = 'file'

        if (Test-Path -LiteralPath $sourcePath -PathType Container) {
            $itemType = 'directory'
            Ensure-Directory -Path $destPath | Out-Null
            Copy-BackupTree -SourceRoot $sourcePath -DestinationRoot $destPath -RootRelative $rootRelative
        }
        else {
            Copy-Item -LiteralPath $sourcePath -Destination $destPath -Force
            $sha256 = Get-FileSha256 -Path $sourcePath
        }

        $manifestEntries.Add([pscustomobject]@{
                path         = ($relative -replace '\\', '/')
                item_type    = $itemType
                sha256       = $sha256
                backed_up_at = (Get-Date).ToString('o')
            }) | Out-Null
    }

    $manifest = @{
        label      = $Label
        created_at = (Get-Date).ToString('o')
        project    = $projectRoot
        entries    = $manifestEntries.ToArray()
    }

    $manifestPath = Join-Path $backupRoot 'manifest.json'
    Set-Content -LiteralPath $manifestPath -Value ($manifest | ConvertTo-Json -Depth 6) -Encoding UTF8
    return $backupRoot
}

function Test-PackageIntegrity {
    param(
        [Parameter(Mandatory = $true)]
        [string]$PackageRoot
    )

    $errors = New-Object System.Collections.Generic.List[string]

    $manifestPath = Join-Path $PackageRoot 'package\manifest.json'
    if (-not (Test-Path -LiteralPath $manifestPath)) {
        $errors.Add('Missing package/manifest.json') | Out-Null
    }

    $templateRoot = Join-Path $PackageRoot 'package\template\.orchestrator'
    if (-not (Test-Path -LiteralPath $templateRoot)) {
        $errors.Add('Missing package/template/.orchestrator') | Out-Null
    }

    if ($errors.Count -eq 0) {
        try {
            $manifest = Import-Manifest -PackageRoot $PackageRoot
            foreach ($entry in $manifest.files) {
                $sourcePath = Join-Path $PackageRoot ('package\' + ($entry.source -replace '/', '\'))
                if (-not (Test-Path -LiteralPath $sourcePath)) {
                    $errors.Add(('Manifest source missing: {0}' -f $entry.source)) | Out-Null
                }
            }
        }
        catch {
            $errors.Add(('Manifest parse error: {0}' -f $_.Exception.Message)) | Out-Null
        }
    }

    return @{
        ok     = ($errors.Count -eq 0)
        errors = @($errors)
    }
}

# Agentes classe IDE (Electron GUI): exec-probe boota a interface em vez de responder (bug-001).
# Presenca via Get-Command basta; nunca executar --version/--help nesses binarios.
$script:IdeAgents = @('cursor', 'kiro')

function Test-IsIdeAgent {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Name
    )
    return ($script:IdeAgents -contains $Name.ToLowerInvariant())
}

function Resolve-CommandExecutable {
    <#
    .SYNOPSIS
        Prefere shims .cmd/.exe no Windows (evita openwolf.ps1 que trava via Process.Start).
        Tambem procura em ~/.local/bin e npm global quando o PATH da sessao esta incompleto.
    #>
    param(
        [Parameter(Mandatory = $true)]
        [string]$Name
    )

    $all = @(Get-Command $Name -All -ErrorAction SilentlyContinue)

    if ($all.Count -eq 0) {
        $candidates = @(
            (Join-Path $env:USERPROFILE ".local\bin\$Name.exe"),
            (Join-Path $env:USERPROFILE ".local\bin\$Name.cmd"),
            (Join-Path $env:USERPROFILE ".local\bin\$Name"),
            (Join-Path $env:APPDATA "npm\$Name.cmd"),
            (Join-Path $env:APPDATA "npm\$Name.exe"),
            (Join-Path $env:APPDATA "npm\$Name.ps1")
        )
        foreach ($c in $candidates) {
            if (Test-Path -LiteralPath $c) {
                return [pscustomobject]@{
                    Name   = $Name
                    Source = $c
                }
            }
        }
        return $null
    }

    $preferred = $all | Where-Object {
        $ext = [IO.Path]::GetExtension($_.Source).ToLowerInvariant()
        $ext -in @('.cmd', '.exe', '.bat')
    } | Select-Object -First 1

    if ($preferred) { return $preferred }

    # Evita .ps1 como primeira escolha
    $nonPs1 = $all | Where-Object {
        [IO.Path]::GetExtension($_.Source).ToLowerInvariant() -ne '.ps1'
    } | Select-Object -First 1

    if ($nonPs1) { return $nonPs1 }
    return $all[0]
}

function Show-RuntimeBinaryStatus {
    param([Parameter(Mandatory = $true)][string]$PackageRoot)

    if ($env:ORCHESTRATOR_PROPAGATING -eq '1') { return }
    $cli = Join-Path $PackageRoot 'bin/orchestrator.js'
    $hint = 'node "{0}" runtime install' -f $cli
    try {
        $windowsHost = $env:OS -eq 'Windows_NT'
        $name = 'orchestrator-runtime-rs'
        $userHome = $env:HOME
        if ($windowsHost) {
            $name += '.exe'
            $userHome = $env:USERPROFILE
        }
        if (-not $userHome) { $userHome = $HOME }
        $installed = Join-Path $userHome ".orchestrator-ia/bin/$name"
        $source = Join-Path $PackageRoot 'runtime-rs'
        $packageBin = Join-Path $source "target/release/$name"
        $candidate = $installed
        if ($env:ORCHESTRATOR_RUNTIME_BIN) {
            $candidate = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($env:ORCHESTRATOR_RUNTIME_BIN)
            if ($candidate -ne $installed) { $hint += '; corrija ou remova ORCHESTRATOR_RUNTIME_BIN para usar o binario instalado' }
        }
        elseif (Test-Path -LiteralPath $packageBin -PathType Leaf) {
            $candidate = $packageBin
            $hint += '; atualize ou remova tambem o binario de runtime-rs/target/release, que tem precedencia'
        }
        $manifest = Get-Content -LiteralPath (Join-Path $source 'Cargo.toml') -Raw -Encoding UTF8
        $section = [regex]::Match($manifest, '(?m)^\[package\][ \t]*\r?\n(?<body>(?:[^\[]|(?<!\n)\[)*)')
        $expected = [regex]::Match($section.Groups['body'].Value, '(?m)^\s*version\s*=\s*"([^"]+)"').Groups[1].Value
        if (-not $expected) { throw 'Versao do runtime ausente no manifesto Cargo.' }
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            $probe = Invoke-ExternalCommand -FilePath $candidate -ArgumentList @('--version') -TimeoutSeconds 15
            $actual = [regex]::Match($probe.stdout.Trim(), '(?:^|[ \t])v?(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.+-]+)?)$').Groups[1].Value
            if ($probe.exit_code -eq 0 -and $actual -ceq $expected) { return }
        }
        Write-Host "[AVISO] Runtime Rust ausente, incompativel ou sem resposta (esperado: $expected). Execute: $hint"
    }
    catch {
        Write-Host "[AVISO] Nao foi possivel conferir o runtime Rust. Execute: $hint"
    }
}

function Invoke-ExternalCommand {
    param(
        [Parameter(Mandatory = $true)]
        [string]$FilePath,
        $ArgumentList = @(),
        [int]$TimeoutSeconds = 30,
        [string]$WorkingDirectory,
        [switch]$EchoOutput,
        [int]$HeartbeatSeconds = 0
    )

    # Normaliza argumentos (string unica ou array)
    $argArray = @()
    if ($ArgumentList -is [System.Array]) {
        $argArray = @($ArgumentList | ForEach-Object { [string]$_ })
    }
    elseif (-not [string]::IsNullOrWhiteSpace([string]$ArgumentList)) {
        $argArray = @([string]$ArgumentList)
    }

    function Quote-Arg([string]$Value) {
        if ($Value -match '[\s"]') {
            return '"' + ($Value -replace '"', '\"') + '"'
        }
        return $Value
    }

    $fileName = $FilePath
    $argsFinal = $argArray

    # Shims npm (.ps1/.cmd) nao sao PE — executar via host adequado
    $ext = [IO.Path]::GetExtension($FilePath).ToLowerInvariant()
    if ($ext -eq '.ps1') {
        $psHost = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
        if (-not (Test-Path -LiteralPath $psHost)) {
            $psCmd = Get-Command powershell.exe -ErrorAction SilentlyContinue
            if ($psCmd) { $psHost = $psCmd.Source }
        }
        $fileName = $psHost
        $argsFinal = @('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', $FilePath) + $argArray
    }
    elseif ($ext -eq '.cmd' -or $ext -eq '.bat') {
        $fileName = Join-Path $env:SystemRoot 'System32\cmd.exe'
        $tail = (@(Quote-Arg $FilePath) + ($argArray | ForEach-Object { Quote-Arg $_ })) -join ' '
        $argsFinal = @('/d', '/c', $tail)
    }

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $fileName
    $psi.Arguments = (($argsFinal | ForEach-Object { Quote-Arg ([string]$_) }) -join ' ')
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true

    if (-not [string]::IsNullOrWhiteSpace($WorkingDirectory)) {
        $psi.WorkingDirectory = $WorkingDirectory
    }

    try {
        $process = New-Object System.Diagnostics.Process
        $process.StartInfo = $psi
        $null = $process.Start()
    }
    catch {
        return @{
            timed_out = $false
            exit_code = 1
            stdout    = ''
            stderr    = $_.Exception.Message
        }
    }

    # Leitura assincrona: evita deadlock de pipe cheio e permite eco ao vivo.
    $stdoutSb = New-Object System.Text.StringBuilder
    $stderrSb = New-Object System.Text.StringBuilder
    $streamAction = {
        if ($null -ne $EventArgs.Data) {
            [void]$Event.MessageData.Buffer.AppendLine($EventArgs.Data)
            if ($Event.MessageData.Echo) { Write-Host ($Event.MessageData.Prefix + $EventArgs.Data) }
        }
    }
    $outSub = Register-ObjectEvent -InputObject $process -EventName OutputDataReceived -MessageData ([pscustomobject]@{ Buffer = $stdoutSb; Echo = [bool]$EchoOutput; Prefix = '  > ' }) -Action $streamAction
    $errSub = Register-ObjectEvent -InputObject $process -EventName ErrorDataReceived -MessageData ([pscustomobject]@{ Buffer = $stderrSb; Echo = [bool]$EchoOutput; Prefix = '  ! ' }) -Action $streamAction
    $process.BeginOutputReadLine()
    $process.BeginErrorReadLine()

    $startedAt = [DateTime]::UtcNow
    $deadline = $startedAt.AddSeconds($TimeoutSeconds)
    $nextBeat = [DateTime]::MaxValue
    if ($HeartbeatSeconds -gt 0) { $nextBeat = $startedAt.AddSeconds($HeartbeatSeconds) }
    $timedOut = $false

    while (-not $process.HasExited) {
        if ([DateTime]::UtcNow -ge $deadline) {
            $timedOut = $true
            try { $process.Kill() } catch { }
            break
        }
        if ([DateTime]::UtcNow -ge $nextBeat) {
            $elapsedS = [int](([DateTime]::UtcNow - $startedAt).TotalSeconds)
            Write-Host ("[INFO] processo em execucao ha {0}s (timeout {1}s)" -f $elapsedS, $TimeoutSeconds)
            $nextBeat = [DateTime]::UtcNow.AddSeconds($HeartbeatSeconds)
        }
        Start-Sleep -Milliseconds 250
    }

    # WaitForExit sem argumento garante flush dos handlers assincronos.
    if ($timedOut) { $null = $process.WaitForExit(5000) } else { $process.WaitForExit() }
    Start-Sleep -Milliseconds 200
    foreach ($sub in @($outSub, $errSub)) {
        if ($sub) {
            Unregister-Event -SourceIdentifier $sub.Name -ErrorAction SilentlyContinue
            Remove-Job -Id $sub.Id -Force -ErrorAction SilentlyContinue
        }
    }

    $exitCode = -1
    if (-not $timedOut) { $exitCode = $process.ExitCode }
    if ($timedOut) { [void]$stderrSb.AppendLine('Process timed out') }

    return @{
        timed_out = $timedOut
        exit_code = $exitCode
        stdout    = $stdoutSb.ToString()
        stderr    = $stderrSb.ToString()
    }
}

function Get-JsonFileContent {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path
    )

    if (-not (Test-Path -LiteralPath $Path)) {
        return $null
    }

    $raw = Get-Content -LiteralPath $Path -Raw -Encoding UTF8
    return ($raw | ConvertFrom-Json)
}

function Write-JsonFile {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path,
        [Parameter(Mandatory = $true)]
        $Object,
        [int]$Depth = 8
    )

    $parent = Split-Path -Parent $Path
    if (-not [string]::IsNullOrWhiteSpace($parent)) {
        Ensure-Directory -Path $parent | Out-Null
    }

    # UTF-8 SEM BOM: 'Set-Content -Encoding UTF8' no PS 5.1 grava BOM, e
    # consumidores Python que leem com encoding="utf-8" quebram no
    # (migrations do proprio pacote falharam assim em 8 projetos na 0.4.27).
    $json = ($Object | ConvertTo-Json -Depth $Depth)
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $json, $utf8NoBom)
}

function Get-AgentNpmPackageMap {
    return @{
        'claude'          = '@anthropic-ai/claude-code'
        'codex'           = '@openai/codex'
        'gemini'          = '@google/gemini-cli'
        'opencode'        = 'opencode-ai'
        'qwen'            = '@qwen-code/qwen-code'
        'qwen-code'       = '@qwen-code/qwen-code'
        'copilot'         = '@github/copilot'
        'github-copilot'  = '@github/copilot'
        'aider'           = 'aider'
        'continue'        = '@continuedev/cli'
    }
}

function Get-AgentNativeInstallerMap {
    # Agentes cuja instalacao NATIVA nao sabe se auto-atualizar: o CLI so imprime
    # o comando manual. A URL fica curada AQUI de proposito — executar o comando
    # lido da saida do CLI seria injecao: qualquer texto que ele imprimisse
    # viraria codigo. O script e baixado para arquivo (auditavel, com hash no
    # log) e so entao executado.
    return @{
        'kimi'      = @{ url = 'https://code.kimi.com/kimi-code/install.ps1'; os = 'windows' }
        'kimi-code' = @{ url = 'https://code.kimi.com/kimi-code/install.ps1'; os = 'windows' }
    }
}

function Get-AgentChocolateyPackageMap {
    # IDs Chocolatey usados no fallback de Update-Agents (0.4.17+).
    return @{
        'opencode' = 'opencode'
    }
}

function Get-AgentScoopPackageMap {
    return @{
        'opencode' = 'opencode'
        'gemini'   = 'gemini-cli'
    }
}

function Get-AdapterVendorMap {
    return @{
        'claude'     = 'claude'
        'codex'      = 'codex'
        'gemini'     = 'gemini'
        'kimi'       = 'kimi'
        'kimi-code'  = 'kimi'
        'cursor'     = 'cursor'
        'opencode'   = 'opencode'
    }
}

function Guess-InstallationMethod {
    param(
        [Parameter(Mandatory = $true)]
        [string]$CommandPath
    )

    $normalized = $CommandPath.ToLowerInvariant()

    if ($normalized -match '\\appdata\\roaming\\npm\\') { return 'npm' }
    if ($normalized -match '\\node_modules\\') { return 'npm' }
    if ($normalized -match '\\scoop\\') { return 'scoop' }
    if ($normalized -match '\\chocolatey\\') { return 'chocolatey' }
    if ($normalized -match '\\program files\\') { return 'program_files' }
    if ($normalized -match '\\.cargo\\bin\\') { return 'cargo' }
    if ($normalized -match '\\pipx\\') { return 'pipx' }
    if ($normalized -match '\\winget\\') { return 'winget' }

    return 'unknown'
}

function Sync-WorkspaceVersion {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath,
        [Parameter(Mandatory = $true)]
        [string]$Version,
        [switch]$DryRun
    )

    $versionPath = Join-Path (Get-OrchestratorRoot -ProjectPath $ProjectPath) 'VERSION'
    if ($DryRun.IsPresent) {
        return $versionPath
    }

    Set-Content -LiteralPath $versionPath -Value $Version -Encoding UTF8
    return $versionPath
}

function Sync-PackageSource {
    <#
    .SYNOPSIS
        Atualiza o pacote local quando PackageRoot for um clone git (cache ou repo).
        Nunca aborta o update do workspace — falhas viram aviso.
    #>
    param(
        [Parameter(Mandatory = $true)]
        [string]$PackageRoot,
        [string]$Branch = 'develop',
        [switch]$DryRun
    )

    if ($env:ORCHESTRATOR_SKIP_PACKAGE_SYNC -eq '1') {
        Write-Host '[INFO] Sync do pacote ignorado (ORCHESTRATOR_SKIP_PACKAGE_SYNC=1).'
        return $false
    }

    $gitDir = Join-Path $PackageRoot '.git'
    if (-not (Test-Path -LiteralPath $gitDir)) {
        Write-Host '[INFO] Pacote sem .git; sync remoto ignorado.'
        return $false
    }

    $git = Get-Command git -ErrorAction SilentlyContinue
    if (-not $git) {
        Write-Host '[AVISO] git nao encontrado; sync do pacote ignorado.'
        return $false
    }

    Write-Host ("[INFO] Sincronizando pacote git ({0})..." -f $Branch)
    if ($DryRun.IsPresent) {
        Write-Host ('[DRY-RUN] git -C {0} fetch/pull {1}' -f $PackageRoot, $Branch)
        return $true
    }

    $previousEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $shallowState = (& $git.Source -C $PackageRoot rev-parse --is-shallow-repository 2>$null | Out-String).Trim()
        $shallowStateCode = $LASTEXITCODE
        $isShallowRepository = ($shallowStateCode -eq 0 -and $shallowState -eq 'true')
        $fetchArgs = @('-C', $PackageRoot, 'fetch')
        if ($isShallowRepository) {
            Write-Host '[AVISO] Repositorio do pacote ja possui historia truncada (shallow); mantendo fetch --depth 1. Para restaurar: git fetch --unshallow origin'
            $fetchArgs += @('--depth', '1')
        }
        elseif ($shallowStateCode -ne 0) {
            Write-Host '[AVISO] Estado shallow do pacote nao pode ser determinado; fetch seguira sem limite de profundidade para preservar a historia.'
        }
        $fetchArgs += @('origin', $Branch)

        $null = & $git.Source @fetchArgs 2>&1
        $fetchCode = $LASTEXITCODE
        $syncCode = $fetchCode
        if ($fetchCode -eq 0) {
            if ($isShallowRepository) {
                $null = & $git.Source -C $PackageRoot checkout -q FETCH_HEAD 2>&1
                $syncCode = $LASTEXITCODE
            }
            else {
                $null = & $git.Source -C $PackageRoot merge --ff-only "origin/$Branch" 2>&1
                $syncCode = $LASTEXITCODE
                if ($syncCode -ne 0) {
                    $null = & $git.Source -C $PackageRoot pull --ff-only origin $Branch 2>&1
                    $syncCode = $LASTEXITCODE
                }
            }
        }
        elseif (-not $isShallowRepository) {
            $null = & $git.Source -C $PackageRoot pull --ff-only 2>&1
            $syncCode = $LASTEXITCODE
        }

        if ($syncCode -ne 0) {
            Write-Host '[AVISO] Nao foi possivel atualizar o pacote via git; continuando com a copia local.'
            return $false
        }

        Write-Host '[OK] Pacote sincronizado.'
        return $true
    }
    catch {
        Write-Host ("[AVISO] Sync do pacote ignorado: {0}" -f $_.Exception.Message)
        return $false
    }
    finally {
        $ErrorActionPreference = $previousEap
    }
}

# ---------------------------------------------------------------------------
# 0.4.20 — registry de projetos + detecção de workspace do pacote
# ---------------------------------------------------------------------------

function Get-ProjectRegistryPath {
    if (-not [string]::IsNullOrWhiteSpace($env:ORCHESTRATOR_PROJECTS_REGISTRY)) {
        return $env:ORCHESTRATOR_PROJECTS_REGISTRY
    }
    $base = Join-Path $env:LOCALAPPDATA 'StarFusion\orchestrator'
    return (Join-Path $base 'projects.json')
}

function Read-ProjectRegistry {
    $path = Get-ProjectRegistryPath
    if (-not (Test-Path -LiteralPath $path)) {
        return [pscustomobject]@{
            projects       = @()
            discover_roots = @('D:\StarFusion')
        }
    }
    try {
        $obj = Get-Content -LiteralPath $path -Raw -Encoding UTF8 | ConvertFrom-Json
        if (-not $obj.PSObject.Properties['projects']) {
            $obj | Add-Member -NotePropertyName projects -NotePropertyValue @() -Force
        }
        if (-not $obj.PSObject.Properties['discover_roots'] -or $null -eq $obj.discover_roots) {
            $obj | Add-Member -NotePropertyName discover_roots -NotePropertyValue @('D:\StarFusion') -Force
        }
        # Normaliza projects para array
        if ($null -eq $obj.projects) { $obj.projects = @() }
        elseif ($obj.projects -isnot [System.Array]) { $obj.projects = @($obj.projects) }
        return $obj
    }
    catch {
        Write-Host ("[AVISO] Registry corrompido ({0}); recriando." -f $path)
        return [pscustomobject]@{
            projects       = @()
            discover_roots = @('D:\StarFusion')
        }
    }
}

function Save-ProjectRegistry {
    param(
        [Parameter(Mandatory = $true)]
        $Registry,
        [switch]$DryRun
    )
    $path = Get-ProjectRegistryPath
    if ($DryRun.IsPresent) {
        Write-Host ("[DRY-RUN] Save-ProjectRegistry -> {0}" -f $path)
        return $path
    }
    Ensure-Directory -Path (Split-Path -Parent $path) | Out-Null
    $json = $Registry | ConvertTo-Json -Depth 6
    Set-Content -LiteralPath $path -Value $json -Encoding UTF8
    return $path
}

function Test-IsOrchestratorTestProject {
    param([Parameter(Mandatory = $true)][string]$ProjectPath)
    # Fixtures de testes PowerShell — nunca poluir o registry GLOBAL.
    # Quando ORCHESTRATOR_PROJECTS_REGISTRY aponta para um registry isolado
    # (Test-ProjectPropagate), nao ha registry global a proteger e a fixture
    # PRECISA ser registrada — sem esta excecao a suite reprovava 'install
    # registra projeto no registry' e 'propagate atualiza registrado' (bug-032).
    if (-not [string]::IsNullOrWhiteSpace($env:ORCHESTRATOR_PROJECTS_REGISTRY)) { return $false }
    if ($ProjectPath -match '(?i)[\\/]Temp[\\/]orchestrator-tests-') { return $true }
    if ($ProjectPath -match '(?i)AppData[\\/]Local[\\/]Temp[\\/]orchestrator-tests-') { return $true }
    return $false
}

function Prune-OrchestratorProjectRegistry {
    <#
    .SYNOPSIS
      Remove entradas inexistentes e fixtures Temp/orchestrator-tests-* do registry.
    #>
    param([switch]$DryRun)
    $reg = Read-ProjectRegistry
    $kept = [System.Collections.Generic.List[object]]::new()
    $removed = 0
    foreach ($p in @($reg.projects)) {
        if ($null -eq $p) { continue }
        $pp = [string]$p.path
        if ([string]::IsNullOrWhiteSpace($pp)) { $removed++; continue }
        if (Test-IsOrchestratorTestProject -ProjectPath $pp) { $removed++; continue }
        if (-not (Test-Path -LiteralPath $pp)) { $removed++; continue }
        if (-not (Test-Path -LiteralPath (Join-Path $pp '.orchestrator'))) { $removed++; continue }
        $kept.Add($p) | Out-Null
    }
    if ($removed -gt 0) {
        Write-Host ("[OK] Prune registry: removidas {0} entradas (restam {1})" -f $removed, $kept.Count)
        $reg.projects = @($kept.ToArray())
        Save-ProjectRegistry -Registry $reg -DryRun:$DryRun | Out-Null
    }
    return [pscustomobject]@{ removed = $removed; kept = $kept.Count }
}

function Register-OrchestratorProject {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath,
        [string]$Version,
        [switch]$DryRun
    )
    if (-not (Test-Path -LiteralPath (Join-Path $ProjectPath '.orchestrator'))) {
        return $null
    }
    try {
        $resolved = (Resolve-Path -LiteralPath $ProjectPath).Path
    }
    catch {
        return $null
    }
    if (Test-IsOrchestratorTestProject -ProjectPath $resolved) {
        Write-Host ("[SKIP] Registry: projeto de teste nao registrado ({0})" -f $resolved)
        return $null
    }
    if ([string]::IsNullOrWhiteSpace($Version)) {
        $Version = Read-WorkspaceVersion -ProjectPath $resolved
    }
    $reg = Read-ProjectRegistry
    # Prune oportunista a cada register
    $list = [System.Collections.Generic.List[object]]::new()
    foreach ($p in @($reg.projects)) {
        if ($null -eq $p) { continue }
        $pp = [string]$p.path
        if ([string]::IsNullOrWhiteSpace($pp)) { continue }
        if (Test-IsOrchestratorTestProject -ProjectPath $pp) { continue }
        if (-not (Test-Path -LiteralPath $pp)) { continue }
        if (-not [string]::Equals($pp, $resolved, [StringComparison]::OrdinalIgnoreCase)) {
            $list.Add($p) | Out-Null
        }
    }
    $list.Add([pscustomobject]@{
            path      = $resolved
            last_seen = (Get-Date).ToUniversalTime().ToString('o')
            version   = $Version
        }) | Out-Null
    $reg.projects = @($list.ToArray())
    Save-ProjectRegistry -Registry $reg -DryRun:$DryRun | Out-Null
    Write-Host ("[OK] Projeto registrado: {0} (v={1})" -f $resolved, $Version)
    return $resolved
}

function Test-IsOrchestratorPackageWorkspace {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectPath,
        [Parameter(Mandatory = $true)]
        [string]$PackageRoot
    )
    try {
        $proj = (Resolve-Path -LiteralPath $ProjectPath).Path.TrimEnd('\', '/')
        $pkg = (Resolve-Path -LiteralPath $PackageRoot).Path.TrimEnd('\', '/')
    }
    catch {
        return $false
    }
    if ([string]::Equals($proj, $pkg, [StringComparison]::OrdinalIgnoreCase)) {
        return $true
    }
    $pj = Join-Path $ProjectPath 'package.json'
    if (Test-Path -LiteralPath $pj) {
        try {
            $j = Get-Content -LiteralPath $pj -Raw -Encoding UTF8 | ConvertFrom-Json
            if ($j.name -eq '@starfusion/orchestrator') { return $true }
        }
        catch { }
    }
    return $false
}

function Find-OrchestratorProjects {
    <#
    .SYNOPSIS
        Descobre pastas com .orchestrator/VERSION sob raízes (profundidade limitada).
    #>
    param(
        [string[]]$Roots,
        [int]$MaxDepth = 3
    )
    $found = [System.Collections.Generic.List[string]]::new()
    foreach ($root in @($Roots)) {
        if ([string]::IsNullOrWhiteSpace($root) -or -not (Test-Path -LiteralPath $root)) {
            continue
        }
        $versionHere = Join-Path $root '.orchestrator\VERSION'
        if (Test-Path -LiteralPath $versionHere) {
            try { $found.Add((Resolve-Path -LiteralPath $root).Path) | Out-Null } catch { }
        }
        try {
            Get-ChildItem -LiteralPath $root -Directory -Force -ErrorAction SilentlyContinue |
                ForEach-Object {
                    $v1 = Join-Path $_.FullName '.orchestrator\VERSION'
                    if (Test-Path -LiteralPath $v1) {
                        $found.Add($_.FullName) | Out-Null
                    }
                    if ($MaxDepth -ge 3) {
                        Get-ChildItem -LiteralPath $_.FullName -Directory -Force -ErrorAction SilentlyContinue |
                            ForEach-Object {
                                $v2 = Join-Path $_.FullName '.orchestrator\VERSION'
                                if (Test-Path -LiteralPath $v2) {
                                    $found.Add($_.FullName) | Out-Null
                                }
                            }
                    }
                }
        }
        catch { }
    }
    return @($found | Select-Object -Unique)
}
