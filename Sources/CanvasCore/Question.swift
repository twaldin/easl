import Foundation

/// A question an agent (or a script on another machine) asks the user on the board (`type:
/// question`, schema `QuestionProps`): the question, options to pick from (one recommended),
/// context to look at, who asks, and, once the user answers, the answer. It replaces asking in
/// chat and polling for a pick: the user answers on the board, and the answer reaches the asker as
/// an `object.updated` event (`easl ask --wait`) and, when the asker is a terminal on the board, as
/// a mention on its next prompt (`Board.questionWritten`).
///
/// Lifecycle: open → answered | cancelled | expired, each final. Archiving is not a status:
/// `archived: true` on a closed question hides its tile and keeps how it ended. A closed question
/// archives itself `archiveAfter` seconds after its last write unless `keep` (`archiveAt`).
/// Validation (`problem`) is the one rule both servers apply, messages included (easld mirrors it).
public struct QuestionSpec: Equatable, Sendable {
    public enum Status: String, Sendable, CaseIterable {
        case open, answered, cancelled, expired
    }

    public struct Option: Equatable, Sendable {
        public var id: String
        public var label: String
        public var why: String?
    }

    public enum Context: Equatable, Sendable {
        case object(ObjectID)
        case url(String)
        case path(String, lines: LineRange?)

        /// How it reads in a mention and on the tile's link: the id, the URL, `path:12-20`.
        public var label: String {
            switch self {
            case .object(let id): id
            case .url(let url): url
            case .path(let path, let lines?): lines.start == lines.end ? "\(path):\(lines.start)" : "\(path):\(lines.start)-\(lines.end)"
            case .path(let path, nil): path
            }
        }
    }

    /// Who asks: a terminal on the board (`tile`), or a name (an agent elsewhere, a script),
    /// optionally on a host.
    public struct Asker: Equatable, Sendable {
        public var tile: ObjectID?
        public var name: String?
        public var host: String?

        /// `cos@mini`, `cos`, `terminal obj_…`, or `cos@mini (terminal obj_…)`.
        public var label: String {
            let named = name.map { name in host.map { "\(name)@\($0)" } ?? name }
            switch (named, tile) {
            case (let named?, let tile?): return "\(named) (terminal \(tile))"
            case (let named?, nil): return named
            case (nil, let tile?): return "terminal \(tile)"
            case (nil, nil): return "someone"
            }
        }
    }

    public struct Answer: Equatable, Sendable {
        public var option: String?
        public var note: String?
        /// How sure the user was, 0–1, on a question asked with `askConfidence`; nil when they left
        /// the slider alone, and on a question that doesn't ask.
        public var confidence: Double?
        /// Whether the picked option is the question's `correct` one: easl's, never the caller's.
        /// Nil on a note-only answer and on a question without `correct`.
        public var correct: Bool?
        public var at: Date?
        public var by: Actor?
    }

    public var question: String
    public var options: [Option]
    public var recommended: String?
    /// The id of the option that is right (`correct`): answering stamps `answer.correct` against it.
    public var correct: String?
    /// Whether the tile asks how sure the user is (`askConfidence`) and the answer may carry it.
    public var askConfidence: Bool
    public var context: [Context]
    public var asker: Asker?
    public var status: Status
    public var expiresAt: Date?
    public var answer: Answer?
    public var archived: Bool
    /// Never archived by the app (`archiveAt`); expiry and an explicit archive still apply.
    public var keep: Bool
    /// Seconds a closed question stays in view after its last write (`archiveAt`).
    public var archiveAfter: TimeInterval

