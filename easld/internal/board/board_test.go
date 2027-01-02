package board

import (
	"errors"
	"math"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

func frame(x, y, w, h float64) *model.Frame { return &model.Frame{X: x, Y: y, W: w, H: h} }

func recorder(b *Board) *[]model.Event {
	var events []model.Event
	b.OnEvent = func(e model.Event) { events = append(events, e) }
	return &events
}

func names(events []model.Event) []string {
	out := make([]string, len(events))
	for i, e := range events {
		out[i] = e.Name
	}
	return out
}

const formatOneBoard = `{"id":"brd_old","revision":5,"root":"\/old","objects":[
{"createdAt":"2025-01-01T00:00:00Z","createdBy":{"kind":"user"},"frame":{"h":100,"w":200,"x":0,"y":0},"id":"obj_note","props":{"markdown":"hi","scale":1.5},"rev":1,"type":"note","updatedAt":"2025-01-01T00:00:00Z","z":1},
{"createdAt":"2025-01-01T00:00:00Z","createdBy":{"kind":"user"},"frame":{"h":20,"w":80,"x":0,"y":300},"id":"obj_text","props":{"kind":"text","text":"t","scale":2},"rev":1,"type":"shape","updatedAt":"2025-01-01T00:00:00Z","z":2},
{"createdAt":"2025-01-01T00:00:00Z","createdBy":{"kind":"user"},"frame":{"h":1,"w":1,"x":0,"y":0},"id":"obj_group","props":{"members":["obj_note"],"name":"Plan"},"rev":1,"type":"group","updatedAt":"2025-01-01T00:00:00Z","z":3},
{"createdAt":"2025-01-01T00:00:00Z","createdBy":{"kind":"user"},"frame":{"h":594,"w":1000,"x":500,"y":0},"id":"obj_term","props":{"lifecycle":{"state":"working","seen":false}},"rev":1,"type":"terminal","updatedAt":"2025-01-01T00:00:00Z","z":4}],
"tray":[{"edited":false,"id":"men_gone","label":"x","stagedAt":"2025-01-01T00:00:00Z","target":{"kind":"object","object":"obj_missing"}},{"edited":false,"id":"men_kept","label":"note hi","stagedAt":"2025-01-01T00:00:00Z","target":{"kind":"object","object":"obj_note"}}],
"finalAnswers":{"obj_term":"answer","obj_missing":"gone"},"lifecycleSeq":{"obj_term|omp":3,"obj_missing|omp":9}}`

func TestFormatOneBoardLoadsMigrated(t *testing.T) {
	snap, err := store.DecodeSnapshot([]byte(formatOneBoard))
	if err != nil {
		t.Fatal(err)
	}
	b := FromSnapshot(snap)
	note := b.Objects()["obj_note"]
	if note.Frame.H != 126 || note.Props["zoom"] != 1.5 || note.Props["scale"] != nil {
		t.Errorf("note: frame %v props %v", note.Frame, note.Props)
	}
	if text := b.Objects()["obj_text"]; text.Frame.H != 20 || text.Props["textSize"] != 2.0 {
		t.Errorf("text shape: frame %v props %v", text.Frame, text.Props)
	}
	group := b.Objects()["obj_group"]
	if group.Props["title"] != "Plan" || group.Props["name"] != nil {
		t.Errorf("group props %v", group.Props)
	}
	// Refit to its member: padding 24 around, 32 title band on top.
	if want := (model.Frame{X: -24, Y: -56, W: 248, H: 206}); group.Frame != want {
		t.Errorf("group frame %v, want %v", group.Frame, want)
	}
	if lc := b.Objects()["obj_term"].Props["lifecycle"].(map[string]any); lc["restored"] != true {
		t.Errorf("working terminal not marked restored: %v", lc)
	}
	if len(b.Tray()) != 1 || b.Tray()[0].ID != "men_kept" {
		t.Errorf("tray %v", b.Tray())
	}
	saved := b.Snapshot()
	if !reflect.DeepEqual(saved.FinalAnswers, map[string]string{"obj_term": "answer"}) || !reflect.DeepEqual(saved.LifecycleSeq, map[string]int{"obj_term|omp": 3}) {
		t.Errorf("saved %+v", saved)
	}
	again := FromSnapshot(saved)
	if !reflect.DeepEqual(again.Snapshot().JSON(), saved.JSON()) {
		t.Error("a second load changed the board")
	}
}

func TestRevisionsChangedSinceAndRevConflicts(t *testing.T) {
	b := New("brd", "/r")
	a, _ := b.Create(model.Note, map[string]any{"markdown": "a"}, frame(0, 0, 100, 100), "", "")
	cursor := b.Revision()
	c, _ := b.Create(model.Note, map[string]any{"markdown": "c"}, frame(300, 0, 100, 100), "", "")
	if got := b.Changed(cursor); !reflect.DeepEqual(got, []string{c.ID}) {
		t.Fatalf("changed since %d: %v", cursor, got)
	}
	stale := 1
	if _, err := b.Update(a.ID, &stale, nil, nil, map[string]any{"markdown": "b"}, "", ""); err != nil {
		t.Fatal(err)
	}
	_, err := b.Update(a.ID, &stale, nil, nil, map[string]any{"markdown": "x"}, "", "")
	var be *Error
	if !errors.As(err, &be) || be.Code != "conflict" || be.Message != "object "+a.ID+" is at rev 2, not 1" {
		t.Fatalf("stale rev: %v", err)
	}
	if err := b.Delete(a.ID, ""); err != nil {
		t.Fatal(err)
	}
	if got := b.Changed(0); !reflect.DeepEqual(got, []string{c.ID}) {
		t.Fatalf("a deleted object is not changed: %v", got)
	}
}

// A terminal's host is where its session runs, fixed for its life: an update that names another
// host, or drops it (or gives a local terminal one), is refused and changes nothing; the same
// host written differently and other props pass.
func TestATerminalsHostCantChange(t *testing.T) {
	b := New("brd", "/r")
	hosted, _ := b.Create(model.Terminal, map[string]any{"host": "deckbox", "command": []any{"omp"}}, frame(0, 0, 100, 100), "", "")
	local, _ := b.Create(model.Terminal, map[string]any{}, frame(200, 0, 100, 100), "", "")
	for name, c := range map[string]struct {
		id    string
		props map[string]any
	}{
		"another host":     {hosted.ID, map[string]any{"host": "mini"}},
		"no host":          {hosted.ID, map[string]any{"host": nil}},
		"empty host":       {hosted.ID, map[string]any{"host": ""}},
		"a local one's":    {local.ID, map[string]any{"host": "deckbox"}},
		"with other props": {hosted.ID, map[string]any{"name": "x", "host": "mini"}},
	} {
		_, err := b.Update(c.id, nil, nil, nil, c.props, "", "")
		var be *Error
		if !errors.As(err, &be) || be.Code != "invalid_params" || !strings.Contains(be.Message, "host can't change") {
			t.Errorf("%s: %v", name, err)
		}
	}
	if got, _ := b.Object(hosted.ID); got.Props["host"] != "deckbox" || got.Props["name"] != nil || got.Rev != hosted.Rev {
		t.Errorf("a refused update changed the terminal: %+v", got)
	}
	if _, err := b.Update(hosted.ID, nil, nil, nil, map[string]any{"host": " deckbox ", "name": "agent"}, "", ""); err != nil {
		t.Errorf("the same host: %v", err)
	}
}

// The terminals a step created and ended are reported once it closes: a create or delete on its
// own at once, a batch's at its end, and none of a batch that failed (it put back what it did) or
// of a terminal created and deleted in one step (nothing started it). Other objects aren't.
func TestTerminalsAreReportedWhenTheirStepCloses(t *testing.T) {
	b := New("brd", "/r")
	var reports [][2][]string
	b.OnTerminals = func(created, ended []model.Object) {
		ids := func(list []model.Object) []string {
			out := []string{}
			for _, o := range list {
				out = append(out, o.ID)
			}
			return out
		}
		reports = append(reports, [2][]string{ids(created), ids(ended)})
	}
	alone, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 100, 100), "", "")
	b.Create(model.Note, map[string]any{"markdown": "n"}, frame(0, 200, 100, 100), "", "")
	var batched model.Object
	_ = b.Atomically(func() error {
		batched, _ = b.Create(model.Terminal, map[string]any{"host": "deckbox"}, frame(200, 0, 100, 100), "", "")
		brief, _ := b.Create(model.Terminal, map[string]any{}, frame(400, 0, 100, 100), "", "")
		if len(reports) != 1 {
			t.Errorf("reported before the step closed: %v", reports)
		}
		return b.Delete(brief.ID, "")
	})
	_ = b.Atomically(func() error {
		b.Create(model.Terminal, map[string]any{}, frame(600, 0, 100, 100), "", "")
		if err := b.Delete(alone.ID, ""); err != nil {
			return err
		}
		return InvalidParams("boom")
	})
	if err := b.Delete(alone.ID, ""); err != nil {
		t.Fatal(err)
	}
	want := [][2][]string{{{alone.ID}, {}}, {{batched.ID}, {}}, {{}, {alone.ID}}}
	if !reflect.DeepEqual(reports, want) {
		t.Errorf("reports %v, want %v", reports, want)
	}
}

