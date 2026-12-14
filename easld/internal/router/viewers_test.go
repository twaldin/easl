package router

import (
	"reflect"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

const testViewer = "vw_window01"

func TestObjectUpdateZRestacks(t *testing.T) {
	f := newFixture(t)
	low := idOf(f.result("object.create", note(0, map[string]any{"markdown": "low"})))
	high := idOf(f.result("object.create", note(300, map[string]any{"markdown": "high"})))
	updated := f.result("object.update", map[string]any{"id": low, "z": 5.0})
	if z := updated["object"].(map[string]any)["z"]; z != 5.0 {
		t.Fatalf("result z %v, want 5", z)
	}
	if lowZ, highZ := f.board.Objects()[low].Z, f.board.Objects()[high].Z; lowZ != 5 || highZ != 2 {
		t.Fatalf("z low %v high %v, want 5 over 2", lowZ, highZ)
	}
	if code, message := errorOf(f.call("object.update", map[string]any{"id": low, "z": "top"})); code != "invalid_params" || message != "z must be a finite number" {
		t.Fatalf("%s: %s", code, message)
	}
}

func TestViewerWithoutStepIsInvalid(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "plan"})))
	code, message := errorOf(f.call("object.update", map[string]any{"id": id, "frame": map[string]any{"x": 300.0}, "viewer": testViewer}))
	if code != "invalid_params" || message != "viewer and step come together: a remote window's edit names both" {
		t.Fatalf("%s: %s", code, message)
	}
	if x := f.board.Objects()[id].Frame.X; x != 0 {
		t.Fatalf("the refused update moved the note to x %v", x)
	}
}

func TestViewerInsideABatchOpIsInvalidAndNothingChanges(t *testing.T) {
	f := newFixture(t)
	code, message := errorOf(f.call("object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.create", "params": note(0, map[string]any{"markdown": "plan"})},
		map[string]any{"method": "object.update", "params": map[string]any{"id": "$0", "z": 9.0, "viewer": testViewer, "step": 1.0}},
	}}))
	if code != "invalid_params" || message != "op 1 (object.update): viewer and step mark a remote window's own edit; they aren't allowed inside object.batch" {
		t.Fatalf("%s: %s", code, message)
	}
	if n := len(f.board.Objects()); n != 0 {
		t.Fatalf("the refused batch left %d objects", n)
	}
}

func TestBoardUndoAndRedoReplayAViewersOwnSteps(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "plan"})))
	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"markdown": "plan v2"}})
	nothing := map[string]any{"changed": []any{}, "deleted": []any{}, "kept": []any{}, "pushed": false}
	if got := f.result("board.undo", map[string]any{"viewer": testViewer, "step": 1.0}); !reflect.DeepEqual(got, nothing) {
		t.Fatalf("undo with no viewer step recorded: %v", got)
	}

	f.result("object.update", map[string]any{"id": id, "frame": map[string]any{"x": 300.0, "y": 40.0}, "viewer": testViewer, "step": 1.0})
	frameAfter := func(method string, want map[string]any) {
		t.Helper()
		got := f.result(method, map[string]any{"viewer": testViewer, "step": 1.0})
		changed, _ := got["changed"].([]any)
		if got["step"] != 1.0 || got["pushed"] != true || len(changed) != 1 || !reflect.DeepEqual(got["deleted"], []any{}) || !reflect.DeepEqual(got["kept"], []any{}) {
			t.Fatalf("%s: %v", method, got)
		}
		object := changed[0].(map[string]any)
		if object["id"] != id || !reflect.DeepEqual(object["frame"], want) || object["props"].(map[string]any)["markdown"] != "plan v2" {
			t.Fatalf("%s changed %v", method, object)
		}
	}
	frameAfter("board.undo", map[string]any{"x": 0.0, "y": 0.0, "w": 200.0, "h": 100.0})
	frameAfter("board.redo", map[string]any{"x": 300.0, "y": 40.0, "w": 200.0, "h": 100.0})
	if got := f.board.Objects()[id].Frame; got != (model.Frame{X: 300, Y: 40, W: 200, H: 100}) {
		t.Fatalf("after redo %v", got)
	}

	f.result("object.delete", map[string]any{"id": id, "viewer": testViewer, "step": 2.0})
	restored := f.result("board.undo", map[string]any{"viewer": testViewer, "step": 2.0})
	if changed, _ := restored["changed"].([]any); restored["step"] != 2.0 || len(changed) != 1 || changed[0].(map[string]any)["id"] != id {
		t.Fatalf("undo of the delete: %v", restored)
	}
	if _, back := f.board.Objects()[id]; !back {
		t.Fatal("the deleted note isn't back")
	}

	created := idOf(f.result("object.create", map[string]any{"type": "note", "props": map[string]any{"markdown": "scratch"}, "frame": map[string]any{"x": 600.0, "y": 0.0, "w": 200.0, "h": 100.0}, "viewer": testViewer, "step": 3.0}))
	removed := f.result("board.undo", map[string]any{"viewer": testViewer, "step": 3.0})
	if removed["step"] != 3.0 || !reflect.DeepEqual(removed["deleted"], []any{created}) || !reflect.DeepEqual(removed["changed"], []any{}) {
		t.Fatalf("undo of the create: %v", removed)
	}
	if _, left := f.board.Objects()[created]; left {
		t.Fatal("the created note is still there")
	}
}

