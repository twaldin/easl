param([Parameter(Mandatory)] [string]$Out)
$ErrorActionPreference = 'Stop'
$tokens = $parseErrors = $null
[void][System.Management.Automation.Language.Parser]::ParseFile("$PSScriptRoot/drive.ps1", [ref]$tokens, [ref]$parseErrors)
if ($parseErrors) { throw ($parseErrors -join "`n") }
$Out = (New-Item -ItemType Directory -Force $Out).FullName
# MSVC's CEF wrapper object paths can exceed MAX_PATH with a long staging prefix.
$scratch = (New-Item -ItemType Directory (Join-Path $env:RUNNER_TEMP "e-$([guid]::NewGuid().ToString('N').Substring(0, 12))")).FullName
$previousCef = $env:CEF_PATH
$previousTmp = $env:TMP
$previousTemp = $env:TEMP
$previousTmpDir = $env:TMPDIR
$exe = $null
$forcedCleanup = $false
try {
    $rust = '1.100.0-x86_64-pc-windows-msvc'
    rustup toolchain install $rust --profile minimal 2>&1 | Tee-Object -FilePath "$Out/build.txt"
    if ($LASTEXITCODE) { throw "rustup exited $LASTEXITCODE" }
    rustc "+$rust" -vV | Tee-Object -FilePath "$Out/build.txt" -Append
    if ($LASTEXITCODE) { throw "rustc exited $LASTEXITCODE" }
    $env:CEF_PATH = Join-Path $scratch 'cef'
    cargo "+$rust" build --manifest-path "$PSScriptRoot/Cargo.toml" -p easl-sandbox-scene --lib --release --locked --target-dir "$scratch/target" -j 4 2>&1 |
        Tee-Object -FilePath "$Out/build.txt" -Append
    if ($LASTEXITCODE) { throw "cargo exited $LASTEXITCODE" }

    $shader = Get-ChildItem "$scratch/target" -Recurse -File -Filter shaders_bytes.rs
    if ($shader) {
        $shader | Get-FileHash | ForEach-Object { "shaders_bytes.rs sha256=$($_.Hash)" } | Set-Content "$Out/shader-bytecode.txt"
    } else {
        'generated shaders_bytes.rs not found' | Set-Content "$Out/shader-bytecode.txt"
    }

    # Official console bootstrap layout and libcef pin from browser proof 12a0835017c595b2dc5c46b3537a398611adca7e.
    $runtime = Join-Path $env:CEF_PATH '158.0.6\cef_windows_x86_64'
    foreach ($file in @('bootstrapc.exe', 'libcef.dll', 'chrome_elf.dll', 'icudtl.dat', 'resources.pak', 'locales/en-US.pak')) {
        if (!(Test-Path -LiteralPath "$runtime/$file" -PathType Leaf)) { throw "CEF 158.0.6 runtime missing $file" }
    }
    $bootstrap = Join-Path $runtime 'bootstrapc.exe'
    $libcef = Join-Path $runtime 'libcef.dll'
    $exe = Join-Path $runtime 'easl-sandbox-scene.exe'
    $client = Join-Path $runtime 'easl-sandbox-scene.dll'
    Copy-Item -LiteralPath $bootstrap -Destination $exe
    Copy-Item -LiteralPath "$scratch/target/release/easl_sandbox_scene.dll" -Destination $client

    $images = @($exe, $client, (Join-Path $runtime 'chrome_elf.dll'), $libcef)
    $hashes = @{}
    $receipt = "$Out/package.txt"
    foreach ($file in $images) {
        $name = Split-Path -Leaf $file
        $hashes[$file] = (Get-FileHash -LiteralPath $file).Hash
        $signature = Get-AuthenticodeSignature -LiteralPath $file
        "$name sha256=$($hashes[$file]) signature=$($signature.Status) signer=$($signature.SignerCertificate.Thumbprint)" |
            Add-Content -LiteralPath $receipt
        if ($signature.Status -notin @('Valid', 'NotSigned')) { throw "$name unexpected Authenticode status: $($signature.Status)" }
    }
    $expected = '41555FF2EC80980F0703F2CF6DA6C92FB2271FA0CF90F092AD5464E6A842086D'
    if ($hashes[$libcef] -ne $expected) { throw "Runtime libcef.dll SHA256=$($hashes[$libcef]), expected $expected" }
    if ($hashes[$exe] -ne (Get-FileHash -LiteralPath $bootstrap).Hash) { throw 'Staged executable does not match bootstrapc.exe' }
    $exports = dumpbin /exports $client
    $exports | Add-Content -LiteralPath $receipt
    if ($LASTEXITCODE -or !($exports -match '^\s+\d+\s+[0-9A-F]+\s+[0-9A-F]+\s+RunConsoleMain(?:\s|$)')) {
        throw 'Client is missing the CEF RunConsoleMain export'
    }
    $vcImports = @(foreach ($file in $images) {
        $imports = dumpbin /dependents $file
        $imports | Add-Content -LiteralPath $receipt
        if ($LASTEXITCODE) { throw "dumpbin /dependents failed for $(Split-Path -Leaf $file)" }
        foreach ($line in $imports) {
            if ($line -match '^\s*(VCRUNTIME\w*\.dll)\s*$') { $Matches[1] }
        }
    })
    if (!$vcImports.Count) { 'No direct VCRUNTIME imports in these four images' | Add-Content -LiteralPath $receipt }
    foreach ($dll in ($vcImports | Sort-Object -Unique)) {
        $localDll = Test-Path -LiteralPath "$runtime/$dll" -PathType Leaf
        $systemDll = Test-Path -LiteralPath "$([Environment]::SystemDirectory)/$dll" -PathType Leaf
        "$dll direct_import=true app_local_present=$localDll system32_present=$systemDll" | Add-Content -LiteralPath $receipt
    }

    'synthetic broker-only write-open fixture' | Set-Content -LiteralPath "$runtime/broker-sentinel.txt"
    $temp = (New-Item -ItemType Directory (Join-Path $scratch 'temp')).FullName
    $env:TMP = $temp
    $env:TEMP = $temp
    $env:TMPDIR = $temp
    Push-Location -LiteralPath $runtime
    try { & "$PSScriptRoot/drive.ps1" -Out $Out -Exe $exe }
    finally { Pop-Location }
} catch {
    "FAIL package/driver: $_" | Tee-Object -FilePath "$Out/package-result.txt" -Append
    throw
} finally {
    try {
        if ($exe) {
            $owned = Get-CimInstance Win32_Process -Filter "Name = 'easl-sandbox-scene.exe'" |
                Where-Object ExecutablePath -eq $exe | Sort-Object CreationDate
            foreach ($child in $owned) {
                $process = Get-Process -Id $child.ProcessId -ErrorAction SilentlyContinue
                if (!$process -or $process.HasExited) { continue }
                $forcedCleanup = $true
                "FAIL lingering_owned_pid=$($child.ProcessId) parent_pid=$($child.ParentProcessId)" |
                    Tee-Object -FilePath "$Out/package-result.txt" -Append
                if ($process.Path -ne $exe) { continue }
                $process.Kill()
                if (!$process.WaitForExit(4000)) { throw "Owned PID $($process.Id) did not exit after termination" }
            }
        }
    } finally {
        try {
            if ($exe -and (Test-Path -LiteralPath "$runtime/cef-debug.log" -PathType Leaf)) {
                Copy-Item -LiteralPath "$runtime/cef-debug.log" -Destination "$Out/cef-debug.log"
            }
        } finally {
            $env:CEF_PATH = $previousCef
            $env:TMP = $previousTmp
            $env:TEMP = $previousTemp
            $env:TMPDIR = $previousTmpDir
            Remove-Item -LiteralPath $scratch -Recurse -Force
        }
    }
    if ($forcedCleanup) { throw 'The driver left an owned process running; cleanup is not a pass' }
}
