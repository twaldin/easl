param(
    [Parameter(Mandatory)] [string]$Out,
    [Parameter(Mandatory)] [string]$Exe
)
$ErrorActionPreference = 'Stop'
$Out = (New-Item -ItemType Directory -Force $Out).FullName
$eventsPath = Join-Path $Out 'events.txt'
$resultPath = Join-Path $Out 'result.txt'
$exeName = 'easl-sandbox-scene.exe'
$process = $null
$hwnd = [IntPtr]::Zero
$actionLine = '(?m)^(?:WEB (?:pointer|typed|wheel|scroll)\b|NATIVE_(?:CARD|TILE)_CLICK\b)[^\r\n]*'

function Record([string]$message) {
    Add-Content -LiteralPath $resultPath -Value $message
    Write-Host $message
}

function Read-Events {
    $text = (Get-Content -Raw -LiteralPath $eventsPath) -join ''
    return $text.Substring(0, $text.LastIndexOf("`n") + 1)
}

function Await-Log([string]$pattern, [int]$seconds = 8) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $match = [regex]::Match((Read-Events), "(?m)$pattern")
        if ($match.Success) { return $match }
        if ($process.HasExited) { throw "Broker exited $($process.ExitCode) before $pattern" }
        Start-Sleep -Milliseconds 30
    } while ($clock.Elapsed.TotalSeconds -lt $seconds)
    throw "Timed out waiting for $pattern"
}

function Assert-Foreground {
    if ([WinProbe]::GetForegroundWindow() -ne $hwnd) { throw 'Desktop input/capture unavailable: spike is not foreground' }
}

function Mouse([int]$x, [int]$y, [int]$wheel = 0) {
    Assert-Foreground
    [WinProbe]::Mouse($hwnd, $x, $y, $wheel)
}

function Capture-Frame {
    Assert-Foreground
    $origin = [WinProbe]::ScreenPoint($hwnd, 0, 0)
    $bounds = [WinProbe+Rect]::new()
    if (![WinProbe]::GetClientRect($hwnd, [ref]$bounds) -or $bounds.Right -lt 500 -or $bounds.Bottom -lt 418) {
        throw 'GPUI client bounds unavailable or too small for the scene'
    }
    $frame = [Drawing.Bitmap]::new([Math]::Min(614, $bounds.Right), [Math]::Min(424, $bounds.Bottom))
    try {
        $graphics = [Drawing.Graphics]::FromImage($frame)
        try { $graphics.CopyFromScreen($origin.X, $origin.Y, 0, 0, $frame.Size) }
        finally { $graphics.Dispose() }
        return $frame
    } catch { $frame.Dispose(); throw }
}

function Save-Frame($frame, [string]$name) {
    $frame.Save((Join-Path $Out "$name.png"), [Drawing.Imaging.ImageFormat]::Png)
}

function Pixel($frame, [int]$x, [int]$y) {
    $color = $frame.GetPixel($x, $y)
    return '{0:x2}{1:x2}{2:x2}' -f $color.R, $color.G, $color.B
}

function Point([int]$x, [int]$y, [string]$color = '') {
    return [pscustomobject]@{ X = $x; Y = $y; Color = $color }
}

function Page-Point($pose, [int]$x, [int]$y, [string]$color = '') {
    Point ([Math]::Round($pose.X + $pose.Scale * $x)) ([Math]::Round($pose.Y + $pose.Scale * $y)) $color
}

function Marker-Color([int]$n) {
    if ($n -eq 0) { return '35526e' }
    if ($n % 2) { return 'e4a13f' }
    return '8a5bf2'
}

