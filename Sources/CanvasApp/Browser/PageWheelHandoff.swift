import AppKit
import WebKit

/// WebKit copies wheel events before reporting them as unhandled.
struct PageWheelID: Equatable {
    private let timestamp: TimeInterval
    private let phase: NSEvent.Phase
    private let momentumPhase: NSEvent.Phase

    init(_ event: NSEvent) {
        timestamp = event.timestamp
        phase = event.phase
        momentumPhase = event.momentumPhase
    }
}

@MainActor
enum PageWheelHandoff {
    private static let wheelIntegers: [CGEventField] = [
        .scrollWheelEventDeltaAxis1, .scrollWheelEventDeltaAxis2, .scrollWheelEventDeltaAxis3,
        .scrollWheelEventPointDeltaAxis1, .scrollWheelEventPointDeltaAxis2, .scrollWheelEventPointDeltaAxis3,
        .scrollWheelEventIsContinuous,
    ] + [99, 100, 123, 173].compactMap(CGEventField.init(rawValue:)) // scroll phase, count, momentum phase and option phase
    private static let wheelFractions: [CGEventField] = [
        .scrollWheelEventFixedPtDeltaAxis1, .scrollWheelEventFixedPtDeltaAxis2, .scrollWheelEventFixedPtDeltaAxis3,
    ] + [175, 176, 177, 178].compactMap(CGEventField.init(rawValue:)) // accelerated and raw deltas

    static func pinned(_ event: NSEvent, at point: NSPoint) -> NSEvent? {
        // A WindowServer CGEvent copy retains window metadata that overrides a new location.
        // WebKit can read a fresh, windowless wheel at the pinned point instead.
        guard let original = event.cgEvent,
              let wheel = CGEvent(scrollWheelEvent2Source: nil, units: event.hasPreciseScrollingDeltas ? .pixel : .line,
                                  wheelCount: 3, wheel1: 0, wheel2: 0, wheel3: 0) else { return nil }
        for field in wheelIntegers {
            wheel.setIntegerValueField(field, value: original.getIntegerValueField(field))
        }
        for field in wheelFractions {
            wheel.setDoubleValueField(field, value: original.getDoubleValueField(field))
        }
        wheel.timestamp = original.timestamp
        wheel.flags = original.flags
        wheel.location = CGPoint(x: point.x, y: (NSScreen.screens.first?.frame.height ?? 0) - point.y)
        return NSEvent(cgEvent: wheel)
    }

    // WebKit reports the last native event in a coalesced group. Keep the first
    // directional event separate so only its own unhandled result can hand off.
    static func point(_ point: NSPoint, first: Bool, in webView: WKWebView) -> NSPoint {
        guard first else { return point }
        var local = webView.convert(point, from: nil)
        local.x += local.x <= webView.bounds.midX ? 1 : -1
        return webView.convert(local, to: nil)
    }

    static func configure(_ webView: WKWebView) -> Bool {
        let getter = NSSelectorFromString("_rubberBandingEnabled")
        let setter = NSSelectorFromString("_setRubberBandingEnabled:")
        let callback = NSSelectorFromString("_webView:didNotHandleWheelEvent:")
        guard webView.responds(to: getter), webView.responds(to: setter),
              webView.uiDelegate?.responds(to: callback) == true else { return false }
        typealias SetEdges = @convention(c) (AnyObject, Selector, UInt) -> Void
        let setEdges = unsafeBitCast(webView.method(for: setter), to: SetEdges.self)
        setEdges(webView, setter, UInt(0))
        typealias GetEdges = @convention(c) (AnyObject, Selector) -> UInt
        let getEdges = unsafeBitCast(webView.method(for: getter), to: GetEdges.self)
        return getEdges(webView, getter) == 0
    }
}
