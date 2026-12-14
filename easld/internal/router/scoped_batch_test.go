package router

import (
	"reflect"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

func scopedBatch(snapshot map[string]any, step float64, ops ...any) map[string]any {
	return map[string]any{
		"board": snapshot["board"], "opening": snapshot["opening"], "rev": snapshot["revision"],
		"viewer": testViewer, "step": step, "ops": ops,
	}
}

func batchOp(method string, params map[string]any) map[string]any {
	return map[string]any{"method": method, "params": params}
}

func translateOp(dx float64, ids ...any) map[string]any {
	return batchOp("layout.translate", map[string]any{"ids": ids, "dx": dx, "dy": 0.0})
}

func deleteOp(id string) map[string]any {
	return batchOp("object.delete", map[string]any{"id": id})
}

func TestScopedBatchTranslatesSharedMembersOnceAndReplaysOneStep(t *testing.T) {
	f := newFixture(t)
	makeNote := func(x float64) string {
		return idOf(f.result("object.create", note(x, map[string]any{"markdown": "note"})))
	}
	makeGroup := func(members ...any) string {
		return idOf(f.result("object.create", map[string]any{"type": "group", "props": map[string]any{"members": members}}))
	}
	a, b, c, d := makeNote(0), makeNote(300), makeNote(600), makeNote(1000)
	left, right := makeGroup(a, b), makeGroup(b, c)
	checkFrames := func(ax, bx, cx, dx float64) {
		t.Helper()
		for id, want := range map[string]model.Frame{
			a: {X: ax, W: 200, H: 100}, b: {X: bx, W: 200, H: 100},
			c: {X: cx, W: 200, H: 100}, d: {X: dx, W: 200, H: 100},
			left:  {X: ax - 24, Y: -56, W: bx - ax + 248, H: 180},
			right: {X: bx - 24, Y: -56, W: cx - bx + 248, H: 180},
		} {
			got := asMap(f.result("object.get", map[string]any{"id": id})["object"])["frame"]
			if !reflect.DeepEqual(got, want.JSON()) {
				t.Errorf("%s: frame %v, want %v", id, got, want)
			}
		}
	}
	before := f.result("board.get", nil)
	got := f.result("object.batch", scopedBatch(before, 1, translateOp(100, left, right, b, b), translateOp(-50, d)))
	results := got["results"].([]any)
	if len(results) != 2 || got["revision"] != before["revision"].(float64)+1 {
		t.Fatalf("batch should advance exactly one revision: %v", got)
	}
	frames := asMap(asMap(results[0])["frames"])
	if len(frames) != 3 || asMap(frames[b])["x"] != 400.0 || asMap(asMap(asMap(results[1])["frames"])[d])["x"] != 950.0 {
		t.Fatalf("batch translation results: %v", results)
	}
	checkFrames(100, 400, 700, 950)

	replay := map[string]any{"board": before["board"], "viewer": testViewer, "step": 1.0}
	for _, method := range []string{"board.undo", "board.redo"} {
		got := f.result(method, replay)
		if got["step"] != 1.0 || got["pushed"] != true || len(got["changed"].([]any)) != 6 || len(got["kept"].([]any)) != 0 {
			t.Fatalf("%s of both ops: %v", method, got)
		}
		if method == "board.undo" {
			checkFrames(0, 300, 600, 1000)
		} else {
			checkFrames(100, 400, 700, 950)
		}
	}

	if reply := f.on(&conn{}, "object.update", map[string]any{"id": b, "frame": map[string]any{"x": 450.0}}); reply["ok"] != true {
		t.Fatalf("concurrent move: %v", reply)
	}
	if got := f.result("board.undo", replay); !reflect.DeepEqual(got["kept"], []any{b}) {
		t.Fatalf("undo should keep the other client's move: %v", got)
	}
	checkFrames(0, 450, 600, 1000)
	if got := f.result("board.redo", replay); got["pushed"] != true || len(got["kept"].([]any)) != 0 {
		t.Fatalf("redo should reapply only the shifts that were undone: %v", got)
	}
	checkFrames(100, 450, 700, 950)
}

func TestScopedBatchRejectsInvalidScopeAndOps(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "note"})))
	before := f.result("board.get", nil)
	for _, tc := range []struct {
		name string
		edit func(map[string]any)
	}{
		{"missing board", func(p map[string]any) { delete(p, "board") }},
		{"missing opening", func(p map[string]any) { delete(p, "opening") }},
		{"missing viewer", func(p map[string]any) { delete(p, "viewer") }},
		{"missing step", func(p map[string]any) { delete(p, "step") }},
		{"missing rev", func(p map[string]any) { delete(p, "rev") }},
		{"opening only", func(p map[string]any) { delete(p, "viewer"); delete(p, "step"); delete(p, "rev") }},
		{"null rev", func(p map[string]any) { p["rev"] = nil }},
		{"string rev", func(p map[string]any) { p["rev"] = "1" }},
		{"negative rev", func(p map[string]any) { p["rev"] = -1.0 }},
		{"fractional rev", func(p map[string]any) { p["rev"] = 1.5 }},
		{"invalid viewer", func(p map[string]any) { p["viewer"] = "other" }},
		{"invalid step", func(p map[string]any) { p["step"] = 0.0 }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			params := scopedBatch(before, 1, deleteOp(id))
			tc.edit(params)
			if code, message := errorOf(f.call("object.batch", params)); code != "invalid_params" {
				t.Fatalf("%s: %s", code, message)
			}
		})
	}
	for _, op := range []map[string]any{
		batchOp("object.update", map[string]any{"id": id, "z": 5.0}),
		batchOp("object.create", note(300, map[string]any{"markdown": "note"})),
		batchOp("layout.stack", map[string]any{"ids": []any{id}, "direction": "horizontal"}),
		batchOp("object.delete", map[string]any{"id": id, "viewer": testViewer, "step": 1.0}),
	} {
		if code, message := errorOf(f.call("object.batch", scopedBatch(before, 1, translateOp(100, id), op))); code != "invalid_params" {
			t.Errorf("%v: %s: %s", op, code, message)
		}
	}
	if after := f.result("board.get", nil); !reflect.DeepEqual(after, before) {
		t.Fatalf("invalid requests changed the board: %v", after)
	}
}

