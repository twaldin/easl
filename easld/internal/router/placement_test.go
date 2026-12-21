package router

import (
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

func frameAt(result map[string]any) model.Frame {
	return model.FrameFromJSON(frameOf(result))
}

func TestExplicitFramesMoveOffOverlapsUnlessAllowed(t *testing.T) {
	f := newFixture(t)
	blocker := idOf(f.result("object.create", map[string]any{
		"type": "note", "props": map[string]any{"markdown": "blocker"},
		"frame": map[string]any{"x": 0.0, "y": 0.0, "w": 100.0, "h": 100.0},
	}))
	requested := model.Frame{W: 50, H: 50}
	moved := f.result("object.create", map[string]any{
		"type": "note", "props": map[string]any{"markdown": "new"}, "frame": requested.JSON(),
	})
	if moved["placement"] != "moved" || frameAt(moved) != (model.Frame{Y: -50, W: 50, H: 50}) {
		t.Fatalf("create = %v", moved)
	}
	if f.board.Objects()[blocker].Frame != (model.Frame{W: 100, H: 100}) {
		t.Fatal("blocker moved")
	}
	allowed := f.result("object.create", map[string]any{
		"type": "note", "props": map[string]any{"markdown": "kept"}, "overlap": "allow", "frame": requested.JSON(),
	})
	if _, ok := allowed["placement"]; ok || frameAt(allowed) != requested {
		t.Fatalf("allow = %v", allowed)
	}
	code, message := errorOf(f.call("object.create", map[string]any{
		"type": "note", "props": map[string]any{"markdown": "bad"}, "overlap": "nope", "frame": requested.JSON(),
	}))
	if code != "invalid_params" || message != `overlap must be "allow"` {
		t.Fatalf("%s: %s", code, message)
	}

	caller := idOf(f.result("object.create", map[string]any{
		"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": 8000.0, "y": 8000.0, "w": 100.0, "h": 100.0},
	}))
	upserted := f.result("object.upsert", map[string]any{
		"key": "placed", "type": "note", "props": map[string]any{"markdown": "up"}, "frame": requested.JSON(),
	})
	if upserted["created"] != true || upserted["placement"] != "moved" || frameAt(upserted) == requested {
		t.Fatalf("upsert create = %v", upserted)
	}
	again := f.result("object.upsert", map[string]any{
		"key": "placed", "type": "note", "props": map[string]any{"markdown": "again"}, "frame": requested.JSON(),
	})
	if again["created"] != false || again["placement"] != "moved" {
		t.Fatalf("anonymous upsert update = %v", again)
	}
	id := idOf(again)
	user := f.result("object.update", map[string]any{"id": id, "frame": requested.JSON()})
	if _, ok := user["placement"]; ok || frameAt(user) != requested {
		t.Fatalf("user update = %v", user)
	}
	other := idOf(f.result("object.create", map[string]any{
		"type": "note", "props": map[string]any{"markdown": "other"},
		"frame": map[string]any{"x": 80.0, "y": 0.0, "w": 100.0, "h": 100.0}, "overlap": "allow",
	}))
	agent := f.result("object.update", map[string]any{"id": id, "caller": caller, "frame": map[string]any{"x": 60.0}})
	got := frameAt(agent)
	if agent["placement"] != "moved" || got.Intersects(f.board.Objects()[other].Frame) || got.Intersects(f.board.Objects()[blocker].Frame) {
		t.Fatalf("agent move = %v", agent)
	}
	kept := f.result("object.update", map[string]any{
		"id": id, "caller": caller, "overlap": "allow", "frame": requested.JSON(),
	})
	if _, ok := kept["placement"]; ok || frameAt(kept) != requested {
		t.Fatalf("agent allow = %v", kept)
	}
	drag := f.result("object.update", map[string]any{
		"id": id, "caller": caller, "viewer": "vw_window01", "step": 1.0, "frame": requested.JSON(),
	})
	if _, ok := drag["placement"]; ok || frameAt(drag) != requested {
		t.Fatalf("viewer drag = %v", drag)
	}
	shape := f.result("object.create", map[string]any{
		"type": "shape", "props": map[string]any{"kind": "rect", "fill": "solid"}, "frame": requested.JSON(),
	})
	if _, ok := shape["placement"]; ok || frameAt(shape) != requested {
		t.Fatalf("shape = %v", shape)
	}
}