func TestARetiredViewerReplayNamesOnlyTheRequestedStepAndLeavesLiveEditsAlone(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "plan"})))
	f.result("object.update", map[string]any{"id": id, "frame": map[string]any{"x": 300.0}, "viewer": testViewer, "step": 1.0})
	undone := f.result("board.undo", map[string]any{"viewer": testViewer, "step": 2.0})
	if undone["step"] != 1.0 || undone["pushed"] != true || undone["retired"] != nil {
		t.Fatalf("aliased undo %v", undone)
	}
	f.result("board.redo", map[string]any{"viewer": testViewer, "step": 1.0})
	revision := f.board.Objects()[id].Rev
	want := map[string]any{"step": 2.0, "changed": []any{}, "deleted": []any{}, "kept": []any{}, "pushed": false, "retired": true}
	if got := f.result("board.undo", map[string]any{"viewer": testViewer, "step": 2.0}); !reflect.DeepEqual(got, want) {
		t.Fatalf("retired replay %v, want %v", got, want)
	}
	if got := f.board.Objects()[id]; got.Rev != revision || got.Frame.X != 300 {
		t.Fatalf("retired replay changed the note: rev %d, x %v", got.Rev, got.Frame.X)
	}
	undo := f.result("board.undo", map[string]any{"viewer": testViewer, "step": 1.0})
	if changed, _ := undo["changed"].([]any); undo["step"] != 1.0 || undo["pushed"] != true || undo["retired"] != nil || len(changed) != 1 {
		t.Fatalf("live undo below the receipt floor %v", undo)
	}
	if x := f.board.Objects()[id].Frame.X; x != 0 {
		t.Fatalf("live undo left x %v, want 0", x)
	}
}

