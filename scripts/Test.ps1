#requires -Version 7.0
[CmdletBinding()]
param()
$ErrorActionPreference='Stop'
$root=Split-Path $PSScriptRoot
Push-Location $root
try {
    if (-not $env:CARGO_HOME) {$env:CARGO_HOME=Join-Path $root '.local/cargo'}
    if (-not $env:CARGO_TARGET_DIR) {$env:CARGO_TARGET_DIR=Join-Path $root 'target'}
    foreach ($key in 'HOST','PORT','URL','PASSWORD_ENV','TIMEOUT','ACTION_TIMEOUT','SCREENSHOT_MODE','ENCODING','MAX_SESSIONS','MAX_PENDING','IDLE_TIMEOUT','TLS_CA_FILE') {
        Remove-Item -LiteralPath "Env:VNC_$key" -ErrorAction SilentlyContinue
    }
    $env:VNC_PROFILES_FILE=''
    & cargo fmt --all -- --check
    if ($LASTEXITCODE) {throw 'Rust formatting check failed.'}
    & cargo test --workspace --locked
    if ($LASTEXITCODE) {throw 'Rust tests failed.'}
} finally {Pop-Location}
