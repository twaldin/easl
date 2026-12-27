import AppKit
import Network
import WebKit
import CanvasCore

@testable import CanvasApp

@main
@MainActor
private enum BrowserInitialAdmission {
    private static var failures = 0
    private static let initial = Viewport(
        rect: Frame(x: -5045.000000345375, y: -2260.000000355707,
                    w: 10089.9999999633, h: 4849.999999982363), zoom: 0.1)

    private static func require(_ condition: @autoclosure () -> Bool, _ message: String) {
        if !condition() {
            FileHandle.standardError.write(Data("FAIL \(message)\n".utf8))
            failures += 1
        }
    }

    private static func calls(_ kind: String) -> Int {
        Metrics.shared.snapshot()["counters"]?["card.call.\(kind)"]?["total"]?["n"]?.int ?? 0
    }

    static func main() {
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
        guard let home = ProcessInfo.processInfo.environment["EASL_HOME"] else {
            fatalError("run.py must provide a disposable EASL_HOME")
        }
        let app = NSApplication.shared
        _ = app.setActivationPolicy(.accessory)
        app.finishLaunching()
        let root = URL(fileURLWithPath: home).appendingPathComponent("board", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        if CommandLine.arguments.contains("remote-wheel") {
            try await remoteWheel(root: root)
            return
        }
        if CommandLine.arguments.contains("failed-load") {
            try await failedLoad(root: root)
            return
        }
        try await exercise(root: root, remote: nil, kind: "BrowserTile")
        let host = RemoteHost(name: "admission-regression", sshTarget: "admission-regression.invalid",
                              socketPath: root.appendingPathComponent("absent.sock").path,
                              tmpdir: root.path, easlBin: "easl")
        let absent = EaslConnection(.unixSocket(host.socketPath))
        let mirror = BoardMirror(hostName: host.name, board: "admission-remote",
                                 connection: absent, diagrams: EaslConnection(.unixSocket(host.socketPath)))
        try await exercise(root: root, remote: RemoteSource(host: host, mirror: mirror), kind: "RemoteBrowserTile")
        if failures > 0 { exit(1) }
        print("PASS initial local and remote browser preview admission, 600-point margin, and driven page preservation")
    }

    private static func exercise(root: URL, remote: RemoteSource?, kind: String) async throws {
        let board = Board(id: "admission-\(kind)", root: root)
        let canvas = CanvasView(board: board, viewport: nil, remote: remote)
        canvas.hasHorizontalScroller = false
        canvas.hasVerticalScroller = false
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1009, height: 485),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        canvas.frame = window.contentView!.bounds
        window.contentView!.addSubview(canvas)
        board.onEvent = { canvas.apply($0) }
        defer {
            board.onEvent = nil
            canvas.discard()
            window.close()
        }
        window.orderFrontRegardless()
        canvas.show(initial)
        try await Task.sleep(for: .milliseconds(250))
        Metrics.shared.reset()
        let object = board.create(type: .browser, props: .object(["url": .string("about:blank")]),
                                  frame: Frame(x: 6000, y: 30, w: 600, h: 300))
        guard let tile = canvas.tiles[object.id] else { fatalError("Browser creation produced no tile") }
        try await Task.sleep(for: .milliseconds(350))
        require(calls(kind) == 0, "\(kind) must not request its initial preview outside the 600-point margin")
        let browserRect = CanvasView.docRect(object.frame)
        require(!browserRect.intersects(canvas.documentVisibleRect.insetBy(dx: -600, dy: -600)),
                "\(kind) fixture must actually start beyond proximity")
        var near = canvas.viewport
        near.rect.x = 6000 - near.rect.w - 601
        canvas.show(near)
        try await Task.sleep(for: .milliseconds(200))
        require(calls(kind) == 0, "\(kind) must remain deferred 601 points beyond the viewport")
        near.rect.x += 2
        canvas.show(near)
        try await Task.sleep(for: .milliseconds(350))
        require(calls(kind) > 0, "\(kind) must draw its initial preview 599 points beyond the viewport")
        if let browser = tile.content as? BrowserTile {
            _ = try await browser.perform(.eval(script: "window.admissionToken = 'kept'; window.admissionToken"), driver: nil)
            let page = browser.webView
            canvas.show(initial)
            try await Task.sleep(for: .milliseconds(200))
            let result = try await browser.perform(.eval(script: "window.admissionToken"), driver: nil)
            require(result["value"]?.string == "kept", "An agent can drive a cold offscreen browser without losing page state")
            require(browser.webView === page, "Panning away must preserve the running driven browser session")
        }
    }

