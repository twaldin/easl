import AppKit
import CanvasCore
import ImageIO
import UniformTypeIdentifiers
import WebKit

/// Browser tiles another Mac's viewer streams (`surface.*`, docs/design.md "Client mode"): a
/// viewer on this Mac's own socket (`SocketPeer`), or one easld relays on the board link it
/// called on (`RelayPeer`). The viewer shows this Mac's own page as images it holds in memory and
/// drives it with native input, so the page keeps this Mac's profile and logins and the viewer
/// runs no WebKit. A stream belongs to the connection that opened it (`SurfacePeer.owner`): no
/// other connection can see or drive it, and it ends once its peer closes (`sweep`). One host
/// serves both kinds, so their viewers share one capture of a page. Ending a stream never
/// releases the page; the tile's driven-page policy (`BrowserTile.markDriven`) takes it from there.
@MainActor
final class BrowserSurfaceHost: NSObject {
    static let shared = BrowserSurfaceHost()
    static let sweepInterval: TimeInterval = 1
    /// How long after a viewer's press a menu opening on this Mac counts as the page's answer to it.
    static let menuWindow: TimeInterval = 2

    private var streams: [String: SurfaceStream] = [:]
    private var surfaces: [ObjectIdentifier: BrowserSurface] = [:]
    private var sweeper: Timer?

    private override init() {
        super.init()
    }

    func handle(_ request: SurfaceRequest, from peer: some SurfacePeer) async throws -> JSONValue {
        switch request {
        case .stream(let id, let scale, let format):
            do {
                return try await open(id, scale: scale, format: format, for: peer)
            } catch let refusal as SurfaceRefusal {
                BrowserStreamDiagnostic.log(BrowserStreamDiagnostic.safeRecord(side: .host, event: .rejected, reason: refusal.reason,
                    tile: id, local: ClientIdentity.thisMac.id, route: peer.owner.diagnosticRoute,
                    operation: refusal.operation, failure: refusal.failure))
                throw refusal.failure
            }
        case .ack(let stream, let frame):
            try owned(stream, by: peer).ack(frame)
            return .object([:])
        case .progress(let stream, let frame, let offset):
            try owned(stream, by: peer).progress(frame, offset: offset)
            return .object([:])
        case .input(let stream, let events):
            return try await owned(stream, by: peer).input(events)
        case .answer(let id, let dialog, let answer):
            let stream = try owned(id, by: peer)
            try await stream.surface.answer(dialog, answer, from: stream)
            return .object([:])
        case .stop(let stream):
            close(try owned(stream, by: peer), reason: nil)
            return .object(["stopped": .bool(true)])
        }
    }

    /// Streams the tile the peer resolves now, and only if the peer still resolves that same tile
    /// once its page is driven: a remount, an assignment that moved, a closed board or a dropped
    /// link while it waited opens nothing. A viewer that can't hear frames gets no stream, which
    /// would wait at frame 0 for good.
    private func open(_ id: ObjectID, scale: Double, format: SurfaceFormat, for peer: some SurfacePeer) async throws -> JSONValue {
        let (board, tile) = try peer.tile(id)
        guard peer.hears("surface.frame", on: board) else {
            throw SurfaceRefusal(.frame_subscription_missing, ApiRouter.Failure("invalid_params", "subscribe this connection to surface.frame on board \(board) (events.subscribe) before surface.stream"))
        }
        guard PageScript.isAvailable else {
            throw SurfaceRefusal(.page_helper_unsupported, ApiRouter.Failure("unsupported", "this Mac's WebKit can't run the browser relay's page helper without acting as a user gesture"))
        }
        await tile.markDriven()
        func changed(_ reason: BrowserStreamDiagnostic.Reason) -> SurfaceRefusal {
            SurfaceRefusal(reason, ApiRouter.Failure("unavailable", "browser tile \(id) closed while its stream opened"), operation: .driven)
        }
        guard peer.isOpen else { throw changed(.peer_closed) }
        let now: (board: BoardID, tile: BrowserTile)
        do {
            now = try peer.tile(id)
        } catch {
            throw changed((error as? SurfaceRefusal)?.reason ?? .unknown_error)
        }
        guard now.tile === tile else { throw changed(.tile_remounted) }
        guard now.board == board else { throw changed(.board_changed) }
        guard tile.window != nil else { throw changed(.tile_off_window) }
        func noArea(_ reason: BrowserStreamDiagnostic.Reason) -> SurfaceRefusal {
            SurfaceRefusal(reason, ApiRouter.Failure("unavailable", "browser tile \(id) has no page area to stream"), operation: .driven)
        }
        guard let webView = tile.webView else { throw noArea(.webview_missing) }
        guard webView.bounds.width >= 1, webView.bounds.height >= 1 else { throw noArea(.page_area_unavailable) }
        let size = webView.bounds.size
        let surface = surface(for: tile)
        let stream = SurfaceStream(id: IDs.make("str"), peer: peer, board: board, surface: surface,
                                   scale: min(scale, BrowserSurface.fittedScale(for: size)), format: format)
        streams[stream.id] = stream
        surface.add(stream)
        watch()
        BrowserStreamDiagnostic.log(BrowserStreamDiagnostic.safeRecord(side: .host, event: .admitted, tile: id, stream: stream.id,
            local: ClientIdentity.thisMac.id, route: peer.owner.diagnosticRoute))
        return .object(["stream": .string(stream.id), "size": SurfaceEvent.size(size),
                        "scale": .number(stream.scale), "scrollGestures": .bool(peer.hears("surface.scrollUnhandled", on: board))])
    }

    private func surface(for tile: BrowserTile) -> BrowserSurface {
        let key = ObjectIdentifier(tile)
        if let surface = surfaces[key], surface.tile === tile { return surface }
        // A tile freed before the sweep noticed left its surface under the address a new tile has now.
        if let stale = surfaces[key] { stale.streams.forEach { close($0, reason: "tile closed") } }
        let surface = BrowserSurface(tile: tile) { [weak self] stream, reason in self?.close(stream, reason: reason) }
        surfaces[key] = surface
        return surface
    }

    /// Stream `id`, when `peer`'s connection owns it. One whose own peer closed (its board's
    /// incarnation ended) ends here as the sweep would end it.
    private func owned(_ id: String, by peer: some SurfacePeer) throws -> SurfaceStream {
        guard let stream = streams[id], stream.owner == peer.owner else {
            throw ApiRouter.Failure("not_found", "stream \(id) is not open on this connection")
        }
        guard stream.peer.isOpen else {
            close(stream, reason: nil)
            throw ApiRouter.Failure("not_found", "stream \(id) ended with its board")
        }
        return stream
    }

