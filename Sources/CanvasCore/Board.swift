import Foundation

public enum BoardError: Error, Equatable {
    case notFound(String)
    case conflict(String)
    case invalidParams(String)
}

public enum BoardEvent: Sendable {
    case objectCreated(CanvasObject)
    case objectUpdated(CanvasObject)
    case objectDeleted(ObjectID)
    case trayChanged([Mention])
    case agentLifecycle(tile: ObjectID, lifecycle: JSONValue)
    case followUpdated(tile: ObjectID, follow: ObjectID)
    /// A marker raised or replaced (`attention`), or removed (nil).
    case attentionChanged(object: ObjectID, attention: Attention?)
    case composer(ComposerNotice)

    public var name: String {
        switch self {
        case .objectCreated: "object.created"
        case .objectUpdated: "object.updated"
        case .objectDeleted: "object.deleted"
        case .trayChanged: "tray.changed"
        case .agentLifecycle: "agent.lifecycle"
        case .followUpdated: "follow.updated"
        case .attentionChanged: "attention.changed"
        case .composer(let notice): notice.kind.rawValue
        }
    }
    public var data: JSONValue {
        switch self {
        case .objectCreated(let object), .objectUpdated(let object):
            JSONValue(object)
        case .objectDeleted(let id):
            .object(["id": .string(id)])
        case .trayChanged(let mentions):
            .object(["mentions": (try? JSONValue.encode(mentions)) ?? .array([])])
        case .agentLifecycle(let tile, let lifecycle):
            .object(["tile": .string(tile), "lifecycle": lifecycle])
        case .followUpdated(let tile, let follow):
            .object(["tile": .string(tile), "follow": .string(follow)])
        case .attentionChanged(let id, let attention):
            attention?.json ?? .object(["id": .string(id), "active": .bool(false)])
        case .composer(let notice): notice.json
        }
    }
}

/// Serializable board state; what BoardStore persists.
public struct BoardSnapshot: Codable, Sendable {
    /// On-disk format (`Board.format`); absent in boards saved before tile frames included the
    /// title bar (format 1).
    public var format: Int?
    public var id: BoardID
    public var root: String
    public var revision: Int
    public var objects: [CanvasObject]
    /// Staged mentions survive quit and rebuild; optional so older board files still load.
    public var tray: [Mention]?
    /// Attention markers the user hasn't seen yet; optional so older board files still load.
    public var attention: [Attention]?
    /// What the prompt target rule remembers (`PromptTarget.State`); optional so older board
    /// files still load.
    public var promptTarget: PromptTarget.State?
    /// Each terminal's last answer and the error its last turn ended on (`Board.finalAnswers`,
    /// `Board.turnErrors`), and the highest lifecycle `seq` accepted per "tile|source", so
    /// `agent.read` `final` and the staleness rule survive a restart; optional so older board
    /// files still load.
    public var finalAnswers: [ObjectID: String]?
    public var turnErrors: [ObjectID: String]?
    public var lifecycleSeq: [String: Int]?
    /// The repository this board is for and the worktrees it has seen (RepoBoards.swift); absent
    /// on a board for a directory outside git, and on boards saved before boards were per
    /// repository (legacy boards, `RepoBoardMigration`).
    public var repo: RepoRecord?
    /// Old names of renamed terminals that still address them (`Board.aliases`); optional so
    /// older board files still load.
    public var aliases: [String: ObjectID]?
    /// Peer messages their integrations haven't acked yet (`Board.messages`); optional so older
    /// board files still load.
    public var messages: [ObjectID: [AgentMessage]]?
    /// Page messages (`canvasKit.send`), outside `messages` so a 0.3.2 app skips the key instead
    /// of reading a page payload as a user script. Optional so older board files still load.
    public var htmlMessages: [ObjectID: [AgentMessage]]? = nil
    /// Terminals whose relaunched agent (agent.restart) hasn't reported yet
    /// (`Board.relaunchedAgents`); optional so older board files still load.
    public var relaunchedAgents: [ObjectID]?

    mutating func migrateFormat() {
        let previous = format ?? 1
        guard previous < Board.format else { return }
        if previous < 2 {
            for index in objects.indices where RenderMath.isTile(objects[index].type) {
                objects[index].frame.h += RenderMath.tileTitleHeight
            }
        }
        if previous < 3 {
            func tier(_ type: ObjectType) -> Int {
                if type == .group { return 0 }
                return RenderMath.isTile(type) ? 1 : 2
            }
            objects.sort {
                let a = tier($0.type), b = tier($1.type)
                if a != b { return a < b }
                return $0.z == $1.z ? $0.id < $1.id : $0.z < $1.z
            }
            for index in objects.indices { objects[index].z = Double(index + 1) }
        }
        format = Board.format
    }
}

/// One canvas: all objects for one root directory, the selection tray, and agent lifecycle.
/// Main-actor only; the socket server and UI both mutate it through these methods.
@MainActor
public final class Board {
    public let id: BoardID
    public let root: URL
    public private(set) var objects: [ObjectID: CanvasObject] = [:]
    public private(set) var revision = 0
    public private(set) var tray: [Mention] = []
    /// Mentions that left the tray with a prompt (`drain`) or Hyper-V (`commit`) since the board
    /// opened, never by unstaging or a delete; in memory only (Help › Get Started's last step).
    public private(set) var delivered = 0
    /// Unseen attention markers by object (see Attention.swift).
    public internal(set) var attention: [ObjectID: Attention] = [:]
    /// The repository this board is for (RepoBoards.swift); nil outside git. Saved with the board.
    public internal(set) var repo: RepoRecord?
    /// The worktree the board was last opened from when that isn't the main checkout (in memory):
    /// New Terminal starts there, the window names it (RepoBoards.swift).
    public internal(set) var workingWorktree: GitWorktree?
    /// What the prompt target rule remembers; saved with the board, so the tray targets the
    /// same terminal after a restart. Set by the board's window.
    public var promptTarget = PromptTarget.State() {
        didSet { if promptTarget != oldValue { onChange?() } }
    }
    /// Mentions agents attached to their `agent.prompt` for each terminal, waiting for its next
    /// drained prompt (Handoff.swift); in memory only.
    public internal(set) var handoffs: [ObjectID: [Handoff]] = [:]
    /// The composer's prompts to each terminal, oldest first, each waiting for the drain of the
    /// text it typed (`queueComposerPrompt`, Composer.swift); in memory only.
    public internal(set) var composerPrompts: [ObjectID: [ComposerPrompt]] = [:]
    var composerNotices: [ComposerNotice] = []
    public internal(set) var composerReceipts: [ComposerNotice] = []
    var seenForwarded: [ObjectID: Int] = [:]
    public var onComposerMentionsReturned: ((ObjectID, [Mention]) -> Void)?
    /// Each terminal's last answer: the final assistant message of its agent's last finished
    /// turn, as its integration reported it with `idle` (`agent.read` `final`). A new turn clears
    /// it; saved with the board.
    public internal(set) var finalAnswers: [ObjectID: String] = [:]
    /// An unsettled assistant response (an API error, an abort, the output limit): a reported
    /// final answer may be cut off. Explicit success clears it for outcome-aware integrations;
    /// a new turn clears it for legacy integrations. Saved with the board.
    public internal(set) var turnErrors: [ObjectID: String] = [:]
    /// Names terminals had before a rename, each still addressing its terminal (AgentAddress)
    /// until another terminal on this board takes it; saved with the board.
    public internal(set) var aliases: [String: ObjectID] = [:]
    /// Out-of-band messages queued for each terminal, oldest first, until its integration acks
    /// them (AgentMessages.swift); saved with the board.
    public internal(set) var messages: [ObjectID: [AgentMessage]] = [:]
    /// Page messages waiting for each terminal (`htmlMessages` in the board file). Not part of
    /// `messages`: a bounce of that queue would notify the page as the user.
    public internal(set) var htmlMessages: [ObjectID: [AgentMessage]] = [:]
    var htmlSendRate = HtmlSendRateBook()
    /// Each terminal's agent session generation (`agentSession(of:)`); in memory: what a restart
    /// keeps queued belongs to the session there now.
    var agentSessions: [ObjectID: Int] = [:]
    let terminalSessionBoard = UUID()
    var terminalSessionStates: [ObjectID: TerminalSessionState] = [:]
    /// Terminals whose message-taking integration died without its release (`agentExited`); in memory.
    var exitedAgents: Set<ObjectID> = []
    /// Terminals whose agent agent.restart relaunched (`restartedAgent`) and that no agent has
    /// reported in since; saved with the board, so a reopened board still knows it. A release
    /// meanwhile is the killed agent's, sent as it exits after its session is gone, and leaves the
    /// record the relaunch runs with (`releaseAgent`); agent.wait waits for the relaunched agent's
    /// first report, whatever the tile shows meanwhile (`awaitsRelaunchedAgent`).
    var relaunchedAgents: Set<ObjectID> = []
    /// Terminals agent.restart is killing and relaunching (`agentRestartBegan`) and hasn't recorded
    /// the relaunch of yet, each with whether its agent released meanwhile; in memory. That release
    /// waits: the relaunch's record replaces it, a restart ending without one applies it
    /// (`agentRestartEnded`), so what the tile shows doesn't flicker through a release.
    var restartingAgents: [ObjectID: Bool] = [:]
    /// Messages bounced in the open step, handed on when it closes (`flushBounces`).
    var bouncing: [MessageBounce] = []
    /// Messages whose receiver's agent session ended before its integration took them: the
    /// registry's router sends them back or logs them (`ApiRouter.bounce`).
    public var onMessagesBounced: ((MessageBounce) -> Void)?
    /// A message reached `terminal`'s queue: the registry's router hands it to a waiting
    /// `agent.inbox` long poll (`ApiRouter.serveInbox`).
    public var onMessageQueued: ((ObjectID) -> Void)?

    /// Board revision at which each object last changed (for `board.get since`).
    private var changedAt: [ObjectID: Int] = [:]
    /// Who holds each `props.key` (`Board+Keys.swift`), kept with `objects` wherever it changes
    /// (commit, delete, load), so undo, redo, and a failed batch's rollback leave it exact. A set,
    /// so a board file that holds one key twice (edited by hand) still loads and says so on lookup.
    private(set) var keyHolders: [String: Set<ObjectID>] = [:]
    /// Terminal tiles the user has seen since their agent last reported `working` (or, reporting
    /// by notification, last notified: `NotifyingAgent`).
    var seenSinceWorking: Set<ObjectID> = []
    /// Highest accepted lifecycle seq per "tile|source"; saved with the board, so a report
    /// replayed after a restart (`AgentReportSpool`) that is older than one already applied is
    /// dropped like any stale report.
    var lifecycleSeq: [String: Int] = [:]
    /// Tool calls each terminal's agent waits on the user to approve, oldest first, with the
    /// blocker message each was reported with (`reportLifecycle` `call`).
    private var pendingApprovals: [ObjectID: [(call: String, message: String?)]] = [:]
    /// Highest `rev` ever issued per object, kept across deletes so an object brought back by
    /// undo/redo never reuses a revision a stale writer might still hold.
    private var revHighWater: [ObjectID: Int] = [:]
    /// While an atomic step runs, every change shares this one board revision.
    private var pinnedRevision: Int?
    /// Per terminal, the code tile its last ⌘-click opened or re-aimed and that tile's `rev`
    /// then (`openCode`); in memory only.
    var codePreviews: [ObjectID: (tile: ObjectID, rev: Int)] = [:]
    var expiryTimer: DispatchSourceTimer?
    var expiryDeadline: Date?
    /// Objects the load published without stored anchors git has yet to check, with what they
    /// had (`BoardAnchorScrub`); empty once it has.
    var heldAnchors: [ObjectID: BoardAnchorScrub.Held] = [:]
    /// That check, through to what the store writes for it (`BoardStore`).
    var anchorScrub: Task<Void, Never>?
    /// The `archiveAfter` a new question that names none gets (`questionToCreate`): its host's
    /// setting, given by the registry that opened it (`BoardRegistry.open`); in memory, never saved.
    var defaultQuestionArchiveAfter = QuestionSpec.defaultArchiveAfter
    var endingSessions: Set<ObjectID> = []
    public private(set) var isClosed = false

    deinit { expiryTimer?.cancel() }

    func deactivate() {
        isClosed = true
        terminalSessionStates = [:]
        expiryTimer?.cancel()
        expiryTimer = nil
        expiryDeadline = nil
        anchorScrub?.cancel()
        onChange = nil
        onEvent = nil
        onTerminalsEnded = nil
        onMessagesBounced = nil
        onMessageQueued = nil
        viewport = { nil }
        arrowPath = nil
        settleArrows = nil
        settledRouting = nil
        pageElements = nil
        terminalLabel = nil
        terminalScreen = nil
        terminalBlockIndex = nil
        onHostRekey = nil
    }

