import Foundation
import Testing
import CanvasCore

/// Agent control over the real socket: agent.list's pid, focus, draft and closed boards, and
/// agent.restart.
@MainActor
final class AgentControlTests {
    let dir = URL(fileURLWithPath: "/tmp").appendingPathComponent("cv-\(UUID().uuidString.prefix(8))")
    let registry: BoardRegistry
    let router: ApiRouter
    let server: SocketServer
    let board: Board
    /// The terminal the app says has keyboard focus.
    var focused: ObjectID?
    /// Each terminal's foreground process, as its tile knows it.
    var foreground: [ObjectID: Int32] = [:]
    /// What the app relaunched: tile and argv.
    var restarted: [(ObjectID, [String])] = []
    /// The hosts agent.list asked for their sessions.
    var hostsAsked: [[String]] = []

    init() async throws {
        try FileManager.default.createDirectory(at: dir.appendingPathComponent("root"), withIntermediateDirectories: true)
        registry = BoardRegistry(store: BoardStore(directory: dir.appendingPathComponent("boards"), debounce: 60))
        board = try await registry.open(root: dir.appendingPathComponent("root"))
        let router = ApiRouter(registry: registry)
        self.router = router
        server = SocketServer(path: dir.appendingPathComponent("s").path) { request, connection in
            await router.handle(request, connection: connection)
        }
        try server.start()
        router.terminalStatus = { [unowned self] _, tile in TerminalStatus(pid: foreground[tile], focused: tile == focused) }
        router.restartTerminal = { [unowned self] _, tile, argv, killing, ended in
            try killing()
            try ended()
            restarted.append((tile, argv))
        }
    }

    deinit {
        server.stop()
        try? FileManager.default.removeItem(at: dir)
    }

    func call(_ method: String, _ params: [String: JSONValue] = [:]) async throws -> JSONValue {
        let client = try LineClient(path: dir.appendingPathComponent("s").path)
        let request: JSONValue = .object(["id": "1", "method": .string(method), "params": .object(params)])
        client.send(String(decoding: try JSONEncoder().encode(request), as: UTF8.self))
        return try await client.next()
    }

    func terminal(on board: Board? = nil, name: String? = nil, command: [String] = []) -> ObjectID {
        var props: [String: JSONValue] = ["cwd": .string(dir.path), "command": .array(command.map(JSONValue.string))]
        if let name { props["name"] = .string(name) }
        return (board ?? self.board).create(type: .terminal, props: .object(props)).id
    }

    func listed() async throws -> [ObjectID: JSONValue] {
        let agents = try await call("agent.list")["result"]?["agents"]?.array ?? []
        return Dictionary(uniqueKeysWithValues: agents.compactMap { entry in entry["tile"]?.string.map { ($0, entry) } })
    }

    func report(_ tile: ObjectID, _ state: String, seq: Int, _ extra: [String: JSONValue] = [:]) async throws {
        let params: [String: JSONValue] = ["tile": .string(tile), "kind": "omp", "state": .string(state), "seq": .number(Double(seq)), "source": "canvas-omp"]
        #expect(try await call("agent.report", params.merging(extra) { _, new in new })["ok"] == .bool(true))
    }

    static let alive = Double(ProcessInfo.processInfo.processIdentifier)
    /// No process has it (beyond macOS's pid range).
    static let dead = Double(Int32.max - 1)

    // MARK: agent.list

    @Test func everyReportSaysTheDraftAndPidAndOneWithoutThemForgetsThem() async throws {
        let tile = terminal()
        try await report(tile, "idle", seq: 1, ["draft": .bool(true), "pid": .number(Self.alive)])
        var entry = try #require(try await listed()[tile])
        #expect(entry["draft"] == .bool(true) && entry["pid"] == .number(Self.alive), "\(entry)")
        #expect(board.objects[tile]?.props["agent"]?["draft"] == .bool(true))

        // The user sent it: the editor is empty again.
        try await report(tile, "working", seq: 2, ["draft": .bool(false), "pid": .number(Self.alive)])
        entry = try #require(try await listed()[tile])
        #expect(entry["draft"] == .bool(false) && entry["lifecycle"]?["state"] == "working")

        // A report that doesn't say: unknown, and the tile's own foreground process stands in.
        foreground[tile] = 4242
        try await report(tile, "idle", seq: 3)
        entry = try #require(try await listed()[tile])
        #expect(entry["draft"] == nil && entry["pid"] == .number(4242), "\(entry)")
        #expect(board.objects[tile]?.props["agent"]?["draft"] == nil && board.objects[tile]?.props["agent"]?["pid"] == nil)
        // A reported pid whose process is gone isn't the agent's.
        try await report(tile, "idle", seq: 4, ["pid": .number(Self.dead)])
        #expect(try await listed()[tile]?["pid"] == .number(4242))
    }

    @Test func modelAndThinkingStayUntilTheAgentReportsOthers() async throws {
        let tile = terminal()
        let session: [String: JSONValue] = ["tile": .string(tile), "kind": "omp", "sessionId": "s1"]
        _ = try await call("agent.report_session", session.merging(["model": "anthropic/claude-opus-4-5", "thinking": "high"]) { _, new in new })
        _ = try await call("agent.report_session", session.merging(["sessionId": "s2"]) { _, new in new })
        var entry = try #require(try await listed()[tile])
        #expect(entry["model"] == "anthropic/claude-opus-4-5" && entry["thinking"] == "high" && entry["sessionId"] == "s2", "\(entry)")
        _ = try await call("agent.report_session", session.merging(["thinking": "low"]) { _, new in new })
        entry = try #require(try await listed()[tile])
        #expect(entry["model"] == "anthropic/claude-opus-4-5" && entry["thinking"] == "low")
    }

    @Test func focusedIsTheTerminalWithKeyboardFocusAlone() async throws {
        let a = terminal(), b = terminal()
        focused = a
        var agents = try await listed()
        #expect(agents[a]?["focused"] == .bool(true) && agents[b]?["focused"] == .bool(false))
        #expect(agents[a]?["open"] == .bool(true))
        focused = b
        agents = try await listed()
        #expect(agents[a]?["focused"] == .bool(false) && agents[b]?["focused"] == .bool(true))
    }