    /// Ends `stream`; `reason` tells a viewer still connected why this Mac ended it.
    private func close(_ stream: SurfaceStream, reason: String?) {
        guard streams.removeValue(forKey: stream.id) != nil else { return }
        BrowserStreamDiagnostic.log(BrowserStreamDiagnostic.safeRecord(side: .host, event: .closed,
            reason: reason != nil ? BrowserStreamDiagnostic.closeReason(reason) : (stream.peer.isOpen ? .requested_stop : .peer_closed),
            tile: stream.tileID, stream: stream.id, local: ClientIdentity.thisMac.id,
            route: stream.owner.diagnosticRoute, operation: .close))
        RemoteUpdateActivity.shared.end(session: stream.id)
        if let reason { stream.push("surface.notice", SurfaceEvent.notice(stream: stream.id, kind: .closed, reason: reason)) }
        let surface = stream.surface
        surface.remove(stream)
        if surface.streams.isEmpty {
            if surfaces[surface.key] === surface { surfaces[surface.key] = nil }
            surface.detach()
        }
        if streams.isEmpty { unwatch() }
    }

    /// Closed peers and closed tiles, looked for while any stream is open: a stalled viewer sends
    /// nothing that would tell.
    private func sweep() {
        for stream in Array(streams.values) {
            if !stream.peer.isOpen {
                close(stream, reason: nil)
            } else if let reason = stream.surface.ended() {
                close(stream, reason: reason)
            }
        }
    }

    private func watch() {
        if sweeper == nil {
            let timer = Timer(timeInterval: Self.sweepInterval, repeats: true) { [weak self] _ in
                MainActor.assumeIsolated { self?.sweep() }
            }
            RunLoop.main.add(timer, forMode: .common)
            sweeper = timer
            NotificationCenter.default.addObserver(self, selector: #selector(menuBegan(_:)), name: NSMenu.didBeginTrackingNotification, object: nil)
        }
    }

    private func unwatch() {
        sweeper?.invalidate()
        sweeper = nil
        NotificationCenter.default.removeObserver(self, name: NSMenu.didBeginTrackingNotification, object: nil)
    }

    /// A menu opening on this Mac just after a viewer's press is the page's (its context menu, a
    /// select in a frame the relay doesn't reach): nobody here sees it, and its tracking would
    /// hold the event queue every viewer's input waits in. It closes, and the viewers hear why.
    @objc private func menuBegan(_ notification: Notification) {
        guard let menu = notification.object as? NSMenu else { return }
        let now = ProcessInfo.processInfo.systemUptime
        let pressed = surfaces.values.compactMap { surface in surface.remoteDownAt.map { (surface: surface, at: $0) } }.max { $0.at < $1.at }
        guard let pressed, now - pressed.at < Self.menuWindow else { return }
        // This Mac's user opened it: the menu bar, or a click of theirs after the viewer's.
        if let current = NSApp.currentEvent, !SurfaceEventQueue.isSynthesized(current), current.timestamp > pressed.at,
           [.leftMouseDown, .rightMouseDown, .otherMouseDown, .keyDown].contains(current.type) { return }
        menu.cancelTracking()
        pressed.surface.remoteDownAt = nil
        pressed.surface.refuse("menu")
    }
}

/// One browser tile's streams: one capture serves them all, the page's dialogs go to the viewer
/// driving it, and viewers' input reaches the page in order.
@MainActor
final class BrowserSurface {
    /// About 30 frames a second at most.
    static let frameInterval: TimeInterval = 1.0 / 30
    /// A page with a video, which plays without WebKit saying so, is drawn less and less often
    /// while its picture stays the same, down to once a second.
    static let idleInterval: TimeInterval = 1
    /// The same for a page that keeps painting the same picture, since a real change says so too,
    /// and how often one is drawn for an animation the compositor runs.
    static let changeInterval: TimeInterval = 0.1
    /// Such an animation can go on for good (a dot that pulses), so it is drawn at this rate once
    /// no viewer has used the page for `useTime`.
    static let unusedInterval: TimeInterval = 0.5
    static let useTime: TimeInterval = 60
    /// How often WebKit is asked whether a page's first video started, which changes no layer.
    static let mediaInterval: TimeInterval = 0.25
    /// How long a page is drawn again and again after input or a scroll. WebKit scrolls without
    /// saying so, and the process that draws the page hears of it a little later.
    static let followTime: TimeInterval = 1
    /// How often a page WebKit says didn't change is drawn all the same, in case it did.
    static let recheckInterval: TimeInterval = 10
    /// Longest wait for input a viewer sent before it acknowledged the last frame to reach the page.
    static let inputSettle: TimeInterval = 0.25
    /// Longest wait for the page to present before a snapshot; past it the frame credits no new input.
    static let presentationWait: TimeInterval = 0.25
    /// Longest wait for WebKit to hand the page the mouse or key events it queued.
    static let processingWait: TimeInterval = 2
    /// Longest a copy waits for the page's selection.
    static let selectionWait: TimeInterval = 2
    /// Image pixels per frame at most: a larger page streams at a lower scale.
    static let pixelBudget = Double(SurfaceEvent.Frame.maxPixels)
    /// Encoded bytes per frame at most, well under a connection's outbox limit
    /// (`SocketServer.Connection.maxPending`) once base64 adds a third.
    static let frameBytes = 16 << 20
    nonisolated static let jpegQuality = 0.8
    private static let noRange = NSRange(location: NSNotFound, length: 0)
    /// `NSEvent.Phase` raw values → CGScrollPhase, and → CGMomentumScrollPhase.
    private static let scrollPhases: [UInt: Int64] = [1: 1, 2: 2, 4: 2, 8: 4, 16: 8, 32: 128]
    private static let momentumPhases: [UInt: Int64] = [1: 1, 2: 2, 4: 2, 8: 3, 16: 3]
    private static var reportedMissingFence = false

    let key: ObjectIdentifier
    private(set) weak var tile: BrowserTile?
    let end: (SurfaceStream, String) -> Void
    private(set) var streams: [SurfaceStream] = []
    private var dialogs: [String: (stream: SurfaceStream, dialog: PageDialog)] = [:]
    private var capturing = false
    private var lastCapture: TimeInterval = 0
    private var interval = BrowserSurface.frameInterval
    private var pacing: (timer: DispatchWorkItem, continuation: CheckedContinuation<Void, Never>)?
    /// Input or a changed page state wants a frame, whatever the page's mark says.
    private var asked = false
    /// The page as last drawn, `picture` counting them, and its mark from just before.
    private var drawn: (image: CGImage, scale: Double, at: TimeInterval)?
    private var picture = 0
    private var seen: PageMark?
    private var noticed: PageMark?
    private var layers: PageLayers?
    private var lookedAt: TimeInterval = 0
    private var ticked: TimeInterval = 0
    private var usedAt: TimeInterval = 0
    private var follows: TimeInterval = 0
    private var observer: CFRunLoopObserver?
    private var download: (name: String, state: String)?
    /// When a viewer last pressed the button or a key on the page (system uptime), until this
    /// Mac's own user does (`BrowserWebView.onUserInput`).
    var remoteDownAt: TimeInterval?

    init(tile: BrowserTile, end: @escaping (SurfaceStream, String) -> Void) {
        key = ObjectIdentifier(tile)
        self.tile = tile
        self.end = end
        tile.surface = self
        if let webView = tile.webView { prepare(webView) }
    }