    /// Reads stored or direct props, dropping unreadable answer fields.
    public init(_ props: JSONValue) {
        question = props["question"]?.string ?? ""
        options = (props["options"]?.array ?? []).compactMap { option in
            guard let id = option["id"]?.string, let label = option["label"]?.string else { return nil }
            return Option(id: id, label: label, why: option["why"]?.string)
        }
        recommended = props["recommended"]?.string
        correct = props["correct"]?.string
        askConfidence = props["askConfidence"]?.bool == true
        context = (props["context"]?.array ?? []).compactMap(Self.context)
        asker = props["asker"]?.object.map { _ in
            Asker(tile: props["asker"]?["tile"]?.string, name: props["asker"]?["name"]?.string, host: props["asker"]?["host"]?.string)
        }
        status = Self.status(of: props)
        expiresAt = props["expiresAt"]?.string.flatMap(Self.date)
        answer = props["answer"]?.object.map { _ in
            let by = props["answer"]?["by"].flatMap { try? $0.decode(Actor.self) }
            return Answer(option: props["answer"]?["option"]?.string, note: props["answer"]?["note"]?.string,
                          confidence: Self.confidence(props["answer"]?["confidence"]), correct: Self.correctness(props),
                          at: props["answer"]?["at"]?.string.flatMap(Self.date), by: by)
        }
        archived = props["archived"]?.bool == true
        keep = props["keep"]?.bool == true
        archiveAfter = props["archiveAfter"].flatMap(Self.archiveDelay) ?? Self.defaultArchiveAfter
    }

    static func confidence(_ value: JSONValue?) -> Double? {
        guard let number = value?.number, number.isFinite, (0...1).contains(number) else { return nil }
        return number
    }

    private static func correctness(_ props: JSONValue) -> Bool? {
        guard let key = props["correct"]?.string, let option = props["answer"]?["option"]?.string else { return nil }
        return option == key
    }

    static func normalized(_ props: JSONValue) -> JSONValue {
        guard var fields = props.object, var answer = fields["answer"]?.object else { return props }
        answer["confidence"] = confidence(answer["confidence"]).map(JSONValue.number)
        answer["correct"] = correctness(props).map(JSONValue.bool)
        fields["answer"] = .object(answer)
        return .object(fields)
    }

    static func normalized(_ object: CanvasObject) -> CanvasObject {
        guard object.type == .question else { return object }
        var object = object
        object.props = normalized(object.props)
        return object
    }

    /// `props.status`; a question without a status it knows is open.
    public static func status(of props: JSONValue) -> Status {
        props["status"]?.string.flatMap(Status.init) ?? .open
    }

    /// Still waiting on the user at `now`: open, and not past `expiresAt`.
    public static func isWaiting(_ props: JSONValue, at now: Date) -> Bool {
        guard status(of: props) == .open else { return false }
        return props["expiresAt"]?.string.flatMap(date).map { $0 > now } ?? true
    }

    /// When the app archives this question: `archiveAfter` past `updatedAt`, its last write. Nil
    /// while it is open, once archived, and when kept.
    public func archiveAt(_ updatedAt: Date) -> Date? {
        guard status != .open, !archived, !keep else { return nil }
        return updatedAt.addingTimeInterval(archiveAfter)
    }

    public static let defaultArchiveAfter: TimeInterval = 10
    static let archiveAfterRange: ClosedRange<TimeInterval> = 0...86_400

    /// `props.archiveAfter` as a delay: a number of seconds within `archiveAfterRange`; nil otherwise.
    static func archiveDelay(_ value: JSONValue) -> TimeInterval? {
        guard let seconds = value.number, archiveAfterRange.contains(seconds) else { return nil }
        return seconds
    }

    public func option(_ id: String?) -> Option? {
        id.flatMap { id in options.first { $0.id == id } }
    }

    // MARK: Validation

    private static let optionKeys: Set<String> = ["id", "label", "why"]
    private static let contextKeys: Set<String> = ["object", "url", "path", "lines"]
    private static let askerKeys: Set<String> = ["tile", "name", "host"]
    /// What a closed question still takes.
    private static let closedKeys: Set<String> = ["archived", "keep", "archiveAfter", "key", "zoom"]

    static let optionsShape = "an array of {id, label, why?}"
    static let answerShape = "an answered question needs answer: {option, note?} or {note}"

