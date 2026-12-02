#requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('McpServersJson','ClaudeCode','Cursor','VSCode','OpenCode','CodexToml','StdioJson')]
    [string]$Format='CodexToml',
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
$process = [ordered]@{command=$path; args=@('mcp')}
$directory = Split-Path -LiteralPath $path
switch ($Format) {
    'CodexToml' {
        '[mcp_servers.vmware-vnc]'
        'command = ' + (ConvertTo-Json -InputObject $path -Compress)
        'args = ["mcp"]'
        'cwd = ' + (ConvertTo-Json -InputObject $directory -Compress)
        return
    }
    'StdioJson' {
        $process.cwd = $directory
        $config = $process
    }
    'VSCode' {
        $process.type = 'stdio'
        $config = @{servers=@{vmware_vnc=$process}}
    }
    'OpenCode' {
        $config = @{mcp=@{vmware_vnc=@{type='local'; command=@($path, 'mcp'); timeout=180000}}}
    }
    default {
        $config = @{mcpServers=@{vmware_vnc=$process}}
    }
}
ConvertTo-Json -InputObject $config -Depth 6