    /// Image pixels per point that keep a page of `size` within `pixelBudget`.
    static func fittedScale(for size: CGSize) -> Double {
        (pixelBudget / Double(size.width * size.height)).squareRoot()
    }

    func add(_ stream: SurfaceStream) {
        streams.append(stream)
        watchPage()
    }

    /// `stream` is over: its dialogs get a dismissed dialog's answer, and the button and keys it
    /// held are released, so the page isn't left mid-drag.
    func remove(_ stream: SurfaceStream) {
        stream.closed = true
        streams.removeAll { $0 === stream }
        wake()
        for (id, pending) in dialogs where pending.stream === stream {
            dialogs[id] = nil
            pending.dialog.dismiss()
        }
        guard stream.holdsInput else { return }
        Task { _ = try? await SurfaceEventQueue.run { [weak self] in self?.release(stream) ?? false } }
    }

    /// The last stream ended: the page is the tile's own again.
    func detach() {
        observer.map(CFRunLoopObserverInvalidate)
        observer = nil
        guard let tile, tile.surface === self else { return }
        tile.surface = nil
        guard let webView = tile.webView else { return }
        webView.configuration.preferences.isElementFullscreenEnabled = true
        tile.endSurfaceDrive()
        Task { [weak tile] in
            guard tile?.surface == nil, tile?.webView === webView else { return }
            _ = await Self.setSurfaceRelay(false, in: webView)
        }
    }

    /// A new document starts without the surface relay.
    func pageReady() {
        for (id, pending) in dialogs {
            if case .file = pending.dialog {
                dialogs[id] = nil
                pending.stream.push("surface.notice", SurfaceEvent.notice(stream: pending.stream.id, kind: .dialogClosed, dialog: id))
                pending.dialog.dismiss()
            }
        }
        if let webView = tile?.webView { prepare(webView) }
    }

    /// A select's menu must not open on the drawing Mac where the viewer cannot see it.
    private func prepare(_ webView: WKWebView) {
        webView.configuration.preferences.isElementFullscreenEnabled = false
        tile?.beginSurfaceDrive()
        Task { [weak self] in
            guard let self, self.tile?.surface === self, self.tile?.webView === webView else { return }
            _ = await Self.setSurfaceRelay(true, in: webView)
        }
    }

    /// Why the streams should end, once the tile, its board or its window is gone. A relayed
    /// stream's board is easld's, which ends with its peer (`RelayPeer.isOpen`).
    func ended() -> String? {
        guard let tile else { return "tile closed" }
        guard !tile.board.isClosed else { return "board closed" }
        guard tile.board.objects[tile.objectID] != nil else { return "tile closed" }
        return tile.window == nil ? "window closed" : nil
    }

    // MARK: Frames

    /// Captures while any stream may have its next frame, one capture at a time.
    func pump() {
        wake()
        guard !capturing, streams.contains(where: { $0.next != nil }) else { return }
        capturing = true
        Task {
            await self.capture()
            self.capturing = false
            self.pump()
        }
    }

    /// New input, or a page that did not load or is there again: the next frame comes at full rate.
    func inputArrived() {
        interval = Self.frameInterval
        asked = true
        usedAt = ProcessInfo.processInfo.systemUptime
        pump()
    }

    /// Input reached the page, which a look that waits for something new reports.
    private func inputDelivered(_ seq: Int, by stream: SurfaceStream) {
        stream.markDelivered(seq)
        inputArrived()
    }

    /// What tells a page that changed from one that didn't, without drawing it: WebKit changes a
    /// layer whenever the page paints or scrolls, in its DOM, a canvas or a frame alike.
    private struct PageMark: Equatable {
        let page: ObjectIdentifier
        let layers: UInt
        let size: CGSize
        let back: Bool
        let forward: Bool
        let loading: Bool

        /// Nil when this WebKit doesn't count its layer changes: every look then draws the page.
        @MainActor init?(_ webView: WKWebView) {
            guard let layers = WebStage.layerChanges(webView) else { return nil }
            (page, self.layers, size) = (ObjectIdentifier(webView), layers, webView.bounds.size)
            (back, forward, loading) = (webView.canGoBack, webView.canGoForward, webView.isLoading)
        }
    }

    /// What WebKit changes on the page's layers without counting it: how far each is scrolled.
    /// A video changes nothing at all, since its player draws in a layer hosted from another
    /// process, playing or not. Nor does an animation the compositor runs, which WebKit adds to
    /// the layer it moves.
    private struct PageLayers {
        private(set) var offsets = 0
        private(set) var hasVideo = false
        private(set) var animates = false

        private static let hosted: AnyClass? = NSClassFromString("CALayerHost")

        @MainActor init(_ webView: WKWebView) {
            var hasher = Hasher()
            for layer in webView.layer?.sublayers ?? [] { visit(layer, &hasher) }
            offsets = hasher.finalize()
        }

        private mutating func visit(_ layer: CALayer, _ hasher: inout Hasher) {
            let position = layer.position, origin = layer.bounds.origin
            for value in [position.x, position.y, origin.x, origin.y] { hasher.combine(value) }
            if Self.hosted.map(layer.isKind(of:)) == true { hasVideo = true }
            if !animates, layer.animationKeys()?.isEmpty == false { animates = true }
            for child in layer.sublayers ?? [] { visit(child, &hasher) }
        }
    }

    /// The page's layers as they are now; one that scrolled since the last look is followed.
    private func look(at webView: WKWebView) -> PageLayers {
        let now = PageLayers(webView)
        lookedAt = ProcessInfo.processInfo.systemUptime
        if let layers, layers.offsets != now.offsets {
            interval = Self.frameInterval
            follow()
        }
        layers = now
        return now
    }

    private func follow() {
        follows = ProcessInfo.processInfo.systemUptime + Self.followTime
    }

    /// Looks at the page after every event this app handles, WebKit's commits and scrolls among
    /// them, so a capture that waits goes as soon as the page changes.
    private func watchPage() {
        guard observer == nil else { return }
        observer = CFRunLoopObserverCreateWithHandler(nil, CFRunLoopActivity.beforeTimers.rawValue, true, 0) { [weak self] _, _ in
            MainActor.assumeIsolated {
                guard let self, self.pacing != nil, let webView = self.tile?.webView, let mark = PageMark(webView) else { return }
                let followed = self.follows
                if ProcessInfo.processInfo.systemUptime >= self.lookedAt + Self.frameInterval { _ = self.look(at: webView) }
                guard mark != self.noticed || self.follows != followed else { return }
                self.noticed = mark
                self.wake()
            }
        }
        CFRunLoopAddObserver(CFRunLoopGetMain(), observer, .commonModes)
    }

    /// When the page may next be drawn for an animation the compositor runs. Never over a slow
    /// link: one frame at a time is on its way, and the answer to a click would wait for this one.
    private var nextTick: TimeInterval {
        guard streams.allSatisfy(\.isFast) else { return .infinity }
        return ticked + (ProcessInfo.processInfo.systemUptime < usedAt + Self.useTime ? Self.changeInterval : Self.unusedInterval)
    }

