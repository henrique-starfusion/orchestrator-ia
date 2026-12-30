#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
& node --test (Join-Path $PSScriptRoot 'runtime-bin.test.js')
exit $LASTEXITCODE
