package board

import (
	"errors"
	"fmt"
	"reflect"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

const (
	viewerA   = "vw_viewerAA"
	viewerB   = "vw_viewerBB"
	agentTile = "obj_agent"
)

func viewerWrite(t *testing.T, b *Board, viewer string, step int, write func() error) {
	t.Helper()
	if err := b.AsViewerEdit(&ViewerEdit{Viewer: viewer, Step: step}, write); err != nil {
		t.Fatal(err)
	}
}

func viewerMove(t *testing.T, b *Board, viewer string, step int, id string, to *model.Frame) {
	t.Helper()
	viewerWrite(t, b, viewer, step, func() error {
		_, err := b.Update(id, nil, to, nil, nil, "", "")
		return err
	})
}

func agentWrite(t *testing.T, b *Board, id string, to *model.Frame, props map[string]any) {
	t.Helper()
	if _, err := b.Update(id, nil, to, nil, props, agentTile, ""); err != nil {
		t.Fatal(err)
	}
}

type replayed struct {
	step                   int
	changed, deleted, kept []string
	pushed                 bool
	retired                bool
}

func replayOf(t *testing.T, b *Board, viewer string, step int, redo bool) replayed {
	t.Helper()
	r, err := b.ReplayViewer(viewer, step, redo)
	if err != nil {
		t.Fatal(err)
	}
	out := replayed{changed: []string{}, deleted: append([]string{}, r.Deleted...), kept: append([]string{}, r.Kept...), pushed: r.Pushed, retired: r.Retired}
	if r.Step != nil {
		out.step = *r.Step
	}
	for _, o := range r.Changed {
		out.changed = append(out.changed, o.ID)
	}
	return out
}

func TestViewerHTMLStateUndoRedo(t *testing.T) {
	for _, tc := range []struct {
		name   string
		before map[string]any
		patch  any
	}{
		{"merge", map[string]any{"draft": "saved", "cards": "keep"}, map[string]any{"draft": "edited", "new": "added"}},
		{"delete", map[string]any{"draft": "saved", "cards": "keep"}, map[string]any{"draft": nil}},
		{"submit", map[string]any{"draft": "saved", "cards": "keep"}, map[string]any{"draft": nil, "submitted": map[string]any{"id": "sub_test"}, "pending": true}},
		{"clear", map[string]any{"draft": "saved"}, nil},
		{"clear empty", map[string]any{}, nil},
		{"missing", nil, map[string]any{"draft": "added"}},
		{"missing to empty", nil, map[string]any{}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			b := New("brd", "/r")
			props := map[string]any{"html": "<p>draft</p>"}
			if tc.before != nil {
				props["state"] = tc.before
			}
			page, _ := b.Create(model.HTML, props, frame(0, 0, 200, 100), "", "")
			before := page.Clone().Props
			viewerWrite(t, b, viewerA, 1, func() error {
				_, err := b.Update(page.ID, nil, nil, nil, map[string]any{"state": tc.patch}, "", "")
				return err
			})
			after := b.Objects()[page.ID].Clone().Props
			replayOf(t, b, viewerA, 1, false)
			if got := b.Objects()[page.ID].Props; !reflect.DeepEqual(got, before) {
				t.Fatalf("undo: %v, want %v", got, before)
			}
			replayOf(t, b, viewerA, 1, true)
			if got := b.Objects()[page.ID].Props; !reflect.DeepEqual(got, after) {
				t.Fatalf("redo: %v, want %v", got, after)
			}
		})
	}
}

func TestViewerHTMLStateUndoKeepsConcurrentStateChanges(t *testing.T) {
	b := New("brd", "/r")
	page, _ := b.Create(model.HTML, map[string]any{"state": map[string]any{"draft": "saved"}}, frame(0, 0, 200, 100), "", "")
	viewerWrite(t, b, viewerA, 1, func() error {
		_, err := b.Update(page.ID, nil, nil, nil, map[string]any{"state": map[string]any{"draft": nil, "submitted": "sub_test"}}, "", "")
		return err
	})
	agentWrite(t, b, page.ID, nil, map[string]any{"state": map[string]any{"later": "host"}})
	before := b.Objects()[page.ID].Clone()
	reply := replayOf(t, b, viewerA, 1, false)
	if !reflect.DeepEqual(reply.kept, []string{page.ID}) || reply.pushed || !reflect.DeepEqual(b.Objects()[page.ID], before) {
		t.Fatalf("concurrent state changed: %+v", reply)
	}
}

func TestViewerUndoRevertsItsMoveAndKeepsAnAgentsLaterEdit(t *testing.T) {
	b := New("brd", "/r")
	n, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(0, 0, 200, 100), "", "")
	viewerMove(t, b, viewerA, 1, n.ID, frame(300, 40, 200, 100))
	agentWrite(t, b, n.ID, nil, map[string]any{"markdown": "plan, revised"})
	want := replayed{step: 1, changed: []string{n.ID}, deleted: []string{}, kept: []string{}, pushed: true}
	if got := replayOf(t, b, viewerA, 1, false); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo %+v, want %+v", got, want)
	}
	if got := b.Objects()[n.ID]; got.Frame != (model.Frame{X: 0, Y: 0, W: 200, H: 100}) || got.Props["markdown"] != "plan, revised" {
		t.Fatalf("after undo: frame %v, markdown %v", got.Frame, got.Props["markdown"])
	}
	if got := replayOf(t, b, viewerA, 1, true); !reflect.DeepEqual(got, want) {
		t.Fatalf("redo %+v, want %+v", got, want)
	}
	if got := b.Objects()[n.ID]; got.Frame != (model.Frame{X: 300, Y: 40, W: 200, H: 100}) || got.Props["markdown"] != "plan, revised" {
		t.Fatalf("after redo: frame %v, markdown %v", got.Frame, got.Props["markdown"])
	}
}