    /// How long until a stream that may have a frame could have something new to show.
    private func delay() -> TimeInterval {
        let now = ProcessInfo.processInfo.systemUptime
        let ready = streams.filter { $0.next != nil }
        guard !ready.isEmpty else { return 0 }
        let paced = lastCapture + interval - now
        guard !asked, let drawn, let webView = tile?.webView, let mark = PageMark(webView),
              !ready.contains(where: { $0.pending || $0.owesInput }) else { return paced }
        let soonest = lastCapture + min(interval, Self.changeInterval)
        guard mark == seen else { return soonest - now }
        let page = look(at: webView)
        let still = !page.hasVideo && now >= follows
        if still, ready.contains(where: { $0.picture != picture }) { return 0 }
        var due = still ? max(soonest, min(drawn.at + Self.recheckInterval, ready.compactMap(\.revisit).min() ?? .infinity))
            : lastCapture + interval
        if page.animates { due = min(due, max(lastCapture + interval, nextTick)) }
        // The last step of a scroll can come right after a look.
        return min(due - now, Self.idleInterval)
    }

    private func capture() async {
        var wait = delay()
        while wait > 0 {
            await pause(wait)
            wait = delay()
        }
        guard let tile, streams.contains(where: { $0.next != nil }) else { return }
        lastCapture = ProcessInfo.processInfo.systemUptime
        asked = false
        await tile.markDriven()
        var targets = streams.filter { $0.next != nil }
        for stream in targets where stream.pending { await stream.settle(within: Self.inputSettle) }
        targets.removeAll { $0.closed || $0.next == nil }
        guard let webView = tile.webView, let window = webView.window, webView.bounds.width >= 1, webView.bounds.height >= 1, !targets.isEmpty else { return idle() }
        // Copied before the presentation wait: input WebKit takes during it may miss this image.
        let fences = targets.map(\.delivered)
        let owesInput = targets.contains(where: \.owesInput), before = PageMark(webView)
        let ticks = !owesInput && lastCapture >= nextTick && look(at: webView).animates
        if ticks {
            ticked = lastCapture
            PageScript.call(BrowserScripts.tick, in: BrowserScripts.world, on: webView)
        }
        // A changed mark says that WebKit presented the change, which then doesn't wait for a tick.
        // Input needs the callback: its change may still come.
        let presented = owesInput || before == nil || (ticks && before == seen) ? await Self.presented(webView) : true
        let size = webView.bounds.size
        let fitted = Self.fittedScale(for: size)
        let started = ProcessInfo.processInfo.systemUptime
        let mark = PageMark(webView)
        let scale = min(streams.lazy.map(\.scale).max() ?? 1, fitted)
        let current = drawn.map { $0.scale >= scale && started < $0.at + Self.recheckInterval } ?? false
        var nextDelay = Self.idleInterval, paused = false
        let hasVideo = look(at: webView).hasVideo
        var draws = ticks || !presented || mark == nil || mark != seen || !current || started < follows
        if !draws, hasVideo {
            // One paused video makes WebKit say so of a page where another plays.
            let playback = await webView.requestMediaPlaybackState()
            draws = playback != .none
            paused = playback == .paused
            if !draws { nextDelay = Self.mediaInterval }
        }
        if draws {
            let configuration = WKSnapshotConfiguration()
            configuration.afterScreenUpdates = false
            configuration.snapshotWidth = NSNumber(value: Double(size.width * scale / window.backingScaleFactor))
            guard tile.webView === webView, let snapshot = try? await webView.takeSnapshot(configuration: configuration),
                  let image = await Self.pixels(of: snapshot) else { return idle() }
            drawn = (image, scale, started)
            picture += 1
            seen = mark
        }
        guard let (pixels, drawnScale, _) = drawn else { return idle() }
        let back = webView.canGoBack, forward = webView.canGoForward, loading = webView.isLoading
        // The tile says it in a view of its own, which the snapshot doesn't have.
        let failed = tile.loadFailure.map(SurfaceEvent.Failed.init)
        var images: [Variant: Data] = [:]
        var active = false
        for (stream, fence) in zip(targets, fences) {
            guard !stream.closed, let seq = stream.next else { continue }
            let targetScale = min(stream.scale, fitted)
            let raster = SurfaceEvent.Frame.fittedPixels(width: pixels.width, height: pixels.height,
                ratio: targetScale / drawnScale, format: stream.captureFormat)
            // A timeout is not evidence that WebKit presented the delivered input.
            let input = presented ? fence : stream.fence
            var frame = SurfaceEvent.Frame(stream: stream.id, seq: seq, input: input, size: size, scale: targetScale, format: stream.format,
                                           data: Data(), width: raster.width, height: raster.height, back: back, forward: forward, loading: loading)
            frame.failed = failed
            let news = stream.pageStateChanged(frame)
            guard news || stream.picture != picture || stream.revisit.map({ $0 <= started }) == true else { continue }
            stream.picture = picture
            if stream.format == .h264 {
                let accepted = stream.accepted
                do {
                    let (encoded, delay) = try await stream.encode(pixels, width: raster.width, height: raster.height,
                        forceState: news, at: ProcessInfo.processInfo.systemUptime)
                    nextDelay = min(nextDelay, delay)
                    guard let encoded else {
                        // The codec dropped it.
                        if news { stream.revisit = 0 }
                        continue
                    }
                    guard !encoded.refresh || stream.accepted == accepted else {
                        stream.revisit = 0
                        continue
                    }
                    frame.format = encoded.format
                    frame.data = encoded.data
                    frame.width = encoded.width
                    frame.height = encoded.height
                    frame.canvas = encoded.canvas
                    frame.refresh = encoded.refresh
                } catch {
                    end(stream, "surface encoding failed")
                    continue
                }
            } else {
                let variant = Variant(scale: targetScale, format: frame.format, width: frame.width, height: frame.height)
                if images[variant] == nil,
                   let data = await offPool({ Self.encode(pixels, width: variant.width, height: variant.height, format: variant.format) }) {
                    images[variant] = data
                }
                guard let data = images[variant] else { continue }
                frame.data = data
            }
            guard !stream.closed, stream.next == seq else { continue }
            let limit = frame.refresh ? SurfaceImageEncoder.refinementBytes :
                (frame.format == .h264 ? 48 * 1024 : SurfaceImageEncoder.motionBytes)
            guard frame.data.count <= (stream.format == .h264 ? limit : Self.frameBytes) else {
                end(stream, "frame too large")
                continue
            }
            if stream.send(frame) { active = true }
        }
        if draws { Metrics.shared.record("surface.capture", ms: (ProcessInfo.processInfo.systemUptime - started) * 1000) }
        // Input that came meanwhile waits for one frame at most, not for a longer pause.
        interval = active || asked ? Self.frameInterval : min(interval * 2, paused ? Self.idleInterval : nextDelay)
    }

