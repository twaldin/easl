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
        $lines = (Get-Content -Raw -LiteralPath $log -ErrorAction SilentlyContinue) -join "`n"
        $match = [regex]::Match($lines, $pattern)
        if ($match.Success) { return $match }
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

function Observe([string]$name, [scriptblock]$check) {
    try { & $check; "PASS $name" }
    catch { "FAIL ${name}: $_`n$($_.ScriptStackTrace)" }
}

function Drive {
    $dpi = [double](AwaitLine 'GPUI_WINDOW mode=\w+ scale=([\d.]+)' 18).Groups[1].Value
    $hwnd = [IntPtr]::Zero
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $process.Refresh()
        $hwnd = $process.MainWindowHandle
        if ($hwnd -ne [IntPtr]::Zero) { break }
        Start-Sleep -Milliseconds 50
    } while ($clock.Elapsed.TotalSeconds -lt 8)
    if ($hwnd -eq [IntPtr]::Zero) { throw 'No visible top-level HWND' }
    if (![WinProbe]::Activate($hwnd)) { throw 'Desktop input unavailable: could not activate visible spike HWND' }
    Start-Sleep -Milliseconds 500
    SaveFrame '100-a'
    if ($mode -in @('hwnd', 'cef')) {
        Observe 'page animation and rounded corner' {
            AwaitLine 'WEBVIEW2_WINDOWED_CONTROLLER|CEF_WINDOWLESS_CONTROLLER' 15 | Out-Null
            AwaitLine 'WEB raf-ready' 15 | Out-Null
            $a = Frame
            Start-Sleep -Milliseconds 410
            $b = Frame
            try {
                $a.Save("$Out/$route-live-a.png")
                $b.Save("$Out/$route-live-b.png")
                $dotA = @(331..440 | Where-Object { (Pixel $a $_ 130) -eq 'ffe43b' })
                $dotB = @(331..440 | Where-Object { (Pixel $b $_ 130) -eq 'ffe43b' })
                if (!$dotA.Count -or !$dotB.Count -or $dotA[0] -eq $dotB[0]) {
                    throw "moving dot missing or unchanged: x0=$($dotA[0]) x1=$($dotB[0])"
                }
                "moving dot x0=$($dotA[0]) x1=$($dotB[0])"
                $corner = Pixel $b 54 112
                if ($corner -ne '253550') { throw "tile corner is $corner, expected viewport 253550" }
            } finally { $a.Dispose(); $b.Dispose() }
        }
        Observe 'browser typing' {
            Click 95 164
            AwaitLine 'WEB focused' | Out-Null
            [WinProbe]::TypeSpike()
            AwaitLine 'WEB typed-spike' | Out-Null
        }
        Observe 'browser scrolling' {
            Click 104 234 -480
            AwaitLine 'WEB scrolled' | Out-Null
            SaveFrame '100-input'
        }
        Observe 'native overlap paints and owns input' {
            $frame = Frame
            try { $color = Pixel $frame 310 256 }
            finally { $frame.Dispose() }
            Click 310 256
            $owner = (AwaitLine 'NATIVE_CARD_CLICK|WEB overlap-pointer').Value
            if ($color -ne 'd93e57' -or $owner -ne 'NATIVE_CARD_CLICK') {
                throw "overlap pixel=$color (native=d93e57), click=$owner"
            }
            "overlap pixel=$color click=$owner"
        }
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
    if ($mode -eq 'hwnd') {
        Observe 'WebView2 applies 10% content zoom' {
            $actual = [double](AwaitLine 'WEBVIEW2_SETTLED_ZOOM requested=10 factor=([\d.]+)').Groups[1].Value
            if ([Math]::Abs($actual - 0.1) -gt 0.001) { throw "settled factor is $actual" }
        }
    } elseif ($mode -eq 'canvas') {
        AwaitLine 'CANVAS tiles=240 visible=240 zoom=10' | Out-Null
        'PASS 240 visible unlabelled cards at overview'
    }
    Click 48 34
    AwaitLine 'CAMERA zoom=100 pan=false' | Out-Null
    Click 318 34
    AwaitLine 'CAMERA zoom=100 pan=true' | Out-Null
    Start-Sleep -Milliseconds 350
    $panFrame = Frame
    try {
        $panFrame.Save("$Out/$route-pan.png")
        $left = Pixel $panFrame 14 300
        $bottom = Pixel $panFrame 100 417
        if ($left -ne '182239' -or $bottom -ne '182239') { throw "Pan clip bled into board: left=$left bottom=$bottom" }
        "PASS pan clip left=$left bottom=$bottom"
    } finally { $panFrame.Dispose() }
    "PASS 100%, 50%, 10% and panned camera captures"
}

$routes = if ($Cef) { @('cef-osr') } else { @('canvas-240','gpui-dcomp','hwnd-dcomp','hwnd-swapchain') }
foreach ($route in $routes) {
    $mode = switch -Wildcard ($route) { 'gpui-*' { 'native' }; 'hwnd-*' { 'hwnd' }; 'canvas-*' { 'canvas' }; 'cef-*' { 'cef' } }
    $env:GPUI_DISABLE_DIRECT_COMPOSITION = if ($route -eq 'hwnd-swapchain') { 'true' } else { 'false' }
    $log = "$Out/$route-events.txt"
    $process = Start-Process -PassThru -FilePath $exe -ArgumentList $mode -RedirectStandardOutput $log -RedirectStandardError "$Out/$route-errors.txt"
    try { Drive | Tee-Object -FilePath "$Out/$route-result.txt" -Append }
    catch { "NOT VERIFIED: $_`n$($_.ScriptStackTrace)" | Tee-Object -FilePath "$Out/$route-result.txt" -Append }
    finally {
        try { Memory } catch { "Memory sample failed: $_" | Tee-Object -FilePath "$Out/$route-result.txt" -Append }
        $process.Refresh()
        if (!$process.HasExited) {
            [void]$process.CloseMainWindow()
            if (!$process.WaitForExit(4000)) { Stop-Process -Id $process.Id }
        }
    }
}