function Invoke-Action(
    [string]$name, [scriptblock]$inject, [string[]]$expected, [int]$eventCount,
    [array]$points, [switch]$stable, [switch]$marker
) {
    Record "ACTION $name"
    $after = (Read-Events).Length
    $points = @((Point 10 75 'ffce35')) + $points
    $frame = $null
    $firstMatch = -1
    $quietUntil = -1
    $quietMs = if ($stable) { 450 } else { 120 }
    $mismatch = $null
    $seen = @()
    try {
        $clock = [Diagnostics.Stopwatch]::StartNew()
        if ($inject) { & $inject }
        $nextSample = 0
        do {
            if ($firstMatch -lt 0 -or $stable) {
                if ($frame) { $frame.Dispose(); $frame = $null }
                $frame = Capture-Frame
                $sampleMs = $clock.Elapsed.TotalMilliseconds
                $mismatch = $null
                foreach ($point in $points) {
                    $actual = Pixel $frame $point.X $point.Y
                    if ($actual -ne $point.Color) {
                        $mismatch = "pixel ($($point.X),$($point.Y))=$actual expected=$($point.Color)"
                        break
                    }
                }
                if ($mismatch -and $stable) { throw "$name changed: $mismatch" }
                if (!$mismatch -and $firstMatch -lt 0) {
                    $firstMatch = $sampleMs
                    Save-Frame $frame $name
                }
            }
            $text = (Read-Events).Substring($after)
            $seen = @([regex]::Matches($text, $actionLine) | ForEach-Object Value)
            if ($seen.Count -gt $eventCount) { throw "$name emitted unexpected input events: $($seen -join '; ')" }
            $ready = $seen.Count -eq $eventCount -and $firstMatch -ge 0
            foreach ($pattern in $expected) {
                if (![regex]::IsMatch($text, "(?m)$pattern")) { $ready = $false }
            }
            if ($ready) {
                if ($quietUntil -lt 0) { $quietUntil = $clock.ElapsedMilliseconds + $quietMs }
                if ($clock.ElapsedMilliseconds -ge $quietUntil) {
                    if ($marker) { Record ('PASS {0} injection_to_first_sampled_marker_ms={1:F1}' -f $name, $firstMatch) }
                    else { Record "PASS $name" }
                    return $text
                }
            }
            $nextSample += 30
            $wait = $nextSample - $clock.ElapsedMilliseconds
            if ($wait -gt 0) { Start-Sleep -Milliseconds $wait }
            else { $nextSample = $clock.ElapsedMilliseconds }
        } while ($clock.ElapsedMilliseconds -lt 8000)
        throw "Timed out on $name; $mismatch; expected=[$($expected -join '; ')] observed=[$($seen -join '; ')]"
    } catch {
        if ($frame) { Save-Frame $frame "$name-failed" }
        throw
    } finally {
        if ($frame) { $frame.Dispose() }
    }
}

function Observe-Animation($pose) {
    $start = Page-Point $pose 292 18
    $end = Page-Point $pose 387 18
    $firstX = -1
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $frame = Capture-Frame
        try {
            if ((Pixel $frame 10 75) -ne 'ffce35') { throw 'GPUI sentinel disappeared during animation capture' }
            for ($x = $start.X; $x -le $end.X; ++$x) {
                if ((Pixel $frame $x $start.Y) -ne 'ffe43b') { continue }
                if ($firstX -lt 0) {
                    $firstX = $x
                    Save-Frame $frame "$($pose.Name)-animation-a"
                } elseif ($firstX -ne $x) {
                    Save-Frame $frame "$($pose.Name)-animation-b"
                    Record "PASS $($pose.Name) dot moved client_x=$firstX->$x"
                    return
                }
                break
            }
            if ($clock.ElapsedMilliseconds -ge 3000) {
                Save-Frame $frame "$($pose.Name)-animation-failed"
                throw "Animated CEF dot missing or stationary in $($pose.Name), first_x=$firstX"
            }
        } finally { $frame.Dispose() }
        Start-Sleep -Milliseconds 75
    } while ($true)
}

function Drive-Pose($pose, [int]$index, [double]$previousScroll) {
    $name = $pose.Name
    $focus = Page-Point $pose $pose.FieldX 52
    $cover = Page-Point $pose 255 125 'd93e57'
    $exposed = Page-Point $pose $pose.CornerX $pose.CornerY
    $wheel = Page-Point $pose 100 170
    $pointer = 2 * $index - 1
    $pointerMarker = Page-Point $pose 178 47 (Marker-Color $pointer)
    Invoke-Action "$name-focus" { Mouse $focus.X $focus.Y } @("^WEB pointer n=$pointer x=$($pose.FieldX) y=52 trusted=true\r?$") 1 @($pointerMarker) -Marker | Out-Null
    Invoke-Action "$name-type" { Assert-Foreground; [WinProbe]::TypeSpike() } @("^WEB typed n=$index field=$($pose.Field) trusted=true\r?$") 1 @(
        (Page-Point $pose 178 67 (Marker-Color $index))
    ) -Marker | Out-Null
    Invoke-Action "$name-covered" { Mouse $cover.X $cover.Y } @('^NATIVE_CARD_CLICK\r?$') 1 @(
        $cover, $pointerMarker, (Page-Point $pose 226 92 '1c766a')
    ) -Stable | Out-Null
    ++$pointer
    Invoke-Action "$name-exposed" { Mouse $exposed.X $exposed.Y } @(
        "^WEB pointer n=$pointer x=$($pose.CornerX) y=$($pose.CornerY) trusted=true\r?$"
    ) 1 @((Page-Point $pose 178 47 (Marker-Color $pointer))) -Marker | Out-Null
    $scrollPattern = "^WEB scroll n=$index y=([0-9]+(?:\.[0-9]+)?)\r?$"
    $receipt = Invoke-Action "$name-wheel" { Mouse $wheel.X $wheel.Y -480 } @("^WEB wheel n=$index trusted=true\r?$", $scrollPattern) 2 @(
        (Page-Point $pose 202 67 (Marker-Color $index))
    ) -Marker
    $scroll = [double][regex]::Match($receipt, "(?m)$scrollPattern").Groups[1].Value
    if ($scroll -le $previousScroll) { throw "$name did not scroll down: previous=$previousScroll actual=$scroll" }
    Record "PASS $name scroll y=$scroll"
    return $scroll
}