    /// A snapshot's pixels. Reading them can convert the whole picture's colours, which has held
    /// up the main thread, so it doesn't happen there.
    private static func pixels(of snapshot: NSImage) async -> CGImage? {
        // WebKit made the image for this call alone.
        nonisolated(unsafe) let snapshot = snapshot
        return await offPool { snapshot.cgImage(forProposedRect: nil, context: nil, hints: nil) }
    }

    private func idle() {
        drawn = nil
        interval = min(interval * 2, Self.idleInterval)
    }

    private struct Variant: Hashable {
        let scale: Double
        let format: SurfaceFormat
        let width: Int
        let height: Int
    }

    private func pause(_ seconds: TimeInterval) async {
        await withCheckedContinuation { continuation in
            let timer = DispatchWorkItem { [weak self] in MainActor.assumeIsolated { self?.wake() } }
            pacing = (timer, continuation)
            DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: timer)
        }
    }

    private func wake() {
        guard let pacing else { return }
        self.pacing = nil
        pacing.timer.cancel()
        pacing.continuation.resume()
    }

    /// Whether WebKit presented the page's next frame within `presentationWait`: its own
    /// callback, never the timeout or `WebStage`'s fallback delay.
    private static func presented(_ webView: WKWebView) async -> Bool {
        guard webView.responds(to: NSSelectorFromString("_doAfterNextPresentationUpdate:")) else { return false }
        return await bounded(presentationWait) { (done: @escaping @MainActor (Bool) -> Void) in
            WebStage.afterNextPresentationUpdate(webView) { done(true) }
        } ?? false
    }

    nonisolated static func encode(_ image: CGImage, width: Int, height: Int, format: SurfaceFormat) -> Data? {
        let type: UTType
        switch format {
        case .jpeg: type = .jpeg
        case .png: type = .png
        case .h264: return nil
        }
        var source = image
        if image.width != width || image.height != height {
            guard let space = CGColorSpace(name: CGColorSpace.sRGB),
                  let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0, space: space,
                                          bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
            context.interpolationQuality = .high
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            guard let scaled = context.makeImage() else { return nil }
            source = scaled
        }
        let output = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(output, type.identifier as CFString, 1, nil) else { return nil }
        let properties: [CFString: Any] = format == .jpeg ? [kCGImageDestinationLossyCompressionQuality: jpegQuality] : [:]
        CGImageDestinationAddImage(destination, source, properties as CFDictionary)
        return CGImageDestinationFinalize(destination) ? output as Data : nil
    }

    // MARK: Input

    /// Delivers a batch in order from this app's event queue. A copy reads the page's
    /// selection where it stands in the batch; the text of the last one, nil when it couldn't be read.
    func deliver(_ events: ArraySlice<SurfaceInputEvent>, for stream: SurfaceStream) async -> String? {
        guard let tile else { return nil }
        await tile.markDriven()
        var text: String?
        var start = events.startIndex
        while start < events.endIndex {
            let last = events[start...].firstIndex(where: \.readsSelection) ?? events.endIndex - 1
            let nativeEnd = events[last].readsSelection ? last : last + 1
            let natives = events[start..<nativeEnd]
            if let lastNative = natives.last,
               await native(for: stream, mouse: natives.contains(where: \.queuedAsMouse), key: natives.contains(where: \.queuedAsKey), { surface, tile, webView in
                   for event in natives { surface.perform(event.action, by: stream, tile: tile, on: webView) }
               }) {
                inputDelivered(lastNative.seq, by: stream)
            }
            if case .command(let command) = events[last].action, command.readsSelection {
                guard !stream.closed, let webView = self.tile?.webView else { return nil }
                // Selection has its own bounded page read; unavailable input telemetry must not disable copy.
                text = await Self.selection(in: webView)
                inputDelivered(events[last].seq, by: stream)
            }
            start = last + 1
        }
        return text
    }

    /// Runs `body` from this app's event queue against the tile's page as it is then, and waits
    /// for WebKit to confirm all mouse and key events still pending on this stream. A missing
    /// callback leaves that class pending; a later key cannot credit an unconfirmed mouse.
    private func native(for stream: SurfaceStream, mouse: Bool, key: Bool,
                        _ body: @escaping @MainActor (BrowserSurface, BrowserTile, WKWebView) -> Void) async -> Bool {
        guard let expectedPage = tile?.webView, tile?.surface === self, !stream.closed else {
            end(stream, "page input unavailable")
            return false
        }
        if !hasBlockingDialog {
            let ready = await Self.setSurfaceRelay(true, in: expectedPage)
            guard ready || hasBlockingDialog else {
                end(stream, "page input unavailable")
                return false
            }
        }
        let page = try? await SurfaceEventQueue.run { [weak self] () -> WKWebView? in
            guard let self, !stream.closed, let tile = self.tile, tile.surface === self,
                  let webView = tile.webView, webView === expectedPage else { return nil }
            body(self, tile, webView)
            return webView
        }
        guard let page else {
            end(stream, "page input unavailable")
            return false
        }
        stream.mousePending = stream.mousePending || mouse
        stream.keyPending = stream.keyPending || key
        if stream.mousePending, await Self.processed("_doAfterProcessingAllPendingMouseEvents:", by: page) == true { stream.mousePending = false }
        if stream.keyPending, await Self.processed("_doAfterProcessingAllPendingKeyEvents:", by: page) == true { stream.keyPending = false }
        return !stream.closed && !stream.mousePending && !stream.keyPending
    }

    /// WebKit SPI (`WKWebViewPrivateForTesting`) that calls back once the page has every queued
    /// mouse or key event: true then, false past `processingWait`, nil without the SPI.
    private static func processed(_ name: String, by webView: WKWebView) async -> Bool? {
        let selector = NSSelectorFromString(name)
        guard webView.responds(to: selector) else {
            if !reportedMissingFence {
                reportedMissingFence = true
                NSLog("easl: this WebKit lacks %@; browser stream input fences cannot advance", name)
                Metrics.shared.gauge("surface.fence.unavailable", 1)
            }
            return nil
        }
        typealias Method = @convention(c) (AnyObject, Selector, @escaping @convention(block) () -> Void) -> Void
        let method = unsafeBitCast(webView.method(for: selector), to: Method.self)
        return await bounded(processingWait) { (done: @escaping @MainActor (Bool) -> Void) in
            method(webView, selector) { DispatchQueue.main.async { MainActor.assumeIsolated { done(true) } } }
        } ?? false
    }