    /// `object.create` props of a question as stored: `status` open; when the call has a caller
    /// and names no asker, the calling terminal as `asker`; when it names no `archiveAfter` (or
    /// null), the host's `defaultDelay` (`Board.defaultQuestionArchiveAfter`) unless that is the
    /// historical 10, so boards without a host setting store their questions as before.
    public static func creating(_ props: JSONValue, caller: ObjectID?, defaultDelay: TimeInterval) -> JSONValue {
        var fields = props.object ?? [:]
        if fields["status"] == nil || fields["status"] == .null { fields["status"] = .string(Status.open.rawValue) }
        if fields["asker"] == nil || fields["asker"] == .null, let caller { fields["asker"] = .object(["tile": .string(caller)]) }
        if defaultDelay != defaultArchiveAfter, fields["archiveAfter"] == nil || fields["archiveAfter"] == .null {
            fields["archiveAfter"] = .number(defaultDelay)
        }
        return .object(fields)
    }

    /// Why `patch` can't be written: on create (`before` nil) the props as `creating` filled them,
    /// on update the patch of `before`, judged merged. Nil when it can. The rules run in order and
    /// the first that fails is the message (docs/contracts.md "Questions"; easld says the same).
    public static func problem(_ patch: JSONValue, before: CanvasObject?) -> String? {
        if let before {
            let old = before.props["status"]?.string ?? Status.open.rawValue
            if old != Status.open.rawValue, let keys = patch.object?.keys {
                for key in keys.sorted() where !closedKeys.contains(key) {
                    let value = patch[key] ?? .null
                    let same = value == .null ? before.props[key] == nil : before.props[key] == value
                    if !same { return "question \(before.id) is \(old): only archived, keep, and archiveAfter can change" }
                }
            }
        }
        let props = before.map { $0.props.merging(patch) } ?? patch
        func given(_ key: String) -> JSONValue? {
            guard let value = props[key], value != .null else { return nil }
            return value
        }
        guard let question = given("question")?.string, !trimmed(question).isEmpty else {
            return "a question needs props.question, a non-empty string"
        }
        guard let options = given("options")?.array else { return "a question needs props.options, \(optionsShape)" }
        var ids: [String] = []
        for (index, option) in options.enumerated() {
            guard let fields = option.object else { return "options[\(index)] must be {id, label, why?}" }
            if let unknown = fields.keys.sorted().first(where: { !optionKeys.contains($0) }) {
                return "options[\(index)] has unknown key \"\(unknown)\" (an option is {id, label, why?})"
            }
            guard let id = fields["id"]?.string, !id.isEmpty else { return "options[\(index)] needs an id, a non-empty string" }
            guard let label = fields["label"]?.string, !trimmed(label).isEmpty else { return "options[\(index)] needs a label, a non-empty string" }
            if let why = fields["why"], why != .null, why.string == nil { return "options[\(index)].why must be a string" }
            if ids.contains(id) { return "option id \"\(id)\" is used twice" }
            ids.append(id)
        }
        let idList = ids.isEmpty ? "none" : ids.joined(separator: ", ")
        if let recommended = given("recommended") {
            guard let id = recommended.string else { return "recommended must be an option id (\(idList))" }
            if !ids.contains(id) { return "recommended \"\(id)\" is not an option id (\(idList))" }
        }
        if let correct = given("correct") {
            guard let id = correct.string else { return "correct must be an option id (\(idList))" }
            if !ids.contains(id) { return "correct \"\(id)\" is not an option id (\(idList))" }
        }
        if let ask = given("askConfidence"), ask.bool == nil { return "askConfidence must be true or false" }
        if let context = given("context") {
            guard let items = context.array else { return "props.context must be an array of {object}, {url}, or {path, lines?}" }
            for (index, item) in items.enumerated() where Self.context(item) == nil {
                return "context[\(index)] must be {object: \"obj_…\"}, {url: \"…\"}, or {path: \"…\", lines?: {start, end}}"
            }
        }
        guard let asker = given("asker") else { return "a question needs props.asker, {name, host?}, when no terminal asks it (no caller)" }
        if !validAsker(asker) { return "asker must be {tile: \"obj_…\"} or {name, host?}" }
        guard let status = given("status")?.string.flatMap(Status.init) else { return "status must be open, answered, cancelled, or expired" }
        if before == nil, status != .open { return "a question is created open, not \(status.rawValue)" }
        if let expiresAt = given("expiresAt"), expiresAt.string.flatMap(date) == nil {
            return "expiresAt must be an ISO 8601 date-time, e.g. 2026-10-05T17:00:00Z"
        }
        if status == .answered {
            guard let answer = given("answer"), answer.object != nil else { return answerShape }
            var picked = false
            if let option = answer["option"], option != .null {
                guard let id = option.string else { return "answer.option must be an option id (\(idList))" }
                if !ids.contains(id) { return "answer.option \"\(id)\" is not an option id (\(idList))" }
                picked = true
            }
            var noted = false
            if let note = answer["note"], note != .null {
                guard let text = note.string else { return "answer.note must be a string" }
                noted = !trimmed(text).isEmpty
            }
            if !picked, !noted { return answerShape }
            if let confidence = answer["confidence"], confidence != .null {
                guard Self.confidence(confidence) != nil else { return "answer.confidence must be a number from 0 to 1" }
                guard given("askConfidence")?.bool == true else { return "answer.confidence goes with a question asked with askConfidence" }
            }
            if let correct = answer["correct"], correct != .null {
                let expected = given("correct")?.string.flatMap { right in answer["option"]?.string.map { $0 == right } }
                guard let flag = correct.bool, let expected, flag == expected else {
                    return "answer.correct is written by easl: it says whether the picked option is correct"
                }
            }
        } else if given("answer") != nil {
            return "answer goes with status answered"
        }
        if let archived = given("archived") {
            guard let flag = archived.bool else { return "archived must be true or false" }
            if flag, status == .open { return "an open question can't be archived: answer or cancel it first" }
        }
        if let keep = given("keep"), keep.bool == nil { return "keep must be true or false" }
        if let delay = given("archiveAfter"), archiveDelay(delay) == nil { return "archiveAfter must be a number of seconds from 0 to 86400" }
        return nil
    }

