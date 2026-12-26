// Package board is one canvas: its objects, revisions, the selection tray, agent lifecycle,
// attention markers, follow tiles and the activity log, with the events every change announces.
// It ports Sources/CanvasCore/Board.swift and its extensions. A Board is not safe for concurrent
// use: the router serialises all board work behind one lock, as Swift runs it on the main actor.
package board

import (
	"cmp"
	"fmt"
	"maps"
	"math"
	"slices"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/mention"
	"github.com/twaldin/easl/easld/internal/metrics"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/question"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/swiftjson"
	"github.com/twaldin/easl/easld/internal/textmeasure"
)

// Error is a board failure with its API error code (BoardError: not_found, conflict,
// invalid_params).
type Error struct {
	Code    string
	Message string
}

func (e *Error) Error() string { return e.Message }

func NotFound(format string, args ...any) error {
	return &Error{"not_found", fmt.Sprintf(format, args...)}
}

func Conflict(format string, args ...any) error {
	return &Error{"conflict", fmt.Sprintf(format, args...)}
}

func InvalidParams(format string, args ...any) error {
	return &Error{"invalid_params", fmt.Sprintf(format, args...)}
}

// Event names (BoardEvent.name).
const (
	EventObjectCreated    = "object.created"
	EventObjectUpdated    = "object.updated"
	EventObjectDeleted    = "object.deleted"
	EventTrayChanged      = "tray.changed"
	EventAgentLifecycle   = "agent.lifecycle"
	EventFollowUpdated    = "follow.updated"
	EventAttentionChanged = "attention.changed"
)

type approval struct {
	call    string
	message *string
}

type cascade struct {
	seq    int
	actor  Actor
	before model.Object
}

type refit struct {
	member string
	actor  Actor
	caller string
}

// Board is one canvas for one root directory.
type Board struct {
	id     string
	root   string
	closed bool
	// opening is this opening's name (Opening).
	opening string

	terminalHome string

	objects      map[string]model.Object
	groups       map[string]bool
	memberGroups map[string]map[string]bool // member ID to direct parent group IDs
	revision     int
	tray         []model.Mention
	// Delivered counts mentions that left the tray with a prompt or a commit since the board opened.
	Delivered int
	attention map[string]store.Attention
	// Repo is the repository this board is for; nil outside git.
	Repo             *store.RepoRecord
	workingWorktree  *store.Worktree
	promptTarget     store.PromptTargetState
	handoffs         map[string][]Handoff
	composerPrompts  map[string][]ComposerPrompt
	composerNotices  []composerNotice
	composerReceipts []map[string]any
	finalAnswers     map[string]string
	turnErrors       map[string]string
	// aliases are names terminals had before a rename, each still addressing its terminal
	// (AgentAddress) until another terminal on this board takes it; saved with the board.
	aliases map[string]string
	// messages are the out-of-band messages queued for each terminal, oldest first, until its
	// integration acks them (messages.go); saved with the board.
	messages map[string][]Message
	// htmlMessages are the page messages (canvasKit.send) queued for each terminal, oldest
	// first, until its integration acks their data (messages.go); saved with the board.
	htmlMessages map[string][]Message
	// htmlSendRate are each page's accepted send times inside the rate window; not saved.
	htmlSendRate map[string][]time.Time
	// exitedAgents are terminals whose message integration died without its release
	// (MessageIntegrationDied), until an agent reports there again or the tile is released;
	// saved with the board, since the protocol it cleared is.
	exitedAgents map[string]bool
	// agentSessions number each terminal's agent sessions (AgentSession).
	agentSessions map[string]int
	// droppedNotices are the terminals whose pending gesture notices a deletion in the open step
	// removed, handed on when it closes (flushDroppedNotices).
	droppedNotices map[string]bool
	// bouncing are messages bounced in the open step, handed on when it closes (flushBounces).
	bouncing []Bounce
	// createdTerminals and removedTerminals are the terminals created and deleted in the open
	// step, checked against objects when it closes (flushTerminals).
	createdTerminals []string
	removedTerminals []model.Object

	changedAt map[string]int
	// removedAt is the revision each deleted object went at, for the cursor reads that listed it;
	// one an undo brought back stays, and doesn't count (ListSince).
	removedAt map[string]int
	// reads counts the cursor reads of this opening, and listedArrows is what they listed.
	reads            int
	listedArrows     map[string]listedArrow
	keyHolders       map[string]map[string]bool
	seenSinceWorking map[string]bool
	// Whether a person wrote what an agent's tile says now (byHand).
	contentByHand    map[string]bool
	lifecycleSeq     map[string]int
	pendingApprovals map[string][]approval
	// relaunchedAgents are the terminals agent.restart relaunched (RestartedAgent) that no agent
	// has reported in since (Board.relaunchedAgents); saved with the board. A release meanwhile is
	// the killed agent's, sent as it exits after its session is gone, and leaves the relaunch's
	// record; agent.wait waits for the relaunched agent's first report (AwaitsRelaunchedAgent).
	relaunchedAgents map[string]bool
	// restartingAgents are the terminals agent.restart is killing and relaunching
	// (AgentRestartBegan) that it hasn't recorded the relaunch of yet, each with whether its agent
	// released meanwhile (Board.restartingAgents); in memory. That release waits: the relaunch's
	// record replaces it, a restart ending without one applies it (AgentRestartEnded).
	restartingAgents map[string]bool
	revHighWater     map[string]int
	pinnedRevision   *int
	// revisionSpent: a change found the board's revision, or an object's rev, at
	// model.MaxRevision, the last a board file holds exactly, and left it there: the write running
	// is refused (Sending).
	revisionSpent bool
	writesPaused  bool

	history       *history
	Activity      *ActivityLog
	activityMuted bool
	replayVerb    string
	replayActor   Actor
	cascades      map[string]cascade
	cascadeRev    int
	refitDeferral int
	pendingRefits []refit

	viewers    map[string]*viewerHistory
	viewerTick uint64

	workingDirectories map[string]string
	// unknown is the board file's top-level keys easld doesn't know, written back as they were.
	unknown map[string]any

	// OnEvent receives every event, in order (the registry broadcasts them).
	OnEvent func(model.Event)
	// OnMessagesBounced receives messages whose receiver's agent session ended before its
	// integration took them (the registry's router sends them back or logs them).
	OnMessagesBounced func(Bounce)
	// OnTerminals receives, once the outermost step closes, the terminals it created that are
	// still there (as they are then) and those it deleted that are still gone (as they last
	// were): a failed batch reverts both, so it reports neither (Board.onTerminalsEnded, plus the
	// created). The registry's router starts and ends the sessions of those easld owns.
	OnTerminals func(created, ended []model.Object)
	// OnNoticesDropped receives, once the outermost step closes, the terminals whose pending
	// gesture notices it deleted with their page (the registry's router rechecks their waits).
	OnNoticesDropped func(terminals []string)
	// OnChange is called after any persisted change (the store debounces saves).
	OnChange func()
	// OnRouted hears of each new routing of the board's arrows (SavedRouting).
	OnRouted func()
	// Viewport is the canvas rect a window shows; easld has none (nil), so placement ignores it.
	Viewport func() *model.Frame
	// Texts measures arrow captions for routing (DrawingStyle.arrowLabel); nil: arrows route
	// without their labels.
	Texts measure.Texts
	// routing is the board's first routing while it is made (FirstRouting), and first the same once
	// it is, until a read takes it.
	routing, first *FirstRouting
	// settled is the drawing layer's last routing (Board.settledRouting).
	settled *route.Result
	// steady is what settled was routed from, for which it stands; nil when nothing tells
	// (restoreRoutes).
	steady *routedFrom
	// edits counts changes to what routing reads of the objects (a create, a delete, a commit
	// routesAlike doesn't keep): all of the board routing reads.
	edits uint64
	// captions is labelItems as of the last edit it was asked at.
	captions *captions

	// Lock serialises timer callbacks with requests. A standalone board without one
	// leaves expiry to its caller.
	Lock              sync.Locker
	questionExpiry    *time.Timer
	expirySeq         int
	composerExpiry    *time.Timer
	composerExpirySeq int
	// settleHeld are the objects whose deletion past their expires, and the asks whose expiry or
	// archiving, easld couldn't send (settle, archiveDue), and when each is tried again;
	// composerHeld, the terminals whose composer queue's expiry it couldn't send
	// (ExpireComposerPrompts), and when it is tried again.
	settleHeld   map[string]time.Time
	composerHeld map[string]time.Time
	// defaultQuestionArchiveAfter is the host delay for a new question that names none.
	// The registry copies it on open; a standalone board is the historical 10. Not saved.
	defaultQuestionArchiveAfter float64
	// mentionIndex and names index the objects as they change (indexed): arrows and groups for
	// mention renders, terminals by their agent names' length for addresses.
	mentionIndex mention.Index
	names        map[int]map[string]string
	// MaxLine is the longest line easld sends, its newline included: an API write (Sending) that
	// would leave an object's object.get, the board's board.get, its own reply or an event it
	// announces longer is refused. The registry copies it onto each board it opens. 0: no limit.
	MaxLine int
	// tx is the API write running (Sending), nil when none is; journal, what the writes running
	// (Sending, Atomically) changed beside the objects, nil when none is.
	tx      *sending
	journal *journal
	// sized is what each object was last measured at, listedSum what they list as in board.get,
	// laterSum how much of that they may yet grow by with no write asked of them (laterSlack), and
	// unlisted the objects that have changed since (listedTotal); idsLen is what the objects' IDs
	// take in a list, each with a comma, and regionsLen what the IDs of the objects keyed
	// `branch:<name>` take so; attentionSum what board.get's attention markers take, each with a
	// comma, -1 until counted (attentionListLen); receiptsLen what its composerReceipts take, and
	// pendingReceiptsLen what they may come to with the receipts of the composer prompts queued,
	// -1 once either changed (receiptsListLen).
	// expiring is the objects with an expires (indexed), which easld deletes with no write asked
	// of it (vanishes); moving, how many objects easld may yet delete, expire or archive so, which
	// moves or hides them and routes the arrows anew (boardGetExact).
	sized                     map[string]jsonSizes
	listedSum, laterSum       int64
	idsLen, regionsLen        int
	unlisted                  map[string]bool
	expiring                  map[string]bool
	moving                    int
	attentionSum, receiptsLen int
	pendingReceiptsLen        int
	// filed is each object's JSON as its board file holds it, kept from the last save until the
	// object changes (indexed). Its bytes are never changed: a save writes them with no lock held.
	filed map[string][]byte
	// Clock is the time an object write stamps; nil is time.Now.
	Clock func() time.Time
}