    fileprivate func perform(_ action: SurfaceAction, by stream: SurfaceStream, tile: BrowserTile, on webView: WKWebView) {
        // A pointer that only moves scrolls nothing.
        if case .mouse(let mouse) = action, mouse.phase == .move {} else { follow() }
        switch action {
        case .mouse(let mouse):
            let point = Self.point(mouse.x, mouse.y, in: webView)
            let target = (mouse.phase == .up || mouse.phase == .drag)
                ? stream.mouseTarget ?? Self.responder(at: point, in: webView)
                : Self.responder(at: point, in: webView)
            switch mouse.phase {
            case .down:
                stream.heldButton = point
                stream.mouseTarget = target
                remoteDownAt = ProcessInfo.processInfo.systemUptime
            case .up:
                stream.heldButton = nil
                stream.mouseTarget = nil
            case .drag, .move:
                break
            }
            Self.mouse(mouse.phase, at: point, clicks: mouse.clicks, mods: mouse.mods, on: webView, target: target)
        case .scroll(let scroll):
            Self.scroll(scroll, on: webView, stream: stream)
        case .key(let key):
            if key.down {
                stream.heldKeys[key.code] = (key.chars, key.plain)
                remoteDownAt = ProcessInfo.processInfo.systemUptime
            } else {
                stream.heldKeys[key.code] = nil
            }
            Self.key(down: key.down, code: key.code, chars: key.chars, plain: key.plain, isRepeat: key.isRepeat, mods: key.mods, on: webView)
        case .text(let text):
            typing(on: webView) { $0.insertText(text, replacementRange: Self.noRange) }
        case .compose(let text, let start, let length):
            let count = (text as NSString).length, location = min(start, count)
            typing(on: webView) { $0.setMarkedText(text, selectedRange: NSRange(location: location, length: min(length, count - location)), replacementRange: Self.noRange) }
        case .unmark:
            typing(on: webView) { $0.unmarkText() }
        case .focus(true):
            webView.window?.makeFirstResponder(webView)
        case .focus(false):
            release(stream)
            if let window = webView.window, let responder = window.firstResponder as? NSView, responder.isDescendant(of: webView) {
                window.makeFirstResponder(nil)
            }
        case .command(let command):
            switch command {
            case .copy:
                // Read where they stand in the batch (`deliver`), never through this Mac's pasteboard.
                break
            case .paste(let text):
                typing(on: webView) { $0.insertText(text, replacementRange: Self.noRange) }
            case .selectAll:
                // The web view's own Select All; past it the responder chain is the canvas's.
                let selectAll = NSSelectorFromString("selectAll:")
                if webView.responds(to: selectAll) { _ = webView.perform(selectAll, with: nil) }
            case .back:
                tile.credit.user()
                if webView.canGoBack { tile.track(webView.goBack()) }
            case .forward:
                tile.credit.user()
                if webView.canGoForward { tile.track(webView.goForward()) }
            case .reload:
                tile.credit.user()
                tile.reload()
            case .stop:
                webView.stopLoading()
            }
        case .navigate(let url):
            tile.credit.user()
            tile.load(url.absoluteString)
        }
    }

    /// Committed and marked text as an input method hands it over, outside any key event.
    private func typing(on webView: WKWebView, _ body: (NSTextInputClient) -> Void) {
        guard let client = webView as? NSTextInputClient else { return refuse("text input") }
        body(client)
    }

    /// Lets go of the button and keys `stream` holds down.
    @discardableResult
    private func release(_ stream: SurfaceStream) -> Bool {
        defer {
            stream.heldButton = nil
            stream.mouseTarget = nil
            stream.heldKeys = [:]
        }
        guard let webView = tile?.webView else { return false }
        if let point = stream.heldButton {
            Self.mouse(.up, at: point, clicks: 1, mods: 0, on: webView, target: stream.mouseTarget ?? Self.responder(at: point, in: webView))
        }
        for (code, key) in stream.heldKeys {
            Self.key(down: false, code: code, chars: key.chars, plain: key.plain, isRepeat: false, mods: 0, on: webView)
        }
        return true
    }

    /// Web view points from the viewer's top-left ones.
    private static func point(_ x: Double, _ y: Double, in webView: WKWebView) -> NSPoint {
        NSPoint(x: x, y: webView.isFlipped ? y : webView.bounds.height - y)
    }

    /// The view WebKit itself takes the event in at `point`: the web view or one of its own
    /// subviews, never a window's hit test (a staged page's window is 1 pt and click-through).
    private static func responder(at point: NSPoint, in webView: WKWebView) -> NSView {
        guard let container = webView.superview, let hit = webView.hitTest(webView.convert(point, to: container)), hit.isDescendant(of: webView) else { return webView }
        return hit
    }

    private static func mouse(_ phase: SurfaceMouse.Phase, at point: NSPoint, clicks: Int, mods: UInt, on webView: WKWebView, target: NSView) {
        guard let window = webView.window else { return }
        let type: NSEvent.EventType = switch phase {
        case .down: .leftMouseDown
        case .up: .leftMouseUp
        case .drag: .leftMouseDragged
        case .move: .mouseMoved
        }
        guard let event = NSEvent.mouseEvent(with: type, location: webView.convert(point, to: nil), modifierFlags: NSEvent.ModifierFlags(rawValue: mods),
                                             timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                             clickCount: phase == .move ? 0 : clicks, pressure: phase == .down || phase == .drag ? 1 : 0) else { return }
        SurfaceEventQueue.adopt(event)
        switch phase {
        case .down: target.mouseDown(with: event)
        case .up: target.mouseUp(with: event)
        case .drag: target.mouseDragged(with: event)
        case .move: target.mouseMoved(with: event)
        }
    }

    private static func key(down: Bool, code: UInt16, chars: String, plain: String, isRepeat: Bool, mods: UInt, on webView: WKWebView) {
        guard let window = webView.window,
              let event = NSEvent.keyEvent(with: down ? .keyDown : .keyUp, location: .zero, modifierFlags: NSEvent.ModifierFlags(rawValue: mods),
                                           timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil,
                                           characters: chars, charactersIgnoringModifiers: plain, isARepeat: isRepeat, keyCode: code) else { return }
        SurfaceEventQueue.adopt(event)
        if down { webView.keyDown(with: event) } else { webView.keyUp(with: event) }
    }

    func pageWheelUnhandled(_ event: NSEvent, from webView: WKWebView) {
        guard tile?.webView === webView else { return }
        let first = PageWheelID(event)
        for stream in streams where !stream.closed {
            guard var destination = stream.wheelDestination,
                  destination.page === webView, destination.firstDirectional == first,
                  !destination.rejected else { continue }
            destination.rejected = true
            stream.wheelDestination = destination
            stream.push("surface.scrollUnhandled", SurfaceScrollUnhandled.data(stream: stream.id, gesture: destination.gesture))
        }
    }