    private static func trimmed(_ text: String) -> String {
        text.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func isID(_ value: JSONValue?) -> Bool {
        value?.string.map(IDs.isID) ?? false
    }

    private static func validAsker(_ asker: JSONValue) -> Bool {
        guard let fields = asker.object, fields.keys.allSatisfy(askerKeys.contains) else { return false }
        if let tile = fields["tile"], !isID(tile) { return false }
        if let name = fields["name"], name.string?.isEmpty != false { return false }
        if let host = fields["host"], host.string == nil { return false }
        return fields["tile"] != nil || fields["name"] != nil
    }

    /// One `context` item: exactly one of `object` (an id), `url`, or `path` (with `lines` only
    /// beside a path); nil for anything else.
    static func context(_ item: JSONValue) -> Context? {
        guard let fields = item.object, fields.keys.allSatisfy(contextKeys.contains) else { return nil }
        let kinds = ["object", "url", "path"].filter { fields[$0] != nil }
        guard kinds.count == 1 else { return nil }
        if fields["lines"] != nil, kinds[0] != "path" { return nil }
        switch kinds[0] {
        case "object":
            guard isID(fields["object"]), let id = fields["object"]?.string else { return nil }
            return .object(id)
        case "url":
            guard let url = fields["url"]?.string, !url.isEmpty else { return nil }
            return .url(url)
        default:
            guard let path = fields["path"]?.string, !path.isEmpty else { return nil }
            guard let lines = fields["lines"] else { return .path(path, lines: nil) }
            guard let range = lines.object, Set(range.keys) == ["start", "end"],
                  let start = range["start"]?.number, let end = range["end"]?.number,
                  start == start.rounded(), end == end.rounded(), start >= 1, end >= start, end <= Double(Int.max / 2) else { return nil }
            return .path(path, lines: LineRange(start: Int(start), end: Int(end)))
        }
    }

    // MARK: Dates

    // ISO8601DateFormatter is thread-safe once configured (as `PageLog.isoFormatter`).
    nonisolated(unsafe) private static let stampFormat: ISO8601DateFormatter = {
        let format = ISO8601DateFormatter()
        format.formatOptions = [.withInternetDateTime]
        return format
    }()

    nonisolated(unsafe) private static let fractionalFormat: ISO8601DateFormatter = {
        let format = ISO8601DateFormatter()
        format.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return format
    }()

    #if DEBUG
    @TaskLocal static var observeDateParsing: (@Sendable () -> Void)?
    #endif

    /// An RFC 3339 date-time (`2026-10-05T17:00:00Z`, an offset, fractional seconds); nil otherwise.
    public static func date(_ text: String) -> Date? {
        #if DEBUG
        observeDateParsing?()
        #endif
        return stampFormat.date(from: text) ?? fractionalFormat.date(from: text)
    }

    /// How easl writes a moment (`answer.at`): UTC, whole seconds.
    public static func stamp(_ date: Date) -> String {
        stampFormat.string(from: date)
    }

    /// `80%`: how a confidence reads on the tile and in a mention.
    public static func percent(_ confidence: Double) -> String {
        guard Self.confidence(.number(confidence)) != nil else { return "—" }
        return "\(Int((confidence * 100).rounded()))%"
    }

    // MARK: Size

    /// A new question tile's width, and the rows its height is counted in: the title bar, the
    /// question, one row per option, the context links, the note field and the footer while it
    /// is open; once closed, the question over its answer (and note) and who answered when.
    public static let width = 460.0
    public static let openBase = 194.0
    public static let optionRow = 50.0
    public static let contextRow = 30.0
    /// The confidence slider's row on a question asked with `askConfidence`.
    public static let confidenceRow = 30.0
    public static let closedBase = 148.0
    public static let noteRow = 40.0

    /// The tile's frame size at 100% for these props (`object.create` without a frame,
    /// `object.measure`, `size: fit`): counted from the props, not measured, so every client
    /// and server agrees. Text that needs more scrolls inside the tile.
    public static func size(_ props: JSONValue) -> (w: Double, h: Double) {
        if status(of: props) == .open {
            let options = Double(props["options"]?.array?.count ?? 0)
            let context = props["context"]?.array?.isEmpty == false ? contextRow : 0
            let confidence = props["askConfidence"]?.bool == true ? confidenceRow : 0
            return (width, openBase + optionRow * options + context + confidence)
        }
        let note = props["answer"]?["note"]?.string.map { !trimmed($0).isEmpty } ?? false
        return (width, closedBase + (note ? noteRow : 0))
    }

    // MARK: Mentions

    /// What a mention of the question tells an agent, below its `[n] question obj_… "…"` line:
    /// the whole question, who asked and where it stands, the options (the recommended one
    /// marked), its context, and the answer.
    public static func mentionLines(_ props: JSONValue) -> [String] {
        let spec = QuestionSpec(props)
        var lines = ["    question: \(spec.question.replacingOccurrences(of: "\n", with: "\\n"))"]
        var state = ["asked by \(spec.asker?.label ?? "someone")", spec.status.rawValue]
        if spec.archived { state.append("archived") }
        if spec.status == .open, let expires = props["expiresAt"]?.string { state.append("expires \(expires)") }
        lines.append("    " + state.joined(separator: " · "))
        for option in spec.options {
            let recommended = option.id == spec.recommended ? " (recommended)" : ""
            lines.append("    [\(option.id)] \(option.label)\(recommended)\(option.why.map { ": \($0)" } ?? "")")
        }
        if !spec.context.isEmpty { lines.append("    context: \(spec.context.map(\.label).joined(separator: ", "))") }
        if spec.status == .answered, let answer = spec.answer {
            var parts: [String] = []
            if let id = answer.option { parts.append("[\(id)]" + (spec.option(id).map { " \($0.label)" } ?? "")) }
            if spec.correct != nil, let correct = answer.correct { parts.append(correct ? "correct" : "incorrect") }
            if let confidence = answer.confidence { parts.append("confidence: \(Self.percent(confidence))") }
            if let note = answer.note, !trimmed(note).isEmpty { parts.append("note: \"\(note.replacingOccurrences(of: "\n", with: "\\n"))\"") }
            let at = props["answer"]?["at"]?.string.map { " at \($0)" } ?? ""
            switch answer.by {
            case .agent(let tile)?: parts.append("by terminal \(tile)\(at)")
            case .user?: parts.append("by the user\(at)")
            case nil: if !at.isEmpty { parts.append(String(at.dropFirst())) }
            }
            lines.append("    answer: " + parts.joined(separator: " · "))
        }
        return lines
    }
}

extension Board {
    /// `object.create` props for a question: `QuestionSpec.creating` with this board's default
    /// delay, then validated.
    public func questionToCreate(_ props: JSONValue, caller: ObjectID?) throws -> JSONValue {
        let props = QuestionSpec.creating(props, caller: caller, defaultDelay: defaultQuestionArchiveAfter)
        if let problem = QuestionSpec.problem(props, before: nil) { throw BoardError.invalidParams(problem) }
        return props
    }

