#requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Destination,
    [Parameter(Mandatory)][string]$RuntimeLicenses,
    [ValidateSet('x86_64-pc-windows-gnu','x86_64-pc-windows-msvc','x86_64-pc-windows-gnullvm')]
    [string[]]$WindowsTarget = @('x86_64-pc-windows-gnu','x86_64-pc-windows-msvc','x86_64-pc-windows-gnullvm')
)
$ErrorActionPreference='Stop'
$root=Split-Path $PSScriptRoot
if (-not (Test-Path -LiteralPath (Join-Path $RuntimeLicenses 'Rust-COPYRIGHT-library.html') -PathType Leaf)) {
    throw 'RuntimeLicenses must contain the standard library copyright report and the licenses for the linked native runtimes.'
}
$manifest=Join-Path $root 'Cargo.toml'
$raw=& cargo metadata --manifest-path $manifest --locked --format-version 1
if ($LASTEXITCODE) {throw 'Could not read the locked dependency graph.'}
$metadata=$raw | ConvertFrom-Json
$used=[Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$targets=@($WindowsTarget) + 'x86_64-unknown-linux-musl'
foreach ($triple in $targets) {
    [string[]]$packages=if ($triple -eq 'x86_64-unknown-linux-musl') { @('-p','vmware-vnc-guest') } else { @('--workspace') }
    $tree=& cargo tree --manifest-path $manifest --locked --target $triple @packages --edges normal,build --prefix none --format '{p}'
    if ($LASTEXITCODE) {throw "Could not resolve packages for $triple."}
    foreach ($line in $tree) {
        if ([string]::IsNullOrWhiteSpace($line)) {continue}
        if ($line -notmatch '^([^ ]+) v(\S+)') {throw "Unrecognized Cargo package: $line"}
        [void]$used.Add("$($Matches[1])@$($Matches[2])")
    }
}
[void][IO.Directory]::CreateDirectory($Destination)
$rows=foreach ($pkg in ($metadata.packages | Where-Object { $_.source -and $used.Contains("$($_.name)@$($_.version)") } | Sort-Object name,version)) {
    $source=Split-Path $pkg.manifest_path
    $target=Join-Path $Destination "$($pkg.name)-$($pkg.version)"
    $files=@(Get-ChildItem -LiteralPath $source -File -Recurse | Where-Object {
        $_.Name -match '^(licen[cs]e|unlicense|copyright|copying|notice|authors)([-._]|$)' -and $_.Extension -notin '.rs','.c','.h'
    })
    if ($pkg.license_file) {$files+=Get-Item -LiteralPath (Join-Path $source $pkg.license_file)}
    if (-not $files.Count) {throw "Missing license material for $($pkg.name) $($pkg.version)"}
    foreach ($file in $files) {
        $relative=[IO.Path]::GetRelativePath($source,$file.FullName)
        $out=Join-Path $target $relative
        [void][IO.Directory]::CreateDirectory((Split-Path $out))
        [IO.File]::Copy($file.FullName,$out,$true)
    }
    if ($pkg.name -eq 'r-efi') {
        [IO.File]::Copy((Join-Path $root 'LICENSE'),(Join-Path $target 'LICENSE-APACHE'),$true)
    }
    [pscustomobject]@{package=$pkg.name;version=$pkg.version;license=$pkg.license}
}
$rows | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $Destination 'packages.json') -Encoding utf8NoBOM
Copy-Item -LiteralPath $RuntimeLicenses -Destination (Join-Path $Destination 'runtimes') -Recurse