func TestFailedAtomicStepRevertsEverythingAsOneRevision(t *testing.T) {
	b := New("brd", "/r")
	keep, _ := b.Create(model.Note, map[string]any{"markdown": "keep", "key": "K"}, frame(0, 0, 100, 100), "", "")
	before := b.Revision()
	events := recorder(b)
	err := b.Atomically(func() error {
		b.Create(model.Shape, map[string]any{"kind": "rect", "key": "NEW"}, frame(0, 300, 10, 10), "", "")
		if _, err := b.Update(keep.ID, nil, frame(50, 50, 100, 100), nil, map[string]any{"key": nil}, "", ""); err != nil {
			return err
		}
		if err := b.Delete(keep.ID, ""); err != nil {
			return err
		}
		return InvalidParams("boom")
	})
	if err == nil || err.Error() != "boom" {
		t.Fatalf("err %v", err)
	}
	if len(b.Objects()) != 1 {
		t.Fatalf("objects %v", b.Objects())
	}
	back := b.Objects()[keep.ID]
	if back.Frame != keep.Frame || back.Props["key"] != "K" || back.Rev <= 2 {
		t.Fatalf("not restored: %+v", back)
	}
	if o, ok, _ := b.Holder("K"); !ok || o.ID != keep.ID {
		t.Fatal("key K lost")
	}
	if _, ok, _ := b.Holder("NEW"); ok {
		t.Fatal("key of the reverted create remains")
	}
	if b.Revision() != before+1 {
		t.Fatalf("revision %d, want %d (one pinned revision)", b.Revision(), before+1)
	}
	// Reverted newest first: the delete (back as created), the update (back), the create (gone).
	want := []string{EventObjectCreated, EventObjectUpdated, EventObjectDeleted, EventObjectCreated, EventObjectUpdated, EventObjectDeleted}
	if !reflect.DeepEqual(names(*events), want) {
		t.Fatalf("events %v, want %v", names(*events), want)
	}
	page := b.Activity.Query(Since{}, 100, nil)
	last := page.Entries[len(page.Entries)-1]
	if last.Actor != SystemActor || !strings.HasPrefix(last.Summary, "reverted (batch failed): ") {
		t.Fatalf("last entry %+v", last)
	}
}