    public var onEvent: ((BoardEvent) -> Void)?
    /// Content changes by anyone, for ⌘Z; see UndoHistory.
    public let history = UndoHistory()
    var viewerHistories = ViewerHistories()
    /// Who did what, for `board.history` (in memory; see ActivityLog).
    public let activity = ActivityLog()
    /// Set while a change's own entry is written by its caller (follow re-aims).
    private var activityMuted = false
    /// "undo"/"redo" while one replays, so its changes are logged as such, credited to `replayActor`.
    var replayVerb: String?
    var replayActor: ActivityActor = .user
    /// Cascade entries logged in `cascadeRevision`, per object: a later cascade on the same
    /// object in the same revision amends that entry (see `log`).
    private var cascades: [ObjectID: (seq: Int, actor: ActivityActor, before: CanvasObject)] = [:]
    private var cascadeRevision = -1
    /// While positive, group re-fits wait in `pendingRefits` for the end of the outermost
    /// `deferringRefits` (see Groups.swift).
    var refitDeferral = 0
    var pendingRefits: [(member: ObjectID, actor: ActivityActor, caller: ObjectID?)] = []
    /// Called after any persisted change; BoardStore debounces saves.
    public var onChange: (() -> Void)?
    /// The canvas rect the board's window shows (canvas coordinates); nil without a window.
    /// Placement prefers slots inside it.
    public var viewport: () -> Frame? = { nil }
    /// The directory each terminal works in, as the app last read it (`terminalWorks(_:in:)`).
    var workingDirectories: [ObjectID: String] = [:]
    /// An arrow's routed line as currently drawn (canvas coordinates, at least two points), so
    /// deleting what it points at keeps its end exactly where the user saw it and its reported
    /// frame is what is drawn. Without it, routes come from object frames.
    public var arrowPath: ((ObjectID) -> [CGPoint]?)?
    /// Routes what the drawing layer has pending (its `avoid` re-route, which otherwise runs once
    /// per burst of changes, before the next frame), so `arrowPath` answers with what is drawn.
    /// `reported` calls it outside an open step: a batch reports its arrows once its step closes,
    /// routing them once, not once per op. Set by the app.
    public var settleArrows: (() -> Void)?
    /// The drawing layer's last routing of the board (`ConnectorRouter.Result`, canvas
    /// coordinates), which `geometry` routes on from, so layout math keeps the routes drawn for
    /// what hasn't changed since. Set by the app.
    public var settledRouting: (() -> ConnectorRouter.Result?)?
    /// The page elements under a canvas rect of a browser or HTML tile, for mentions of shapes
    /// drawn on it; nil when the page can't answer quickly (not loaded, not live). Set by the app.
    public var pageElements: (@MainActor (ObjectID, CGRect) async -> PageElements?)?
    /// A terminal tile's name as its header shows it (its `props.name`, else the program running
    /// in it and the title that program set), for mentions; nil without a window. Set by the app.
    public var terminalLabel: (@MainActor (ObjectID) -> String?)?
    /// What a mention of the whole terminal quotes: the rows its view shows (soft-wrapped rows
    /// joined), `scrolledBack` rows above its live screen while the user scrolled back, else its
    /// current screen (0); nil when its session isn't running. Set by the app.
    public var terminalScreen: (@MainActor (ObjectID) async -> (text: String, scrolledBack: Int)?)?
    /// Which of a terminal tile's finished commands `command` is now, from the newest (-1, as
    /// `agent.read` `block` counts), for a mention of its block; nil when `agent.read` can't read
    /// that block (older than easl's attach, cleared, trimmed from the scrollback). Set by the app.
    public var terminalBlockIndex: (@MainActor (ObjectID, TerminalCommand) -> Int?)?
    /// Terminal tiles that left the board for good, once the step that removed them is over:
    /// deleted by anyone (API, batch, UI, redo of a delete, undo of a create), as they last were
    /// (a hosted one's `host` says where its session is). A terminal a failed batch deleted and
    /// put back never counts. The app ends their sessions.
    public var onTerminalsEnded: (([CanvasObject]) -> Void)?
    /// Terminals deleted in the open step; checked against `objects` when it closes.
    private var removedTerminals: [CanvasObject] = []
    /// A board another easl hosts, mirrored by `BoardMirror` (docs/design.md "Client mode"): its
    /// objects change by what the host says, and the user's creates, updates and deletes are
    /// previews here that go to `host`.
    public let isRemote: Bool
    /// Where a remote board's writes go.
    weak var host: BoardHost?
    /// Why the user's undos and restacks on a remote board can't reach its host (an easl too old
    /// to keep this viewer's history); nil when they can, and on a board of this app's own.
    public var hostHistoryUnavailable: String? { isRemote ? host?.historyUnavailable : nil }
    /// A remote board's provisional object (first) is about to become the host's (second):
    /// whoever shows it carries what the user had going on it (`rekeyHost`).
    public var onHostRekey: ((_ provisional: ObjectID, _ host: ObjectID) -> Void)?
    /// How deep the user's write calls are nested on a remote board: only the outermost one goes
    /// to the host (its cascades, a group re-fit or an arrow detaching, are the host's to make).
    private var hostWriteDepth = 0
    /// Browser pages on Mac-hosted boards execute on that host, including imported objects.
    public var hostMachine: DrawingMachine? {
        didSet {
            guard !isRemote, let hostMachine else { return }
            for object in objects.values.sorted(by: { $0.id < $1.id }) where object.type == .browser && DrawingMachine(object.props)?.id != hostMachine.id {
                commitBookkeeping(object, props: .object(["drawingMachine": hostMachine.json]))
            }
        }
    }

    public init(id: BoardID, root: URL) {
        self.id = id
        self.root = root
        isRemote = false
    }

    /// An empty remote board (`BoardMirror` fills it with `applyHost`).
    init(remote id: BoardID, root: URL, host: BoardHost?) {
        self.id = id
        self.root = root
        isRemote = true
        self.host = host
    }

    /// Board format written by `snapshot`. 2 includes tile title bars in frames.
    /// 3 stores tiles and drawings in one z order instead of separate visual tiers.
    nonisolated public static let format = 3

    public init(snapshot: BoardSnapshot) {
        var snapshot = snapshot
        snapshot.migrateFormat()
        id = snapshot.id
        root = URL(fileURLWithPath: snapshot.root)
        isRemote = false
        revision = snapshot.revision
        // `props.scale` became a tile's content `zoom` (frame kept) and a text shape's `textSize`.
        for var object in snapshot.objects.map(ObjectZoom.migrated) {
            object = QuestionSpec.normalized(object)
            // Groups were labelled by `name` before they became titled regions.
            if object.type == .group, var props = object.props.object, let name = props.removeValue(forKey: "name") {
                if props["title"] == nil { props["title"] = name }
                object.props = .object(props)
            }
            // A terminal saved `working` or `blocked` said so before easl last closed: until its
            // agent reports again (live, or a spooled report replayed), that is only what it was.
            if let lifecycle = Self.restoredLifecycle(object) {
                object.props = object.props.merging(.object(["lifecycle": lifecycle]))
            }
            objects[object.id] = object
            changedAt[object.id] = snapshot.revision
            if let key = Self.key(object.props) { keyHolders[key, default: []].insert(object.id) }
        }
        // Group frames follow their members (older boards stored placeholders); nested groups
        // settle within a few passes.
        for _ in 0..<8 {
            var changed = false
            for group in objects.values where group.type == .group {
                guard let frame = fittedFrame(ofGroup: group), frame != group.frame else { continue }
                objects[group.id]?.frame = frame
                changed = true
            }
            if !changed { break }
        }
        tray = (snapshot.tray ?? []).filter { $0.target.objectIDs.allSatisfy { objects[$0] != nil } }
        for marker in snapshot.attention ?? [] where objects[marker.object] != nil { attention[marker.object] = marker }
        promptTarget = snapshot.promptTarget ?? PromptTarget.State()
        promptTarget.prune(objects)
        finalAnswers = (snapshot.finalAnswers ?? [:]).filter { objects[$0.key] != nil }
        turnErrors = (snapshot.turnErrors ?? [:]).filter { objects[$0.key] != nil }
        lifecycleSeq = (snapshot.lifecycleSeq ?? [:]).filter { objects[String($0.key.prefix { $0 != "|" })] != nil }
        aliases = (snapshot.aliases ?? [:]).filter { objects[$0.value]?.type == .terminal }
        let restored = HtmlSendBudget.restore(ordinary: snapshot.messages ?? [:], html: snapshot.htmlMessages ?? [:], objects: objects)
        messages = restored.ordinary
        htmlMessages = restored.html
        relaunchedAgents = Set((snapshot.relaunchedAgents ?? []).filter { objects[$0]?.type == .terminal })
        repo = snapshot.repo
    }

    public var snapshot: BoardSnapshot {
        BoardSnapshot(format: Self.format, id: id, root: root.path, revision: revision, objects: objects.values.sorted { $0.z == $1.z ? $0.id < $1.id : $0.z < $1.z }, tray: tray,
                      attention: attention.isEmpty ? nil : attention.values.sorted { $0.object < $1.object },
                      promptTarget: promptTarget == PromptTarget.State() ? nil : promptTarget,
                      finalAnswers: finalAnswers.isEmpty ? nil : finalAnswers, turnErrors: turnErrors.isEmpty ? nil : turnErrors,
                      lifecycleSeq: lifecycleSeq.isEmpty ? nil : lifecycleSeq, repo: repo, aliases: aliases.isEmpty ? nil : aliases,
                      messages: messages.isEmpty ? nil : messages, htmlMessages: htmlMessages.isEmpty ? nil : htmlMessages,
                      relaunchedAgents: relaunchedAgents.isEmpty ? nil : relaunchedAgents.sorted())
    }

    public func object(_ id: ObjectID) throws -> CanvasObject {
        guard let object = objects[id] else { throw BoardError.notFound("object \(id)") }
        return object
    }

    public func changed(since cursor: Int) -> [ObjectID] {
        changedAt.filter { $0.value > cursor }.map(\.key).sorted()
    }

    // MARK: Objects

    @discardableResult
    public func create(type: ObjectType, props: JSONValue, frame: Frame? = nil, parent: ObjectID? = nil, caller: ObjectID? = nil, expires: ObjectExpiry? = nil, near: ObjectID? = nil) -> CanvasObject {
        guard isRemote, hostWriteDepth == 0 else { return creating(type: type, props: props, frame: frame, parent: parent, caller: caller, expires: expires, near: near) }
        return stepping { step in
            let object = creating(type: type, props: props, frame: frame, parent: parent, caller: caller, expires: expires, near: near)
            host?.send(.create(object, step: step))
            return object
        }
    }

    private func creating(type: ObjectType, props: JSONValue, frame: Frame?, parent: ObjectID?, caller: ObjectID?, expires: ObjectExpiry?, near: ObjectID?) -> CanvasObject {
        let size: (w: Double, h: Double)
        if type == .question {
            size = QuestionSpec.size(props)
        } else if type == .code, frame == nil {
            // A code tile without a frame is as wide as its file's lines need.
            size = newCodeSize(props)
        } else {
            size = Self.defaultSize(type)
        }
        let z = (objects.values.map(\.z).max() ?? 0) + 1
        var stamped = type == .terminal && !isRemote ? stampingWorktree(props) : props
        if type == .browser, !isRemote, let hostMachine { stamped = props.merging(.object(["drawingMachine": hostMachine.json])) }
        var object = CanvasObject(id: IDs.make("obj"), type: type, frame: frame ?? Frame(x: 0, y: 0, w: size.w, h: size.h), z: z, parent: parent, createdBy: Actor(caller: caller), createdAt: Date(),
                                  props: stamped)
        object.expires = expires
        if let fitted = fittedFrame(ofGroup: object) {
            object.frame = fitted
        } else if frame == nil {
            object.frame = place(width: size.w, height: size.h, near: near ?? caller, stacking: near == nil)
        }
        commit(object)
        countWrite(caller: caller)
        history.record(.created(object), by: object.createdBy)
        log(.created, object, actor: ActivityActor(caller: caller), "created \(ActivityLog.describe(object)) at \(ActivityLog.position(reported(object).frame))")
        onEvent?(.objectCreated(object))
        return object
    }

    /// Patches an object. A group's frame is never taken from `frame`: it follows its members.
    /// `actor` names who the activity log credits when it isn't the caller (the app's own
    /// write-backs are `.system`, which ⌘Z skips: `Board.unrecorded`). On a remote board the
    /// user's patch is a preview sent to the host, and the app's write-backs are the host's to make.
    @discardableResult
    public func update(_ id: ObjectID, rev: Int? = nil, frame: Frame? = nil, z: Double? = nil, props: JSONValue? = nil, caller: ObjectID? = nil, actor: ActivityActor? = nil, expires: ObjectExpiryPatch = .unchanged) throws -> CanvasObject {
        if isRemote {
            if actor == .system { return try object(id) }
            return try stepping { step in
                let seen = objects[id]?.rev
                let object = try toHost { try write(id, rev: rev, frame: frame, z: z, props: props, caller: caller, actor: actor, expires: expires, refitting: []) }
                if hostWriteDepth == 0 { host?.send(.update(id, step: step, seen: seen, frame: frame, z: z, props: props, expires: expires)) }
                return object
            }
        }
        if actor == .system { return try unrecorded { try write(id, rev: rev, frame: frame, z: z, props: props, caller: caller, actor: actor, expires: expires, refitting: []) } }
        return try write(id, rev: rev, frame: frame, z: z, props: props, caller: caller, actor: actor, expires: expires, refitting: [])
    }