func TestScopedBatchRejectsAnOldOpeningAndOnlyOneWriterOfARevisionWins(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "note"})))
	before := f.result("board.get", nil)
	f.result("board.close", map[string]any{"board": before["board"]})
	f.result("board.open", map[string]any{"root": before["root"]})
	current := f.result("board.get", nil)
	if current["opening"] == before["opening"] || current["revision"] != before["revision"] {
		t.Fatalf("reopen should change just the opening guard: old %v, current %v", before, current)
	}
	if code, message := errorOf(f.call("object.batch", scopedBatch(before, 1, deleteOp(id)))); code != "conflict" {
		t.Fatalf("old opening: %s: %s", code, message)
	}
	if after := f.result("board.get", nil); !reflect.DeepEqual(after, current) {
		t.Fatalf("old opening changed the reopened board: %v", after)
	}

	start := make(chan struct{})
	replies := make(chan map[string]any, 2)
	for i := 1; i <= 2; i++ {
		go func(step float64) {
			<-start
			p := scopedBatch(current, step, translateOp(300, id))
			replies <- f.router.HandleConn(map[string]any{"id": step, "method": "object.batch", "params": p}, &conn{}).(map[string]any)
		}(float64(i))
	}
	close(start)
	var winner float64
	for _, reply := range []map[string]any{<-replies, <-replies} {
		if reply["ok"] == true {
			if winner != 0 || asMap(reply["result"])["revision"] != current["revision"].(float64)+1 {
				t.Fatalf("both writes used the same revision or a winner advanced it twice: %v", reply)
			}
			winner = reply["id"].(float64)
		} else if code, message := errorOf(reply); code != "conflict" {
			t.Fatalf("stale revision: %s: %s", code, message)
		}
	}
	after := f.result("board.get", nil)
	if winner == 0 || after["revision"] != current["revision"].(float64)+1 || asMap(asMap(after["objects"].([]any)[0])["frame"])["x"] != 300.0 {
		t.Fatalf("one writer should move the note once: winner %v, board %v", winner, after)
	}
	undo := f.result("board.undo", map[string]any{"board": current["board"], "viewer": testViewer, "step": 2.0})
	if undo["step"] != winner || undo["pushed"] != true {
		t.Fatalf("only the winning write should reach history: %v", undo)
	}
}

