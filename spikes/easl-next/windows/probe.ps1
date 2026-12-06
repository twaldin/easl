param([ValidateSet('Preflight','Scenes')] [string]$Stage, [string]$Out, [string]$Exe, [switch]$Cef)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
Add-Type -Path "$PSScriptRoot/WinProbe.cs"

if ($Stage -eq 'Preflight') {
    & {
        "OS: $([Environment]::OSVersion) image=$env:ImageOS version=$env:ImageVersion cores=$([Environment]::ProcessorCount)"
        "session=$([Diagnostics.Process]::GetCurrentProcess().SessionId) interactive=$([Environment]::UserInteractive)"
        [WinProbe]::D3D(1)
        [WinProbe]::D3D(5)
        [WinProbe]::ConPty()
        $desktop = [WinProbe]::OpenInputDesktop(0, $false, 1)
        "OpenInputDesktop readable=$($desktop -ne [IntPtr]::Zero)"
        if ($desktop -ne [IntPtr]::Zero) { [void][WinProbe]::CloseDesktop($desktop) }
    } | Tee-Object -FilePath "$Out/preflight.txt"
    return
}

Add-Type -AssemblyName System.Drawing.Common
[void][WinProbe]::SetProcessDpiAwarenessContext([IntPtr](-4))
$exe = (Resolve-Path $Exe).Path
$env:RUST_LOG = 'gpui_windows=info'
$env:RUST_BACKTRACE = '0'
$env:WEBVIEW2_USER_DATA_FOLDER = Join-Path $env:RUNNER_TEMP 'easl-spike-webview2'
$env:CEF_SPIKE_PROFILE = Join-Path $env:RUNNER_TEMP 'easl-spike-cef'

function AwaitLine([string]$pattern, [int]$seconds = 4) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $lines = Get-Content -Raw $log -ErrorAction SilentlyContinue
        if ($lines -match $pattern) { return $Matches }
        $process.Refresh()
        if ($process.HasExited) { throw "Process exited $($process.ExitCode) waiting for $pattern" }
        Start-Sleep -Milliseconds 35
    } while ($clock.Elapsed.TotalSeconds -lt $seconds)
    throw "Timed out waiting for $pattern"
}

function Click([int]$x, [int]$y, [int]$wheel = 0) {
    if ([WinProbe]::GetForegroundWindow() -ne $hwnd) { throw 'Desktop input unavailable: spike is not foreground' }
    [WinProbe]::Mouse($hwnd, [int]($x * $dpi), [int]($y * $dpi), $wheel)
}

function Frame {
    if ([WinProbe]::GetForegroundWindow() -ne $hwnd) { throw 'Desktop capture unavailable: spike is not foreground' }
    $origin = [WinProbe]::ScreenPoint($hwnd, 0, 0)
    $bounds = [WinProbe+Rect]::new()
    if (![WinProbe]::GetClientRect($hwnd, [ref]$bounds)) { throw 'GetClientRect failed' }
    $width = [Math]::Min([int](614 * $dpi), $bounds.Right)
    $height = [Math]::Min([int](424 * $dpi), $bounds.Bottom)
    $frame = [Drawing.Bitmap]::new($width, $height)
    try {
        $graphics = [Drawing.Graphics]::FromImage($frame)
        try { $graphics.CopyFromScreen($origin.X, $origin.Y, 0, 0, $frame.Size) }
        finally { $graphics.Dispose() }
        if ((Pixel $frame 10 75) -ne 'ffce35') {
            throw 'Desktop capture unavailable or GPUI did not present: missing GPUI client sentinel'
        }
        return $frame
    } catch { $frame.Dispose(); throw }
}

function Pixel($frame, [int]$x, [int]$y) {
    $pixel = $frame.GetPixel([int]($x * $dpi), [int]($y * $dpi))
    return '{0:x02}{1:x02}{2:x02}' -f $pixel.R,$pixel.G,$pixel.B
}

function SaveFrame([string]$name) {
    $frame = Frame
    try { $frame.Save("$Out/$route-$name.png") }
    finally { $frame.Dispose() }
}

function Memory {
    $all = Get-CimInstance Win32_Process | Where-Object { $_.ProcessId -eq $process.Id -or $_.Name -in @('msedgewebview2.exe','easl-windows-spike.exe') }
    $parents = @($process.Id)
    do {
        $children = @($all | Where-Object { $_.ParentProcessId -in $parents -and $_.ProcessId -notin $parents })
        $parents += $children.ProcessId
    } while ($children.Count -gt 0)
    $parents | Where-Object { $_ } | ForEach-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue } |
        Select-Object Id, ProcessName, WorkingSet64, PrivateMemorySize64 |
        ConvertTo-Json -AsArray | Set-Content "$Out/$route-memory.json"
}

