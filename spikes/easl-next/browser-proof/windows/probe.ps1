param([Parameter(Mandatory)] [string]$Out)
$ErrorActionPreference = 'Stop'
$Out = (New-Item -ItemType Directory -Force $Out).FullName
$scratch = (New-Item -ItemType Directory (Join-Path $env:RUNNER_TEMP "easl-browser-$([guid]::NewGuid())")).FullName
$exe = $null
$process = $null
try {
    $rust = '1.100.0-x86_64-pc-windows-msvc'
    rustup toolchain install $rust --profile minimal 2>&1 | Tee-Object "$Out/build.txt"
    if ($LASTEXITCODE) { throw "rustup exited $LASTEXITCODE" }
    rustc "+$rust" -vV | Tee-Object "$Out/build.txt" -Append
    $env:CEF_PATH = Join-Path $scratch 'cef'
    cargo "+$rust" build --lib --release --locked --target-dir "$scratch/target" -j 4 2>&1 | Tee-Object "$Out/build.txt" -Append
    if ($LASTEXITCODE) { throw "cargo exited $LASTEXITCODE" }

    $runtime = Join-Path $env:CEF_PATH '158.0.6/cef_windows_x86_64'
    $hash = '41555FF2EC80980F0703F2CF6DA6C92FB2271FA0CF90F092AD5464E6A842086D'
    foreach ($file in @('bootstrapc.exe', 'libcef.dll', 'chrome_elf.dll', 'icudtl.dat', 'resources.pak', 'locales/en-US.pak')) {
        if (!(Test-Path -LiteralPath "$runtime/$file" -PathType Leaf)) { throw "CEF 158.0.6 runtime missing $file" }
    }
    $actual = (Get-FileHash "$runtime/libcef.dll").Hash
    if ($actual -ne $hash) { throw "Runtime libcef.dll SHA256=$actual, expected prior proof $hash" }
    $exe = Join-Path $runtime 'easl-cef-browser-proof.exe'
    $client = Join-Path $runtime 'easl-cef-browser-proof.dll'
    Copy-Item "$runtime/bootstrapc.exe" $exe
    Copy-Item "$scratch/target/release/easl_cef_browser_proof.dll" $client
    foreach ($file in @($exe, $client, "$runtime/chrome_elf.dll", "$runtime/libcef.dll")) {
        $signature = Get-AuthenticodeSignature -LiteralPath $file
        "$(Split-Path -Leaf $file) sha256=$((Get-FileHash -LiteralPath $file).Hash) signature=$($signature.Status) signer=$($signature.SignerCertificate.Thumbprint)" |
            Tee-Object "$Out/package.txt" -Append
    }
    ($exports = dumpbin /exports $client) | Tee-Object "$Out/package.txt" -Append
    if ($LASTEXITCODE -or !($exports -match '\bRunConsoleMain\b')) { throw 'Client is missing the CEF console bootstrap export' }
    dumpbin /dependents $exe $client | Tee-Object "$Out/package.txt" -Append
    'synthetic broker-only write-open fixture' | Set-Content "$runtime/broker-sentinel.txt"
    $process = Start-Process -PassThru -FilePath $exe -WorkingDirectory $runtime -RedirectStandardOutput "$Out/probe-stdout.txt" -RedirectStandardError "$Out/probe-stderr.txt"
    "bootstrap_pid=$($process.Id)" | Tee-Object "$Out/result.txt"
    if (!$process.WaitForExit(45000)) { throw 'Bootstrap probe exceeded 45 seconds' }
    $process.Refresh()
    "bootstrap_exit=$($process.ExitCode)" | Tee-Object "$Out/result.txt" -Append
    Get-Content "$Out/probe-stdout.txt", "$Out/probe-stderr.txt"
    if ($process.ExitCode -ne 0 -or !(Select-String -Quiet -SimpleMatch 'PASS sandboxed CEF bootstrap' "$Out/probe-stdout.txt")) {
        throw "Sandbox/OSR proof did not pass (bootstrap exit $($process.ExitCode))"
    }
} catch {
    "FAIL: $_" | Tee-Object "$Out/result.txt" -Append
    throw
} finally {
    try {
        if ($exe) {
            if (Test-Path "$runtime/cef-debug.log") { Copy-Item "$runtime/cef-debug.log" "$Out/cef-debug.log" }
            $owned = @(Get-CimInstance Win32_Process -Filter "Name = 'easl-cef-browser-proof.exe'" | Where-Object ExecutablePath -eq $exe)
            foreach ($child in $owned) {
                "cleanup_pid=$($child.ProcessId) parent_pid=$($child.ParentProcessId)" | Add-Content "$Out/result.txt"
                Stop-Process -Id $child.ProcessId -ErrorAction SilentlyContinue
            }
            if ($process -and !$process.HasExited) {
                "cleanup_bootstrap_pid=$($process.Id)" | Add-Content "$Out/result.txt"
                $process.Kill()
                $process.WaitForExit()
            }
        }
    } finally {
        Remove-Item -LiteralPath $scratch -Recurse -Force
    }
}