func TestBookkeepingWrittenInAFailedAtomicStepIsKeptWithoutARevision(t *testing.T) {
	b := New("brd", "/r")
	diagram, _ := b.Create(model.Diagram, map[string]any{"path": "main.go", "symbol": "run"}, frame(0, 0, 760, 480), "", "")
	graph := map[string]any{"root": "main.go#run", "nodes": []any{map[string]any{"id": "main.go#run"}}, "computedAt": "2026-10-17T12:00:00Z"}
	rollback := errors.New("rollback")
	err := b.Atomically(func() error {
		if err := b.WriteBookkeeping(diagram.ID, map[string]any{"graph": graph}); err != nil {
			return err
		}
		return rollback
	})
	if err != rollback {
		t.Fatalf("err %v", err)
	}
	want := diagram.Clone()
	want.Props["graph"] = graph
	if got := b.Objects()[diagram.ID]; !reflect.DeepEqual(got, want) {
		t.Fatalf("after the failed step %+v, want %+v", got, want)
	}
}

func TestKeysAreUniqueAndFollowDeletes(t *testing.T) {
	b := New("brd", "/r")
	a, _ := b.Create(model.Note, map[string]any{"markdown": "a", "key": "REL-1"}, frame(0, 0, 100, 100), "", "")
	err := b.CheckKey(map[string]any{"key": "REL-1"}, "")
	if err == nil || err.Error() != `key "REL-1" is held by `+a.ID+` (note "a")` {
		t.Fatalf("conflict: %v", err)
	}
	if err := b.CheckKey(map[string]any{"key": ""}, ""); err == nil || err.Error() != "props.key must be a non-empty string" {
		t.Fatalf("empty: %v", err)
	}
	if err := b.CheckKey(map[string]any{"key": "REL-1"}, a.ID); err != nil {
		t.Fatalf("own key: %v", err)
	}
	b.Create(model.Shape, map[string]any{"kind": "rect", "key": "REL-0"}, frame(0, 200, 10, 10), "", "")
	b.Create(model.Shape, map[string]any{"kind": "rect", "key": "OPS-1"}, frame(0, 300, 10, 10), "", "")
	var keys []any
	for _, o := range b.ObjectsWithKeyPrefix("REL-") {
		keys = append(keys, o.Props["key"])
	}
	if !reflect.DeepEqual(keys, []any{"REL-0", "REL-1"}) {
		t.Fatalf("prefix order %v", keys)
	}
	_ = b.Delete(a.ID, "")
	if _, ok, _ := b.Holder("REL-1"); ok {
		t.Fatal("deleted object still holds its key")
	}
}

func TestGroupsFollowMembersWithOneCascadeEntryPerRevision(t *testing.T) {
	b := New("brd", "/r")
	m1, _ := b.Create(model.Note, map[string]any{"markdown": "1"}, frame(0, 0, 100, 100), "", "")
	m2, _ := b.Create(model.Note, map[string]any{"markdown": "2"}, frame(200, 0, 100, 100), "", "")
	g, err := b.Create(model.Group, map[string]any{"members": []any{m1.ID, m2.ID}, "title": "G"}, nil, "", "")
	if err != nil {
		t.Fatalf("creating the group: %v", err)
	}
	if want := (model.Frame{X: -24, Y: -56, W: 348, H: 180}); g.Frame != want {
		t.Fatalf("group frame %v, want %v", g.Frame, want)
	}
	cursor := b.Activity.Cursor()
	if _, err := b.Translate([]string{g.ID}, 10, 20, ""); err != nil {
		t.Fatal(err)
	}
	if got := b.Objects()[g.ID].Frame; got != (model.Frame{X: -14, Y: -36, W: 348, H: 180}) {
		t.Fatalf("group after move %v", got)
	}
	seq := cursor
	page := b.Activity.Query(Since{Seq: &seq}, 100, nil)
	var groupEntries []Entry
	for _, e := range page.Entries {
		if e.ID == g.ID {
			groupEntries = append(groupEntries, e)
		}
	}
	if len(groupEntries) != 1 || groupEntries[0].Cause != GroupRefitCause || groupEntries[0].Summary != `group (2 members): moved (-24, -56) → (-14, -36)` {
		t.Fatalf("group entries %+v", groupEntries)
	}
	_ = b.Delete(m2.ID, "")
	if got := b.Objects()[g.ID].Frame; got != (model.Frame{X: -14, Y: -36, W: 148, H: 180}) {
		t.Fatalf("group after a member left %v", got)
	}
}

