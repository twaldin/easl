import Foundation
import Testing
@testable import CanvasCore

struct SurfaceProtocolTests {
    @Test func wheelGestureIdentityIsOptionalAndStrict() throws {
        let base: [String: JSONValue] = ["kind": "scroll", "seq": 1, "x": 2, "y": 3, "dx": 0, "dy": -4,
                                              "phase": 4, "momentum": 0]
        for gesture in [nil, .number(7)] as [JSONValue?] {
            var event = base
            event["gesture"] = gesture
            let request = try SurfaceRequest(method: "surface.input", params: .object([
                "stream": "str_page", "events": .array([.object(event)]),
            ]))
            guard let request, case .input(_, let events) = request, case .scroll(let scroll) = events[0].action else {
                Issue.record("Expected native scroll input")
                continue
            }
            #expect(scroll.gesture == (gesture == nil ? nil : 7))
        }
        for invalid in [.number(0), .number(-1), .number(1.5), .string("7"), .bool(true)] as [JSONValue] {
            var event = base
            event["gesture"] = invalid
            #expect(throws: ApiRouter.Failure.self) {
                try SurfaceRequest(method: "surface.input", params: .object([
                    "stream": "str_page", "events": .array([.object(event)]),
                ]))
            }
        }
    }

    @Test func wheelRejectionRequiresExactStreamAndPositiveGestureFields() {
        let valid = SurfaceScrollUnhandled.data(stream: "str_page", gesture: 7)
        #expect(SurfaceScrollUnhandled(valid)?.stream == "str_page")
        #expect(SurfaceScrollUnhandled(valid)?.gesture == 7)
        for invalid in [
            .object(["stream": "obj_page", "gesture": 7]),
            .object(["stream": "str_page", "gesture": 0]),
            .object(["stream": "str_page", "gesture": .number(1.5)]),
            .object(["stream": "str_page", "gesture": "7"]),
            .object(["stream": "str_page"]),
            .object(["stream": "str_page", "gesture": 7, "extra": .bool(true)]),
        ] as [JSONValue] {
            #expect(SurfaceScrollUnhandled(invalid) == nil)
        }
    }

    @Test func progressIsASeparatePrivateRequest() throws {
        #expect(try SurfaceRequest(method: "surface.progress", params: .object([
            "stream": "str_refresh", "frame": 7, "offset": 16384,
        ])) == .progress(stream: "str_refresh", frame: 7, offset: 16384))
        #expect(try SurfaceRequest(method: "surface.ack", params: .object([
            "stream": "str_refresh", "frame": 0,
        ])) == .ack(stream: "str_refresh", frame: 0))
        #expect(try SurfaceRequest(method: "surface.progress", params: .object([
            "stream": "str_refresh", "frame": 7, "offset": 573440,
        ])) == .progress(stream: "str_refresh", frame: 7, offset: 573440))
    }

    @Test func malformedProgressIsRejectedAtTheBoundary() {
        let valid: [String: JSONValue] = ["stream": .string("str_refresh"), "frame": .number(7), "offset": .number(0)]
        let invalid: [(String, JSONValue?)] = [
            ("stream", .string("obj_wrong")), ("stream", nil), ("frame", .number(0)), ("frame", .number(-1)),
            ("frame", .number(1.5)), ("frame", nil), ("offset", .number(-16384)), ("offset", .number(1)),
            ("offset", .number(589824)), ("offset", .number(0.5)), ("offset", .string("0")), ("offset", nil),
        ]
        for (key, value) in invalid {
            var params = valid
            params[key] = value
            #expect(throws: ApiRouter.Failure.self) {
                try SurfaceRequest(method: "surface.progress", params: .object(params))
            }
        }
    }

    private func frame(_ failed: SurfaceEvent.Failed? = nil) -> SurfaceEvent.Frame {
        var frame = SurfaceEvent.Frame(stream: "str_page", seq: 2, input: 1, size: CGSize(width: 64, height: 48), scale: 1, format: .jpeg,
                                       data: Data([0xFF, 0xD8]), width: 64, height: 48, back: true, forward: false, loading: false)
        frame.failed = failed
        return frame
    }

    private func failure(_ address: String, attempt: Int = 1) throws -> SurfaceEvent.Failed {
        let url = try #require(URL(string: address))
        return try .init(#require(BrowserLoadFailure(url: url, domain: NSURLErrorDomain, code: NSURLErrorCannotConnectToHost,
                                                     description: "", attempt: attempt)))
    }

    @Test func aPageThatDidNotLoadReachesItsViewersWithoutTheSignInCode() throws {
        for (address, bare) in [
            ("http://localhost:54545/callback?code=secret&state=secret#secret", "http://localhost:54545/callback"),
            ("https://secret:secret@example.com:8443?code=secret", "https://example.com:8443"),
            ("file:///Users/secret/plan%201.html?secret", "file:///plan%201.html"),
            ("data:text/html,secret", "data:"),
            ("data:text/plain;base64,bad://secret", "data:"),
            ("data://secret/secret", "data:"),
            ("blob:https://example.com/secret", "blob:"),
        ] {
            let sent = frame(try failure(address))
            #expect(sent.failed?.url == bare)
            #expect(sent.json["failed"]?["reason"] == "connection refused")
            #expect(SurfaceEvent.Frame(sent.json) == sent)
        }
    }

    @Test func onlyKnownWordsLeaveTheDrawingMachine() throws {
        let url = try #require(URL(string: "http://localhost:3000/"))
        for (code, reason) in [(NSURLErrorTimedOut, "timed out"), (NSURLErrorHTTPTooManyRedirects, "did not load")] {
            let failure = try #require(BrowserLoadFailure(url: url, domain: NSURLErrorDomain, code: code,
                                                          description: "Can't open /Users/secret/plan.html", attempt: 1))
            #expect(SurfaceEvent.Failed(failure).reason == reason)
        }
    }

    @Test func hostsAndViewersOfDifferentAgesShareAStream() {
        #expect(frame().json["failed"] == nil && SurfaceEvent.Frame(frame().json) == frame(), "a host before the field")
        guard case .object(var newer) = frame().json else { return }
        newer["later"] = .object(["than": "this viewer"])
        #expect(SurfaceEvent.Frame(.object(newer)) == frame(), "a host after a field that this viewer doesn't know")
        for wrong in ["failed", .object(["url": "http://localhost/"]), .object(["url": "http://localhost/", "reason": "offline", "retry": .number(0.5)])] as [JSONValue] {
            newer["failed"] = wrong
            #expect(SurfaceEvent.Frame(.object(newer)) == nil)
        }
    }

    @Test func aViewerNamesTheMachineWhoseLocalServerDidNotAnswer() throws {
        let local = try failure("http://localhost:54545/callback", attempt: 3)
        #expect(local.headline(on: "studio") == "Can't reach localhost:54545 on studio")
        #expect(local.headline(on: nil) == "Can't reach localhost:54545")
        #expect(local.detail(loading: false) == "Connection refused · trying again in 4 s")
        #expect(local.detail(loading: true) == "Trying again…")
        let remote = try failure("https://example.com/")
        #expect(remote.headline(on: "studio") == "Can't reach example.com", "the same everywhere")
        #expect(remote.detail(loading: false) == "Connection refused")
    }

    @Test func removedRegionFormatIsNotNegotiated() throws {
        #expect(SurfaceFormat(rawValue: "patch") == nil)
        #expect(throws: ApiRouter.Failure.self) {
            try SurfaceRequest(method: "surface.stream", params: .object(["id": "obj_page", "format": "patch"]))
        }
        #expect(try SurfaceRequest(method: "surface.stream", params: .object(["id": "obj_page", "format": "h264"])) ==
            .stream(tile: "obj_page", scale: 1, format: .h264))
    }

}
