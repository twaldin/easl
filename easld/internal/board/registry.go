package board

import (
	"crypto/rand"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/metrics"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/question"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// Sink is an event subscriber's connection.
type Sink interface {
	Send(v any) bool
	IsOpen() bool
}

// LineSink is a Sink that takes an event as the line it is sent as, newline included, which the
// caller encodes once for every subscriber and never changes.
type LineSink interface {
	Sink
	SendEncoded(line []byte) bool
}

type subscriber struct {
	sink   Sink
	board  string // "" for every board
	events map[string]bool
}

// Registry is every open board plus event fan-out to subscribers (BoardRegistry in
// ApiRouter.swift). Mu serialises all board work: hold it while calling into any board.
type Registry struct {
	Mu                     sync.Mutex
	Store                  *store.Store
	boards                 map[string]*Board
	closedComposerReceipts map[string][]map[string]any
	// Frontmost is the default board for a call that names none.
	Frontmost   string
	subscribers []subscriber
	// Hook observes every board's events after they are applied (the router's agent.wait).
	Hook func(*Board, model.Event)
	// Bounced handles messages that bounced on any open board (Board.OnMessagesBounced).
	Bounced func(*Board, Bounce)
	// NoticesDropped handles terminals whose pending gesture notices a deletion removed on any
	// open board (Board.OnNoticesDropped).
	NoticesDropped func(*Board, []string)
	// Terminals handles the terminals created and ended on any open board (Board.OnTerminals).
	Terminals func(b *Board, created, ended []model.Object)
	// Opened observes each board as it opens from `root` (standardized), its spooled reports
	// replayed (the router's restore of owned terminals' sessions).
	Opened func(b *Board, root string)
	// TerminalHome provides the authoritative terminal owner home to each board as it opens.
	TerminalHome func() string
	// AgentReports is where integrations spool reports they couldn't deliver; "" replays nothing.
	AgentReports string
	// Texts measures text the app lays out (arrow captions, for routing) on every board opened
	// from now on. Nil: arrows route without their labels.
	Texts measure.Texts
	// DefaultQuestionArchiveAfter is the host delay for a new question that names none,
	// copied onto each board as it opens. Not saved. Zero is a real delay, so this starts
	// at the historical 10 rather than the zero value.
	DefaultQuestionArchiveAfter float64
	// MaxLine is the longest line easld sends, its newline included, which an API write
	// (Board.Sending) may not leave an object's object.get, a board's board.get, its own reply or
	// an event it announces past; copied onto each board as it opens. 0: no limit.
	MaxLine int
	pid     int
}

// NewRegistry opens a registry over the boards stored in dir, saving debounce after changes.
func NewRegistry(dir string, debounce time.Duration, agentReports string) *Registry {
	r := &Registry{boards: map[string]*Board{}, AgentReports: agentReports, DefaultQuestionArchiveAfter: question.DefaultArchiveAfter, pid: os.Getpid()}
	r.Store = store.New(dir, debounce, &r.Mu)
	return r
}

// Boards is every open board, by id.
func (r *Registry) Boards() map[string]*Board { return r.boards }

// SortedBoards is the open boards ordered by id.
func (r *Registry) SortedBoards() []*Board {
	ids := make([]string, 0, len(r.boards))
	for id := range r.boards {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	out := make([]*Board, len(ids))
	for i, id := range ids {
		out[i] = r.boards[id]
	}
	return out
}

// Open is the board for a directory: its repository's board (rooted at the repository's
// canonical root) when it is in git, tagged with the worktree it was opened from, else the
// directory's own board. A board file easld can't read (store.Unreadable) isn't opened, nor one
// easld couldn't send as its file loads (openable). What the opening writes, it writes once, as
// its load commits (store.Load.Commit), the board as it opens in place of the board as its file
// held it: a board opens, and counts as loaded, only once all of it is written.
func (r *Registry) Open(root string) (*Board, error) {
	root = store.Standardized(root)
	id, worktree := store.Identify(root)
	if worktree != nil {
		if err := r.Store.CheckFolderBoard(root); err != nil {
			return nil, err
		}
	}
	if existing, ok := r.boards[id]; ok {
		if worktree != nil && existing.openedFrom(worktree) {
			existing.changed()
		}
		return existing, nil
	}
	b, loaded, err := r.load(root, id, worktree)
	if err != nil {
		return nil, err
	}
	if err := commit(loaded); err != nil {
		b.StopQuestionExpiry()
		b.StopComposerExpiry()
		return nil, fmt.Errorf("save board %s as it opens: %w", id, err)
	}
	b.OnChange = func() {
		if !b.closed {
			r.Store.ScheduleSave(b.id, func() *store.Snapshot {
				if r.boards[b.id] != b {
					return nil
				}
				return b.Saving()
			})
		}
	}
	b.OnRouted = func() { r.Store.ScheduleRoutes(b.id, b.SavedRouting) }
	delete(r.closedComposerReceipts, id)
	b.OnEvent = func(e model.Event) {
		if r.Hook != nil {
			r.Hook(b, e)
		}
		r.broadcast(e.Name, e.Data, b.id)
	}
	b.OnMessagesBounced = func(bounce Bounce) {
		if r.Bounced != nil {
			r.Bounced(b, bounce)
		}
	}
	b.OnTerminals = func(created, ended []model.Object) {
		if r.Terminals != nil {
			r.Terminals(b, created, ended)
		}
	}
	b.OnNoticesDropped = func(terminals []string) {
		if r.NoticesDropped != nil {
			r.NoticesDropped(b, terminals)
		}
	}
	r.boards[id] = b
	b.Activity.Record(KindRestart, SystemActor, b.revision, "", "", fmt.Sprintf("easl started (pid %d); board opened with %d objects", r.pid, len(b.objects)), "")
	if r.Frontmost == "" {
		r.Frontmost = id
	}
	r.replayAgentReports(b)
	b.ExpireObjects(time.Now())
	// Questions that expired while the board was closed expire now, and those archiveDue left
	// archive once easld can send them.
	b.ScheduleQuestionExpiry()
	if r.Opened != nil {
		r.Opened(b, root)
	}
	r.broadcast("board.opened", map[string]any{}, b.id)
	return b, nil
}

// load is BoardStore.load: the stored board (its root following the board's identity), else a
// new one; a repository board records its common git directory. A repository board first takes
// in the stored boards of folders that became part of it (store.Loading), or, with no file of its
// own, opens as the one other file of the store holding it holds it: either may hold objects
// easld never sent (store.Load.Adopted), and is measured as a board of an older format is, each
// object.get too. A board easld couldn't send as its file loads it (openable) is refused, its
// file left as it is, even the anchors it would scrub (scrubSnapshotAnchors), and so are the
// folder boards it would take in, the migration ledger and the board's own file it would write:
// only a board that opens commits its load (Open), with its anchors scrubbed, the linked
// worktree recorded and any asks due for archive archived (store.Load.Rewrite).
func (r *Registry) load(root, id string, worktree *store.Worktree) (*Board, *store.Load, error) {
	commonDir := ""
	if worktree != nil {
		root, commonDir = worktree.CanonicalRoot(), worktree.CommonDir
	}
	loaded, err := r.Store.Loading(id, commonDir, time.Now())
	if err != nil {
		return nil, nil, err
	}
	snap := loaded.Snapshot
	var b *Board
	scrubbed, rewritten := false, false
	if snap != nil {
		snap.Root = root
		scrubbed = scrubSnapshotAnchors(snap)
		rewritten = loaded.Adopted || snap.Format == nil || *snap.Format < store.Format
		b = fromSnapshot(snap)
		b.restoreRoutes(r.Store.Routes(id))
	} else {
		b = New(id, root)
	}
	b.composerReceipts = r.closedComposerReceipts[id]
	b.Texts, b.MaxLine = r.Texts, r.MaxLine
	if r.TerminalHome != nil {
		b.terminalHome = r.TerminalHome()
	}
	// Random, so that no later opening, in this easld or the next, names the board the same.
	b.opening = rand.Text()
	if err := b.openable(rewritten); err != nil {
		return nil, nil, err
	}
	// A board easld wrote before boards had a repo, or its commonDir spelled otherwise (another
	// repository's Loading refuses).
	if commonDir != "" && (b.Repo == nil || b.Repo.CommonDir != commonDir) {
		rec := &store.RepoRecord{CommonDir: commonDir, Worktrees: []store.WorktreeRecord{}}
		if b.Repo != nil {
			rec.Worktrees = b.Repo.Worktrees
			rec.Merged = b.Repo.Merged
		}
		b.Repo = rec
	}
	recorded := worktree != nil && b.openedFrom(worktree)
	b.defaultQuestionArchiveAfter = r.DefaultQuestionArchiveAfter
	b.Lock = &r.Mu
	b.loadStored()
	if b.archiveDue(time.Now()) || recorded {
		loaded.Rewrite(b.Snapshot())
	} else if scrubbed {
		loaded.Rewrite(snap)
	}
	return b, loaded, nil
}

// commit is (*store.Load).Commit, which writes what an opening writes (Open): a test changes the
// store as an opening commits, as another process can.
var commit = (*store.Load).Commit

// Board is the open board id names: its own, or a legacy board's id a repository board merged.
func (r *Registry) Board(id string) (*Board, bool) {
	if b, ok := r.boards[id]; ok {
		return b, true
	}
	for _, b := range r.SortedBoards() {
		if b.Repo != nil && contains(b.Repo.Merged, id) {
			return b, true
		}
	}
	return nil, false
}

// Containing is the open board holding object id.
func (r *Registry) Containing(id string) (*Board, bool) {
	for _, b := range r.SortedBoards() {
		if _, ok := b.objects[id]; ok {
			return b, true
		}
	}
	return nil, false
}

// Close saves the latest board, commits the caller's durable close state, then evicts it.
// A failed save or commit leaves the board open, as does a close that would leave a line easld
// can't send, measured before anything is saved (Board.Trying): the composer prompts it returns,
// the board as it opens again (reopening), and then as the archives due as it opens leave it
// (closing), or reply, the close's own (nil for none). The caller holds Mu.
func (r *Registry) Close(id string, persistClosed func() error, reply func(exact bool) int) error {
	b, ok := r.Board(id)
	if !ok {
		return NotFound("board %s", id)
	}
	if err := b.Trying(b.reopening, reply); err != nil {
		return err
	}
	if len(b.dueArchives(time.Now())) > 0 {
		if err := b.Trying(b.closing, reply); err != nil {
			return err
		}
	}
	if err := r.Store.Write(b.Snapshot()); err != nil {
		return err
	}
	if persistClosed != nil {
		if err := persistClosed(); err != nil {
			return err
		}
	}
	id = b.id
	b.closed = true
	b.StopQuestionExpiry()
	b.StopComposerExpiry()
	b.returnComposerPrompts()
	if len(b.composerReceipts) > 0 {
		if r.closedComposerReceipts == nil {
			r.closedComposerReceipts = map[string][]map[string]any{}
		}
		r.closedComposerReceipts[id] = b.composerReceipts
	}
	delete(r.boards, id)
	b.OnChange, b.OnRouted, b.OnEvent, b.OnMessagesBounced, b.OnTerminals, b.OnNoticesDropped = nil, nil, nil, nil, nil, nil
	b.Viewport, b.Texts = nil, nil
	r.Store.Cancel(id)
	r.Store.MarkClosed(id)
	if r.Frontmost == id {
		r.Frontmost = ""
		if ids := r.SortedBoards(); len(ids) > 0 {
			r.Frontmost = ids[0].id
		}
	}
	r.broadcast("board.closed", map[string]any{}, id)
	return nil
}

// reopening is what a close and the board's next opening do to what its lines carry, as Trying
// measures it: every composer prompt goes back to its viewer, its receipt kept for that opening,
// and the board reads as its file loads (normalizeStored, as loadStored opens it): a terminal
// saved working or blocked reads restored (MarkRestored), stamped to the second, as its board
// file holds it (model.FileTime), a group's legacy `name` its `title`, and the groups refit as
// the file loads them, eight passes over groups around groups.
func (b *Board) reopening() {
	b.returnComposerPrompts()
	for _, id := range b.sortedIDs() {
		o := b.objects[id]
		if o.Type != model.Terminal {
			continue
		}
		filed := o
		filed.CreatedAt, filed.UpdatedAt = o.CreatedAt.Truncate(time.Second), o.UpdatedAt.Truncate(time.Second)
		if n, changes := stored(filed); changes {
			b.touch(id)
			b.indexed(&o, &n)
			b.objects[id] = n
		}
	}
	b.normalizeStored()
}

// closing is reopening, and then each closed question already past its archive delay archived
// as the board opens again, each refitting the groups around it (archiveDue).
func (b *Board) closing() {
	b.reopening()
	for _, id := range b.dueArchives(time.Now()) {
		b.archiveStored(id)
		b.refitStored()
	}
}

// Subscribe adds an event subscriber (board "" for all, events nil for all).
func (r *Registry) Subscribe(sink Sink, board string, events []string) {
	var filter map[string]bool
	if events != nil {
		filter = map[string]bool{}
		for _, e := range events {
			filter[e] = true
		}
	}
	r.subscribers = append(r.subscribers, subscriber{sink, board, filter})
	metrics.Shared.Gauge("events.subscribers", float64(len(r.subscribers)))
}

// Hears is those of events sink subscribed to on board itself (an every-board subscription
// doesn't count), in events' order: what of a browser stream's private events may reach it.
func (r *Registry) Hears(sink Sink, board string, events []string) []string {
	var out []string
	for _, e := range events {
		for _, s := range r.subscribers {
			if s.sink == sink && s.board == board && (s.events == nil || s.events[e]) {
				out = append(out, e)
				break
			}
		}
	}
	return out
}

func (r *Registry) broadcast(name string, data any, board string) {
	kept := r.subscribers[:0]
	for _, s := range r.subscribers {
		if s.sink.IsOpen() {
			kept = append(kept, s)
		}
	}
	clear(r.subscribers[len(kept):])
	r.subscribers = kept
	metrics.Shared.Gauge("events.subscribers", float64(len(kept)))
	if len(kept) == 0 {
		return
	}
	message := map[string]any{"event": name, "board": board, "data": data}
	sent := false
	var line []byte
	for _, s := range kept {
		if s.board != "" && s.board != board {
			continue
		}
		if s.events != nil && !s.events[name] {
			continue
		}
		lines, ok := s.sink.(LineSink)
		if !ok {
			sent = s.sink.Send(message) || sent
			continue
		}
		if line == nil {
			encoded, err := swiftjson.Encode(message, false, true)
			if err != nil {
				return // NaN or infinity: no subscriber can be sent it
			}
			line = append(encoded, '\n')
		}
		sent = lines.SendEncoded(line) || sent
	}
	if sent {
		metrics.Shared.Record("event."+name, 0, 0)
	}
}

// replayAgentReports applies what the board's agents spooled while easld was away, oldest
// first, then deletes it (AgentReportSpool).
func (r *Registry) replayAgentReports(b *Board) {
	if r.AgentReports == "" {
		return
	}
	var tiles []string
	for _, id := range b.sortedIDs() {
		if b.objects[id].Type == model.Terminal {
			tiles = append(tiles, id)
		}
	}
	if len(tiles) == 0 {
		return
	}
	entries := ReadSpool(r.AgentReports, tiles)
	if len(entries) == 0 {
		return
	}
	b.Replay(entries)
	RemoveSpool(entries)
}

// ReadSpool is AgentReportSpool.read: the spooled reports of tiles, oldest first; a file that
// reads but isn't a report is deleted.
func ReadSpool(dir string, tiles []string) []SpoolEntry {
	var entries []SpoolEntry
	for _, tile := range tiles {
		folder := filepath.Join(dir, tile)
		names, err := os.ReadDir(folder)
		if err != nil {
			continue
		}
		for _, n := range names {
			name := n.Name()
			if !strings.HasSuffix(name, ".json") || strings.HasPrefix(name, ".") {
				continue
			}
			file := filepath.Join(folder, name)
			data, err := os.ReadFile(file)
			if err != nil {
				continue
			}
			var v map[string]any
			if json.Unmarshal(data, &v) != nil {
				os.Remove(file)
				continue
			}
			seq, ok1 := TruncInt(v["seq"])
			method, ok2 := v["method"].(string)
			params, present := v["params"]
			if !ok1 || !ok2 || !present {
				os.Remove(file)
				continue
			}
			p, _ := params.(map[string]any)
			entries = append(entries, SpoolEntry{Tile: tile, Seq: seq, Method: method, Params: p, File: file})
		}
	}
	sort.SliceStable(entries, func(i, j int) bool {
		if entries[i].Seq != entries[j].Seq {
			return entries[i].Seq < entries[j].Seq
		}
		return filepath.Base(entries[i].File) < filepath.Base(entries[j].File)
	})
	return entries
}

// RemoveSpool deletes replayed reports, and each tile's folder once empty.
func RemoveSpool(entries []SpoolEntry) {
	folders := map[string]bool{}
	for _, e := range entries {
		os.Remove(e.File)
		folders[filepath.Dir(e.File)] = true
	}
	for f := range folders {
		if names, err := os.ReadDir(f); err == nil && len(names) == 0 {
			os.Remove(f)
		}
	}
}

// Flush writes every pending save (shutdown). The caller must not hold Mu.
func (r *Registry) Flush() { r.Store.Flush() }