// routedFrom is what a routing was routed from: the objects as of Board.edits, and the
// label sizes; with the board's routing from it for the arrows it leaves out (unrouted), once
// one is read.
type routedFrom struct {
	edits    uint64
	labels   map[string]route.Size
	unrouted map[string][]route.Point
}

// captions is every arrow with a caption, as of Board.edits: by id, and its chip as LabelSizes
// measures it.
type captions struct {
	edits uint64
	ids   []string
	items []measure.TextItem
}

// New is an empty board.
func New(id, root string) *Board {
	return &Board{
		id: id, root: root,
		objects: map[string]model.Object{}, attention: map[string]store.Attention{}, handoffs: map[string][]Handoff{},
		groups: map[string]bool{}, memberGroups: map[string]map[string]bool{},
		composerPrompts: map[string][]ComposerPrompt{},
		finalAnswers:    map[string]string{}, turnErrors: map[string]string{}, changedAt: map[string]int{},
		removedAt: map[string]int{}, listedArrows: map[string]listedArrow{},
		keyHolders: map[string]map[string]bool{}, seenSinceWorking: map[string]bool{}, contentByHand: map[string]bool{}, lifecycleSeq: map[string]int{},
		aliases: map[string]string{}, messages: map[string][]Message{}, htmlMessages: map[string][]Message{}, htmlSendRate: map[string][]time.Time{},
		pendingApprovals: map[string][]approval{}, relaunchedAgents: map[string]bool{}, restartingAgents: map[string]bool{}, exitedAgents: map[string]bool{}, agentSessions: map[string]int{}, droppedNotices: map[string]bool{}, revHighWater: map[string]int{}, history: newHistory(),
		Activity: NewActivityLog(DefaultActivityCapacity, nil), replayActor: UserActor, cascades: map[string]cascade{}, cascadeRev: -1,
		workingDirectories: map[string]string{}, promptTarget: store.PromptTargetState{FocusOrder: []string{}}, viewers: map[string]*viewerHistory{},
		defaultQuestionArchiveAfter: question.DefaultArchiveAfter,
		mentionIndex:                mention.NewIndex(), names: map[int]map[string]string{},
		sized: map[string]jsonSizes{}, filed: map[string][]byte{}, unlisted: map[string]bool{}, attentionSum: -1, receiptsLen: -1,
	}
}

// indexed keeps the board's indexes as an object changes from was (nil: new) to now (nil:
// gone): the objects whose later slack the change may change are measured again
// (unlistDependents), and the receipts its composer prompts may return counted again
// (partialReturns). Its JSON is no longer what the last save wrote (filed).
func (b *Board) indexed(was, now *model.Object) {
	if now != nil {
		b.unlist(now.ID, false)
		delete(b.filed, now.ID)
	} else if was != nil {
		b.unlist(was.ID, true)
		delete(b.filed, was.ID)
	}
	if was == nil && now != nil {
		b.idsLen += valueLen(now.ID) + 1
	} else if was != nil && now == nil {
		b.idsLen -= valueLen(was.ID) + 1
	}
	if was != nil {
		if was.Expires != nil {
			delete(b.expiring, was.ID)
		}
		if moves(*was) {
			b.moving--
		}
	}
	if now != nil {
		if now.Expires != nil {
			if b.expiring == nil {
				b.expiring = map[string]bool{}
			}
			b.expiring[now.ID] = true
		}
		if moves(*now) {
			b.moving++
		}
	}
	if reshapes(was, now) {
		if now != nil {
			b.unlistDependents(*now, was)
		} else {
			b.unlistDependents(*was, nil)
		}
		if len(b.composerPrompts) > 0 {
			b.receiptsLen = -1
		}
	}
	if was != nil {
		b.mentionIndex.Remove(*was)
		if name, named := AgentName(*was); named && was.Type == model.Terminal {
			delete(b.names[len(name)], was.ID)
			if len(b.names[len(name)]) == 0 {
				delete(b.names, len(name))
			}
		}
	}
	if now != nil {
		b.mentionIndex.Add(*now)
		if name, named := AgentName(*now); named && now.Type == model.Terminal {
			if b.names[len(name)] == nil {
				b.names[len(name)] = map[string]string{}
			}
			b.names[len(name)][now.ID] = name
		}
	}
	wasGroup := was != nil && was.Type == model.Group
	isGroup := now != nil && now.Type == model.Group
	if !wasGroup && !isGroup {
		return
	}
	if wasGroup && isGroup && model.Equal(was.Props["members"], now.Props["members"]) {
		return
	}
	if wasGroup {
		delete(b.groups, was.ID)
		for _, id := range groupMembers(*was) {
			parents := b.memberGroups[id]
			delete(parents, was.ID)
			if len(parents) == 0 {
				delete(b.memberGroups, id)
			}
		}
	}
	if isGroup {
		if b.groups == nil {
			b.groups = map[string]bool{}
		}
		b.groups[now.ID] = true
		for _, id := range groupMembers(*now) {
			parents := b.memberGroups[id]
			if parents == nil {
				if b.memberGroups == nil {
					b.memberGroups = map[string]map[string]bool{}
				}
				parents = map[string]bool{}
				b.memberGroups[id] = parents
			}
			parents[now.ID] = true
		}
	}
}

// MentionIndex is the board's arrows and groups as mention renders find them.
func (b *Board) MentionIndex() *mention.Index { return &b.mentionIndex }

// TileTitleHeight is a tile's title bar (RenderMath.tileTitleHeight).
const TileTitleHeight = 26.0

// FromSnapshot is a board as saved (Board.init(snapshot:)): stored frames and stacking migrated,
// what refers to missing objects dropped, and its objects as a board file loads them
// (normalizeStored): `props.scale` migrated, legacy group `name` → `title`, terminals saved working
// or blocked marked `restored`, group frames refit.
func FromSnapshot(s *store.Snapshot) *Board {
	b := fromSnapshot(s)
	b.normalizeStored()
	return b
}

