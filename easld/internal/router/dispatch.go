package router

import (
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/clients"
	"github.com/twaldin/easl/easld/internal/mention"
	"github.com/twaldin/easl/easld/internal/metrics"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// dispatch answers method with params p from connection from. rid is the request's id, which the
// writes it runs on their own (a delete, a layout op, an attention marker, a mention staged or
// taken out, an agent's report, an undo or redo) measure their reply to (Board.Sending); nil for
// one that is part of another's.
func (r *Router) dispatch(rid any, method string, p map[string]any, from Conn) (any, error) {
	switch method {
	case "system.ping":
		return map[string]any{"version": float64(api.SchemaVersion), "app": "easl"}, nil
	case "agent.prompt_epoch":
		return map[string]any{"promptEpoch": r.promptEpoch}, nil
	case "app.metrics":
		if boolParam(p, "watch") {
			metrics.Shared.Watching()
		}
		snapshot := metrics.Shared.Snapshot()
		if boolParam(p, "reset") {
			metrics.Shared.Reset()
		}
		return snapshot, nil
	case "board.get":
		return r.boardGet(p)
	case "board.history":
		return r.boardHistory(p)
	case "board.stale":
		return r.boardStale(p)
	case "board.list":
		return r.boardList(), nil
	case "board.open":
		return r.boardOpen(p)
	case "board.close":
		return r.boardClose(rid, p)
	case "board.open_remote":
		// The Mac app opens another Mac's board in a window of its own (docs/contracts.md
		// "Remote boards"); easld has no windows.
		return nil, fail(api.CodeUnsupported, "board.open_remote is the Mac app's: it opens another Mac's board in a window, and easld has none")
	case "board.export":
		b, err := r.boardOf(p)
		if err != nil {
			return nil, err
		}
		path, ok := optStr(p, "path")
		if !ok {
			path = ".easl/board.json"
		}
		out := store.Standardized(b.AbsolutePath(path))
		if err := store.Export(*b.Snapshot(), out); err != nil {
			return nil, fail(api.CodeUnavailable, "cannot write %s: %s", out, localizedDescription(err))
		}
		return map[string]any{"path": out, "objects": float64(len(b.Objects()))}, nil
	case "board.undo", "board.redo":
		b, err := r.boardOf(p)
		if err != nil {
			return nil, err
		}
		redo := method == "board.redo"
		var replay func() (map[string]any, error)
		if _, own := p["step"]; own {
			edit, err := board.ParseViewerEdit(p)
			if err != nil {
				return nil, err
			}
			replay = func() (map[string]any, error) {
				done, err := b.ReplayViewer(edit.Viewer, edit.Step, redo)
				return done.JSON(b), err
			}
		} else {
			viewer, _ := optStr(p, "viewer")
			if !board.ValidViewer(viewer) {
				return nil, invalid("viewer must match ^vw_[A-Za-z0-9_-]{8,64}$")
			}
			after, _ := intParam(p, "after")
			until, bounded := intParam(p, "until")
			if !bounded {
				until = board.AnyRevision
			}
			replay = func() (map[string]any, error) {
				done, err := b.ReplayLatest(redo, viewer, after, until, strings_(p["ends"]))
				return done.JSON(b), err
			}
		}
		var result map[string]any
		err = b.Sending(func() error {
			var err error
			result, err = replay()
			return err
		}, replyLine(rid, &result))
		if err != nil {
			return nil, err
		}
		return result, nil
	case "object.get":
		return r.objectGet(p)
	case "image.preview":
		return r.imagePreview(p)
	case "code.preview":
		return r.codePreview(p)
	case "note.excerpts":
		return r.noteExcerpts(p)
	case "changes.preview":
		return r.changesPreview(p)
	case "object.create":
		return r.create(p, from, "")
	case "object.update":
		return r.update(p)
	case "object.delete":
		id, err := str(p, "id")
		if err != nil {
			return nil, err
		}
		b, err := r.heldBoard(p, id)
		if err != nil {
			return nil, err
		}
		edit, err := board.ParseViewerEdit(p)
		if err != nil {
			return nil, err
		}
		result := map[string]any{}
		// The viewer's step closes inside the write, so the receipts it leaves are measured with it.
		if err := b.Sending(func() error {
			return b.AsViewerEdit(edit, func() error { return b.Delete(id, r.callerOf(p)) })
		}, replyLine(rid, &result)); err != nil {
			return nil, err
		}
		return result, nil
	case "layout.place":
		return r.layoutPlace(rid, p)
	case "layout.stack":
		return r.layoutStack(rid, p)
	case "layout.translate":
		return r.layoutTranslate(rid, p)
	case "layout.grid":
		return r.layoutGrid(rid, p)
	case "tray.list":
		b, err := r.boardOf(p)
		if err != nil {
			return nil, err
		}
		return map[string]any{"mentions": board.MentionsJSON(b.Tray())}, nil
	case "tray.stage":
		target, present := p["target"]
		if !present {
			return nil, invalid("missing target")
		}
		b, err := r.boardOf(p)
		if err != nil {
			return nil, err
		}
		canonical, err := mention.ValidateTarget(target)
		if err != nil {
			return nil, invalid("%s", err.Error())
		}
		// Staged, the tray is heard whole (tray.changed): a stage whose line can't be sent is refused.
		var result map[string]any
		if err := b.Sending(func() error {
			m, err := b.Stage(canonical)
			if err != nil {
				return err
			}
			result = map[string]any{"mention": m.APIJSON()}
			return nil
		}, replyLine(rid, &result)); err != nil {
			return nil, err
		}
		return result, nil
	case "tray.unstage":
		id, err := str(p, "id")
		if err != nil {
			return nil, err
		}
		for _, b := range r.reg.SortedBoards() {
			for _, m := range b.Tray() {
				if m.ID == id {
					if _, err := r.availableBoard(b); err != nil {
						return nil, err
					}
					// The tray it leaves is heard whole (tray.changed): what can't be sent is refused,
					// and what can goes on, however long the tray was.
					result := map[string]any{}
					if err := b.Sending(func() error { return b.Unstage(id) }, replyLine(rid, &result)); err != nil {
						return nil, err
					}
					return result, nil
				}
			}
		}
		return nil, board.NotFound("mention %s", id)
	case "tray.commit":
		b, err := r.boardOf(p)
		if err != nil {
			return nil, err
		}
		result := map[string]any{}
		if err := b.Sending(func() error {
			b.Commit(strings_(p["ids"]))
			return nil
		}, replyLine(rid, &result)); err != nil {
			return nil, err
		}
		return result, nil
	case "agent.report":
		tile, err := str(p, "tile")
		if err != nil {
			return nil, err
		}
		b, err := r.boardForObject(tile)
		if err != nil {
			return nil, err
		}
		result := map[string]any{}
		if err := b.Sending(func() error { return b.ReportParams(p) }, replyLine(rid, &result)); err != nil {
			return nil, err
		}
		return result, nil
	case "agent.report_session":
		tile, err := str(p, "tile")
		if err != nil {
			return nil, err
		}
		b, err := r.boardForObject(tile)
		if err != nil {
			return nil, err
		}
		kind, err := str(p, "kind")
		if err != nil {
			return nil, err
		}
		var sid, spath *string
		if s, ok := optStr(p, "sessionId"); ok {
			sid = &s
		}
		if s, ok := optStr(p, "sessionPath"); ok {
			spath = &s
		}
		var agentModel, thinking *string
		if s, ok := optStr(p, "model"); ok {
			agentModel = &s
		}
		if s, ok := optStr(p, "thinking"); ok {
			thinking = &s
		}
		result := map[string]any{}
		lease, _ := model.Int(p["lease"])
		if err := b.Sending(func() error {
			return b.ReportSession(tile, kind, sid, spath, agentModel, thinking, lease)
		}, replyLine(rid, &result)); err != nil {
			return nil, err
		}
		// The relaunched agent has reported (Board.AwaitsRelaunchedAgent): waits on it look again,
		// once the report has gone on.
		for _, w := range append([]*waiter(nil), r.waiters...) {
			if w.tile == tile {
				r.recheck(w)
			}
		}
		return result, nil
	case "agent.release":
		tile, err := str(p, "tile")
		if err != nil {
			return nil, err
		}
		b, err := r.boardForObject(tile)
		if err != nil {
			return nil, err
		}
		result := map[string]any{}
		kind, err := str(p, "kind")
		if err != nil {
			return nil, err
		}
		lease, _ := model.Int(p["lease"])
		if err := b.Sending(func() error { return b.ReleaseParams(tile, kind, lease) }, replyLine(rid, &result)); err != nil {
			return nil, err
		}
		return result, nil
	case "agent.list":
		return r.agentList(), nil
	case "follow.report":
		return r.followReport(rid, p)
	case "page.send":
		return r.pageSend(rid, p)
	case "view.attention":
		id, err := str(p, "id")
		if err != nil {
			return nil, err
		}
		b, err := r.boardForObject(id)
		if err != nil {
			return nil, err
		}
		var result map[string]any
		err = b.Sending(func() error {
			if boolParam(p, "clear") {
				b.ClearAttention(id)
				result = map[string]any{"id": id, "active": false}
				return nil
			}
			var message *string
			if s, ok := optStr(p, "message"); ok {
				message = &s
			}
			_, cleared, err := b.RaiseAttention(id, message, r.callerOf(p))
			if err != nil {
				return err
			}
			result = map[string]any{"id": id, "active": true}
			if len(cleared) > 0 {
				list := make([]any, len(cleared))
				for i, c := range cleared {
					list[i] = c
				}
				result["cleared"] = list
			}
			return nil
		}, replyLine(rid, &result))
		if err != nil {
			return nil, err
		}
		return result, nil
	case "view.seen":
		return r.viewSeen(rid, p)
	case "view.open_url":
		return r.openURL(rid, p, from)
	case "view.open_file":
		return r.openFile(rid, p)
	case "view.get":
		b, err := r.boardOf(p)
		if err != nil {
			return nil, err
		}
		params := copyParams(p)
		params["board"] = b.ID()
		return r.forward("view.get", b.ID(), params, clients.ViewGetDeadline, "view.get reads its window (viewport, selection, focus)")
	}
	return nil, invalid("unknown method %s", method)
}

func localizedDescription(err error) string {
	if pe, ok := err.(*os.PathError); ok {
		return pe.Err.Error()
	}
	return err.Error()
}

func itoa(n int) string { return strconv.Itoa(n) }

// What recording an object takes: tokens in all, of which strings are keys and strings and
// numbers numbers; its props' are on top of these.
const tokensPerObject, stringsPerObject, numbersPerObject = 48, 24, 10

func (r *Router) boardGet(p map[string]any) (any, error) {
	b, err := r.boardOf(p)
	if err != nil {
		return nil, err
	}
	viewer := ""
	if raw, present := p["viewer"]; present {
		var ok bool
		viewer, ok = raw.(string)
		if !ok || !board.ValidViewer(viewer) {
			return nil, invalid("viewer must be a remote window's id: vw_ and 8 to 64 letters, digits, _ or -")
		}
	}
	boardObjects := b.Objects()
	count := len(boardObjects)
	var regions []string
	var scope map[string]bool
	if branch, ok := optStr(p, "branch"); ok {
		scope = b.ObjectsOfBranch(branch)
		count = len(scope)
		regions = b.RegionsOfBranch(branch)
	}
	ordered, arrows := make([]model.Object, 0, count), false
	for id, o := range boardObjects {
		if scope == nil || scope[id] {
			ordered = append(ordered, o)
			arrows = arrows || o.Type == model.Arrow
		}
	}
	if arrows {
		if first := b.FirstRouting(); first != nil {
			return first, nil
		}
	}
	store.SortObjects(ordered)
	// The reply is encoded once the registry's lock is let go, so what it reads of the objects is
	// recorded here, as the lock is held: a copy of the props nothing else holds, which the
	// encoding then writes. Recording is also where a NaN or infinity is found, as the reply's
	// encoding would have.
	reported, paths := b.ReportedPaths(ordered)
	var removed []string
	next := ""
	if cursor, ok := optStr(p, "cursor"); ok && scope == nil && p["since"] == nil {
		reported, removed, next = b.ListSince(cursor, reported, paths)
	}
	objects := swiftjson.NewTape(len(reported)*tokensPerObject, len(reported)*stringsPerObject, len(reported)*numbersPerObject)
	w := objects.Writer()
	w.BeginArray()
	for _, o := range reported {
		board.Summarized(o).WriteAPI(w)
	}
	w.EndArray()
	if err := objects.Err(); err != nil {
		if nf, ok := err.(swiftjson.NonFinite); ok {
			return nil, invalid("%s", nf.Debug())
		}
		return nil, err
	}
	result := map[string]any{"board": b.ID(), "root": b.Root(), "revision": float64(b.Revision()), "objects": objects}
	if wanted, _ := p["routes"].(bool); wanted {
		if routes := b.ListedRoutes(reported, paths); routes != nil {
			result["routes"] = routes
		}
	}
	if next != "" {
		result["cursor"] = next
	}
	if removed != nil {
		list := make([]any, len(removed))
		for i, id := range removed {
			list[i] = id
		}
		result["removed"] = list
	}
	if opening := b.Opening(); opening != "" {
		result["opening"] = opening
	}
	if home := b.TerminalHome(); home != "" {
		result["terminalHome"] = home
	}
	if markers := b.AttentionMarkers(scope); len(markers) > 0 {
		list := make([]any, len(markers))
		for i, marker := range markers {
			list[i] = marker
		}
		result["attention"] = list
	}
	if receipts := b.ComposerReceipts(viewer); len(receipts) > 0 {
		result["composerReceipts"] = receipts
	}
	if b.Repo != nil && len(b.Repo.Merged) > 0 {
		result["merged"] = b.Repo.Merged
	}
	if scope != nil {
		list := []any{}
		for _, id := range regions {
			list = append(list, id)
		}
		result["regions"] = list
	}
	if since, ok := intParam(p, "since"); ok {
		changed := []any{}
		for _, id := range b.Changed(since) {
			changed = append(changed, id)
		}
		result["changed"] = changed
	}
	return result, nil
}

// viewSeen is view.seen: a marker's and a done terminal's acknowledgement, an API write on its own
// (Board.Sending), measured with its reply to request rid.
func (r *Router) viewSeen(rid any, p map[string]any) (any, error) {
	id, err := str(p, "id")
	if err != nil {
		return nil, err
	}
	b, err := r.objectBoard(p, id)
	if err != nil {
		return nil, err
	}
	var rev *int
	if _, present := p["rev"]; present && p["rev"] != nil {
		n, ok := intParam(p, "rev")
		if !ok || n < 1 {
			return nil, invalid("rev must be an integer of at least 1")
		}
		rev = &n
	}
	var marker map[string]any
	if raw, present := p["marker"]; present && raw != nil {
		parsed, ok := raw.(map[string]any)
		if !ok {
			return nil, invalid("marker must be an attention marker")
		}
		if mid, _ := parsed["id"].(string); mid != id {
			return nil, invalid("marker.id must be the object being acknowledged")
		}
		if _, ok := parsed["raisedAt"].(string); !ok {
			return nil, invalid("marker.raisedAt is required")
		}
		marker = parsed
	}
	var result map[string]any
	if err := b.Sending(func() error {
		before, objectErr := b.Object(id)
		matchesRevision := objectErr == nil && rev != nil && before.Rev == *rev
		cleared, seen := b.Seen(id, rev, marker)
		result = map[string]any{"cleared": cleared, "seen": seen}
		if matchesRevision && seen {
			if terminal, err := b.Object(id); err == nil && terminal.Type == model.Terminal {
				result["object"] = objectJSON(b.ReportedOne(terminal))
			}
		}
		return nil
	}, replyLine(rid, &result)); err != nil {
		return nil, err
	}
	return result, nil
}

// parseISO8601 is Date(text, strategy: .iso8601).
func parseISO8601(text string) (time.Time, bool) {
	t, err := time.Parse("2006-01-02T15:04:05Z07:00", text)
	return t, err == nil
}

func (r *Router) boardHistory(p map[string]any) (any, error) {
	b, err := r.boardOf(p)
	if err != nil {
		return nil, err
	}
	var since board.Since
	switch v := p["since"].(type) {
	case float64:
		n := int(v)
		since.Seq = &n
	case string:
		t, ok := parseISO8601(v)
		if !ok {
			return nil, invalid("since must be a seq cursor or an ISO 8601 time")
		}
		since.Time = &t
	case nil:
	default:
		return nil, invalid("since must be a seq cursor or an ISO 8601 time")
	}
	limit := 100
	if n, ok := intParam(p, "limit"); ok {
		limit = n
	}
	limit = min(max(limit, 1), b.Activity.Capacity())
	var kinds map[string]bool
	if names, ok := p["kinds"].([]any); ok {
		kinds = map[string]bool{}
		for _, name := range names {
			s, ok := name.(string)
			known := false
			for _, k := range board.EntryKinds {
				if ok && k == s {
					known = true
				}
			}
			if !known {
				return nil, invalid("unknown history kind %s", describe(name))
			}
			kinds[s] = true
		}
	}
	page := b.Activity.Query(since, limit, kinds)
	entries := []any{}
	for _, e := range page.Entries {
		entries = append(entries, e.JSON())
	}
	return map[string]any{
		"board": b.ID(), "cursor": float64(page.Cursor), "entries": entries,
		"truncated": page.Truncated, "restarted": page.Restarted,
	}, nil
}

func (r *Router) boardList() any {
	stored := r.reg.Store.List()
	for _, b := range r.reg.SortedBoards() {
		index := -1
		for i, s := range stored {
			if s.ID == b.ID() {
				index = i
			}
		}
		if index < 0 {
			stored = append(stored, store.Stored{ID: b.ID()})
			index = len(stored) - 1
		}
		stored[index].Root = b.Root()
		stored[index].Archived = !store.IsDirectory(b.Root())
		stored[index].ObjectCount = len(b.Objects())
		stored[index].HasRepo = b.Repo != nil
		stored[index].Repo = ""
		stored[index].Worktrees = nil
		if b.Repo != nil {
			stored[index].Repo = b.Repo.CommonDir
			stored[index].Worktrees = b.Repo.WorktreeList(b.Objects())
		}
	}
	boards := []any{}
	for _, e := range stored {
		_, open := r.reg.Boards()[e.ID]
		info := map[string]any{"board": e.ID, "root": e.Root, "archived": e.Archived, "open": open, "objects": float64(e.ObjectCount)}
		if e.UpdatedAt != nil {
			info["updatedAt"] = model.FileTime(*e.UpdatedAt)
		}
		if e.HasRepo {
			info["repo"] = e.Repo
			list := []any{}
			for _, w := range e.Worktrees {
				list = append(list, w.JSON())
			}
			info["worktrees"] = list
		}
		boards = append(boards, info)
	}
	result := map[string]any{"boards": boards}
	if len(r.restoreRefusals) != 0 {
		result["refused"] = append([]restoreRefusal(nil), r.restoreRefusals...)
	}
	return result
}

func expandTilde(path string) string {
	if path == "~" || strings.HasPrefix(path, "~/") {
		if home, err := os.UserHomeDir(); err == nil {
			return home + path[1:]
		}
	}
	return path
}

func (r *Router) boardOpen(p map[string]any) (any, error) {
	path, ok := optStr(p, "root")
	if !ok || path == "" {
		return nil, invalid("root is required")
	}
	expanded := expandTilde(path)
	if !absoluteHostPath(expanded) {
		return nil, invalid("root must be an absolute path (or start with ~)")
	}
	root := store.Standardized(expanded)
	if !store.IsDirectory(root) {
		return nil, board.NotFound("no directory at %s", root)
	}
	if len(r.closing) > 0 {
		id, _ := store.Identify(root)
		if b, ok := r.reg.Board(id); ok {
			if _, err := r.availableBoard(b); err != nil {
				return nil, err
			}
		}
	}
	b, err := r.openBoard(root)
	if err != nil {
		// A board easld couldn't send as its file loads is refused too_large (Registry.Open).
		if refused, ok := err.(*board.Error); ok {
			return nil, refused
		}
		err, _ = store.WithRecoveryCopy(err)
		return nil, fail(api.CodeUnavailable, "%v", err)
	}
	result := map[string]any{"board": b.ID(), "root": b.Root(), "objects": float64(len(b.Objects()))}
	if w := store.Containing(root); w != nil && b.Repo != nil && w.CommonDir == b.Repo.CommonDir {
		info := map[string]any{"path": w.Toplevel, "main": w.IsMain()}
		if branch, ok := w.Branch(); ok {
			info["branch"] = branch
		}
		if region := b.RegionFor(*w); region != "" {
			info["region"] = region
		}
		result["worktree"] = info
	}
	return result, nil
}

// --- layout ---

func (r *Router) layoutPlace(rid any, p map[string]any) (any, error) {
	id, err := str(p, "id")
	if err != nil {
		return nil, err
	}
	b, err := r.heldBoard(p, id)
	if err != nil {
		return nil, err
	}
	near, err := str(p, "near")
	if err != nil {
		return nil, err
	}
	if _, ok := b.Objects()[near]; !ok {
		return nil, board.NotFound("object %s on this board", near)
	}
	side, err := option(p, "side", board.LayoutSides, "right")
	if err != nil {
		return nil, err
	}
	gap, ok := num(p, "gap")
	if !ok {
		gap = board.DefaultLayoutGap
	}
	align, err := option(p, "align", board.LayoutAligns, "start")
	if err != nil {
		return nil, err
	}
	var result map[string]any
	err = b.Sending(func() error {
		frames, err := b.PlaceNear(id, near, side, gap, align, r.callerOf(p))
		result = map[string]any{"frames": board.FramesJSON(frames)}
		return err
	}, replyLine(rid, &result))
	if err != nil {
		return nil, err
	}
	return result, nil
}

func (r *Router) idsOnOneBoard(p map[string]any) ([]string, *board.Board, error) {
	ids := strings_(p["ids"])
	if len(ids) == 0 {
		return nil, nil, invalid("ids must be a non-empty array of object ids")
	}
	return ids, nil, nil
}

func (r *Router) layoutStack(rid any, p map[string]any) (any, error) {
	ids, _, err := r.idsOnOneBoard(p)
	if err != nil {
		return nil, err
	}
	b, err := r.heldBoard(p, ids[0])
	if err != nil {
		return nil, err
	}
	for _, id := range ids {
		if _, ok := b.Objects()[id]; !ok {
			return nil, board.NotFound("object %s on this board", id)
		}
	}
	direction, err := option(p, "direction", board.LayoutDirections, "row")
	if err != nil {
		return nil, err
	}
	gap, ok := num(p, "gap")
	if !ok {
		gap = board.DefaultLayoutGap
	}
	var wrapAt *float64
	if w, ok := num(p, "wrapAt"); ok {
		wrapAt = &w
	}
	align, err := option(p, "align", board.LayoutAligns, "start")
	if err != nil {
		return nil, err
	}
	origin, err := point(p, "origin")
	if err != nil {
		return nil, err
	}
	var result map[string]any
	err = b.Sending(func() error {
		frames, err := b.Stack(ids, direction, gap, wrapAt, align, origin, r.callerOf(p))
		result = map[string]any{"frames": board.FramesJSON(frames)}
		return err
	}, replyLine(rid, &result))
	if err != nil {
		return nil, err
	}
	return result, nil
}

func (r *Router) layoutTranslate(rid any, p map[string]any) (any, error) {
	ids, _, err := r.idsOnOneBoard(p)
	if err != nil {
		return nil, err
	}
	dx, ok1 := num(p, "dx")
	dy, ok2 := num(p, "dy")
	if !ok1 || !ok2 {
		return nil, invalid("dx and dy are required numbers")
	}
	b, err := r.heldBoard(p, ids[0])
	if err != nil {
		return nil, err
	}
	for _, id := range ids {
		if _, ok := b.Objects()[id]; !ok {
			return nil, board.NotFound("object %s on this board", id)
		}
	}
	var result map[string]any
	err = b.Sending(func() error {
		frames, err := b.Translate(ids, dx, dy, r.callerOf(p))
		result = map[string]any{"frames": board.FramesJSON(frames)}
		return err
	}, replyLine(rid, &result))
	if err != nil {
		return nil, err
	}
	return result, nil
}

func (r *Router) layoutGrid(rid any, p map[string]any) (any, error) {
	raw, ok := p["cells"].([]any)
	if !ok || len(raw) == 0 {
		return nil, invalid("cells must be a non-empty array of {id, row, col}")
	}
	cells := make([]board.GridCell, len(raw))
	for i, c := range raw {
		m := asMap(c)
		id, ok1 := m["id"].(string)
		row, ok2 := board.TruncInt(m["row"])
		col, ok3 := board.TruncInt(m["col"])
		if !ok1 || !ok2 || !ok3 {
			return nil, invalid("each cell needs id, row, and col (integers)")
		}
		cells[i] = board.GridCell{ID: id, Row: row, Col: col}
	}
	b, err := r.heldBoard(p, cells[0].ID)
	if err != nil {
		return nil, err
	}
	for _, c := range cells {
		if _, ok := b.Objects()[c.ID]; !ok {
			return nil, board.NotFound("object %s on this board", c.ID)
		}
	}
	colGap, ok := num(p, "colGap")
	if !ok {
		colGap = board.DefaultLayoutGap
	}
	rowGap, ok := num(p, "rowGap")
	if !ok {
		rowGap = board.DefaultLayoutGap
	}
	colAlign, err := option(p, "colAlign", board.LayoutAligns, "start")
	if err != nil {
		return nil, err
	}
	rowAlign, err := option(p, "rowAlign", board.LayoutAligns, "start")
	if err != nil {
		return nil, err
	}
	origin, err := point(p, "origin")
	if err != nil {
		return nil, err
	}
	var result map[string]any
	err = b.Sending(func() error {
		frames, grid, err := b.GridLayout(cells, colGap, rowGap, colAlign, rowAlign, origin, r.callerOf(p))
		columns, rows := []any{}, []any{}
		for _, t := range grid.Columns {
			columns = append(columns, map[string]any{"col": float64(t.Index), "x": t.Start, "w": t.Length})
		}
		for _, t := range grid.Rows {
			rows = append(rows, map[string]any{"row": float64(t.Index), "y": t.Start, "h": t.Length})
		}
		result = map[string]any{"frames": board.FramesJSON(frames), "columns": columns, "rows": rows}
		return err
	}, replyLine(rid, &result))
	if err != nil {
		return nil, err
	}
	return result, nil
}

// --- follow ---

// followReport is follow.report: the terminal's follow tile created or re-aimed, an API write on
// its own (Board.Sending), measured with its reply to request rid.
func (r *Router) followReport(rid any, p map[string]any) (any, error) {
	tile, err := str(p, "tile")
	if err != nil {
		return nil, err
	}
	var rng *model.LineRange
	if v, present := p["range"]; present {
		lr, err := mention.DecodeLineRange(v)
		if err != nil {
			return nil, invalid("%s", err.Error())
		}
		rng = &lr
	}
	var changes []model.LineRange
	if v, present := p["changes"]; present {
		decoded, err := mention.DecodeLineRanges(v)
		if err != nil {
			return nil, invalid("%s", err.Error())
		}
		changes = decoded
	}
	b, err := r.boardForObject(tile)
	if err != nil {
		return nil, err
	}
	path, err := str(p, "path")
	if err != nil {
		return nil, err
	}
	action, err := str(p, "action")
	if err != nil {
		return nil, err
	}
	result := map[string]any{}
	if err := b.Sending(func() error {
		_, _, err := b.Follow(tile, path, rng, changes, action)
		return err
	}, replyLine(rid, &result)); err != nil {
		return nil, err
	}
	return result, nil
}