func TestBatchEarlierRequestWinsAndLayoutHolds(t *testing.T) {
	f := newFixture(t)
	pre := idOf(f.result("object.create", note(0, map[string]any{"markdown": "pre"})))
	batch := f.result("object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.create", "params": note(1000, map[string]any{"markdown": "first"})},
		map[string]any{"method": "object.create", "params": note(1000, map[string]any{"markdown": "second"})},
		map[string]any{"method": "object.create", "params": note(5000, map[string]any{"markdown": "stacked"})},
		map[string]any{"method": "layout.stack", "params": map[string]any{"ids": []any{"$2"}, "origin": map[string]any{"x": 0.0, "y": 0.0}, "gap": 0.0}},
		map[string]any{"method": "object.create", "params": note(6000, map[string]any{"markdown": "placed"})},
		map[string]any{"method": "layout.place", "params": map[string]any{"id": "$4", "near": pre, "side": "right", "gap": -10.0}},
		map[string]any{"method": "object.create", "params": note(7000, map[string]any{"markdown": "gridded"})},
		map[string]any{"method": "layout.grid", "params": map[string]any{
			"cells":  []any{map[string]any{"id": "$6", "row": 0.0, "col": 0.0}},
			"origin": map[string]any{"x": 0.0, "y": 0.0},
		}},
	}})
	results := batch["results"].([]any)
	first, second := results[0].(map[string]any), results[1].(map[string]any)
	if _, ok := first["placement"]; ok || frameAt(first) != (model.Frame{X: 1000, W: 200, H: 100}) {
		t.Fatalf("earlier create = %v", first)
	}
	if second["placement"] != "moved" || frameAt(second) != (model.Frame{X: 1000, Y: -100, W: 200, H: 100}) {
		t.Fatalf("later create = %v", second)
	}
	if f.board.Objects()[pre].Frame != (model.Frame{W: 200, H: 100}) {
		t.Fatal("pre-existing note moved")
	}
	for _, index := range []int{2, 4, 6} {
		if _, ok := results[index].(map[string]any)["placement"]; ok {
			t.Fatalf("layout-owned op %d marked moved: %v", index, results[index])
		}
	}
	stacked := f.board.Objects()[idOf(results[2].(map[string]any))].Frame
	placed := f.board.Objects()[idOf(results[4].(map[string]any))].Frame
	gridded := f.board.Objects()[idOf(results[6].(map[string]any))].Frame
	if stacked != (model.Frame{W: 200, H: 100}) || !stacked.Intersects(f.board.Objects()[pre].Frame) {
		t.Fatalf("stack did not hold the overlap: %v", stacked)
	}
	if placed.X != 190 || !placed.Intersects(f.board.Objects()[pre].Frame) {
		t.Fatalf("place did not hold the overlap: %v", placed)
	}
	if gridded != (model.Frame{W: 200, H: 100}) {
		t.Fatalf("grid did not hold: %v", gridded)
	}
	code, message := errorOf(f.call("object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.create", "params": map[string]any{
			"type": "note", "props": map[string]any{"markdown": "bad"}, "overlap": true, "frame": note(0, nil)["frame"],
		}},
	}}))
	if code != "invalid_params" || message != `op 0 (object.create): overlap must be "allow"` {
		t.Fatalf("%s: %s", code, message)
	}
}

func TestBatchKeepsLayoutPositionOfNestedGroupMembers(t *testing.T) {
	f := newFixture(t)
	blocker := frameAt(f.result("object.create", note(0, map[string]any{"markdown": "blocker"})))
	batch := f.result("object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.create", "params": note(5000, map[string]any{"markdown": "member"})},
		map[string]any{"method": "object.create", "params": map[string]any{"type": "group", "props": map[string]any{"members": []any{"$0"}}}},
		map[string]any{"method": "object.create", "params": map[string]any{"type": "group", "props": map[string]any{"members": []any{"$1"}}}},
		map[string]any{"method": "layout.translate", "params": map[string]any{"ids": []any{"$2"}, "dx": -5000.0, "dy": 0.0}},
	}})
	results := batch["results"].([]any)
	member := results[0].(map[string]any)
	if got := f.board.Objects()[idOf(member)].Frame; got != blocker || member["placement"] != nil {
		t.Fatalf("layout's member frame = %v, want %v without relocation; create result %#v", got, blocker, member)
	}
}