// fromSnapshot is FromSnapshot with what easld can't open a board without, and nothing else: its
// format migrated, its asks' answers read anew (as the file was decoded, store.DecodeSnapshot),
// its attention markers stamped and its terminals saved working or blocked marked `restored`
// (MarkRestored), which keeps a prompt out of a dialog their agent may wait on until it reports
// again. For the registry, which opens it only as far as easld can send it so (openable), and
// normalizes the rest as far as easld can still send the board (loadStored).
func fromSnapshot(s *store.Snapshot) *Board {
	if s.Format == nil || *s.Format < store.Format {
		migrated := *s
		migrated.Objects = slices.Clone(s.Objects)
		migrated.MigrateFormat()
		s = &migrated
	}
	b := New(s.ID, s.Root)
	b.revision = s.Revision
	for _, o := range s.Objects {
		o = o.Clone()
		MarkRestored(o)
		// A record repeating an id replaces the one before it, in the indexes too.
		var was map[string]any
		if prev, repeated := b.objects[o.ID]; repeated {
			was = prev.Props
			b.indexed(&prev, &o)
		} else {
			b.indexed(nil, &o)
		}
		b.reindexKey(o.ID, was, o.Props)
		b.objects[o.ID] = o
		b.changedAt[o.ID] = s.Revision
	}
	b.tray = []model.Mention{}
	for _, m := range s.Tray {
		if b.allExist(model.MentionObjects(m.Target)) {
			b.tray = append(b.tray, m)
		}
	}
	for _, a := range s.Attention {
		if _, ok := b.objects[a.Object]; ok {
			if a.Stamp == "" {
				a.Stamp = AttentionStamp(a.RaisedAt)
			}
			b.attention[a.Object] = a
		}
	}
	if s.PromptTarget != nil {
		b.promptTarget = store.PromptTargetState{FocusOrder: append([]string{}, s.PromptTarget.FocusOrder...), Chosen: s.PromptTarget.Chosen}
		b.prunePromptTarget()
	}
	for k, v := range s.FinalAnswers {
		if _, ok := b.objects[k]; ok {
			b.finalAnswers[k] = v
		}
	}
	for k, v := range s.TurnErrors {
		if _, ok := b.objects[k]; ok {
			b.turnErrors[k] = v
		}
	}
	for k, v := range s.LifecycleSeq {
		tile, _, _ := strings.Cut(k, "|")
		if _, ok := b.objects[tile]; ok {
			b.lifecycleSeq[k] = v
		}
	}
	for alias, tile := range s.Aliases {
		if o, ok := b.objects[tile]; ok && o.Type == model.Terminal {
			b.aliases[alias] = tile
		}
	}
	b.restoreMessages(s.Messages, s.HTMLMessages)
	for _, tile := range s.RelaunchedAgents {
		if o, ok := b.objects[tile]; ok && o.Type == model.Terminal {
			b.relaunchedAgents[tile] = true
		}
	}
	for _, tile := range s.ExitedAgents {
		if o, ok := b.objects[tile]; ok && o.Type == model.Terminal {
			b.exitedAgents[tile] = true
		}
	}
	if s.Repo != nil {
		r := *s.Repo
		r.Worktrees = append([]store.WorktreeRecord{}, s.Repo.Worktrees...)
		b.Repo = &r
	}
	b.unknown = s.Unknown
	return b
}

// stored is o as a board file loads it (Board.init(snapshot:)), o itself left as it is: its
// `props.scale` migrated (MigratedZoom), a question's answer normalized (question.Normalize), a
// legacy group `name` its `title`, a terminal saved working or blocked marked restored
// (MarkRestored); and whether that changes its props. Only an object any of that may change is
// copied.
func stored(o model.Object) (model.Object, bool) {
	_, scaled := o.Props["scale"]
	_, answered := o.Props["answer"].(map[string]any)
	_, named := o.Props["name"]
	_, lifecycle := o.Props["lifecycle"].(map[string]any)
	if !scaled && !(o.Type == model.Question && answered) && !(o.Type == model.Group && named) && !(o.Type == model.Terminal && lifecycle) {
		return o, false
	}
	n := MigratedZoom(o.Clone())
	if n.Type == model.Question {
		n.Props = question.Normalize(n.Props)
	}
	if n.Type == model.Group {
		if name, ok := n.Props["name"]; ok {
			delete(n.Props, "name")
			if _, has := n.Props["title"]; !has {
				n.Props["title"] = name
			}
		}
	}
	MarkRestored(n)
	return n, !model.Equal(n.Props, o.Props)
}

// normalizeStored makes the board what a board file loads as (FromSnapshot): each object as it
// loads (normalizeObject), then the groups refit around their members (refitStored), with no
// revision, stamp or step. Inside a write running (Sending), what it changes is kept to be put
// back. A board's close measures it so (reopening), and its opening as far as easld can still
// send the board (loadStored).
func (b *Board) normalizeStored() {
	for _, id := range b.sortedIDs() {
		b.normalizeObject(id)
	}
	b.refitStored()
}

// normalizeObject makes object id what a board file loads it as (stored), with no revision, stamp
// or step; whether that changed it.
func (b *Board) normalizeObject(id string) bool {
	o := b.objects[id]
	n, changed := stored(o)
	if !changed {
		return false
	}
	b.touch(id)
	b.indexed(&o, &n)
	b.reindexKey(id, o.Props, n.Props)
	b.objects[id] = n
	return true
}

// loadStored normalizes the board as its file loads it (normalizeStored) as API writes
// (Sending), as far as easld can still send it: all at once, else each object that changes on its
// own, then the refit. What would leave a line easld can't send stays as the file holds it, to be
// normalized as the board next opens: a `props.scale`, a group's legacy `name`, a group's frame.
// What easld can't open a board without is there as it opens, measured then (fromSnapshot,
// openable): a board stored by an older easld, or by the app, never opens past the line.
func (b *Board) loadStored() {
	if b.Sending(func() error { b.normalizeStored(); return nil }, nil) == nil {
		return
	}
	for _, id := range b.sortedIDs() {
		if _, changes := stored(b.objects[id]); changes {
			_ = b.Sending(func() error { b.normalizeObject(id); return nil }, nil)
		}
	}
	_ = b.Sending(func() error { b.refitStored(); return nil }, nil)
}

// openable refuses to open the board, as its file loads it with what easld can't open it without
// (fromSnapshot) and the opening it is named for, when easld couldn't send it so: when board.get,
// or, of a board whose objects easld rewrote as it loaded them or may never have sent (rewritten:
// an older format kept, which moves its tiles, folder boards taken in, or a repository board
// found in another file of the store, store.Load.Adopted), an object's object.get, reads past
// MaxLine. Measured as the lines read now, as they are at most and exactly once past it, as a
// write measures them (sendable). A board refused so isn't opened, and its file is left as it is.
func (b *Board) openable(rewritten bool) error {
	limit := b.MaxLine
	if limit <= 0 {
		return nil
	}
	if _, now := b.boardGetLens(); now > limit {
		if _, now = b.boardGetExact(b.routedFrames()); now > limit {
			return tooLarge("board %s would open with a %d-byte board.get, past the %d-byte line that easld can send", b.id, now, limit)
		}
	}
	if !rewritten {
		return nil
	}
	for _, id := range b.sortedIDs() {
		o := b.objects[id]
		n := b.objectGetLen(o)
		if now := n - b.sized[id].later; now > limit {
			if _, now = b.objectGetExact(o, n); now > limit {
				return tooLarge("board %s would open with a %d-byte object.get of %s, past the %d-byte line that easld can send", b.id, now, id, limit)
			}
		}
	}
	return nil
}

// MarkRestored marks saved working or blocked lifecycles as unconfirmed and fills legacy
// failure health from the object's last update time (in place).
func MarkRestored(o model.Object) {
	if o.Type != model.Terminal {
		return
	}
	if lc, ok := o.Props["lifecycle"].(map[string]any); ok {
		restoredMarks(lc, o.UpdatedAt, func(k string, v any) { lc[k] = v })
	}
}

// restoredMarks is what MarkRestored writes of lifecycle lc, saved at updatedAt, each key and its
// value given to set: what restoredSlack measures, too.
func restoredMarks(lc map[string]any, updatedAt time.Time, set func(k string, v any)) {
	if failure, _ := lc["error"].(string); strings.TrimSpace(failure) != "" {
		bounded := boundedTurnError(failure)
		set("error", bounded)
		if lc["message"] == failure {
			set("message", bounded)
		}
		if count, _ := TruncInt(lc["errorCount"]); count < 1 {
			set("errorCount", 1.0)
		}
		if since, _ := lc["errorSince"].(string); since == "" {
			set("errorSince", updatedAt.UTC().Format(time.RFC3339Nano))
		}
	}
	if st, _ := lc["state"].(string); st == "working" || st == "blocked" {
		set("restored", true)
	}
}

func (b *Board) prunePromptTarget() {
	order := b.promptTarget.FocusOrder[:0]
	for _, id := range b.promptTarget.FocusOrder {
		if _, ok := b.objects[id]; ok {
			order = append(order, id)
		}
	}
	b.promptTarget.FocusOrder = order
	if _, ok := b.objects[b.promptTarget.Chosen]; !ok {
		b.promptTarget.Chosen = ""
	}
}