// A member moved so far from the other that the group around both would reach past the float
// range moves, and the group keeps the frame it had, one a board file holds. The board saves, and
// loads with the group as saved.
func TestGroupsPastTheFloatRangeKeepTheirFrame(t *testing.T) {
	b := New("brd", "/r")
	m1, _ := b.Create(model.Note, map[string]any{"markdown": "1"}, frame(1e308, 0, 100, 100), "", "")
	m2, _ := b.Create(model.Note, map[string]any{"markdown": "2"}, frame(0, 0, 100, 100), "", "")
	g, err := b.Create(model.Group, map[string]any{"members": []any{m1.ID, m2.ID}}, nil, "", "")
	if err != nil {
		t.Fatalf("creating the group: %v", err)
	}
	moved, err := b.Update(m2.ID, nil, frame(-1e308, 0, 100, 100), nil, nil, "", "")
	if err != nil || moved.Frame != *frame(-1e308, 0, 100, 100) {
		t.Fatalf("the member's move: %v, %v", moved.Frame, err)
	}
	if got := b.Objects()[g.ID].Frame; got != g.Frame {
		t.Fatalf("group after the move %v, want %v", got, g.Frame)
	}
	snapshot := b.Snapshot()
	if _, err := snapshot.Encode(); err != nil {
		t.Fatalf("the board does not save: %v", err)
	}
	if got := FromSnapshot(snapshot).Objects()[g.ID].Frame; got != g.Frame {
		t.Fatalf("group loaded at %v, want %v", got, g.Frame)
	}
}

func TestOnlyHTMLUpdatesMergeStateKeys(t *testing.T) {
	for _, typ := range []model.ObjectType{model.HTML, model.Shape} {
		b := New("brd", "/r")
		o, _ := b.Create(typ, map[string]any{"state": map[string]any{"draft": "saved", "cards": "old"}}, nil, "", "")
		updated, err := b.Update(o.ID, nil, nil, nil, map[string]any{"state": map[string]any{"cards": "new"}}, "", "")
		if err != nil {
			t.Fatal(err)
		}
		want := map[string]any{"cards": "new"}
		if typ == model.HTML {
			want["draft"] = "saved"
		}
		if !reflect.DeepEqual(updated.Props["state"], want) || o.Props["state"].(map[string]any)["cards"] != "old" {
			t.Fatalf("%s state = %v, original = %v", typ, updated.Props["state"], o.Props["state"])
		}
	}
}

func TestDeletingABoundObjectFreesArrowEndsWhereTheyWere(t *testing.T) {
	b := New("brd", "/r")
	a, _ := b.Create(model.Shape, map[string]any{"kind": "rect"}, frame(0, 0, 160, 100), "", "")
	c, _ := b.Create(model.Shape, map[string]any{"kind": "rect"}, frame(400, 0, 160, 100), "", "")
	arrow, _ := b.Create(model.Arrow, map[string]any{"from": map[string]any{"object": a.ID}, "to": map[string]any{"object": c.ID}}, frame(0, 0, 0, 0), "", "")
	path := b.ArrowPaths([]string{arrow.ID})[arrow.ID]
	end := path[len(path)-1]
	if err := b.Delete(c.ID, ""); err != nil {
		t.Fatal(err)
	}
	to := b.Objects()[arrow.ID].Props["to"].(map[string]any)
	if !reflect.DeepEqual(to, map[string]any{"point": []any{end.X, end.Y}}) {
		t.Fatalf("freed end %v, want point %v", to, end)
	}
	if from := b.Objects()[arrow.ID].Props["from"].(map[string]any); from["object"] != a.ID {
		t.Fatalf("other end changed: %v", from)
	}
}

func lifecycle(b *Board, tile string) map[string]any {
	lc, _ := b.Objects()[tile].Props["lifecycle"].(map[string]any)
	return lc
}

func TestTerminalNoticeFollowsTheUnintegratedProgram(t *testing.T) {
	b := New("brd", "/r")
	term, err := b.Create(model.Terminal, nil, frame(0, 0, 1000, 620), "", "")
	if err != nil {
		t.Fatal(err)
	}
	notice := func(message, program string, watched, bell, key bool) {
		t.Helper()
		if err := b.TerminalNotice(term.ID, message, program, watched, bell, key); err != nil {
			t.Fatal(err)
		}
	}
	lifecycle := func(want string) {
		t.Helper()
		if got := LifecycleState(b.Objects()[term.ID]); got != want {
			t.Fatalf("lifecycle %q, want %q", got, want)
		}
	}
	notice("vim rang", "vim", true, true, true)
	lifecycle("")
	notice("Waiting for you", "aider", true, false, false)
	lifecycle("idle")
	if err := b.NotifyingAgentSubmitted(term.ID); err != nil {
		t.Fatal(err)
	}
	lifecycle("unknown")
	notice("Tests pass", "aider", false, false, false)
	lifecycle("done")
	o := b.Objects()[term.ID]
	if got := lifecycleOf(o)["message"]; got != "Tests pass" || !NotifyingReports(o) {
		t.Fatalf("wrong notification lifecycle: %v", o.Props)
	}
	if !b.MarkSeen(term.ID) {
		t.Fatal("the foreground program's result could not be seen")
	}
	lifecycle("idle")
	if err := b.TerminalAtPrompt(term.ID); err != nil {
		t.Fatal(err)
	}
	lifecycle("")
	if err := b.ReportLifecycle(Report{Tile: term.ID, Kind: "omp", State: "working"}); err != nil {
		t.Fatal(err)
	}
	notice("From an integrated agent", "omp", false, false, false)
	lifecycle("working")
	if got := b.AttentionMarkers(nil); len(got) != 0 {
		t.Fatalf("the watched or integrated terminal raised attention: %v", got)
	}
}