func TestBatchOriginlessRefitDoesNotHideAnEarlierPlacementOverlap(t *testing.T) {
	f := newFixture(t)
	blocker := frameAt(f.result("object.create", note(0, map[string]any{"markdown": "blocker"})))
	batch := f.result("object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.create", "params": note(50, map[string]any{"markdown": "refit me"})},
		map[string]any{"method": "object.update", "params": map[string]any{"id": "$0", "size": "fit"}},
	}})
	results := batch["results"].([]any)
	created := results[0].(map[string]any)
	got := f.board.Objects()[idOf(created)].Frame
	if created["placement"] != "moved" || got.Intersects(blocker) || frameAt(created) != got {
		t.Fatalf("create should report its relocated fitted frame: result %v, stored %v, blocker %v", created, got, blocker)
	}
}

func TestBatchRelocatesForNewOverlapButKeepsPreExistingPair(t *testing.T) {
	f := newFixture(t)
	x, y := 100.0, 200.0
	terminal := idOf(f.result("object.create", map[string]any{
		"type": "terminal", "props": map[string]any{},
		"frame": map[string]any{"x": x + 580, "y": y, "w": 930.0, "h": 870.0},
	}))
	question := idOf(f.result("object.create", map[string]any{
		"type": "question", "props": questionProps(map[string]any{"keep": true}),
		"frame": map[string]any{"x": x, "y": y + 220, "w": 560.0, "h": 240.0},
	}))
	foreign := idOf(f.result("object.create", note(9000, map[string]any{"markdown": "foreign"})))
	blocker := idOf(f.result("object.create", map[string]any{
		"type": "note", "props": map[string]any{"markdown": "blocker"},
		"frame": map[string]any{"x": 1620.0, "y": y, "w": 40.0, "h": 40.0},
	}))
	left := note(0, map[string]any{"markdown": "old"})
	left["frame"] = map[string]any{"x": 0.0, "y": 5000.0, "w": 100.0, "h": 100.0}
	left["overlap"] = "allow"
	right := note(20, map[string]any{"markdown": "older"})
	right["frame"] = map[string]any{"x": 20.0, "y": 5000.0, "w": 100.0, "h": 100.0}
	right["overlap"] = "allow"
	oldA := idOf(f.result("object.create", left))
	oldB := idOf(f.result("object.create", right))
	foreignFrame := f.board.Objects()[foreign].Frame
	blockerFrame := f.board.Objects()[blocker].Frame

	batch := f.result("object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.upsert", "params": map[string]any{
			"key": "tstack/home", "type": "html", "props": map[string]any{"html": "home"},
			"frame": map[string]any{"x": x, "y": y, "w": 620.0, "h": 820.0},
		}},
		map[string]any{"method": "object.update", "params": map[string]any{
			"id": question, "frame": map[string]any{"x": x, "y": y + 840, "w": 620.0},
		}},
		map[string]any{"method": "object.update", "params": map[string]any{
			"id": terminal, "frame": map[string]any{"x": x + 640, "y": y, "w": 930.0, "h": 870.0},
		}},
	}})
	results := batch["results"].([]any)
	home, ask, term := results[0].(map[string]any), results[1].(map[string]any), results[2].(map[string]any)
	if home["created"] != true || home["placement"] != nil || frameAt(home) != (model.Frame{X: x, Y: y, W: 620, H: 820}) {
		t.Fatalf("home = %v", home)
	}
	if ask["placement"] != nil || frameAt(ask) != (model.Frame{X: x, Y: y + 840, W: 620, H: 240}) {
		t.Fatalf("question = %v", ask)
	}
	wantTerm := model.Frame{X: 740, Y: 240, W: 930, H: 870}
	if term["placement"] != "moved" || frameAt(term) != wantTerm || f.board.Objects()[terminal].Frame != wantTerm {
		t.Fatalf("terminal = %v stored %v", term, f.board.Objects()[terminal].Frame)
	}
	if f.board.Objects()[foreign].Frame != foreignFrame || f.board.Objects()[blocker].Frame != blockerFrame {
		t.Fatal("pre-existing tile moved")
	}
	if !f.board.Objects()[oldA].Frame.Intersects(f.board.Objects()[oldB].Frame) {
		t.Fatal("pre-existing overlap was cleared")
	}
}