// MigratedZoom is ObjectZoom.migrated: a `props.scale` saved before `zoom` becomes a tile's
// content zoom, a text shape's textSize, or nothing (images); a zoom/textSize already there wins.
func MigratedZoom(o model.Object) model.Object {
	scale, ok := o.Props["scale"]
	if !ok {
		return o
	}
	delete(o.Props, "scale")
	key := ""
	if o.Type.IsTile() && o.Type != model.Image && o.Type != model.Video {
		key = "zoom"
	} else if o.Type == model.Shape && o.Props["kind"] == "text" {
		key = "textSize"
	}
	if key != "" {
		if _, has := o.Props[key]; !has {
			if v, ok := scale.(float64); ok && !math.IsInf(v, 0) && !math.IsNaN(v) && v > 0 && math.Abs(v-1) >= 0.001 {
				o.Props[key] = v
			}
		}
	}
	return o
}

// Snapshot is the board as saved (Board.snapshot).
func (b *Board) Snapshot() *store.Snapshot {
	s := b.snapshotBesideObjects()
	for _, o := range b.objects {
		s.Objects = append(s.Objects, o.Clone())
	}
	store.SortObjects(s.Objects)
	return s
}

// Saving is Snapshot for a save, which only encodes it: the objects are their JSON, encoded again
// only for those that changed since the last one, and nothing of the rest is copied.
func (b *Board) Saving() *store.Snapshot {
	type filed struct {
		z    float64
		id   string
		json []byte
	}
	list := make([]filed, 0, len(b.objects))
	for id, o := range b.objects {
		json, kept := b.filed[id]
		if !kept {
			var err error
			if json, err = swiftjson.EncodeCompact(o.WriteFile); err != nil {
				// NaN or infinity: encoding the snapshot fails on it too, and the file stays as it was.
				return b.Snapshot()
			}
			b.filed[id] = json
		}
		list = append(list, filed{o.Z, id, json})
	}
	// As store.SortObjects orders them.
	slices.SortFunc(list, func(x, y filed) int { return cmp.Or(cmp.Compare(x.z, y.z), cmp.Compare(x.id, y.id)) })
	s := b.snapshotBesideObjects()
	s.Filed = make([][]byte, len(list))
	for i, o := range list {
		s.Filed[i] = o.json
	}
	return s
}

func (b *Board) snapshotBesideObjects() *store.Snapshot {
	format := store.Format
	s := &store.Snapshot{Format: &format, ID: b.id, Root: b.root, Revision: b.revision, HasTray: true}
	s.Tray = append([]model.Mention{}, b.tray...)
	if len(b.attention) > 0 {
		for _, a := range b.attention {
			s.Attention = append(s.Attention, a)
		}
		sort.Slice(s.Attention, func(i, j int) bool { return s.Attention[i].Object < s.Attention[j].Object })
	}
	if len(b.promptTarget.FocusOrder) > 0 || b.promptTarget.Chosen != "" {
		p := store.PromptTargetState{FocusOrder: append([]string{}, b.promptTarget.FocusOrder...), Chosen: b.promptTarget.Chosen}
		s.PromptTarget = &p
	}
	if len(b.finalAnswers) > 0 {
		s.FinalAnswers = copyMap(b.finalAnswers)
	}
	if len(b.turnErrors) > 0 {
		s.TurnErrors = copyMap(b.turnErrors)
	}
	if len(b.lifecycleSeq) > 0 {
		s.LifecycleSeq = copyMap(b.lifecycleSeq)
	}
	if len(b.aliases) > 0 {
		s.Aliases = copyMap(b.aliases)
	}
	if len(b.messages) > 0 {
		s.Messages = map[string][]Message{}
		for tile, waiting := range b.messages {
			s.Messages[tile] = append([]Message{}, waiting...)
		}
	}
	if len(b.htmlMessages) > 0 {
		s.HTMLMessages = map[string][]Message{}
		for tile, waiting := range b.htmlMessages {
			s.HTMLMessages[tile] = append([]Message{}, waiting...)
		}
	}
	if len(b.relaunchedAgents) > 0 {
		s.RelaunchedAgents = slices.Sorted(maps.Keys(b.relaunchedAgents))
	}
	if len(b.exitedAgents) > 0 {
		s.ExitedAgents = slices.Sorted(maps.Keys(b.exitedAgents))
	}
	if b.Repo != nil {
		r := *b.Repo
		r.Worktrees = append([]store.WorktreeRecord{}, b.Repo.Worktrees...)
		s.Repo = &r
	}
	s.Unknown = b.unknown // never changed after load, so the snapshot may share it
	return s
}

func copyMap[V any](m map[string]V) map[string]V {
	out := make(map[string]V, len(m))
	for k, v := range m {
		out[k] = v
	}
	return out
}

// --- reading ---

// Objects is the board's objects by id; callers must not change it.
func (b *Board) Objects() map[string]model.Object { return b.objects }

// ID is the board's id.
func (b *Board) ID() string { return b.id }

// Root is the directory the board is for (a repository board's canonical root).
func (b *Board) Root() string { return b.root }

// Opening names this opening of the board: the registry gives a board a new one each time it
// opens it, so a write that names an earlier one is refused rather than applied to a board that
// has closed and opened again since. "" for a board no registry opened.
func (b *Board) Opening() string { return b.opening }

// TerminalHome is the board host's terminal owner home, or empty when unknown.
func (b *Board) TerminalHome() string { return b.terminalHome }

// SetRoot follows a moved root (a renamed checkout keeps its board).
func (b *Board) SetRoot(root string) { b.root = root }

func (b *Board) Revision() int         { return b.revision }
func (b *Board) Tray() []model.Mention { return b.tray }
func (b *Board) FinalAnswer(tile string) (string, bool) {
	s, ok := b.finalAnswers[tile]
	return s, ok
}
func (b *Board) TurnError(tile string) (string, bool) {
	s, ok := b.turnErrors[tile]
	return s, ok
}

// Object is the object id, or not_found "object <id>".
func (b *Board) Object(id string) (model.Object, error) {
	o, ok := b.objects[id]
	if !ok {
		return o, NotFound("object %s", id)
	}
	return o, nil
}

// Changed is the objects changed after board revision cursor (board.get since), sorted.
func (b *Board) Changed(since int) []string {
	var out []string
	for id, rev := range b.changedAt {
		if rev > since {
			out = append(out, id)
		}
	}
	sort.Strings(out)
	return out
}