    /// What an update of question `id` writes: the patch validated, `answer.at` and `answer.by`
    /// stamped when it answers the question, and, when it closes the question and the call gave no
    /// frame, the frame shrunk to the closed tile (`closedFrame`). Anything else passes through.
    public func questionUpdate(_ id: ObjectID, props patch: JSONValue?, frame: Frame?, caller: ObjectID?, now: Date = Date()) throws -> (props: JSONValue?, frame: Frame?) {
        let before = try object(id)
        guard before.type == .question, var patch else { return (patch, frame) }
        if let problem = QuestionSpec.problem(patch, before: before) { throw BoardError.invalidParams(problem) }
        guard QuestionSpec.status(of: before.props) == .open else { return (patch, frame) }
        let status = QuestionSpec.status(of: before.props.merging(patch))
        if status == .answered, var answer = before.props.merging(patch)["answer"]?.object {
            answer["at"] = .string(QuestionSpec.stamp(now))
            answer["by"] = try JSONValue.encode(Actor(caller: caller))
            let merged = before.props.merging(patch)
            if let correct = merged["correct"]?.string, let option = answer["option"]?.string {
                answer["correct"] = .bool(option == correct)
            }
            patch = patch.merging(.object(["answer": .object(answer)]))
        }
        guard status != .open, frame == nil else { return (patch, frame) }
        return (patch, closedFrame(before, props: before.props.merging(patch)))
    }