    @Test func closedLegacyFailuresExposeNormalizedHealthBeforeTheBoardOpens() async throws {
        let error = String(repeating: "🦊", count: 501)
        let tile = board.create(type: .terminal, props: .object(["lifecycle": .object(["state": "idle", "seen": .bool(false), "error": .string(error), "message": .string(error)])]))
        let savedAt = Date(timeIntervalSince1970: tile.updatedAt.timeIntervalSince1970.rounded(.down))
        let since = savedAt.formatted(Date.ISO8601FormatStyle(includingFractionalSeconds: true))
        let bounded = String(repeating: "🦊", count: 499) + "…"
        let expected: JSONValue = .object(["state": "idle", "seen": .bool(false), "error": .string(bounded), "message": .string(bounded), "errorCount": 1, "errorSince": .string(since)])
        try await registry.close(board.id)
        let closed = try #require(try await listed()[tile.id])
        #expect(closed["open"] == .bool(false))
        #expect(closed["lifecycle"] == expected)
        _ = try await registry.open(root: board.root)
        let opened = try #require(try await listed()[tile.id])
        #expect(opened["open"] == .bool(true))
        #expect(opened["lifecycle"] == expected)
    }

    @Test func aClosedBoardsTilesComeFromItsFileWithTheirSessionsLiveness() async throws {
        let otherRoot = dir.appendingPathComponent("lindy")
        try FileManager.default.createDirectory(at: otherRoot, withIntermediateDirectories: true)
        let other = try await registry.open(root: otherRoot)
        let reviewer = terminal(on: other, name: "reviewer"), shell = terminal(on: other)
        try other.reportLifecycle(tile: reviewer, kind: "omp", state: .working, message: nil, seq: 1, source: "canvas-omp", pid: Int(Self.alive))
        try other.reportSession(tile: reviewer, kind: "omp", sessionId: "s1", sessionPath: nil, model: "openai/gpt-5.2", thinking: "medium")
        try other.reportLifecycle(tile: shell, kind: "omp", state: .idle, message: nil, seq: 1, source: "canvas-omp", draft: true)
        let otherID = other.id
        try await registry.close(otherID)
        let here = terminal()

        // zmx knows the reviewer's session (running its agent) and not the shell's.
        router.terminalSessions = { [reviewer] in TerminalSessions(running: [reviewer: TerminalSession(board: otherID, pid: 5151)]) }
        let agents = try await call("agent.list")["result"]?["agents"]?.array ?? []
        #expect(agents.compactMap { $0["tile"]?.string } == [here, min(reviewer, shell), max(reviewer, shell)], "open boards first")
        let byTile = Dictionary(uniqueKeysWithValues: agents.compactMap { entry in entry["tile"]?.string.map { ($0, entry) } })
        let closed = try #require(byTile[reviewer])
        #expect(closed["open"] == .bool(false) && closed["focused"] == .bool(false) && closed["live"] == .bool(true))
        #expect(closed["board"] == .string(otherID) && closed["root"] == .string(otherRoot.path) && closed["address"] == "reviewer@lindy")
        #expect(closed["lifecycle"]?["state"] == "working" && closed["lifecycle"]?["restored"] == .bool(true), "unconfirmed since the board closed")
        #expect(closed["model"] == "openai/gpt-5.2" && closed["thinking"] == "medium" && closed["sessionId"] == "s1" && closed["kind"] == "omp")
        #expect(closed["pid"] == .number(Self.alive), "the agent's own pid while its process lives")
        let dead = try #require(byTile[shell])
        #expect(dead["live"] == .bool(false) && dead["pid"] == nil && dead["draft"] == .bool(true) && dead["address"] == .string(shell))
        #expect(byTile[here]?["open"] == .bool(true) && byTile[here]?["live"] == .bool(false))

        // Opened again, they are its open board's.
        _ = try await registry.open(root: otherRoot)
        let reopened = try await listed()
        #expect(reopened[reviewer]?["open"] == .bool(true) && reopened.count == 3)
    }

    @Test func aHostedTerminalIsLiveByItsHostsSessionsAndHasNoPidOfThisMac() async throws {
        let hosted = board.create(type: .terminal, props: .object(["cwd": "/home/tim", "host": "deckbox", "command": ["omp"]])).id
        try await report(hosted, "idle", seq: 1, ["pid": .number(Self.alive)])
        // Even a foreground pid this Mac's process table happened to give is no process of the host's.
        foreground[hosted] = 4242
        router.terminalSessions = { TerminalSessions() }
        router.hostedSessions = { [unowned self] hosts in
            hostsAsked.append(hosts)
            return ["deckbox": TerminalSessions(running: [hosted: TerminalSession(board: nil, pid: nil)])]
        }
        var entry = try #require(try await listed()[hosted])
        #expect(entry["live"] == .bool(true) && entry["pid"] == nil, "\(entry)")
        #expect(hostsAsked == [["deckbox"]])
        router.hostedSessions = { _ in [:] }
        entry = try #require(try await listed()[hosted])
        #expect(entry["live"] == nil && entry["pid"] == nil, "its host can't be asked: unknown, never this Mac's zmx")
    }