function Get-SceneProcesses([int]$rendererId, [switch]$strict) {
    $filter = "Name = '$exeName' OR ProcessId = $rendererId"
    $rows = @(Get-CimInstance Win32_Process -Filter $filter)
    $parents = @{}
    foreach ($row in $rows) { $parents[[int]$row.ProcessId] = [int]$row.ParentProcessId }
    foreach ($row in $rows) {
        if ($row.Name -ine $exeName) { continue }
        $id = [int]$row.ProcessId
        $samePath = $row.ExecutablePath -ieq $exe
        $ancestor = [int]$row.ParentProcessId
        $visited = @{}
        while (!$samePath -and $ancestor -gt 0 -and $ancestor -ne $process.Id -and !$visited.ContainsKey($ancestor)) {
            $visited[$ancestor] = $true
            if (!$parents.ContainsKey($ancestor)) {
                $parent = Get-CimInstance Win32_Process -Filter "ProcessId = $ancestor" -Property ParentProcessId
                $parents[$ancestor] = [int]$parent.ParentProcessId
            }
            $ancestor = $parents[$ancestor]
        }
        $relation = if ($samePath) { 'staged-exe' } elseif ($ancestor -eq $process.Id) { 'broker-parent-chain' } else { '' }
        if (!$relation) {
            if (!$row.ExecutablePath) { throw "Cannot exclude same-basename PID ${id}: Win32_Process path and broker relation unavailable" }
            continue
        }
        if ($strict -and !$row.CommandLine) { throw "Win32_Process command line unavailable for owned PID $id" }
        if ($row.CommandLine -match '(?:^|[\s"])--no-sandbox(?=$|[\s"=])') { throw "Owned PID $id has a --no-sandbox switch" }
        $typeMatch = [regex]::Match(($row.CommandLine ?? ''), '(?:^|[\s"])--type="?([\w-]+)(?=$|[\s"])')
        $type = if (!$row.CommandLine) { 'unavailable' } elseif ($typeMatch.Success) { $typeMatch.Groups[1].Value } else { 'broker' }
        [pscustomobject]@{ Id = $id; Parent = [int]$row.ParentProcessId; Relation = $relation; Type = $type }
    }
}

function Record-Processes([string]$stage, [array]$owned) {
    foreach ($item in $owned) {
        $switchStatus = if ($item.Type -eq 'unavailable') { 'unavailable' } else { 'false' }
        Record "PROCESS stage=$stage pid=$($item.Id) parent_pid=$($item.Parent) relation=$($item.Relation) type=$($item.Type) no_sandbox_switch=$switchStatus"
    }
}

function Check-QuietTile([string]$name, $pose, [string]$color) {
    $click = Page-Point $pose 100 52
    $wheel = Page-Point $pose 100 170
    $sample = Page-Point $pose 150 30 $color
    Invoke-Action "$name-click" { Mouse $click.X $click.Y } @('^NATIVE_TILE_CLICK\r?$') 1 @($sample) -Stable | Out-Null
    Invoke-Action "$name-wheel" { Mouse $wheel.X $wheel.Y -480 } @() 0 @($sample) -Stable | Out-Null
}