func TestManagedViewerSignalsLeaveOwnerLifecycleAndMessagesAlone(t *testing.T) {
	b := New("brd", "/r")
	term, err := b.Create(model.Terminal, map[string]any{"command": []any{"tstack-v2", "owner", "terminal", "project"}}, frame(0, 0, 1000, 620), "", "")
	if err != nil {
		t.Fatal(err)
	}
	notice := func(bell bool) {
		t.Helper()
		if err := b.TerminalNotice(term.ID, "viewer notice", "tstack-v2", false, bell, false); err != nil {
			t.Fatal(err)
		}
	}
	notice(true)
	if props := b.Objects()[term.ID].Props; props["agent"] != nil || props["lifecycle"] != nil {
		t.Fatalf("a bell between launches invented an agent: %v", props)
	}

	protocol := 4
	report := Report{Tile: term.ID, Kind: "omp-managed", State: "working", Protocol: &protocol, Lease: 100}
	if err := b.ReportLifecycle(report); err != nil {
		t.Fatal(err)
	}
	message := NewMessage("handoff for the owner", "", "", "now", nil)
	if err := b.QueueMessage(message, term.ID); err != nil {
		t.Fatal(err)
	}
	if err := b.TerminalAtPrompt(term.ID); err != nil {
		t.Fatal(err)
	}
	o := b.Objects()[term.ID]
	if LifecycleState(o) != "working" || !TakesMessages(o) {
		t.Fatalf("a viewer shell prompt ended the owner registration: %v", o.Props)
	}
	if queued := b.Messages(term.ID); len(queued) != 1 || queued[0].ID != message.ID {
		t.Fatalf("a viewer shell prompt changed the queue: %v", queued)
	}

	if _, err := b.Update(term.ID, nil, nil, nil, map[string]any{"agent": map[string]any{"kind": "omp-managed", "lease": 100.0, "leaseUntil": 1.0}}, term.ID, ""); err != nil {
		t.Fatal(err)
	}
	if err := b.TerminalAtPrompt(term.ID); err != nil {
		t.Fatal(err)
	}
	notice(false)
	o = b.Objects()[term.ID]
	if LifecycleState(o) != "" || !ManagedLeaseExpired(o, time.Now()) || len(b.Messages(term.ID)) != 0 {
		t.Fatalf("the expired owner was replaced by a notification or kept its queue: %v", o.Props)
	}
	if err := b.ReportLifecycle(report); err != nil {
		t.Fatal(err)
	}
	o = b.Objects()[term.ID]
	if LifecycleState(o) != "working" || !TakesMessages(o) {
		t.Fatalf("the expired owner could not renew after a viewer notice: %v", o.Props)
	}
}

func TestLifecycleStalenessApprovalsAndDone(t *testing.T) {
	b := New("brd", "/r")
	term, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 1000, 620), "", "")
	seq := func(n int) *int { return &n }
	call := func(s string) *string { return &s }
	report := func(r Report) {
		t.Helper()
		r.Tile, r.Kind = term.ID, "omp"
		if err := b.ReportLifecycle(r); err != nil {
			t.Fatal(err)
		}
	}
	report(Report{State: "working", Seq: seq(2)})
	report(Report{State: "idle", Seq: seq(1)})
	if lifecycle(b, term.ID)["state"] != "working" {
		t.Fatal("a stale report applied")
	}
	report(Report{State: "blocked", Seq: seq(3), Call: call("c1"), Message: call("Allow rm?")})
	report(Report{State: "blocked", Seq: seq(4), Call: call("c2"), Message: call("Allow push?")})
	report(Report{State: "working", Seq: seq(5), Call: call("c1")})
	if lc := lifecycle(b, term.ID); lc["state"] != "blocked" || lc["message"] != "Allow push?" {
		t.Fatalf("after one approval: %v", lc)
	}
	report(Report{State: "working", Seq: seq(6), Call: call("c2")})
	final := "all done"
	report(Report{State: "idle", Seq: seq(7), Final: &final})
	if lc := lifecycle(b, term.ID); lc["state"] != "done" || lc["seen"] != false {
		t.Fatalf("finished turn: %v", lc)
	}
	if answer, _ := b.FinalAnswer(term.ID); answer != "all done" {
		t.Fatalf("final %q", answer)
	}
	err := b.ReportLifecycle(Report{Tile: term.ID, Kind: "omp", State: "working", Final: &final})
	if err == nil || err.Error() != "final comes only with state idle: the answer of the turn that just ended" {
		t.Fatalf("final with working: %v", err)
	}
	report(Report{State: "working", Seq: seq(8)})
	if _, ok := b.FinalAnswer(term.ID); ok {
		t.Fatal("a new turn kept the last answer")
	}
}

