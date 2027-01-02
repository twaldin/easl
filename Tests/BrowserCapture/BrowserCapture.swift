import AppKit
import CanvasCore
import WebKit

@testable import CanvasApp

private struct Failure: Error, CustomStringConvertible {
    let description: String
}

private func wallMs() -> Double { Date().timeIntervalSince1970 * 1000 }

/// What the lamp in a decoded frame shows: one bit per colour channel, 0 (black) to 7 (white).
private func lamp(_ image: CGImage, pageWidth: Double) -> Int? {
    let scale = Double(image.width) / pageWidth
    var pixel = [UInt8](repeating: 0, count: 4)
    guard let context = CGContext(data: &pixel, width: 1, height: 1, bitsPerComponent: 8, bytesPerRow: 4,
                                  space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                  bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
    let x = 60 * scale, y = Double(image.height) - 60 * scale
    context.draw(image, in: CGRect(x: -x, y: -y, width: Double(image.width), height: Double(image.height)))
    return (pixel[0] > 128 ? 1 : 0) + (pixel[1] > 128 ? 2 : 0) + (pixel[2] > 128 ? 4 : 0)
}

/// A picture small enough to compare: 100 by 68 points of colour.
private func thumb(_ image: CGImage) -> [UInt8] {
    var pixels = [UInt8](repeating: 0, count: 100 * 68 * 4)
    let context = CGContext(data: &pixels, width: 100, height: 68, bitsPerComponent: 8, bytesPerRow: 400,
                            space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    context.interpolationQuality = .medium
    context.draw(image, in: CGRect(x: 0, y: 0, width: 100, height: 68))
    return pixels
}

/// How many of their points differ by more than `levels` of 255: 6 is more than coding the same
/// picture twice makes, 40 more than coding it as video and as JPEG does.
private func difference(_ a: [UInt8], _ b: [UInt8], by levels: Int) -> Int {
    guard a.count == b.count else { return .max }
    return stride(from: 0, to: a.count, by: 4).count { at in (at..<at + 3).contains { abs(Int(a[$0]) - Int(b[$0])) > levels } }
}

/// A viewer on the host's real socket. It decodes every frame and acknowledges it after `delay`,
/// the way back of its link: the first three choose JPEG (fast) or video.
private actor Viewer {
    struct Shown: Sendable {
        let at: Double
        let input: Int
        let lamp: Int?
        let format: String
        let refresh: Bool
        let loading: Bool
        let width: Int
        let thumb: [UInt8]
    }

    private let connection: EaslConnection
    private var delay: Duration
    private var stream = ""
    private var pageWidth = 1.0
    private var video = SurfaceVideoDecoder()
    private var assembly = SurfaceRefreshAssembly()
    private var stashed: [JSONValue]? = []
    private var seq = 0
    private(set) var shown: [Shown] = []
    private(set) var problem: String?

    init(path: String, delay: Duration) {
        connection = EaslConnection(.unixSocket(path))
        self.delay = delay
    }

    /// The link changes under the stream, which keeps the coding it chose at first.
    func acknowledge(after delay: Duration) { self.delay = delay }

    func open(board: BoardID, tile: ObjectID) async throws {
        let events = connection.events()
        connection.subscribe(board: board, events: ["surface.frame"])
        Task { for await event in events where event.name == "surface.frame" { self.received(event.data) } }
        let opened = try await connection.request("surface.stream", .object(["id": .string(tile), "scale": .number(2), "format": .string("h264")]))
        guard let id = opened["stream"]?.string, let width = opened["size"]?["w"]?.number else { throw Failure(description: "no stream in \(opened)") }
        (stream, pageWidth) = (id, width)
        try await acknowledge(0)
        let early = stashed ?? []
        stashed = nil
        early.forEach(received)
    }

    func close() {
        connection.close()
    }

    /// Sends events in one batch and answers the number of the last.
    @discardableResult
    func send(_ events: [[String: JSONValue]]) async throws -> Int {
        var numbered: [JSONValue] = []
        for var event in events {
            seq += 1
            event["seq"] = .number(Double(seq))
            numbered.append(.object(event))
        }
        let last = seq
        _ = try await connection.request("surface.input", .object(["stream": .string(stream), "events": .array(numbered)]))
        return last
    }

    private func acknowledge(_ frame: Int) async throws {
        _ = try await connection.request("surface.ack", .object(["stream": .string(stream), "frame": .number(Double(frame))]))
    }

    private func received(_ data: JSONValue) {
        if stashed != nil { stashed?.append(data); return }
        let at = wallMs()
        do {
            guard data["stream"]?.string == stream, let number = data["seq"]?.int, let input = data["input"]?.int,
                  let name = data["format"]?.string, let format = SurfaceFormat(rawValue: name),
                  let bytes = data["data"]?.string.flatMap({ Data(base64Encoded: $0) }),
                  let width = data["width"]?.int, let height = data["height"]?.int,
                  let w = data["size"]?["w"]?.number, let h = data["size"]?["h"]?.number, let scale = data["scale"]?.number,
                  let loading = data["loading"]?.bool else { throw Failure(description: "malformed frame") }
            var frame = SurfaceEvent.Frame(stream: stream, seq: number, input: input, size: CGSize(width: w, height: h), scale: scale,
                                           format: format, data: bytes, width: width, height: height, back: false, forward: false, loading: loading)
            frame.refresh = data["refresh"]?.bool ?? false
            frame.supersedes = data["supersedes"]?.int
            frame.canvas = data["canvas"].flatMap { value in value["w"]?.number.flatMap { w in value["h"]?.number.map { CGSize(width: w, height: $0) } } }
            frame.offset = data["offset"]?.int
            frame.total = data["total"]?.int
            if frame.supersedes != nil, (frame.offset ?? 0) == 0 { video = SurfaceVideoDecoder() }
            if let offset = frame.offset {
                let whole = try assembly.append(frame: frame)
                let connection = connection, stream = stream
                Task { _ = try? await connection.request("surface.progress", .object(["stream": .string(stream), "frame": .number(Double(number)), "offset": .number(Double(offset))])) }
                guard let whole else { return }
                frame = whole
            } else {
                assembly.reset()
            }
            let image = try SurfaceImageDecoder.decode(frame.data, format: format, width: width, height: height,
                canvas: frame.canvas ?? CGSize(width: width, height: height), video: video, refinement: frame.refresh)
            shown.append(Shown(at: at, input: input, lamp: lamp(image, pageWidth: pageWidth), format: name, refresh: frame.refresh, loading: loading, width: image.width, thumb: thumb(image)))
            let delay = delay
            Task {
                if delay > .zero { try? await Task.sleep(for: delay) }
                try? await self.acknowledge(number)
            }
        } catch {
            problem = "\(error)"
        }
    }

    /// How many pictures after the first `count` differ from the one before.
    func pictures(after count: Int) -> Int {
        zip(shown.dropFirst(max(0, count - 1)), shown.dropFirst(max(1, count))).count { difference($0.thumb, $1.thumb, by: 6) > 0 }
    }

    /// The first frame after `count` earlier ones that shows another picture than the last of them.
    func first(after count: Int, within limit: Duration) async -> Shown? {
        let deadline = ContinuousClock.now + limit
        guard let before = shown.prefix(count).last else { return nil }
        while ContinuousClock.now < deadline {
            if let found = shown.dropFirst(count).first(where: { difference($0.thumb, before.thumb, by: 6) > 0 }) { return found }
            try? await Task.sleep(for: .milliseconds(2))
        }
        return nil
    }

    /// The first frame after `count` earlier ones that shows `colour`.
    func first(_ colour: Int, after count: Int, within limit: Duration) async -> Shown? {
        let deadline = ContinuousClock.now + limit
        while ContinuousClock.now < deadline {
            if let found = shown.dropFirst(count).first(where: { $0.lamp == colour }) { return found }
            try? await Task.sleep(for: .milliseconds(2))
        }
        return nil
    }
}

/// A board window with one real browser tile, served on a real socket.
@MainActor
private final class Host {
    let registry: BoardRegistry
    let board: Board
    let canvas: CanvasView
    let window: NSWindow
    let router: ApiRouter
    let path: String
    let tile: BrowserTile
    let id: ObjectID
    private let server: SocketServer

    init(root: URL, page: URL) async throws {
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        path = root.appendingPathComponent("s").path
        registry = BoardRegistry(store: BoardStore(directory: root.appendingPathComponent("boards")))
        board = try await registry.open(root: root)
        router = ApiRouter(registry: registry)
        canvas = CanvasView(board: board, viewport: nil)
        window = NSWindow(contentRect: NSRect(x: 10, y: 10, width: 1100, height: 720), styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        canvas.frame = window.contentView!.bounds
        window.contentView!.addSubview(canvas)
        board.onEvent = { [weak canvas] in canvas?.apply($0) }
        window.orderFrontRegardless()
        canvas.show(Viewport(rect: Frame(x: -20, y: -20, w: 1100, h: 720), zoom: 1))
        let object = board.create(type: .browser, props: .object(["url": .string(page.absoluteString)]), frame: Frame(x: 0, y: 0, w: 1000, h: 680))
        id = object.id
        guard let content = canvas.tiles[object.id]?.content as? BrowserTile else { throw Failure(description: "no browser tile") }
        tile = content
        server = SocketServer(path: path) { [router] request, connection in await router.handle(request, connection: connection) }
        router.surface = { [registry, weak canvas] request, connection in
            let peer = SocketPeer(connection: connection, registry: registry) { _, id in canvas?.tiles[id]?.content as? BrowserTile }
            return try await BrowserSurfaceHost.shared.handle(request, from: peer)
        }
        try server.start()
        await tile.markDriven()
        try await until("the page loads") { self.tile.webView?.isLoading == false && self.tile.webView?.title == "capture" }
    }

    func close() {
        board.onEvent = nil
        canvas.discard()
        window.close()
        server.stop()
    }

    @discardableResult
    func script(_ source: String) async throws -> Double {
        guard let webView = tile.webView else { throw Failure(description: "the page is gone") }
        return try await withCheckedThrowingContinuation { continuation in
            webView.evaluateJavaScript(source) { value, error in
                if let error { continuation.resume(throwing: Failure(description: "\(source): \(error)")) }
                else { continuation.resume(returning: (value as? NSNumber)?.doubleValue ?? 0) }
            }
        }
    }

    /// A wheel event of this Mac's own user over the page.
    func wheel(_ dy: Int32) throws {
        guard let webView = tile.webView, let cg = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2, wheel1: dy, wheel2: 0, wheel3: 0) else {
            throw Failure(description: "no wheel event")
        }
        let point = webView.convert(NSPoint(x: 500, y: webView.isFlipped ? 400 : webView.bounds.height - 400), to: nil)
        cg.timestamp = CGEventTimestamp(ProcessInfo.processInfo.systemUptime * 1_000_000_000)
        cg.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
        cg.location = CGPoint(x: point.x, y: (NSScreen.screens.first?.frame.height ?? 0) - point.y)
        guard let event = NSEvent(cgEvent: cg) else { throw Failure(description: "no wheel event") }
        webView.scrollWheel(with: event)
    }

    /// The page as it is, drawn for this alone, `width` pixels wide and coded as the viewer's picture is.
    func picture(width: Int) async throws -> [UInt8] {
        let configuration = WKSnapshotConfiguration()
        configuration.snapshotWidth = NSNumber(value: Double(width) / window.backingScaleFactor)
        guard let webView = tile.webView,
              let image = try await webView.takeSnapshot(configuration: configuration).cgImage(forProposedRect: nil, context: nil, hints: nil) else {
            throw Failure(description: "the page can't be drawn")
        }
        guard image.width == width, let coded = SurfaceImageEncoder.jpeg(image),
              let decoded = try? SurfaceImageDecoder.decode(coded.data, format: .jpeg, width: width, height: image.height,
                  canvas: CGSize(width: width, height: image.height), video: SurfaceVideoDecoder(), refinement: false) else {
            throw Failure(description: "the page can't be drawn \(width) pixels wide")
        }
        return thumb(decoded)
    }

    /// CPU seconds so far of this process and the page's WebKit processes.
    func cpu() -> [String: Double] {
        var result = ["app": Self.cpu(getpid())]
        for (name, key) in [("web", "_webProcessIdentifier"), ("gpu", "_gpuProcessIdentifier")] {
            if let webView = tile.webView, webView.responds(to: NSSelectorFromString(key)), let pid = webView.value(forKey: key) as? pid_t, pid > 0 {
                result[name] = Self.cpu(pid)
            }
        }
        return result
    }

    private static let tick: Double = {
        var base = mach_timebase_info_data_t()
        mach_timebase_info(&base)
        return Double(base.numer) / Double(base.denom) / 1e9
    }()

    private static func cpu(_ pid: pid_t) -> Double {
        var usage = rusage_info_v4()
        let status = withUnsafeMutablePointer(to: &usage) {
            $0.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) { proc_pid_rusage(pid, RUSAGE_INFO_V4, $0) }
        }
        return status == 0 ? Double(usage.ri_user_time + usage.ri_system_time) * tick : .nan
    }
}

@MainActor
private func until(_ what: String, within limit: Duration = .seconds(20), _ condition: () async throws -> Bool) async throws {
    let deadline = ContinuousClock.now + limit
    while try await !condition() {
        guard ContinuousClock.now < deadline else { throw Failure(description: "timed out: \(what)") }
        try await Task.sleep(for: .milliseconds(10))
    }
}

/// The app's own `main` stays in the link; this is the entry point instead (`run.py`).
@MainActor
@_cdecl("EaslBrowserCaptureMain")
func easlBrowserCaptureMain(_ argc: Int32, _ argv: UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>) -> Int32 {
    BrowserCapture.main()
    return 0
}

@MainActor
private enum BrowserCapture {
    static func main() {
        // A run that is ended for taking too long still shows how far it came.
        setvbuf(stdout, nil, _IOLBF, 0)
        let app = CanvasApplication.shared
        Task { @MainActor in
            do {
                try await run()
                exit(0)
            } catch {
                FileHandle.standardError.write(Data("FAIL \(error)\n".utf8))
                exit(1)
            }
        }
        app.run()
    }

    private static func run() async throws {
        let environment = ProcessInfo.processInfo.environment
        guard let home = environment["EASL_HOME"], CommandLine.arguments.count > 1 else { fatalError("run.py must provide EASL_HOME and the fixture directory") }
        _ = NSApplication.shared.setActivationPolicy(.accessory)
        NSApplication.shared.finishLaunching()
        let page = URL(fileURLWithPath: CommandLine.arguments[1]).appendingPathComponent("page.html")
        let samples = Int(environment["EASL_CAPTURE_SAMPLES"] ?? "") ?? 0
        let later = Duration.milliseconds(Int(environment["EASL_CAPTURE_ACK"] ?? "") ?? 0)
        for (mode, delay) in [("jpeg", Duration.zero), ("video", .milliseconds(60))] {
            let host = try await Host(root: URL(fileURLWithPath: home).appendingPathComponent(mode), page: page)
            let viewer = Viewer(path: host.path, delay: delay)
            defer { host.close() }
            try await viewer.open(board: host.board.id, tile: host.id)
            // The link probe's three, then the first of the kind it chose.
            try await until("\(mode) frames arrive") { await viewer.shown.count >= 4 }
            if samples > 0 {
                if mode == "jpeg" { await viewer.acknowledge(after: later) }
                try await measure(mode, host, viewer, samples: samples)
            } else {
                try await regress(mode, host, viewer)
            }
            if let problem = await viewer.problem { throw Failure(description: "\(mode): \(problem)") }
            await viewer.close()
        }
        print("BROWSER_CAPTURE_COMPLETE")
    }

    private static func captures() -> (n: Int, ms: Double) {
        let total = Metrics.shared.snapshot()["counters"]?["surface.capture"]?["total"]
        return (total?["n"]?.int ?? 0, total?["ms"]?.number ?? 0)
    }

    private static let press: [[String: JSONValue]] = ["down", "up"].map {
        ["kind": .string("mouse"), "action": .string($0), "x": .number(60), "y": .number(60)]
    }

    private static func report(_ fields: [String: Any]) {
        let data = try! JSONSerialization.data(withJSONObject: fields, options: [.sortedKeys])
        print(String(decoding: data, as: UTF8.self))
    }

    /// Counts what an interval of `seconds` costs and how many pictures the viewer got.
    private static func interval(_ mode: String, _ name: String, _ host: Host, _ viewer: Viewer, seconds: Double) async throws -> (captures: Int, pictures: Int) {
        let cpu = host.cpu(), captured = captures(), frames = await viewer.shown.count
        try await Task.sleep(for: .seconds(seconds))
        let after = host.cpu(), now = captures(), got = await viewer.shown.count
        var fields: [String: Any] = ["mode": mode, "case": name, "seconds": seconds, "captures": now.n - captured.n,
                                     "captureMs": now.ms - captured.ms, "frames": got - frames,
                                     "pictures": await viewer.pictures(after: frames)]
        for (key, value) in after { if let before = cpu[key], value.isFinite, before.isFinite { fields["cpu_" + key] = value - before } }
        report(fields)
        return (now.n - captured.n, fields["pictures"] as! Int)
    }

    /// Changes the lamp and answers how long after the page did it the viewer had the frame.
    private static func change(_ mode: String, _ name: String, _ host: Host, _ viewer: Viewer, colour: Int, _ start: () async throws -> Void) async throws -> Double {
        let count = await viewer.shown.count, sent = wallMs()
        try await host.script("next = \(colour); changedAt = 0; 1")
        try await start()
        guard let shown = await viewer.first(colour, after: count, within: .seconds(5)) else {
            throw Failure(description: "\(mode) \(name): the page changed but no frame showed it")
        }
        let changed = try await host.script("changedAt")
        let earlier = await viewer.shown.dropFirst(count).count { $0.at < shown.at }
        report(["mode": mode, "case": name, "changeToFrame": shown.at - changed, "startToFrame": shown.at - sent, "format": shown.format, "framesBefore": earlier])
        return shown.at - changed
    }

    /// Costs and delays, only of the cases EASL_CAPTURE_CASES names, if it names any.
    private static func measure(_ mode: String, _ host: Host, _ viewer: Viewer, samples: Int) async throws {
        let cases = (ProcessInfo.processInfo.environment["EASL_CAPTURE_CASES"] ?? "").split(separator: ",").map(String.init)
        func wanted(_ name: String) -> Bool { cases.isEmpty || cases.contains(name) }
        func rest(_ range: ClosedRange<Int>) async throws { try await Task.sleep(for: .milliseconds(Int.random(in: range))) }
        var colour = 0
        func next() -> Int { colour = colour % 6 + 1; return colour }
        try await Task.sleep(for: .seconds(4))
        if wanted("unchanged") { _ = try await interval(mode, "unchanged", host, viewer, seconds: 30) }
        // `clickQuiet` and what follows it come after a pause long enough for the last picture's sharp refresh.
        for (name, pause) in [("click", 300...900), ("late800", 300...900), ("lateAny", 300...900), ("clickQuiet", 2500...3500), ("quiet", 2500...3500), ("ownWheel", 2500...3500)] where wanted(name) {
            for _ in 0..<samples {
                try await rest(pause)
                switch name {
                case "ownWheel":
                    let count = await viewer.shown.count, sent = wallMs()
                    try host.wheel(-30)
                    guard let shown = await viewer.first(after: count, within: .seconds(8)) else { throw Failure(description: "\(mode): this Mac's own wheel was never shown") }
                    report(["mode": mode, "case": name, "changeToFrame": shown.at - sent, "startToFrame": shown.at - sent])
                case "quiet":
                    _ = try await change(mode, name, host, viewer, colour: next()) { try await host.script("apply(); 1") }
                default:
                    // A page answers a click at once, or after a network's round trip.
                    let delay = name == "late800" ? 800 : name == "lateAny" ? Int.random(in: 300...3000) : 0
                    try await host.script("answersAfter = \(delay); 1")
                    _ = try await change(mode, name, host, viewer, colour: next()) { try await viewer.send(press) }
                }
            }
        }
        // The same while the compositor runs an animation, which has the page drawn all along.
        for name in ["clickSpinning", "quietSpinning"] where wanted(name) {
            try await host.script("answersAfter = 0; start('transform'); 1")
            for _ in 0..<samples {
                try await rest(1500...2500)
                _ = try await change(mode, name, host, viewer, colour: next()) {
                    if name == "clickSpinning" { try await viewer.send(press) } else { try await host.script("apply(); 1") }
                }
            }
            try await host.script("stop(); 1")
        }
        for name in ["canvas", "transform", "framed", "unseen", "colour", "video"] where wanted(name) {
            try await host.script("start('\(name)'); 1")
            try await Task.sleep(for: .seconds(1))
            _ = try await interval(mode, name, host, viewer, seconds: 5)
            try await host.script("stop(); 1")
            try await Task.sleep(for: .seconds(1))
        }
        if wanted("transformUnused") {
            try await host.script("start('transform'); 1")
            try await Task.sleep(for: .seconds(62))
            _ = try await interval(mode, "transformUnused", host, viewer, seconds: 10)
            try await host.script("stop(); 1")
        }
        if wanted("hover") {
            async let hovering: Void = hover(viewer, seconds: 6)
            _ = try await interval(mode, "hover", host, viewer, seconds: 5)
            try await hovering
        }
        if wanted("scroll") {
            async let scrolling: Void = scroll(viewer, seconds: 6)
            _ = try await interval(mode, "scroll", host, viewer, seconds: 5)
            try await scrolling
        }
        if wanted("unchangedAfter") {
            try await Task.sleep(for: .seconds(3))
            _ = try await interval(mode, "unchangedAfter", host, viewer, seconds: 20)
        }
        // Whether a click after a key press is ever reported as reached (`surface.frame`'s input).
        for name in ["clickFence", "clickFenceAfterKey"] where wanted(name) {
            if name == "clickFenceAfterKey" {
                try await viewer.send(["down", "up"].map { ["kind": .string("key"), "action": .string($0), "code": .number(0), "chars": .string("a"), "plain": .string("a")] })
            }
            try await host.script("answersAfter = 0; next = \(next()); 1")
            let sent = wallMs(), last = try await viewer.send(press)
            try await Task.sleep(for: .seconds(4))
            let covering = await viewer.shown.first { $0.input >= last }
            report(["mode": mode, "case": name, "covered": covering != nil, "ms": covering.map { $0.at - sent } ?? -1])
        }
    }

    /// The viewer's last picture must become the page as it is, well before the 10-second recheck.
    private static func agree(_ mode: String, _ name: String, _ host: Host, _ viewer: Viewer) async throws {
        // Long enough for the scroll to have started.
        try await Task.sleep(for: .milliseconds(300))
        var apart = Int.max, last: [UInt8]?
        let started = ContinuousClock.now
        while ContinuousClock.now - started < .seconds(4) {
            guard let shown = await viewer.shown.last else { throw Failure(description: "\(mode): no picture") }
            let page = try await host.picture(width: shown.width)
            // The same JPEG of the same page is the same to the last bit.
            apart = difference(page, shown.thumb, by: shown.format == "jpeg" ? 0 : 40)
            if apart <= (shown.format == "jpeg" ? 0 : 20), page == last {
                report(["mode": mode, "case": "agree", "after": name, "apart": apart])
                return
            }
            last = page
            try await Task.sleep(for: .milliseconds(200))
        }
        throw Failure(description: "\(mode): after \(name) the viewer's picture stays \(apart) points of 6800 apart from the page")
    }

    private static func wheel(_ dy: Double, y: Double = 400) -> [String: JSONValue] {
        ["kind": .string("scroll"), "x": .number(500), "y": .number(y), "dx": .number(0), "dy": .number(dy), "precise": .bool(true)]
    }

    /// Mouse moves at 60 a second over a page that doesn't answer them.
    private static func hover(_ viewer: Viewer, seconds: Double) async throws {
        for step in 0..<Int(seconds * 60) {
            try await viewer.send([["kind": .string("mouse"), "action": .string("move"), "x": .number(Double(300 + step % 200)), "y": .number(400)]])
            try await Task.sleep(for: .milliseconds(16))
        }
    }

    /// Wheel events at 60 a second, down and up again.
    private static func scroll(_ viewer: Viewer, seconds: Double) async throws {
        for step in 0..<Int(seconds * 60) {
            try await viewer.send([wheel(step / 60 % 2 == 0 ? -12 : 12)])
            try await Task.sleep(for: .milliseconds(16))
        }
    }

    private static func regress(_ mode: String, _ host: Host, _ viewer: Viewer) async throws {
        // The first pictures and the sharp one a second later.
        try await Task.sleep(for: .seconds(4))
        let still = try await interval(mode, "unchanged", host, viewer, seconds: 5)
        guard still.captures <= 1, still.pictures == 0 else { throw Failure(description: "\(mode): an unchanged page was drawn \(still.captures) times and sent as \(still.pictures) pictures in 5 s") }

        var colour = 0
        func next() -> Int { colour = colour % 6 + 1; return colour }
        _ = try await change(mode, "click", host, viewer, colour: next()) { try await viewer.send(press) }
        try await host.script("answersAfter = 800; 1")
        _ = try await change(mode, "late", host, viewer, colour: next()) { try await viewer.send(press) }
        // Each of these paints the lamp in a way of its own, without input.
        for name in ["style", "canvas", "frame", "shadow", "scroll", "slide"] {
            try await host.script("prepare('\(name)'); 1")
            try await Task.sleep(for: .seconds(1.5))
            _ = try await change(mode, name, host, viewer, colour: next()) { try await host.script("paint['\(name)'](); 1") }
        }
        for name in ["canvas", "colour", "video", "transform", "framed"] {
            try await host.script("start('\(name)'); 1")
            try await Task.sleep(for: .seconds(1))
            try await host.script("watch(); 1")
            let moving = try await interval(mode, name, host, viewer, seconds: 3)
            // Animations the compositor runs: WebKit is asked where they are, at a rate of our own,
            // and only for a viewer whose link has room for it.
            let compositor = name == "transform" || name == "framed"
            guard compositor && mode == "video" ? moving.pictures <= 2 : moving.pictures >= 6 else { throw Failure(description: "\(mode): a moving \(name) was sent as \(moving.pictures) pictures in 3 s") }
            if compositor {
                guard moving.captures <= 40 else { throw Failure(description: "\(mode): a moving \(name) was drawn \(moving.captures) times in 3 s") }
                guard try await host.script("undisturbed()") == 1 else { throw Failure(description: "\(mode): the page can tell that its \(name) was drawn") }
            }
            try await host.script("stop(); 1")
        }
        if mode == "jpeg" {
            // A link that was fast when the stream opened and isn't any more.
            await viewer.acknowledge(after: .milliseconds(80))
            try await host.script("start('transform'); 1")
            try await Task.sleep(for: .seconds(2))
            let congested = try await interval(mode, "congested", host, viewer, seconds: 3)
            guard congested.pictures <= 2 else { throw Failure(description: "\(mode): a moving transform took \(congested.pictures) frames of a slow link in 3 s") }
            try await host.script("stop(); 1")
            await viewer.acknowledge(after: .zero)
        }
        // WebKit scrolls in this process, without a paint to tell of it.
        async let scrolling: Void = scroll(viewer, seconds: 4)
        try await Task.sleep(for: .seconds(0.5))
        let scrolled = try await interval(mode, "scroll", host, viewer, seconds: 3)
        guard scrolled.pictures >= 6 else { throw Failure(description: "\(mode): a scrolling page was sent as \(scrolled.pictures) pictures in 3 s") }
        try await scrolling
        try await agree(mode, "scroll", host, viewer)
        try await viewer.send([wheel(-300)])
        try await agree(mode, "one wheel event", host, viewer)
        try await viewer.send([wheel(-300, y: 60)])
        try await agree(mode, "a wheel event in a scroller", host, viewer)
        // Nobody's input here: the page does it, or this Mac's own user.
        try await Task.sleep(for: .seconds(1.5))
        try await host.script("scrollBy({ top: 900, behavior: 'smooth' }); 1")
        try await agree(mode, "smooth scrolling", host, viewer)
        try await Task.sleep(for: .seconds(1.5))
        try host.wheel(-300)
        try await agree(mode, "this Mac's own wheel", host, viewer)
        // The page's state is news too, and a reload ends with one.
        try await host.script("setTimeout(() => location.reload(), 50); 1")
        try await until("\(mode): the reloaded page arrives as loaded", within: .seconds(5)) {
            await viewer.shown.last.map { $0.lamp == 0 && !$0.loading } ?? false
        }
    }
}