    private static func scroll(_ scroll: SurfaceScroll, on webView: WKWebView, stream: SurfaceStream) {
        let local: NSPoint
        let target: NSView
        if let gesture = scroll.gesture {
            if stream.wheelDestination?.gesture != gesture {
                let point = Self.point(scroll.x, scroll.y, in: webView)
                stream.wheelDestination = SurfaceStream.WheelDestination(
                    page: webView, responder: responder(at: point, in: webView), point: point,
                    gesture: gesture)
            }
            guard let destination = stream.wheelDestination,
                  destination.page === webView, !destination.rejected else { return }
            local = destination.point
            target = destination.responder
        } else {
            local = Self.point(scroll.x, scroll.y, in: webView)
            target = responder(at: local, in: webView)
        }
        func wheel(_ delta: Double) -> Int32 { Int32(max(-100_000, min(100_000, delta)).rounded()) }
        let dx = wheel(scroll.dx), dy = wheel(scroll.dy)
        let first = scroll.gesture != nil && stream.wheelDestination?.firstDirectional == nil
            && (dx != 0 || dy != 0)
        guard webView.window != nil,
              let cg = CGEvent(scrollWheelEvent2Source: nil, units: scroll.precise ? .pixel : .line, wheelCount: 2,
                               wheel1: dy, wheel2: dx, wheel3: 0) else { return }
        cg.timestamp = CGEventTimestamp(ProcessInfo.processInfo.systemUptime * 1_000_000_000)
        cg.setIntegerValueField(.scrollWheelEventIsContinuous, value: scroll.precise ? 1 : 0)
        if let phase = scrollPhases[scroll.phase], let field = CGEventField(rawValue: 99) { cg.setIntegerValueField(field, value: phase) }
        if let phase = momentumPhases[scroll.momentum], let field = CGEventField(rawValue: 123) { cg.setIntegerValueField(field, value: phase) }
        cg.flags = CGEventFlags(rawValue: UInt64(scroll.mods))
        // The event has no window, and WebKit reads its location as its view's window's
        // coordinates: the window-local point goes where that reading gives it back unchanged.
        let inWindow = PageWheelHandoff.point(webView.convert(local, to: nil), first: first, in: webView)
        cg.location = CGPoint(x: inWindow.x, y: (NSScreen.screens.first?.frame.height ?? 0) - inWindow.y)
        guard let event = NSEvent(cgEvent: cg) else { return }
        SurfaceEventQueue.adopt(event)
        if first {
            stream.wheelDestination?.firstDirectional = PageWheelID(event)
        }
        target.scrollWheel(with: event)
    }

    /// The page's selected text, read in the helper's world (`selectedText`): never through this
    /// Mac's pasteboard, which Universal Clipboard may carry to other devices.
    private static func selection(in webView: WKWebView) async -> String? {
        let read = await bounded(selectionWait) { (done: @escaping @MainActor (String?) -> Void) in
            PageScript.call(BrowserScripts.ensure + "return window.__canvasCmux.selectedText()", in: BrowserScripts.world, on: webView) { value, error in
                done(error == nil ? value as? String : nil)
            }
        }
        return read ?? nil
    }

    private static func setSurfaceRelay(_ on: Bool, in webView: WKWebView) async -> Bool {
        await bounded(selectionWait) { (done: @escaping @MainActor (Bool) -> Void) in
            PageScript.call(BrowserScripts.ensure + "return window.__canvasCmux.setSurfaceRelay(on)", ["on": on],
                            in: BrowserScripts.world, on: webView) { _, error in
                done(error == nil)
            }
        } ?? false
    }

    // MARK: Dialogs and notices

    /// What the page asked, held until its viewer answers (`surface.answer`) or its stream ends.
    enum PageDialog {
        case alert(@MainActor @Sendable () -> Void)
        case confirm(@MainActor @Sendable (Bool) -> Void)
        case prompt(defaultText: String?, @MainActor @Sendable (String?) -> Void)
        case login(@MainActor @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void)
        /// The select the page helper relayed (`chooseSelect`), with its choice count.
        case select(token: Int, choices: Int)
        case file(token: String, multiple: Bool, webView: WKWebView)

        var kind: SurfaceEvent.DialogKind {
            switch self {
            case .alert: .alert
            case .confirm: .confirm
            case .prompt: .prompt
            case .login: .login
            case .select: .select
            case .file: .file
            }
        }

        /// The answer a dismissed dialog gives.
        @MainActor func dismiss() {
            switch self {
            case .alert(let done): done()
            case .confirm(let done): done(false)
            case .prompt(_, let done): done(nil)
            case .login(let done): done(.cancelAuthenticationChallenge, nil)
            case .select: break
            case .file(let token, _, let webView):
                Task { _ = await BrowserSurface.install(nil, token: token, in: webView) }
            }
        }
    }

    // A relayed JavaScript dialog blocks helper evaluation until its viewer answers.
    private var hasBlockingDialog: Bool {
        dialogs.values.contains {
            switch $0.dialog {
            case .alert, .confirm, .prompt: true
            default: false
            }
        }
    }

    /// Hands the dialog to the latest driving viewer. With no listener, dismiss it here rather
    /// than asking this Mac's user to answer a request from a remote page.
    func relay(_ dialog: PageDialog, origin: String, message: String? = nil, text: String? = nil, choices: [String]? = nil, selected: Int? = nil,
               multiple: Bool? = nil, accept: [String]? = nil) {
        let listening = streams.filter { !$0.closed && $0.peer.isOpen && $0.hears("surface.dialog") }
        guard let stream = listening.reversed().max(by: { $0.lastInput < $1.lastInput }) else {
            dialog.dismiss()
            refuse(dialog.kind.rawValue)
            return
        }
        let id = IDs.make("dlg")
        dialogs[id] = (stream, dialog)
        stream.push("surface.dialog", SurfaceEvent.dialog(stream: stream.id, dialog: id, kind: dialog.kind, origin: origin, message: message,
                                                          text: text, choices: choices, selected: selected, multiple: multiple, accept: accept))
    }

    func answer(_ id: String, _ answer: SurfaceAnswer, from stream: SurfaceStream) async throws {
        guard let pending = dialogs[id], pending.stream === stream else {
            throw ApiRouter.Failure("not_found", "dialog \(id) is not open on stream \(stream.id)")
        }
        try Self.check(answer, for: pending.dialog)
        RemoteUpdateActivity.shared.record(session: stream.id, kind: .browser, board: stream.board, tile: tile?.objectID)
        dialogs[id] = nil
        switch pending.dialog {
        case .alert(let done):
            done()
        case .confirm(let done):
            done(answer.accept)
        case .prompt(let defaultText, let done):
            done(answer.accept ? (answer.text ?? defaultText ?? "") : nil)
        case .login(let done):
            guard answer.accept else { return done(.cancelAuthenticationChallenge, nil) }
            done(.useCredential, URLCredential(user: answer.user ?? "", password: answer.password ?? "", persistence: .forSession))
        case .select(let token, _):
            guard answer.accept, let choice = answer.choice else { return }
            guard let webView = tile?.webView, await Self.choose(token, choice, in: webView) else {
                throw ApiRouter.Failure("invalid_params", "choice \(choice) can't be chosen: it is disabled, or the select changed or went away")
            }
        case .file(let token, _, let webView):
            guard tile?.surface === self, tile?.webView === webView, !stream.closed, stream.peer.isOpen,
                  await Self.install(answer.accept ? answer.files : nil, token: token, in: webView) else {
                throw ApiRouter.Failure("unavailable", "the page's file input changed or went away; nothing was uploaded")
            }
        }
    }

