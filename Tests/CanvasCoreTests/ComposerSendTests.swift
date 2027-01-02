import Foundation
import Testing
import CanvasCore

/// The composer's ⌘↩ through the router (`ComposerSend`, `ApiRouter.composerPrompt`) and the
/// drains its targets' integrations make over the socket: an integration's submission drain whose
/// text contains a composer prompt's (folded, so the agent's rewrites don't matter) takes that
/// prompt's own mentions numbered from 1; every other drain takes the tray as it always did.
@MainActor
final class ComposerSendTests {
    let dir = URL(fileURLWithPath: "/tmp").appendingPathComponent("cs-\(UUID().uuidString.prefix(8))")
    let registry: BoardRegistry
    let router: ApiRouter
    let server: SocketServer
    let board: Board
    let mark = ComposerDraft.mark
    /// What each terminal was sent, in order.
    var typed: [ObjectID: [String]] = [:]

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
        router.submitToTerminal = { [unowned self] _, tile, text in
            typed[tile, default: []].append(text)
            return true
        }
    }

    deinit {
        server.stop()
        try? FileManager.default.removeItem(at: dir)
    }

    func call(_ method: String, _ params: String = "{}") async throws -> JSONValue {
        let client = try LineClient(path: dir.appendingPathComponent("s").path)
        client.send(#"{"id":"1","method":"\#(method)","params":\#(params)}"#)
        return try await client.next()
    }

    func terminal(_ name: String, agent: Bool = true) throws -> ObjectID {
        let tile = board.create(type: .terminal, props: .object(["cwd": .string(dir.path), "name": .string(name)])).id
        if agent { try board.reportLifecycle(tile: tile, kind: "omp", state: .idle, message: nil, seq: nil, source: nil) }
        return tile
    }

    func code(_ path: String) -> CanvasObject {
        board.create(type: .code, props: .object(["path": .string(path)]))
    }

    func line(_ tile: CanvasObject, _ path: String) -> MentionTarget {
        .code(object: tile.id, path: path, lines: LineRange(start: 1, end: 1))
    }

    func showTray(to target: ObjectID?) {
        router.viewState = { _ in
            ViewState(viewport: Viewport(rect: Frame(x: 0, y: 0, w: 1000, h: 800), zoom: 1), promptTarget: target, focused: nil, selection: [], enteredGroup: nil, visible: true, appearance: "dark")
        }
    }

    /// A draft of the staged mentions' tokens with `notes` after them, as the composer holds it.
    func draft(_ notes: [String]) -> ComposerDraft {
        var draft = ComposerDraft()
        _ = ComposerSync.trayChanged(&draft, caret: nil, on: board)
        draft.text = zip(draft.tokens, notes).map { "\(mark) \($1)" }.joined(separator: " ")
        return draft
    }

    /// ⌘↩: what the controller does, through the router, until every target was tried. Returns
    /// the targets the text went into.
    @discardableResult
    func send(_ draft: ComposerDraft, to targets: [ObjectID]) async throws -> (send: ComposerSend, remaining: ComposerDraft, reached: Set<ObjectID>) {
        let begun = try #require(ComposerSend.begin(draft, targets: targets, on: board))
        var reached: Set<ObjectID> = []
        for delivery in begun.send.deliveries {
            do {
                try await router.composerPrompt(await begun.send.text(for: delivery, on: board), to: delivery.terminal, on: board, mentions: delivery.mentions, answer: delivery.answer)
                reached.insert(delivery.terminal)
            } catch is ApiRouter.Failure {}
        }
        return (begun.send, begun.remaining, reached)
    }

    /// `tray.drain` from `caller` over the socket: `prompt` the text its integration submits
    /// (nil: Hyper-V, a script, an older hook), `commit` false a peek left uncommitted. The
    /// `[n] path` rows of its context.
    func drain(_ caller: ObjectID, _ prompt: String?, commit: Bool = true) async throws -> [String] {
        let text = try prompt.map { #","prompt":"# + String(decoding: try JSONEncoder().encode($0), as: UTF8.self) } ?? ""
        let drained = try #require(try await call("tray.drain", #"{"caller":"\#(caller)","peek":true\#(text)}"#)["result"])
        let ids = drained["mentions"]?.array?.compactMap { $0["id"]?.string } ?? []
        if commit, !ids.isEmpty { _ = try await call("tray.commit", #"{"ids":[\#(ids.map { "\"\($0)\"" }.joined(separator: ","))]}"#) }
        return Self.rows(drained["context"]?.string ?? "")
    }

    static func rows(_ context: String) -> [String] {
        context.split(separator: "\n").compactMap { row in
            guard row.hasPrefix("["), let close = row.firstIndex(of: "]"), let path = row.split(separator: " ").dropFirst(2).first else { return nil }
            return "\(row[...close]) \(path.split(separator: ":").first ?? path)"
        }
    }

    func agent(_ tile: ObjectID, _ kind: String, _ state: LifecycleState, _ message: String? = nil) throws {
        try board.reportLifecycle(tile: tile, kind: kind, state: state, message: message, seq: nil, source: nil)
    }

    @Test func aSentPromptsMentionsStayWithItsTerminalsNumberedFromOneWhateverHappensBeforeTheDrain() async throws {
        let alpha = try terminal("alpha"), beta = try terminal("beta")
        let a = code("a.py"), b = code("b.py"), c = code("c.py")
        showTray(to: alpha)
        try board.stage(line(a, "a.py"))
        try board.stage(line(b, "b.py"))
        let delivered = board.delivered

        let (_, remaining, _) = try await send(draft(["one", "two"]), to: [alpha, beta])
        #expect(typed[alpha] == ["[1] one [2] two"] && typed[beta] == ["[1] one [2] two"])
        #expect(remaining.isEmpty && board.tray.isEmpty, "the sent mentions left the composer and the tray at once")

        // Before either integration drains: a new mention, and the tray retargeted to beta.
        try board.stage(line(c, "c.py"))
        showTray(to: beta)
        #expect(try await drain(alpha, "[1] one [2] two") == ["[1] a.py", "[2] b.py"], "alpha's prompt keeps its mentions though the tray now shows beta")
        #expect(try await drain(beta, "[1] one [2] two") == ["[1] a.py", "[2] b.py"], "beta's prompt gets its own, not the tray's new [1]")
        #expect(board.tray.map(\.label) == ["c.py:1"], "the mention staged meanwhile waits for the next prompt")
        #expect(board.delivered == delivered + 4)
        #expect(try await drain(alpha, "[1] again").isEmpty, "delivered once: alpha isn't the tray's prompt target any more")
        #expect(try await drain(beta, "[1] next") == ["[1] c.py"], "the next prompt in beta takes the tray again")
    }

    @Test func aPromptTheAgentRewroteStillTakesItsOwnMentions() async throws {
        let claude = try terminal("claude"), codex = try terminal("codex"), omp = try terminal("omp"), opencode = try terminal("opencode")
        try agent(claude, "claude", .idle)
        try agent(codex, "codex", .idle)
        try agent(opencode, "opencode", .idle)
        let a = code("a.py"), x = code("x.py")
        let long = "Summarize:\nalpha\nbeta\ngamma"
        for (tile, text) in [(claude, "\(long) [1]"), (codex, "fix [1]"), (omp, "Review :) [1]"), (opencode, "review [1]")] {
            try board.stage(line(a, "a.py"))
            try await send(ComposerDraft(text: text.replacingOccurrences(of: "[1]", with: mark), tokens: board.tray), to: [tile])
        }
        showTray(to: claude)
        try board.stage(line(x, "x.py"))
        // What each agent's integration sees: Claude Code's paste wrapper, Codex's IDE context,
        // omp's emoji, text already in opencode's editor ahead of the paste.
        #expect(try await drain(claude, "<pasted_content id=\"1\">\n\(long) [1]\n</pasted_content>") == ["[1] a.py"])
        #expect(try await drain(codex, "# Context from my IDE setup:\n## Open tabs:\n- a.py\n## My request for Codex:\nfix [1]") == ["[1] a.py"])
        #expect(try await drain(omp, "Review 🙂 [1]") == ["[1] a.py"])
        #expect(try await drain(opencode, "Please review [1]") == ["[1] a.py"])
        #expect(board.tray.map(\.label) == ["x.py:1"] && board.composerPrompts.isEmpty)
    }

    @Test func promptsQueuedMidTurnDrainInTheOrderTheyWereSent() async throws {
        let alpha = try terminal("alpha")
        let a = code("a.py"), b = code("b.py"), x = code("x.py")
        showTray(to: alpha)
        try agent(alpha, "omp", .working)
        try board.stage(line(a, "a.py"))
        try await send(draft(["fix the parser"]), to: [alpha])
        try board.stage(line(b, "b.py"))
        try await send(draft(["fix the parser"]), to: [alpha])
        try board.stage(line(x, "x.py"))
        #expect(typed[alpha] == ["[1] fix the parser", "[1] fix the parser"])

        // The turn runs 15 minutes before the agent submits them.
        board.expireComposerPrompts(now: Date().addingTimeInterval(15 * 60))
        #expect(board.composerPrompts[alpha]?.count == 2 && board.tray.map(\.label) == ["x.py:1"])
        #expect(try await drain(alpha, "[1] fix the parser") == ["[1] a.py"], "the same text twice: the older first")
        #expect(try await drain(alpha, "[1] fix the parser") == ["[1] b.py"])
        #expect(try await drain(alpha, "[1] then") == ["[1] x.py"], "then the tray again")
    }

    @Test func aPromptTypedInTheTerminalOrSentByAnAgentNeverTakesAComposerPromptsMentions() async throws {
        let alpha = try terminal("alpha")
        let a = code("a.py"), x = code("x.py")
        showTray(to: alpha)
        try agent(alpha, "omp", .working)
        // Typed in the terminal and sent by another agent while alpha works: waiting in its queue.
        _ = try await call("agent.prompt", #"{"target":"\#(alpha)","text":"run the tests"}"#)
        try board.stage(line(a, "a.py"))
        try await send(draft(["review this"]), to: [alpha])
        try board.stage(line(x, "x.py"))

        #expect(try await drain(alpha, "fix the build") == ["[1] x.py"], "the typed prompt takes the tray, as always")
        #expect(try await drain(alpha, "run the tests").isEmpty, "the agent's prompt finds the tray taken")
        #expect(try await drain(alpha, "[1] review this") == ["[1] a.py"], "the composer's prompt still has its own")
    }

    @Test func aShortPromptOnlyMatchesItsOwnText() async throws {
        let alpha = try terminal("alpha")
        let a = code("a.py"), x = code("x.py")
        showTray(to: alpha)
        try board.stage(line(a, "a.py"))
        try await send(ComposerDraft(text: mark, tokens: board.tray), to: [alpha])
        #expect(typed[alpha] == ["[1]"] && board.composerPrompts[alpha]?.map(\.folded) == ["1"])
        try board.stage(line(x, "x.py"))
        #expect(try await drain(alpha, "fix line 1 of x") == ["[1] x.py"], "\"1\" inside another prompt isn't it")
        #expect(try await drain(alpha, " [1]\n") == ["[1] a.py"])
    }

    @Test func aSlashCommandOrShellEscapeTakesNoMentionsWhereItsIntegrationSkipsIt() async throws {
        let claude = try terminal("claude"), omp = try terminal("omp"), opencode = try terminal("opencode")
        try agent(claude, "claude", .idle)
        try agent(opencode, "opencode", .idle)
        let a = code("a.py"), b = code("b.py")
        showTray(to: claude)
        try board.stage(line(a, "a.py"))
        let staged = board.tray

        var escape = ComposerDraft(text: "!echo ")
        escape.insert(staged[0], at: nil)
        let (sent, remaining, reached) = try await send(escape, to: [claude])
        #expect(reached == [claude] && typed[claude] == ["!echo [1]"])
        #expect(!sent.takesMentions && board.tray == staged && remaining.tokens.map(\.id) == staged.map(\.id), "the tokens stay staged")
        #expect(board.composerPrompts[claude] == nil, "its hook drains nothing, so nothing waits for it")
        await #expect(throws: ApiRouter.Failure.self, "the router refuses mentions with one") {
            try await self.router.composerPrompt("!ls [1]", to: claude, on: self.board, mentions: staged, answer: false)
        }

        // The next prose takes both mentions, numbered as its text says.
        try board.stage(line(b, "b.py"))
        try await send(draft(["fix", "and"]), to: [claude])
        #expect(try await drain(claude, "[1] fix [2] and") == ["[1] a.py", "[2] b.py"])

        // omp skips `$…` too; Claude Code reads it as a prompt.
        try board.stage(line(a, "a.py"))
        var dollar = ComposerDraft(text: "$ ls ")
        dollar.insert(board.tray[0], at: nil)
        let (shell, _, _) = try await send(dollar, to: [omp])
        #expect(!shell.takesMentions && board.composerPrompts[omp] == nil)
        dollar.text = "$5 budget " + mark
        try await send(dollar, to: [claude])
        #expect(board.composerPrompts[claude]?.map(\.prompt) == ["$5 budget [1]"])
        #expect(try await drain(claude, "$5 budget [1]") == ["[1] a.py"])

        // omp's continue shortcuts never reach its drain: like any prompt without tokens they
        // leave nothing waiting.
        try await send(ComposerDraft(text: "c"), to: [omp])
        try await send(ComposerDraft(text: "."), to: [omp])
        #expect(board.composerPrompts[omp] == nil && typed[omp].map { Array($0.suffix(2)) } == ["c", "."])

        // opencode takes pasted `!…` and `/…` text as a prompt: its mentions go with it.
        showTray(to: opencode)
        try board.stage(line(a, "a.py"))
        var bang = ComposerDraft(text: "!x ")
        bang.insert(board.tray[0], at: nil)
        let (pasted, _, _) = try await send(bang, to: [opencode])
        #expect(pasted.takesMentions && typed[opencode] == ["!x [1]"] && board.tray.isEmpty)
        #expect(try await drain(opencode, "!x [1]") == ["[1] a.py"])
    }

    @Test func managedOmpComposerLeavesMentionsStagedForCommandsAndDrainsThemForProse() async throws {
        let managed = try terminal("managed", agent: false)
        try board.reportLifecycle(tile: managed, kind: "omp-managed", state: .idle, message: nil, seq: nil, source: nil,
                                  protocol: 4, lease: 1, terminalInput: true)
        router.terminalStatus = { _, _ in TerminalStatus(program: "bun tstack-v2") }
        showTray(to: managed)
        try board.stage(line(code("a.py"), "a.py"))
        let staged = board.tray

        let mention = String(decoding: try JSONEncoder().encode(staged[0]), as: UTF8.self)
        let refused = try await call("agent.prompt", #"{"target":"\#(managed)","text":"/model [1]","composer":true,"viewer":"vw_managed_test","staged":[\#(mention)]}"#)
        #expect(refused["error"]?["code"] == "invalid_params")
        for command in [" /model ", "!ls ", "$ ls "] {
            var draft = ComposerDraft(text: command)
            draft.insert(staged[0], at: nil)
            let (sent, _, _) = try await send(draft, to: [managed])
            #expect(!sent.takesMentions && board.tray == staged && board.composerPrompts[managed] == nil)
        }
        let (sent, _, _) = try await send(draft(["fix"]), to: [managed])
        #expect(sent.takesMentions)
        #expect(try await drain(managed, "[1] fix") == ["[1] a.py"])
        let sentTexts = typed[managed]
        let refusals: [(program: String?, code: JSONValue)] = [(nil, "unavailable"), ("vim", "conflict")]
        for (program, code) in refusals {
            router.terminalStatus = { _, _ in TerminalStatus(program: program) }
            let otherProgram = try await call("agent.prompt", #"{"target":"\#(managed)","text":"don't type here","composer":true}"#)
            #expect(otherProgram["error"]?["code"] == code)
            #expect(typed[managed] == sentTexts)
        }
    }

    @Test func peeksAndDrainsWithoutAPromptNeverTouchTheComposersPrompts() async throws {
        let alpha = try terminal("alpha")
        let a = code("a.py"), x = code("x.py")
        showTray(to: alpha)
        try board.stage(line(a, "a.py"))
        try await send(draft(["fix"]), to: [alpha])
        try await send(ComposerDraft(text: "go on"), to: [alpha])
        #expect(board.composerPrompts[alpha]?.count == 1, "a prompt without tokens leaves nothing waiting")
        try board.stage(line(x, "x.py"))
        let queued = board.composerPrompts[alpha]

        #expect(try await drain(alpha, nil, commit: false) == ["[1] x.py"], "a peek without the prompt (the CLI) sees the tray")
        #expect(board.composerPrompts[alpha] == queued, "and leaves the composer's prompts alone")
        #expect(try await drain(alpha, "[1] fix", commit: false) == ["[1] a.py"])
        #expect(try await drain(alpha, "[1] fix", commit: false) == ["[1] a.py"], "a peek holds the prompt's mentions until they are committed")

        // Hyper-V pastes the tray into the terminal, whatever waits for its prompts.
        let pasted = await board.drain(peek: true, caller: alpha)
        #expect(Self.rows(pasted.context) == ["[1] x.py"])
        board.commit(pasted.mentions.map(\.id), pastedInto: alpha)
        #expect(board.tray.isEmpty && board.composerPrompts[alpha] == queued)

        #expect(try await drain(alpha, "[1] fix") == ["[1] a.py"])
        try board.stage(line(x, "x.py"))
        #expect(try await drain(alpha, "go on") == ["[1] x.py"], "the prompt without tokens drains as any prompt")
        #expect(board.composerPrompts[alpha] == nil)
    }

    @Test func ompSteeringPromptsEachTakeTheirOwnMentions() async throws {
        let omp = try terminal("omp")
        let a = code("a.py"), b = code("b.py")
        showTray(to: omp)
        try agent(omp, "omp", .working)
        try board.stage(line(a, "a.py"))
        try await send(draft(["first"]), to: [omp])
        try board.stage(line(b, "b.py"))
        try await send(draft(["second"]), to: [omp])
        // omp peeks each steering prompt as it is submitted; the first isn't committed yet.
        #expect(try await drain(omp, "[1] first", commit: false) == ["[1] a.py"])
        #expect(try await drain(omp, "[1] second", commit: false) == ["[1] b.py"])
        #expect(board.composerPrompts[omp]?.count == 2)
    }

    @Test func aPromptItsAgentNeverDrainedReturnsItsMentionsToTheTray() async throws {
        let alpha = try terminal("alpha")
        let a = code("a.py"), b = code("b.py")
        showTray(to: alpha)
        var returned: [(ObjectID, [String])] = []
        board.onComposerMentionsReturned = { terminal, mentions in returned.append((terminal, mentions.map(\.label))) }

        try board.stage(line(a, "a.py"))
        try await send(draft(["fix"]), to: [alpha])
        #expect(board.tray.isEmpty)
        _ = try await call("agent.release", #"{"tile":"\#(alpha)","kind":"omp"}"#)
        #expect(board.tray.map(\.label) == ["a.py:1"] && board.composerPrompts[alpha] == nil, "released, its agent will never drain it")
        #expect(returned.map(\.0) == [alpha] && returned.map(\.1) == [["a.py:1"]])

        // A new agent in that terminal: its prompts take the tray, never the last agent's.
        try agent(alpha, "omp", .idle)
        try board.stage(line(b, "b.py"))
        try await send(draft(["one", "two"]), to: [alpha])
        board.terminalProgram(alpha, is: nil)
        #expect(board.tray.map(\.label) == ["a.py:1", "b.py:1"] && board.composerPrompts[alpha] == nil, "exited to the shell")

        try agent(alpha, "omp", .idle)
        try await send(draft(["one", "two"]), to: [alpha])
        board.expireComposerPrompts(now: Date().addingTimeInterval(ComposerPrompt.lifetime + 1))
        #expect(board.tray.map(\.label) == ["a.py:1", "b.py:1"] && board.composerPrompts[alpha] == nil, "nor after the safety cap")
        #expect(returned.count == 3)
    }

    @Test func aDialogAnswerLeavesNothingWaitingAndThePromptRightAfterKeepsItsMention() async throws {
        let claude = try terminal("claude")
        let a = code("a.py"), x = code("x.py")
        showTray(to: claude)
        try agent(claude, "claude", .blocked, "Allow?")
        try board.stage(line(a, "a.py"))
        let staged = board.tray

        #expect(try await call("agent.prompt", #"{"target":"\#(claude)","text":"2"}"#)["error"]?["code"] == .string("conflict"), "an agent can't answer for the user")
        var answer = ComposerDraft(text: "2 ")
        answer.insert(staged[0], at: nil)
        let (sent, remaining, _) = try await send(answer, to: [claude])
        #expect(!sent.takesMentions && typed[claude] == ["2 [1]"])
        #expect(remaining.tokens.map(\.id) == staged.map(\.id) && board.tray == staged, "the tokens stay staged for the next prompt")
        #expect(board.composerPrompts[claude] == nil, "the dialog takes the answer without any drain")

        // The call finishes and the user sends the next prompt at once.
        try agent(claude, "claude", .working)
        try await send(draft(["now the tests"]), to: [claude])
        try board.stage(line(x, "x.py"))
        #expect(try await drain(claude, "[1] now the tests") == ["[1] a.py"])
        #expect(board.tray.map(\.label) == ["x.py:1"])
    }

    @Test func aCodexAnswerAsAPromptTakesNothingAndThePromptAfterItKeepsItsOwn() async throws {
        let codex = try terminal("codex")
        let a = code("a.py"), b = code("b.py")
        showTray(to: codex)
        try agent(codex, "codex", .blocked, "Which color?")
        try board.stage(line(a, "a.py"))
        try await send(draft(["blue"]), to: [codex])
        #expect(board.composerPrompts[codex]?.map(\.answer) == [true] && board.tray.map(\.label) == ["a.py:1"])
        // Codex's answer arrives as a prompt, whose hook drains right after reporting working:
        // the drain takes nothing.
        #expect(typed[codex] == ["[1] blue"])
        #expect(try await drain(codex, "[1] blue").isEmpty, "the answer's drain takes nothing")
        try agent(codex, "codex", .working)
        #expect(board.tray.map(\.label) == ["a.py:1"] && board.composerPrompts[codex] == nil)

        // The composer prompt after it, queued mid-turn: its drain takes its own mention.
        try await send(draft(["use it"]), to: [codex])
        try board.stage(line(b, "b.py"))
        #expect(try await drain(codex, "[1] use it") == ["[1] a.py"], "the prompt after it keeps its mention")
        #expect(board.tray.map(\.label) == ["b.py:1"] && board.composerPrompts[codex] == nil)

        // An answer Codex takes in a dialog (an approval) never drains: once Codex is past the
        // question it goes, `answerGrace` later.
        try agent(codex, "codex", .blocked, "Run tests?")
        try await send(ComposerDraft(text: "yes"), to: [codex])
        try agent(codex, "codex", .working)
        board.expireComposerPrompts(now: Date().addingTimeInterval(ComposerPrompt.answerGrace / 2))
        #expect(board.composerPrompts[codex]?.count == 1, "a drain right after the report could still be the answer's")
        board.expireComposerPrompts(now: Date().addingTimeInterval(ComposerPrompt.answerGrace + 1))
        #expect(board.composerPrompts[codex] == nil)
    }

    @Test func mentionsComeBackWhenOnlyAnAnswerWentIn() async throws {
        let codex = try terminal("codex"), alpha = try terminal("alpha")
        let a = code("a.py")
        showTray(to: alpha)
        try agent(codex, "codex", .blocked, "Which color?")
        // Alpha's agent was working when easl last closed, and hasn't reported since: refused.
        _ = try board.update(alpha, props: .object(["lifecycle": .object(["state": .string("working"), "restored": .bool(true)])]), caller: alpha)
        try board.stage(line(a, "a.py"))

        let (sent, remaining, reached) = try await send(draft(["blue"]), to: [alpha, codex])
        #expect(sent.takesMentions && remaining.isEmpty && board.tray.isEmpty)
        #expect(reached == [codex] && typed[alpha] == nil)
        let settled = sent.settle(reached: reached, into: remaining, on: board)
        #expect(settled.sent && settled.mentionsReturned, "the answer went in; the mentions went nowhere")
        #expect(board.tray.map(\.label) == ["a.py:1"] && settled.draft.tokens.map(\.id) == board.tray.map(\.id))
        #expect(board.composerPrompts[alpha] == nil)
    }

    @Test func nothingTakenPutsTheDraftBackAheadOfWhatWasTypedSince() async throws {
        let alpha = try terminal("alpha")
        let a = code("a.py"), b = code("b.py")
        showTray(to: alpha)
        try board.stage(line(a, "a.py"))
        let begun = try #require(ComposerSend.begin(draft(["fix"]), targets: [alpha], on: board))
        #expect(board.tray.isEmpty)

        // While it goes in, the user Hyper-clicks b and types: the next draft's.
        try board.stage(line(b, "b.py"))
        var current = begun.remaining
        _ = ComposerSync.trayChanged(&current, caret: nil, on: board)
        current.text += "and this"
        router.submitToTerminal = { _, _, _ in false }
        let delivery = try #require(begun.send.deliveries.first)
        await #expect(throws: ApiRouter.Failure.self) {
            try await self.router.composerPrompt(begun.send.draft.prompt, to: alpha, on: self.board, mentions: delivery.mentions, answer: false)
        }
        #expect(board.composerPrompts[alpha] == nil, "a prompt that never went in leaves nothing queued")

        let settled = begun.send.settle(reached: [], into: current, on: board)
        #expect(!settled.sent && settled.draft.prompt == "[1] fix [2] and this")
        #expect(board.tray.map(\.id) == settled.draft.tokens.map(\.id), "both tokens staged, in their order")
        #expect(board.tray.map(\.label) == ["a.py:1", "b.py:1"])
    }

    @Test func aDraftStillGoingOutWhenTheAppQuitComesBack() async throws {
        let alpha = try terminal("alpha")
        let a = code("a.py")
        showTray(to: alpha)
        try board.stage(line(a, "a.py"))
        let begun = try #require(ComposerSend.begin(draft(["fix"]), targets: [alpha], on: board))
        var state = ComposerState(draft: begun.remaining)
        state.sending(begun.send.draft)
        state.draft = ComposerDraft(text: "later")
        // Quit before the text went in: saved, read back on the next launch.
        var relaunched = try JSONDecoder().decode(ComposerState.self, from: JSONEncoder().encode(state))
        relaunched.recoverOutgoing(on: board)
        #expect(relaunched.draft.prompt == "[1] fix later" && relaunched.outgoing.isEmpty)
        #expect(board.tray.map(\.label) == ["a.py:1"] && relaunched.draft.tokens.map(\.id) == board.tray.map(\.id))

        // One that went in is history, not a draft to restore.
        state.reached(begun.send.draft)
        #expect(state.outgoing.isEmpty && state.history == [begun.send.draft])
    }

    @Test func aTerminalWithoutAnIntegrationGetsTheContextAheadOfTheText() async throws {
        let shell = try terminal("zsh", agent: false)
        let a = code("a.py")
        try board.stage(line(a, "a.py"))
        let (sent, _, _) = try await send(draft(["why?"]), to: [shell, shell])
        #expect(sent.deliveries.count == 1, "a target listed twice gets the text once")
        let text = try #require(typed[shell]?.first)
        #expect(typed[shell]?.count == 1)
        #expect(text.hasPrefix("<canvas-mentions board=\"\(board.id)\"") && text.contains("[1] code a.py:1-1") && text.hasSuffix("</canvas-mentions>\n[1] why?"))
        #expect(board.composerPrompts[shell] == nil, "nothing there drains")
    }

    @Test func aRemoteComposerQueuesItsOwnCopiesAndSubmitsTheOriginalIds() async throws {
        let alpha = try terminal("alpha"), beta = try terminal("beta")
        let a = code("a.py"), b = code("b.py")
        let first = try board.stage(line(a, "a.py"))
        let second = try board.stage(line(b, "b.py"))
        var events: [ComposerNotice] = []
        board.onEvent = { event in
            if case .composer(let notice) = event { events.append(notice) }
        }
        board.queueComposerPrompt("[1] one [2] two", to: alpha, mentions: [first, second], viewer: "vw_viewer01")
        board.queueComposerPrompt("[1] one [2] two", to: beta, mentions: [first, second], viewer: "vw_viewer02")
        board.withdraw([first.id, second.id])
        #expect(try await drain(alpha, "[1] one [2] two") == ["[1] a.py", "[2] b.py"])
        let submitted = try #require(events.first)
        #expect(events.count == 1 && submitted.kind == .submitted)
        #expect(submitted.viewer == "vw_viewer01" && submitted.terminal == alpha && submitted.ids == [first.id, second.id])
        #expect(try await drain(alpha, "[1] one [2] two") == [])
        #expect(try await drain(beta, "[1] one [2] two") == ["[1] a.py", "[2] b.py"])
        #expect(events.last?.viewer == "vw_viewer02")
        #expect(board.tray.isEmpty)
    }

    @Test func documentedRFC3339StagedMentionsCanBeSubmitted() async throws {
        let alpha = try terminal("alpha")
        let staged = try board.stage(line(code("a.py"), "a.py"))
        var fields = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(staged)) as? [String: Any])
        fields["stagedAt"] = "2026-10-17T22:14:00.123Z"
        let encoded = String(decoding: try JSONSerialization.data(withJSONObject: fields), as: UTF8.self)
        let response = try await call("agent.prompt", #"{"target":"\#(alpha)","text":"inspect [1]","composer":true,"viewer":"vw_viewer01","staged":[\#(encoded)]}"#)
        #expect(response["ok"] == .bool(true))
        board.withdraw([staged.id])
        #expect(try await drain(alpha, "inspect [1]") == ["[1] a.py"])
        #expect(board.tray.isEmpty)
    }

    @Test func closingReturnsRemoteMentionsBeforeClosedAndReopenRetainsTheirReceipt() async throws {
        let alpha = try terminal("alpha")
        let staged = try board.stage(line(code("a.py"), "a.py"))
        board.queueComposerPrompt("inspect [1]", to: alpha, mentions: [staged], viewer: "vw_viewer01")
        board.withdraw([staged.id])
        let subscriber = try LineClient(path: dir.appendingPathComponent("s").path)
        subscriber.send(#"{"id":"sub","method":"events.subscribe","params":{"board":"\#(board.id)","events":["composer.returned","board.closed"]}}"#)
        #expect(try await subscriber.next()["ok"] == .bool(true))
        try await registry.close(board.id)
        let returned = try await subscriber.next()
        let closed = try await subscriber.next()
        #expect(returned["event"]?.string == "composer.returned")
        #expect(returned["data"]?["ids"]?.array == [.string(staged.id)])
        #expect(closed["event"]?.string == "board.closed")
        let reopened = try await registry.open(root: board.root)
        let manifest = try await call("board.get", #"{"board":"\#(reopened.id)","viewer":"vw_viewer01"}"#)
        let receipt = try #require(manifest["result"]?["composerReceipts"]?.array?.first)
        #expect(receipt["receipt"] == returned["data"]?["receipt"])
        #expect(reopened.composerPrompts.isEmpty && reopened.tray.isEmpty)
    }

    @Test func anUnrelatedDrainAndADrainWithoutAPromptLeaveTheQueue() async throws {
        let alpha = try terminal("alpha")
        let a = code("a.py")
        let staged = try board.stage(line(a, "a.py"))
        board.queueComposerPrompt("fix the parser", to: alpha, mentions: [staged], viewer: "vw_viewer01")
        try board.unstage(staged.id)
        try board.stage(line(code("x.py"), "x.py"))
        #expect(try await drain(alpha, "ship the widget") == ["[1] x.py"])
        #expect(board.composerPrompts[alpha]?.count == 1)
        #expect(try await drain(alpha, nil) == [])
        #expect(board.composerPrompts[alpha]?.count == 1)
        #expect(try await drain(alpha, "Please fix the parser now") == ["[1] a.py"])
    }

    @Test func unicodeFoldAndShortTextFollowTheClaimRule() async throws {
        let alpha = try terminal("alpha")
        let a = code("a.py")
        let staged = try board.stage(line(a, "a.py"))
        board.queueComposerPrompt("Café [1]", to: alpha, mentions: [staged], viewer: "vw_viewer01")
        try board.unstage(staged.id)
        try board.stage(line(code("x.py"), "x.py"))
        #expect(try await drain(alpha, "CAFÉ [1]") == ["[1] a.py"])
        #expect(board.tray.map(\.label) == ["x.py:1"])
        let short = try board.stage(line(a, "a.py"))
        board.queueComposerPrompt("Ab", to: alpha, mentions: [short], viewer: "vw_viewer01")
        #expect(try await drain(alpha, "abacus") == ["[1] x.py", "[2] a.py"])
        #expect(board.composerPrompts[alpha]?.map(\.folded) == ["ab"])
        #expect(try await drain(alpha, "AB") == ["[1] a.py"])
    }

    @Test func aPeekHoldsThePromptUntilCommit() async throws {
        let alpha = try terminal("alpha")
        let staged = try board.stage(line(code("a.py"), "a.py"))
        board.queueComposerPrompt("fix it", to: alpha, mentions: [staged], viewer: "vw_viewer01")
        #expect(try await drain(alpha, "fix it", commit: false) == ["[1] a.py"])
        #expect(try await drain(alpha, "fix it", commit: false) == ["[1] a.py"])
        #expect(board.composerPrompts[alpha]?.count == 1)
        #expect(try await drain(alpha, "fix it") == ["[1] a.py"])
        #expect(board.composerPrompts[alpha] == nil)
    }

    @Test func releaseExitAndExpiryReturnOriginIdsNotTheHostTray() async throws {
        let alpha = try terminal("alpha")
        let staged = try board.stage(line(code("a.py"), "a.py"))
        var returned: [[String]] = []
        board.onEvent = { event in
            if case .composer(let notice) = event, notice.kind == .returned { returned.append(notice.ids) }
        }
        board.onComposerMentionsReturned = { _, _ in returned.append(["tray"]) }
        board.queueComposerPrompt("hold", to: alpha, mentions: [staged], viewer: "vw_viewer01")
        try board.releaseAgent(tile: alpha)
        #expect(returned == [[staged.id]])
        #expect(board.tray.map(\.id) == [staged.id])

        try agent(alpha, "omp", .idle)
        board.queueComposerPrompt("again", to: alpha, mentions: [staged], viewer: "vw_viewer01")
        board.terminalProgram(alpha, is: nil)
        #expect(returned == [[staged.id], [staged.id]])

        try agent(alpha, "omp", .idle)
        board.queueComposerPrompt("later", to: alpha, mentions: [staged], viewer: "vw_viewer01")
        board.expireComposerPrompts(now: Date().addingTimeInterval(ComposerPrompt.lifetime + 1))
        #expect(returned.last == [staged.id])
        #expect(board.composerPrompts[alpha] == nil)
    }

    @Test func aFailedDeleteNeitherLosesNorReturnsTheQueue() throws {
        let alpha = try terminal("alpha")
        let note = board.create(type: .note, props: .object(["markdown": "n"]))
        let staged = try board.stage(.object(note.id))
        board.queueComposerPrompt("keep", to: alpha, mentions: [staged], viewer: "vw_viewer01")
        var events = 0
        board.onEvent = { event in
            if case .composer = event { events += 1 }
        }
        #expect(throws: BoardError.self) {
            try board.atomically {
                try board.delete(alpha)
                throw BoardError.conflict("stop")
            }
        }
        #expect(events == 0)
        #expect(board.composerPrompts[alpha]?.count == 1)
        #expect(board.objects[alpha] != nil)
    }

    @Test func onlyCommittedReturnsAreRecoverableFromTheBoardSnapshot() async throws {
        let alpha = try terminal("alpha")
        let staged = try board.stage(line(code("a.py"), "a.py"))
        board.queueComposerPrompt("keep", to: alpha, mentions: [staged], viewer: "vw_viewer01")
        var live: [ComposerNotice] = []
        board.onEvent = { event in
            if case .composer(let notice) = event { live.append(notice) }
        }
        #expect(throws: BoardError.self) {
            try board.atomically {
                try board.delete(alpha)
                throw BoardError.conflict("rollback")
            }
        }
        let before = try await call("board.get", #"{"board":"\#(board.id)","viewer":"vw_viewer01"}"#)
        #expect(before["result"]?["composerReceipts"] == nil)
        #expect(board.composerPrompts[alpha]?.first?.origins == [staged.id])
        try board.delete(alpha)
        let notice = try #require(live.first)
        let after = try await call("board.get", #"{"board":"\#(board.id)","viewer":"vw_viewer01"}"#)
        let recovered = try #require(after["result"]?["composerReceipts"]?.array?.first)
        #expect(recovered["receipt"]?.string == notice.receipt)
        #expect(recovered["event"] == "composer.returned")
        #expect(recovered["viewer"] == "vw_viewer01")
        #expect(recovered["terminal"]?.string == alpha)
        #expect(recovered["ids"]?.array == [.string(staged.id)])
        #expect(recovered.object?.keys.sorted() == ["event", "ids", "receipt", "terminal", "viewer"])
        #expect(live.count == 1)
    }

    @Test func aPartialCommitThenReleaseReturnsOnlyTheRemainder() async throws {
        let alpha = try terminal("alpha")
        let first = try board.stage(line(code("a.py"), "a.py"))
        let second = try board.stage(line(code("b.py"), "b.py"))
        board.queueComposerPrompt("both", to: alpha, mentions: [first, second], viewer: "vw_viewer01")
        let copies = try #require(board.composerPrompts[alpha]?.first?.mentions)
        board.commit([copies[0].id], pastedInto: alpha)
        var returned: [String] = []
        board.onEvent = { event in
            if case .composer(let notice) = event, notice.kind == .returned { returned = notice.ids }
        }
        try board.releaseAgent(tile: alpha)
        #expect(returned == [second.id])
    }

    @Test func deletingATargetReturnsThatOrigin() throws {
        let alpha = try terminal("alpha")
        let note = board.create(type: .note, props: .object(["markdown": "n"]))
        let staged = try board.stage(.object(note.id))
        board.queueComposerPrompt("look", to: alpha, mentions: [staged], viewer: "vw_viewer01")
        var returned: [String] = []
        board.onEvent = { event in
            if case .composer(let notice) = event, notice.kind == .returned { returned = notice.ids }
        }
        try board.delete(note.id)
        #expect(returned == [staged.id])
        #expect(board.composerPrompts[alpha]?.first?.mentions.isEmpty == true)
    }

    @Test func aFailedForwardWithdrawsWithoutAnEvent() throws {
        let alpha = try terminal("alpha")
        let staged = try board.stage(line(code("a.py"), "a.py"))
        let id = board.queueComposerPrompt("nope", to: alpha, mentions: [staged], viewer: "vw_viewer01")
        var events = 0
        board.onEvent = { event in
            if case .composer = event { events += 1 }
        }
        board.withdrawComposerPrompt(id)
        #expect(events == 0)
        #expect(board.composerPrompts[alpha] == nil)
    }

    @Test func anAnswerClaimSubmitsWithoutMentionIds() async throws {
        let codex = try terminal("codex")
        try agent(codex, "codex", .blocked)
        var submitted: [[String]] = []
        board.onEvent = { event in
            if case .composer(let notice) = event, notice.kind == .submitted { submitted.append(notice.ids) }
        }
        board.queueComposerPrompt("yes", to: codex, mentions: [], answer: true, viewer: "vw_viewer01")
        #expect(try await drain(codex, "yes", commit: false) == [])
        #expect(submitted == [[]])
        #expect(board.composerPrompts[codex] == nil)
    }

    @Test func staleSeenKeepsANewerMarkerAndAMismatchedRevision() throws {
        let alpha = try terminal("alpha")
        let note = board.create(type: .note, props: .object(["markdown": "n"]))
        let first = try board.raiseAttention(note.id, message: "old", caller: alpha)
        let stale = first.marker.seenMarker
        let second = try board.raiseAttention(note.id, message: "new", caller: alpha)
        let kept = board.seen(note.id, rev: nil, marker: stale)
        #expect(kept.cleared == false)
        #expect(board.attention[note.id]?.stamp == second.marker.stamp)
        let cleared = board.seen(note.id, rev: nil, marker: second.marker.seenMarker)
        #expect(cleared.cleared == true)
        #expect(board.attention[note.id] == nil)
        try board.reportLifecycle(tile: alpha, kind: "omp", state: .idle, message: nil, seq: 2, source: nil)
        let rev = try #require(board.objects[alpha]?.rev)
        #expect(board.seen(alpha, rev: rev - 1, marker: nil).seen == false)
        #expect(board.seen(alpha, rev: rev, marker: nil).seen == true)
    }
}