func TestViewerGroupMoveReplaysNestedMembersAsOneStep(t *testing.T) {
	f := newFixture(t)
	createNote := func(x float64, label string) string {
		return idOf(f.result("object.create", note(x, map[string]any{"markdown": label})))
	}
	createGroup := func(members ...any) string {
		return idOf(f.result("object.create", map[string]any{"type": "group", "props": map[string]any{"members": members}}))
	}
	get := func(id string) map[string]any {
		return asMap(f.result("object.get", map[string]any{"id": id})["object"])
	}
	a, b, obstacle := createNote(0, "a"), createNote(300, "b"), createNote(1000, "obstacle")
	inner := createGroup(a, b)
	outer := createGroup(inner, a)
	original := map[string]model.Frame{
		a:     {W: 200, H: 100},
		b:     {X: 300, W: 200, H: 100},
		inner: {X: -24, Y: -56, W: 548, H: 180},
		outer: {X: -48, Y: -112, W: 596, H: 260},
	}
	translated := make(map[string]model.Frame, len(original))
	for id, frame := range original {
		frame.X += 1000
		frame.Y += 40
		translated[id] = frame
	}
	obstacleFrame := model.Frame{X: 1000, W: 200, H: 100}
	checkFrames := func(want map[string]model.Frame) {
		t.Helper()
		for id, frame := range want {
			if got := get(id)["frame"]; !reflect.DeepEqual(got, frame.JSON()) {
				t.Errorf("%s: frame %v, want %v", id, got, frame)
			}
		}
		if got := get(obstacle)["frame"]; !reflect.DeepEqual(got, obstacleFrame.JSON()) {
			t.Errorf("non-member obstacle moved to %v", got)
		}
	}

	boardID := f.board.ID()
	previousOpening := f.openOn(boardID)
	f.result("board.close", map[string]any{"board": boardID})
	f.result("board.open", map[string]any{"root": f.board.Root()})
	opening := f.openOn(boardID)
	rev := get(outer)["rev"].(float64)
	request := map[string]any{
		"id": outer, "board": boardID, "opening": previousOpening, "rev": rev,
		"frame": map[string]any{"x": 952.0, "y": -72.0}, "viewer": testViewer, "step": 1.0,
	}
	before := f.result("board.get", map[string]any{"board": boardID})
	for _, guard := range []struct {
		opening string
		rev     float64
	}{
		{previousOpening, rev},
		{opening, rev - 1},
		{opening, rev + 1},
	} {
		request["opening"], request["rev"] = guard.opening, guard.rev
		if code, message := errorOf(f.call("object.update", request)); code != "conflict" {
			t.Fatalf("opening %q rev %v: %s: %s", guard.opening, guard.rev, code, message)
		}
	}
	request["opening"], request["rev"] = opening, rev
	limit := f.boardLine(boardID) + 200
	f.limited(boardID, limit)
	tooLong := f.router.HandleConn(map[string]any{
		"id": strings.Repeat("r", limit), "method": "object.update", "params": request,
	}, f.conn).(map[string]any)
	if code, message := errorOf(tooLong); code != "too_large" {
		t.Fatalf("move with an unsendable reply: %s: %s", code, message)
	}
	f.unlimited(boardID)

	if after := f.result("board.get", map[string]any{"board": boardID}); !reflect.DeepEqual(after, before) {
		t.Fatal("a refused move changed the board")
	}
	checkFrames(original)

	request["step"] = 2.0
	got := f.result("object.update", request)
	if idOf(got) != outer || !reflect.DeepEqual(got["object"], get(outer)) || got["placement"] != nil {
		t.Fatalf("group move result: %v", got)
	}
	checkFrames(translated)
	if after := f.result("board.get", map[string]any{"board": boardID}); after["revision"] != before["revision"].(float64)+1 {
		t.Fatalf("group moved from board revision %v to %v, want one revision", before["revision"], after["revision"])
	}

	replay := func(method string, want map[string]model.Frame) {
		t.Helper()
		got := f.result(method, map[string]any{"board": boardID, "viewer": testViewer, "step": 2.0})
		changed := make(map[string]any)
		for _, value := range got["changed"].([]any) {
			o := asMap(value)
			changed[o["id"].(string)] = o["frame"]
		}
		if got["step"] != 2.0 || got["pushed"] != true || len(changed) != len(want) ||
			len(got["deleted"].([]any)) != 0 || len(got["kept"].([]any)) != 0 {
			t.Fatalf("%s: %v", method, got)
		}
		for id, frame := range want {
			if !reflect.DeepEqual(changed[id], frame.JSON()) {
				t.Errorf("%s reports %s at %v, want %v", method, id, changed[id], frame)
			}
		}
		checkFrames(want)
	}
	replay("board.undo", original)
	if got := f.result("board.undo", map[string]any{"board": boardID, "viewer": testViewer, "step": 1.0}); got["step"] != nil {
		t.Fatalf("refused edits left a viewer step: %v", got)
	}
	replay("board.redo", translated)

	f.result("object.update", map[string]any{"id": b, "frame": map[string]any{"x": 1600.0}})
	replayParams := map[string]any{"board": boardID, "viewer": testViewer, "step": 2.0}
	if got := f.result("board.undo", replayParams); got["pushed"] != true || !reflect.DeepEqual(got["kept"], []any{b}) {
		t.Fatalf("undo over an agent's move: %v", got)
	}
	checkFrames(map[string]model.Frame{
		a: original[a], b: {X: 1600, W: 200, H: 100},
		inner: {X: -24, Y: -56, W: 1848, H: 180},
		outer: {X: -48, Y: -112, W: 1896, H: 260},
	})
	if got := f.result("board.redo", replayParams); got["pushed"] != true || len(got["kept"].([]any)) != 0 {
		t.Fatalf("redo over an agent's move: %v", got)
	}
	detached := model.Frame{X: 952, Y: -72, W: 896, H: 260}
	checkFrames(map[string]model.Frame{
		a: translated[a], b: {X: 1600, Y: 40, W: 200, H: 100},
		inner: {X: 976, Y: -16, W: 848, H: 180},
		outer: detached,
	})

	f.result("object.update", map[string]any{"id": outer, "props": map[string]any{"members": []any{}}})
	f.result("board.undo", replayParams)
	checkFrames(map[string]model.Frame{a: original[a], outer: detached})
}