    private static func check(_ answer: SurfaceAnswer, for dialog: PageDialog) throws {
        let kind = dialog.kind
        if answer.text != nil, kind != .prompt { throw ApiRouter.Failure("invalid_params", "text answers a prompt only") }
        if answer.user != nil || answer.password != nil, kind != .login { throw ApiRouter.Failure("invalid_params", "user and password answer a login only") }
        if answer.choice != nil, kind != .select { throw ApiRouter.Failure("invalid_params", "choice answers a select only") }
        if answer.files != nil, kind != .file { throw ApiRouter.Failure("invalid_params", "files answer a file picker only") }
        if case .file(_, let multiple, _) = dialog {
            if answer.accept {
                guard let files = answer.files, !files.isEmpty, multiple || files.count == 1 else {
                    throw ApiRouter.Failure("invalid_params", "accepting this file picker takes \(multiple ? "1 to 32 files" : "one file")")
                }
            } else if answer.files != nil {
                throw ApiRouter.Failure("invalid_params", "a cancelled file picker takes no files")
            }
        }
        if case .select(_, let count) = dialog, answer.accept, (answer.choice ?? count) >= count {
            throw ApiRouter.Failure("invalid_params", "accepting this select takes a choice below \(count)")
        }
    }

    private static func choose(_ token: Int, _ index: Int, in webView: WKWebView) async -> Bool {
        await bounded(selectionWait) { (done: @escaping @MainActor (Bool) -> Void) in
            PageScript.call(BrowserScripts.ensure + "return window.__canvasCmux.chooseSelect(token, index)", ["token": token, "index": index],
                            in: BrowserScripts.world, on: webView) { value, error in
                done(error == nil && (value as? Bool) == true)
            }
        } ?? false
    }

    func uploadRequested(_ body: Any, in webView: WKWebView, origin: String) {
        guard tile?.surface === self, tile?.webView === webView,
              let message = body as? [String: Any], let token = message["token"] as? String,
              let multiple = message["multiple"] as? Bool, let accept = message["accept"] as? [String] else { return }
        relay(.file(token: token, multiple: multiple, webView: webView), origin: origin, multiple: multiple, accept: accept)
    }

    private static func install(_ files: [SurfaceFile]?, token: String, in webView: WKWebView) async -> Bool {
        let payload: [[String: Any]]? = files?.map { file in
            var fields: [String: Any] = ["name": file.name, "type": file.type, "data": file.data]
            if let modified = file.modified { fields["modified"] = modified }
            return fields
        }
        return await PageScript.value(BrowserScripts.ensure + "return window.__canvasCmux.setFiles(token, files)",
                                      ["token": token, "files": payload as Any? ?? NSNull()], in: BrowserScripts.world, on: webView) { ($0 as? Bool) == true }
    }

    /// The page helper kept a select's menu from opening here (`relaySelect`).
    func selectRequested(_ body: Any, origin: String) {
        guard let message = body as? [String: Any], let token = (message["token"] as? NSNumber)?.intValue,
              let choices = message["choices"] as? [String], !choices.isEmpty else { return }
        let selected = (message["selected"] as? NSNumber)?.intValue
        relay(.select(token: token, choices: choices.count), origin: origin, choices: choices, selected: selected.flatMap { (0..<choices.count).contains($0) ? $0 : nil })
    }

    /// Drawing-Mac permissions and native surfaces the viewer cannot grant.
    func refuse(_ reason: String) {
        NSLog("easl: browser %@ refused %@ while streamed", tile?.objectID ?? "?", reason)
        notify(.refused, reason: reason)
    }

    /// The page's download as it starts, finishes or fails; the file stays on this Mac.
    func downloadChanged(_ status: BrowserDownloads.Status) {
        var state = "running", reason = "saved on the host Mac"
        switch status.state {
        case .running: break
        case .finished: state = "finished"
        case .failed(let why): (state, reason) = ("failed", why)
        }
        guard download?.name != status.name || download?.state != state else { return }
        download = (status.name, state)
        notify(.download, reason: reason, name: status.name, state: state)
    }

    private func notify(_ kind: SurfaceEvent.NoticeKind, reason: String? = nil, name: String? = nil, state: String? = nil) {
        for stream in streams {
            stream.push("surface.notice", SurfaceEvent.notice(stream: stream.id, kind: kind, reason: reason, name: name, state: state))
        }
    }

    /// `start`'s answer, or nil once `limit` passes first.
    static func bounded<T: Sendable>(_ limit: TimeInterval, _ start: (@escaping @MainActor (T) -> Void) -> Void) async -> T? {
        let once = Once()
        return await withCheckedContinuation { (continuation: CheckedContinuation<T?, Never>) in
            let finish: @MainActor (T?) -> Void = { value in
                guard !once.done else { return }
                once.done = true
                continuation.resume(returning: value)
            }
            start { finish($0) }
            DispatchQueue.main.asyncAfter(deadline: .now() + limit) { MainActor.assumeIsolated { finish(nil) } }
        }
    }
}

@MainActor
private final class Once {
    var done = false
}

/// Streamed input's place in this app's own event queue. A batch waits behind the events already
/// queued (a real click, a key) and runs when AppKit dispatches its marker
/// (`CanvasApplication.sendEvent`), never through a window's hit test or the system's event
/// stream. The events it synthesizes are remembered weakly: WebKit hands a key its page didn't
/// handle back to the app, and that key must reach nothing on this Mac.
@MainActor
enum SurfaceEventQueue {
    private static let subtype: Int16 = 0x5346
    private static let marker = 0x5355_5246
    private static var pending: [Int: () -> Void] = [:]
    private static var next = 0
    private static let synthesized = NSHashTable<NSEvent>(options: [.weakMemory, .objectPointerPersonality])

    /// Runs `body` once the app's event queue reaches the point this call put it at.
    static func run<T: Sendable>(_ body: @escaping @MainActor () -> T) async throws -> T {
        try await withCheckedThrowingContinuation { continuation in
            next &+= 1
            let ticket = next
            guard let event = NSEvent.otherEvent(with: .applicationDefined, location: .zero, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                                                 windowNumber: 0, context: nil, subtype: subtype, data1: marker, data2: ticket) else {
                continuation.resume(throwing: ApiRouter.Failure("unavailable", "cannot queue native browser input"))
                return
            }
            pending[ticket] = { continuation.resume(returning: body()) }
            NSApp.postEvent(event, atStart: false)
        }
    }

    /// Whether `event` is the queue's: its marker (what waits runs now) or an event it
    /// synthesized, which WebKit hands back when the page didn't handle it.
    static func consumes(_ event: NSEvent) -> Bool {
        if event.type == .applicationDefined, event.subtype.rawValue == subtype, event.data1 == marker {
            pending.removeValue(forKey: event.data2)?()
            return true
        }
        return synthesized.contains(event)
    }

    static func adopt(_ event: NSEvent) {
        synthesized.add(event)
    }

    static func isSynthesized(_ event: NSEvent) -> Bool {
        synthesized.contains(event)
    }
}