    /// The user's answer from the tile: an option and/or a note, as `object.update` would write it.
    @discardableResult
    public func answerQuestion(_ id: ObjectID, option: String?, note: String?, confidence: Double? = nil) throws -> CanvasObject {
        var answer: [String: JSONValue] = [:]
        if let option { answer["option"] = .string(option) }
        if let note, !note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { answer["note"] = .string(note) }
        if let confidence { answer["confidence"] = .number(confidence) }
        return try writeQuestion(id, .object(["status": .string(QuestionSpec.Status.answered.rawValue), "answer": .object(answer)]))
    }

    /// Archives (hides) or brings back a closed question.
    @discardableResult
    public func archiveQuestion(_ id: ObjectID, _ archived: Bool = true) throws -> CanvasObject {
        try writeQuestion(id, .object(["archived": archived ? .bool(true) : .null]))
    }

    /// Closes an open question without an answer (the user dismissed it).
    @discardableResult
    public func cancelQuestion(_ id: ObjectID) throws -> CanvasObject {
        try writeQuestion(id, .object(["status": .string(QuestionSpec.Status.cancelled.rawValue)]))
    }

    private func writeQuestion(_ id: ObjectID, _ patch: JSONValue) throws -> CanvasObject {
        let written = try questionUpdate(id, props: patch, frame: nil, caller: nil)
        return try update(id, frame: written.frame, props: written.props)
    }