// The killed agent's release can reach the board before the restart records the relaunch:
// throughout that window the unseen answer stays, and the relaunched agent's idle leaves it
// done. Any other lifecycle the restart began with ends.
func TestARestartKeepsAnUnseenAnswerThroughoutTheKilledAgentsRelease(t *testing.T) {
	b := New("brd", "/r")
	term, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 1000, 620), "", "")
	report := func(state string, message *string) {
		t.Helper()
		if err := b.ReportLifecycle(Report{Tile: term.ID, Kind: "omp", State: state, Message: message}); err != nil {
			t.Fatal(err)
		}
	}
	restart := func() {
		t.Helper()
		b.AgentRestartBegan(term.ID)
		if err := b.ReleaseAgent(term.ID); err != nil {
			t.Fatal(err)
		}
		if err := b.RestartedAgent(term.ID, []string{"omp"}, map[string]any{"kind": "omp"}); err != nil {
			t.Fatal(err)
		}
		b.AgentRestartEnded(term.ID)
	}
	answer := "Tests pass."
	report("working", nil)
	report("idle", &answer)
	restart()
	if lc, want := lifecycle(b, term.ID), map[string]any{"state": "done", "seen": false, "message": answer}; !reflect.DeepEqual(lc, want) {
		t.Fatalf("restarted to %v, want %v", lc, want)
	}
	report("idle", nil)
	if lc := lifecycle(b, term.ID); lc["state"] != "done" || lc["seen"] != false {
		t.Fatalf("the relaunched agent's idle: %v", lc)
	}
	report("working", nil)
	restart()
	if lc := lifecycle(b, term.ID); lc != nil {
		t.Fatalf("a restart while working kept %v", lc)
	}
}

// A turn that ended on an error stays through a restart, seen or not, and through the relaunched
// agent's reports that start no turn (an idle without an error, an unknown): the relaunched agent
// has no error to report again (#102). A turn starting ends it, with the turn error.
func TestARestartKeepsATurnThatEndedOnAnErrorUntilANewTurn(t *testing.T) {
	b := New("brd", "/r")
	term, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 1000, 620), "", "")
	report := func(state string, failure *string) {
		t.Helper()
		if err := b.ReportLifecycle(Report{Tile: term.ID, Kind: "omp", State: state, Error: failure}); err != nil {
			t.Fatal(err)
		}
	}
	restart := func() {
		t.Helper()
		b.AgentRestartBegan(term.ID)
		if err := b.RestartedAgent(term.ID, []string{"omp"}, map[string]any{"kind": "omp"}); err != nil {
			t.Fatal(err)
		}
		b.AgentRestartEnded(term.ID)
	}
	failure := "400 invalid_request_error: compaction block must be sent first"
	for _, seen := range []bool{false, true} {
		report("working", nil)
		report("idle", &failure)
		failed := map[string]any{"state": "idle", "seen": false, "message": failure, "error": failure, "errorCount": 1.0, "errorSince": lifecycle(b, term.ID)["errorSince"]}
		if lc := lifecycle(b, term.ID); !reflect.DeepEqual(lc, failed) {
			t.Errorf("seen %v: the failed turn %v, want %v", seen, lc, failed)
		}
		if seen {
			b.seenSinceWorking[term.ID] = true
		}
		restart()
		if lc := lifecycle(b, term.ID); !reflect.DeepEqual(lc, failed) {
			t.Errorf("seen %v: restarted to %v, want %v", seen, lc, failed)
		}
		report("idle", nil)
		relaunched := map[string]any{"state": "idle", "seen": seen, "message": failure, "error": failure, "errorCount": 1.0, "errorSince": failed["errorSince"]}
		if lc := lifecycle(b, term.ID); !reflect.DeepEqual(lc, relaunched) {
			t.Errorf("seen %v: the relaunched agent's idle left %v, want %v", seen, lc, relaunched)
		}
		report("unknown", nil)
		relaunched["via"] = NotifyingVia
		if lc := lifecycle(b, term.ID); !reflect.DeepEqual(lc, relaunched) {
			t.Errorf("seen %v: an unknown left %v, want %v", seen, lc, relaunched)
		}
		if got := b.turnErrors[term.ID]; got != failure {
			t.Errorf("seen %v: turn error %q", seen, got)
		}
		report("working", nil)
		if lc := lifecycle(b, term.ID); !reflect.DeepEqual(lc, map[string]any{"state": "working", "seen": false}) {
			t.Errorf("seen %v: a new turn left %v", seen, lc)
		}
		if got, ok := b.turnErrors[term.ID]; ok {
			t.Errorf("seen %v: a new turn kept the turn error %q", seen, got)
		}
	}
	report("idle", nil)
	b.seenSinceWorking[term.ID] = true
	restart()
	if lc := lifecycle(b, term.ID); lc != nil {
		t.Errorf("a seen finished turn restarted to %v", lc)
	}
}

func TestAttentionFromEarlierTurnsClearsOnTheNextMarker(t *testing.T) {
	b := New("brd", "/r")
	term, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 1000, 620), "", "")
	n1, _ := b.Create(model.Note, map[string]any{"markdown": "1"}, frame(0, 700, 100, 100), "", "")
	n2, _ := b.Create(model.Note, map[string]any{"markdown": "2"}, frame(200, 700, 100, 100), "", "")
	n3, _ := b.Create(model.Note, map[string]any{"markdown": "3"}, frame(400, 700, 100, 100), "", "")
	_ = b.ReportLifecycle(Report{Tile: term.ID, Kind: "omp", State: "working"})
	if _, cleared, _ := b.RaiseAttention(n1.ID, nil, term.ID); len(cleared) != 0 {
		t.Fatal("cleared within a turn")
	}
	if _, cleared, _ := b.RaiseAttention(n2.ID, nil, term.ID); len(cleared) != 0 {
		t.Fatal("cleared a marker of the same turn")
	}
	_ = b.ReportLifecycle(Report{Tile: term.ID, Kind: "omp", State: "idle"})
	_ = b.ReportLifecycle(Report{Tile: term.ID, Kind: "omp", State: "working"})
	_, cleared, _ := b.RaiseAttention(n3.ID, nil, term.ID)
	if !reflect.DeepEqual(cleared, sortedPair(n1.ID, n2.ID)) {
		t.Fatalf("cleared %v", cleared)
	}
}