try {
    $exe = (Resolve-Path -LiteralPath $Exe).Path
    if ((Split-Path -Leaf $exe) -ine $exeName) { throw "Expected a uniquely staged $exeName bootstrap" }
    Add-Type -Path "$PSScriptRoot/WinProbe.cs"
    Add-Type -AssemblyName System.Drawing.Common
    [void][WinProbe]::SetProcessDpiAwarenessContext([IntPtr](-4))
    [WinProbe]::CheckInputDesktop()
    Record "PASS OpenInputDesktop session=$([Diagnostics.Process]::GetCurrentProcess().SessionId)"

    $process = Start-Process -PassThru -FilePath $exe -WorkingDirectory (Split-Path -Parent $exe) `
        -RedirectStandardOutput $eventsPath -RedirectStandardError (Join-Path $Out 'stderr.txt')
    Record "START bootstrap_pid=$($process.Id)"
    $broker = Await-Log '^BROKER_INITIALIZED pid=(\d+) sentinel_read_open=true sentinel_write_open=true\r?$' 15
    if ([int]$broker.Groups[1].Value -ne $process.Id) { throw 'Broker receipt PID does not match the launched bootstrap' }
    $window = Await-Log '^GPUI_WINDOW scale=([\d.]+) gpu=([^\r\n]+)\r?$' 15
    if ([double]$window.Groups[1].Value -ne 1) { throw 'This pixel-exact scene receipt requires GPUI scale=1' }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $process.Refresh()
        if ($process.HasExited) { throw "Broker exited $($process.ExitCode) before exposing a GPUI HWND" }
        $hwnd = $process.MainWindowHandle
        if ($hwnd -ne [IntPtr]::Zero) { break }
        Start-Sleep -Milliseconds 40
    } while ($clock.ElapsedMilliseconds -lt 3500)
    if ($hwnd -eq [IntPtr]::Zero) { throw 'No visible GPUI HWND' }
    if (![WinProbe]::Activate($hwnd)) { throw 'Desktop input unavailable: cannot activate the visible GPUI HWND' }
    Assert-Foreground
    Record 'PASS native desktop foreground'

    $policy = Await-Log '^RENDERER_POLICY pid=(\d+) restricted=1 integrity=0x0 read_open_win32=(\d+) write_open_win32=5\r?$' 15
    $rendererId = [int]$policy.Groups[1].Value
    $readError = [int]$policy.Groups[2].Value
    if ($rendererId -le 0 -or $rendererId -eq $process.Id) { throw 'Expected a renderer PID distinct from the broker' }
    if ($readError -notin 0, 5) { throw "Renderer sentinel read returned unexpected Win32 status $readError" }
    $readResult = if ($readError -eq 0) { 'allowed/non-discriminating' } else { 'denied' }
    Record "PASS broker read/write allowed; renderer_pid=$rendererId restricted=1 integrity=0x0 read_open_win32=$readError ($readResult) write_open_win32=5"
    Await-Log '^FIXTURE_RENDERER_POLICY pid=\d+ restricted=1 integrity=0x(?:0|1000) read_open_win32=[05] write_open_win32=5\r?$' 15 | Out-Null
    $owned = @(Get-SceneProcesses $rendererId -Strict)
    Record-Processes 'attached' $owned
    if (!($owned | Where-Object { $_.Id -eq $process.Id -and $_.Relation -eq 'staged-exe' -and $_.Type -eq 'broker' })) {
        throw 'Cannot bind the broker receipt to the staged executable in Win32_Process'
    }
    if (!($owned | Where-Object { $_.Id -eq $rendererId -and $_.Type -eq 'renderer' })) {
        throw 'Cannot bind the policy receipt PID to an owned Win32_Process renderer'
    }
    Await-Log '^WEB raf-ready\r?$' 12 | Out-Null
    Await-Log '^POSE full\r?$' | Out-Null
    $badge = '{0:x6}' -f ($rendererId -band 0xffffff)
    $full = @{ Name = 'full'; X = 54; Y = 112; Scale = 1; CornerX = 226; CornerY = 93; Field = 'first'; FieldX = 100 }
    $panned = @{ Name = 'panned'; X = -10; Y = 154; Scale = 0.5; CornerX = 228; CornerY = 94; Field = 'second'; FieldX = 254 }
    $small = @{ X = 54; Y = 112; Scale = 0.1 }
    $fullPixels = @(
        (Point 16 90 '182239'), (Point 54 112 '253550'),
        (Page-Point $full 350 70 '1c766a'), (Page-Point $full 178 20 $badge), (Page-Point $full 255 125 'd93e57')
    )
    Await-Log '^FIXTURE_CONTEXT independent=true\r?$' | Out-Null
    $fullPixels += Point 490 210 '52386f'
    Invoke-Action 'full-scene' $null @() 0 ($fullPixels + @(
        (Page-Point $full 178 47 '35526e'), (Page-Point $full 178 67 '35526e'), (Page-Point $full 202 67 '35526e')
    )) | Out-Null
    Record "PASS full renderer badge pid=$rendererId rgb=$badge"
    Invoke-Action 'full-rounded-outside' { Mouse 54 112 } @() 0 @(
        (Point 54 112 '253550'), (Page-Point $full 178 47 '35526e')
    ) -Stable | Out-Null
    Observe-Animation $full
    $scroll = Drive-Pose $full 1 0

    Invoke-Action 'panned-scene' { Mouse 138 34 } @('^POSE panned\r?$') 0 @(
        (Point 27 189 '182239'), (Point 28 189 '1c766a'), (Point 100 413 '253550'), (Point 100 414 '182239'),
        (Page-Point $panned 350 70 '1c766a'), (Page-Point $panned 178 20 $badge), (Page-Point $panned 255 125 'd93e57')
    ) | Out-Null
    Record "PASS panned renderer badge pid=$rendererId rgb=$badge"
    Invoke-Action 'panned-clipped-outside' { Mouse 27 189 } @() 0 @(
        (Point 27 189 '182239'), (Page-Point $panned 178 47 (Marker-Color 2))
    ) -Stable | Out-Null
    Observe-Animation $panned
    $scroll = Drive-Pose $panned 2 $scroll

    Invoke-Action 'live10-scene' { Mouse 228 34 } @('^POSE live10\r?$') 0 @((Page-Point $small 150 30 '1c766a')) | Out-Null
    $liveClick = Page-Point $small 100 50
    Invoke-Action 'live10-pointer' { Mouse $liveClick.X $liveClick.Y } @('^WEB pointer n=5 x=100 y=50 trusted=true\r?$') 1 @(
        (Page-Point $small 150 30 '1c766a')
    ) | Out-Null
    Invoke-Action 'card10-scene' { Mouse 318 34 } @('^POSE card10\r?$') 0 @((Page-Point $small 150 30 '326a8e')) | Out-Null
    Check-QuietTile 'card10' $small '326a8e'
    Invoke-Action 'full-restored' { Mouse 48 34 } @('^POSE full\r?$') 0 $fullPixels | Out-Null
    Invoke-Action 'detached-scene' { Mouse 408 34 } @(
        '^TRANSPORT_DETACHED\r?$', '^CEF_BROWSER_CLOSED tile=browser\r?$',
        '^CEF_BROWSER_CLOSED tile=fixture\r?$', '^CEF_SHUTDOWN\r?$'
    ) 0 @(
        (Page-Point $full 150 30 '724459'), (Point 490 210 '253550')
    ) | Out-Null
    Check-QuietTile 'detached' $full '724459'
    $inputReceipts = [regex]::Matches((Read-Events), $actionLine).Count
    if ($inputReceipts -ne 15) { throw "Unexpected total input receipt count: $inputReceipts (expected 15)" }

    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $owned = @(Get-SceneProcesses $rendererId)
        $children = @($owned | Where-Object Id -ne $process.Id)
        if (!$children.Count) { break }
        Start-Sleep -Milliseconds 125
    } while ($clock.ElapsedMilliseconds -lt 5000)
    Assert-Foreground
    if (!($owned | Where-Object Id -eq $process.Id)) { throw 'Broker did not stay up after transport detach' }
    Record-Processes 'detached-gpui-live' $owned
    $rendererStillRunning = $rendererId -in $children.Id
    Record "DETACH gpui_live=true cef_shutdown=true owned_children=$($children.Count) receipt_renderer_still_running=$rendererStillRunning"

    [WinProbe]::CloseWindow($hwnd)
    if (!$process.WaitForExit(10000)) { throw 'Broker failed to exit cleanly after WM_CLOSE; package must clean up' }
    if ($process.ExitCode -ne 0) { throw "Broker quit with exit code $($process.ExitCode)" }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $owned = @(Get-SceneProcesses $rendererId)
        if (!$owned.Count) { break }
        Start-Sleep -Milliseconds 125
    } while ($clock.ElapsedMilliseconds -lt 5000)
    Record-Processes 'after-broker-exit' $owned
    if ($owned.Count) { throw "$($owned.Count) processes for the uniquely staged bootstrap remained after clean exit" }
    if ($children.Count) { throw "$($children.Count) CEF children remained after detach while GPUI was still live (none after broker exit)" }
    Record 'PASS renderer-sandboxed CEF scene: bootstrap_exit=0 owned_children_after_exit=0'
} catch {
    Record "FAIL: $_`n$($_.ScriptStackTrace)"
    if ($process -and !$process.HasExited) {
        try {
            if ($hwnd -ne [IntPtr]::Zero) { [WinProbe]::CloseWindow($hwnd) }
            elseif (!$process.CloseMainWindow()) { throw 'No HWND is available for a close request' }
            if (!$process.WaitForExit(4000)) { Record 'Broker still running; delegating forced cleanup to package' }
        } catch { Record "Could not close broker after failure; delegating forced cleanup to package: $_" }
    }
    throw
}