func TestHomeMigrationKeepsExactFinalFrames(t *testing.T) {
	f := newFixture(t)
	create := func(typ model.ObjectType, props map[string]any, frame model.Frame) string {
		o, err := f.board.Create(typ, props, &frame, "", "")
		if err != nil {
			t.Fatalf("creating a %s: %v", typ, err)
		}
		return o.ID
	}
	terminal := create(model.Terminal, nil, model.Frame{X: 680, Y: 200, W: 930, H: 870})
	header := create(model.HTML, map[string]any{"key": "tstack/home/needs"}, model.Frame{X: 100, Y: 200, W: 560, H: 200})
	todo := create(model.HTML, map[string]any{"key": "tstack/todo"}, model.Frame{X: 100, Y: 680, W: 560, H: 200})
	now := create(model.HTML, map[string]any{"key": "tstack/home/now"}, model.Frame{X: 1680, Y: 200, W: 640, H: 506})
	foreign := create(model.Note, map[string]any{"markdown": "show"}, model.Frame{X: 9000, Y: 9000, W: 280, H: 266})
	group := create(model.Group, map[string]any{"members": []any{foreign, now}}, model.Frame{})
	kept := create(model.Question, questionProps(map[string]any{"status": "answered", "keep": true}), model.Frame{X: 100, Y: 420, W: 560, H: 240})
	op := func(method string, params map[string]any) map[string]any {
		return map[string]any{"method": method, "params": params}
	}
	home := model.Frame{X: 100, Y: 200, W: 620, H: 820}
	batch := f.result("object.batch", map[string]any{"ops": []any{
		op("object.delete", map[string]any{"id": header}),
		op("object.delete", map[string]any{"id": now}),
		op("object.delete", map[string]any{"id": todo}),
		op("object.upsert", map[string]any{"type": "html", "key": "tstack/home", "props": map[string]any{"html": "Home"}, "frame": home.JSON()}),
		op("object.update", map[string]any{"id": terminal, "frame": map[string]any{"x": 740.0, "y": 200.0}}),
		op("object.delete", map[string]any{"id": group}),
		op("object.update", map[string]any{"id": kept, "frame": map[string]any{"x": 100.0, "y": 1040.0, "w": 620.0}}),
	}})
	results := batch["results"].([]any)
	for i, want := range map[int]model.Frame{
		3: home,
		4: {X: 740, Y: 200, W: 930, H: 870},
		6: {X: 100, Y: 1040, W: 620, H: 240},
	} {
		result := results[i].(map[string]any)
		if result["placement"] != nil || frameAt(result) != want {
			t.Fatalf("op %d = %v, want exact frame %v", i, result, want)
		}
	}
	if overlaps := f.result("layout.check", map[string]any{})["overlaps"].([]any); len(overlaps) != 0 {
		t.Fatalf("final overlap: %v", overlaps)
	}
}