func sortedPair(a, b string) []string {
	if a < b {
		return []string{a, b}
	}
	return []string{b, a}
}

func TestPlacementBesideTheCallerAndStackingAnswers(t *testing.T) {
	b := New("brd", "/r")
	term, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 1000, 620), "", "")
	first, _ := b.Create(model.Note, map[string]any{"markdown": "1"}, nil, "", term.ID)
	if first.Frame != (model.Frame{X: 1024, Y: 0, W: 280, H: 266}) {
		t.Fatalf("first answer at %v", first.Frame)
	}
	second, _ := b.Create(model.Note, map[string]any{"markdown": "2"}, nil, "", term.ID)
	if second.Frame != (model.Frame{X: 1024, Y: 290, W: 280, H: 266}) {
		t.Fatalf("second answer at %v, want below the first", second.Frame)
	}
	nobody, _ := b.Create(model.Note, map[string]any{"markdown": "u"}, nil, "", "")
	for _, o := range []model.Object{term, first, second} {
		if o.Frame.Intersects(model.Frame{X: nobody.Frame.X - 23, Y: nobody.Frame.Y - 23, W: nobody.Frame.W + 46, H: nobody.Frame.H + 46}) {
			t.Fatalf("user's note at %v crowds %v", nobody.Frame, o.Frame)
		}
	}
}

// A follow tile's history is client-writable props: entries that aren't objects are kept as
// they are, never read as one (the trim drops the oldest non-edit entry).
func TestFollowHistoryToleratesEntriesThatArentObjects(t *testing.T) {
	root := t.TempDir()
	if err := os.WriteFile(filepath.Join(root, "b.go"), []byte("package b\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	b := New("brd", root)
	term, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 1000, 620), "", "")
	history := make([]any, FollowHistoryLimit)
	history[0] = "junk"
	b.Create(model.Code, map[string]any{"path": "a.go", "followOf": term.ID, "history": history}, frame(0, 700, 600, 400), "", "")
	follow, ok, err := b.Follow(term.ID, root+"/b.go", nil, nil, "edit")
	if err != nil || !ok {
		t.Fatal(ok, err)
	}
	got := follow.Props["history"].([]any)
	if len(got) != FollowHistoryLimit || got[0].(map[string]any)["path"] != "b.go" || got[1] != "junk" {
		t.Fatalf("history %v", got)
	}
}