    @Test(arguments: [false, true], [false, true])
    func unverifiedOrUnavailableAgentListSnapshotsDoNotEstablishExitAuthority(hosted: Bool, available: Bool) async throws {
        let tile = board.create(type: .terminal, props: hosted ? .object(["host": "scratch-host"]) : .object([:])).id
        foreground[tile] = 4242
        let snapshot: TerminalSessions
        if hosted {
            let wire = """
            {"sessions":[{"session":"canvas-\(tile)","tile":"\(tile)","labels":{},"unreachable":true}]}
            """
            let response = try JSONDecoder().decode(JSONValue.self, from: Data(wire.utf8))
            snapshot = TerminalSessions.hosted(try #require(response["sessions"]?.array), home: dir.path)
        } else {
            snapshot = TerminalSessions.zmx("name=canvas-\(tile)\terr=Timeout\tstatus=unreachable\n",
                                            home: dir.path, legacy: [], foregroundPID: { _ in nil })
        }
        router.terminalSessions = { hosted || !available ? nil : snapshot }
        router.hostedSessions = { _ in hosted && available ? ["scratch-host": snapshot] : [:] }
        let entry = try #require(try await listed()[tile])
        #expect(entry["live"] == (available ? .bool(false) : nil))
        #expect(entry["pid"] == (hosted || available ? nil : .number(4242)))
        router.terminalSessions = { TerminalSessions() }
        router.hostedSessions = { _ in ["scratch-host": TerminalSessions()] }
        let stale = try await call("board.stale", ["board": .string(board.id)])
        #expect(stale["result"]?["objects"] == .array([]))
    }

    // MARK: agent.restart

    @Test func managedOwnerViewerRestartsWithoutReplacingTheOwnerLease() async throws {
        let viewer = ["tstack-v2", "owner", "terminal", "project"]
        let tile = terminal(name: "owner", command: viewer)
        let owner: [String: JSONValue] = ["tile": .string(tile), "kind": "omp-managed", "lease": 100]
        let initial: [String: JSONValue] = owner.merging(["protocol": 4, "draft": .bool(true)]) { _, new in new }
        let session: [String: JSONValue] = owner.merging(["sessionId": "s1"]) { _, new in new }
        try await report(tile, "working", seq: 101, initial)
        #expect(try await call("agent.report_session", session)["ok"] == .bool(true))
        let before = board.objects[tile]?.props["agent"]
        let send: [String: JSONValue] = ["target": .string(tile), "text": "keep this for the live owner"]
        #expect(try await call("agent.prompt", send)["result"]?["delivery"] == "message")
        #expect(try await call("agent.restart", ["target": .string(tile), "mode": "resume", "force": .bool(true)])["error"]?["code"] == "unavailable")
        #expect(try await call("agent.restart", ["target": .string(tile), "mode": "fresh"])["result"]?["command"]?.array?.compactMap(\.string) == viewer)
        #expect(board.objects[tile]?.props["agent"] == before)
        #expect(board.messages[tile]?.first?.text == "keep this for the live owner")
        #expect(try await call("agent.release", owner)["ok"] == .bool(true))
        #expect(board.objects[tile]?.props["agent"] == nil && board.messages[tile] == nil)
        #expect(try await call("agent.prompt", send)["error"]?["code"] == "unavailable")
        let next: [String: JSONValue] = owner.merging(["lease": 200, "protocol": 4]) { _, new in new }
        try await report(tile, "working", seq: 201, next)
        #expect(try await call("agent.release", owner)["ok"] == .bool(true))
        #expect(try await call("agent.prompt", send)["result"]?["delivery"] == "message")
    }

    @Test func restartRefusesWhatWouldLoseWorkUnlessForced() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s1"])
        func restart(_ extra: [String: JSONValue] = [:]) async throws -> JSONValue {
            try await call("agent.restart", ["target": "worker", "mode": "resume"].merging(extra) { _, new in new })
        }
        func refusal() async throws -> String? {
            let reply = try await restart()
            #expect(reply["error"]?["code"] == "conflict", "\(reply)")
            return reply["error"]?["message"]?.string
        }
        try await report(tile, "blocked", seq: 1, ["message": "approve bash?", "draft": .bool(true)])
        #expect(try await refusal() == "\(tile) is blocked, waiting on its user (“approve bash?”): restarting would drop that dialog; force: true restarts anyway")
        try await report(tile, "working", seq: 2, ["draft": .bool(true)])
        #expect(try await refusal() == "\(tile) is working: restarting would kill its turn. Wait for it (agent.wait), or force: true restarts anyway")
        try await report(tile, "idle", seq: 3, ["draft": .bool(true)])
        #expect(try await refusal() == "\(tile)'s input editor holds a draft the user hasn't sent: restarting would lose it; force: true restarts anyway")
        try await report(tile, "idle", seq: 4)
        #expect(try await refusal() == "nothing in \(tile) reports whether its input holds a draft the user hasn't sent (omp's easl extension does), so restarting could lose one; force: true restarts anyway",
                "a draft nothing reports is one the user may have")
        try await report(tile, "idle", seq: 5, ["draft": .bool(false)])
        focused = tile
        #expect(try await refusal() == "\(tile) has keyboard focus: the user may be typing in it; force: true restarts anyway")
        #expect(restarted.isEmpty)