    /// Runs a remote board's local preview of the user's write one level deeper, so whatever it
    /// writes in turn stays here (`hostWriteDepth`).
    private func toHost<T>(_ body: () throws -> T) rethrows -> T {
        hostWriteDepth += 1
        defer { hostWriteDepth -= 1 }
        return try body()
    }

    /// Writes props the app keeps about an object rather than its content (a browser's
    /// `pageTitle`; `UndoHistory.bookkeeping` names them per type): stored, persisted, and
    /// announced (`objectUpdated`, a new board revision for `board.get since`), but the object's
    /// `rev`, `updatedBy`, and `updatedAt` stay, so an agent's `object.update rev:` still holds;
    /// never an undo step, never rewound, never logged.
    public func writeBookkeeping(_ id: ObjectID, props: JSONValue) throws {
        let before = try object(id)
        let allowed = UndoHistory.bookkeeping(before)
        guard let keys = props.object?.keys, keys.allSatisfy(allowed.contains) else {
            throw BoardError.invalidParams("\(before.type.rawValue) bookkeeping is \(allowed.sorted()), not \(props.object.map { $0.keys.sorted() } ?? [])")
        }
        commitBookkeeping(before, props: props)
    }

    /// A page's committed URL or title, credited to its driver. Remote observations preview
    /// their props without advancing the object's revision.
    public func reportPage(_ id: ObjectID, _ report: BrowserReport) throws {
        if isRemote {
            var shown = try object(id)
            let props: JSONValue = switch report {
            case .url(let url, _): .object(["url": .string(url)])
            case .title(let title): .object(["pageTitle": title.map(JSONValue.string) ?? .null])
            }
            shown.props = shown.props.merging(props)
            applyHost(shown)
            if hostWriteDepth == 0 { host?.send(.page(id, report)) }
            return
        }
        switch report {
        case .url(let url, let actor):
            let caller: ObjectID? = if case .agent(let tile) = actor { tile } else { nil }
            _ = try update(id, props: .object(["url": .string(url)]), caller: caller, actor: actor)
        case .title(let title):
            try writeBookkeeping(id, props: .object(["pageTitle": title.map(JSONValue.string) ?? .null]))
        }
    }

    /// Re-finds a code range using an authorized read, not text supplied by a display tile.
    /// Like bookkeeping, relocation changes no object rev, undo step, or activity log. A tile
    /// whose stored anchor the load holds back (`isAnchorScrubPending`) isn't re-anchored.
    @discardableResult
    public func reanchor(_ id: ObjectID, captured: [String]? = nil) async throws -> NoteExcerpt? {
        let before = try object(id)
        guard before.type == .code, CodeAnchor.fence(before.props) != nil else {
            throw BoardError.invalidParams("only a code tile showing a range, not a follow tile or pinned to a commit, is re-anchored")
        }
        guard !isRemote, !Task.isCancelled, !isAnchorScrubPending(id) else { return nil }
        let excerpt = await CodeAnchor.excerpt(props: before.props, boardRoot: root, captured: captured)
        guard !Task.isCancelled, objects[id] == before else { return nil }
        if let excerpt, let range = excerpt.range, !excerpt.refused {
            let anchor = CodeAnchor.anchor(of: LineRange(start: 1, end: 1), in: excerpt.lines)
            commitBookkeeping(before, props: .object(["range": range.json, "anchor": anchor.map(JSONValue.string) ?? .null]))
        }
        return excerpt
    }

    /// `persisting` false: the store writes these props itself (`settleAnchors`), so no save is due.
    func commitBookkeeping(_ before: CanvasObject, props: JSONValue, persisting: Bool = true) {
        guard !isRemote else { return }
        var object = before
        object.props = object.props.merging(props)
        guard object != before else { return }
        commit(object, persisting: persisting)
        Metrics.shared.record("board.bookkeeping")
        onEvent?(.objectUpdated(object))
    }

    /// `update`, re-bounding the groups that contain the object in the same undo step.
    /// `refitting` holds the groups already being re-bounded (nested groups, cycles). `cause`
    /// marks a cascade of another change (credited to that change's actor) and says why.
    func write(_ id: ObjectID, rev: Int?, frame: Frame?, z: Double?, props: JSONValue?, caller: ObjectID?, actor: ActivityActor? = nil, cause: String? = nil, expires: ObjectExpiryPatch = .unchanged, refitting: Set<ObjectID>) throws -> CanvasObject {
        let before = try object(id)
        if let rev, rev != before.rev { throw BoardError.conflict("object \(id) is at rev \(before.rev), not \(rev)") }
        try checkKey(props, for: id)
        var object = before
        if case .set(let deadline) = expires { object.expires = deadline }
        if let frame { object.frame = frame }
        if let z { object.z = z }
        if let props {
            object.props = object.props.mergingProps(props, type: object.type)
            // A code tile aimed elsewhere without an anchor drops its old one, which named the
            // first line of the range it showed before.
            if object.type == .code, props["anchor"] == nil,
               object.props["range"] != before.props["range"] || object.props["path"] != before.props["path"] {
                object.props = object.props.merging(.object(["anchor": .null]))
            }
        }
        // A terminal's host is where its session runs, fixed for its life: the live terminal stays
        // attached there, so a board naming another host (or none) would read its history from,
        // and end, a session elsewhere.
        if object.type == .terminal, HostedTerminal.host(of: object) != HostedTerminal.host(of: before) {
            let was = HostedTerminal.host(of: before) ?? "the local machine", now = HostedTerminal.host(of: object) ?? "the local machine"
            throw BoardError.invalidParams("terminal \(id) runs on \(was): a terminal's host can't change (create a terminal on \(now) instead)")
        }
        if let fitted = fittedFrame(ofGroup: object) { object.frame = fitted }
        object.contentUpdatedAt = before.effectiveContentUpdatedAt
        object.rev += 1
        object.updatedAt = Date()
        object.contentRev = object.rev
        if let props, UndoHistory.authoredContentChanged(from: before, to: object, patch: props) {
            object.contentUpdatedAt = object.updatedAt
        }
        object.updatedBy = Actor(caller: caller)
        let credited = actor ?? ActivityActor(caller: caller)
        history.begin()
        defer { endStep() }
        commit(object)
        countWrite(caller: caller, cause: cause)
        history.record(.updated(before: before, after: object), by: Actor(caller: caller))
        if let changes = ActivityLog.changes(from: before, to: object) {
            log(.updated, object, actor: credited, "\(ActivityLog.describe(object)): \(changes)", cause: cause, before: before)
        }
        markMentionsEdited(from: before, to: object)
        onEvent?(.objectUpdated(object))
        if object.type == .question { questionWritten(before: before, after: object) }
        if before.frame != object.frame || before.isHidden != object.isHidden {
            refitGroups(containing: id, actor: credited, caller: caller, visited: refitting)
        }
        return object
    }

    /// Removes an object. Within the same undo step: arrows bound to it detach; a deleted
    /// terminal takes its follow tile with it; a closed follow tile stops its terminal following
    /// (`props.follow` false) so the next report doesn't bring it back. Undo and redo replay
    /// exactly what was recorded. On a remote board the delete is a preview sent to the host.
    public func delete(_ id: ObjectID, caller: ObjectID? = nil, actor: ActivityActor? = nil) throws {
        if actor == .system { return try unrecorded { try deleting(id, caller: caller, actor: actor) } }
        guard isRemote, hostWriteDepth == 0 else { return try deleting(id, caller: caller, actor: actor) }
        try stepping { step in
            try toHost { try deleting(id, caller: caller, actor: actor) }
            host?.send(.delete(id, step: step))
        }
    }

    private func deleting(_ id: ObjectID, caller: ObjectID?, actor: ActivityActor? = nil) throws {
        guard objects[id] != nil else { throw BoardError.notFound("object \(id)") }
        let actor = actor ?? ActivityActor(caller: caller)
        // Arrows bound to it detach within the same undo step, so one ⌘Z restores both.
        history.begin()
        defer { endStep() }
        detachArrows(from: id, actor: actor, caller: caller)
        guard let removed = objects.removeValue(forKey: id) else { throw BoardError.notFound("object \(id)") }
        terminalSessionStates[id] = nil
        changedAt.removeValue(forKey: id)
        reindexKey(id, from: removed.props, to: nil)
        forgetAliases(of: id)
        bumpRevision()
        countWrite(caller: caller)
        // Before the delete, so undo brings the object back first and then its chips.
        let unstaged = tray.enumerated().filter { $0.element.target.objectIDs.contains(id) }.map { PlacedMention(index: $0.offset, mention: $0.element) }
        if !unstaged.isEmpty { history.record(.unstaged(unstaged, pastedInto: nil), by: Actor(caller: caller)) }
        history.record(.deleted(removed), by: Actor(caller: caller))
        if removed.type == .terminal { removedTerminals.append(removed) }
        log(.deleted, removed, actor: actor, "deleted \(ActivityLog.describe(removed))")
        let before = tray.count
        tray.removeAll { $0.target.objectIDs.contains(id) }
        forgetHandoffs(of: id)
        forgetMessages(of: removed)
        forgetComposerPrompts(of: id)
        let marked = attention.removeValue(forKey: id) != nil
        onChange?()
        if removed.expires != nil || removed.type == .question || Self.managedLeaseExpiry(removed) != nil { scheduleExpiry() }
        onEvent?(.objectDeleted(id))
        if tray.count != before { trayChanged() }
        if marked { onEvent?(.attentionChanged(object: id, attention: nil)) }
        refitGroups(containing: id, actor: actor, caller: caller)
        guard !history.replaying else { return }
        if removed.type == .terminal {
            for follow in followTiles(of: id) { try deleting(follow.id, caller: caller, actor: actor) }
        } else if let terminal = removed.props["followOf"]?.string.flatMap({ objects[$0] }), terminal.props["follow"]?.bool != false {
            _ = try write(terminal.id, rev: nil, frame: nil, z: nil, props: .object(["follow": .bool(false)]), caller: caller, actor: actor,
                          cause: "its follow tile was closed", refitting: [])
        }
    }

    /// Logs a change. A cascade (`cause` set, with the object's state `before` it) that hits an
    /// object already cascaded in this revision by the same actor amends that entry to the net
    /// change, or drops it when the changes cancel out: one entry per group per batch, however
    /// many of its members the batch moved or deleted.
    private func log(_ kind: ActivityEntry.Kind, _ object: CanvasObject, actor: ActivityActor, _ summary: String, cause: String? = nil, before: CanvasObject? = nil) {
        guard !activityMuted else { return }
        guard replayVerb == nil else {
            activity.record(kind, actor: replayActor, rev: revision, id: object.id, type: object.type, summary: "\(replayVerb!): \(summary)")
            return
        }
        guard let cause, let before, kind == .updated else {
            activity.record(kind, actor: actor, rev: revision, id: object.id, type: object.type, summary: summary)
            return
        }
        if cascadeRevision != revision {
            cascades = [:]
            cascadeRevision = revision
        }
        var first = before
        if let earlier = cascades[object.id], earlier.actor == actor {
            guard let changes = ActivityLog.changes(from: earlier.before, to: object) else {
                activity.remove(seq: earlier.seq)
                cascades.removeValue(forKey: object.id)
                return
            }
            if activity.amend(seq: earlier.seq, summary: "\(ActivityLog.describe(object)): \(changes)") { return }
            first = earlier.before
        }
        activity.record(kind, actor: actor, rev: revision, id: object.id, type: object.type, summary: summary, cause: cause)
        cascades[object.id] = (activity.cursor, actor, first)
    }

    /// Undo/redo: puts an object state back verbatim (same id and z), announced as a normal change.
    /// The object gets a revision newer than any it has ever had.
    func restore(_ object: CanvasObject, restoringContentAge: Bool = false) {
        var object = object
        let previous = objects[object.id]
        let contentUpdatedAt: Date
        if let previous, !restoringContentAge {
            contentUpdatedAt = UndoHistory.authoredContentChanged(from: previous, to: object)
                ? object.updatedAt : previous.effectiveContentUpdatedAt
        } else {
            contentUpdatedAt = object.effectiveContentUpdatedAt
        }
        object.rev = max(revHighWater[object.id] ?? 0, objects[object.id]?.rev ?? 0, object.rev) + 1
        object.contentUpdatedAt = contentUpdatedAt
        object.contentRev = object.rev
        commit(object)
        Metrics.shared.record("board.undo")
        if let previous {
            if let changes = ActivityLog.changes(from: previous, to: object) {
                log(.updated, object, actor: replayActor, "\(ActivityLog.describe(object)): \(changes)")
            }
            markMentionsEdited(from: previous, to: object)
            onEvent?(.objectUpdated(object))
            if object.type == .question { questionWritten(before: previous, after: object) }
        } else {
            log(.created, object, actor: replayActor, "restored \(ActivityLog.describe(object)) at \(ActivityLog.position(reported(object).frame))")
            onEvent?(.objectCreated(object))
        }
    }