func TestViewerGroupMoveWithoutFittedLeaves(t *testing.T) {
	for _, kind := range []string{"empty", "arrow-only", "empty-subgroup", "sized-empty-subgroup"} {
		t.Run(kind, func(t *testing.T) {
			f := newFixture(t)
			groupFrame := model.Frame{X: 200, Y: 300, W: 160, H: 100}
			createGroup := func(frame model.Frame, members ...any) string {
				if members == nil {
					members = []any{}
				}
				return idOf(f.result("object.create", map[string]any{
					"type": "group", "props": map[string]any{"members": members}, "frame": frame.JSON(),
				}))
			}
			frames := map[string]model.Frame{}
			members := []any{}
			var arrow string
			points := func(dx, dy float64) map[string]any {
				return map[string]any{
					"from": map[string]any{"point": []any{220 + dx, 350 + dy}},
					"to":   map[string]any{"point": []any{330 + dx, 380 + dy}},
				}
			}
			switch kind {
			case "arrow-only":
				arrow = idOf(f.result("object.create", map[string]any{"type": "arrow", "props": points(0, 0)}))
				members = append(members, arrow)
			case "empty-subgroup", "sized-empty-subgroup":
				leaf := model.Frame{X: 230, Y: 365}
				if kind == "sized-empty-subgroup" {
					leaf.W, leaf.H = 100, 70
				}
				inner := createGroup(leaf)
				middle := createGroup(model.Frame{X: 210, Y: 330}, inner)
				members = append(members, middle)
				frames[inner], frames[middle] = leaf, f.board.Objects()[middle].Frame
			}
			group := createGroup(groupFrame, members...)
			frames[group] = f.board.Objects()[group].Frame

			f.result("object.update", map[string]any{"id": group, "frame": map[string]any{"x": 999.0}})
			if got := f.board.Objects()[group].Frame; got != frames[group] {
				t.Fatalf("agent frame update moved group to %v", got)
			}
			const dx, dy = 90.0, -60.0
			check := func(dx, dy float64) {
				t.Helper()
				for id, want := range frames {
					want.X, want.Y = want.X+dx, want.Y+dy
					if got := f.board.Objects()[id].Frame; got != want {
						t.Errorf("%s at %v, want %v", id, got, want)
					}
				}
				if arrow != "" {
					props := f.board.Objects()[arrow].Props
					for end, want := range points(dx, dy) {
						if !reflect.DeepEqual(props[end], want) {
							t.Errorf("arrow %s at %v, want %v", end, props[end], want)
						}
					}
				}
			}
			rev, boardRev := f.board.Objects()[group].Rev, f.board.Revision()
			replay := map[string]any{"viewer": testViewer, "step": 1.0}
			request := map[string]any{
				"id": group, "rev": float64(rev), "viewer": testViewer, "step": 1.0,
				"frame": map[string]any{"x": frames[group].X + dx, "y": frames[group].Y + dy},
			}
			updated := asMap(f.result("object.update", request)["object"])
			if updated["rev"].(float64) <= float64(rev) || f.board.Revision() != boardRev+1 {
				t.Fatalf("move did not advance the group revision in one board step: %v", updated)
			}
			check(dx, dy)
			if code, message := errorOf(f.call("object.update", request)); code != "conflict" {
				t.Fatalf("retry: %s: %s", code, message)
			}
			if f.board.Revision() != boardRev+1 {
				t.Fatal("refused retry changed the board")
			}
			check(dx, dy)

			for _, method := range []string{"board.undo", "board.redo"} {
				got := f.result(method, replay)
				changed := map[string]bool{}
				for _, o := range got["changed"].([]any) {
					changed[asMap(o)["id"].(string)] = true
				}
				if got["step"] != 1.0 || got["pushed"] != true || len(got["kept"].([]any)) != 0 || len(got["deleted"].([]any)) != 0 {
					t.Fatalf("%s: %v", method, got)
				}
				for id := range frames {
					if !changed[id] {
						t.Errorf("%s did not report the restored group %s", method, id)
					}
				}
				if arrow != "" && !changed[arrow] {
					t.Errorf("%s did not report the restored arrow", method)
				}
				if method == "board.undo" {
					check(0, 0)
				} else {
					check(dx, dy)
				}
			}
		})
	}
}