// A new code tile without a frame is as wide as its file's longest line needs at its zoom (200
// columns at most), never narrower than the default (Board.newCodeSize). The same files, and
// widths, as BoardTests' aNewCodeTileWithoutAFrameWidensToItsFilesLongestLine.
func TestANewCodeTileWithoutAFrameWidensToItsFilesLongestLine(t *testing.T) {
	root := t.TempDir()
	write := func(name, text string) {
		if err := os.WriteFile(filepath.Join(root, name), []byte(text), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	a := strings.Repeat("a", 100)
	write("wide.ts", "short\r\n\t"+strings.Repeat("x", 150)+"\r\nshort\r\n") // CRLF dropped, the tab 4: 154 columns
	write("cr.ts", a+"\ry\n")                                                // a lone CR stays a column: 102
	write("bad.ts", a+"\xE2\x82\n")                                          // one U+FFFD for the cut-off sequence: 101
	write("huge.js", strings.Repeat("y", 300)+"\n")
	write("short.ts", "let a = 1\n")
	width := func(columns, lines int) float64 {
		return math.Ceil(measure.GutterWidth(lines) + float64(columns)*measure.CharAdvance + measure.TrailingPadding)
	}
	b := New("brd", root)
	fallback, _ := DefaultSize(model.Code)
	for _, c := range []struct {
		props map[string]any
		frame *model.Frame
		w     float64
	}{
		{map[string]any{"path": "wide.ts"}, nil, width(154, 3)},
		{map[string]any{"path": filepath.Join(root, "wide.ts")}, nil, width(154, 3)},
		{map[string]any{"path": "cr.ts"}, nil, width(102, 1)},
		{map[string]any{"path": "bad.ts"}, nil, width(101, 1)},
		{map[string]any{"path": "wide.ts", "zoom": 1.5}, nil, math.Ceil(width(154, 3) * 1.5)},
		{map[string]any{"path": "huge.js"}, nil, measure.DefaultFitWidth},
		{map[string]any{"path": "short.ts"}, nil, fallback},
		{map[string]any{"path": "gone.ts"}, nil, fallback},
		{map[string]any{"path": "wide.ts", "pinnedCommit": "HEAD"}, nil, fallback},
		{map[string]any{"path": "wide.ts", "ref": "main"}, nil, fallback},
		{map[string]any{"path": "wide.ts", "followOf": "obj_t"}, nil, fallback},
		{map[string]any{"path": "wide.ts"}, frame(0, 0, 500, 300), 500},
	} {
		if got, _ := b.Create(model.Code, c.props, c.frame, "", ""); got.Frame.W != c.w {
			t.Errorf("%v: width %v, want %v", c.props, got.Frame.W, c.w)
		}
	}
}

// indexesMatch fails t unless b's indexes are what indexing its objects afresh makes.
func indexesMatch(t *testing.T, b *Board, after string) {
	t.Helper()
	fresh := New(b.id, b.root)
	for _, o := range b.objects {
		fresh.indexed(nil, &o)
	}
	for _, o := range b.objects {
		fresh.reindexKey(o.ID, nil, o.Props)
	}
	if !reflect.DeepEqual(b.mentionIndex, fresh.mentionIndex) || !reflect.DeepEqual(b.names, fresh.names) || !reflect.DeepEqual(b.keyHolders, fresh.keyHolders) || b.regionsLen != fresh.regionsLen {
		t.Fatalf("after %s the indexes are\n%+v\n%v\n%v\n%d\nnot\n%+v\n%v\n%v\n%d", after, b.mentionIndex, b.names, b.keyHolders, b.regionsLen, fresh.mentionIndex, fresh.names, fresh.keyHolders, fresh.regionsLen)
	}
}

// The board's indexes follow its objects: created, moved, renamed, rebound, deleted, and loaded
// from a file repeating an id and holding a group refit.
func TestTheIndexesFollowTheObjects(t *testing.T) {
	b := New("brd_index", t.TempDir())
	lead, _ := b.Create(model.Terminal, map[string]any{"name": "lead"}, frame(0, 0, 600, 400), "", "")
	peer, _ := b.Create(model.Terminal, map[string]any{"name": "peer"}, frame(700, 0, 600, 400), "", "")
	shape, _ := b.Create(model.Shape, map[string]any{"kind": "rect"}, frame(0, 500, 60, 60), "", "")
	arrow, _ := b.Create(model.Arrow, map[string]any{"from": map[string]any{"object": lead.ID}, "to": map[string]any{"object": shape.ID}}, nil, "", "")
	loose, _ := b.Create(model.Arrow, map[string]any{"from": map[string]any{"point": []any{1.0, 2.0}}, "to": map[string]any{"point": []any{3.0, 4.0}}}, nil, "", "")
	group, err := b.Create(model.Group, map[string]any{"members": []any{shape.ID}}, nil, "", "")
	if err != nil {
		t.Fatalf("creating the group: %v", err)
	}
	indexesMatch(t, b, "creating")
	for what, update := range map[string]func() (model.Object, error){
		"moving": func() (model.Object, error) { return b.Update(shape.ID, nil, frame(10, 510, 60, 60), nil, nil, "", "") },
		"renaming": func() (model.Object, error) {
			return b.Update(peer.ID, nil, nil, nil, map[string]any{"name": "a longer name"}, "", "")
		},
		"rebinding": func() (model.Object, error) {
			return b.Update(arrow.ID, nil, nil, nil, map[string]any{"to": map[string]any{"object": peer.ID}}, "", "")
		},
		"loosening": func() (model.Object, error) {
			return b.Update(loose.ID, nil, nil, nil, map[string]any{"to": map[string]any{"point": []any{9.0, 9.0}}}, "", "")
		},
	} {
		if _, err := update(); err != nil {
			t.Fatal(err)
		}
		indexesMatch(t, b, what)
	}
	for _, id := range []string{lead.ID, group.ID, loose.ID} {
		if err := b.Delete(id, ""); err != nil {
			t.Fatal(err)
		}
		indexesMatch(t, b, "deleting "+id)
	}
	if _, err := b.Update(peer.ID, nil, nil, nil, map[string]any{"key": "branch:new"}, "", ""); err != nil {
		t.Fatal(err)
	}
	indexesMatch(t, b, "keying")
	repeated := b.Snapshot()
	again := peer
	again.Props = map[string]any{"name": "x", "key": "branch:old"}
	repeated.Objects = append([]model.Object{again}, repeated.Objects...)
	repeated.Objects = append(repeated.Objects, model.Object{ID: "obj_group", Type: model.Group, Frame: model.Frame{W: 1, H: 1}, Props: map[string]any{"members": []any{shape.ID}}})
	indexesMatch(t, FromSnapshot(repeated), "loading")
}

// A board file recording a tile twice, keyed "old" then "new": the tile holds "new" alone.
func TestARepeatedRecordHoldsItsLastKeyAlone(t *testing.T) {
	b := New("brd_keys", t.TempDir())
	tile, _ := b.Create(model.Note, map[string]any{"markdown": "hi", "key": "new"}, frame(0, 0, 100, 100), "", "")
	snapshot := b.Snapshot()
	old := tile
	old.Props = map[string]any{"markdown": "hi", "key": "old"}
	snapshot.Objects = append([]model.Object{old}, snapshot.Objects...)
	loaded := FromSnapshot(snapshot)
	if _, held, _ := loaded.Holder("old"); held {
		t.Fatal(`"old" still names the tile`)
	}
	if holder, held, _ := loaded.Holder("new"); !held || holder.ID != tile.ID {
		t.Fatalf(`"new" names %v, %v`, holder.ID, held)
	}
}