    /// Counts a change to the board's objects for `app.metrics`: `board.write` (and the caller
    /// among `writers`) for a create, update or delete; `board.refit` for a group re-bounded around
    /// its members; `board.undo` for undo and redo (`restore` counts its own); bookkeeping
    /// (`commitBookkeeping`) is `board.bookkeeping`.
    private func countWrite(caller: ObjectID?, cause: String? = nil) {
        if history.replaying {
            Metrics.shared.record("board.undo")
        } else if cause == GroupSpec.refitCause {
            Metrics.shared.record("board.refit")
        } else {
            Metrics.shared.record("board.write")
            Metrics.shared.offender("writers", caller.map { "agent:\($0)" } ?? "user")
        }
    }

    private func commit(_ object: CanvasObject, persisting: Bool = true) {
        let before = objects[object.id]
        let affectsExpiry = before?.expires != object.expires || before?.type == .question || object.type == .question
            || before.flatMap { Self.managedLeaseExpiry($0) } != Self.managedLeaseExpiry(object)
        retainTerminalSessionIdentity(for: object)
        bumpRevision()
        reindexKey(object.id, from: before?.props, to: object.props)
        renamed(object.id, from: before?.props, to: object.props, type: object.type)
        objects[object.id] = object
        changedAt[object.id] = revision
        revHighWater[object.id] = max(revHighWater[object.id] ?? 0, object.rev)
        if persisting { onChange?() }
        if affectsExpiry { scheduleExpiry() }
    }

    private func reindexKey(_ id: ObjectID, from old: JSONValue?, to new: JSONValue?) {
        let before = old.flatMap(Self.key), after = new.flatMap(Self.key)
        guard before != after else { return }
        if let before {
            keyHolders[before]?.remove(id)
            if keyHolders[before]?.isEmpty == true { keyHolders.removeValue(forKey: before) }
        }
        if let after { keyHolders[after, default: []].insert(id) }
    }

    private func bumpRevision() {
        revision = pinnedRevision ?? revision + 1
    }

    /// Closes a step opened with `history.begin()`. When the outermost one closes, terminals it
    /// deleted that are still gone (a failed batch puts its deletes back) are reported ended, and
    /// the messages it bounced are handed on (`flushBounces`).
    func endStep() {
        history.end()
        guard !history.isOpen else { return }
        flushBounces()
        flushComposerNotices()
        guard !removedTerminals.isEmpty else { return }
        let ended = removedTerminals.filter { objects[$0.id] == nil }
        removedTerminals = []
        if !ended.isEmpty { onTerminalsEnded?(ended) }
    }

    /// Runs `body` as one undo step and one board revision; when it throws, every change it
    /// made is reverted (announced as normal changes), the hand-offs, messages and aliases of
    /// terminals are put back as they were (an answer it handed off withdrawn, the queue, mentions
    /// and old names a delete took restored), and the error rethrown.
    public func atomically<T>(_ body: () throws -> T) throws -> T {
        let outermost = pinnedRevision == nil
        if outermost { pinnedRevision = revision + 1 }
        history.begin()
        let mark = history.mark()
        let (handed, queued, named) = (handoffs, messages, aliases)
        let pages = htmlMessages
        let rates = htmlSendRate
        let prompts = composerPrompts
        let notices = composerNotices
        defer {
            endStep()
            if outermost { pinnedRevision = nil }
        }
        do {
            return try body()
        } catch {
            replayVerb = "reverted (batch failed)"
            replayActor = .system
            defer {
                replayVerb = nil
                replayActor = .user
            }
            revert(history.discard(from: mark), restoringContentAge: true)
            handoffs = handed
            messages = queued
            htmlMessages = pages
            htmlSendRate = rates
            aliases = named
            composerPrompts = prompts
            composerNotices = notices
            throw error
        }
    }

    /// Frame size a new object gets without one; a tile's includes its title bar.
    public static func defaultSize(_ type: ObjectType) -> (w: Double, h: Double) {
        switch type {
        case .terminal: (1000, 620)
        case .browser: (1000, 726)
        case .code: (640, 446)
        case .note: (280, 266)
        case .html: (640, 506)
        case .changes: (820, 620)
        case .image: (640, 506)
        case .video: (640, 386)
        case .diagram: (760, 480)
        // Three options, no context; a new question is sized by its props (`QuestionSpec.size`).
        case .question: (QuestionSpec.width, QuestionSpec.openBase + 3 * QuestionSpec.optionRow)
        case .shape: (160, 100)
        case .arrow, .group: (0, 0)
        }
    }

    /// Largest file `newCodeSize` reads to widen a tile; a larger one gets the default width.
    static let autoWidthMaxBytes = 1 << 20

    /// The size a new code tile with `props` gets without a frame: `defaultSize(.code)`, widened
    /// so the longest line of the file it shows doesn't wrap at its content zoom, up to
    /// `CodeMetrics.defaultFitWidth` of content (`CodeMetrics.autoWidth`). Lines and columns are
    /// the renderer's (`SideText`, `WrapText`). Reads the working-tree file on the calling
    /// thread, up to `autoWidthMaxBytes` (source files are small). A follow tile (`followOf`), a
    /// tile shown from git (`ref`, `pinnedCommit`), and a missing, binary or larger file or a
    /// directory keep the default size.
    public func newCodeSize(_ props: JSONValue) -> (w: Double, h: Double) {
        let size = Self.defaultSize(.code)
        guard !isRemote else { return size }
        guard let aim = CodeAim(props: props), aim.ref == nil, aim.pinnedCommit == nil, props["followOf"]?.string == nil else { return size }
        let url = absoluteURL(aim.path).resolvingSymlinksInPath()
        guard let attributes = try? FileManager.default.attributesOfItem(atPath: url.path),
              attributes[.type] as? FileAttributeType == .typeRegular, (attributes[.size] as? Int ?? .max) <= Self.autoWidthMaxBytes,
              let data = try? Data(contentsOf: url), !data.prefix(8192).contains(0) else { return size }
        let text = WrapText(SideText(String(decoding: data, as: UTF8.self)))
        return (Double(CodeMetrics.autoWidth(longestLine: text.longest, lineCount: text.text.lineCount, zoom: ObjectZoom.of(props), defaultWidth: CGFloat(size.w))), size.h)
    }

    /// Room kept between a placed object and its neighbours.
    public static let placementGap = 24.0
    /// The smallest a follow tile gets so that it lands wholly in view beside its terminal.
    public static let followMinimumSize = (w: 400.0, h: 300.0)
    /// How recent an agent's last object must be for its next one to stack beside it (`place`).
    public static let answerStackWindow: TimeInterval = 10 * 60
    /// How far (gap between the frames) a slot beside a tile may be from it and still win for
    /// being in view. Further out, the view no longer matters: on a busy board an in-view spot
    /// 1,600 pt away sits next to someone else's terminal and reads as theirs.
    public static let nearbyDistance = 600.0

    /// Where a new object goes when nobody gave it a frame: the free slot nearest the caller's
    /// tile, touching it at `placementGap` when there's room (right first, then below, left,
    /// above), else nearest the viewport center. Beside a tile, a slot in view beats one out of
    /// it only while it is within `nearbyDistance` of the tile; beyond that the nearest slot
    /// wins, in view or not (the agent raises a marker when the user should look). The app also
    /// places the user's own new objects here, beside the tile they came from (`near`, e.g. Edit
    /// Here's terminal) or at the viewport center. See `place(_:)` for what counts as free.
    /// `shrinkingTo` (a follow tile's minimum size): when nothing that size fits wholly in view,
    /// a smaller slot that does, down to the minimum, beats one partly outside it.
    ///
    /// `stacking` (an agent's own create without a frame; `caller` is that agent): its answers
    /// stack instead of going round the terminal. When the caller created a tile within
    /// `answerStackWindow` that is still on the board (not a follow tile), the slot beside the
    /// newest such tile, below first, then right, is taken if it touches that tile at
    /// `placementGap` below or right of it and is no less in view (wholly, partly, not at all)
    /// than the slot beside the caller; otherwise the caller rule above applies.
    public func place(width: Double, height: Double, near caller: ObjectID?, shrinkingTo minimum: (w: Double, h: Double)? = nil, stacking: Bool = false) -> Frame {
        guard let caller, let anchor = objects[caller], !anchor.isHidden else {
            let view = viewport() ?? Frame(x: 0, y: 0, w: 0, h: 0)
            return place(Frame(x: view.x + view.w / 2 - width / 2, y: view.y + view.h / 2 - height / 2, w: width, h: height))
        }
        let beside = freeSlot(width: width, height: height, anchor: anchor.frame, beside: true, minimum: minimum)!
        guard stacking, let previous = latestAnswer(of: caller)?.frame else { return beside }
        let stacked = freeSlot(width: width, height: height, anchor: previous, beside: true, minimum: minimum, order: [.below, .right, .left, .above])!
        let gap = Self.placementGap
        let below = abs(stacked.y - (previous.maxY + gap)) < 1 && stacked.x < previous.maxX && stacked.maxX > previous.x
        let right = abs(stacked.x - (previous.maxX + gap)) < 1 && stacked.y < previous.maxY && stacked.maxY > previous.y
        return (below || right) && inViewClass(stacked) <= inViewClass(beside) ? stacked : beside
    }

    /// The tile `caller` (an agent) created last, within `answerStackWindow`, follow tiles aside.
    private func latestAnswer(of caller: ObjectID) -> CanvasObject? {
        let since = Date().addingTimeInterval(-Self.answerStackWindow)
        return objects.values
            .filter { !$0.isHidden && $0.createdBy == .agent(tile: caller) && $0.createdAt >= since && RenderMath.isTile($0.type) && $0.props["followOf"] == nil }
            .max { ($0.createdAt, $0.z) < ($1.createdAt, $1.z) }
    }

    /// 0 wholly inside the viewport (kept `placementGap` from its edges) or no viewport, 1 partly, 2 outside.
    private func inViewClass(_ slot: Frame) -> Int {
        let gap = Self.placementGap
        guard let view = viewport(), view.w > 2 * gap, view.h > 2 * gap else { return 0 }
        let screen = Frame(x: view.x + gap, y: view.y + gap, w: view.w - 2 * gap, h: view.h - 2 * gap)
        return screen.contains(slot) ? 0 : screen.intersects(slot) ? 1 : 2
    }

    /// The free slot nearest `ideal` (a frame of the object's size, e.g. at a click point). A slot
    /// is free when it keeps `placementGap` from every object that can overlap others
    /// (`BoardGeometry.countsForOverlaps`: tiles, groups, filled shapes and text, other agents'
    /// included; not arrows, ink, outlines, or archived questions). While the ideal spot (or the
    /// caller's tile) is on screen, slots wholly inside the viewport (kept `placementGap` from its
    /// edges) win over nearer ones outside it, and when none fits, slots partly in view win over ones wholly out
    /// of it, those whose top edge (a tile's title bar) is in view first. Origins are whole points.
    public func place(_ ideal: Frame) -> Frame {
        freeSlot(width: ideal.w, height: ideal.h, anchor: ideal, beside: false, minimum: nil)!
    }

    /// Where `id` goes when it grows to `size` in place (`size: "fit"` without a given origin):
    /// grown from its top-left corner when that covers nothing it didn't already; else grown
    /// from another corner (`Layout.refit`: left, up, or both); else moved to the free slot
    /// nearest that top-left-grown frame (`place(_:)`'s rule, in view first, its own groups
    /// aside) among those no farther than its longer side; else grown from the top-left anyway
    /// (`overlaps(of:)` says onto what).
    public func refitFrame(_ id: ObjectID, to size: CGSize) throws -> Frame {
        let current = try object(id).frame
        let grown = Frame(x: current.x, y: current.y, w: size.width, h: size.height)
        let containers = Set(objects.values.filter { $0.type == .group && BoardGeometry.leafMembers(of: $0.id, in: objects).contains(id) }.map(\.id))
        let neighbours = objects.values.filter { $0.id != id && !containers.contains($0.id) && BoardGeometry.countsForOverlaps($0) }.map(\.frame)
        if let corner = Layout.refit(current, to: size, clearOf: neighbours) { return corner }
        if let nearby = freeSlot(width: grown.w, height: grown.h, anchor: grown, beside: false, minimum: nil, ignoring: containers.union([id]), within: max(grown.w, grown.h)) {
            return nearby
        }
        return Frame(x: grown.x.rounded(), y: grown.y.rounded(), w: grown.w, h: grown.h)
    }