// A viewer moved an empty group, then an agent gave it a member that fits it: undo leaves the fitted
// frame and names the group kept, as it does any field someone changed since.
func TestViewerUndoKeepsAMovedEmptyGroupThatAMemberNowFits(t *testing.T) {
	f := newFixture(t)
	group := idOf(f.result("object.create", map[string]any{
		"type": "group", "props": map[string]any{"members": []any{}},
		"frame": model.Frame{X: 200, Y: 300, W: 160, H: 100}.JSON(),
	}))
	f.result("object.update", map[string]any{"id": group, "frame": map[string]any{"x": 290.0, "y": 240.0}, "viewer": testViewer, "step": 1.0})
	member := idOf(f.result("object.create", note(1000, map[string]any{"markdown": "joins"})))
	f.result("object.update", map[string]any{"id": group, "props": map[string]any{"members": []any{member}}})
	fitted := f.board.Objects()[group].Frame
	got := f.result("board.undo", map[string]any{"viewer": testViewer, "step": 1.0})
	if got["step"] != 1.0 || got["pushed"] != false || !reflect.DeepEqual(got["kept"], []any{group}) {
		t.Fatalf("undo of a move a member now overrides: %v", got)
	}
	if now := f.board.Objects()[group].Frame; now != fitted {
		t.Fatalf("undo moved the fitted group to %v, want %v", now, fitted)
	}
}

// A viewer's delete of a group leaves its members; undo brings the group back around them.
func TestViewerDeleteOfAGroupKeepsItsMembersAndUndoRestoresIt(t *testing.T) {
	f := newFixture(t)
	a := idOf(f.result("object.create", note(0, map[string]any{"markdown": "a"})))
	b := idOf(f.result("object.create", note(300, map[string]any{"markdown": "b"})))
	group := idOf(f.result("object.create", map[string]any{"type": "group", "props": map[string]any{"title": "pair", "members": []any{a, b}}}))
	frame := f.board.Objects()[group].Frame
	step := map[string]any{"viewer": testViewer, "step": 1.0}
	f.result("object.delete", map[string]any{"id": group, "viewer": testViewer, "step": 1.0})
	objects := f.board.Objects()
	if _, left := objects[group]; left || objects[a].ID != a || objects[b].ID != b {
		t.Fatalf("delete left the group or took a member: %v", objects)
	}
	if undone := f.result("board.undo", step); undone["pushed"] != true || len(undone["changed"].([]any)) != 1 {
		t.Fatalf("undo of the group delete: %v", undone)
	}
	restored, back := f.board.Objects()[group]
	if !back || restored.Frame != frame || !reflect.DeepEqual(restored.Props["members"], []any{a, b}) {
		t.Fatalf("undo restored %v, want the group at %v around %s and %s", restored, frame, a, b)
	}
	if redone := f.result("board.redo", step); !reflect.DeepEqual(redone["deleted"], []any{group}) {
		t.Fatalf("redo of the group delete: %v", redone)
	}
}

// A viewer's note edit as the desktop viewer sends it, scoped to the opening and revision, with a
// null title that removes it: undo puts back both title and text, and redo takes them again.
func TestViewerNoteEditUndoRestoresItsTitleAndText(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "plan", "title": "Plan"})))
	boardID := f.board.ID()
	f.result("object.update", map[string]any{
		"id": id, "board": boardID, "opening": f.openOn(boardID), "rev": float64(f.board.Objects()[id].Rev),
		"props": map[string]any{"title": nil, "markdown": "plan v2"}, "viewer": testViewer, "step": 1.0,
	})
	text := func() (any, any) {
		props := f.board.Objects()[id].Props
		return props["title"], props["markdown"]
	}
	step := map[string]any{"board": boardID, "viewer": testViewer, "step": 1.0}
	for _, want := range []struct {
		method          string
		title, markdown any
	}{{"", nil, "plan v2"}, {"board.undo", "Plan", "plan"}, {"board.redo", nil, "plan v2"}} {
		if want.method != "" {
			f.result(want.method, step)
		}
		if title, markdown := text(); title != want.title || markdown != want.markdown {
			t.Fatalf("after %q: title %v, markdown %v", want.method, title, markdown)
		}
	}
}