func TestArchivedAsksAndOwnedGroupSiblingsMayOverlap(t *testing.T) {
	f := newFixture(t)
	q := closedGeometryQuestion(f, model.Frame{W: 200, H: 100})
	f.result("object.update", map[string]any{"id": q, "props": map[string]any{"archived": true}})
	onArchived := f.result("object.create", map[string]any{
		"type": "note", "props": map[string]any{"markdown": "on archived"},
		"frame": map[string]any{"x": 0.0, "y": 0.0, "w": 80.0, "h": 80.0},
	})
	if _, ok := onArchived["placement"]; ok || frameAt(onArchived) != (model.Frame{W: 80, H: 80}) {
		t.Fatalf("archived ask blocked placement: %v", onArchived)
	}
	open := f.result("object.create", map[string]any{
		"type": "question", "props": questionProps(nil),
		"frame": map[string]any{"x": 0.0, "y": 0.0, "w": 80.0, "h": 80.0},
	})
	if open["placement"] != "moved" || frameAt(open).Intersects(model.Frame{W: 80, H: 80}) {
		t.Fatalf("open question stayed on the note: %v", open)
	}

	caller := idOf(f.result("object.create", map[string]any{
		"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": 8000.0, "y": 8000.0, "w": 100.0, "h": 100.0},
	}))
	outer := idOf(f.result("object.create", map[string]any{
		"type": "group", "caller": caller, "props": map[string]any{"members": []any{}, "title": "owned"},
	}))
	inner := idOf(f.result("object.create", map[string]any{
		"type": "group", "caller": caller, "group": outer, "props": map[string]any{"members": []any{}, "title": "inner"},
	}))
	sib := model.Frame{X: 0, Y: 3000, W: 80, H: 80}
	f.result("object.create", map[string]any{
		"type": "note", "caller": caller, "group": outer, "props": map[string]any{"markdown": "sib"}, "frame": sib.JSON(),
	})
	child := f.result("object.create", map[string]any{
		"type": "note", "caller": caller, "group": inner, "props": map[string]any{"markdown": "child"},
		"frame": model.Frame{X: 10, Y: 3010, W: 80, H: 80}.JSON(),
	})
	if _, ok := child["placement"]; ok || frameAt(child) != (model.Frame{X: 10, Y: 3010, W: 80, H: 80}) {
		t.Fatalf("owned sibling moved: %v", child)
	}
	foreign := model.Frame{X: 4000, Y: 3000, W: 80, H: 80}
	f.result("object.create", map[string]any{
		"type": "note", "props": map[string]any{"markdown": "foreign"}, "frame": foreign.JSON(),
	})
	bumped := f.result("object.create", map[string]any{
		"type": "note", "caller": caller, "group": outer, "props": map[string]any{"markdown": "out"}, "frame": foreign.JSON(),
	})
	if bumped["placement"] != "moved" || frameAt(bumped).Intersects(foreign) {
		t.Fatalf("foreign tile did not block: %v", bumped)
	}
}

func TestDefaultBurstAvoidsSolidShapesAndReusesArchivedSpace(t *testing.T) {
	f := newFixture(t)
	term := idOf(f.result("object.create", map[string]any{
		"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": 0.0, "y": 0.0, "w": 200.0, "h": 200.0},
	}))
	for _, frame := range []model.Frame{
		{X: -224, Y: 0, W: 200, H: 200},
		{X: 0, Y: -224, W: 200, H: 200},
		{X: 0, Y: 224, W: 200, H: 200},
		{X: 224, Y: 0, W: 200, H: 200},
	} {
		f.result("object.create", map[string]any{
			"type": "note", "props": map[string]any{"markdown": "wall"}, "frame": frame.JSON(),
		})
	}
	blocked := f.board.Place(1000, 620, term, nil, true)
	f.result("object.create", map[string]any{
		"type": "shape", "props": map[string]any{"kind": "rect", "fill": "solid"}, "frame": blocked.JSON(),
	})
	spot := f.board.Place(1000, 620, term, nil, true)
	if spot == blocked || spot.Intersects(blocked) {
		t.Fatalf("solid shape did not block automatic placement: %v", spot)
	}
	archived := closedGeometryQuestion(f, spot)
	f.result("object.update", map[string]any{"id": archived, "props": map[string]any{"archived": true}})
	if got := f.board.Place(1000, 620, term, nil, true); got != spot {
		t.Fatalf("archived question blocked placement: %v, want %v", got, spot)
	}
	batch := f.result("object.batch", map[string]any{"caller": term, "ops": []any{
		map[string]any{"method": "object.create", "params": map[string]any{"type": "terminal", "props": map[string]any{}}},
		map[string]any{"method": "object.create", "params": map[string]any{"type": "question", "props": questionProps(nil)}},
	}})
	results := batch["results"].([]any)
	born := results[0].(map[string]any)
	ask := results[1].(map[string]any)
	if _, ok := born["placement"]; ok || frameAt(born) != spot {
		t.Fatalf("terminal burst = %v, want %v", born, spot)
	}
	if propsOf(ask["object"].(map[string]any))["status"] != "open" {
		t.Fatalf("question = %v", ask)
	}
	qFrame := frameAt(ask)
	for _, id := range []string{term, idOf(born)} {
		if qFrame.Intersects(f.board.Objects()[id].Frame) || qFrame.Intersects(blocked) {
			t.Fatalf("open question overlapped a terminal or the solid shape: %v", qFrame)
		}
	}
	if f.board.Objects()[archived].Frame != spot {
		t.Fatal("archived question moved")
	}
}