    /// The frame a tile the app grows for its own content (a diagram whose graph gained nodes)
    /// takes toward `size`, covering nothing it doesn't already cover and staying where it is
    /// (never moved off to a free slot like `refitFrame`): the whole `size` from a corner when that is clear
    /// (`Layout.refit`), else grown from its top-left as far as the free space right of and
    /// below it allows, `placementGap` short of its neighbours (the largest such frame), never
    /// smaller than it is where `size` asks for more. What doesn't fit, the tile shows scaled.
    public func grownFrame(_ id: ObjectID, toward size: CGSize) throws -> Frame {
        let current = try object(id).frame
        let containers = Set(objects.values.filter { $0.type == .group && BoardGeometry.leafMembers(of: $0.id, in: objects).contains(id) }.map(\.id))
        let neighbours = objects.values.filter { $0.id != id && !containers.contains($0.id) && BoardGeometry.countsForOverlaps($0) }.map(\.frame)
        if let corner = Layout.refit(current, to: size, clearOf: neighbours) { return corner }
        let gap = Self.placementGap
        let start = (w: min(Double(size.width), current.w), h: min(Double(size.height), current.h))
        let reach = Frame(x: current.x, y: current.y, w: Double(size.width) + gap, h: Double(size.height) + gap)
        let blockers = neighbours.filter { !$0.intersects(current) && $0.intersects(reach) }
        let widths = Set([Double(size.width)] + blockers.map { $0.x - gap - current.x }).filter { $0 >= start.w && $0 <= Double(size.width) }
        let heights = Set([Double(size.height)] + blockers.map { $0.y - gap - current.y }).filter { $0 >= start.h && $0 <= Double(size.height) }
        var best = Frame(x: current.x, y: current.y, w: start.w, h: start.h)
        for w in widths.union([start.w]) {
            for h in heights.union([start.h]) where w * h > best.w * best.h || (w * h == best.w * best.h && w > best.w) {
                let frame = Frame(x: current.x, y: current.y, w: w, h: h)
                if !blockers.contains(where: { $0.intersects(frame) }) { best = frame }
            }
        }
        return best
    }

    /// The objects `id` overlaps by accident, by `layout.check`'s `overlaps` rule.
    public func overlaps(of id: ObjectID) -> [ObjectID] {
        BoardGeometry(objects: objects, labelSizes: [:]).overlaps(scope: [id]).flatMap { $0 }.filter { $0 != id }
    }

    /// `beside`: the slot goes next to `anchor` (an object), nearest by the gap between them, then
    /// by side in `order`; otherwise it replaces `anchor`, nearest by origin. `minimum`: a slot
    /// partly in view may be cut down to its part in view when that is at least this big.
    /// `ignoring`: objects that don't block (one being moved, and its groups). `within`: only
    /// slots whose origin is at most that far from `anchor`'s count, nil when there is none.
    /// Never nil without `within`: right of the rightmost blocker is always free.
    private func freeSlot(width w: Double, height h: Double, anchor: Frame, beside: Bool, minimum: (w: Double, h: Double)?,
                          order: [Layout.Side] = [.right, .below, .left, .above], ignoring: Set<ObjectID> = [], within: Double? = nil) -> Frame? {
        let gap = Self.placementGap
        let blocked = objects.values.filter { BoardGeometry.countsForOverlaps($0) && !ignoring.contains($0.id) }
            .map { Frame(x: $0.frame.x - gap, y: $0.frame.y - gap, w: $0.frame.w + 2 * gap, h: $0.frame.h + 2 * gap) }
        let screen = viewport().flatMap { view in
            view.intersects(anchor) && view.w > 2 * gap && view.h > 2 * gap ? Frame(x: view.x + gap, y: view.y + gap, w: view.w - 2 * gap, h: view.h - 2 * gap) : nil
        }
        // Edges a best slot can rest against: the anchor's, each blocker's, and the viewport's.
        var xs: Set<Double> = [anchor.x.rounded(), (anchor.maxX - w).rounded()]
        var ys: Set<Double> = [anchor.y.rounded(), (anchor.maxY - h).rounded()]
        for frame in blocked {
            xs.formUnion([frame.maxX.rounded(.up), (frame.x - w).rounded(.down)])
            ys.formUnion([frame.maxY.rounded(.up), (frame.y - h).rounded(.down)])
        }
        if let screen {
            xs.formUnion([screen.x.rounded(.up), (screen.maxX - w).rounded(.down)])
            ys.formUnion([screen.y.rounded(.up), (screen.maxY - h).rounded(.down)])
        }
        // In view, cut down to fit in view, partly in view with its top edge (a tile's title
        // bar, what names it and moves it) in view, partly in view below its top, out of view
        // (beside a tile: only within `nearbyDistance` of it; further slots all rank after
        // those, by distance alone); then distance to the anchor, then side (in `order`), then
        // distance from where that side's slot would ideally start; ties go top-left first.
        typealias Cost = (Int, Double, Int, Double, Double, Double)
        func cost(_ slot: Frame, cut: Bool) -> Cost {
            let outside = cut ? 1 : screen.map { screen in
                if screen.contains(slot) { return 0 }
                guard screen.intersects(slot) else { return 4 }
                return slot.y >= screen.y && slot.y < screen.maxY ? 2 : 3
            } ?? 0
            guard beside else { return (outside, 0, 0, hypot(slot.x - anchor.x, slot.y - anchor.y), slot.y, slot.x) }
            let dx = max(0, anchor.x - slot.maxX, slot.x - anchor.maxX)
            let dy = max(0, anchor.y - slot.maxY, slot.y - anchor.maxY)
            let distance = hypot(dx, dy).rounded()
            let side: Layout.Side
            let ideal: (x: Double, y: Double)
            if slot.x >= anchor.maxX {
                (side, ideal) = (.right, (anchor.maxX + gap, anchor.y))
            } else if slot.y >= anchor.maxY {
                (side, ideal) = (.below, (anchor.x, anchor.maxY + gap))
            } else if slot.maxX <= anchor.x {
                (side, ideal) = (.left, (anchor.x - w - gap, anchor.y))
            } else {
                (side, ideal) = (.above, (anchor.x, anchor.y - h - gap))
            }
            return (distance > Self.nearbyDistance ? 5 : outside, distance, order.firstIndex(of: side) ?? order.count, hypot(slot.x - ideal.x, slot.y - ideal.y), slot.y, slot.x)
        }
        /// A slot partly in view cut down to its part in view, when that is at least `minimum`.
        func cut(_ slot: Frame) -> Frame? {
            guard let minimum, let screen, !screen.contains(slot) else { return nil }
            let x = max(slot.x, screen.x.rounded(.up)), y = max(slot.y, screen.y.rounded(.up))
            let cut = Frame(x: x, y: y, w: min(slot.maxX, screen.maxX.rounded(.down)) - x, h: min(slot.maxY, screen.maxY.rounded(.down)) - y)
            return cut.w >= minimum.w && cut.h >= minimum.h ? cut : nil
        }
        var best: (slot: Frame, cost: Cost)?
        func consider(_ slot: Frame, cut: Bool) {
            if let within, hypot(slot.x - anchor.x, slot.y - anchor.y) > within { return }
            let slotCost = cost(slot, cut: cut)
            if let best, !(slotCost < best.cost) { return }
            if blocked.contains(where: { $0.intersects(slot) }) { return }
            best = (slot, slotCost)
        }
        for x in xs {
            for y in ys {
                let slot = Frame(x: x, y: y, w: w, h: h)
                consider(slot, cut: false)
                if let smaller = cut(slot) { consider(smaller, cut: true) }
            }
        }
        return best?.slot
    }

    // MARK: Tray

    @discardableResult
    public func stage(_ target: MentionTarget) throws -> Mention {
        for id in target.objectIDs where objects[id] == nil { throw BoardError.notFound("object \(id)") }
        if let existing = tray.first(where: { $0.target == target }) { return existing }
        let mention = Mention(id: IDs.make("men"), target: target, label: MentionContext.label(for: target, on: self), stagedAt: Date())
        tray.append(mention)
        trayChanged()
        return mention
    }

    public func unstage(_ id: MentionID) throws {
        guard tray.contains(where: { $0.id == id }) else { throw BoardError.notFound("mention \(id)") }
        tray.removeAll { $0.id == id }
        trayChanged()
    }

    /// What a toggle did.
    public enum Toggled: Equatable, Sendable {
        case staged(Mention)
        /// It was in the tray already, and came out (the app says so: `TrayChips.unstagedNotice`).
        case unstaged(Mention)
        /// Something it points at is gone.
        case failed
    }

    /// What a Hyper-click does: stages `target`, or unstages it when it is already in the tray.
    @discardableResult
    public func toggle(_ target: MentionTarget) -> Toggled {
        if let staged = tray.first(where: { $0.target == target }) {
            try? unstage(staged.id)
            return .unstaged(staged)
        }
        return (try? stage(target)).map(Toggled.staged) ?? .failed
    }

    /// Resolve every staged mention at its current revision and return the prompt context.
    /// `peek` leaves the tray intact for a later `commit` of exactly these ids. `caller` is the
    /// terminal the context goes to: mentions of it say so, other terminals are named. The
    /// mentions other agents handed to `caller` (`handOff`) follow the tray's, one block per
    /// sender; `tray` false leaves the tray out (it shows another terminal). `prompt` is the text
    /// the caller's integration is about to submit: its submission drain. When it contains the
    /// text of a prompt the composer typed into `caller` (folded, `ComposerPrompt.isClaimed`; the
    /// oldest such), this drain is that prompt's and takes its own mentions, numbered from 1,
    /// instead of the tray (none for an answer), so a retarget, a new mention or a second prompt
    /// meanwhile never changes what its `[n]` mean. Any other drain takes the tray as always.
    /// Old-side and pinned code excerpts are read from git, hence async.
    public func drain(peek: Bool = false, caller: ObjectID? = nil, prompt: String? = nil, tray includeTray: Bool = true) async -> (mentions: [MentionContext.Resolved], context: String) {
        let sent = caller.flatMap { caller in prompt.flatMap { claimComposerPrompt(for: caller, submitted: $0) } }
        let staged = sent?.mentions ?? (includeTray ? tray : [])
        var resolved = await resolve(staged, caller: caller)
        var blocks = resolved.isEmpty ? [] : [MentionContext.render(resolved, board: self, targets: staged.map(\.target))]
        if let caller {
            let handed = await resolveHandoffs(for: caller, from: resolved.count + 1)
            resolved.append(contentsOf: handed.mentions)
            blocks.append(contentsOf: handed.blocks)
        }
        if !peek { commit(resolved.map(\.id)) }
        return (resolved, blocks.joined(separator: "\n"))
    }

    /// The context block for `mentions`, numbered from 1 as a drain numbers the tray: what the
    /// composer pastes ahead of its prompt into a terminal without an agent integration, as
    /// Hyper-V would. Leaves the tray as it is.
    public func context(for mentions: [Mention], caller: ObjectID?) async -> String {
        let resolved = await resolve(mentions, caller: caller)
        return resolved.isEmpty ? "" : MentionContext.render(resolved, board: self, targets: mentions.map(\.target))
    }

    private func resolve(_ mentions: [Mention], caller: ObjectID?) async -> [MentionContext.Resolved] {
        var resolved: [MentionContext.Resolved] = []
        for (index, mention) in mentions.enumerated() {
            resolved.append(await MentionContext.resolve(mention, index: index + 1, on: self, caller: caller))
        }
        return resolved
    }

    /// Puts the tray in `order` (the composer's tokens), so the n-th token's mention is the one a
    /// drain numbers `[n]`; mentions `order` doesn't name keep their order after the rest. Not an
    /// undo step.
    public func arrangeTray(_ order: [MentionID]) {
        let rank = Dictionary(order.enumerated().map { ($0.element, $0.offset) }, uniquingKeysWith: { first, _ in first })
        let arranged = tray.enumerated().sorted { a, b in
            (rank[a.element.id] ?? order.count + a.offset) < (rank[b.element.id] ?? order.count + b.offset)
        }.map(\.element)
        guard arranged != tray else { return }
        tray = arranged
        trayChanged()
    }

    /// Remove exactly these mentions (the ones whose context was delivered), from the tray and
    /// from what agents handed to terminals. Unknown ids are ignored. `pastedInto`: the user
    /// pasted them into that terminal (Hyper-V), an undo step that puts the chips back; a
    /// prompt's drain is the agent's delivery, never undone.
    public func commit(_ ids: [MentionID], pastedInto terminal: ObjectID? = nil) {
        commitHandoffs(ids)
        delivered += commitComposerPrompts(ids)
        let removed = tray.enumerated().filter { ids.contains($0.element.id) }.map { PlacedMention(index: $0.offset, mention: $0.element) }
        guard !removed.isEmpty else { return }
        tray.removeAll { ids.contains($0.id) }
        delivered += removed.count
        if let terminal { history.record(.unstaged(removed, pastedInto: terminal)) }
        trayChanged()
    }

    /// The composer took these mentions out of the tray to send them (`ComposerController`): no
    /// undo step, and not delivered yet. Returns them in tray order.
    @discardableResult
    public func withdraw(_ ids: [MentionID]) -> [Mention] {
        let taken = tray.filter { ids.contains($0.id) }
        guard !taken.isEmpty else { return [] }
        tray.removeAll { ids.contains($0.id) }
        trayChanged()
        return taken
    }

