import Foundation
import Testing
@testable import CanvasCore

extension ApiRouterTests {
    /// The desktop editor reads a long note whole with object.get, as board.get lists only its
    /// first 400 characters, while another open board holds a restored copy at the same id and
    /// revision whose listing matches: the bare id read whichever board came first. A read that
    /// names its board reads the note there alone, with that note's fences and graph, as
    /// object.find by key does; a board that lacks the id or isn't open is not_found, never the
    /// copy, and a board that isn't a string is invalid_params.
    @Test func objectGetReadsOnlyTheOpenBoardItNames() async throws {
        let prefix = String(String(repeating: "Long note. ", count: 40).prefix(400))
        let note = board.create(type: .note, props: .object(["markdown": .string(prefix + " the first tail"), "key": "long"]),
                                frame: Frame(x: 0, y: 0, w: 280, h: 200))
        let target = board.create(type: .note, props: .object(["markdown": "target"]), frame: Frame(x: 500, y: 0, w: 280, h: 200))
        let arrow = board.create(type: .arrow, props: ArrowSpec(from: .object(note.id), to: .object(target.id)).props)
        let otherRoot = dir.appendingPathComponent("restored")
        try FileManager.default.createDirectory(at: otherRoot, withIntermediateDirectories: true)
        let other = try await registry.open(root: otherRoot)
        let copyTail = " the copy's tail\n\n```rs file=inside.rs#L1\n```\n"
        var twin = try board.object(note.id)
        twin.props = twin.props.merging(.object(["markdown": .string(prefix + copyTail)]))
        twin.rev -= 1 // restore gives it the next revision: the note's own
        other.restore(twin)
        #expect(other.objects[note.id]?.rev == board.objects[note.id]?.rev)
        let tails: [BoardID: String] = [board.id: " the first tail", other.id: copyTail]
        let fences: [BoardID: Int] = [board.id: 0, other.id: 1]
        let arrowsOut: [BoardID: [JSONValue]] = [board.id: [.string(arrow.id)], other.id: []]

        let client = try connect()
        for scope in [board.id, other.id] {
            let listed = try await call(client, "board.get", ["board": .string(scope)])
            let summary = listed["result"]?["objects"]?.array?.first { $0["id"] == .string(note.id) }
            #expect(summary?["props"]?["markdown"] == .string(prefix + "…"), "\(scope)")
            for view in ["raw", "graph"] {
                let got = try await call(client, "object.get", ["id": .string(note.id), "board": .string(scope), "as": .string(view)])
                #expect(got["result"]?["object"]?["props"]?["markdown"] == .string(prefix + tails[scope, default: ""]), "\(scope) \(view)")
                #expect(got["result"]?["fences"]?.array?.count == fences[scope], "\(scope) \(view)")
                if view == "graph" {
                    #expect(got["result"]?["graph"]?["arrowsOut"]?.array?.compactMap { $0["arrow"] } == arrowsOut[scope], "\(scope)")
                }
            }
            let found = try await call(client, "object.find", ["board": .string(scope), "key": "long"])
            #expect(found["result"]?["object"]?["props"]?["markdown"] == .string(prefix + tails[scope, default: ""]), "\(scope)")
            #expect(found["result"]?["fences"]?.array?.count == fences[scope], "\(scope)")
        }

        // Without board, the read is what it always was: an open board that holds the id.
        let first = try #require(registry.board(containing: note.id))
        let bare = try await call(client, "object.get", ["id": .string(note.id)])
        #expect(bare["result"]?["object"]?["props"]?["markdown"] == .string(prefix + tails[first.id, default: ""]))

        let only = other.create(type: .note, props: .object(["markdown": "only on the copy"]))
        let missing: [(ObjectID, JSONValue, String)] = [
            (only.id, .string(board.id), "object \(only.id) on board \(board.id)"),
            (note.id, "brd_notopen", "board brd_notopen"),
            (note.id, "", "board "),
        ]
        for (id, scope, message) in missing {
            let reply = try await call(client, "object.get", ["id": .string(id), "board": scope])
            #expect(reply["error"] == .object(["code": "not_found", "message": .string(message)]), "\(scope)")
        }
        let invalid: [JSONValue] = [42, .null, .bool(true), .object(["id": .string(board.id)])]
        for scope in invalid {
            let reply = try await call(client, "object.get", ["id": .string(note.id), "board": scope])
            #expect(reply["error"] == .object(["code": "invalid_params", "message": "board must be a board id"]), "\(scope)")
        }
    }
}