        try await report(tile, "working", seq: 6, ["draft": .bool(true)])
        let forced = try await restart(["force": .bool(true)])
        #expect(forced["ok"] == .bool(true), "\(forced)")
        #expect(restarted.map(\.0) == [tile])
    }

    @Test func restartWaitsForAPromptsTurnToStartAsAgentWaitDoes() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s1"])
        try await report(tile, "idle", seq: 1, ["draft": .bool(false)])
        router.submitToTerminal = { _, _, _ in true }
        let restart = { try await self.call("agent.restart", ["target": "worker", "mode": "resume"]) }
        #expect(try await call("agent.prompt", ["target": "worker", "text": "run the tests"])["result"]?["delivery"] == "typed")
        #expect(try await restart()["error"]?["message"]
                == .string("\(tile) was just prompted and hasn't started that turn: restarting would lose the prompt. Wait for it (agent.wait), or force: true restarts anyway"))
        try await report(tile, "working", seq: 2, ["draft": .bool(false)])
        #expect(try await restart()["error"]?["code"] == "conflict")
        try await report(tile, "idle", seq: 3, ["draft": .bool(false)])
        #expect(try await restart()["ok"] == .bool(true))

        // A prompt that started no turn within agent.wait's grace never will.
        try await report(tile, "idle", seq: 4, ["draft": .bool(false)])
        #expect(try await call("agent.prompt", ["target": "worker", "text": "/compact"])["ok"] == .bool(true))
        #expect(try await restart()["error"]?["code"] == "conflict")
        router.promptStartGrace = 0
        #expect(try await restart()["ok"] == .bool(true))
        #expect(restarted.count == 2)
    }

    @Test func aForcedRestartWaitsOnlyForThePasteAndThePromptTypesNothingIntoTheReplacement() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s1"])
        try await report(tile, "idle", seq: 1, ["draft": .bool(false)])
        let forcedRestart: [String: JSONValue] = ["target": "worker", "mode": "resume", "force": .bool(true)]
        // While the paste goes in, even a forced restart is refused, and the prompt lands.
        var typed: [String] = []
        var duringPaste: JSONValue?
        router.submitToTerminal = { [unowned self] _, _, text in
            duringPaste = try? await call("agent.restart", forcedRestart)
            typed.append(text)
            return true
        }
        #expect(try await call("agent.prompt", ["target": "worker", "text": "run the tests"])["result"]?["delivery"] == "typed")
        #expect(duringPaste?["error"]?["code"] == "conflict" && duringPaste?["error"]?["message"]
                == .string("\(tile) is taking a prompt right now (agent.prompt is pasting into it): restarting would cut that prompt off; try again in a moment"))
        #expect(typed == ["run the tests"] && restarted.isEmpty)

        // While a prompt reads the screen (which has no deadline), a forced restart goes through,
        // and the prompt then types nothing into the relaunched agent.
        try await report(tile, "working", seq: 2, ["draft": .bool(false)])
        try await report(tile, "idle", seq: 3, ["draft": .bool(false)])
        router.submitToTerminal = { _, _, text in
            typed.append(text)
            return true
        }
        var duringRead: JSONValue?
        router.readTerminal = { [unowned self] _, _, _ in
            duringRead = try? await call("agent.restart", forcedRestart)
            return nil
        }
        let late = try await call("agent.prompt", ["target": "worker", "text": "and the docs"])
        #expect(duringRead?["ok"] == .bool(true), "\(String(describing: duringRead))")
        #expect(late["error"]?["code"] == "unavailable", "\(late)")
        #expect(typed == ["run the tests"] && restarted.count == 1)
    }

    @Test func nothingReachesARestartingTerminalAndTheKillChecksAgain() async throws {
        let worker = terminal(name: "worker", command: ["omp"])
        try board.reportLifecycle(tile: worker, kind: "omp", state: .idle, message: nil, seq: 1, source: "canvas-omp", protocol: 1, draft: false)
        try board.reportSession(tile: worker, kind: "omp", sessionId: "s1", sessionPath: nil)
        #expect(try await call("agent.prompt", ["target": "worker", "text": "Nightly failed.", "from": "machine-watch"])["result"]?["delivery"] == "message")
        let restarting = "\(worker) is restarting (agent.restart): nothing reaches it until its agent is relaunched; send again once it reports"

        // While the app kills and relaunches it: no message, typed prompt, delivery or other restart.
        var during: [String: JSONValue] = [:]
        router.restartTerminal = { [unowned self] _, tile, argv, killing, ended in
            during["message"] = try await call("agent.prompt", ["target": "worker", "text": "Also this.", "from": "machine-watch"])
            during["composer"] = try await call("agent.prompt", ["target": "worker", "text": "and this", "composer": .bool(true)])
            during["inbox"] = try await call("agent.inbox", ["tile": .string(tile)])
            during["restart"] = try await call("agent.restart", ["target": "worker", "mode": "fresh", "force": .bool(true)])
            try killing()
            try ended()
            restarted.append((tile, argv))
        }
        #expect(try await call("agent.restart", ["target": "worker", "mode": "resume", "force": .bool(true)])["ok"] == .bool(true))
        for refused in [during["message"], during["composer"]] {
            #expect(refused?["error"]?["code"] == "conflict" && refused?["error"]?["message"] == .string(restarting), "\(String(describing: refused))")
        }
        #expect(during["inbox"]?["result"]?["messages"] == .array([]), "\(String(describing: during["inbox"]))")
        #expect(during["restart"]?["error"]?["message"] == .string("\(worker) is already restarting (another agent.restart): wait for that one to finish"))
        #expect(restarted.count == 1)
        #expect(board.messages[worker] == nil, "what was queued for the killed session bounced")

        // A turn that started after the first check calls the restart off at the kill.
        try board.reportLifecycle(tile: worker, kind: "omp", state: .idle, message: nil, seq: 2, source: "canvas-omp", protocol: 1, draft: false)
        var killed = false
        router.restartTerminal = { [unowned self] _, tile, _, killing, ended in
            try board.reportLifecycle(tile: tile, kind: "omp", state: .working, message: nil, seq: 3, source: "canvas-omp", protocol: 1, draft: false)
            try killing()
            killed = true
            try ended()
        }
        let generation = board.agentSession(of: worker)
        let refused = try await call("agent.restart", ["target": "worker", "mode": "resume"])
        #expect(refused["error"]?["message"] == .string("\(worker) is working: restarting would kill its turn. Wait for it (agent.wait), or force: true restarts anyway"))
        #expect(!killed && board.agentSession(of: worker) == generation)
        #expect(try await call("agent.prompt", ["target": "worker", "text": "Welcome back.", "from": "machine-watch"])["result"]?["delivery"] == "message", "reachable again once the restart is off")
        #expect(try await call("agent.inbox", ["tile": .string(worker)])["result"]?["messages"]?.array?.count == 1)
    }

    @Test func aQueuedMessageHoldsOffAnUnforcedRestartAndAForcedOneBouncesIt() async throws {
        let worker = terminal(name: "worker", command: ["omp"])
        try board.reportLifecycle(tile: worker, kind: "omp", state: .idle, message: nil, seq: 1, source: "canvas-omp", protocol: 1, draft: false)
        try board.reportSession(tile: worker, kind: "omp", sessionId: "s1", sessionPath: nil)
        // agent.prompt to an agent whose integration takes messages queues it, and agent.wait
        // waits until its agent takes it: so does an unforced restart.
        #expect(try await call("agent.prompt", ["target": "worker", "text": "Count to 40."])["result"]?["delivery"] == "message")
        let refused = try await call("agent.restart", ["target": "worker", "mode": "resume"])
        #expect(refused["error"]?["code"] == "conflict" && refused["error"]?["message"]
                == .string("\(worker) has a message queued that its agent hasn't taken yet: restarting would bounce it. Wait for it (agent.wait), or force: true restarts anyway (the message bounces)"), "\(refused)")
        #expect(restarted.isEmpty && board.messages[worker]?.map(\.text) == ["Count to 40."])

        // Forced: the message bounces, and the relaunched agent gets none of it.
        let forced = try await call("agent.restart", ["target": "worker", "mode": "resume", "force": .bool(true)])
        #expect(forced["ok"] == .bool(true), "\(forced)")
        #expect(restarted.count == 1 && board.messages[worker] == nil)
        #expect(board.activity.query(since: nil, limit: 10, kinds: [.message]).entries.map(\.summary) == ["undelivered to worker@root: Count to 40. (from script)"])
    }

    @Test func whatTheRelaunchedAgentReportsWhileItStartsStays() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s1", "model": "anthropic/claude-opus-4-5", "thinking": "auto"])
        try await report(tile, "idle", seq: 1, ["draft": .bool(false)])
        router.restartTerminal = { [unowned self] _, tile, argv, killing, ended in
            try killing()
            try ended()
            // A hosted relaunch reports through the relay before the host's session.spawn answers.
            _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s2", "model": "anthropic/claude-opus-4-5", "thinking": "auto"])
            try await report(tile, "working", seq: 2, ["draft": .bool(false), "pid": .number(Self.alive)])
            restarted.append((tile, argv))
        }
        let reply = try await call("agent.restart", ["target": "worker", "mode": "fresh"])
        #expect(reply["result"]?["command"] == ["omp", "--model=anthropic/claude-opus-4-5", "--thinking=auto"], "\(reply)")
        let agent = try #require(board.objects[tile]?.props["agent"])
        #expect(agent["sessionId"] == "s2" && agent["thinking"] == "auto" && agent["pid"] == .number(Self.alive))
        #expect(board.objects[tile]?.props["lifecycle"]?["state"] == "working")
        #expect(reply["result"]?["agent"]?["lifecycle"]?["state"] == "working")
    }

    @Test func theKilledAgentsLateReleaseLeavesWhatTheRelaunchResumes() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s1", "sessionPath": "/sessions/s1.jsonl",
                                                     "model": "anthropic/claude-opus-4-5", "thinking": "high"])
        try await report(tile, "idle", seq: 1, ["draft": .bool(false), "protocol": .number(1)])
        let resumed = try await call("agent.restart", ["target": "worker", "mode": "resume"])
        #expect(resumed["ok"] == .bool(true), "\(resumed)")
        // The killed omp releases the tile as it exits, after its session is gone, and the
        // relaunch never starts (its shell can't find omp): the tile keeps what it resumes.
        #expect(try await call("agent.release", ["tile": .string(tile), "kind": "omp", "source": "canvas-omp"])["ok"] == .bool(true))
        let kept = try #require(board.objects[tile]?.props["agent"])
        #expect(kept["sessionId"] == "s1" && kept["sessionPath"] == "/sessions/s1.jsonl", "\(kept)")
        #expect(kept["model"] == "anthropic/claude-opus-4-5" && kept["thinking"] == "high", "\(kept)")
        // So it can be restarted into the same session again.
        let again = try await call("agent.restart", ["target": "worker", "mode": "resume", "force": .bool(true)])
        #expect(again["result"]?["command"] == ["omp", "--model=anthropic/claude-opus-4-5", "--thinking=high", "--resume=/sessions/s1.jsonl"], "\(again)")

        // Once the relaunched agent reports, its own release clears the tile.
        try await report(tile, "idle", seq: 2, ["draft": .bool(false), "protocol": .number(1)])
        #expect(try await call("agent.release", ["tile": .string(tile), "kind": "omp", "source": "canvas-omp"])["ok"] == .bool(true))
        #expect(board.objects[tile]?.props["agent"] == nil)
    }

    /// An answer the user hasn't read (`done`, unseen: the needs-you badge) stays through a
    /// restart, either mode, also when the killed agent releases the tile before the relaunch is
    /// recorded, and through the relaunched agent's reports that start no turn; the relaunched
    /// agent starting a turn ends it, as without a restart. agent.wait takes the kept answer for
    /// the killed agent's, not the relaunched one's: it waits for that one's first report.
    @Test func anUnseenAnswerStaysThroughARestartUntilANewTurn() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s1", "model": "anthropic/claude-opus-4-5", "thinking": "high"])
        var seq = 0
        func report(_ state: String, _ extra: [String: JSONValue] = [:]) async throws {
            seq += 1
            try await self.report(tile, state, seq: seq, extra.merging(["draft": .bool(false), "protocol": .number(1)]) { _, new in new })
        }
        func lifecycle() -> JSONValue? { board.objects[tile]?.props["lifecycle"] }
        func badged() -> Bool { NeedsYouItem.all(board.objects, attention: board.attention).map(\.reason) == [.done] }
        for mode in ["resume", "fresh"] {
            for releasedFirst in [false, true] {
                let run = "\(mode)\(releasedFirst ? ", released before the relaunch is recorded" : "")"
                router.restartTerminal = { [unowned self] _, tile, argv, killing, ended in
                    try killing()
                    if releasedFirst { try board.releaseAgent(tile: tile) }
                    try ended()
                    restarted.append((tile, argv))
                }
                try await report("working")
                try await report("idle", ["message": "Tests pass."])
                let unseen: JSONValue = .object(["state": "done", "seen": .bool(false), "message": "Tests pass."])
                #expect(lifecycle() == unseen && badged())

                let reply = try await call("agent.restart", ["target": "worker", "mode": .string(mode)])
                #expect(reply["ok"] == .bool(true), "\(run): \(reply)")
                #expect(lifecycle() == unseen && badged(), "\(run): \(String(describing: lifecycle()))")
                #expect(try await listed()[tile]?["lifecycle"] == unseen, "\(run): agent.list")

                // agent.wait waits for the relaunched agent: one that never reports fails it.
                router.firstReportGrace = 0.2
                let silent = try await call("agent.wait", ["target": "worker", "timeoutMs": 5000])
                #expect(silent["error"]?["code"] == "unavailable", "\(run): \(silent)")

                // The relaunched agent reports in, waiting for a prompt: no turn, still unread.
                try await report("idle")
                #expect(lifecycle() == unseen && badged(), "\(run): \(String(describing: lifecycle()))")
                #expect(try await call("agent.wait", ["target": "worker"])["result"]?["agent"]?["lifecycle"] == unseen, "\(run)")

                // Its first turn replaces it.
                try await report("working")
                #expect(lifecycle()?["state"] == "working" && !badged(), "\(run): \(String(describing: lifecycle()))")
                try await report("idle")
            }
        }
    }

    /// An answer the user has read restarts to no lifecycle, and the relaunched agent's report
    /// leaves it unbadged, as before.
    @Test func aSeenAnswerRestartsToNoBadge() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s1"])
        try await report(tile, "working", seq: 1, ["draft": .bool(false)])
        try await report(tile, "idle", seq: 2, ["draft": .bool(false)])
        board.markSeen(tile)
        #expect(board.objects[tile]?.props["lifecycle"] == .object(["state": "idle", "seen": .bool(true)]))
        for (mode, seq) in [("resume", 3), ("fresh", 4)] {
            #expect(try await call("agent.restart", ["target": "worker", "mode": .string(mode)])["ok"] == .bool(true))
            #expect(board.objects[tile]?.props["lifecycle"] == nil, "\(mode)")
            try await report(tile, "idle", seq: seq, ["draft": .bool(false)])
            #expect(board.objects[tile]?.props["lifecycle"]?["state"] == "idle", "\(mode)")
            #expect(NeedsYouItem.all(board.objects, attention: board.attention).isEmpty, "\(mode)")
        }
    }

    /// A turn that ended on an error stays through a restart, either mode, seen or not, and
    /// through the relaunched agent's reports that start no turn: agent.list and agent.wait say
    /// so (lifecycle `error`). The relaunched agent starting a turn ends it, as without a
    /// restart. A lead whose omp died on an API 400 sat idle for three days looking healthy: the
    /// hourly restart's relaunched omp, with no error of its own, reported a plain `idle` (#102).
    @Test func aTurnThatEndedOnAnErrorStaysThroughARestartUntilANewTurn() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        let rested = terminal(name: "rested", command: ["omp"])
        for each in [tile, rested] {
            _ = try await call("agent.report_session", ["tile": .string(each), "kind": "omp", "sessionId": .string("s-\(each)"), "model": "anthropic/claude-opus-4-5", "thinking": "high"])
        }
        var seq = 0
        func report(_ tile: ObjectID, _ state: String, _ extra: [String: JSONValue] = [:]) async throws {
            seq += 1
            try await self.report(tile, state, seq: seq, extra.merging(["draft": .bool(false), "protocol": .number(1)]) { _, new in new })
        }
        func lifecycle(_ tile: ObjectID) -> JSONValue? { board.objects[tile]?.props["lifecycle"] }
        let error = "400 invalid_request_error: compaction block must be sent first"
        for mode in ["resume", "fresh"] {
            for seen in [false, true] {
                let run = "\(mode)\(seen ? ", seen" : "")"
                try await report(tile, "working")
                try await report(tile, "idle", ["error": .string(error)])
                let since = try #require(lifecycle(tile)?["errorSince"]?.string)
                #expect((try? Date(since, strategy: Date.ISO8601FormatStyle(includingFractionalSeconds: true))) != nil)
                let failed: JSONValue = .object(["state": "idle", "seen": .bool(false), "message": .string(error), "error": .string(error), "errorCount": 1, "errorSince": .string(since)])
                #expect(lifecycle(tile) == failed, "\(run): \(String(describing: lifecycle(tile)))")
                if seen { board.markSeen(tile) }

                let reply = try await call("agent.restart", ["target": "worker", "mode": .string(mode)])
                #expect(reply["ok"] == .bool(true), "\(run): \(reply)")
                #expect(reply["result"]?["agent"]?["lifecycle"] == failed, "\(run): \(reply)")
                #expect(lifecycle(tile) == failed, "\(run): \(String(describing: lifecycle(tile)))")
                #expect(try await listed()[tile]?["lifecycle"] == failed, "\(run): agent.list")

                // The relaunched agent reports in, waiting for a prompt, with no error to report.
                try await report(tile, "idle")
                let relaunched: JSONValue = .object(["state": "idle", "seen": .bool(seen), "message": .string(error), "error": .string(error), "errorCount": 1, "errorSince": .string(since)])
                #expect(lifecycle(tile) == relaunched, "\(run): \(String(describing: lifecycle(tile)))")
                #expect(try await listed()[tile]?["lifecycle"] == relaunched, "\(run): agent.list")
                #expect(try await call("agent.wait", ["target": "worker"])["result"]?["agent"]?["lifecycle"] == relaunched, "\(run): agent.wait")
                #expect(board.turnErrors[tile] == error, "\(run)")

                // Its first turn ends it.
                try await report(tile, "working")
                #expect(lifecycle(tile) == .object(["state": "working", "seen": .bool(false)]), "\(run): \(String(describing: lifecycle(tile)))")
                #expect(board.turnErrors[tile] == nil, "\(run)")
                try await report(tile, "idle")

                // An idle agent whose last turn didn't fail restarts to no lifecycle, as before.
                try await report(rested, "idle")
                #expect(try await call("agent.restart", ["target": "rested", "mode": .string(mode)])["ok"] == .bool(true), "\(run)")
                #expect(lifecycle(rested) == nil, "\(run): \(String(describing: lifecycle(rested)))")
                try await report(rested, "idle")
                #expect(lifecycle(rested) == .object(["state": "idle", "seen": .bool(false)]), "\(run): \(String(describing: lifecycle(rested)))")
            }
        }
    }

    @Test func aRelaunchedAgentsUnknownKeepsTheUnseenAnswer() async throws {
        let tile = terminal(name: "worker", command: ["aider"])
        #expect(board.terminalNotified(tile, message: "Tests pass.", bell: false, program: "aider", watched: false) == .lifecycle)
        #expect(try await call("agent.restart", ["target": "worker", "mode": "fresh", "force": .bool(true)])["ok"] == .bool(true))
        #expect(try await call("agent.report", ["tile": .string(tile), "kind": "aider", "state": "unknown"])["ok"] == .bool(true))
        let unseen: JSONValue = .object(["state": "done", "seen": .bool(false), "message": "Tests pass.", "via": "notifications"])
        #expect(board.objects[tile]?.props["lifecycle"] == unseen)
        #expect(NeedsYouItem.all(board.objects, attention: board.attention).map(\.reason) == [.done])
        #expect(try await call("agent.wait", ["target": "worker", "timeoutMs": 1000])["result"]?["agent"]?["lifecycle"] == unseen)
        #expect(try await call("agent.report", ["tile": .string(tile), "kind": "aider", "state": "working"])["ok"] == .bool(true))
        #expect(board.objects[tile]?.props["lifecycle"]?["state"] == "working")
        #expect(NeedsYouItem.all(board.objects, attention: board.attention).isEmpty)
    }

    @Test func aWaitOnARelaunchStillWaitsAfterTheAnswerIsSeen() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        try await report(tile, "working", seq: 1, ["draft": .bool(false)])
        try await report(tile, "idle", seq: 2, ["draft": .bool(false)])
        #expect(try await call("agent.restart", ["target": "worker", "mode": "fresh"])["ok"] == .bool(true))
        board.markSeen(tile)
        router.firstReportGrace = 0.05
        for until in [JSONValue.null, ["working"]] {
            let reply = try await call("agent.wait", ["target": "worker", "until": until, "timeoutMs": 1000])
            #expect(reply["error"]?["code"] == "unavailable", "\(reply)")
        }
    }

    @Test func aWaitOnANotifyingRelaunchDoesNotTakeTheKilledAgentsAnswer() async throws {
        let tile = terminal(name: "worker", command: ["aider"])
        #expect(board.terminalNotified(tile, message: "Tests pass.", bell: false, program: "aider", watched: false) == .lifecycle)
        #expect(try await call("agent.restart", ["target": "worker", "mode": "fresh", "force": .bool(true)])["ok"] == .bool(true))
        router.firstReportGrace = 0.05
        let reply = try await call("agent.wait", ["target": "worker", "timeoutMs": 1000])
        #expect(reply["error"]?["code"] == "unavailable", "\(reply)")
    }

    @Test func aRelaunchedAgentsNotificationWakesItsPendingWait() async throws {
        let tile = terminal(name: "worker", command: ["aider"])
        #expect(board.terminalNotified(tile, message: "Tests pass.", bell: false, program: "aider", watched: false) == .lifecycle)
        #expect(try await call("agent.restart", ["target": "worker", "mode": "fresh", "force": .bool(true)])["ok"] == .bool(true))
        router.firstReportGrace = 30
        let waiting = try LineClient(path: dir.appendingPathComponent("s").path)
        // Test the notification, not a request deadline racing this test's main-actor resumption.
        // LineClient.next still bounds a missing reply.
        waiting.send(#"{"id":"w","method":"agent.wait","params":{"target":"worker"}}"#)
        waiting.send(#"{"id":"ping","method":"system.ping","params":{}}"#)
        let first = try await waiting.next()
        #expect(first["id"] == "ping", "the killed agent's answer must not satisfy the wait")
        #expect(board.terminalNotified(tile, message: "Tests pass.", bell: false, program: "aider", watched: false) == .lifecycle)
        let reply = try await waiting.next()
        #expect(reply["id"] == "w" && reply["ok"] == .bool(true), "\(reply)")
    }

    @Test func aRelaunchedAgentsSessionReportWakesItsPendingWait() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        try await report(tile, "working", seq: 1, ["draft": .bool(false)])
        try await report(tile, "idle", seq: 2, ["draft": .bool(false)])
        #expect(try await call("agent.restart", ["target": "worker", "mode": "fresh"])["ok"] == .bool(true))
        router.firstReportGrace = 30
        async let waiting = call("agent.wait", ["target": "worker", "timeoutMs": 1000])
        try await Task.sleep(for: .milliseconds(100))
        #expect(try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s2"])["ok"] == .bool(true))
        let reply = try await waiting
        #expect(reply["ok"] == .bool(true), "\(reply)")
        #expect(reply["result"]?["agent"]?["sessionId"] == "s2")
        #expect(reply["result"]?["agent"]?["lifecycle"]?["state"] == "done")
    }

    @Test func aPendingRelaunchSurvivesASaveAndReopen() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        try await report(tile, "working", seq: 1, ["draft": .bool(false)])
        try await report(tile, "idle", seq: 2, ["draft": .bool(false)])
        _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s1"])
        #expect(try await call("agent.restart", ["target": "worker", "mode": "resume"])["ok"] == .bool(true))
        try await registry.close(board.id)
        let reopened = try await registry.open(root: dir.appendingPathComponent("root"))
        router.firstReportGrace = 0.05
        let reply = try await call("agent.wait", ["target": "worker", "timeoutMs": 1000])
        #expect(reply["error"]?["code"] == "unavailable", "\(reply)")
        #expect(try await call("agent.release", ["tile": .string(tile), "kind": "omp"])["ok"] == .bool(true))
        #expect(reopened.objects[tile]?.props["lifecycle"]?["state"] == "done")
        #expect(reopened.objects[tile]?.props["agent"]?["sessionId"] == "s1")
        _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s1"])
        #expect(try await call("agent.wait", ["target": "worker"])["ok"] == .bool(true))
        _ = try await call("agent.release", ["tile": .string(tile), "kind": "omp"])
        #expect(reopened.objects[tile]?.props["agent"] == nil)
    }

    @Test func anEarlyReleaseDuringRestartDoesNotWithdrawOrReannounceTheAnswer() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        var notices = AgentNotices()
        var posted = 0, withdrawn = 0, nullLifecycles = 0
        registry.onEvent = { _, event in
            guard case .agentLifecycle(let reported, let lifecycle) = event, reported == tile else { return }
            if lifecycle == .null { nullLifecycles += 1 }
            if notices.observe(tile: tile, lifecycle: lifecycle) != nil { posted += 1 }
            else if !notices.isAnnounced(tile) { withdrawn += 1 }
        }
        try await report(tile, "working", seq: 1, ["draft": .bool(false)])
        try await report(tile, "idle", seq: 2, ["draft": .bool(false), "message": "Tests pass."])
        let initialPosted = posted, initialWithdrawn = withdrawn
        router.restartTerminal = { [unowned self] _, tile, _, killing, ended in
            try killing()
            try board.releaseAgent(tile: tile)
            try ended()
        }
        #expect(try await call("agent.restart", ["target": "worker", "mode": "fresh"])["ok"] == .bool(true))
        #expect(nullLifecycles == 0)
        #expect(posted == initialPosted && withdrawn == initialWithdrawn)
        #expect(notices.isAnnounced(tile))
    }

    @Test func aTileClosedWhileItsSessionIsKilledFailsTheRestart() async throws {
        let tile = terminal(name: "worker", command: ["omp"])
        try await report(tile, "idle", seq: 1, ["draft": .bool(false)])
        var relaunched = false
        router.restartTerminal = { [unowned self] _, tile, _, killing, ended in
            try killing()
            board.transaction { try? board.delete(tile) }
            try ended()
            relaunched = true
        }
        let reply = try await call("agent.restart", ["target": "worker", "mode": "fresh"])
        #expect(reply["error"]?["code"] == "not_found", "\(reply)")
        #expect(!relaunched)
    }

    @Test func restartBouncesWhatWasQueuedForTheKilledSessionBeforeTheRelaunchStarts() async throws {
        let worker = terminal(name: "worker", command: ["omp"])
        try board.reportLifecycle(tile: worker, kind: "omp", state: .idle, message: nil, seq: 1, source: "canvas-omp", protocol: 1, draft: false)
        try board.reportSession(tile: worker, kind: "omp", sessionId: "s1", sessionPath: nil)
        let queued = try await call("agent.prompt", ["target": "worker", "text": "Nightly failed.", "from": "machine-watch"])
        #expect(queued["result"]?["delivery"] == "message", "\(queued)")

        // The app fails before it kills anything: the session goes on, and its queue with it.
        router.restartTerminal = { _, tile, _, _, _ in throw ApiRouter.Failure("unavailable", "terminal \(tile) isn't shown in a window") }
        var generation = board.agentSession(of: worker)
        #expect(try await call("agent.restart", ["target": "worker", "mode": "resume", "force": .bool(true)])["error"]?["code"] == "unavailable")
        #expect(board.messages[worker]?.map(\.text) == ["Nightly failed."] && board.agentSession(of: worker) == generation)

        // Killed: what was queued for the old session bounced before the relaunch started.
        var queuedAtRelaunch: [String]? = ["not asked"]
        router.restartTerminal = { [unowned self] _, tile, argv, killing, ended in
            try killing()
            try ended()
            queuedAtRelaunch = board.messages[tile]?.map(\.text)
            restarted.append((tile, argv))
        }
        generation = board.agentSession(of: worker)
        let resumed = try await call("agent.restart", ["target": "worker", "mode": "resume", "force": .bool(true)])
        #expect(resumed["ok"] == .bool(true), "\(resumed)")
        #expect(queuedAtRelaunch == nil && board.agentSession(of: worker) == generation + 1)
        #expect(board.activity.query(since: nil, limit: 10, kinds: [.message]).entries.map(\.summary) == ["undelivered to worker@root: Nightly failed. (from machine-watch)"])
        #expect(try await call("agent.inbox", ["tile": .string(worker)])["result"]?["messages"] == .array([]), "the resumed agent gets none of it")

        // The relaunched agent reports its resumed session: what it is sent from then on is its own.
        try board.reportSession(tile: worker, kind: "omp", sessionId: "s1", sessionPath: nil)
        try board.reportLifecycle(tile: worker, kind: "omp", state: .idle, message: nil, seq: 2, source: "canvas-omp", protocol: 1)
        #expect(try await call("agent.prompt", ["target": "worker", "text": "Welcome back.", "from": "machine-watch"])["result"]?["delivery"] == "message")
        #expect(board.messages[worker]?.map(\.text) == ["Welcome back."])
    }

    @Test func resumeRelaunchesTheRecordedSessionWithItsModelAndThinking() async throws {
        let tile = terminal(name: "worker", command: ["omp", "-e", "/src/easl.ts", "--model=old", "write the tests"])
        _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s1", "sessionPath": "/sessions/s1.jsonl",
                                                     "model": "anthropic/claude-opus-4-5", "thinking": "high"])
        try await report(tile, "idle", seq: 1, ["draft": .bool(false), "pid": .number(Self.alive)])
        let reply = try await call("agent.restart", ["target": .string(tile), "mode": "resume", "args": ["--plan"]])
        let argv = ["omp", "-e", "/src/easl.ts", "--model=anthropic/claude-opus-4-5", "--thinking=high", "--plan", "--resume=/sessions/s1.jsonl"]
        #expect(reply["result"]?["command"] == .array(argv.map(JSONValue.string)), "\(reply)")
        #expect(restarted.first?.1 == argv)
        let props = try #require(board.objects[tile]?.props)
        #expect(props["command"] == .array(argv.dropLast().map(JSONValue.string)), "a reboot reruns it and resumes the session it records")
        #expect(props["lifecycle"] == nil, "unknown until the new agent reports")
        #expect(props["agent"] == .object(["kind": "omp", "sessionId": "s1", "sessionPath": "/sessions/s1.jsonl",
                                           "model": "anthropic/claude-opus-4-5", "thinking": "high"]))
        #expect(props["name"] == "worker")
        #expect(reply["result"]?["agent"]?["lifecycle"]?["state"] == "unknown")
    }

    @Test func freshRelaunchesWithoutTheSessionAndAShellRerunsItsCommand() async throws {
        let tile = terminal(command: ["omp", "--resume=s0"])
        _ = try await call("agent.report_session", ["tile": .string(tile), "kind": "omp", "sessionId": "s1", "model": "openai/gpt-5.2"])
        let reply = try await call("agent.restart", ["target": .string(tile), "mode": "fresh", "force": .bool(true)])
        #expect(reply["result"]?["command"] == ["omp", "--model=openai/gpt-5.2"], "\(reply)")
        #expect(board.objects[tile]?.props["agent"] == .object(["kind": "omp", "model": "openai/gpt-5.2"]))

        let server = terminal(command: ["npm", "run", "dev"])
        let rerun = try await call("agent.restart", ["target": .string(server), "mode": "fresh", "args": ["--", "--port", "3001"], "force": .bool(true)])
        #expect(rerun["result"]?["command"] == ["npm", "run", "dev", "--", "--port", "3001"], "\(rerun)")
        #expect(board.objects[server]?.props["agent"] == nil)
    }

    @Test func restartSaysWhyItCannot() async throws {
        let shell = terminal()
        let noSession = try await call("agent.restart", ["target": .string(shell), "mode": "resume", "force": .bool(true)])
        #expect(noSession["error"]?["code"] == "unavailable")
        #expect(noSession["error"]?["message"] == .string("\(shell) has no recorded agent session to resume (its agent never reported one, or it exited); mode fresh starts it anew"))
        let nothing = try await call("agent.restart", ["target": .string(shell), "mode": "fresh", "force": .bool(true)])
        #expect(nothing["error"]?["message"] == .string("\(shell) runs no known agent and has no command to relaunch"))
        #expect(try await call("agent.restart", ["target": .string(shell), "mode": "restart"])["error"]?["message"] == "mode is resume or fresh, not restart")
        #expect(try await call("agent.restart", ["target": .string(shell), "mode": "fresh", "args": [1]])["error"]?["message"] == "args is an array of strings")
        #expect(try await call("agent.restart", ["target": "nobody", "mode": "fresh"])["error"]?["code"] == "not_found")
        router.restartTerminal = nil
        let headless = try await call("agent.restart", ["target": .string(terminal(command: ["make"])), "mode": "fresh", "force": .bool(true)])
        #expect(headless["error"]?["message"] == "restarting needs the app UI")
        #expect(restarted.isEmpty)
    }

    /// Every case of Tests/Fixtures/agent-relaunch.json, which easld's `session.RelaunchOf` is
    /// checked against too: each agent names its model (and omp its thinking) its own way.
    @Test func eachAgentRelaunchesAsTheSharedFixtureSays() throws {
        struct Launch: Decodable { var argv: [String]; var command: [String] }
        struct Case: Decodable {
            var note: String?; var kind: String?; var command: [String]; var session: String?; var model: String?; var thinking: String?
            var args: [String]; var relaunch: Launch?
        }
        struct Fixture: Decodable { var cases: [Case] }
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("../Fixtures/agent-relaunch.json")
        let fixture = try JSONDecoder().decode(Fixture.self, from: Data(contentsOf: url))
        #expect(!fixture.cases.isEmpty)
        for c in fixture.cases {
            let got = AgentResume.relaunch(kind: c.kind, command: c.command, session: c.session, model: c.model, thinking: c.thinking, args: c.args)
            #expect(got?.argv == c.relaunch?.argv && got?.command == c.relaunch?.command, "\(c.kind ?? "none") \(c.command): \(c.note ?? "")")
        }
    }
}