func TestReusedChangesCarriesOverlap(t *testing.T) {
	f := newFixture(t)
	caller := idOf(f.result("object.create", map[string]any{
		"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": 8000.0, "y": 8000.0, "w": 100.0, "h": 100.0},
	}))
	frame := model.Frame{W: 200, H: 100}
	away := model.Frame{X: 1000, W: 200, H: 100}
	first := f.result("object.create", map[string]any{
		"type": "changes", "caller": caller, "props": map[string]any{"title": "review"}, "frame": away.JSON(),
	})
	id := idOf(first)
	f.result("object.create", note(0, map[string]any{"markdown": "cover"}))
	kept := f.result("object.create", map[string]any{
		"type": "changes", "caller": caller, "overlap": "allow", "props": map[string]any{"title": "kept"}, "frame": frame.JSON(),
	})
	if kept["reused"] != true || idOf(kept) != id || kept["placement"] != nil || frameAt(kept) != frame {
		t.Fatalf("allowed reuse = %v", kept)
	}
	f.result("object.update", map[string]any{"id": id, "frame": away.JSON()})
	moved := f.result("object.create", map[string]any{
		"type": "changes", "caller": caller, "props": map[string]any{"title": "shifted"}, "frame": frame.JSON(),
	})
	if moved["reused"] != true || moved["placement"] != "moved" || frameAt(moved) == frame {
		t.Fatalf("reuse without allow = %v", moved)
	}
}

func TestArchivedQuestionMoveStaysAndUnarchiveTreatsDormantHitsAsNew(t *testing.T) {
	f := newFixture(t)
	caller := idOf(f.result("object.create", map[string]any{
		"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": 8000.0, "y": 8000.0, "w": 100.0, "h": 100.0},
	}))
	q := closedGeometryQuestion(f, model.Frame{X: 400, W: 80, H: 80})
	noteID := idOf(f.result("object.create", map[string]any{
		"type": "note", "props": map[string]any{"markdown": "under"},
		"frame": map[string]any{"x": 0.0, "y": 0.0, "w": 100.0, "h": 100.0},
	}))
	archived := f.result("object.update", map[string]any{
		"id": q, "caller": caller, "props": map[string]any{"archived": true},
		"frame": map[string]any{"x": 0.0, "y": 0.0, "w": 80.0, "h": 80.0},
	})
	parked := model.Frame{W: 80, H: 80}
	if _, ok := archived["placement"]; ok || frameAt(archived) != parked || !frameAt(archived).Intersects(f.board.Objects()[noteID].Frame) {
		t.Fatalf("archiving move was relocated: %v", archived)
	}
	opened := f.result("object.update", map[string]any{
		"id": q, "caller": caller, "props": map[string]any{"archived": nil},
		"frame": map[string]any{"x": 0.0, "y": 0.0},
	})
	if opened["placement"] != "moved" || frameAt(opened).Intersects(f.board.Objects()[noteID].Frame) {
		t.Fatalf("unarchive kept a dormant overlap: %v", opened)
	}
}

