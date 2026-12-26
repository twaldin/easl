package board

import (
	"errors"
	"reflect"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

func replayBoard(t *testing.T, b *Board, redo bool) BoardReplay {
	t.Helper()
	r, err := b.ReplayLatest(redo, viewerA, 0, AnyRevision, nil)
	if err != nil {
		t.Fatal(err)
	}
	return r
}

// said is what a window tells of a replay.
func said(r BoardReplay) string {
	if r.By == "" {
		return r.Did
	}
	return r.By + " " + r.Did
}

func TestUndoTakesBackTheLatestChangeWhoeverMadeIt(t *testing.T) {
	b := New("brd", "/r")
	agent, _ := b.CreateWithID(agentTile, model.Terminal, map[string]any{"name": "api"}, frame(0, 0, 400, 300), "", "")
	note, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(500, 0, 200, 100), "", "")
	viewerMove(t, b, viewerA, 1, note.ID, frame(500, 200, 200, 100))
	var tiles []string
	if err := b.Atomically(func() error {
		for i := range 3 {
			o, err := b.Create(model.Code, map[string]any{"path": "a.go"}, frame(float64(900+i*700), 0, 640, 446), "", agent.ID)
			if err != nil {
				return err
			}
			tiles = append(tiles, o.ID)
		}
		_, err := b.Create(model.Arrow, map[string]any{"from": map[string]any{"object": tiles[0]}, "to": map[string]any{"object": tiles[1]}}, nil, "", agent.ID)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	viewerMove(t, b, viewerB, 1, note.ID, frame(500, 400, 200, 100))
	agentWrite(t, b, note.ID, nil, map[string]any{"markdown": "plan, and a test"})
	// What the agent's integration reports is no one's change.
	if _, err := b.Update(agent.ID, nil, nil, nil, map[string]any{"lifecycle": map[string]any{"state": "working"}, "title": "omp"}, agent.ID, ""); err != nil {
		t.Fatal(err)
	}
	was := map[string]model.Object{}
	for id, o := range b.Objects() {
		was[id] = o.Clone()
	}

	undone := []string{
		"api changed a note",
		"another window moved a note",
		"api created 3 code tiles, an arrow",
		"moved a note",
	}
	for _, want := range undone {
		if got := said(replayBoard(t, b, false)); got != want {
			t.Fatalf("undid %q, want %q", got, want)
		}
	}
	now := b.Objects()[note.ID]
	if len(b.Objects()) != 2 || now.Frame != note.Frame || now.Props["markdown"] != "plan" {
		t.Fatalf("undone: %d objects, note %+v", len(b.Objects()), now)
	}
	for i := len(undone) - 1; i >= 0; i-- {
		if got := said(replayBoard(t, b, true)); got != undone[i] {
			t.Fatalf("redid %q, want %q", got, undone[i])
		}
	}
	if r := replayBoard(t, b, true); r.At != 0 {
		t.Fatalf("nothing is left to redo: %+v", r)
	}
	for id, o := range was {
		if got, ok := b.Objects()[id]; !ok || !sameContent(got, o) || !reflect.DeepEqual(got.Props["lifecycle"], o.Props["lifecycle"]) {
			t.Fatalf("redone: %s is %+v, was %+v", id, got, o)
		}
	}
}

func TestUndoNeverTakesBackWhatWasWrittenSinceWithIt(t *testing.T) {
	b := New("brd", "/r")
	note, _ := b.Create(model.Note, map[string]any{"markdown": "one"}, frame(0, 0, 200, 100), "", "")
	write := func(text string) func() error {
		return func() error {
			_, err := b.Update(note.ID, nil, nil, nil, map[string]any{"markdown": text}, "", "")
			return err
		}
	}
	viewerWrite(t, b, viewerA, 1, write("one two"))
	agentWrite(t, b, note.ID, frame(0, 0, 200, 300), map[string]any{"markdown": "one two three"})
	viewerWrite(t, b, viewerB, 1, write("one two three four"))

	// A window that only knows its own steps finds the text written over, and leaves it.
	if r := replayOf(t, b, viewerA, 1, false); !reflect.DeepEqual(r.kept, []string{note.ID}) || b.Objects()[note.ID].Props["markdown"] != "one two three four" {
		t.Fatalf("own step: %+v, %v", r, b.Objects()[note.ID].Props)
	}
	for _, want := range []string{"one two three", "one two", "one"} {
		if r := replayBoard(t, b, false); len(r.Kept) != 0 || b.Objects()[note.ID].Props["markdown"] != want {
			t.Fatalf("undone to %v, want %q (%+v)", b.Objects()[note.ID].Props["markdown"], want, r)
		}
	}
	replayBoard(t, b, true)
	// Someone writes after an undo: what was undone would overwrite it, so it is gone.
	agentWrite(t, b, note.ID, nil, map[string]any{"markdown": "one, says api"})
	if r := replayBoard(t, b, true); r.At != 0 || b.Objects()[note.ID].Props["markdown"] != "one, says api" {
		t.Fatalf("redo after a change: %+v, %v", r, b.Objects()[note.ID].Props)
	}
	replayBoard(t, b, false)
	if got := b.Objects()[note.ID].Props["markdown"]; got != "one two" {
		t.Fatalf("undone to %v", got)
	}
}

// The host's own writes are no steps, and an undo of what came before goes past them.
func TestUndoGoesPastWhatTheHostWroteItself(t *testing.T) {
	b := New("brd", "/r")
	note, _ := b.Create(model.Note, map[string]any{"markdown": "one"}, frame(0, 0, 200, 100), "", "")
	agentWrite(t, b, note.ID, nil, map[string]any{"markdown": "two"})
	if _, err := b.Update(note.ID, nil, nil, nil, map[string]any{"markdown": "two, anchored"}, "", SystemActor); err != nil {
		t.Fatal(err)
	}
	if replayBoard(t, b, false); b.Objects()[note.ID].Props["markdown"] != "one" {
		t.Fatalf("undone: %v", b.Objects()[note.ID].Props)
	}
	if _, err := b.Update(note.ID, nil, nil, nil, map[string]any{"title": "Plan"}, "", SystemActor); err != nil {
		t.Fatal(err)
	}
	if replayBoard(t, b, false); len(b.Objects()) != 0 {
		t.Fatalf("its creation stays: %v", b.Objects())
	}

	temporary, _ := b.Create(model.Note, nil, frame(0, 0, 200, 100), "", agentTile)
	mine, _ := b.Create(model.Shape, map[string]any{"kind": "rect"}, frame(0, 0, 200, 100), "", "")
	viewerMove(t, b, viewerA, 1, temporary.ID, frame(9, 0, 200, 100))
	if err := b.unrecorded(func() error { return b.delete(temporary.ID, "", SystemActor) }); err != nil {
		t.Fatal(err)
	}
	if r := replayBoard(t, b, false); r.Did != "created a shape" || len(b.Objects()) != 0 {
		t.Fatalf("the move of an expired note is nothing to undo: %+v, %s", r, mine.ID)
	}
}

func TestTheWritesOfAWindowsGestureAreOneStep(t *testing.T) {
	b := New("brd", "/r")
	var ids []string
	for i := range 3 {
		o, _ := b.Create(model.Note, nil, frame(float64(i*300), 0, 200, 100), "", "")
		ids = append(ids, o.ID)
	}
	remove := func(id string) func() error { return func() error { return b.Delete(id, "") } }
	viewerWrite(t, b, viewerA, 7, remove(ids[0]))
	agentWrite(t, b, ids[2], frame(600, 50, 200, 100), nil)
	viewerWrite(t, b, viewerA, 7, remove(ids[1]))
	if r := replayBoard(t, b, false); r.Did != "deleted 2 notes" || len(b.Objects()) != 3 {
		t.Fatalf("%+v", r)
	}
	if r := replayBoard(t, b, false); said(r) != "an agent moved a note" {
		t.Fatalf("%+v", r)
	}

	// What was typed goes before the move that came after it, though the host had that first.
	viewerMove(t, b, viewerA, 9, ids[1], frame(300, 90, 200, 100))
	viewerWrite(t, b, viewerA, 8, func() error {
		_, err := b.Update(ids[0], nil, nil, nil, map[string]any{"markdown": "typed"}, "", "")
		return err
	})
	if r := replayBoard(t, b, false); r.Did != "moved a note" {
		t.Fatalf("%+v", r)
	}

	// An agent changed the same note between two writes of a gesture: each is a step then.
	b = New("brd", "/r")
	note, _ := b.Create(model.Note, map[string]any{"markdown": "a"}, frame(0, 0, 200, 100), "", "")
	text := func(s string) func() error {
		return func() error {
			_, err := b.Update(note.ID, nil, nil, nil, map[string]any{"markdown": s}, "", "")
			return err
		}
	}
	viewerWrite(t, b, viewerA, 1, text("b"))
	agentWrite(t, b, note.ID, nil, map[string]any{"markdown": "c"})
	viewerWrite(t, b, viewerA, 1, text("d"))
	for _, want := range []string{"c", "b", "a"} {
		if replayBoard(t, b, false); b.Objects()[note.ID].Props["markdown"] != want {
			t.Fatalf("undone to %v, want %s", b.Objects()[note.ID].Props["markdown"], want)
		}
	}

	// A note that was left empty never was.
	viewerWrite(t, b, viewerA, 2, func() error {
		_, err := b.CreateWithID("obj_empty", model.Note, nil, frame(0, 0, 9, 9), "", "")
		return err
	})
	viewerWrite(t, b, viewerA, 2, remove("obj_empty"))
	if r := replayBoard(t, b, false); r.Did != "created a note" || len(b.Objects()) != 0 {
		t.Fatalf("%+v", r)
	}
}

func TestUndoEndsNoTerminalUnasked(t *testing.T) {
	b := New("brd", "/r")
	var created, ended []string
	b.OnTerminals = func(c, e []model.Object) {
		for _, o := range c {
			created = append(created, o.ID)
		}
		for _, o := range e {
			ended = append(ended, o.ID)
		}
	}
	worker, _ := b.Create(model.Terminal, map[string]any{"name": "worker"}, frame(0, 0, 400, 300), "", agentTile)
	if r := replayBoard(t, b, false); !reflect.DeepEqual(r.Ends, []string{worker.ID}) || r.Did != "created a terminal" || len(b.Objects()) != 1 || len(ended) != 0 {
		t.Fatalf("%+v", r)
	}
	// Who agreed to end it meant that change: with another one before it, nothing is undone.
	at := replayBoard(t, b, false).At
	note, _ := b.Create(model.Note, nil, frame(500, 0, 200, 100), "", agentTile)
	if r, err := b.ReplayLatest(false, viewerA, at-1, at, []string{worker.ID}); err != nil || r.At != 0 || len(b.Objects()) != 2 {
		t.Fatalf("%+v, %v", r, err)
	}
	if replayBoard(t, b, false); b.Objects()[note.ID].ID != "" {
		t.Fatal("the note is still there")
	}
	if r, err := b.ReplayLatest(false, viewerA, at-1, at, []string{worker.ID}); err != nil || len(r.Ends) != 0 || !reflect.DeepEqual(ended, []string{worker.ID}) {
		t.Fatalf("%+v, %v, ended %v", r, err, ended)
	}
	created = nil
	if replayBoard(t, b, true); !reflect.DeepEqual(created, []string{worker.ID}) {
		t.Fatalf("redo starts %v", created)
	}
}

// A window's own steps, which the host does not know, say between which changes they are.
func TestUndoAndRedoKeepToTheRevisionsAskedFor(t *testing.T) {
	b := New("brd", "/r")
	first, _ := b.Create(model.Note, nil, frame(0, 0, 200, 100), "", "")
	between := b.Revision()
	second, _ := b.Create(model.Note, nil, frame(300, 0, 200, 100), "", "")
	replay := func(redo bool, after, until int) int {
		r, err := b.ReplayLatest(redo, viewerA, after, until, nil)
		if err != nil {
			t.Fatal(err)
		}
		return r.At
	}
	at := replay(false, between, AnyRevision)
	if _, there := b.Objects()[second.ID]; there || at <= between {
		t.Fatalf("undid %d", at)
	}
	if replay(false, between, AnyRevision) != 0 || len(b.Objects()) != 1 {
		t.Fatal("the window's own step is the next to undo")
	}
	if replay(false, 0, AnyRevision) > between || len(b.Objects()) != 0 {
		t.Fatal("the first note is still there")
	}
	if replay(true, 0, between) == 0 || replay(true, 0, between) != 0 || b.Objects()[first.ID].ID == "" {
		t.Fatal("the window's own step is the next to redo")
	}
	if replay(true, 0, AnyRevision) != at {
		t.Fatal("the second note keeps its place")
	}
}

func TestARefusedOrFailedWriteIsNoStepToUndo(t *testing.T) {
	b := New("brd", "/r")
	b.MaxLine = 4096
	note, _ := b.Create(model.Note, map[string]any{"markdown": "short"}, frame(0, 0, 200, 100), "", "")
	long := string(make([]byte, 5000))
	err := b.Sending(func() error {
		_, err := b.Update(note.ID, nil, nil, nil, map[string]any{"markdown": long}, "", "")
		return err
	}, nil)
	if err == nil {
		t.Fatal("the long note went")
	}
	failed := errors.New("no")
	if err := b.Atomically(func() error { _ = b.Delete(note.ID, agentTile); return failed }); err != failed {
		t.Fatal(err)
	}
	if r := replayBoard(t, b, false); said(r) != "created a note" || len(b.Objects()) != 0 {
		t.Fatalf("%+v", r)
	}
	if r := replayBoard(t, b, false); r.At != 0 {
		t.Fatalf("%+v", r)
	}
}

func TestUndoHoldsLittleOfWhatLargeTilesSaidBefore(t *testing.T) {
	b := New("brd", "/r")
	agent, _ := b.CreateWithID(agentTile, model.Terminal, map[string]any{"name": "api"}, frame(0, 0, 400, 300), "", "")
	large := func(s string) string { return strings.Repeat(s, 3<<20) }
	page, _ := b.Create(model.HTML, map[string]any{"html": large("a")}, frame(500, 0, 300, 200), "", "")
	agentWrite(t, b, page.ID, nil, map[string]any{"html": large("b")})
	agentWrite(t, b, page.ID, nil, map[string]any{"html": large("c")})
	// A page that only moves is held once.
	for i := range 3 {
		viewerMove(t, b, viewerA, 1+i, page.ID, frame(500, float64(300+i*300), 300, 200))
	}
	note, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(900, 0, 200, 100), "", agent.ID)
	// Each write of what is typed has the whole text.
	for i := range 8 {
		if err := b.AsViewerEdit(&ViewerEdit{Viewer: viewerA, Step: 9}, func() error {
			_, err := b.Update(note.ID, nil, nil, nil, map[string]any{"markdown": strings.Repeat("a line\n", 1<<17) + strings.Repeat("x", i)}, "", "")
			return err
		}); err != nil {
			t.Fatal(err)
		}
	}
	for _, want := range []string{"changed a note", "api created a note", "moved an HTML tile", "moved an HTML tile", "moved an HTML tile", "api changed an HTML tile"} {
		if got := said(replayBoard(t, b, false)); got != want {
			t.Fatalf("undid %q, want %q", got, want)
		}
	}
	if b.Objects()[page.ID].Props["html"] != large("b") {
		t.Fatal("the last page was not taken back")
	}
	if r := replayBoard(t, b, false); r.At != 0 {
		t.Fatalf("still holds the first page: %q", said(r))
	}
}

// Agents rewrite their own pages and ask questions all day. A person who moved a tile gets that back.
func TestWhatAnAgentWritesOnItsOwnTilesIsNoStep(t *testing.T) {
	b := New("brd", "/r")
	b.CreateWithID(agentTile, model.Terminal, map[string]any{"name": "api"}, frame(0, 0, 400, 300), "", "")
	home, _ := b.Create(model.HTML, map[string]any{"html": "1"}, frame(500, 0, 300, 200), "", agentTile)
	plan, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(500, 900, 300, 200), "", agentTile)
	status, _ := b.Create(model.Group, map[string]any{"title": "Status", "members": []any{home.ID}}, nil, "", agentTile)
	mine, _ := b.Create(model.Note, map[string]any{"markdown": "mine"}, frame(2000, 0, 200, 100), "", "")
	says := func(id, prop string) any { return b.Objects()[id].Props[prop] }
	busy := func(html string, h float64) {
		t.Helper()
		agentWrite(t, b, home.ID, frame(b.Objects()[home.ID].Frame.X, 0, 300, h), map[string]any{"html": html, "title": "Home " + html})
		q, err := b.Create(model.Question, map[string]any{"question": "Ship?"}, frame(500, 1500, 300, 200), "", agentTile)
		if err != nil {
			t.Fatal(err)
		}
		agentWrite(t, b, q.ID, nil, map[string]any{"status": "cancelled"})
		if err := b.Delete(q.ID, agentTile); err != nil {
			t.Fatal(err)
		}
	}
	undo := func(want string, redo bool) {
		t.Helper()
		if got := said(replayBoard(t, b, redo)); got != want {
			t.Fatalf("replayed %q, want %q", got, want)
		}
	}

	viewerMove(t, b, viewerA, 1, mine.ID, frame(2000, 300, 200, 100))
	busy("2", 260)
	undo("moved a note", false)
	busy("3", 320)
	undo("moved a note", true)
	if b.Objects()[mine.ID].Frame.Y != 300 {
		t.Fatal("the redo is gone")
	}

	// The agent's page that a person moves or uses is still the agent's, and goes back as it reads now.
	viewerMove(t, b, viewerA, 2, home.ID, frame(700, 0, 300, 320))
	viewerWrite(t, b, viewerA, 3, func() error {
		_, err := b.Update(home.ID, nil, nil, nil, map[string]any{"zoom": 1.5}, "", "")
		return err
	})
	busy("4", 200)
	undo("changed an HTML tile", false)
	busy("5", 280)
	undo("moved an HTML tile", false)
	if o := b.Objects()[home.ID]; o.Frame != *frame(500, 0, 300, 280) || says(home.ID, "html") != "5" {
		t.Fatalf("undone to %v %v", o.Frame, o.Props)
	}

	// What a person wrote there comes back, once an agent wrote over it.
	viewerWrite(t, b, viewerA, 4, func() error {
		_, err := b.Update(plan.ID, nil, nil, nil, map[string]any{"markdown": "plan, checked"}, "", "")
		return err
	})
	agentWrite(t, b, plan.ID, nil, map[string]any{"markdown": "plan 2"})
	agentWrite(t, b, plan.ID, nil, map[string]any{"markdown": "plan 3"})
	undo("api changed a note", false)
	if says(plan.ID, "markdown") != "plan, checked" {
		t.Fatalf("undone to %v", says(plan.ID, "markdown"))
	}
	undo("changed a note", false)
	agentWrite(t, b, plan.ID, nil, map[string]any{"markdown": "plan 4"})
	undo("changed a note", true)

	// A move is a change to the board, also with a new text, which stays.
	agentWrite(t, b, home.ID, frame(500, 600, 300, 280), map[string]any{"html": "6"})
	undo("api moved an HTML tile", false)
	if o := b.Objects()[home.ID]; o.Frame.Y != 0 || says(home.ID, "html") != "6" {
		t.Fatalf("undone to %v %v", o.Frame, o.Props)
	}
	agentWrite(t, b, status.ID, nil, map[string]any{"title": "Now", "members": []any{home.ID, plan.ID}})
	undo("api changed a group", false)
	if says(status.ID, "title") != "Now" || len(says(status.ID, "members").([]any)) != 1 {
		t.Fatalf("undone to %v", b.Objects()[status.ID].Props)
	}
}