    /// Undo of a step that took these mentions out of the tray: each goes back to its place
    /// (in index order, so the chips before it are where they were), unless it is in the tray
    /// already or something it points at is gone.
    func restageMentions(_ placed: [PlacedMention]) {
        var changed = false
        for entry in placed.sorted(by: { $0.index < $1.index }) where !tray.contains(where: { $0.id == entry.mention.id || $0.target == entry.mention.target })
            && entry.mention.target.objectIDs.allSatisfy({ objects[$0] != nil }) {
            tray.insert(entry.mention, at: min(entry.index, tray.count))
            changed = true
        }
        if changed { trayChanged() }
    }

    /// Redo of such a step: the mentions come out again.
    func unstageMentions(_ placed: [PlacedMention]) {
        let ids = Set(placed.map(\.mention.id))
        let before = tray.count
        tray.removeAll { ids.contains($0.id) }
        if tray.count != before { trayChanged() }
    }

    /// Staged mentions of the object turn "edited" when the update changed what they hold
    /// (`MentionTarget.isEdited`), never for a move, resize, scale, or restack.
    private func markMentionsEdited(from before: CanvasObject, to after: CanvasObject) {
        var changed = false
        for index in tray.indices where !tray[index].edited && tray[index].target.objectIDs.contains(after.id) && tray[index].target.isEdited(from: before, to: after) {
            tray[index].edited = true
            changed = true
        }
        if changed { trayChanged() }
    }

    private func trayChanged() {
        onChange?()
        onEvent?(.trayChanged(tray))
    }

    // MARK: Remote boards (docs/design.md "Client mode")

    /// The host's version of an object (`BoardMirror`): stored as the host has it, `rev`
    /// included, and announced like any change; never an undo step, a log entry or a write sent back.
    func applyHost(_ object: CanvasObject) {
        let object = QuestionSpec.normalized(object)
        let previous = objects[object.id]
        guard previous != object else { return }
        retainTerminalSessionIdentity(for: object)
        bumpRevision()
        reindexKey(object.id, from: previous?.props, to: object.props)
        objects[object.id] = object
        changedAt[object.id] = revision
        scheduleExpiry()
        guard let previous else {
            onEvent?(.objectCreated(object))
            return
        }
        markMentionsEdited(from: previous, to: object)
        onEvent?(.objectUpdated(object))
    }

    /// A provisional object whose create the host answered with `object`: the user's preview of
    /// it (with any later writes) goes on under the host's id until those are answered too.
    /// `onHostRekey` hears of it first, while the provisional object is still here. Nothing when
    /// the user deleted it meanwhile (the delete follows to the host).
    func rekeyHost(_ provisional: ObjectID, as object: CanvasObject) {
        guard var shown = objects[provisional] else { return }
        if let preview = codePreviews.first(where: { $0.value.tile == provisional }) {
            codePreviews[preview.key] = preview.value.rev == shown.rev ? (object.id, object.rev) : nil
        }
        if let preview = codePreviews.removeValue(forKey: provisional) { codePreviews[object.id] = preview }
        onHostRekey?(provisional, object.id)
        removeHost(provisional)
        shown.id = object.id
        shown.rev = object.rev
        applyHost(shown)
    }

    /// The host has no object `id` (deleted there, or a provisional create made way for the
    /// host's own): it leaves here with its mentions and marker, ending nothing.
    func removeHost(_ id: ObjectID) {
        guard let removed = objects.removeValue(forKey: id) else { return }
        terminalSessionStates[id] = nil
        bumpRevision()
        changedAt.removeValue(forKey: id)
        reindexKey(id, from: removed.props, to: nil)
        scheduleExpiry()
        let before = tray.count
        tray.removeAll { $0.target.objectIDs.contains(id) }
        let marked = attention.removeValue(forKey: id) != nil
        onEvent?(.objectDeleted(id))
        if tray.count != before { trayChanged() }
        if marked { onEvent?(.attentionChanged(object: id, attention: nil)) }
    }

    /// The host raised (`marker`) or cleared (nil) the attention marker on `id`.
    func applyHostAttention(_ marker: Attention?, on id: ObjectID) {
        guard attention[id] != marker, objects[id] != nil || marker == nil else { return }
        attention[id] = marker
        onEvent?(.attentionChanged(object: id, attention: marker))
    }

    // MARK: Agents

