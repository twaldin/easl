import AppKit
import CanvasCore

@testable import CanvasApp

/// Hyper from an event-tap remapper (Superkey, Hyperkey): flagsChanged carries ⌃⌥⇧⌘, but mouse
/// moves carry no modifiers. The hover outline must follow the pointer until Hyper is released.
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

    /// Dispatches the app's queued events until it is idle, dropping pointer moves and modifier
    /// changes the test didn't synthesize: on a CI runner the real pointer and modifiers (a move
    /// under the window, the modifier sync when the app activates) would move or clear the
    /// outline under test. A dequeued event's timestamp can differ from the posted one by rounding.
    private static func pump(_ synthesized: NSEvent? = nil) {
        while let queued = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 0.02),
                                           inMode: .default, dequeue: true) {
            let input = queued.type == .flagsChanged || queued.type == .mouseMoved
            let ours = synthesized.map { queued.type == $0.type && abs(queued.timestamp - $0.timestamp) < 0.001 } ?? false
            if input && !ours { continue }
            NSApp.sendEvent(queued)
        }
    }

    private static func post(_ event: NSEvent) {
        NSApp.postEvent(event, atStart: false)
        pump(event)
    }

    static func main() async throws {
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

        let tile = canvas.tiles[object.id]!
        func point(_ x: CGFloat, _ y: CGFloat) -> NSPoint { tile.content.convert(NSPoint(x: x, y: y), to: nil) }
        try require(canvas.tile(atWindowPoint: point(50, 80))?.0 === tile, "Setup: the Hyper point must land on the tile")
        func flags(_ flags: NSEvent.ModifierFlags, at location: NSPoint) {
            DevInput.pointer = location
            post(NSEvent.keyEvent(with: .flagsChanged, location: location, modifierFlags: flags,
                                  timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                  context: nil, characters: "", charactersIgnoringModifiers: "", isARepeat: false, keyCode: 0)!)
        }
        func move(to location: NSPoint) {
            post(NSEvent.mouseEvent(with: .mouseMoved, location: location, modifierFlags: [],
                                    timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                    context: nil, eventNumber: 0, clickCount: 0, pressure: 0)!)
        }

        flags(HyperMonitor.hyper, at: point(50, 80))
        try require(canvas.overlay.outline != nil, "Holding Hyper over a tile must outline it")
        move(to: point(120, 140))
        try require(canvas.overlay.outline != nil, "A mouse move without Hyper flags must keep the outline while Hyper is held")
        switch scenario {
        case "release":
            flags([], at: point(120, 140))
            try require(canvas.overlay.outline == nil, "Releasing Hyper must clear the outline")
            move(to: point(60, 90))
            try require(canvas.overlay.outline == nil, "A move after Hyper's release must not outline")
        case "resign":
            NotificationCenter.default.post(name: NSApplication.didResignActiveNotification, object: app)
            move(to: point(60, 90))
            try require(canvas.overlay.outline == nil, "A move after the app resigns active must not keep a stale Hyper outline")
        default:
            fatalError("unknown scenario \(scenario)")
        }
        print("PASS \(scenario): outline kept across unflagged moves, cleared after \(scenario)")
    }
}