    private struct WheelFailure: Error, CustomStringConvertible {
        let description: String
    }

    private static func expect(_ condition: @autoclosure () -> Bool, _ message: String) throws {
        guard condition() else { throw WheelFailure(description: message) }
    }

    private static func until(_ message: String, _ condition: () async -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(12)
        while !(await condition()), ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(20))
        }
        let passed = await condition()
        try expect(passed, message)
    }

    private static func pageMatches(_ web: WKWebView, _ script: String) async -> Bool {
        await withCheckedContinuation { continuation in
            web.evaluateJavaScript(script) { value, error in
                continuation.resume(returning: error == nil && value as? Bool == true)
            }
        }
    }

    private enum WheelHostMode: CaseIterable {
        case absent, noFeedback, current
    }

    private struct WheelPeer: SurfacePeer {
        let socket: SocketPeer
        let mode: WheelHostMode
        var owner: SurfaceOwner { socket.owner }
        var isOpen: Bool { socket.isOpen }
        func tile(_ id: ObjectID) throws -> (board: BoardID, tile: BrowserTile) { try socket.tile(id) }
        func hears(_ event: String, on board: BoardID) -> Bool {
            (event != "surface.scrollUnhandled" || mode == .current) && socket.hears(event, on: board)
        }
    }

    @MainActor
    private final class WheelFixture {
        struct Wheel {
            let stream: String
            let gesture: Int?
        }
        let mode: WheelHostMode
        let registry: BoardRegistry
        let board: Board
        let router: ApiRouter
        let hostCanvas: CanvasView
        let hostWindow: NSWindow
        let path: String
        var server: SocketServer!
        var mirror: BoardMirror?
        var controller: CanvasWindowController?
        var viewerWindow: CanvasWindow?
        var streams: [(id: String, connection: SocketServer.Connection)] = []
        var wheels: [Wheel] = []
        /// What viewers did in the page and with it, without where their pointer and their keys are.
        var inputs: [String] = []
        var errors: [String] = []
        var advertised: [Bool?] = []
        var acknowledgements = 0

        init(root: URL, mode: WheelHostMode) async throws {
            self.mode = mode
            let directory = root.appendingPathComponent("wheel-\(mode)")
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            path = directory.appendingPathComponent("s").path
            registry = BoardRegistry(store: BoardStore(directory: directory.appendingPathComponent("boards")))
            board = try await registry.open(root: directory)
            router = ApiRouter(registry: registry)
            hostCanvas = CanvasView(board: board, viewport: nil)
            hostWindow = NSWindow(contentRect: NSRect(x: 10, y: 10, width: 900, height: 700),
                                  styleMask: [.titled], backing: .buffered, defer: false)
            hostWindow.isReleasedWhenClosed = false
            hostCanvas.frame = hostWindow.contentView!.bounds
            hostWindow.contentView!.addSubview(hostCanvas)
            board.onEvent = { [weak hostCanvas] in hostCanvas?.apply($0) }
            hostWindow.orderFrontRegardless()
            hostCanvas.show(Viewport(rect: Frame(x: -100, y: -100, w: 900, h: 700), zoom: 1))
            router.surface = { [weak self] request, connection in
                guard let self else { throw ApiRouter.Failure("unavailable", "fixture closed") }
                let socket = SocketPeer(connection: connection, registry: self.registry) { [weak self] _, id in
                    self?.hostCanvas.tiles[id]?.content as? BrowserTile
                }
                let result = try await BrowserSurfaceHost.shared.handle(request, from: WheelPeer(socket: socket, mode: self.mode))
                if case .stream = request {
                    try BrowserInitialAdmission.expect(result["scrollGestures"]?.bool == (self.mode == .current),
                               "host must advertise gestures only to a peer subscribed to feedback on its board")
                    guard let stream = result["stream"]?.string else {
                        throw WheelFailure(description: "real host returned no stream")
                    }
                    self.streams.append((stream, connection))
                    if self.mode == .absent, case .object(var fields) = result {
                        fields.removeValue(forKey: "scrollGestures")
                        self.advertised.append(nil)
                        return .object(fields)
                    }
                    self.advertised.append(result["scrollGestures"]?.bool)
                }
                return result
            }
            server = SocketServer(path: path) { [weak self] request, connection in
                await self?.handle(request, connection)
            }
            try server.start()
        }

        func handle(_ request: JSONValue, _ connection: SocketServer.Connection) async -> JSONValue? {
            let method = request["method"]?.string ?? ""
            let events = request["params"]?["events"]?.array ?? []
            if mode != .current, method == "surface.input",
               events.contains(where: { $0["gesture"] != nil }) {
                errors.append("legacy receiver rejected unknown gesture key")
                return .object(["id": request["id"] ?? .null, "ok": .bool(false),
                                "error": .object(["code": .string("invalid_params"),
                                                  "message": .string("unknown scroll key gesture")])])
            }
            let reply = await router.handle(request, connection: connection)
            if method.hasPrefix("surface."), reply?["ok"]?.bool == false {
                errors.append("\(method): \(String(describing: reply?["error"]))")
            }
            if reply?["ok"]?.bool == true {
                if method == "surface.ack" { acknowledgements += 1 }
                if method == "surface.input", let stream = request["params"]?["stream"]?.string {
                    for event in events where event["kind"]?.string != "focus" && event["action"]?.string != "move" {
                        inputs.append(["kind", "action", "name", "text"].compactMap { event[$0]?.string }.joined(separator: " "))
                    }
                    for event in events where event["kind"]?.string == "scroll" {
                        wheels.append(Wheel(stream: stream, gesture: event["gesture"]?.int))
                    }
                }
            }
            return reply
        }

        /// The viewer's own window on the board, once the tile in it streams `object` from the host.
        func view(_ object: ObjectID, root: URL) async throws -> (canvas: CanvasView, window: CanvasWindow, tile: RemoteBrowserTile) {
            let host = RemoteHost(name: "wheel-fixture", sshTarget: "wheel-fixture.invalid",
                                  socketPath: path, tmpdir: root.path, easlBin: "easl", server: .app)
            let mirror = BoardMirror(hostName: host.name, board: board.id,
                                     connection: EaslConnection(.unixSocket(path)),
                                     diagrams: EaslConnection(.unixSocket(path)))
            self.mirror = mirror
            let board = try await mirror.load()
            let window = CanvasWindow(contentRect: NSRect(x: 50, y: 50, width: 1000, height: 750),
                                      styleMask: [.titled, .closable], backing: .buffered, defer: false)
            window.isReleasedWhenClosed = false
            viewerWindow = window
            let controller = CanvasWindowController(window: window, board: board, registry: registry,
                                                    viewport: nil, composerState: ComposerState(),
                                                    remote: RemoteSource(host: host, mirror: mirror))
            self.controller = controller
            controller.isBoardOpen = true
            board.onEvent = { [weak controller] in controller?.apply($0) }
            window.orderFrontRegardless()
            window.layoutIfNeeded()
            let canvas = controller.canvas
            canvas.hasHorizontalScroller = false
            canvas.hasVerticalScroller = false
            canvas.show(Viewport(rect: Frame(x: -100, y: -100, w: 1000, h: 750), zoom: 1))
            guard let tile = canvas.tiles[object]?.content as? RemoteBrowserTile else {
                throw WheelFailure(description: "viewer must contain the actual RemoteBrowserTile")
            }
            try await BrowserInitialAdmission.until("viewer must open and acknowledge the real host stream") { [self] in
                tile.hasOpenStream && acknowledgements > 0
            }
            return (canvas, window, tile)
        }

        func feedback(stream: String, gesture: Int) throws {
            guard let connection = streams.last?.connection else {
                throw WheelFailure(description: "no live viewer socket for feedback")
            }
            let line = try EventLine("surface.scrollUnhandled", board: board.id,
                                     SurfaceScrollUnhandled.data(stream: stream, gesture: gesture))
            try BrowserInitialAdmission.expect(connection.send(encoded: line.data), "feedback must cross the viewer's real unix socket")
        }

        func feedbackBarrier(in tile: RemoteBrowserTile) async throws {
            guard let stream = streams.last else { throw WheelFailure(description: "no current viewer stream") }
            let marker = "wheel-barrier-\(UUID().uuidString)"
            let line = try EventLine("surface.notice", board: board.id,
                                     SurfaceEvent.notice(stream: stream.id, kind: .download, name: marker, state: "finished"))
            try BrowserInitialAdmission.expect(stream.connection.send(encoded: line.data), "ordered feedback barrier must cross the viewer socket")
            try await BrowserInitialAdmission.until("viewer must consume the socket event following stale feedback") {
                tile.subviews.compactMap { $0 as? NSTextField }.contains { $0.stringValue.contains(marker) }
            }
        }

        func close() {
            controller?.board.onEvent = nil
            controller?.discard()
            viewerWindow?.delegate = nil
            viewerWindow?.close()
            mirror?.close()
            board.onEvent = nil
            hostCanvas.discard()
            hostWindow.close()
            server.stop()
        }
    }

    private static func wheel(_ point: NSPoint, phase: Int64, dx: Int32 = 0, dy: Int32? = nil, in window: CanvasWindow) throws {
        guard let cg = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2,
                               wheel1: dy ?? (phase == 4 ? 0 : -24), wheel2: dx, wheel3: 0),
              let field = CGEventField(rawValue: 99), let screen = NSScreen.screens.first else {
            throw WheelFailure(description: "native wheel construction requires a logged-in macOS screen")
        }
        cg.location = CGPoint(x: point.x, y: screen.frame.maxY - point.y)
        cg.timestamp = CGEventTimestamp(ProcessInfo.processInfo.systemUptime * 1_000_000_000)
        cg.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(window.windowNumber))
        cg.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(window.windowNumber))
        cg.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
        cg.setIntegerValueField(field, value: phase)
        guard let event = NSEvent(cgEvent: cg) else { throw WheelFailure(description: "no native wheel event") }
        event.setValue(window, forKey: "_window")
        event.setValue(NSNumber(value: window.windowNumber), forKey: "_windowNumber")
        try expect(event.window === window && abs(event.locationInWindow.x - point.x) < 1
                   && abs(event.locationInWindow.y - point.y) < 1 && event.hasPreciseScrollingDeltas,
                   "native wheel must target the owned viewer window at its page")
        let expected: NSEvent.Phase = phase == 1 ? .began : phase == 4 ? .ended : .changed
        try expect(event.phase == expected, "native wheel phase must survive event construction")
        window.sendEvent(event)
    }

    /// A page goes by script to a port where nobody listens, which is what a sign-in page does whose
    /// helper has gone. Its picture stays as it is, so the viewer knows only from the frame.
    private static func failedLoad(root: URL) async throws {
        let fixture = try await WheelFixture(root: root, mode: .current)
        defer { fixture.close() }
        let closed = try closedPort()
        let page = root.appendingPathComponent("approve.html")
        try """
        <!doctype html><meta charset="utf-8"><title>approve</title>
        <body style="margin:0;background:green"><button onclick="document.body.textContent = 'Authorizing…';
          location = 'http://localhost:\(closed)/callback?code=secret'">Approve</button>
        """.write(to: page, atomically: true, encoding: .utf8)
        let object = fixture.board.create(type: .browser, props: .object(["url": .string(page.absoluteString)]),
                                          frame: Frame(x: 30, y: 30, w: 600, h: 500))
        guard let hostTile = fixture.hostCanvas.tiles[object.id]?.content as? BrowserTile else {
            throw WheelFailure(description: "host must contain a real BrowserTile")
        }
        await hostTile.markDriven()
        let (_, window, tile) = try await fixture.view(object.id, root: root)
        guard let notice = tile.subviews.compactMap({ $0 as? BrowserFailureView }).first else {
            throw WheelFailure(description: "viewer must have a place for the failure")
        }
        let point = tile.convert(NSPoint(x: 150, y: tile.headerHeight + 100), to: window.contentView!.superview)
        var waits: [Double] = []
        for round in 1...10 {
            try await until("approve page \(round) must be there on both sides") {
                guard let web = hostTile.webView, notice.isHidden else { return false }
                return await pageMatches(web, "document.querySelector('button') !== null")
            }
            try expect(window.contentView?.hitTest(point) === tile, "the page must take a click while it is there")
            let clicked = ContinuousClock.now
            _ = await pageMatches(hostTile.webView!, "document.querySelector('button').click(); true")
            try await until("the viewer must say that the page did not load") { !notice.isHidden }
            waits.append(clicked.duration(to: .now) / .milliseconds(1))
            let says = notice.subviews.compactMap { ($0 as? NSTextField)?.stringValue }
            try expect(says.first == "Can't reach localhost:\(closed) on wheel-fixture", "the viewer says \(says)")
            try expect(notice.toolTip == "http://localhost:\(closed)/callback", "the viewer got \(notice.toolTip ?? "no address")")
            try expect(window.contentView?.hitTest(point) !== tile, "nothing in the picture of the page before can be clicked")
            hostTile.load(page.absoluteString)
        }
        try await until("the viewer must show the page again") {
            guard let web = hostTile.webView, notice.isHidden else { return false }
            return await pageMatches(web, "document.querySelector('button') !== null")
        }

        func key(_ type: NSEvent.EventType, _ text: String, _ code: UInt16, _ mods: NSEvent.ModifierFlags = []) -> NSEvent {
            NSEvent.keyEvent(with: type, location: .zero, modifierFlags: mods, timestamp: ProcessInfo.processInfo.systemUptime,
                             windowNumber: window.windowNumber, context: nil, characters: text, charactersIgnoringModifiers: text,
                             isARepeat: false, keyCode: code)!
        }
        func button(_ type: NSEvent.EventType) -> NSEvent {
            NSEvent.mouseEvent(with: type, location: tile.convert(NSPoint(x: 150, y: tile.headerHeight + 300), to: nil), modifierFlags: [],
                               timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil,
                               eventNumber: 0, clickCount: 1, pressure: 1)!
        }
        let none = NSRange(location: NSNotFound, length: 0)
        fixture.inputs.removeAll()
        tile.mouseDown(with: button(.leftMouseDown))
        tile.keyDown(with: key(.keyDown, "a", 0))
        tile.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0), replacementRange: none)
        let held = ["mouse down", "key down", "compose か"]
        try await until("the page must get what is typed in it") { fixture.inputs.count >= held.count }
        _ = await pageMatches(hostTile.webView!, "document.querySelector('button').click(); true")
        try await until("the page must hear that everything held was let go") { fixture.inputs.count >= held.count + 3 }
        try expect(fixture.inputs == held + ["compose ", "mouse up", "key up"], "the page got \(fixture.inputs)")

        fixture.inputs.removeAll()
        let copied = NSPasteboard.general.string(forType: .string)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString("pasted", forType: .string)
        tile.mouseUp(with: button(.leftMouseUp))
        tile.keyUp(with: key(.keyUp, "a", 0))
        tile.keyDown(with: key(.keyDown, "b", 11))
        tile.keyUp(with: key(.keyUp, "b", 11))
        tile.insertText("c", replacementRange: none)
        tile.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0), replacementRange: none)
        tile.paste(nil)
        NSPasteboard.general.clearContents()
        if let copied { NSPasteboard.general.setString(copied, forType: .string) }
        tile.keyDown(with: key(.keyDown, ".", 47, .command))
        try await until("Stop must still reach the page") { fixture.inputs.last == "command stop" }
        try expect(fixture.inputs == ["command stop"], "a page that nobody sees got \(fixture.inputs)")
        try expect(!tile.hasMarkedText(), "nothing is composed in a page that nobody sees")

        let slow = try SlowServer(port: closed)
        defer { slow.stop() }
        notice.onRetry?()
        try await until("the page must be asked for again") { slow.asked > 0 }
        notice.onRetry?()
        try await until("both Retries must reach the page") { fixture.inputs.filter { $0 == "command reload" }.count == 2 }
        try await Task.sleep(for: .milliseconds(500))
        try expect(slow.asked == 1, "a sign-in code was used \(slow.asked) times")

        try expect(fixture.errors.isEmpty, "real surface transport must have no protocol errors: \(fixture.errors)")
        try expect(!notice.isHidden, "the message stays while the page is tried again")
        tile.update(fixture.board.create(type: .browser, props: .object(["url": .string(page.absoluteString)]),
                                         frame: Frame(x: 650, y: 30, w: 200, h: 200)))
        let address = tile.subviews.compactMap { $0 as? BrowserChrome }.first?.subviews.compactMap { $0 as? NSTextField }.first { $0.isEditable }
        try expect(notice.isHidden && address?.stringValue == page.absoluteString,
                   "another page keeps the message of the one before, at \(address?.stringValue ?? "no address")")
        waits.sort()
        print("PASS failed-load: click to notice in the viewer, ms: median \(Int(waits[5])), worst \(Int(waits[9])), n \(waits.count)")
    }

    /// Takes requests for a page and never answers.
    @MainActor
    private final class SlowServer {
        private(set) var asked = 0
        private let listener: NWListener
        private var connections: [NWConnection] = []

        init(port: UInt16) throws {
            let parameters = NWParameters.tcp
            parameters.allowLocalEndpointReuse = true
            parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: NWEndpoint.Port(rawValue: port)!)
            listener = try NWListener(using: parameters)
            listener.newConnectionHandler = { [weak self] connection in
                MainActor.assumeIsolated { self?.take(connection) }
            }
            listener.start(queue: .main)
        }

        private func take(_ connection: NWConnection) {
            connections.append(connection)
            connection.start(queue: .main)
            connection.receive(minimumIncompleteLength: 1, maximumLength: 65536) { [weak self] data, _, _, _ in
                let asks = data?.starts(with: Data("GET /callback".utf8)) == true
                MainActor.assumeIsolated { if asks { self?.asked += 1 } }
            }
        }

        func stop() {
            listener.cancel()
            connections.forEach { $0.cancel() }
        }
    }

    /// A port of this machine that was free a moment ago.
    private static func closedPort() throws -> UInt16 {
        let socket = socket(AF_INET, SOCK_STREAM, 0)
        defer { close(socket) }
        var address = sockaddr_in()
        address.sin_family = sa_family_t(AF_INET)
        address.sin_addr.s_addr = inet_addr("127.0.0.1")
        var size = socklen_t(MemoryLayout<sockaddr_in>.size)
        let bound = withUnsafeMutablePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(socket, $0, size) == 0 && getsockname(socket, $0, &size) == 0 }
        }
        try expect(bound, "no free port")
        return UInt16(bigEndian: address.sin_port)
    }

    private static func remoteWheel(root: URL) async throws {
        for mode in WheelHostMode.allCases {
            let fixture = try await WheelFixture(root: root, mode: mode)
            defer { fixture.close() }
            let page = root.appendingPathComponent("wheel-\(mode)/page.html")
            try """
            <!doctype html><meta charset="utf-8"><title>wheel-ready</title>
            <style>body{margin:0;width:20000px;height:20000px;background:linear-gradient(white,blue)}</style>
            <body>
            <script>
            let count = 0;
            window.scrollTo(0, 1000);
            document.title = 'wheel-ready-y-' + Math.round(scrollY);
            window.consumeWheel = event => {
              event.preventDefault();
              window.scrollBy(0, event.deltaY);
              document.title = 'wheel-' + (++count) + '-y-' + Math.round(scrollY);
            };
            addEventListener('wheel', window.consumeWheel, {passive:false});
            </script>
            """.write(to: page, atomically: true, encoding: .utf8)
            let object = fixture.board.create(type: .browser, props: .object(["url": .string(page.absoluteString)]),
                                              frame: Frame(x: 30, y: 30, w: 600, h: 500))
            guard let hostTile = fixture.hostCanvas.tiles[object.id]?.content as? BrowserTile else {
                throw WheelFailure(description: "host must contain a real BrowserTile")
            }
            await hostTile.markDriven()
            try await until("host page must load its native wheel handler at scroll position 1000") {
                hostTile.webView?.isLoading == false && hostTile.webView?.title == "wheel-ready-y-1000"
            }
            let (canvas, window, tile) = try await fixture.view(object.id, root: root)
            let point = tile.convert(NSPoint(x: 150, y: tile.headerHeight + 100), to: nil)
            let hit = window.contentView?.hitTest(window.contentView?.superview?.convert(point, from: nil) ?? point)
            try expect(hit === tile || hit?.isDescendant(of: tile) == true, "wheel must hit the remote page, not board chrome")
            canvas.setSelection([object.id], cause: .boardGesture)
            try expect(window.makeFirstResponder(canvas.document) && canvas.selection == [object.id],
                       "fixture must explicitly select the browser while the board owns keyboard input")
            let selection = canvas.selection
            let pose = canvas.viewport
            let responder = window.firstResponder
            try wheel(point, phase: 1, in: window)
            try await until("first native wheel must reach the real host without waiting for feedback") {
                !fixture.wheels.isEmpty && hostTile.webView?.title?.hasPrefix("wheel-1-y-") == true
            }
            try expect(hostTile.webView?.title != "wheel-1-y-1000", "usable legacy wheel must change the host page's scroll position")
            try expect(canvas.viewport == pose, "a page-consumed wheel must not pan the viewer board")
            if mode != .current {
                try expect(fixture.wheels.allSatisfy { $0.gesture == nil }, "legacy wheel batches must omit the unknown gesture field")
                try expect(mode == .absent ? fixture.advertised.last! == nil : fixture.advertised.last! == false,
                           "legacy negotiation must exercise both missing and false advertisements")
                try wheel(point, phase: 2, in: window)
                try await until("a legacy stream without feedback must keep accepting native wheel input") {
                    fixture.wheels.count >= 2 && hostTile.webView?.title?.hasPrefix("wheel-2-y-") == true
                }
                try await Task.sleep(for: .milliseconds(300))
                try expect(canvas.viewport == pose && tile.hasOpenStream,
                           "absent feedback must neither stall input nor trigger board fallback")
            } else {
                guard let first = fixture.wheels.first, let oldGesture = first.gesture else {
                    throw WheelFailure(description: "advertised host must receive a numbered page gesture")
                }
                try wheel(point, phase: 4, in: window)
                try wheel(point, phase: 1, in: window)
                try await until("a new native gesture must get a new number") {
                    fixture.wheels.last?.gesture != nil && fixture.wheels.last?.gesture != oldGesture
                }
                let current = fixture.wheels.last!
                try fixture.feedback(stream: first.stream, gesture: oldGesture)
                try await fixture.feedbackBarrier(in: tile)
                try expect(canvas.viewport == pose, "a stale gesture reply must not pan the viewer board")
                tile.setLive(false)
                tile.setLive(true)
                try await until("restarting the viewer must open a new real host stream") {
                    tile.hasOpenStream && fixture.streams.last?.id != current.stream
                }
                try wheel(point, phase: 4, in: window)
                try wheel(point, phase: 1, in: window)
                try await until("the new stream must accept a native numbered wheel") {
                    fixture.wheels.last?.stream == fixture.streams.last?.id && fixture.wheels.last?.gesture != nil
                }
                let fresh = fixture.wheels.last!
                try fixture.feedback(stream: current.stream, gesture: fresh.gesture!)
                try await fixture.feedbackBarrier(in: tile)
                try expect(canvas.viewport == pose, "a reply from the previous stream epoch must not pan the viewer board")
                try fixture.feedback(stream: fresh.stream, gesture: fresh.gesture!)
                try await until("matching current unhandled feedback must produce viewer board fallback") {
                    canvas.viewport != pose
                }
                guard let web = hostTile.webView else { throw WheelFailure(description: "native edge fixture lost its WebKit page") }
                let acknowledged = fixture.acknowledgements
                let configured = await pageMatches(web, """
                    removeEventListener('wheel', window.consumeWheel);
                    scrollTo(0, document.scrollingElement.scrollHeight);
                    document.title = 'native-edge';
                    true;
                    """)
                try expect(configured, "native edge fixture must have no wheel handler, vertical limit and horizontal room")
                try await until("viewer must acknowledge a real frame after the native page reaches its edge") {
                    let positioned = await pageMatches(web, "scrollX === 0 && scrollY > 0 && Math.abs(scrollY + document.scrollingElement.clientHeight - document.scrollingElement.scrollHeight) <= 1")
                    return positioned && fixture.acknowledgements > acknowledged && web.title == "native-edge"
                }
                try expect(tile.hasOpenStream, "real-rejection gesture must begin on an open page stream")
                let edgePose = canvas.viewport
                try wheel(point, phase: 1, in: window)
                try await until("WebKit's real rejection must cross the socket and pan the viewer board") {
                    canvas.viewport.rect.y > edgePose.rect.y
                }
                let handedOff = canvas.viewport
                try wheel(point, phase: 2, dx: -80, dy: 0, in: window)
                try await until("the same rejected gesture must retain both axes on the viewer board") {
                    canvas.viewport.rect.x > handedOff.rect.x
                }
                print("PASS remote-wheel real WebKit rejection: socket handoff and retained board axes")
            }
            try expect(fixture.errors.isEmpty, "real surface transport must have no protocol errors: \(fixture.errors)")
            try expect(canvas.selection == selection && window.firstResponder === responder && canvas.focusedTile == nil,
                       "wheel negotiation and fallback must preserve selection and keyboard ownership")
            print("PASS remote-wheel \(mode): real host page input, negotiated wire contract, and viewer board ownership")
        }
    }
}