func TestViewerUndoKeepsAFieldChangedSinceAndARetryUndoesNothingMore(t *testing.T) {
	b := New("brd", "/r")
	n, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(0, 0, 200, 100), "", "")
	viewerWrite(t, b, viewerA, 1, func() error {
		_, err := b.Update(n.ID, nil, nil, nil, map[string]any{"markdown": "draft"}, "", "")
		return err
	})
	viewerMove(t, b, viewerA, 2, n.ID, frame(300, 0, 200, 100))
	agentWrite(t, b, n.ID, frame(500, 0, 200, 100), nil)
	rev := b.Objects()[n.ID].Rev
	want := replayed{step: 2, changed: []string{}, deleted: []string{}, kept: []string{n.ID}, pushed: false}
	for _, attempt := range []string{"undo", "retry"} {
		if got := replayOf(t, b, viewerA, 2, false); !reflect.DeepEqual(got, want) {
			t.Fatalf("%s %+v, want %+v", attempt, got, want)
		}
	}
	if got := b.Objects()[n.ID]; got.Rev != rev || got.Frame.X != 500 || got.Props["markdown"] != "draft" {
		t.Fatalf("the note changed: rev %d (was %d), x %v, markdown %v", got.Rev, rev, got.Frame.X, got.Props["markdown"])
	}
}

func TestViewerUndoRevertsOnlyTheFieldsStillAsItsStepLeftThem(t *testing.T) {
	b := New("brd", "/r")
	n, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(0, 0, 200, 100), "", "")
	viewerWrite(t, b, viewerA, 1, func() error {
		_, err := b.Update(n.ID, nil, frame(300, 0, 200, 100), nil, map[string]any{"markdown": "plan v2"}, "", "")
		return err
	})
	agentWrite(t, b, n.ID, nil, map[string]any{"markdown": "agent's plan"})
	undone := replayed{step: 1, changed: []string{n.ID}, deleted: []string{}, kept: []string{n.ID}, pushed: true}
	if got := replayOf(t, b, viewerA, 1, false); !reflect.DeepEqual(got, undone) {
		t.Fatalf("undo %+v, want %+v", got, undone)
	}
	if got := b.Objects()[n.ID]; got.Frame.X != 0 || got.Props["markdown"] != "agent's plan" {
		t.Fatalf("after undo: x %v, markdown %v", got.Frame.X, got.Props["markdown"])
	}
	redone := replayed{step: 1, changed: []string{n.ID}, deleted: []string{}, kept: []string{}, pushed: true}
	if got := replayOf(t, b, viewerA, 1, true); !reflect.DeepEqual(got, redone) {
		t.Fatalf("redo %+v, want %+v", got, redone)
	}
	if got := b.Objects()[n.ID]; got.Frame.X != 300 || got.Props["markdown"] != "agent's plan" {
		t.Fatalf("after redo: x %v, markdown %v", got.Frame.X, got.Props["markdown"])
	}
}