    /// `call` names the tool call a hook reports on. `blocked` with a call: that call waits for
    /// approval. `working` with a call: that call finished (its approval was answered). While any
    /// call waits, the terminal stays `blocked` with the oldest waiting call's message, whatever
    /// other calls (parallel siblings, subagents) finish meanwhile; finishing one re-raises the
    /// next. `working` without a call (a new prompt) and `idle` end every wait. A finished call
    /// reported out of order (lower `seq`) still ends its own wait but changes nothing else.
    /// `serial`: with `blocked` and a call, the agent asks one approval at a time (Codex), so this
    /// request is the one on screen and every earlier wait is over (an approval answered whose
    /// completion never matched or hasn't arrived): the message is always the current request's.
    /// `final`: with `idle`, the last answer of the turn that just ended (`finalAnswers`), kept
    /// until the next turn starts. `turnOutcome` reports a dispatched assistant response, separate
    /// from whether background work keeps the agent working. Errors accumulate until success;
    /// aborted responses neither count nor clear them. `turnEndedAt` records when that response
    /// ended, so spooled failures keep their original time. Protocol 4 or an explicit outcome makes
    /// the current report outcome-aware. Legacy idle errors last until the next working report.
    /// `unknown` agents use terminal notifications
    /// (`NotifyingAgent`, `via: "notifications"`).
    /// `protocol`: the integration's protocol version (`props.agent.protocol`; 1 takes
    /// out-of-band messages, `PromptTarget.takesMessages`); a report without it says 0. A report
    /// of another agent kind, or of no protocol where it took messages, ends the agent session its
    /// messages were queued for (`endAgentSession`).
    public func reportLifecycle(tile: ObjectID, kind: String, state: LifecycleState, message: String?, seq: Int?, source: String?, call: String? = nil, final: String? = nil,
                                serial: Bool = false, error: String? = nil, turnOutcome: TurnOutcome? = nil, turnEndedAt: String? = nil, protocol version: Int? = nil,
                                draft: Bool? = nil, pid: Int? = nil, lease: Int? = nil, terminalInput: Bool = false) throws {
        var terminal = try object(tile)
        guard terminal.type == .terminal else { throw BoardError.invalidParams("\(tile) is not a terminal tile") }
        guard final == nil || state == .idle else { throw BoardError.invalidParams("final comes only with state idle: the answer of the turn that just ended") }
        let failed = error.flatMap(Self.boundedTurnError)
        guard turnOutcome != .error || failed != nil else { throw BoardError.invalidParams("turnOutcome error needs a nonblank error") }
        guard turnOutcome == nil || turnOutcome == .error || error == nil else { throw BoardError.invalidParams("error comes only with turnOutcome error") }
        guard error == nil || turnOutcome == .error || state == .idle else { throw BoardError.invalidParams("error comes only with state idle unless turnOutcome is error") }
        var endedAt = turnEndedAt
        if let stamp = turnEndedAt {
            guard turnOutcome != nil,
                  stamp.wholeMatch(of: /[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,9})?Z/) != nil,
                  ObjectExpiry.parse(stamp) != nil else {
                throw BoardError.invalidParams("turnEndedAt needs a turnOutcome and a UTC RFC3339 timestamp ending in Z")
            }
            if let point = stamp.firstIndex(of: ".") {
                let start = stamp.index(after: point)
                var end = stamp.index(before: stamp.endIndex)
                while end > start, stamp[stamp.index(before: end)] == "0" {
                    end = stamp.index(before: end)
                }
                var normalized = String(stamp[..<point])
                if start != end {
                    normalized.append(".")
                    normalized.append(contentsOf: stamp[start..<end])
                }
                normalized.append("Z")
                endedAt = normalized
            }
        }
        var newLease = false
        if kind == "omp-managed" {
            guard let lease, lease > 0 else { throw BoardError.invalidParams("omp-managed needs a lease") }
            let previous = terminal.props["agent"]
            if previous?["lease"]?.int != lease {
                let key = Self.managedLeaseKey(tile)
                guard lease > (lifecycleSeq[key] ?? 0) else { throw BoardError.invalidParams("omp-managed lease was retired or replaced") }
                if previous?["kind"]?.string == "omp-managed" {
                    try releaseAgent(tile: tile)
                    terminal = try object(tile)
                }
                lifecycleSeq[key] = lease
                newLease = true
            }
        }
        let outcomeAware = (version ?? 0) >= 4 || turnOutcome != nil
        let key = "\(tile)|\(source ?? kind)"
        if let seq {
            if let last = lifecycleSeq[key], seq <= last, !newLease {
                if state == .working, let call { resolveApproval(tile, call: call) }
                return
            }
            lifecycleSeq[key] = seq
        }
        if kind == "omp-managed", PromptTarget.managedLeaseExpired(terminal) {
            // A late heartbeat can recover the owner, not revive the expired delivery session.
            expireManagedLease(tile)
            terminal = try object(tile)
        }
        let before = terminal.props["agent"]
        var state = state
        var message = message
        switch (state, call) {
        case (.blocked, let call?):
            if serial { pendingApprovals[tile] = [] }
            pendingApprovals[tile, default: []].append((call, message))
        case (.working, let call?):
            resolveApproval(tile, call: call)
        case (.blocked, nil):
            break
        default:
            pendingApprovals[tile] = nil
        }
        if let waiting = pendingApprovals[tile]?.first {
            state = .blocked
            message = waiting.message
        }
        if state == .working {
            seenSinceWorking.remove(tile)
            // Going to working from idle, done, or no state is the user's next prompt reaching the
            // agent: a new turn. From blocked (an approval answered) it continues the same answer.
            let previous = terminal.props["lifecycle"]?["state"]?.string
            if previous != LifecycleState.working.rawValue, previous != LifecycleState.blocked.rawValue {
                agentStartedTurn(tile)
                finalAnswers[tile] = nil
                if !outcomeAware { turnErrors[tile] = nil }
            }
        }
        if state == .idle, let final, !final.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { finalAnswers[tile] = final }
        if let failed { turnErrors[tile] = failed }
        if turnOutcome == .aborted { turnErrors[tile] = "interrupted" }
        if turnOutcome == .success { turnErrors[tile] = nil }
        let previous = terminal.props["lifecycle"]
        let reportedFailure = turnOutcome == .error || !outcomeAware ? failed : nil
        let retained = turnOutcome != .success && (outcomeAware || reportedFailure == nil && (state == .idle || state == .unknown)) ? previous?["error"]?.string : nil
        let failure = reportedFailure ?? retained
        let unread = failure == nil && turnErrors[tile] == nil && !seenSinceWorking.contains(tile)
        let wasDone = previous?["state"]?.string == LifecycleState.done.rawValue
        let effective: LifecycleState = failure != nil && (state == .idle || state == .unknown) ? .idle : unread && (state == .idle && wasWorking(terminal) || state == .unknown && wasDone) ? .done : state
        var lifecycle: [String: JSONValue] = ["state": .string(effective.rawValue), "seen": .bool(seenSinceWorking.contains(tile))]
        if let message {
            lifecycle["message"] = .string(message)
        } else if reportedFailure == nil, retained != nil, previous?["state"]?.string == "idle", state == .idle || state == .unknown, let previousMessage = previous?["message"] {
            lifecycle["message"] = previousMessage
        } else if let failure, state == .idle || state == .unknown {
            lifecycle["message"] = .string(failure)
        } else if effective == .done && wasDone {
            lifecycle["message"] = previous?["message"]
        }
        if let failure {
            lifecycle["error"] = .string(failure)
            let oldCount = max(1, previous?["errorCount"]?.int ?? 1)
            let incremented = oldCount == Int.max ? oldCount : oldCount + 1
            lifecycle["errorCount"] = .number(Double(turnOutcome == .error && previous?["error"]?.string != nil ? incremented : retained != nil ? oldCount : 1))
            lifecycle["errorSince"] = retained != nil ? previous?["errorSince"] : nil
            if lifecycle["errorSince"] == nil {
                lifecycle["errorSince"] = .string((turnOutcome == .error ? endedAt : nil) ?? Date().formatted(Date.ISO8601FormatStyle(includingFractionalSeconds: true)))
            }
        }
        if state == .unknown { lifecycle["via"] = .string(NotifyingAgent.via) }
        let reported: [String: JSONValue] = [
            "kind": .string(kind), "protocol": (version ?? 0) > 0 ? .number(Double(version!)) : .null,
            "lease": kind == "omp-managed" ? lease.map { .number(Double($0)) } ?? .null : .null,
            "leaseUntil": kind == "omp-managed" ? .number(floor(Date().timeIntervalSince1970) + 30) : .null,
            "terminalInput": kind == "omp-managed" ? .bool(terminalInput) : .null,
        ]
        var agent = (before ?? .object([:])).merging(.object(reported.merging(Self.reportedAgentState(draft: draft, pid: pid)) { _, new in new }))
        if kind == "omp-managed" { agent = agent.merging(.object(["sessionPath": .null])) }
        try update(tile, props: .object(["lifecycle": .object(lifecycle), "agent": agent]), caller: tile)
        exitedAgents.remove(tile)
        relaunchedAgents.remove(tile)
        if (before?["protocol"]?.int ?? 0) >= 1, before?["kind"]?.string != kind || (version ?? 0) < 1 { endAgentSession(tile) }
        composerAgentReported(tile, state: state)
        onEvent?(.agentLifecycle(tile: tile, lifecycle: .object(lifecycle)))
    }

    /// Ends the wait for one approval of `call` (a finished call that waited on none: nothing).
    private func resolveApproval(_ tile: ObjectID, call: String) {
        guard var waiting = pendingApprovals[tile], let index = waiting.firstIndex(where: { $0.call == call }) else { return }
        waiting.remove(at: index)
        pendingApprovals[tile] = waiting.isEmpty ? nil : waiting
    }

    private func wasWorking(_ terminal: CanvasObject) -> Bool {
        let state = terminal.props["lifecycle"]?["state"]?.string
        return state == LifecycleState.working.rawValue || state == LifecycleState.done.rawValue
    }

    private static func boundedTurnError(_ error: String) -> String? {
        let text = error.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }
        return text.unicodeScalars.count > 500 ? String(text.unicodeScalars.prefix(499)) + "…" : text
    }

    static func restoredLifecycle(_ terminal: CanvasObject) -> JSONValue? {
        guard terminal.type == .terminal, var lifecycle = terminal.props["lifecycle"]?.object else { return nil }
        if let state = lifecycle["state"]?.string, state == LifecycleState.working.rawValue || state == LifecycleState.blocked.rawValue {
            lifecycle["restored"] = .bool(true)
        }
        if let previous = lifecycle["error"]?.string, let error = boundedTurnError(previous) {
            lifecycle["error"] = .string(error)
            if lifecycle["message"]?.string == previous { lifecycle["message"] = .string(error) }
            if lifecycle["errorCount"] == nil { lifecycle["errorCount"] = .number(1) }
            if lifecycle["errorSince"] == nil {
                lifecycle["errorSince"] = .string(terminal.updatedAt.formatted(Date.ISO8601FormatStyle(includingFractionalSeconds: true)))
            }
        }
        return .object(lifecycle)
    }

    /// Gemini CLI's window title while it waits for a prompt (its dynamic window title, on unless
    /// the user turned `ui.dynamicWindowTitle` off or hid the title): `◇  Ready (<folder>)`, padded.
    public static let geminiReadyTitle = "\u{25C7}  Ready"

    /// Terminal `tile`'s program set its window title (OSC 0/2) to `title`. Gemini CLI reports an
    /// approval dialog through its `Notification` hook but fires no hook when the user cancels it
    /// with Esc ("Request cancelled."; the turn ends without `AfterTool` or `AfterAgent`), so a
    /// gemini tile `blocked` on it stayed orange, ⌘J going there, until the next prompt. Its title
    /// says `✋  Action Required` while a dialog is open and `◇  Ready` only once Gemini waits for a
    /// prompt, with no approval pending and nothing running: that ends the wait (`idle`, reported
    /// as the hooks report, at `seq` now, so a hook's report of the cancelled dialog arriving
    /// late changes nothing). Answering the dialog is still the hooks' (`AfterTool`: working).
    public func terminalTitled(_ tile: ObjectID, title: String, now: Date = Date()) {
        guard let terminal = objects[tile], terminal.type == .terminal, terminal.props["agent"]?["kind"]?.string == "gemini",
              terminal.props["lifecycle"]?["state"]?.string == LifecycleState.blocked.rawValue, !NotifyingAgent.reports(terminal),
              title.drop(while: \.isWhitespace).hasPrefix(Self.geminiReadyTitle) else { return }
        try? reportLifecycle(tile: tile, kind: "gemini", state: .idle, message: nil, seq: Int(now.timeIntervalSince1970 * 1_000_000), source: "canvas-gemini")
    }

    /// The user has looked at this terminal; a `done` agent becomes `idle`. Looking at an agent
    /// that is still working (or waiting on an approval) doesn't count: its answer isn't there
    /// yet, so a turn that ends after the user looked away stays `done` until they look again.
    public func markSeen(_ tile: ObjectID) {
        guard let terminal = objects[tile], terminal.type == .terminal else { return }
        if isRemote {
            let state = terminal.props["lifecycle"]?["state"]?.string
            guard state == LifecycleState.done.rawValue || state == LifecycleState.idle.rawValue else { return }
            guard seenForwarded[tile] != terminal.rev else { return }
            seenForwarded[tile] = terminal.rev
            host?.send(.seen(tile, rev: terminal.rev, marker: nil))
            return
        }
        guard !seenSinceWorking.contains(tile) else { return }
        let state = terminal.props["lifecycle"]?["state"]?.string
        guard state != LifecycleState.working.rawValue, state != LifecycleState.blocked.rawValue else { return }
        seenSinceWorking.insert(tile)
        guard state == LifecycleState.done.rawValue else { return }
        var seen: [String: JSONValue] = ["state": .string(LifecycleState.idle.rawValue), "seen": .bool(true)]
        if let via = terminal.props["lifecycle"]?["via"] { seen["via"] = via }
        let lifecycle: JSONValue = .object(seen)
        _ = try? update(tile, props: .object(["lifecycle": lifecycle]))
        onEvent?(.agentLifecycle(tile: tile, lifecycle: lifecycle))
    }

    /// The agent's session (`agent.report_session`), and the model and thinking level it runs.
    /// Another session where one was recorded (a new conversation, or a replacement agent) ends
    /// the agent session its messages were queued for (`endAgentSession`).
    public func reportSession(tile: ObjectID, kind: String, sessionId: String?, sessionPath: String?, model: String? = nil, thinking: String? = nil, lease: Int? = nil) throws {
        let terminal = try object(tile)
        var agent = terminal.props["agent"]?.object ?? [:]
        if kind == "omp-managed", lease == nil || lease != agent["lease"]?.int {
            throw BoardError.invalidParams("omp-managed session report needs its registered lease")
        }
        let previous = agent["sessionId"]?.string
        agent["kind"] = .string(kind)
        if let sessionId { agent["sessionId"] = .string(sessionId) }
        if kind != "omp-managed", let sessionPath { agent["sessionPath"] = .string(sessionPath) }
        if let model, !model.isEmpty { agent["model"] = .string(model) }
        if let thinking, !thinking.isEmpty { agent["thinking"] = .string(thinking) }
        try update(tile, props: .object(["agent": .object(agent)]), caller: tile)
        relaunchedAgents.remove(tile)
        if let previous, let sessionId, sessionId != previous { endAgentSession(tile) }
    }

    /// `agent.report` as its params (schema `agent.report`): a report over the socket, or one an
    /// integration spooled while easl was away (`AgentReportSpool`).
    public func reportLifecycle(params p: JSONValue) throws {
        guard let tile = p["tile"]?.string, let kind = p["kind"]?.string, let name = p["state"]?.string else {
            throw BoardError.invalidParams("agent.report needs tile, kind, and state")
        }
        guard let state = LifecycleState(rawValue: name) else { throw BoardError.invalidParams("unknown state") }
        var outcome: TurnOutcome?
        if let value = p["turnOutcome"] {
            guard let name = value.string, let parsed = TurnOutcome(rawValue: name) else { throw BoardError.invalidParams("unknown turnOutcome") }
            outcome = parsed
        }
        if outcome != nil, let value = p["error"], value.string == nil { throw BoardError.invalidParams("error must be a string") }
        if let value = p["turnEndedAt"], value.string == nil { throw BoardError.invalidParams("turnEndedAt must be a string") }
        try reportLifecycle(tile: tile, kind: kind, state: state, message: p["message"]?.string, seq: p["seq"]?.int, source: p["source"]?.string,
                            call: p["call"]?.string, final: p["final"]?.string, serial: p["serial"]?.bool ?? false, error: p["error"]?.string, turnOutcome: outcome, turnEndedAt: p["turnEndedAt"]?.string,
                            protocol: p["protocol"]?.int, draft: p["draft"]?.bool, pid: p["pid"]?.int,
                            lease: p["lease"]?.number.flatMap { Int(exactly: $0) }, terminalInput: p["terminalInput"]?.bool ?? false)
    }

    private static func managedLeaseKey(_ tile: ObjectID) -> String { "\(tile)|omp-managed:lease" }

    func managedLeaseWasRecorded(_ lease: Int, for tile: ObjectID) -> Bool {
        lease <= (lifecycleSeq[Self.managedLeaseKey(tile)] ?? 0)
    }

    func releaseAgent(tile: ObjectID, kind: String?, lease: Int?) throws {
        let terminal = try object(tile)
        let agent = terminal.props["agent"]
        if kind != "omp-managed", agent?["kind"]?.string != "omp-managed" {
            try releaseAgent(tile: tile)
            return
        }
        guard kind == "omp-managed", let lease, lease > 0 else { return }
        let key = Self.managedLeaseKey(tile)
        let raised = lease > (lifecycleSeq[key] ?? 0)
        if raised { lifecycleSeq[key] = lease }
        guard agent?["kind"]?.string == "omp-managed", agent?["lease"]?.int == lease else {
            if raised { onChange?() }
            return
        }
        try releaseAgent(tile: tile)
    }

    // An expired registration keeps its lease for recovery, but must not keep the timer armed.
    static func managedLeaseExpiry(_ terminal: CanvasObject) -> Date? {
        guard terminal.type == .terminal, terminal.props["lifecycle"] != nil else { return nil }
        return PromptTarget.managedLeaseDeadline(terminal)
    }

    func expireManagedLeases(now: Date) {
        let due = objects.values.compactMap { terminal in
            Self.managedLeaseExpiry(terminal).map { $0 <= now } == true ? terminal.id : nil
        }
        for tile in due { expireManagedLease(tile, now: now) }
    }

    /// Suspend a missing owner's registration without fencing out a live launch recovering after
    /// a disconnection. A clean release is different: that launch can never register again.
    func expireManagedLease(_ tile: ObjectID, now: Date = Date()) {
        guard !isRemote, let terminal = objects[tile], let deadline = Self.managedLeaseExpiry(terminal), deadline <= now else { return }
        let agent = terminal.props["agent"]?.merging(.object(["protocol": .null, "pid": .null, "draft": .null])) ?? .null
        do {
            try update(tile, props: .object(["lifecycle": .null, "agent": agent]), caller: tile)
        } catch { return }
        endAgentSession(tile)
        dropComposerPrompts(of: tile)
        onEvent?(.agentLifecycle(tile: tile, lifecycle: .null))
    }

    /// The agent exited (`agent.release`): the tile is a plain shell again. Its lifecycle and the
    /// recorded session go, so a reboot restores a shell instead of resuming a session the user quit,
    /// the composer's prompts it never drained return their mentions to the tray, and the
    /// messages its integration never took bounce (`endAgentSession`). Ignored while a relaunched
    /// agent hasn't reported yet (`relaunchedAgents`): that release is the killed agent's, which
    /// can exit after agent.restart recorded the relaunch, and the tile keeps what it resumes (its
    /// session, model and thinking) also when the relaunch never starts. Held while agent.restart
    /// kills the agent and hasn't recorded the relaunch yet (`restartingAgents`): recording it
    /// replaces the release, a restart that ends without it applies it (`agentRestartEnded`).
    public func releaseAgent(tile: ObjectID) throws {
        _ = try object(tile)
        guard !relaunchedAgents.contains(tile) else { return }
        if restartingAgents[tile] != nil {
            restartingAgents[tile] = true
            return
        }
        pendingApprovals[tile] = nil
        exitedAgents.remove(tile)
        try update(tile, props: .object(["lifecycle": .null, "agent": .null]), caller: tile)
        dropComposerPrompts(of: tile)
        endAgentSession(tile)
        onEvent?(.agentLifecycle(tile: tile, lifecycle: .null))
    }

    /// agent.restart is about to kill the agent in `tile` and relaunch it: until it records the
    /// relaunch (`restartedAgent`) or ends without one (`agentRestartEnded`), a release there is
    /// held (`releaseAgent`), so the tile shows what it had, its unseen answer too, throughout.
    func agentRestartBegan(_ tile: ObjectID) {
        invalidateTerminalSessionObservation(tile)
        restartingAgents[tile] = false
    }

    /// agent.restart of `tile` is over: a release held meanwhile (`agentRestartBegan`) applies
    /// unless the relaunch was recorded, which took its place.
    func agentRestartEnded(_ tile: ObjectID) {
        guard restartingAgents.removeValue(forKey: tile) == true, objects[tile] != nil else { return }
        try? releaseAgent(tile: tile)
    }

    /// The agent in `tile` was killed and is being relaunched (agent.restart): the tile runs
    /// `command` now (what a reboot reruns), its agent is `agent` (what it was, without what only
    /// the killed process knew: its draft and pid), and its lifecycle is unknown until the new
    /// agent reports, but for a `done` the user hasn't seen (`isUnseenDone`, the needs-you badge):
    /// that answer is still theirs to read, so the tile stays `done` through the relaunch, also
    /// through the relaunched agent's reports that start no turn (`reportLifecycle`), until the
    /// user sees it or the relaunched agent starts a turn (`working`), as without a restart. A
    /// turn that ended on an error (`isFailedTurn`) stays the same way, seen or not: it says why
    /// the agent stopped, which a relaunch doesn't change, and the relaunched agent has no error
    /// to report again. A release the killed agent sent as it exited was held
    /// (`agentRestartBegan`) and is replaced by this. Waits on approvals the killed agent had
    /// end, and the composer's prompts it never drained return their mentions to the tray, as
    /// when an agent exits. Recorded once the old session is confirmed gone and its agent session
    /// ended (`endAgentSession`), before the relaunch starts (ApiRouter.restart), so what the
    /// relaunched agent reports stays; a death of the killed agent's integration seen meanwhile
    /// (`agentExited`) isn't the relaunched one's.
    public func restartedAgent(tile: ObjectID, command: [String], agent: JSONValue) throws {
        let terminal = try object(tile)
        invalidateTerminalSessionObservation(tile)
        pendingApprovals[tile] = nil
        exitedAgents.remove(tile)
        relaunchedAgents.insert(tile)
        restartingAgents[tile] = nil
        let shown = terminal.props["lifecycle"]
        let lifecycle = shown.flatMap { Self.isUnseenDone($0) && !seenSinceWorking.contains(tile) || Self.isFailedTurn($0) ? $0 : nil } ?? .null
        try update(tile, props: .object(["command": .array(command.map(JSONValue.string)), "lifecycle": lifecycle, "agent": agent]), caller: tile)
        dropComposerPrompts(of: tile)
        onEvent?(.agentLifecycle(tile: tile, lifecycle: lifecycle))
    }

    /// A terminal `lifecycle` that is a `done` the user hasn't seen: the answer waiting for them
    /// (the needs-you list's `done`).
    static func isUnseenDone(_ lifecycle: JSONValue) -> Bool {
        lifecycle["state"]?.string == LifecycleState.done.rawValue && lifecycle["seen"]?.bool != true
    }

    /// A terminal lifecycle with an unresolved failure run, in any agent state.
    static func isFailedTurn(_ lifecycle: JSONValue) -> Bool {
        lifecycle["error"]?.string != nil
    }

    /// agent.restart relaunched the agent in `tile` and no agent has reported there since
    /// (`relaunchedAgents`): whatever the tile shows (the unseen answer of the agent it killed, or
    /// that answer seen), agent.wait waits for the relaunched agent's first report.
    func awaitsRelaunchedAgent(_ tile: ObjectID) -> Bool {
        relaunchedAgents.contains(tile)
    }

    // MARK: Follow mode

    /// Recent locations kept on a follow tile (`CodeProps.history`), newest first.
    public static let followHistoryLimit = 8

    /// Whether a follow report or history entry's `action` changed the file.
    public static func isEdit(_ action: String?) -> Bool { action == "edit" || action == "write" }

    /// Where a follow tile aims among an edit's hunks: the one spanning the most lines, the last
    /// of equals (an edit's substance tends to come after the imports it needed); nil for none.
    public nonisolated static func followAim(_ changes: [LineRange]) -> LineRange? {
        changes.enumerated().max { ($0.element.end - $0.element.start, $0.offset) < ($1.element.end - $1.element.start, $1.offset) }?.element
    }

    /// Re-aim the terminal's follow tile at `path`/`range`, creating the tile on first use, and
    /// record the location at the front of the tile's history with its `action`. An edit's
    /// `changes` (its hunks, as lines of the file now) are kept on the tile (`lastChanges`) for it
    /// to flash; without a `range` the tile aims at the hunk that matters most (`followAim`). A
    /// location already there moves to the front and stays an edit once edited. Past
    /// `followHistoryLimit`, the oldest reads go first, so every edit of a burst (an agent's
    /// parallel edits land within milliseconds) stays listed. Ignored (returns nil) while the
    /// terminal doesn't follow (`props.follow` false) and for files `FollowFilter` rejects:
    /// outside the board root, the terminal's cwd, and every other worktree of their
    /// repositories, scratch files in the temp directory, missing files, files over the code
    /// tile's size limit, images, and other binaries. The tile keeps its last real file. A file
    /// outside the root keeps its absolute path, so the tile diffs it in its own worktree.
    @discardableResult
    public func follow(tile: ObjectID, path: String, range: LineRange?, changes: [LineRange] = [], action: String) throws -> CanvasObject? {
        let terminal = try object(tile)
        guard terminal.props["follow"]?.bool != false else { return nil }
        let projects = [root.path] + [terminal.props["cwd"]?.string].compactMap { $0 }
        guard FollowFilter.follows(absoluteURL(path).path, projects: projects) else { return nil }
        let relative = relativePath(path)
        let changes = changes.filter { $0.start >= 1 }.map { LineRange(start: $0.start, end: max($0.start, $0.end)) }
        let range = range ?? Self.followAim(changes)
        let rangeValue: JSONValue = range?.json ?? .null
        var props: [String: JSONValue] = ["path": .string(relative), "followOf": .string(tile), "lastAction": .string(action), "range": rangeValue,
                                          "lastChanges": changes.isEmpty ? .null : .array(changes.map(\.json))]
        let existing = followTiles(of: tile).first
        var entry: [String: JSONValue] = ["path": .string(relative), "action": .string(action)]
        if range != nil { entry["range"] = rangeValue }
        var history = existing?.props["history"]?.array ?? []
        let same = { (other: JSONValue) in other["path"] == entry["path"] && other["range"] == entry["range"] }
        if !Self.isEdit(action), let earlier = history.first(where: same)?["action"], Self.isEdit(earlier.string) { entry["action"] = earlier }
        history.removeAll(where: same)
        history.insert(.object(entry), at: 0)
        // The newest entry is the current location: never the one to go.
        while history.count > Self.followHistoryLimit {
            history.remove(at: history[1...].lastIndex { !Self.isEdit($0["action"]?.string) } ?? history.count - 1)
        }
        props["history"] = .array(history)
        let follow: CanvasObject
        activityMuted = true
        defer { activityMuted = false }
        // The agent's bookkeeping, not anyone's choice: never an undo step (`unrecorded`).
        if let existing {
            follow = try unrecorded { try update(existing.id, props: .object(props), caller: tile) }
        } else {
            props["diffBase"] = .string("merge-base")
            // Beside its terminal, wholly in view when the terminal is on screen, smaller when
            // only that fits (the view never moves for an agent's tile).
            let size = Self.defaultSize(.code)
            follow = unrecorded {
                create(type: .code, props: .object(props.filter { $0.value != .null }),
                       frame: place(width: size.w, height: size.h, near: tile, shrinkingTo: Self.followMinimumSize), caller: tile)
            }
        }
        activityMuted = false
        let at = range.map { ":\($0.start)-\($0.end)" } ?? ""
        activity.record(.follow, actor: .agent(tile), rev: revision, id: follow.id, type: .code,
                        summary: "\(existing == nil ? "follow tile created" : "follow tile re-aimed") at \(relative)\(at) (\(action))")
        onEvent?(.followUpdated(tile: tile, follow: follow.id))
        return follow
    }

    /// The code tiles following `terminal` (one, unless an undo or a copy made more).
    public func followTiles(of terminal: ObjectID) -> [CanvasObject] {
        objects.values.filter { $0.type == .code && $0.props["followOf"]?.string == terminal }
    }

    /// What `codeFileVanished` did with the tile.
    public enum VanishedFile: Equatable, Sendable {
        /// A follow tile stepped back to the newest history entry whose file still exists.
        case steppedBack(path: String)
        /// A follow tile with nowhere left to go, or a ⌘-click preview, closed.
        case closed
        /// Not a follow tile or an unkept preview (the user's tiles stay as they are), or it no
        /// longer shows `path`.
        case kept
    }

    /// Code tile `id` shows `path`, which is on neither the disk nor the diff base (an agent
    /// wrote a scratch file and removed it). A follow tile never shows "file not found": it
    /// steps back to the newest history entry whose file still exists (`existing`, the history
    /// paths found on disk) and drops the entries that don't; with none left it closes, and the
    /// terminal keeps following (its next report brings the tile back). A ⌘-click preview the
    /// user hasn't kept closes. Neither is an undo step; the activity log credits the system.
    @discardableResult
    public func codeFileVanished(_ id: ObjectID, path: String, existing: Set<String>) -> VanishedFile {
        guard let tile = objects[id], tile.type == .code, tile.props["path"]?.string == path else { return .kept }
        let isPreview = codePreviews.values.contains { $0.tile == id }
        guard tile.props["followOf"]?.string != nil || isPreview else { return .kept }
        let remaining = FollowFallback.prune(tile.props["history"]?.array ?? [], vanished: path, existing: existing)
        activityMuted = true
        defer { activityMuted = false }
        guard tile.props["followOf"]?.string != nil, let back = remaining.first, let backPath = back["path"]?.string else {
            keepCode(id)
            // Deleted as a replay would: a closed follow tile otherwise turns its terminal's
            // following off, and nobody chose this.
            unrecorded {
                history.replaying = true
                defer { history.replaying = false }
                try? delete(id)
            }
            activity.record(.deleted, actor: .system, rev: revision, id: id, type: .code, summary: "closed \(ActivityLog.describe(tile)): \(path) was deleted")
            return .closed
        }
        let props: JSONValue = .object(["path": .string(backPath), "range": back["range"] ?? .null, "lastChanges": .null,
                                        "lastAction": back["action"] ?? .string("read"), "history": .array(remaining)])
        _ = try? update(id, props: props, actor: .system)
        activity.record(.follow, actor: .system, rev: revision, id: id, type: .code, summary: "follow tile stepped back to \(backPath): \(path) was deleted")
        return .steppedBack(path: backPath)
    }

    /// Turns a terminal's follow mode on (the next report creates its tile) or off (its follow
    /// tile goes), in one undo step.
    public func setFollowing(_ tile: ObjectID, _ on: Bool, caller: ObjectID? = nil) throws {
        guard try object(tile).type == .terminal else { throw BoardError.invalidParams("\(tile) is not a terminal tile") }
        try atomically {
            try update(tile, props: .object(["follow": .bool(on)]), caller: caller)
            if !on { for follow in followTiles(of: tile) { try delete(follow.id, caller: caller) } }
        }
    }

    /// Keep what a follow tile shows (`path`/`range`, which a user holding the tile may keep
    /// behind its props) as a permanent code tile beside it, with the same diff base.
    @discardableResult
    public func pin(_ follow: ObjectID, path: String, range: LineRange?) throws -> CanvasObject {
        let tile = try object(follow)
        var props: [String: JSONValue] = ["path": .string(path), "diffBase": tile.props["diffBase"] ?? .string("merge-base")]
        if let range { props["range"] = range.json }
        if let caption = tile.props["caption"] { props["caption"] = caption }
        return create(type: .code, props: .object(props), frame: place(width: tile.frame.w, height: tile.frame.h, near: follow))
    }

    /// Paths are stored relative to the board root when they live under it, also when reached
    /// through a symlink: git, language servers and shells report resolved paths (/private/tmp
    /// for a /tmp root), so a path outside the root as written is compared resolved as well.
    public func relativePath(_ path: String) -> String {
        isRemote ? Self.hostRelativePath(path, root: root.path) : Self.relativePath(path, root: root)
    }

    nonisolated static func hostRelativePath(_ path: String, root: String) -> String {
        let absolute = hostPath(path, under: root)
        let base = hostPath(root, under: "/")
        return absolute.hasPrefix(base + "/") ? String(absolute.dropFirst(base.count + 1)) : absolute
    }

    /// `path` (absolute, or relative to `root`) relative to `root` when it lies under it, else absolute.
    nonisolated public static func relativePath(_ path: String, root: URL) -> String {
        let absolute = path.hasPrefix("/") ? URL(fileURLWithPath: path).standardizedFileURL.path : root.appendingPathComponent(path).standardizedFileURL.path
        let rootPath = root.standardizedFileURL.path
        if absolute.hasPrefix(rootPath + "/") { return String(absolute.dropFirst(rootPath.count + 1)) }
        let real = GitDiffEngine.realPath(URL(fileURLWithPath: absolute)).path, realRoot = GitDiffEngine.realPath(root).path
        return real.hasPrefix(realRoot + "/") ? String(real.dropFirst(realRoot.count + 1)) : absolute
    }

    public func absoluteURL(_ path: String) -> URL {
        path.hasPrefix("/") ? URL(fileURLWithPath: path) : root.appendingPathComponent(path)
    }
}
