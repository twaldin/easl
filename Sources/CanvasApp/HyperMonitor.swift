import AppKit
import CanvasCore

/// App-wide Hyper (⌃⌥⌘, with or without ⇧: Caps Lock via Karabiner, Superkey, or Hyperkey) handling,
/// installed ahead of every tile so native ⌘-click keeps working inside terminals, browsers, and code:
///  - Hyper-click stages a mention of whatever is under the cursor (element-level where the tile
///    supports it); on a group's title or empty interior, the whole group
///  - Hyper-drag on empty canvas (or a group's empty interior) stages the enclosed tiles as one group mention
///  - holding Hyper outlines what would be mentioned
@MainActor
final class HyperMonitor {
    /// The modifiers every Hyper chord holds. ⇧ is optional: remappers send ⌃⌥⌘ or ⌃⌥⇧⌘.
    static let hyper: NSEvent.ModifierFlags = [.control, .option, .command]

    private var monitor: Any?
    private let canvasFor: (NSWindow?) -> CanvasView?
    /// A Hyper press away from tiles and drawings: a click on the group under it, or a marquee.
    private var press: (canvas: CanvasView, press: GroupMention.Press)?
    /// A press the app resigning active cancelled: the rest of its drag and its release are
    /// consumed, so they never reach a view that didn't see the press.
    private var discardingPress = false
    /// Where Hyper is being held, so an async hover answer from a tile can redraw the outline.
    private var hoverContext: (canvas: CanvasView, point: NSPoint)?
    /// Hyper as the last flagsChanged left it. Remappers that synthesize Hyper from an event tap
    /// (Superkey, Hyperkey) stamp it on key events and clicks but not on mouse moves, so a move
    /// can't clear the outline by its own flags. The release can be missed: a nested tracking loop
    /// (a menu, a control, a window drag) swallows its flagsChanged, and an inactive app never
    /// gets it. So a key-down or click without Hyper, which those remappers would have stamped,
    /// clears it, as does the app resigning active.
    private var hyperHeld = false

    init(canvasFor: @escaping (NSWindow?) -> CanvasView?) {
        self.canvasFor = canvasFor
    }