func TestFramelessCreateYieldsToALaterLayoutOverlap(t *testing.T) {
	f := newFixture(t)
	term := idOf(f.result("object.create", map[string]any{
		"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": 0.0, "y": 0.0, "w": 200.0, "h": 200.0},
	}))
	batch := f.result("object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.create", "params": map[string]any{
			"type": "note", "caller": term, "props": map[string]any{"markdown": "auto"},
			"frame": map[string]any{"w": 100.0, "h": 80.0},
		}},
		map[string]any{"method": "object.create", "params": note(5000, map[string]any{"markdown": "held"})},
		map[string]any{"method": "layout.place", "params": map[string]any{"id": "$1", "near": "$0", "side": "right", "gap": -10.0}},
	}})
	results := batch["results"].([]any)
	auto, held := results[0].(map[string]any), results[1].(map[string]any)
	if auto["placement"] != "moved" || frameAt(auto).Intersects(f.board.Objects()[idOf(held)].Frame) {
		t.Fatalf("frameless create kept a layout overlap: %v held %v", auto, held)
	}
	if _, ok := held["placement"]; ok {
		t.Fatalf("layout op marked moved: %v", held)
	}
}

func TestBatchKeepsAnObjectOverItsOldPartnerButNotOverANewOne(t *testing.T) {
	f := newFixture(t)
	spot := func(x float64) map[string]any {
		p := note(0, map[string]any{"markdown": "n"})
		p["frame"] = map[string]any{"x": x, "y": 6000.0, "w": 100.0, "h": 100.0}
		p["overlap"] = "allow"
		return p
	}
	a := idOf(f.result("object.create", spot(0)))
	f.result("object.create", spot(50))
	c := idOf(f.result("object.create", spot(1000)))
	move := func(id string, x float64) (map[string]any, model.Frame) {
		batch := f.result("object.batch", map[string]any{"ops": []any{
			map[string]any{"method": "object.update", "params": map[string]any{
				"id": id, "frame": map[string]any{"x": x, "y": 6000.0, "w": 100.0, "h": 100.0},
			}},
		}})
		return batch["results"].([]any)[0].(map[string]any), f.board.Objects()[id].Frame
	}

	// a and b overlapped before the batch, so a stays on b.
	if res, got := move(a, 30); res["placement"] != nil || got.X != 30 {
		t.Fatalf("a kept over its old partner b: %v stored %v", res, got)
	}
	// Onto c, which it never overlapped, it is a new overlap: a moves clear.
	res, got := move(a, 980)
	if res["placement"] != "moved" || got.Intersects(f.board.Objects()[c].Frame) {
		t.Fatalf("a over the new c: %v stored %v", res, got)
	}
}

func TestBatchSnapshotsOverlapsOnlyForPlacement(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", note(0, map[string]any{"key": "edited", "markdown": "original"})))
	var neighbors [24]string
	for i := range neighbors {
		neighbors[i] = idOf(f.result("object.create", note(300*float64(i+1), map[string]any{"markdown": "neighbor"})))
	}

	update := func(markdown string) map[string]any {
		return map[string]any{"method": "object.update", "params": map[string]any{
			"id": id, "props": map[string]any{"markdown": markdown},
		}}
	}
	edit := 0
	allocs := func() float64 {
		return testing.AllocsPerRun(10, func() {
			edit++
			f.result("object.batch", map[string]any{"ops": []any{update([]string{"even", "odd"}[edit%2])}})
		})
	}
	spread := allocs()
	for _, other := range neighbors {
		f.result("object.update", map[string]any{"id": other, "frame": map[string]any{"x": 50.0}, "overlap": "allow"})
	}
	// The same writes must not pay for enumerating the hundreds of pairs on the crowded board.
	if crowded := allocs(); crowded > spread+32 {
		t.Fatalf("content-only batch allocs/op: %.0f with overlaps, %.0f without", crowded, spread)
	}

	want := model.Frame{X: 30, W: 200, H: 100}
	batch := f.result("object.batch", map[string]any{"ops": []any{
		update("mixed"),
		map[string]any{"method": "object.upsert", "params": map[string]any{
			"key": "edited", "type": "note", "props": map[string]any{"markdown": "mixed"}, "frame": want.JSON(),
		}},
	}})
	moved := batch["results"].([]any)[1].(map[string]any)
	if got := f.board.Objects()[id].Frame; got != want || frameAt(moved) != want || moved["placement"] != nil {
		t.Fatalf("move over old partners: stored %v, result %v, want %v without relocation", got, moved, want)
	}
}