func TestEachViewerUndoesOnlyItsOwnStep(t *testing.T) {
	b := New("brd", "/r")
	first, _ := b.Create(model.Note, map[string]any{"markdown": "a"}, frame(0, 0, 200, 100), "", "")
	second, _ := b.Create(model.Note, map[string]any{"markdown": "b"}, frame(0, 200, 200, 100), "", "")
	viewerMove(t, b, viewerA, 1, first.ID, frame(300, 0, 200, 100))
	viewerMove(t, b, viewerB, 1, second.ID, frame(300, 200, 200, 100))
	if got, want := replayOf(t, b, viewerA, 1, false), (replayed{step: 1, changed: []string{first.ID}, deleted: []string{}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("A's undo %+v, want %+v", got, want)
	}
	if x1, x2 := b.Objects()[first.ID].Frame.X, b.Objects()[second.ID].Frame.X; x1 != 0 || x2 != 300 {
		t.Fatalf("after A's undo: first x %v, second x %v", x1, x2)
	}
	if got, want := replayOf(t, b, viewerB, 1, false), (replayed{step: 1, changed: []string{second.ID}, deleted: []string{}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("B's undo %+v, want %+v", got, want)
	}
	if x := b.Objects()[second.ID].Frame.X; x != 0 {
		t.Fatalf("after B's undo: second x %v", x)
	}
}

func TestViewerUndoOfACreateRemovesItUnlessSomeoneEditedIt(t *testing.T) {
	b := New("brd", "/r")
	var scratch, draft model.Object
	viewerWrite(t, b, viewerA, 1, func() error {
		scratch, _ = b.Create(model.Note, map[string]any{"markdown": "scratch"}, frame(0, 0, 200, 100), "", "")
		return nil
	})
	if got, want := replayOf(t, b, viewerA, 1, false), (replayed{step: 1, changed: []string{}, deleted: []string{scratch.ID}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo %+v, want %+v", got, want)
	}
	if _, ok := b.Objects()[scratch.ID]; ok {
		t.Fatal("the created note is still there")
	}
	viewerWrite(t, b, viewerA, 2, func() error {
		draft, _ = b.Create(model.Note, map[string]any{"markdown": "draft"}, frame(0, 0, 200, 100), "", "")
		return nil
	})
	agentWrite(t, b, draft.ID, nil, map[string]any{"markdown": "agent's draft"})
	if got, want := replayOf(t, b, viewerA, 2, false), (replayed{step: 2, changed: []string{}, deleted: []string{}, kept: []string{draft.ID}, pushed: false}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo of the edited create %+v, want %+v", got, want)
	}
	if got := b.Objects()[draft.ID]; got.Props["markdown"] != "agent's draft" {
		t.Fatalf("the edited note: %v", got.Props)
	}
}

func TestViewerUndoOfADeleteRecreatesItWhereNothingTookItsPlace(t *testing.T) {
	b := New("brd", "/r")
	a, _ := b.Create(model.Shape, map[string]any{"kind": "rect"}, frame(0, 0, 160, 100), "", "")
	c, _ := b.Create(model.Shape, map[string]any{"kind": "rect"}, frame(400, 0, 160, 100), "", "")
	arrow, _ := b.Create(model.Arrow, map[string]any{"from": map[string]any{"object": a.ID}, "to": map[string]any{"object": c.ID}}, frame(0, 0, 0, 0), "", "")
	agentWrite(t, b, c.ID, nil, map[string]any{"text": "target"})
	if _, err := b.Stage(map[string]any{"kind": "object", "object": c.ID}); err != nil {
		t.Fatal(err)
	}
	viewerWrite(t, b, viewerA, 1, func() error { return b.Delete(c.ID, "") })
	if to := b.Objects()[arrow.ID].Props["to"].(map[string]any); to["object"] != nil || len(b.Tray()) != 0 {
		t.Fatalf("the delete left the arrow bound (%v) or the mention staged (%v)", to, b.Tray())
	}
	if got, want := replayOf(t, b, viewerA, 1, false), (replayed{step: 1, changed: []string{c.ID, arrow.ID}, deleted: []string{}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo %+v, want %+v", got, want)
	}
	back := b.Objects()[c.ID]
	if back.Z != 2 || back.Rev != 3 || back.Props["text"] != "target" {
		t.Fatalf("recreated z %v rev %d props %v, want z 2, rev 3, text target", back.Z, back.Rev, back.Props)
	}
	if to := b.Objects()[arrow.ID].Props["to"]; !reflect.DeepEqual(to, map[string]any{"object": c.ID}) {
		t.Fatalf("arrow end %v, want bound to %s again", to, c.ID)
	}
	if tray := b.Tray(); len(tray) != 1 || tray[0].Target["object"] != c.ID {
		t.Fatalf("tray %v, want the mention of %s back", tray, c.ID)
	}

	keyed := New("brd", "/r")
	release, _ := keyed.Create(model.Note, map[string]any{"markdown": "release", "key": "REL-1"}, frame(0, 0, 200, 100), "", "")
	viewerWrite(t, keyed, viewerA, 1, func() error { return keyed.Delete(release.ID, "") })
	taker, _ := keyed.Create(model.Note, map[string]any{"markdown": "another", "key": "REL-1"}, frame(300, 0, 200, 100), "", agentTile)
	if got, want := replayOf(t, keyed, viewerA, 1, false), (replayed{step: 1, changed: []string{}, deleted: []string{}, kept: []string{release.ID}, pushed: false}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo with the key taken %+v, want %+v", got, want)
	}
	if _, back := keyed.Objects()[release.ID]; back {
		t.Fatal("recreated while another object holds its key")
	}
	if holder, _, _ := keyed.Holder("REL-1"); holder.ID != taker.ID {
		t.Fatalf("REL-1 held by %s, want %s", holder.ID, taker.ID)
	}

	orphaned := New("brd", "/r")
	parent, _ := orphaned.Create(model.Shape, map[string]any{"kind": "rect"}, frame(0, 0, 400, 300), "", "")
	child, _ := orphaned.Create(model.Note, map[string]any{"markdown": "inside"}, frame(20, 20, 200, 100), parent.ID, "")
	viewerWrite(t, orphaned, viewerA, 1, func() error { return orphaned.Delete(child.ID, "") })
	if err := orphaned.Delete(parent.ID, agentTile); err != nil {
		t.Fatal(err)
	}
	if got, want := replayOf(t, orphaned, viewerA, 1, false), (replayed{step: 1, changed: []string{child.ID}, deleted: []string{}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo with the parent gone %+v, want %+v", got, want)
	}
	if got := orphaned.Objects()[child.ID]; got.Parent != "" || got.Props["markdown"] != "inside" {
		t.Fatalf("recreated with parent %q, props %v", got.Parent, got.Props)
	}
}

func TestViewerUndoOfATerminalDeleteReportsItCreated(t *testing.T) {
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
	term, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 1000, 620), "", "")
	viewerWrite(t, b, viewerA, 1, func() error { return b.Delete(term.ID, "") })
	if got, want := replayOf(t, b, viewerA, 1, false), (replayed{step: 1, changed: []string{term.ID}, deleted: []string{}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo %+v, want %+v", got, want)
	}
	want := [][2][]string{{{term.ID}, {}}, {{}, {term.ID}}, {{term.ID}, {}}}
	if !reflect.DeepEqual(reports, want) {
		t.Fatalf("reports %v, want %v", reports, want)
	}
}

func TestARetriedViewerUndoAnswersWhatTheFirstDid(t *testing.T) {
	b := New("brd", "/r")
	n, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(0, 0, 200, 100), "", "")
	viewerMove(t, b, viewerA, 1, n.ID, frame(300, 0, 200, 100))
	want := replayed{step: 1, changed: []string{n.ID}, deleted: []string{}, kept: []string{}, pushed: true}
	if got := replayOf(t, b, viewerA, 1, false); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo %+v, want %+v", got, want)
	}
	agentWrite(t, b, n.ID, nil, map[string]any{"markdown": "plan, revised"})
	rev := b.Objects()[n.ID].Rev
	retry, err := b.ReplayViewer(viewerA, 1, false)
	if err != nil {
		t.Fatal(err)
	}
	if retry.Step == nil || *retry.Step != 1 || len(retry.Changed) != 1 || retry.Changed[0].Props["markdown"] != "plan, revised" || retry.Changed[0].Frame.X != 0 || !retry.Pushed {
		t.Fatalf("retry %+v", retry)
	}
	if got := b.Objects()[n.ID].Rev; got != rev {
		t.Fatalf("the retry wrote: rev %d, was %d", got, rev)
	}
	if got := replayOf(t, b, viewerA, 1, true); !reflect.DeepEqual(got, want) {
		t.Fatalf("redo %+v, want %+v", got, want)
	}
	if x := b.Objects()[n.ID].Frame.X; x != 300 {
		t.Fatalf("after redo x %v", x)
	}
	if got := replayOf(t, b, viewerA, 1, false); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo after redo %+v, want %+v", got, want)
	}
	if x := b.Objects()[n.ID].Frame.X; x != 0 {
		t.Fatalf("undo after redo left x %v", x)
	}
}

func TestViewerUndoOfAStepThatNeverLandedUndoesTheLatestBelowIt(t *testing.T) {
	b := New("brd", "/r")
	n, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(0, 0, 200, 100), "", "")
	viewerMove(t, b, viewerA, 1, n.ID, frame(300, 0, 200, 100))
	stale := 1
	err := b.AsViewerEdit(&ViewerEdit{Viewer: viewerA, Step: 2}, func() error {
		_, err := b.Update(n.ID, &stale, frame(600, 0, 200, 100), nil, nil, "", "")
		return err
	})
	if err == nil {
		t.Fatal("a write at a stale rev applied")
	}
	want := replayed{step: 1, changed: []string{n.ID}, deleted: []string{}, kept: []string{}, pushed: true}
	if got := replayOf(t, b, viewerA, 2, false); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo %+v, want %+v", got, want)
	}
	if x := b.Objects()[n.ID].Frame.X; x != 0 {
		t.Fatalf("after undo x %v", x)
	}
	rev := b.Objects()[n.ID].Rev
	if got := replayOf(t, b, viewerA, 2, false); !reflect.DeepEqual(got, want) {
		t.Fatalf("retry %+v, want %+v", got, want)
	}
	if got := b.Objects()[n.ID].Rev; got != rev {
		t.Fatalf("the retry wrote: rev %d, was %d", got, rev)
	}
}

