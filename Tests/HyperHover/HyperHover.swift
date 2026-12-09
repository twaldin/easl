import AppKit
import CanvasCore

@testable import CanvasApp

/// Hyper from an event-tap remapper (Superkey, Hyperkey): flagsChanged carries ⌃⌥⇧⌘, but mouse
/// moves carry no modifiers. The hover outline must follow the pointer until Hyper is released,
/// and a key-down or click without Hyper proves a release the app missed. `chords`: ⌃⌥⌘ and
/// ⌃⌥⇧⌘ both outline and Hyper-click, and no chord without all of ⌃⌥⌘ does either.
@main
@MainActor
private enum HyperHover {
    private struct Failure: Error { let message: String }

    private static func require(_ condition: @autoclosure () -> Bool, _ message: String) throws {
        guard condition() else {
            FileHandle.standardError.write(Data("FAIL \(message)\n".utf8))
            throw Failure(message: message)
        }
    }

    /// Marks the test's own flagsChanged (key code) and mouse events (event number).
    private static let tag = 0x4859

    private static func isOurs(_ event: NSEvent) -> Bool {
        switch event.type {
        case .flagsChanged: event.keyCode == UInt16(tag)
        case .mouseMoved: event.eventNumber == tag
        default: false
        }
    }

    /// Dispatches the app's queued events until it is idle, dropping pointer moves and modifier
    /// changes the test didn't post: on a CI runner the real pointer and modifiers (a move under
    /// the window, the modifier sync when the app activates) would move or clear the outline under test.
    private static func pump() {
        while let queued = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 0.02),
                                           inMode: .default, dequeue: true) {
            if (queued.type == .flagsChanged || queued.type == .mouseMoved) && !isOurs(queued) { continue }
            NSApp.sendEvent(queued)
        }
    }

    /// Queues every event before pumping, so a mouse-down's tracking loop finds its mouse-up.
    private static func post(_ events: NSEvent...) {
        for event in events { NSApp.postEvent(event, atStart: false) }
        pump()
    }

    /// Pumps until `condition` holds or `seconds` pass. A Hyper-click on a tile stages its mention
    /// from a task, which runs only while the scenario awaits.
    private static func eventually(within seconds: TimeInterval = 2, _ condition: () -> Bool) async -> Bool {
        let deadline = Date(timeIntervalSinceNow: seconds)
        while !condition() {
            guard Date() < deadline else { return false }
            pump()
            try? await Task.sleep(for: .milliseconds(20))
        }
        return true
    }

    /// AppKit's run loop runs the scenario so it can await after pumping events. Under an async
    /// main, the first await after a pump returned the concurrency drain loop's `CFRunLoopRun`,
    /// which exits the process with status 0 mid-scenario.
    static func main() {
        let app = NSApplication.shared
        Task { @MainActor in
            do {
                try await run()
                exit(0)
            } catch {
                if !(error is Failure) { FileHandle.standardError.write(Data("FAIL \(error)\n".utf8)) }
                exit(1)
            }
        }
        app.run()
    }

    private static func run() async throws {
        let app = NSApplication.shared
        _ = app.setActivationPolicy(.accessory)
        app.finishLaunching()
        guard let home = ProcessInfo.processInfo.environment["EASL_HOME"],
              let scenario = CommandLine.arguments.dropFirst().first else {
            fatalError("run.py must provide an isolated home and scenario")
        }
        let root = URL(fileURLWithPath: home).appendingPathComponent(scenario)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        let board = Board(id: "hyper-hover-\(scenario)", root: root)
        let object = board.create(type: .terminal, props: .object([:]), frame: Frame(x: -420, y: 65, w: 500, h: 250))
        let other = board.create(type: .terminal, props: .object([:]), frame: Frame(x: 150, y: 65, w: 220, h: 250))
        let canvas = CanvasView(board: board, viewport: nil)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 650),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        canvas.frame = window.contentView!.bounds
        window.contentView!.addSubview(canvas)
        board.onEvent = { event in canvas.apply(event) }
        defer {
            board.onEvent = nil
            canvas.discard()
            window.close()
        }
        window.makeKeyAndOrderFront(nil)
        try await Task.sleep(for: .milliseconds(200))
        canvas.contentView.scroll(to: NSPoint(x: CanvasDocumentView.origin.x - 504.5,
                                              y: CanvasDocumentView.origin.y - 76))
        canvas.reflectScrolledClipView(canvas.contentView)
        window.displayIfNeeded()
        pump()
        // The app delegate owns its monitor; its event handler only holds it weakly.
        let monitor = HyperMonitor { $0 === window ? canvas : nil }
        monitor.install()
        defer { withExtendedLifetime(monitor) {} }

        let tile = canvas.tiles[object.id]!, otherTile = canvas.tiles[other.id]!
        func point(_ x: CGFloat, _ y: CGFloat, on tile: TileFrameView = tile) -> NSPoint {
            tile.content.convert(NSPoint(x: x, y: y), to: nil)
        }
        try require(canvas.tile(atWindowPoint: point(50, 80))?.0 === tile, "Setup: the Hyper point must land on the tile")
        try require(canvas.tile(atWindowPoint: point(50, 80, on: otherTile))?.0 === otherTile, "Setup: the second point must land on the second tile")
        func event(_ type: NSEvent.EventType, at location: NSPoint, flags: NSEvent.ModifierFlags = []) -> NSEvent {
            NSEvent.mouseEvent(with: type, location: location, modifierFlags: flags,
                               timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                               context: nil, eventNumber: tag, clickCount: type == .mouseMoved ? 0 : 1,
                               pressure: type == .leftMouseDown ? 1 : 0)!
        }
        func flags(_ flags: NSEvent.ModifierFlags, at location: NSPoint) {
            DevInput.pointer = location
            post(NSEvent.keyEvent(with: .flagsChanged, location: location, modifierFlags: flags,
                                  timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                  context: nil, characters: "", charactersIgnoringModifiers: "", isARepeat: false,
                                  keyCode: UInt16(tag))!)
        }
        func move(to location: NSPoint) { post(event(.mouseMoved, at: location)) }

        flags([.control, .option, .shift, .command], at: point(50, 80))
        let first = canvas.overlay.outline
        try require(first != nil, "Holding Hyper over a tile must outline it")
        move(to: point(50, 80, on: otherTile))
        try require(canvas.overlay.outline != nil && canvas.overlay.outline != first,
                    "A mouse move without Hyper flags must move the outline to the tile under the pointer while Hyper is held")
        switch scenario {
        case "release":
            flags([], at: point(50, 80, on: otherTile))
            try require(canvas.overlay.outline == nil, "Releasing Hyper must clear the outline")
            move(to: point(60, 90))
            try require(canvas.overlay.outline == nil, "A move after Hyper's release must not outline")
        case "resign":
            NotificationCenter.default.post(name: NSApplication.didResignActiveNotification, object: app)
            try require(canvas.overlay.outline == nil, "The app resigning active must clear the Hyper outline")
            move(to: point(60, 90))
            try require(canvas.overlay.outline == nil, "A move after the app resigns active must not keep a stale Hyper outline")
            // A Hyper-drag on empty canvas outlives releasing Hyper, but not the app resigning.
            let hyper: NSEvent.ModifierFlags = [.control, .option, .command]
            let gap = canvas.document.convert(NSPoint(x: (tile.frame.maxX + otherTile.frame.minX) / 2, y: tile.frame.midY), to: nil)
            try require(canvas.tile(atWindowPoint: gap) == nil && canvas.shape(atWindowPoint: gap) == nil && canvas.group(atWindowPoint: gap) == nil,
                        "Setup: the Hyper-drag must start on empty canvas")
            let dragged = NSPoint(x: gap.x, y: gap.y - 40), resumed = NSPoint(x: gap.x, y: gap.y - 60)
            post(event(.leftMouseDown, at: gap, flags: hyper), event(.leftMouseDragged, at: dragged, flags: hyper))
            try require(canvas.overlay.outline != nil, "A Hyper-drag on empty canvas must draw its marquee")
            flags([], at: dragged)
            try require(canvas.overlay.outline != nil, "Releasing Hyper mid-drag must keep the marquee")
            NotificationCenter.default.post(name: NSApplication.didResignActiveNotification, object: app)
            try require(canvas.overlay.outline == nil, "The app resigning active must clear a Hyper-drag's marquee")
            post(event(.leftMouseDragged, at: resumed), event(.leftMouseUp, at: resumed))
            try require(canvas.overlay.outline == nil, "The rest of a Hyper-drag the app resigned during must not draw a marquee")
        case "key":
            // F13: a key without Hyper that neither the canvas nor a terminal acts on.
            post(NSEvent.keyEvent(with: .keyDown, location: point(50, 80, on: otherTile), modifierFlags: [],
                                  timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                  context: nil, characters: "\u{F710}", charactersIgnoringModifiers: "\u{F710}",
                                  isARepeat: false, keyCode: 105)!)
            try require(canvas.overlay.outline == nil, "A key without Hyper must clear an outline whose release was missed")
            move(to: point(60, 90))
            try require(canvas.overlay.outline == nil, "A move after a key without Hyper must not outline")
        case "click":
            let location = point(50, 80, on: otherTile)
            post(event(.leftMouseDown, at: location), event(.leftMouseUp, at: location))
            try require(canvas.overlay.outline == nil, "A click without Hyper must clear an outline whose release was missed")
            move(to: point(60, 90))
            try require(canvas.overlay.outline == nil, "A move after a click without Hyper must not outline")
        case "chords":
            flags([], at: point(50, 80))
            try require(canvas.overlay.outline == nil, "Releasing Hyper must clear the outline")
            let others: [(name: String, flags: NSEvent.ModifierFlags)] = [
                ("⌘", [.command]), ("⌥⌘", [.option, .command]), ("⌃⌘", [.control, .command]), ("⌃⌥", [.control, .option]),
                ("⌥⇧⌘", [.option, .shift, .command]), ("⌃⇧⌘", [.control, .shift, .command]), ("⌃⌥⇧", [.control, .option, .shift]),
            ]
            for chord in others {
                try require(!HyperMonitor.isHyper(chord.flags), "\(chord.name) must not be Hyper")
                flags(chord.flags, at: point(50, 80))
                try require(canvas.overlay.outline == nil, "Holding \(chord.name) over a tile must not outline it")
            }
            flags([], at: point(50, 80))
            // Counted, not read off the tray at the end: two wrongly accepted clicks on one tile would stage and unstage it.
            var trayChanges = 0
            board.onEvent = { event in
                if case .trayChanged = event { trayChanges += 1 }
                canvas.apply(event)
            }
            // A ⌃-click opens a context menu, whose tracking loop would never end here.
            for chord in others where !chord.flags.contains(.control) {
                post(event(.leftMouseDown, at: point(50, 80), flags: chord.flags), event(.leftMouseUp, at: point(50, 80), flags: chord.flags))
                let changed = await eventually(within: 0.5) { trayChanges > 0 }
                try require(!changed, "A \(chord.name)-click must not stage a mention")
            }
            let hypers: [(name: String, flags: NSEvent.ModifierFlags, tile: TileFrameView)] = [
                ("⌃⌥⌘", [.control, .option, .command], tile), ("⌃⌥⇧⌘", [.control, .option, .shift, .command], otherTile),
            ]
            for chord in hypers {
                let location = point(50, 80, on: chord.tile)
                try require(HyperMonitor.isHyper(chord.flags), "\(chord.name) must be Hyper")
                flags(chord.flags, at: location)
                try require(canvas.overlay.outline != nil, "Holding \(chord.name) over a tile must outline it")
                post(event(.leftMouseDown, at: location, flags: chord.flags), event(.leftMouseUp, at: location, flags: chord.flags))
                let staged = await eventually { board.tray.contains { $0.target.objectIDs == [chord.tile.objectID] } }
                try require(staged, "A \(chord.name)-click must stage a mention of the tile under it")
                flags([], at: location)
            }
            print("PASS chords: ⌃⌥⌘ and ⌃⌥⇧⌘ outline and stage; ⌘, ⌥⌘, ⌃⌘, ⌃⌥, ⌥⇧⌘, ⌃⇧⌘ and ⌃⌥⇧ do not")
            return
        default:
            fatalError("unknown scenario \(scenario)")
        }
        print("PASS \(scenario): outline kept across unflagged moves, cleared after \(scenario)")
    }
}
