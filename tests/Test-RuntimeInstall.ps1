#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
& node --test (Join-Path $PSScriptRoot 'runtime-install.test.js') (Join-Path $PSScriptRoot 'package-files.test.js')
exit $LASTEXITCODE