func TestALateWriteJoinsItsOwnStep(t *testing.T) {
	b := New("brd", "/r")
	first, _ := b.Create(model.Note, map[string]any{"markdown": "one"}, frame(0, 0, 200, 100), "", "")
	second, _ := b.Create(model.Note, map[string]any{"markdown": "two"}, frame(0, 200, 200, 100), "", "")
	viewerWrite(t, b, viewerA, 1, func() error {
		_, err := b.Update(first.ID, nil, nil, nil, map[string]any{"markdown": "one, edited"}, "", "")
		return err
	})
	viewerMove(t, b, viewerA, 2, second.ID, frame(300, 200, 200, 100))
	viewerMove(t, b, viewerA, 1, first.ID, frame(300, 0, 200, 100))
	if got, want := replayOf(t, b, viewerA, 2, false), (replayed{step: 2, changed: []string{second.ID}, deleted: []string{}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo of 2 %+v, want %+v", got, want)
	}
	if one, two := b.Objects()[first.ID], b.Objects()[second.ID]; two.Frame.X != 0 || one.Frame.X != 300 || one.Props["markdown"] != "one, edited" {
		t.Fatalf("after undo of 2: second x %v, first x %v markdown %v", two.Frame.X, one.Frame.X, one.Props["markdown"])
	}
	if got, want := replayOf(t, b, viewerA, 1, false), (replayed{step: 1, changed: []string{first.ID}, deleted: []string{}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo of 1 %+v, want %+v", got, want)
	}
	if one := b.Objects()[first.ID]; one.Frame.X != 0 || one.Props["markdown"] != "one" {
		t.Fatalf("after undo of 1: x %v, markdown %v", one.Frame.X, one.Props["markdown"])
	}
}

func TestANewViewerStepClearsRedo(t *testing.T) {
	b := New("brd", "/r")
	n, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(0, 0, 200, 100), "", "")
	viewerMove(t, b, viewerA, 1, n.ID, frame(300, 0, 200, 100))
	replayOf(t, b, viewerA, 1, false)
	viewerMove(t, b, viewerA, 2, n.ID, frame(0, 300, 200, 100))
	if got, want := replayOf(t, b, viewerA, 1, true), (replayed{changed: []string{}, deleted: []string{}, kept: []string{}}); !reflect.DeepEqual(got, want) {
		t.Fatalf("redo %+v, want %+v", got, want)
	}
	if got := b.Objects()[n.ID].Frame; got != (model.Frame{X: 0, Y: 300, W: 200, H: 100}) {
		t.Fatalf("frame %v", got)
	}
}

func TestTheSeventeenthViewerEvictsTheLeastRecentlyUsed(t *testing.T) {
	b := New("brd", "/r")
	n, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(0, 0, 200, 100), "", "")
	viewer := func(i int) string { return fmt.Sprintf("vw_viewer%02d", i) }
	for i := range 16 {
		viewerMove(t, b, viewer(i), 1, n.ID, frame(float64(10*(i+1)), 0, 200, 100))
	}
	viewerMove(t, b, viewer(0), 2, n.ID, frame(0, 300, 200, 100))
	viewerMove(t, b, viewer(16), 1, n.ID, frame(0, 600, 200, 100))
	for _, c := range []struct {
		viewer, step, want int
	}{{1, 1, 0}, {2, 1, 1}, {0, 2, 2}, {16, 1, 1}} {
		if got := replayOf(t, b, viewer(c.viewer), c.step, false).step; got != c.want {
			t.Errorf("%s undo of %d replayed step %d, want %d", viewer(c.viewer), c.step, got, c.want)
		}
	}
}

