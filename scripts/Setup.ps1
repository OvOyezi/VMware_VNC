#requires -Version 7.0
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Push-Location $root
try {
    if (-not $env:CARGO_HOME) { $env:CARGO_HOME = Join-Path $root '.local/cargo' }
    if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $root 'target' }
    & cargo build --locked --workspace --release
    if ($LASTEXITCODE) { throw "Cargo exited with $LASTEXITCODE" }
    $app = if ($IsWindows) { 'vmware-vnc.exe' } else { 'vmware-vnc' }
    $exe = Join-Path $env:CARGO_TARGET_DIR "release/$app"
    & $exe --version
    if ($LASTEXITCODE) { throw 'The newly built executable could not start.' }
    Get-Item -LiteralPath $exe | Select-Object -ExpandProperty FullName
} finally { Pop-Location }
