[CmdletBinding()]
param()
$ErrorActionPreference='Stop'
$root=Split-Path $PSScriptRoot
Push-Location $root
try {
    foreach ($key in 'HOST','PORT','URL','PASSWORD','PASSWORD_ENV','TIMEOUT','ACTION_TIMEOUT','SCREENSHOT_MODE','ENCODING','MAX_SESSIONS','MAX_PENDING','IDLE_TIMEOUT','TLS_CA_FILE','VMRUN_PATH') {
        Remove-Item -LiteralPath "Env:VNC_$key" -ErrorAction SilentlyContinue
    }
    $env:VNC_PROFILES_FILE=''
    & cargo fmt --all -- --check
    if ($LASTEXITCODE) {throw 'Rust formatting check failed.'}
    & cargo test --workspace --locked
    if ($LASTEXITCODE) {throw 'Rust tests failed.'}
} finally {Pop-Location}