func TestAViewerUndoBelowTheRetainedStepsIsAConflict(t *testing.T) {
	b := New("brd", "/r")
	n, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(0, 0, 200, 100), "", "")
	for step := 1; step <= 201; step++ {
		viewerMove(t, b, viewerA, step, n.ID, frame(float64(step), 0, 200, 100))
	}
	_, err := b.ReplayViewer(viewerA, 1, false)
	var be *Error
	if !errors.As(err, &be) || be.Code != "conflict" || be.Message != "step 1 is older than the 200 steps this board keeps for viewer vw_viewerAA" {
		t.Fatalf("undo of 1: %v", err)
	}
	if got := replayOf(t, b, viewerA, 2, false).step; got != 2 {
		t.Fatalf("undo of 2 replayed step %d", got)
	}
}

func TestReceiptRetirementPreservesTwoHundredLiveStepsAfterUndoThenEditCycles(t *testing.T) {
	b := New("brd", "/r")
	n, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(0, 0, 200, 100), "", "")
	for step := 1; step <= 200; step++ {
		viewerMove(t, b, viewerA, step, n.ID, frame(float64(step), 0, 200, 100))
	}
	for step := 201; step <= 401; step++ {
		replayOf(t, b, viewerA, step-1, false)
		viewerMove(t, b, viewerA, step, n.ID, frame(float64(step), 0, 200, 100))
	}
	revision := b.Objects()[n.ID].Rev
	retained := replayed{step: 201, changed: []string{n.ID}, deleted: []string{}, kept: []string{}}
	if got := replayOf(t, b, viewerA, 201, false); !reflect.DeepEqual(got, retained) {
		t.Fatalf("retained receipt %+v, want %+v", got, retained)
	}
	retired := replayed{step: 200, changed: []string{}, deleted: []string{}, kept: []string{}, retired: true}
	if got := replayOf(t, b, viewerA, 200, false); !reflect.DeepEqual(got, retired) {
		t.Fatalf("retired receipt %+v, want %+v", got, retired)
	}
	if got := b.Objects()[n.ID]; got.Rev != revision || got.Frame.X != 401 {
		t.Fatalf("receipt retry changed the note: rev %d, x %v", got.Rev, got.Frame.X)
	}
	if got := replayOf(t, b, viewerA, 401, false); got.step != 401 || !got.pushed || got.retired {
		t.Fatalf("newest undo %+v", got)
	}
	if x := b.Objects()[n.ID].Frame.X; x != 199 {
		t.Fatalf("newest undo left x %v, want 199", x)
	}
	for step := 199; step >= 1; step-- {
		want := replayed{step: step, changed: []string{n.ID}, deleted: []string{}, kept: []string{}, pushed: true}
		if got := replayOf(t, b, viewerA, step, false); !reflect.DeepEqual(got, want) {
			t.Fatalf("undo %d: %+v, want %+v", step, got, want)
		}
		if x := b.Objects()[n.ID].Frame.X; x != float64(step-1) {
			t.Fatalf("undo %d left x %v, want %d", step, x, step-1)
		}
	}
	if got := replayOf(t, b, viewerA, 1, true); got.step != 1 || !got.pushed || got.retired {
		t.Fatalf("live redo below the receipt floor %+v", got)
	}
	if x := b.Objects()[n.ID].Frame.X; x != 1 {
		t.Fatalf("redo left x %v, want 1", x)
	}
}

