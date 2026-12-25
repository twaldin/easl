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
    $launcher = Join-Path $stage 'easl-desktop-launcher.exe'
    $readme = Join-Path $stage 'README.md'
    $licenses = Join-Path $stage 'THIRD_PARTY_LICENSES.txt'
    $fonts = New-Item -ItemType Directory -Path (Join-Path $stage 'licenses')
    Copy-Item -LiteralPath $Binary -Destination $exe
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../README.md') -Destination $readme
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../../../resources/kit/vendor/THIRD_PARTY_LICENSES.txt') -Destination $licenses
    Copy-Item -Path (Join-Path $PSScriptRoot '../assets/fonts/LICENSE-*') -Destination $fonts
    rustc --edition=2024 -O -C target-feature=+crt-static (Join-Path $PSScriptRoot 'windows-launcher.rs') -o $launcher
    if ($LASTEXITCODE -ne 0) {
        throw "Building the Explorer launcher failed (rustc exit $LASTEXITCODE)"
    }
    Compress-Archive -LiteralPath $exe, $launcher, $readme, $licenses, $fonts -DestinationPath $archive -Force
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
Write-Output $archive
