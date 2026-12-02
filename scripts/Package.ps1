#requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$App,
    [Parameter(Mandatory)][string]$WindowsHelper,
    [Parameter(Mandatory)][string]$LinuxHelper,
    [Parameter(Mandatory)][string]$RuntimeLicenses,
    [ValidateSet('x86_64-pc-windows-gnu','x86_64-pc-windows-msvc','x86_64-pc-windows-gnullvm')]
    [string[]]$WindowsTarget = @('x86_64-pc-windows-gnu','x86_64-pc-windows-msvc','x86_64-pc-windows-gnullvm'),
    [string]$OutputDirectory
)
$ErrorActionPreference='Stop'
$root=Split-Path $PSScriptRoot
if (-not $OutputDirectory) {$OutputDirectory=Join-Path $root 'dist'}
[void][IO.Directory]::CreateDirectory($OutputDirectory)
$version=(& $App --version) -replace '^vmware-vnc\s+',''
if ($LASTEXITCODE -or $version -notmatch '^\d+\.\d+\.\d+([.-][a-zA-Z0-9.-]+)?$') {throw 'Invalid application version.'}
$stem="vmware-vnc-$version-windows-x86_64"
$stage=Join-Path $OutputDirectory "$stem-$([guid]::NewGuid().ToString('N'))"
$zip=Join-Path $OutputDirectory "$stem.zip"
[void][IO.Directory]::CreateDirectory($stage)
try {
    foreach ($folder in 'helpers','scripts') {[void][IO.Directory]::CreateDirectory((Join-Path $stage $folder))}
    [IO.File]::Copy($App,(Join-Path $stage 'vmware-vnc.exe'))
    [IO.File]::Copy($WindowsHelper,(Join-Path $stage 'helpers/vmware-vnc-guest.exe'))
    [IO.File]::Copy($LinuxHelper,(Join-Path $stage 'helpers/vmware-vnc-guest-linux-x86_64'))
    foreach ($name in 'LICENSE','README.md','CHANGELOG.md','SKILL.md','references','docs','agents') {
        Copy-Item -LiteralPath (Join-Path $root $name) -Destination $stage -Recurse
    }
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'Get-McpConfig.ps1') -Destination (Join-Path $stage 'scripts')
    & (Join-Path $PSScriptRoot 'Get-ThirdPartyNotices.ps1') -Destination (Join-Path $stage 'licenses') -RuntimeLicenses $RuntimeLicenses -WindowsTarget $WindowsTarget
    $tempZip="$stage.zip"
    [IO.Compression.ZipFile]::CreateFromDirectory($stage,$tempZip,[IO.Compression.CompressionLevel]::Optimal,$false)
    [IO.File]::Move($tempZip,$zip,$true)
    $hash=(Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLowerInvariant()
    "$hash  $stem.zip" | Set-Content -LiteralPath (Join-Path $OutputDirectory 'SHA256SUMS.txt') -Encoding ascii
    Get-Item -LiteralPath $zip | Select-Object -ExpandProperty FullName
} finally {
    $resolved=[IO.Path]::GetFullPath($stage)
    $parent=[IO.Path]::GetFullPath($OutputDirectory)
    if ((Split-Path $resolved) -eq $parent -and (Split-Path $resolved -Leaf) -match '^vmware-vnc-[0-9A-Za-z.-]+-windows-x86_64-[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