func TestARetiredReceiptAliasCannotReplayAnotherLiveStepAfterRedo(t *testing.T) {
	b := New("brd", "/r")
	first, _ := b.Create(model.Note, map[string]any{"markdown": "first"}, frame(0, 0, 200, 100), "", "")
	second, _ := b.Create(model.Note, map[string]any{"markdown": "second"}, frame(400, 0, 200, 100), "", "")
	viewerMove(t, b, viewerA, 1, first.ID, frame(100, 0, 200, 100))
	viewerMove(t, b, viewerA, 2, second.ID, frame(500, 0, 200, 100))
	if got := replayOf(t, b, viewerA, 3, false); got.step != 2 {
		t.Fatalf("aliased undo %+v, want step 2", got)
	}
	replayOf(t, b, viewerA, 2, true)
	revision := b.Objects()[second.ID].Rev
	want := replayed{step: 3, changed: []string{}, deleted: []string{}, kept: []string{}, retired: true}
	if got := replayOf(t, b, viewerA, 3, false); !reflect.DeepEqual(got, want) {
		t.Fatalf("retired alias %+v, want %+v", got, want)
	}
	if one, two := b.Objects()[first.ID], b.Objects()[second.ID]; one.Frame.X != 100 || two.Frame.X != 500 || two.Rev != revision {
		t.Fatalf("retired alias changed the notes: first x %v, second x %v rev %d", one.Frame.X, two.Frame.X, two.Rev)
	}
	viewerMove(t, b, viewerA, 3, second.ID, frame(600, 0, 200, 100))
	if got := replayOf(t, b, viewerA, 3, false); got.step != 3 || !got.pushed || got.retired {
		t.Fatalf("late exact undo %+v", got)
	}
	if x := b.Objects()[second.ID].Frame.X; x != 500 {
		t.Fatalf("late exact undo left x %v, want 500", x)
	}
	if got := replayOf(t, b, viewerA, 3, true); got.step != 3 || !got.pushed || got.retired {
		t.Fatalf("live redo below the receipt floor %+v", got)
	}
	if x := b.Objects()[second.ID].Frame.X; x != 600 {
		t.Fatalf("redo left x %v, want 600", x)
	}
	viewerMove(t, b, viewerA, 1, first.ID, frame(150, 0, 200, 100))
	if got := replayOf(t, b, viewerA, 1, false); got.step != 1 || !got.pushed || got.retired {
		t.Fatalf("older joined undo %+v", got)
	}
	if one, two := b.Objects()[first.ID].Frame.X, b.Objects()[second.ID].Frame.X; one != 0 || two != 600 {
		t.Fatalf("older joined undo left first x %v, second x %v", one, two)
	}
	replayOf(t, b, viewerA, 1, true)
	if x := b.Objects()[first.ID].Frame.X; x != 150 {
		t.Fatalf("joined redo left x %v, want 150", x)
	}
}

func TestEvictingAStepRetiresItsReceiptAliasButItsOwnIDStillConflicts(t *testing.T) {
	b := New("brd", "/r")
	n, _ := b.Create(model.Note, map[string]any{"markdown": "plan"}, frame(0, 0, 200, 100), "", "")
	viewerMove(t, b, viewerA, 1, n.ID, frame(1, 0, 200, 100))
	if got := replayOf(t, b, viewerA, 1000, false); got.step != 1 {
		t.Fatalf("aliased undo %+v, want step 1", got)
	}
	for step := 2; step <= 202; step++ {
		viewerMove(t, b, viewerA, step, n.ID, frame(float64(step), 0, 200, 100))
	}
	revision := b.Objects()[n.ID].Rev
	want := replayed{step: 1000, changed: []string{}, deleted: []string{}, kept: []string{}, retired: true}
	if got := replayOf(t, b, viewerA, 1000, false); !reflect.DeepEqual(got, want) {
		t.Fatalf("retired alias %+v, want %+v", got, want)
	}
	_, err := b.ReplayViewer(viewerA, 1, false)
	var be *Error
	if !errors.As(err, &be) || be.Code != "conflict" {
		t.Fatalf("evicted step undo: %v", err)
	}
	if got := b.Objects()[n.ID]; got.Rev != revision || got.Frame.X != 202 {
		t.Fatalf("retired alias changed the note: rev %d, x %v", got.Rev, got.Frame.X)
	}
	if got := replayOf(t, b, viewerA, 202, false); got.step != 202 || !got.pushed || got.retired {
		t.Fatalf("latest live undo %+v", got)
	}
	if x := b.Objects()[n.ID].Frame.X; x != 201 {
		t.Fatalf("latest live undo left x %v, want 201", x)
	}
}