func TestScopedBatchFailureDoesNotPublishPartialWritesOrHistory(t *testing.T) {
	f := newFixture(t)
	terminalID := idOf(f.result("object.create", terminal(map[string]any{})))
	a := idOf(f.result("object.create", note(700, map[string]any{"markdown": "a"})))
	b := idOf(f.result("object.create", note(1000, map[string]any{"markdown": "b"})))
	before := f.result("board.get", nil)
	history := f.result("board.history", nil)
	events := &conn{}
	f.on(events, "events.subscribe", map[string]any{"board": before["board"]})
	if sent := events.messages(); len(sent) != 1 || sent[0]["ok"] != true {
		t.Fatalf("subscribe: %v", sent)
	}
	heard := len(events.messages())
	for _, tc := range []struct{ target, code string }{{terminalID, "invalid_params"}, {"obj_missing", "not_found"}} {
		params := scopedBatch(before, 1, deleteOp(a), deleteOp(tc.target))
		if code, message := errorOf(f.call("object.batch", params)); code != tc.code || !strings.HasPrefix(message, "op 1 (object.delete):") {
			t.Fatalf("delete %s: %s: %s", tc.target, code, message)
		}
	}

	params := scopedBatch(before, 1, deleteOp(a), deleteOp(b), translateOp(50, terminalID))
	limit := f.boardLine(f.board.ID()) + 256
	f.limited(f.board.ID(), limit)
	reply := f.router.HandleConn(map[string]any{
		"id": strings.Repeat("r", limit), "method": "object.batch", "params": params,
	}, f.conn).(map[string]any)
	if code, message := errorOf(reply); code != "too_large" {
		t.Fatalf("unsendable batch: %s: %s", code, message)
	}
	f.unlimited(f.board.ID())
	if after := f.result("board.get", nil); !reflect.DeepEqual(after, before) {
		t.Fatalf("failed batches changed board.get: %v", after)
	}
	if after := f.result("board.history", nil); !reflect.DeepEqual(after, history) {
		t.Fatalf("failed batches published history: %v", after)
	}
	if got := events.messages()[heard:]; len(got) != 0 {
		t.Fatalf("failed batches published events: %v", got)
	}
	replay := map[string]any{"board": before["board"], "viewer": testViewer, "step": 1.0}
	if got := f.result("board.undo", replay); got["step"] != nil {
		t.Fatalf("failed batches recorded a viewer step: %v", got)
	}

	if got := f.result("object.batch", params); got["revision"] != before["revision"].(float64)+1 {
		t.Fatalf("valid retry at the same revision: %v", got)
	}
	if got := f.result("board.get", nil)["objects"].([]any); len(got) != 1 || asMap(got[0])["id"] != terminalID || asMap(asMap(got[0])["frame"])["x"] != 50.0 {
		t.Fatalf("the retry should move the terminal and delete only the notes: %v", got)
	}
	if got := f.result("board.undo", replay); got["step"] != 1.0 || len(got["changed"].([]any)) != 3 {
		t.Fatalf("undo should restore both notes and move back the terminal: %v", got)
	}
	if got := f.result("board.redo", replay); got["step"] != 1.0 || len(got["deleted"].([]any)) != 2 || len(got["changed"].([]any)) != 1 {
		t.Fatalf("redo should delete both notes and move the terminal: %v", got)
	}
}

func TestScopedBatchGroupsAndUngroupsWithoutTouchingMembers(t *testing.T) {
	f := newFixture(t)
	terminalID := idOf(f.result("object.create", terminal(map[string]any{})))
	noteID := idOf(f.result("object.create", note(700, map[string]any{"markdown": "note"})))
	before := f.result("board.get", nil)
	props := map[string]any{"title": "Group", "members": []any{terminalID, noteID}}
	groupOp := batchOp("object.create", map[string]any{"type": "group", "props": props})
	result := f.result("object.batch", scopedBatch(before, 1, groupOp))
	group := asMap(asMap(result["results"].([]any)[0])["object"])
	groupID := group["id"].(string)
	wantFrame := model.Frame{X: -24, Y: -56, W: 948, H: 480}
	if !reflect.DeepEqual(group["frame"], wantFrame.JSON()) || !reflect.DeepEqual(group["props"], props) {
		t.Fatalf("created group: %v", group)
	}
	checkBoard := func(wantGroup bool) map[string]any {
		t.Helper()
		state := f.result("board.get", nil)
		members := []any{}
		present := false
		for _, raw := range state["objects"].([]any) {
			o := asMap(raw)
			if o["id"] == groupID {
				present = true
				if !reflect.DeepEqual(o["frame"], wantFrame.JSON()) || !reflect.DeepEqual(o["props"], props) {
					t.Errorf("group lost its bounds or membership: %v", o)
				}
			} else {
				members = append(members, raw)
			}
		}
		if present != wantGroup || !reflect.DeepEqual(members, before["objects"]) {
			t.Fatalf("group present %v, want %v; members %v", present, wantGroup, members)
		}
		return state
	}
	checkBoard(true)
	replay := map[string]any{"board": before["board"], "viewer": testViewer, "step": 1.0}
	f.result("board.undo", replay)
	checkBoard(false)
	f.result("board.redo", replay)
	current := checkBoard(true)

	f.result("object.batch", scopedBatch(current, 2, deleteOp(groupID)))
	checkBoard(false)
	replay["step"] = 2.0
	f.result("board.undo", replay)
	checkBoard(true)
	f.result("board.redo", replay)
	checkBoard(false)
}