    func install() {
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseDragged, .leftMouseUp, .flagsChanged, .mouseMoved, .keyDown]) { [weak self] event in
            // Not `self?.handle(event) ?? event`: a nil from handle (consumed) would flatten
            // into the fallback and the Hyper-click would reach the view beneath anyway.
            guard let self else { return event }
            return self.handle(event)
        }
        NotificationCenter.default.addObserver(forName: .tileMentionHoverChanged, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, let context = self.hoverContext else { return }
                self.hover(context.canvas, at: context.point, active: true)
            }
        }
        NotificationCenter.default.addObserver(forName: NSApplication.didResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.resign() }
        }
    }

    static func isHyper(_ flags: NSEvent.ModifierFlags) -> Bool {
        flags.intersection(.deviceIndependentFlagsMask).isSuperset(of: hyper)
    }

    /// Hyper on the keyboard (Paste Mentions defaults to ⌃⌥⇧⌘V) is all four modifiers: ⇧ is
    /// optional only for pointer gestures, so a ⌃⌥⌘ key stays an ordinary shortcut.
    static func isFourKeyHyper(_ flags: NSEvent.ModifierFlags) -> Bool {
        isHyper(flags) && flags.contains(.shift)
    }

    private func handle(_ event: NSEvent) -> NSEvent? {
        let hyper = Self.isHyper(event.modifierFlags)
        if event.type == .flagsChanged { hyperHeld = hyper }
        if !hyper, event.type == .keyDown || event.type == .leftMouseDown { releaseHyper() }
        if event.type == .leftMouseDown { discardingPress = false }
        guard let canvas = canvasFor(event.window) else { return event }
        switch event.type {
        case .flagsChanged:
            updateHover(canvas, event: event, active: hyper)
            return event
        case .mouseMoved:
            updateHover(canvas, event: event, active: hyper || hyperHeld)
            return event
        case .leftMouseDown where hyper:
            if let shape = canvas.shape(atWindowPoint: event.locationInWindow) {
                Self.keepingFocus(in: event.window) {
                    canvas.toggleMention(MentionContext.drawingTarget(shape, selection: canvas.selection, on: canvas.board))
                }
            } else if let (tile, point) = canvas.tile(atWindowPoint: event.locationInWindow) {
                let content = tile.content
                let fallback = MentionTarget.object(tile.objectID)
                let window = event.window
                Task { @MainActor in
                    let target = await content.resolveMention(at: point) ?? fallback
                    Self.keepingFocus(in: window) { canvas.toggleMention(target) }
                }
            } else {
                let start = canvas.document.convert(event.locationInWindow, from: nil)
                press = (canvas, GroupMention.Press(start: start, window: event.locationInWindow, group: canvas.group(atWindowPoint: event.locationInWindow)?.objectID))
            }
            return nil
        case .leftMouseDragged where press != nil:
            guard var current = press else { return nil }
            current.press.move(window: event.locationInWindow)
            press = current
            if current.press.dragging {
                let point = canvas.document.convert(event.locationInWindow, from: nil)
                canvas.overlay.outline = canvas.overlay.convert(Self.rect(current.press.start, point), from: canvas.document)
            }
            return nil
        case .leftMouseUp where press != nil:
            if var current = press {
                let point = canvas.document.convert(event.locationInWindow, from: nil)
                let outcome = current.press.release(at: point, window: event.locationInWindow)
                Self.keepingFocus(in: event.window) {
                    switch outcome {
                    case .group(let id):
                        if let target = GroupMention.target(id, on: canvas.board) { canvas.toggleMention(target) }
                    case .marquee(let rect):
                        let ids = canvas.objects(inDocRect: rect)
                        if ids.count == 1 { _ = try? canvas.board.stage(.object(ids[0])) }
                        if ids.count > 1 { _ = try? canvas.board.stage(.group(objects: ids, name: nil)) }
                    case .nothing:
                        break
                    }
                }
            }
            press = nil
            canvas.overlay.outline = nil
            return nil
        case .leftMouseDragged where discardingPress:
            return nil
        case .leftMouseUp where discardingPress:
            discardingPress = false
            return nil
        default:
            return event
        }
    }

    /// Hyper is no longer held, though no flagsChanged said so: clear the outline now.
    private func releaseHyper() {
        hyperHeld = false
        // hover(active: false) leaves a Hyper press in progress, and its marquee, alone.
        if let context = hoverContext { hover(context.canvas, at: context.point, active: false) }
    }

    /// The app resigned active, so neither Hyper's release nor a press's mouse-up may arrive: drop
    /// the press and its marquee now. Releasing Hyper alone leaves a press to finish.
    private func resign() {
        if let current = press {
            press = nil
            discardingPress = true
            current.canvas.overlay.outline = nil
        }
        releaseHyper()
    }

    private func updateHover(_ canvas: CanvasView, event: NSEvent, active: Bool) {
        guard let window = event.window else { return }
        let point = event.type == .mouseMoved ? event.locationInWindow : DevInput.pointer ?? window.mouseLocationOutsideOfEventStream
        hover(canvas, at: point, active: active)
    }

    private func hover(_ canvas: CanvasView, at point: NSPoint, active: Bool) {
        guard active, press == nil else {
            hoverContext = nil
            if press == nil { canvas.showOutline(nil, in: nil) }
            return
        }
        hoverContext = (canvas, point)
        if let shape = canvas.shape(atWindowPoint: point) {
            // Everything the click would mention: the selection or drawing group it belongs to.
            let ids = MentionContext.drawingTarget(shape, selection: canvas.selection, on: canvas.board).objectIDs
            let rects = ids.compactMap { canvas.shapeOutline?($0) ?? canvas.docFrame($0) }
            return canvas.showOutline(docRect: rects.dropFirst().reduce(rects.first) { $0?.union($1) })
        }
        guard let (tile, local) = canvas.tile(atWindowPoint: point) else {
            // A group's title or empty interior: the click mentions the whole group.
            return canvas.showOutline(docRect: canvas.group(atWindowPoint: point)?.region)
        }
        let target = tile.content.mentionTarget(at: local) ?? .object(tile.objectID)
        canvas.showOutline(tile.content.outline(for: target) ?? tile.content.bounds, in: tile)
    }

    /// Staging a mention never moves keyboard focus: whatever has it as the mention stages (a
    /// terminal, the canvas, a page, or the composer clicked while a tile resolved the mention)
    /// keeps it, so a key meant for the canvas (Esc) never reaches an agent the user didn't click into.
    private static func keepingFocus(in window: NSWindow?, _ stage: () -> Void) {
        let responder = window?.firstResponder
        stage()
        guard let window, let responder, window.firstResponder !== responder else { return }
        if let view = responder as? NSView, view.window !== window { return }
        window.makeFirstResponder(responder)
    }

    static func rect(_ a: NSPoint, _ b: NSPoint) -> NSRect {
        NSRect(x: min(a.x, b.x), y: min(a.y, b.y), width: abs(a.x - b.x), height: abs(a.y - b.y))
    }
}