function Drive {
    $dpi = [double](AwaitLine 'GPUI_WINDOW mode=\w+ scale=([\d.]+)' 18)[1]
    $hwnd = [IntPtr]::Zero
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $process.Refresh()
        $hwnd = $process.MainWindowHandle
        if ($hwnd -ne [IntPtr]::Zero) { break }
        Start-Sleep -Milliseconds 50
    } while ($clock.Elapsed.TotalSeconds -lt 8)
    if ($hwnd -eq [IntPtr]::Zero) { throw 'No visible top-level HWND' }
    [void][WinProbe]::SetForegroundWindow($hwnd)
    Start-Sleep -Milliseconds 500
    SaveFrame '100-a'
    if ($mode -in @('hwnd', 'cef')) {
        AwaitLine 'WEBVIEW2_WINDOWED_CONTROLLER|CEF_WINDOWLESS_CONTROLLER' 15 | Out-Null
        AwaitLine 'WEB raf-ready' 15 | Out-Null
        $a = Frame
        Start-Sleep -Milliseconds 410
        $b = Frame
        try {
            $a.Save("$Out/$route-live-a.png")
            $b.Save("$Out/$route-live-b.png")
            $swatch = 350..429 | Where-Object { (Pixel $a $_ 130) -ne (Pixel $b $_ 130) }
            "moving-dot scanline changed pixels=$(@($swatch).Count)" | Write-Output
            if (-not $swatch) { throw 'Live page: no changed pixels on moving-dot scanline' }
            "overlap pixel=$(Pixel $b 310 256) expected-native=d93e57; corner pixel=$(Pixel $b 54 112) expected-viewport=253550"
        } finally { $a.Dispose(); $b.Dispose() }
        Click 95 151
        [WinProbe]::TypeSpike()
        AwaitLine 'WEB typed-spike' | Out-Null
        Click 104 234 -480
        AwaitLine 'WEB scrolled' | Out-Null
        SaveFrame '100-input'
        Click 310 256
        try { AwaitLine 'NATIVE_CARD_CLICK|WEB overlap-pointer' | Out-Null }
        catch { "overlap click unacknowledged: $_" }
    } elseif ($mode -eq 'native') {
        Click 300 220
        AwaitLine 'NATIVE_CARD_CLICK' | Out-Null
    }
    Click 138 34
    AwaitLine 'CAMERA zoom=50 pan=false' | Out-Null
    Start-Sleep -Milliseconds 350
    SaveFrame '50'
    Click 228 34
    AwaitLine 'CAMERA zoom=10 pan=false' | Out-Null
    Start-Sleep -Milliseconds 350
    SaveFrame '10'
    Click 48 34
    AwaitLine 'CAMERA zoom=100 pan=false' | Out-Null
    Click 318 34
    AwaitLine 'CAMERA zoom=100 pan=true' | Out-Null
    Start-Sleep -Milliseconds 350
    SaveFrame 'pan'
    "Scene sequence completed. Check overlap and clip evidence separately."
}

$routes = if ($Cef) { @('cef-osr') } else { @('gpui-dcomp','hwnd-dcomp','hwnd-swapchain','canvas-240') }
foreach ($route in $routes) {
    $mode = switch -Wildcard ($route) { 'gpui-*' { 'native' }; 'hwnd-*' { 'hwnd' }; 'canvas-*' { 'canvas' }; 'cef-*' { 'cef' } }
    $env:GPUI_DISABLE_DIRECT_COMPOSITION = if ($route -eq 'hwnd-swapchain') { 'true' } else { 'false' }
    $log = "$Out/$route-events.txt"
    $process = Start-Process -PassThru -FilePath $exe -ArgumentList $mode -RedirectStandardOutput $log -RedirectStandardError "$Out/$route-errors.txt"
    try { Drive | Tee-Object -FilePath "$Out/$route-result.txt" -Append }
    catch { "NOT VERIFIED: $_" | Tee-Object -FilePath "$Out/$route-result.txt" -Append }
    finally {
        try { Memory } catch { "Memory sample failed: $_" | Tee-Object -FilePath "$Out/$route-result.txt" -Append }
        $process.Refresh()
        if (!$process.HasExited) {
            [void]$process.CloseMainWindow()
            if (!$process.WaitForExit(1500)) { Stop-Process -Id $process.Id }
        }
    }
}
