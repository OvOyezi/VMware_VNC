#requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('CodexToml','StdioJson')][string]$Format='CodexToml',
    [string]$Executable
)
$ErrorActionPreference='Stop'
$root=Split-Path $PSScriptRoot
if (-not $Executable) {
    $app=if ($IsWindows) {'vmware-vnc.exe'} else {'vmware-vnc'}
    $target=if ($env:CARGO_TARGET_DIR) {$env:CARGO_TARGET_DIR} else {Join-Path $root 'target'}
    $Executable=@((Join-Path $root $app),(Join-Path $target "release/$app")) | Where-Object {Test-Path -LiteralPath $_ -PathType Leaf} | Select-Object -First 1
}
if (-not $Executable -or -not (Test-Path -LiteralPath $Executable -PathType Leaf)) { throw 'Supply -Executable pointing to the extracted or built binary.' }
$path=(Resolve-Path -LiteralPath $Executable).Path
$config=[ordered]@{command=$path;args=@('mcp');cwd=(Split-Path $path)}
if ($Format -eq 'StdioJson') { ConvertTo-Json -InputObject $config; return }
'[mcp_servers.vmware-vnc]'
'command = '+(ConvertTo-Json -InputObject $path -Compress)
'args = ["mcp"]'
'cwd = '+(ConvertTo-Json -InputObject $config.cwd -Compress)