// A viewer's delete names the board and the opening it chose the object in, as its note edits do:
// once easld has closed the board and opened it again, the delete is a conflict and the object
// stays; in the current opening it is deleted as an undoable step.
func TestViewerDeleteForAnEarlierOpeningOfItsBoardDeletesNothing(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "plan"})))
	board, root := f.board.ID(), f.board.Root()
	first := f.openOn(board)
	f.result("board.close", map[string]any{"board": board})
	f.result("board.open", map[string]any{"root": root})
	second := f.openOn(board)

	stale := map[string]any{"id": id, "board": board, "opening": first, "viewer": testViewer, "step": 1.0}
	if code, message := errorOf(f.call("object.delete", stale)); code != "conflict" || !strings.Contains(message, first) {
		t.Fatalf("a delete for the closed opening answered %s: %s", code, message)
	}
	if message := f.refused("object.delete", map[string]any{"id": id, "opening": second}); message != "opening needs board" {
		t.Errorf("opening without board: %s", message)
	}
	f.questionOn(board, id)

	step := map[string]any{"board": board, "viewer": testViewer, "step": 1.0}
	f.result("object.delete", map[string]any{"id": id, "board": board, "opening": second, "viewer": testViewer, "step": 1.0})
	if code, _ := errorOf(f.call("object.get", map[string]any{"id": id})); code != "not_found" {
		t.Fatalf("the current opening's delete left %s: %s", id, code)
	}
	if undone := f.result("board.undo", step); undone["pushed"] != true {
		t.Fatalf("undo of the scoped delete: %v", undone)
	}
	if restored := f.questionOn(board, id); restored.Props["markdown"] != "plan" {
		t.Fatalf("undo restored %v", restored.Props)
	}
}

// A viewer saves a new note naming the board and the opening it was composed in, as its edits and
// deletes do: once easld has closed the board and opened it again, the create is a conflict and
// nothing is made; saved again in the opening board.get reports now, it is made as an undoable step.
func TestViewerCreateForAnEarlierOpeningOfItsBoardMakesNothing(t *testing.T) {
	f := newFixture(t)
	board, root := f.board.ID(), f.board.Root()
	first := f.openOn(board)
	f.result("board.close", map[string]any{"board": board})
	f.result("board.open", map[string]any{"root": root})
	second := f.openOn(board)
	reopened, _ := f.router.reg.Board(board)
	count, revision := len(reopened.Objects()), reopened.Revision()
	save := func(scope map[string]any) map[string]any {
		params := note(0, map[string]any{"markdown": "groceries"})
		params["viewer"], params["step"] = testViewer, 1.0
		for k, v := range scope {
			params[k] = v
		}
		return params
	}

	if code, message := errorOf(f.call("object.create", save(map[string]any{"board": board, "opening": first}))); code != "conflict" || !strings.Contains(message, first) {
		t.Fatalf("a create for the closed opening answered %s: %s", code, message)
	}
	if message := f.refused("object.create", save(map[string]any{"opening": second})); message != "opening needs board" {
		t.Errorf("opening without board: %s", message)
	}
	if message := f.refused("object.create", save(map[string]any{"board": board, "opening": 7.0})); message != "opening must be a string" {
		t.Errorf("a numeric opening: %s", message)
	}
	if len(reopened.Objects()) != count || reopened.Revision() != revision {
		t.Fatalf("the refused creates changed the board: %d objects at revision %d, want %d at %d", len(reopened.Objects()), reopened.Revision(), count, revision)
	}

	id := idOf(f.result("object.create", save(map[string]any{"board": board, "opening": second})))
	if made := f.questionOn(board, id); made.Props["markdown"] != "groceries" {
		t.Fatalf("the current opening's create made %v", made.Props)
	}
	if undone := f.result("board.undo", map[string]any{"board": board, "viewer": testViewer, "step": 1.0}); !reflect.DeepEqual(undone["deleted"], []any{id}) {
		t.Fatalf("undo of the scoped create: %v", undone)
	}
}