    /// A closing question's frame: no taller than the closed tile (at its zoom), where it was.
    /// Nil when it already is.
    func closedFrame(_ before: CanvasObject, props: JSONValue) -> Frame? {
        let size = QuestionSpec.size(props)
        let height = Double(ObjectZoom.zoomed(CGSize(width: size.w, height: size.h), zoom: ObjectZoom.of(props)).height)
        guard height < before.frame.h else { return nil }
        return Frame(x: before.frame.x, y: before.frame.y, w: before.frame.w, h: height)
    }

    /// The block header over an answered question's hand-off to its asker.
    static func answeredHeader(_ id: ObjectID) -> String { "Your question \(id) was answered (easl ask):" }

    /// After a write or a restore of a question (`Board.write`, `restore`): the hand-off of its
    /// answer waits for the asker only while the question is answered. One just answered is handed
    /// to its asker's terminal, when that is a terminal on this board, as a mention of the
    /// question delivered with its next prompt (`handOff`), never typed into what the agent is
    /// writing; a redo that brings the answer back hands it off again. One no longer answered (its
    /// answer undone, or reverted with a failed batch) takes back a hand-off not yet drained.
    func questionWritten(before: CanvasObject, after: CanvasObject) {
        let was = QuestionSpec.status(of: before.props), now = QuestionSpec.status(of: after.props)
        if was == .answered, now != .answered {
            withdrawAnswer(of: after.id)
            return
        }
        guard was == .open, now == .answered,
              let tile = after.props["asker"]?["tile"]?.string, objects[tile]?.type == .terminal else { return }
        _ = try? handOff([.object(after.id)], to: tile, from: nil, fromName: nil, header: Self.answeredHeader(after.id))
    }

    /// Drops the waiting hand-off of question `id`'s answer, from whichever terminal it waits for.
    private func withdrawAnswer(of id: ObjectID) {
        for (terminal, waiting) in handoffs {
            let left = waiting.filter { !isAnswerHandoff($0, of: id) }
            if left.count != waiting.count { handoffs[terminal] = left.isEmpty ? nil : left }
        }
    }

    private func isAnswerHandoff(_ handoff: Handoff, of id: ObjectID) -> Bool {
        handoff.from == nil && handoff.mention.target == .object(id) && handoff.header == Self.answeredHeader(id)
    }

    /// Still to be delivered: anything but a question's answer hand-off, and that one only while
    /// its question is there and answered (the drain's guard; `questionWritten` keeps it so).
    func handoffStands(_ handoff: Handoff) -> Bool {
        guard case .object(let id) = handoff.mention.target, isAnswerHandoff(handoff, of: id) else { return true }
        guard let question = objects[id], question.type == .question else { return false }
        return QuestionSpec.status(of: question.props) == .answered
    }

    /// Open questions whose `expiresAt` is at or before `now` become `expired`, frames shrunk as
    /// a closing question's are, written by the app itself (no undo step). Returns their ids. A
    /// remote board's questions expire on their host.
    @discardableResult
    public func expireQuestions(now: Date = Date()) -> [ObjectID] {
        guard !isRemote, !isClosed else { return [] }
        let due = objects.values.filter { object in
            guard object.type == .question else { return false }
            let spec = QuestionSpec(object.props)
            return spec.status == .open && spec.expiresAt.map { $0 <= now } == true
        }.map(\.id).sorted()
        for id in due {
            guard let before = objects[id] else { continue }
            let patch: JSONValue = .object(["status": .string(QuestionSpec.Status.expired.rawValue)])
            _ = try? update(id, frame: closedFrame(before, props: before.props.merging(patch)), props: patch, actor: .system)
        }
        return due
    }