// An agent saved the text a viewer's draft holds, so the desktop sends no save and counts no step:
// an undo naming a step the host never filed replays the viewer's edit before it. Sent anyway, the
// update changes nothing and files nothing: the viewer's redo stays, and its undo and redo are
// still of its own edit before, leaving the agent's text.
func TestAViewerSaveOfTextTheHostHoldsIsNoStep(t *testing.T) {
	b := New("brd", "/r")
	n, _ := b.Create(model.Note, map[string]any{"title": "Plan", "markdown": "plan"}, frame(0, 0, 200, 100), "", "")
	aside, _ := b.Create(model.Note, map[string]any{"markdown": "aside"}, frame(0, 200, 200, 100), "", "")
	viewerMove(t, b, viewerA, 1, aside.ID, frame(300, 200, 200, 100))
	replayOf(t, b, viewerA, 1, false)
	agentWrite(t, b, n.ID, nil, map[string]any{"markdown": "plan v2"})
	viewerWrite(t, b, viewerA, 2, func() error {
		_, err := b.Update(n.ID, nil, nil, nil, map[string]any{"markdown": "plan v2"}, "", "")
		return err
	})
	moved := replayed{step: 1, changed: []string{aside.ID}, deleted: []string{}, kept: []string{}, pushed: true}
	for _, tc := range []struct {
		redo bool
		x    float64
	}{{true, 300}, {false, 0}} {
		if got := replayOf(t, b, viewerA, 1, tc.redo); !reflect.DeepEqual(got, moved) {
			t.Fatalf("redo %v after the save that changed nothing: %+v, want %+v", tc.redo, got, moved)
		}
		if x := b.Objects()[aside.ID].Frame.X; x != tc.x {
			t.Fatalf("redo %v left the other note at x %v, want %v", tc.redo, x, tc.x)
		}
	}
	if got := b.Objects()[n.ID].Props; got["markdown"] != "plan v2" || got["title"] != "Plan" {
		t.Fatalf("the saved note holds %v", got)
	}
}

