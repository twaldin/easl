param(
    [Parameter(Mandatory)] [string]$Binary,
    [Parameter(Mandatory)] [string]$OutputDirectory
)
$ErrorActionPreference = 'Stop'

$destination = New-Item -ItemType Directory -Force -Path $OutputDirectory
$archive = Join-Path $destination.FullName 'easl-desktop-windows-x64.zip'
$stage = Join-Path ([System.IO.Path]::GetTempPath()) "easl-desktop-$([guid]::NewGuid())"
$null = New-Item -ItemType Directory -Path $stage
try {
    $exe = Join-Path $stage 'easl-desktop.exe'
    $readme = Join-Path $stage 'README.md'
    Copy-Item -LiteralPath $Binary -Destination $exe
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../README.md') -Destination $readme
    Compress-Archive -LiteralPath $exe, $readme -DestinationPath $archive -Force
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
Write-Output $archive