    /// Closed questions whose `archiveAt` is at or before `now` become archived, status, answer and
    /// frame kept, written by the app itself (no undo step). Returns their ids. A remote board's
    /// questions archive on their host.
    @discardableResult
    public func archiveQuestions(now: Date = Date()) -> [ObjectID] {
        guard !isRemote, !isClosed else { return [] }
        let due = objects.values.compactMap { object -> ObjectID? in
            guard object.type == .question,
                  QuestionSpec(object.props).archiveAt(object.updatedAt).map({ $0 <= now }) == true else { return nil }
            return object.id
        }.sorted()
        for id in due {
            _ = try? update(id, props: .object(["archived": .bool(true)]), actor: .system)
        }
        return due
    }

    @discardableResult
    public func expireObjects(now: Date = Date()) -> [ObjectID] {
        guard !isRemote, !isClosed else { return [] }
        let due = objects.values.filter { $0.expires.map { $0.date <= now } == true }.map(\.id).sorted()
        for id in due where objects[id] != nil { try? delete(id, actor: .system) }
        return due
    }

    public func scheduleExpiry(now: Date = Date()) {
        guard !isRemote, !isClosed else { return }
        var next: Date?
        for object in objects.values {
            if let deadline = object.expires?.date { next = next.map { min($0, deadline) } ?? deadline }
            if let deadline = Self.managedLeaseExpiry(object) { next = next.map { min($0, deadline) } ?? deadline }
            guard object.type == .question else { continue }
            let spec = QuestionSpec(object.props)
            if let deadline = spec.status == .open ? spec.expiresAt : spec.archiveAt(object.updatedAt) {
                next = next.map { min($0, deadline) } ?? deadline
            }
        }
        guard let next else {
            expiryTimer?.cancel()
            expiryTimer = nil
            expiryDeadline = nil
            return
        }
        if expiryDeadline == next, expiryTimer != nil { return }
        expiryDeadline = next
        let timer: DispatchSourceTimer
        if let existing = expiryTimer {
            timer = existing
        } else {
            timer = DispatchSource.makeTimerSource(queue: .main)
            timer.setEventHandler { [weak self] in
                MainActor.assumeIsolated {
                    guard let self, !self.isClosed else { return }
                    self.expiryDeadline = nil
                    let now = Date()
                    self.expireObjects(now: now)
                    self.expireQuestions(now: now)
                    self.archiveQuestions(now: now)
                    self.expireManagedLeases(now: now)
                    self.scheduleExpiry()
                }
            }
            expiryTimer = timer
            timer.resume()
        }
        timer.schedule(wallDeadline: .now() + min(max(0, next.timeIntervalSince(now)), 24 * 3600))
    }

    /// Questions still waiting on the user, oldest first (the board's open-asks count).
    public func waitingQuestions(at now: Date = Date()) -> [CanvasObject] {
        objects.values.filter { $0.type == .question && QuestionSpec.isWaiting($0.props, at: now) }
            .sorted { ($0.createdAt, $0.id) < ($1.createdAt, $1.id) }
    }
}

extension BoardSnapshot {
    /// Archives the stored closed questions already past their `archiveAt` before a board is
    /// built from them (`BoardStore.load`). Only the flag changes: their `rev` and `updatedAt` and
    /// the board's revision stay, so a load is no write anyone sees and no undo step. True when
    /// any changed.
    mutating func archiveDueQuestions(now: Date) -> Bool {
        var changed = false
        for index in objects.indices where objects[index].type == .question {
            guard let due = QuestionSpec(objects[index].props).archiveAt(objects[index].updatedAt), due <= now else { continue }
            objects[index].props = objects[index].props.merging(.object(["archived": .bool(true)]))
            changed = true
        }
        return changed
    }
}