// A viewer deleted a group, which left its members, and an agent then moved one: undo brings the
// group back around its members where they are now, not where they were, and the group around it
// refits to it; redo takes it again.
func TestViewerUndoFitsARestoredGroupToItsMembersAsTheyAreNow(t *testing.T) {
	b := New("brd", "/r")
	a, _ := b.Create(model.Note, map[string]any{"markdown": "a"}, frame(0, 0, 200, 100), "", "")
	c, _ := b.Create(model.Note, map[string]any{"markdown": "c"}, frame(300, 0, 200, 100), "", "")
	group, _ := b.Create(model.Group, map[string]any{"members": []any{a.ID, c.ID}}, nil, "", "")
	outer, _ := b.Create(model.Group, map[string]any{"members": []any{group.ID}}, nil, "", "")
	viewerWrite(t, b, viewerA, 1, func() error { return b.Delete(group.ID, "") })
	agentWrite(t, b, a.ID, frame(900, 0, 200, 100), nil)
	if got, want := replayOf(t, b, viewerA, 1, false), (replayed{step: 1, changed: []string{group.ID, outer.ID}, deleted: []string{}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo %+v, want %+v", got, want)
	}
	objects := b.Objects()
	restored := objects[group.ID]
	if fitted, _ := b.fittedFrame(restored); restored.Frame != fitted || restored.Frame == group.Frame {
		t.Fatalf("restored the group at %v, want %v around its members now (it was at %v)", restored.Frame, fitted, group.Frame)
	}
	if fitted, _ := b.fittedFrame(objects[outer.ID]); objects[outer.ID].Frame != fitted {
		t.Fatalf("the outer group stayed at %v, want %v around the restored group", objects[outer.ID].Frame, fitted)
	}
	if got, want := replayOf(t, b, viewerA, 1, true), (replayed{step: 1, changed: []string{}, deleted: []string{group.ID}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("redo %+v, want %+v", got, want)
	}
}

// A viewer deleted an empty group and undid that, and an agent then moved the group: with no
// members to fit, its frame is its own, so redo keeps the group where the agent put it.
func TestViewerRedoKeepsARestoredEmptyGroupMovedSince(t *testing.T) {
	b := New("brd", "/r")
	group, _ := b.Create(model.Group, map[string]any{"members": []any{}}, frame(200, 300, 160, 100), "", "")
	viewerWrite(t, b, viewerA, 1, func() error { return b.Delete(group.ID, "") })
	if got, want := replayOf(t, b, viewerA, 1, false), (replayed{step: 1, changed: []string{group.ID}, deleted: []string{}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo %+v, want %+v", got, want)
	}
	agentWrite(t, b, group.ID, frame(500, 300, 160, 100), nil)
	if got, want := replayOf(t, b, viewerA, 1, true), (replayed{step: 1, changed: []string{}, deleted: []string{}, kept: []string{group.ID}, pushed: false}); !reflect.DeepEqual(got, want) {
		t.Fatalf("redo %+v, want %+v", got, want)
	}
	if got, ok := b.Objects()[group.ID]; !ok || got.Frame != (model.Frame{X: 500, Y: 300, W: 160, H: 100}) {
		t.Fatalf("redo left the group at %v (there: %v)", got.Frame, ok)
	}
}

// A viewer deleted a keyed note an arrow pointed at, and an agent then gave another note its key:
// undo can't bring the note back, so the arrow's end stays free where the delete left it, not
// bound to a note that isn't there. An arrow the viewer deleted, whose end an agent deleted since,
// stays gone.
func TestViewerUndoBindsNoArrowEndToAnObjectThatCannotComeBack(t *testing.T) {
	b := New("brd", "/r")
	source, _ := b.Create(model.Shape, map[string]any{"kind": "rect"}, frame(0, 0, 160, 100), "", "")
	release, _ := b.Create(model.Note, map[string]any{"markdown": "release", "key": "REL-1"}, frame(400, 0, 200, 100), "", "")
	arrow, _ := b.Create(model.Arrow, map[string]any{"from": map[string]any{"object": source.ID}, "to": map[string]any{"object": release.ID}}, frame(0, 0, 0, 0), "", "")
	viewerWrite(t, b, viewerA, 1, func() error { return b.Delete(release.ID, "") })
	freed := b.Objects()[arrow.ID].Props["to"]
	if _, free := freed.(map[string]any)["point"]; !free {
		t.Fatalf("the delete left the arrow's end %v", freed)
	}
	b.Create(model.Note, map[string]any{"markdown": "another", "key": "REL-1"}, frame(400, 300, 200, 100), "", agentTile)
	if got, want := replayOf(t, b, viewerA, 1, false), (replayed{step: 1, changed: []string{}, deleted: []string{}, kept: []string{release.ID, arrow.ID}, pushed: false}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo %+v, want %+v", got, want)
	}
	if _, back := b.Objects()[release.ID]; back {
		t.Fatal("recreated while another note holds its key")
	}
	if props := b.Objects()[arrow.ID].Props; !reflect.DeepEqual(props["to"], freed) || !reflect.DeepEqual(props["from"], map[string]any{"object": source.ID}) {
		t.Fatalf("arrow ends from %v to %v, want from %s to the free end %v", props["from"], props["to"], source.ID, freed)
	}

	gone := New("brd", "/r")
	start, _ := gone.Create(model.Shape, map[string]any{"kind": "rect"}, frame(0, 0, 160, 100), "", "")
	end, _ := gone.Create(model.Shape, map[string]any{"kind": "rect"}, frame(400, 0, 160, 100), "", "")
	link, _ := gone.Create(model.Arrow, map[string]any{"from": map[string]any{"object": start.ID}, "to": map[string]any{"object": end.ID}}, frame(0, 0, 0, 0), "", "")
	viewerWrite(t, gone, viewerA, 1, func() error { return gone.Delete(link.ID, "") })
	if err := gone.Delete(end.ID, agentTile); err != nil {
		t.Fatal(err)
	}
	if got, want := replayOf(t, gone, viewerA, 1, false), (replayed{step: 1, changed: []string{}, deleted: []string{}, kept: []string{link.ID}, pushed: false}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo with the arrow's end gone %+v, want %+v", got, want)
	}
	if _, back := gone.Objects()[link.ID]; back {
		t.Fatal("recreated the arrow bound to an object that is gone")
	}
}

// A viewer closed a terminal's follow tile: undo brings it back and the terminal follows again,
// unless the terminal has gone since or follows another tile now. Then the old tile stays closed,
// kept, so no terminal ends up with two follow tiles and no follow tile without its terminal.
func TestViewerUndoBringsBackAFollowTileOnlyToItsTerminalWithNoOther(t *testing.T) {
	closed := func() (*Board, model.Object, model.Object) {
		b := New("brd", "/r")
		term, _ := b.Create(model.Terminal, map[string]any{"follow": true}, frame(0, 0, 600, 400), "", "")
		follow, _ := b.Create(model.Code, map[string]any{"path": "a.go", "followOf": term.ID}, frame(0, 600, 600, 400), "", "")
		viewerWrite(t, b, viewerA, 1, func() error { return b.Delete(follow.ID, "") })
		if got := b.Objects()[term.ID].Props["follow"]; got != false {
			t.Fatalf("closing the follow tile left the terminal's follow %v", got)
		}
		return b, term, follow
	}
	followers := func(b *Board, term string) []string {
		ids := []string{}
		for _, o := range b.FollowTiles(term) {
			ids = append(ids, o.ID)
		}
		return ids
	}

	b, term, follow := closed()
	if got, want := replayOf(t, b, viewerA, 1, false), (replayed{step: 1, changed: []string{follow.ID, term.ID}, deleted: []string{}, kept: []string{}, pushed: true}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo %+v, want %+v", got, want)
	}
	if got := followers(b, term.ID); !reflect.DeepEqual(got, []string{follow.ID}) || b.Objects()[term.ID].Props["follow"] != true {
		t.Fatalf("undo left follow tiles %v and follow %v", got, b.Objects()[term.ID].Props["follow"])
	}

	replaced, term, follow := closed()
	agentWrite(t, replaced, term.ID, nil, map[string]any{"follow": true})
	replacement, _ := replaced.Create(model.Code, map[string]any{"path": "b.go", "followOf": term.ID}, frame(700, 600, 600, 400), "", term.ID)
	if got, want := replayOf(t, replaced, viewerA, 1, false), (replayed{step: 1, changed: []string{}, deleted: []string{}, kept: []string{term.ID, follow.ID}, pushed: false}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo with another follow tile %+v, want %+v", got, want)
	}
	if got := followers(replaced, term.ID); !reflect.DeepEqual(got, []string{replacement.ID}) {
		t.Fatalf("follow tiles %v, want only %s", got, replacement.ID)
	}

	ended, term, follow := closed()
	if err := ended.Delete(term.ID, agentTile); err != nil {
		t.Fatal(err)
	}
	if got, want := replayOf(t, ended, viewerA, 1, false), (replayed{step: 1, changed: []string{}, deleted: []string{}, kept: []string{term.ID, follow.ID}, pushed: false}); !reflect.DeepEqual(got, want) {
		t.Fatalf("undo with the terminal gone %+v, want %+v", got, want)
	}
	if _, back := ended.Objects()[follow.ID]; back {
		t.Fatal("recreated a follow tile whose terminal is gone")
	}
}
