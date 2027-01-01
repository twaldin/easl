param(
    [Parameter(Mandatory)] [string]$Binary,
    [Parameter(Mandatory)] [string]$Easld,
    [Parameter(Mandatory)] [string]$Session,
    [Parameter(Mandatory)] [string]$OutputDirectory
)
$ErrorActionPreference = 'Stop'

function Assert-PeBinary([string]$Path, [string]$Label) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "$Label binary not found: $Path"
    }
    $item = Get-Item -LiteralPath $Path
    if ($item.Length -lt 64) {
        throw "$Label is not a PE executable ($($item.Length) bytes): $Path"
    }
    $stream = [System.IO.File]::OpenRead($item.FullName)
    try {
        $dos = New-Object byte[] 64
        if ($stream.Read($dos, 0, 64) -ne 64 -or $dos[0] -ne 0x4D -or $dos[1] -ne 0x5A) {
            throw "$Label is not a PE executable (missing MZ header): $Path"
        }
        $peOffset = [System.BitConverter]::ToInt32($dos, 60)
        if ($peOffset -lt 64 -or $peOffset + 6 -gt $item.Length) {
            throw "$Label is not a PE executable (invalid PE header offset): $Path"
        }
        $null = $stream.Seek($peOffset, [System.IO.SeekOrigin]::Begin)
        $pe = New-Object byte[] 6
        if ($stream.Read($pe, 0, 6) -ne 6 -or $pe[0] -ne 0x50 -or $pe[1] -ne 0x45 -or $pe[2] -ne 0 -or $pe[3] -ne 0) {
            throw "$Label is not a PE executable (missing PE signature): $Path"
        }
        if ([System.BitConverter]::ToUInt16($pe, 4) -ne 0x8664) {
            throw "$Label is not an x64 PE executable: $Path"
        }
    } finally {
        $stream.Dispose()
    }
}

Assert-PeBinary -Path $Binary -Label 'easl-desktop.exe'
Assert-PeBinary -Path $Easld -Label 'easld.exe'
Assert-PeBinary -Path $Session -Label 'easl-session.exe'

$destination = New-Item -ItemType Directory -Force -Path $OutputDirectory
$archive = Join-Path $destination.FullName 'easl-desktop-windows-x64.zip'
$stage = Join-Path ([System.IO.Path]::GetTempPath()) "easl-desktop-$([guid]::NewGuid())"
$null = New-Item -ItemType Directory -Path $stage
try {
    $exe = Join-Path $stage 'easl-desktop.exe'
    $easldExe = Join-Path $stage 'easld.exe'
    $sessionExe = Join-Path $stage 'easl-session.exe'
    $launcher = Join-Path $stage 'easl-desktop-launcher.exe'
    $readme = Join-Path $stage 'README.md'
    $license = Join-Path $stage 'LICENSE'
    $notices = Join-Path $stage 'THIRD_PARTY_NOTICES.md'
    $licenses = Join-Path $stage 'THIRD_PARTY_LICENSES.txt'
    $fonts = New-Item -ItemType Directory -Path (Join-Path $stage 'licenses')
    Copy-Item -LiteralPath $Binary -Destination $exe
    Copy-Item -LiteralPath $Easld -Destination $easldExe
    Copy-Item -LiteralPath $Session -Destination $sessionExe
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../README.md') -Destination $readme
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../../../LICENSE') -Destination $license
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../../../THIRD_PARTY_NOTICES.md') -Destination $notices
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../../../resources/kit/vendor/THIRD_PARTY_LICENSES.txt') -Destination $licenses
    Copy-Item -Path (Join-Path $PSScriptRoot '../assets/fonts/LICENSE-*') -Destination $fonts
    rustc --edition=2024 -O -C target-feature=+crt-static (Join-Path $PSScriptRoot 'windows-launcher.rs') -o $launcher
    if ($LASTEXITCODE -ne 0) {
        throw "Building the Explorer launcher failed (rustc exit $LASTEXITCODE)"
    }
    Assert-PeBinary -Path $launcher -Label 'easl-desktop-launcher.exe'
    Compress-Archive -LiteralPath $exe, $easldExe, $sessionExe, $launcher, $readme, $license, $notices, $licenses, $fonts -DestinationPath $archive -Force
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
Write-Output $archive