func (b *Board) sortedIDs() []string {
	ids := make([]string, 0, len(b.objects))
	for id := range b.objects {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	return ids
}

func (b *Board) allExist(ids []string) bool {
	for _, id := range ids {
		if _, ok := b.objects[id]; !ok {
			return false
		}
	}
	return true
}

// emit announces an event; a write running (Sending) holds it until it is let go.
func (b *Board) emit(name string, data any) {
	if b.tx != nil {
		b.tx.events = append(b.tx.events, heldEvent{Event: model.Event{Name: name, Data: data}})
		return
	}
	if b.OnEvent != nil {
		b.OnEvent(model.Event{Name: name, Data: data})
	}
}

// emitObject announces o, as a write has just left it, created or updated: a write that measures
// (Sending with MaxLine) counts its line from what o measures at (sizesOf), not by writing it.
func (b *Board) emitObject(name string, o model.Object) {
	b.emit(name, o.APIJSON())
	if b.measuring() {
		b.tx.events[len(b.tx.events)-1].line = b.eventLine(name, b.sizesOf(o).sent)
	}
}

// changed has what the board saves saved (OnChange); a write running (Sending) once it is let go.
func (b *Board) changed() {
	if b.tx != nil {
		b.tx.changed = true
		return
	}
	if b.OnChange != nil {
		b.OnChange()
	}
}

// now is the time a write stamps.
func (b *Board) now() time.Time {
	if b.Clock != nil {
		return b.Clock()
	}
	return time.Now()
}

// DefaultSize is the frame size a new object gets without one (Board.defaultSize).
func DefaultSize(t model.ObjectType) (float64, float64) { return model.DefaultSize(t) }

// PlaceNew sizes and places an unframed object beside its placement anchor.
func (b *Board) PlaceNew(typ model.ObjectType, props map[string]any, near string, stacking bool) model.Frame {
	w, h := DefaultSize(typ)
	if typ == model.Question {
		w, h = question.Size(props)
	} else if typ == model.Code {
		w, h = b.NewCodeSize(props)
	}
	return b.Place(w, h, near, nil, stacking)
}

// --- objects ---
// Expiry changes a deadline when supplied. At nil clears it; omission keeps it.
type Expiry struct {
	At *time.Time
}

// Create adds an object (Board.create). Without a frame it is placed beside the caller, or at
// the viewport's center (the origin without one); a group's frame follows its members. As in
// write, a group around members that reach past the float range has no frame a board file
// holds: its create is refused before anything is written.
func (b *Board) Create(typ model.ObjectType, props map[string]any, frame *model.Frame, parent, caller string, expiry ...Expiry) (model.Object, error) {
	return b.CreateWithID("", typ, props, frame, parent, caller, expiry...)
}

// CreateWithID lets a batch resolve references to a create before applying its ops.
func (b *Board) CreateWithID(id string, typ model.ObjectType, props map[string]any, frame *model.Frame, parent, caller string, expiry ...Expiry) (model.Object, error) {
	if id == "" {
		id = model.NewID("obj")
	}
	z := 0.0
	first := true
	for _, o := range b.objects {
		if first || o.Z > z {
			z = o.Z
		}
		first = false
	}
	z++
	if props == nil {
		props = map[string]any{}
	}
	props, _ = model.Clone(props).(map[string]any)
	if typ == model.Browser {
		delete(props, "urlIntent")
	}
	w, h := DefaultSize(typ)
	if typ == model.Terminal {
		props = b.stampingWorktree(props)
	}
	now := b.now()
	o := model.Object{ID: id, Type: typ, Z: z, Rev: 1, Parent: parent, CreatedBy: model.ActorFor(caller), CreatedAt: now, UpdatedAt: now, ContentUpdatedAt: now, ContentRev: 1, Props: props}
	if len(expiry) > 0 && expiry[0].At != nil {
		at := *expiry[0].At
		o.Expires = &at
	}
	if frame != nil {
		o.Frame = *frame
	} else {
		o.Frame = model.Frame{W: w, H: h}
	}
	if fitted, ok := b.fittedFrame(o); ok {
		if !finite(fitted) {
			return model.Object{}, InvalidParams("a group can't fit around those members: that frame is past what a board file holds")
		}
		o.Frame = fitted
	} else if frame == nil {
		o.Frame = b.PlaceNew(typ, props, caller, true)
	}
	b.commit(o)
	if b.measuring() {
		b.wrote(o, b.measured(o))
	}
	b.countWrite(caller, "")
	b.history.record(change{kind: changeCreated, object: o}, o.CreatedBy)
	if !b.history.isOpen() {
		b.fileStep()
	}
	if typ == model.Terminal {
		keepValue(b, &b.createdTerminals)
		b.createdTerminals = append(b.createdTerminals, o.ID)
	}
	b.log(KindCreated, o, ActorFor(caller), "created "+Describe(o)+" at "+Position(b.ReportedOne(o).Frame), "", nil)
	b.emitObject(EventObjectCreated, o)
	// A create opens no step of its own: outside one it is reported now.
	b.flushTerminals()
	return o, nil
}

// Update patches an object (Board.update); a group with visible members derives its frame.
// actor credits the activity log entry to someone other than the caller ("" for the caller);
// the system's writes are never recorded.
func (b *Board) Update(id string, rev *int, frame *model.Frame, z *float64, props map[string]any, caller string, actor Actor, expiry ...Expiry) (model.Object, error) {
	return b.update(id, rev, frame, z, props, caller, actor, false, expiry...)
}

// ReportBrowserURL records an observed page commit without creating navigation intent.
func (b *Board) ReportBrowserURL(id, url, caller string, actor Actor) (model.Object, error) {
	return b.update(id, nil, nil, nil, map[string]any{"url": url}, caller, actor, true)
}

func (b *Board) update(id string, rev *int, frame *model.Frame, z *float64, props map[string]any, caller string, actor Actor, observedURL bool, expiry ...Expiry) (model.Object, error) {
	if actor == SystemActor {
		var out model.Object
		err := b.unrecorded(func() error {
			var err error
			out, err = b.write(id, rev, frame, z, props, caller, actor, "", nil, observedURL, expiry...)
			return err
		})
		return out, err
	}
	return b.write(id, rev, frame, z, props, caller, actor, "", nil, observedURL, expiry...)
}

// Announce sends an ephemeral event. Nothing is stored.
func (b *Board) Announce(name string, data any) { b.emit(name, data) }

// WriteQuiet stores props without a rev bump, undo step or activity entry. A fill of a
// missing drawing machine uses it: the choice is visible and saved, and disconnect does
// not move it.
func (b *Board) WriteQuiet(id string, props map[string]any) error {
	before, err := b.Object(id)
	if err != nil {
		return err
	}
	b.commitBookkeeping(before, props)
	return nil
}

// WriteBookkeeping writes props the app keeps about an object rather than its content: stored,
// announced, but no rev, undo step or log.
func (b *Board) WriteBookkeeping(id string, props map[string]any) error {
	before, err := b.Object(id)
	if err != nil {
		return err
	}
	allowed := bookkeeping(before)
	var keys []string
	ok := true
	for k := range props {
		keys = append(keys, k)
		if !allowed[k] {
			ok = false
		}
	}
	if !ok {
		var names []string
		for k := range allowed {
			names = append(names, k)
		}
		sort.Strings(names)
		sort.Strings(keys)
		return InvalidParams("%s bookkeeping is %s, not %s", before.Type, swiftList(names), swiftList(keys))
	}
	b.commitBookkeeping(before, props)
	return nil
}

// swiftList prints a [String] as Swift's string interpolation does: ["a", "b"].
func swiftList(items []string) string {
	quoted := make([]string, len(items))
	for i, s := range items {
		quoted[i] = fmt.Sprintf("%q", s)
	}
	return "[" + strings.Join(quoted, ", ") + "]"
}

func (b *Board) commitBookkeeping(before model.Object, props map[string]any) {
	o := before.Clone()
	o.Props, _ = model.Merge(o.Props, props).(map[string]any)
	if model.Equal(anyMap(o.Props), anyMap(before.Props)) && o.Frame == before.Frame {
		return
	}
	prev, known := b.sized[o.ID]
	b.commit(o)
	b.measuredWrite(before, o, prev, known, props)
	metrics.Shared.Record("board.bookkeeping", 0, 0)
	b.emitObject(EventObjectUpdated, o)
}

func checkWriteRevision(o model.Object, rev *int) error {
	if rev != nil && *rev != o.Rev {
		return Conflict("object %s is at rev %d, not %d", o.ID, o.Rev, *rev)
	}
	if o.Rev >= model.MaxRevision {
		return Conflict("object %s is at rev %d, the last a board file holds exactly: it takes no further write", o.ID, o.Rev)
	}
	return nil
}

// write is update, re-bounding the groups that contain the object in the same step. refitting
// holds the groups already being re-bounded; cause marks a cascade of another change.
func (b *Board) write(id string, rev *int, frame *model.Frame, z *float64, props map[string]any, caller string, actor Actor, cause string, refitting map[string]bool, observedURL bool, expiry ...Expiry) (model.Object, error) {
	before, err := b.Object(id)
	if err != nil {
		return before, err
	}
	if err := checkWriteRevision(before, rev); err != nil {
		return before, err
	}
	if err := b.CheckKey(props, id); err != nil {
		return before, err
	}
	o := before.Clone()
	if len(expiry) > 0 {
		o.Expires = nil
		if expiry[0].At != nil {
			at := *expiry[0].At
			o.Expires = &at
		}
	}
	if frame != nil {
		o.Frame = *frame
	}
	if z != nil {
		o.Z = *z
	}
	if props != nil {
		intent, hasIntent := o.Props["urlIntent"]
		o.Props = model.MergeProps(o.Type, o.Props, props)
		if o.Type == model.Browser {
			if hasIntent {
				o.Props["urlIntent"] = intent
			} else {
				delete(o.Props, "urlIntent")
			}
		}
		if o.Type == model.Code {
			if _, given := props["anchor"]; !given {
				if !jsonEqualKey(o.Props, before.Props, "range") || !jsonEqualKey(o.Props, before.Props, "path") {
					delete(o.Props, "anchor")
				}
			}
		}
	}
	if o.Type == model.Terminal {
		if was, now := TerminalHost(before), TerminalHost(o); was != now {
			return before, InvalidParams("terminal %s runs on %s: a terminal's host can't change (create a terminal on %s instead)", id, hostName(was), hostName(now))
		}
	}
	fitted, fits := b.fittedFrame(o)
	if fits {
		// A group around members that reach past the float range has no frame a board file
		// holds. The write that would give it one is refused: a member joining fails with it, and
		// a member's own move (refitGroups) leaves the group the frame it had.
		if !finite(fitted) {
			return before, InvalidParams("group %s can't fit around its members: that frame is past what a board file holds", id)
		}
		o.Frame = fitted
	}
	o.ContentUpdatedAt = before.ContentTime()
	o.Rev++
	o.ContentRev = o.Rev
	o.UpdatedAt = b.now()
	if props != nil && !sameAuthoredPatch(before, o, props) {
		o.ContentUpdatedAt = o.UpdatedAt
	}
	updatedBy := model.ActorFor(caller)
	o.UpdatedBy = &updatedBy
	if o.Type == model.Browser && !observedURL {
		if url, present := props["url"]; present {
			if url, ok := url.(string); ok {
				o.Props["urlIntent"] = map[string]any{"url": url, "rev": float64(o.Rev), "actor": updatedBy.JSON()}
			} else {
				delete(o.Props, "urlIntent")
			}
		}
	}
	credited := actor
	if credited == "" {
		credited = ActorFor(caller)
	}
	prev, known := b.sized[id]
	b.history.begin()
	defer b.endStep()
	b.commit(o)
	b.measuredWrite(before, o, prev, known, props, setsItself[o.Type]...)
	b.countWrite(caller, cause)
	b.history.record(change{kind: changeUpdated, before: before, object: o,
		explicitGroupFrame: o.Type == model.Group && frame != nil && fitted.H == 0 && before.Frame != o.Frame, byHand: b.byHand(before)}, updatedBy)
	b.noteHand(before, o, credited)
	if changes, ok := Changes(before, o); ok {
		b.log(KindUpdated, o, credited, Describe(o)+": "+changes, cause, &before)
	}
	b.markMentionsEdited(before, o)
	b.emitObject(EventObjectUpdated, o)
	if o.Type == model.Question {
		b.questionWritten(before, o)
	}
	if before.Frame != o.Frame || before.Hidden() != o.Hidden() {
		b.refitGroups(id, credited, caller, refitting)
	}
	return o, nil
}

// TerminalHost is the machine terminal `o`'s session runs on (`props.host`, an ssh target); ""
// for the local one (HostedTerminal.host). It is fixed for the terminal's life: the live terminal
// stays attached where its session started, so a board naming another host (or none) would read
// its history from, and end, a session elsewhere.
func TerminalHost(o model.Object) string {
	host, _ := o.Props["host"].(string)
	return strings.Trim(host, " \t")
}

func hostName(host string) string {
	if host == "" {
		return "the local machine"
	}
	return host
}

func jsonEqualKey(a, b map[string]any, key string) bool {
	x, ok1 := a[key]
	y, ok2 := b[key]
	return ok1 == ok2 && model.Equal(x, y)
}

// Delete removes an object (Board.delete). In the same step arrows bound to it detach; a
// deleted terminal takes its follow tile; a closed follow tile stops its terminal following.
func (b *Board) Delete(id, caller string) error {
	return b.delete(id, caller, ActorFor(caller))
}

func (b *Board) delete(id, caller string, actor Actor) error {
	if _, ok := b.objects[id]; !ok {
		return NotFound("object %s", id)
	}
	b.touch(id)
	b.history.begin()
	defer b.endStep()
	b.detachArrows(id, actor, caller)
	removed, ok := b.objects[id]
	if !ok {
		return NotFound("object %s", id)
	}
	delete(b.objects, id)
	b.edits++
	b.indexed(&removed, nil)
	delete(b.changedAt, id)
	b.reindexKey(id, removed.Props, nil)
	b.forgetAliases(id)
	b.bumpRevision()
	b.removedAt[id] = b.revision
	delete(b.listedArrows, id)
	b.countWrite(caller, "")
	var unstaged []placedMention
	for i, m := range b.tray {
		if contains(model.MentionObjects(m.Target), id) {
			unstaged = append(unstaged, placedMention{index: i, mention: m})
		}
	}
	if len(unstaged) > 0 {
		b.history.record(change{kind: changeUnstaged, unstaged: unstaged}, model.ActorFor(caller))
	}
	b.history.record(change{kind: changeDeleted, object: removed}, model.ActorFor(caller))
	if removed.Type == model.Terminal {
		keepValue(b, &b.removedTerminals)
		b.removedTerminals = append(b.removedTerminals, removed)
	}
	b.log(KindDeleted, removed, actor, "deleted "+Describe(removed), "", nil)
	before := len(b.tray)
	kept := b.tray[:0:0]
	for _, m := range b.tray {
		if !contains(model.MentionObjects(m.Target), id) {
			kept = append(kept, m)
		}
	}
	if len(kept) != before {
		b.keepTray()
		b.tray = kept
	}
	b.forgetHandoffs(id)
	b.ForgetComposerPrompts(id)
	b.forgetMessages(removed)
	marked := b.dropMarker(id)
	b.changed()
	b.ScheduleQuestionExpiry()
	b.emit(EventObjectDeleted, map[string]any{"id": id})
	if len(b.tray) != before {
		b.trayChanged()
	}
	if marked {
		b.emit(EventAttentionChanged, map[string]any{"id": id, "active": false})
	}
	b.refitGroups(id, actor, caller, nil)
	if b.history.replaying {
		return nil
	}
	if removed.Type == model.Terminal {
		for _, f := range b.FollowTiles(id) {
			if err := b.delete(f.ID, caller, actor); err != nil {
				return err
			}
		}
	} else if of, ok := removed.Props["followOf"].(string); ok {
		// Only a terminal follows its follow tile: a tile that names another kind of object stops
		// nothing, and that object is left as it is (unfollowSlack reserves a terminal's room only).
		if terminal, ok := b.objects[of]; ok && terminal.Type == model.Terminal && terminal.Props["follow"] != false {
			_, _ = b.write(terminal.ID, nil, nil, nil, map[string]any{"follow": false}, caller, actor, "its follow tile was closed", nil, false)
		}
	}
	return nil
}

func contains(list []string, id string) bool {
	for _, x := range list {
		if x == id {
			return true
		}
	}
	return false
}

// log records a change. A cascade (cause set, with the object's state before it) hitting an
// object already cascaded in this revision by the same actor amends that entry to the net
// change, or drops it when the changes cancel out.
func (b *Board) log(kind string, o model.Object, actor Actor, summary, cause string, before *model.Object) {
	if b.activityMuted {
		return
	}
	if b.replayVerb != "" {
		b.Activity.Record(kind, b.replayActor, b.revision, o.ID, o.Type, b.replayVerb+": "+summary, "")
		return
	}
	if cause == "" || before == nil || kind != KindUpdated {
		b.Activity.Record(kind, actor, b.revision, o.ID, o.Type, summary, "")
		return
	}
	if b.cascadeRev != b.revision {
		keepValue(b, &b.cascades)
		keepValue(b, &b.cascadeRev)
		b.cascades = map[string]cascade{}
		b.cascadeRev = b.revision
	}
	first := *before
	if earlier, ok := b.cascades[o.ID]; ok && earlier.actor == actor {
		changes, ok := Changes(earlier.before, o)
		if !ok {
			b.Activity.Remove(earlier.seq)
			keep(b, b.cascades, o.ID)
			delete(b.cascades, o.ID)
			return
		}
		if b.Activity.Amend(earlier.seq, Describe(o)+": "+changes) {
			return
		}
		first = earlier.before
	}
	b.Activity.Record(kind, actor, b.revision, o.ID, o.Type, summary, cause)
	keep(b, b.cascades, o.ID)
	b.cascades[o.ID] = cascade{seq: b.Activity.Cursor(), actor: actor, before: first}
}

// restore puts an object's content back (same id and z), with a revision newer than any it
// has had. Restored browser URLs carry fresh intent so drawing clients can undo navigation.
func (b *Board) restore(o model.Object, intentActor model.Actor) {
	o.ContentUpdatedAt = o.ContentTime()
	previous, existed := b.objects[o.ID]
	high := b.revHighWater[o.ID]
	if existed && previous.Rev > high {
		high = previous.Rev
	}
	if o.Rev > high {
		high = o.Rev
	}
	if high < model.MaxRevision {
		o.Rev = high + 1
	} else {
		// A board file holds no later rev: the object keeps its, and the write running is refused.
		o.Rev = high
		b.revisionSpent = true
	}
	o.ContentRev = o.Rev
	if existed && o.Type == model.Browser && (!jsonEqualKey(previous.Props, o.Props, "url") || !jsonEqualKey(previous.Props, o.Props, "urlIntent")) {
		if url, ok := o.Props["url"].(string); ok {
			o.Props["urlIntent"] = map[string]any{"url": url, "rev": float64(o.Rev), "actor": intentActor.JSON()}
		} else {
			delete(o.Props, "urlIntent")
		}
	}
	b.commit(o)
	metrics.Shared.Record("board.undo", 0, 0)
	if existed {
		if changes, ok := Changes(previous, o); ok {
			b.log(KindUpdated, o, b.replayActor, Describe(o)+": "+changes, "", nil)
		}
		b.markMentionsEdited(previous, o)
		b.emitObject(EventObjectUpdated, o)
		if o.Type == model.Question {
			b.questionWritten(previous, o)
		}
	} else {
		b.log(KindCreated, o, b.replayActor, "restored "+Describe(o)+" at "+Position(b.ReportedOne(o).Frame), "", nil)
		b.emitObject(EventObjectCreated, o)
	}
}

func (b *Board) commit(o model.Object) {
	b.touch(o.ID)
	b.bumpRevision()
	var old map[string]any
	prev, existed := b.objects[o.ID]
	if existed {
		old = prev.Props
		b.indexed(&prev, &o)
	} else {
		b.indexed(nil, &o)
	}
	b.reindexKey(o.ID, old, o.Props)
	b.renamed(o.ID, old, o.Props, o.Type)
	b.objects[o.ID] = o
	if !existed || !routesAlike(prev, o) {
		b.edits++
	}
	b.changedAt[o.ID] = b.revision
	if o.Rev > b.revHighWater[o.ID] {
		b.revHighWater[o.ID] = o.Rev
	}
	b.changed()
	b.ScheduleQuestionExpiry()
}

// countWrite counts a change to the board's objects for `app.metrics`: `board.write` (and the
// caller among `writers`) for a create, update or delete; `board.refit` for a group re-fit
// around its members; `board.undo` for undo and redo.
func (b *Board) countWrite(caller, cause string) {
	switch {
	case b.history.replaying:
		metrics.Shared.Record("board.undo", 0, 0)
	case cause == GroupRefitCause:
		metrics.Shared.Record("board.refit", 0, 0)
	default:
		metrics.Shared.Record("board.write", 0, 0)
		writer := "user"
		if caller != "" {
			writer = "agent:" + caller
		}
		metrics.Shared.Offender("writers", writer, 0)
	}
}

func (b *Board) bumpRevision() {
	switch {
	case b.pinnedRevision != nil:
		b.revision = *b.pinnedRevision
	case b.revision < model.MaxRevision:
		b.revision++
	default:
		// A board file holds no later revision: the board keeps its, and the write running is
		// refused (Sending), never one wrapped round, or written as a double rounds it.
		b.revisionSpent = true
	}
}

// spentRevision is the error of a write that would take board b's revision, or an object's rev,
// past model.MaxRevision: the board takes no such write.
func spentRevision(b *Board) error {
	return Conflict("board %s is at revision %d: the write would take it, or an object's rev, past %d, the last a board file holds exactly", b.id, b.revision, model.MaxRevision)
}

// endStep closes a step opened with history.begin; when the outermost one closes, the messages
// it bounced are handed on (flushBounces) and its terminals reported (flushTerminals).
func (b *Board) endStep() {
	b.history.depth--
	if !b.history.isOpen() {
		b.fileStep()
	}
	b.flushBounces()
	b.flushComposerNotices()
	b.flushTerminals()
	b.flushDroppedNotices()
}

// flushTerminals hands OnTerminals, once no step is open, the terminals created since that are
// still there and those deleted since that are still gone, each once, in the order it happened.
// A terminal created and deleted in the same step is neither: nothing started it.
func (b *Board) flushTerminals() {
	if b.holding() || (len(b.createdTerminals) == 0 && len(b.removedTerminals) == 0) {
		return
	}
	createdIDs, removed := b.createdTerminals, b.removedTerminals
	b.createdTerminals, b.removedTerminals = nil, nil
	seen := map[string]bool{}
	var created, ended []model.Object
	for _, id := range createdIDs {
		seen[id] = true
		if o, ok := b.objects[id]; ok {
			created = append(created, o)
		}
	}
	for _, o := range removed {
		if _, back := b.objects[o.ID]; !back && !seen[o.ID] {
			ended = append(ended, o)
			// A message prepared for the agent session there is never queued for a terminal an
			// undo brings back (AgentSession).
			b.agentSessions[o.ID]++
		}
		seen[o.ID] = true
	}
	if (len(created) > 0 || len(ended) > 0) && b.OnTerminals != nil {
		b.OnTerminals(created, ended)
	}
}

// Atomically runs body as one step and one board revision; when it fails, every change it made
// is reverted (announced as normal changes, logged as "reverted (batch failed)"), the rest it
// changed of the board is put back as it was (an answer it handed off withdrawn, the queue,
// mentions, final answers and old names a delete took restored, the tray's mentions as staged
// and edited before, a marker a delete took raised again and announced), and the error returned.
// Inside an API write (Sending), the write puts back the rest, revisions too, unheard.
func (b *Board) Atomically(body func() error) error {
	outermost := b.pinnedRevision == nil
	if outermost {
		if b.revision >= model.MaxRevision {
			return spentRevision(b)
		}
		pinned := b.revision + 1
		b.pinnedRevision = &pinned
	}
	b.history.begin()
	mark := b.history.mark()
	b.journalBegin()
	defer func() {
		b.journalEnd()
		b.endStep()
		if outermost {
			b.pinnedRevision = nil
		}
	}()
	if err := body(); err != nil {
		b.replayVerb, b.replayActor = "reverted (batch failed)", SystemActor
		b.revert(b.history.discard(mark))
		b.replayVerb, b.replayActor = "", UserActor
		b.putBackSince()
		b.scheduleComposerExpiry()
		return err
	}
	return nil
}

// InStep: a step is open (a batch reports its arrows once it closes).
func (b *Board) InStep() bool { return b.history.isOpen() }

// --- arrows as reported ---

// ArrowPaths is each arrow's routed line as the app's drawing layer has it (Board.arrowPath:
// ShapeLayer's settled routing, through document coordinates), else routed from object frames
// (BoardGeometry, from the settled routing). Arrows whose ends are gone have none. Outside a
// step the drawing layer's routing settles first (settleArrows), so it reflects every change.
func (b *Board) ArrowPaths(ids []string) map[string][]route.Point {
	paths := map[string][]route.Point{}
	if len(ids) == 0 {
		return paths
	}
	labels, _ := b.LabelSizes(b.Texts)
	drawn := b.drawnRouting(labels, !b.history.isOpen())
	var missing []string
	for _, id := range ids {
		if path, ok := drawn.DrawnPath(id); ok && len(path) >= 2 {
			paths[id] = path
		} else {
			missing = append(missing, id)
		}
	}
	if len(missing) > 0 {
		for id, path := range b.unrouted(missing) {
			if _, ok := paths[id]; !ok {
				paths[id] = path
			}
		}
	}
	return paths
}

// unrouted is the board's routing from object frames on from settled (route.Geometry.Routes) of
// the arrows `ids`; kept as long as settled stands.
func (b *Board) unrouted(ids []string) map[string][]route.Point {
	geometry := route.Geometry{Objects: b.objects, Settled: b.settled}
	if b.steady == nil || b.steady.edits != b.edits {
		return geometry.Routes(nil, ids)
	}
	if b.steady.unrouted == nil {
		b.steady.unrouted = geometry.Routes(nil, nil)
	}
	paths := map[string][]route.Point{}
	for _, id := range ids {
		if path, ok := b.steady.unrouted[id]; ok {
			paths[id] = slices.Clone(path)
		}
	}
	return paths
}

// Reported is objects as the API reports them: an arrow's frame is the bounds of its routed
// line, everything else as stored.
func (b *Board) Reported(list []model.Object) []model.Object {
	reported, _ := b.ReportedPaths(list)
	return reported
}

// ReportedPaths is Reported, with the routed line of each arrow in list that has one (ArrowPaths).
func (b *Board) ReportedPaths(list []model.Object) ([]model.Object, map[string][]route.Point) {
	var arrows []string
	for _, o := range list {
		if o.Type == model.Arrow {
			arrows = append(arrows, o.ID)
		}
	}
	if len(arrows) == 0 {
		return list, nil
	}
	paths := b.ArrowPaths(arrows)
	out := make([]model.Object, len(list))
	for i, o := range list {
		if path, ok := paths[o.ID]; ok && len(path) > 0 {
			o.Frame = route.Bounds(path)
		}
		out[i] = o
	}
	return out, paths
}

func (b *Board) ReportedOne(o model.Object) model.Object { return b.Reported([]model.Object{o})[0] }

// detachArrows gives every arrow bound to id a free end where it last attached, as a cascade of
// the delete.
func (b *Board) detachArrows(id string, actor Actor, caller string) {
	type bound struct {
		arrow model.Object
		spec  route.ArrowSpec
	}
	var list []bound
	for _, aid := range b.sortedIDs() {
		a := b.objects[aid]
		if a.Type != model.Arrow || a.ID == id {
			continue
		}
		spec, ok := route.ParseArrow(a.Props)
		if !ok || (spec.From.Object != id && spec.To.Object != id) {
			continue
		}
		list = append(list, bound{a, spec})
	}
	if len(list) == 0 {
		return
	}
	ids := make([]string, len(list))
	for i, x := range list {
		ids[i] = x.arrow.ID
	}
	paths := b.ArrowPaths(ids)
	var unhidden map[string]model.Object
	for _, x := range list {
		if _, ok := paths[x.arrow.ID]; ok {
			continue
		}
		for _, end := range []route.Binding{x.spec.From, x.spec.To} {
			o := b.objects[end.Object]
			if unhidden != nil {
				o = unhidden[end.Object]
			}
			if !o.Hidden() {
				continue
			}
			if unhidden == nil {
				unhidden = maps.Clone(b.objects)
			}
			o.Props = maps.Clone(o.Props)
			delete(o.Props, "archived")
			unhidden[o.ID] = o
		}
	}
	if unhidden != nil {
		labels, _ := b.LabelSizes(b.Texts)
		drawn := route.Geometry{Objects: unhidden, LabelSizes: labels}.DrawnRouting(nil)
		for _, id := range ids {
			if _, ok := paths[id]; !ok {
				if path, ok := drawn.DrawnPath(id); ok {
					paths[id] = path
				}
			}
		}
	}
	for _, x := range list {
		path, ok := paths[x.arrow.ID]
		if !ok || len(path) == 0 {
			continue
		}
		spec := x.spec
		if spec.From.Object == id {
			spec.From = route.Binding{Point: path[0]}
		}
		if spec.To.Object == id {
			spec.To = route.Binding{Point: path[len(path)-1]}
		}
		_, _ = b.write(x.arrow.ID, nil, nil, nil, map[string]any{"from": spec.From.JSON(), "to": spec.To.JSON()}, caller, actor, "bound object "+id+" deleted", nil, false)
	}
}

// Overlaps is the objects id overlaps by accident, by layout.check's overlaps rule.
func (b *Board) Overlaps(id string) []string {
	var out []string
	for _, pair := range route.Overlaps(b.objects, []string{id}) {
		for _, x := range pair {
			if x != id {
				out = append(out, x)
			}
		}
	}
	return out
}

// mentionView adapts the board for the mention package.
var _ mention.BoardView = (*Board)(nil)

// Settled is the drawing layer's routing of the board as it is now, its arrows' chips at labels
// (LabelSizes), and keeps it as the last (Board.settledRouting after settleArrows): what layout
// math routes on from.
func (b *Board) Settled(labels map[string]route.Size) *route.Result {
	return b.drawnRouting(labels, true)
}

// drawnRouting is the drawing layer's routing of the board as it is now, from the last
// (route.Geometry.SettledRouting); `settle` keeps it as the last. It then stands until an object or a
// label changes: every read of one revision tells the same routes.
func (b *Board) drawnRouting(labels map[string]route.Size, settle bool) *route.Result {
	if b.steady != nil && b.steady.edits == b.edits && sameSizes(b.steady.labels, labels) {
		return b.settled
	}
	if first := b.first; first != nil && settle {
		keepValue(b, &b.first)
		b.first = nil
		if drawn, ok := first.taken(labels); ok {
			keepValue(b, &b.steady)
			keepValue(b, &b.settled)
			b.steady = &routedFrom{edits: b.edits, labels: labels}
			b.settled = drawn
			b.routed()
			return drawn
		}
	}
	drawn := route.Geometry{Objects: b.objects, LabelSizes: labels, Settled: b.settled}.SettledRouting(nil)
	if settle {
		keepValue(b, &b.steady)
		keepValue(b, &b.settled)
		b.steady = &routedFrom{edits: b.edits, labels: labels}
		b.settled = drawn
		b.routed()
	}
	return drawn
}

// routed tells OnRouted of a new routing.
func (b *Board) routed() {
	if b.OnRouted != nil {
		b.OnRouted()
	}
}

// SavedRouting is the encoding of the board's last routing, for restoreRoutes: made of what never
// changes, so the caller lets the registry's lock go before it runs it. Nil without a routing.
func (b *Board) SavedRouting() func() ([]byte, error) {
	settled, steady := b.settled, b.steady != nil
	if settled == nil || settled.Restored() {
		return nil
	}
	return func() ([]byte, error) { return settled.Save(steady) }
}

// restoreRoutes starts the board from the routing an easld saved of it (SavedRouting): what routing
// reads being the same, it is the board's; else the board is routed on from it, as from any last
// routing. One that can't be read, or that another version of the routing made, is left out.
func (b *Board) restoreRoutes(data []byte) {
	if restored, err := route.Restore(data); err == nil {
		b.settled = restored
	}
}

// sameSizes: the same label sizes, bit for bit.
func sameSizes(a, b map[string]route.Size) bool {
	return maps.EqualFunc(a, b, func(x, y route.Size) bool {
		return math.Float64bits(x.W) == math.Float64bits(y.W) && math.Float64bits(x.H) == math.Float64bits(y.H)
	})
}

// routesAlike: routing (route.Geometry) reads nothing of a and b that differs, to the bit. Of any
// object it reads the type, the frame and whether it is hidden (an archived question); of arrows,
// groups, shapes, code tiles and diagrams their props too (ends, route and caption; members,
// padding and flow; kind and fill; the line rows and node boxes bound ends sit at). Nothing else:
// not a terminal's lifecycle, agent or title, a note's text, a page's url, z or parent.
func routesAlike(a, b model.Object) bool {
	if a.Type != b.Type || a.Hidden() != b.Hidden() || !sameFrame(a.Frame, b.Frame) {
		return false
	}
	switch a.Type {
	case model.Arrow, model.Group, model.Shape, model.Code, model.Diagram:
		return identical(a.Props, b.Props)
	}
	return true
}

// sameFrame: the same frame, bit for bit (the sign of zero included).
func sameFrame(a, b model.Frame) bool {
	return math.Float64bits(a.X) == math.Float64bits(b.X) && math.Float64bits(a.Y) == math.Float64bits(b.Y) &&
		math.Float64bits(a.W) == math.Float64bits(b.W) && math.Float64bits(a.H) == math.Float64bits(b.H)
}

// identical: the same JSON value, bit for bit (the sign of zero included); a value of any other
// Go type counts as different.
func identical(a, b any) bool {
	switch x := a.(type) {
	case nil:
		return b == nil
	case bool:
		y, ok := b.(bool)
		return ok && x == y
	case string:
		y, ok := b.(string)
		return ok && x == y
	case float64:
		y, ok := b.(float64)
		return ok && math.Float64bits(x) == math.Float64bits(y)
	case map[string]any:
		y, ok := b.(map[string]any)
		return ok && maps.EqualFunc(x, y, identical)
	case []any:
		y, ok := b.([]any)
		return ok && slices.EqualFunc(x, y, identical)
	}
	return false
}

// LabelSizes is the chip of every arrow with a caption (DrawingStyle.arrowLabel: its label, else
// its relation), measured by texts in one batch, and which of them the glyph table approximated.
// Nil without texts. texts may let the registry's lock go while it measures (the router's
// layout.check does), so the board may change meanwhile: the sizes are of the arrows as they are
// once it returns, a chip's size its caption's, and the glyph table's (approximate) for a caption
// it wasn't given.
func (b *Board) LabelSizes(texts measure.Texts) (sizes map[string]route.Size, approximate map[string]bool) {
	if texts == nil {
		return nil, nil
	}
	ids, items := b.labelItems()
	if len(items) == 0 {
		return nil, nil
	}
	edits := b.edits
	measured := texts.MeasureText(items)
	if b.edits != edits {
		byCaption := make(map[string]measure.TextSize, len(items))
		for i, item := range items {
			byCaption[item.Text] = measured[i]
		}
		ids, items = b.labelItems()
		if len(items) == 0 {
			return nil, nil
		}
		measured = make([]measure.TextSize, len(items))
		for i, item := range items {
			size, ok := byCaption[item.Text]
			if !ok {
				size = textmeasure.Approximate(items[i : i+1])[0]
			}
			measured[i] = size
		}
	}
	sizes, approximate = map[string]route.Size{}, map[string]bool{}
	for i, size := range measured {
		sizes[ids[i]] = route.Size{W: size.W, H: size.H}
		if size.Approximate {
			approximate[ids[i]] = true
		}
	}
	return sizes, approximate
}

// labelItems is every arrow with a caption, by id, and its chip as LabelSizes measures it: read
// only, it is kept until an edit.
func (b *Board) labelItems() (ids []string, items []measure.TextItem) {
	if c := b.captions; c != nil && c.edits == b.edits {
		return c.ids, c.items
	}
	defer func() { b.captions = &captions{b.edits, ids, items} }()
	for _, id := range b.sortedIDs() {
		o := b.objects[id]
		if o.Type != model.Arrow {
			continue
		}
		if spec, ok := route.ParseArrow(o.Props); ok && spec.Caption() != "" {
			ids = append(ids, id)
			items = append(items, measure.TextItem{Kind: "arrowLabel", Text: spec.Caption()})
		}
	}
	return ids, items
}
