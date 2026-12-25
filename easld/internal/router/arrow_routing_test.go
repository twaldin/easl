package router

import (
	"fmt"
	"math"
	"math/rand/v2"
	"os"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// arrowBoardObjects is a seeded board of `tiles` notes, code tiles and filled and unfilled shapes
// laid out in loose rows, groups around a few neighbours (half of them flowing down), an archived
// question, and `arrows` arrows between nearby tiles: of every route style, half of them
// captioned, some with a free end or bound to code lines, one bound to another arrow and one to
// the question.
func arrowBoardObjects(seed uint64, tiles, arrows int) []model.Object {
	rng := rand.New(rand.NewPCG(seed, seed))
	at := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	var objects []model.Object
	add := func(typ model.ObjectType, frame model.Frame, props map[string]any) string {
		id := fmt.Sprintf("obj_%04d", len(objects))
		objects = append(objects, model.Object{ID: id, Type: typ, Frame: frame, Z: float64(len(objects)), Rev: 1,
			CreatedBy: model.Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at, ContentUpdatedAt: at, Props: props})
		return id
	}
	const columns = 24
	for i := range tiles {
		frame := model.Frame{
			X: float64(i%columns*520 + rng.IntN(80)), Y: float64(i/columns*420 + rng.IntN(60)),
			W: float64(200 + rng.IntN(240)), H: float64(120 + rng.IntN(220)),
		}
		switch k := rng.IntN(10); {
		case k < 6:
			add(model.Note, frame, map[string]any{"markdown": fmt.Sprintf("note %d", i)})
		case k < 8:
			add(model.Code, frame, map[string]any{"path": fmt.Sprintf("src/file%d.go", i)})
		case k < 9:
			add(model.Shape, frame, map[string]any{"kind": "rect", "fill": "solid"})
		default:
			add(model.Shape, frame, map[string]any{"kind": "ellipse"})
		}
	}
	for g := range tiles / 60 {
		start := rng.IntN(tiles - columns - 1)
		members := []any{}
		var union model.Frame
		for i, m := range []int{start, start + 1, start + columns} {
			members = append(members, objects[m].ID)
			f := objects[m].Frame
			if i == 0 {
				union = f
				continue
			}
			x0, y0 := min(union.X, f.X), min(union.Y, f.Y)
			union = model.Frame{X: x0, Y: y0, W: max(union.X+union.W, f.X+f.W) - x0, H: max(union.Y+union.H, f.Y+f.H) - y0}
		}
		props := map[string]any{"members": members, "title": fmt.Sprintf("group %d", g)}
		if g%2 == 0 {
			props["flow"] = "down"
		}
		add(model.Group, model.Frame{X: union.X - 24, Y: union.Y - 56, W: union.W + 48, H: union.H + 80}, props)
	}
	// An archived question to bind an arrow to (routing leaves that arrow out).
	question := add(model.Question, model.Frame{X: -600, Y: 0, W: 460, H: 148},
		questionProps(map[string]any{"status": "answered", "answer": map[string]any{"option": "a"}, "archived": true}))
	styles := []string{"avoid", "avoid", "straight", "orthogonal"}
	var first string
	for a := range arrows {
		from := rng.IntN(tiles)
		to := from + 1 + rng.IntN(3)
		if rng.IntN(2) == 0 {
			to = from + columns*(1+rng.IntN(2)) + rng.IntN(3) - 1
		}
		if to = min(max(to, 0), tiles-1); to == from {
			to = (from + 1) % tiles
		}
		props := map[string]any{"from": map[string]any{"object": objects[from].ID}, "to": map[string]any{"object": objects[to].ID}}
		if style := styles[a%len(styles)]; style != "straight" {
			props["route"] = style
		}
		if a%2 == 0 {
			props["label"] = fmt.Sprintf("calls %d", a)
		}
		switch {
		case a == arrows-1:
			props["to"] = map[string]any{"object": question}
		case a == arrows-2:
			props["to"] = map[string]any{"object": first}
		case a%7 == 3:
			props["to"] = map[string]any{"point": []any{objects[to].Frame.X - 60, objects[to].Frame.Y + 30}}
		case a%11 == 5 && objects[from].Type == model.Code:
			props["from"] = map[string]any{"object": objects[from].ID, "lines": map[string]any{"start": 3.0, "end": 4.0}}
		}
		id := add(model.Arrow, model.Frame{}, props)
		if first == "" {
			first = id
		}
	}
	return objects
}

// afresh checks a board's arrow reads against routing the board afresh on every read: last is
// the routing the reads so far settled on, as routing afresh gives it.
type afresh struct {
	t    *testing.T
	r    *Router
	b    *board.Board
	last *route.Result
}

// next is what a read of the arrows `ids` reports routing the board afresh from the last read
// (Board.ArrowPaths): the drawing layer's routing, and the board's routing for the arrows that
// leaves out. That routing becomes the last. The registry must be locked.
func (a *afresh) next(ids []string) map[string][]route.Point {
	labels, _ := a.b.LabelSizes(a.b.Texts)
	drawn := route.Geometry{Objects: a.b.Objects(), LabelSizes: labels, Settled: a.last}.SettledRouting(nil)
	paths := map[string][]route.Point{}
	var missing []string
	for _, id := range ids {
		if path, ok := drawn.DrawnPath(id); ok && len(path) >= 2 {
			paths[id] = path
		} else {
			missing = append(missing, id)
		}
	}
	if len(missing) > 0 {
		for id, path := range (route.Geometry{Objects: a.b.Objects(), Settled: drawn}).Routes(nil, missing) {
			paths[id] = path
		}
	}
	a.last = drawn
	return paths
}

// read reads the board's arrows as board.get does (none routed on a board without arrows), then
// its routing as layout.check does, and checks each against routing afresh, to the bit.
func (a *afresh) read(when string) {
	a.t.Helper()
	a.r.reg.Mu.Lock()
	defer a.r.reg.Mu.Unlock()
	var ids []string
	for id, o := range a.b.Objects() {
		if o.Type == model.Arrow {
			ids = append(ids, id)
		}
	}
	slices.Sort(ids)
	if len(ids) > 0 {
		if got, want := a.b.ArrowPaths(ids), a.next(ids); !exact(got, want) {
			a.t.Fatalf("%s: arrow paths %v, routing afresh %v", when, got, want)
		}
	}
	labels, _ := a.b.LabelSizes(a.b.Texts)
	want := route.Geometry{Objects: a.b.Objects(), LabelSizes: labels, Settled: a.last}.SettledRouting(nil)
	if got := a.b.Settled(labels); !exact(got.Paths, want.Paths) || !exact(got.Labels, want.Labels) || !got.Steady(want) {
		a.t.Fatalf("%s: settled routing differs from routing afresh", when)
	}
	a.last = want
}

// exact: the same to the bit, the sign of zero included (fmt prints every float exactly, and
// maps in key order).
func exact(a, b any) bool { return fmt.Sprint(a) == fmt.Sprint(b) }

// widerTexts measures as texts does, captions 12 points wider (as a client attaching might).
type widerTexts struct{ texts measure.Texts }

func (w widerTexts) MeasureText(items []measure.TextItem) []measure.TextSize {
	sizes := w.texts.MeasureText(items)
	for i := range sizes {
		sizes[i].W += 12
	}
	return sizes
}

// Every read of a board's arrows (board.get's paths, layout.check's routing) is what routing the
// board afresh on every read gives: while it stands unchanged, after a tile arrows are bound to
// moves and grows or goes, after a tile beside their lines that none is bound to goes, and after
// their captions measure differently.
func TestArrowReadsAreWhatRoutingAfreshOnEveryReadGives(t *testing.T) {
	for seed := range uint64(2) {
		objects := arrowBoardObjects(seed, 90, 16)
		r, b := openArrowBoard(t, objects)
		var bound []string
		ends := map[string]bool{}
		for _, o := range objects {
			if o.Type == model.Arrow {
				from, _ := o.Props["from"].(map[string]any)["object"].(string)
				to, _ := o.Props["to"].(map[string]any)["object"].(string)
				ends[from], ends[to] = true, true
				if o.Props["route"] == "avoid" {
					bound = append(bound, from)
				}
			}
		}
		a := &afresh{t: t, r: r, b: b}
		edit := func(method string, params map[string]any) {
			callOK(t, r, method, params)
			for i := range 3 {
				a.read(fmt.Sprintf("seed %d, read %d after %s %v", seed, i+1, method, params))
			}
		}
		for i := range 3 {
			a.read(fmt.Sprintf("seed %d, read %d", seed, i+1))
		}
		r.reg.Mu.Lock()
		frame := b.Objects()[bound[0]].Frame
		r.reg.Mu.Unlock()
		frame.X += 30
		frame.H += 40
		edit("object.update", map[string]any{"id": bound[0], "frame": frame.JSON()})
		edit("object.delete", map[string]any{"id": bound[1]})
		var beside string
		for _, o := range objects {
			if o.Type != model.Note || ends[o.ID] {
				continue
			}
			for _, path := range a.last.Paths {
				near := route.Bounds(path)
				if (model.Frame{X: near.X - 60, Y: near.Y - 60, W: near.W + 120, H: near.H + 120}).Intersects(o.Frame) {
					beside = o.ID
				}
			}
			if beside != "" {
				break
			}
		}
		edit("object.delete", map[string]any{"id": beside})
		r.reg.Mu.Lock()
		b.Texts = widerTexts{b.Texts}
		r.reg.Mu.Unlock()
		for i := range 3 {
			a.read(fmt.Sprintf("seed %d, read %d with wider captions", seed, i+1))
		}
	}
}

// Arrows are only told of as routing again would leave them. An `avoid` arrow from a tile back to
// itself, created in a batch, first routes to a dot and then around the tile: the batch reports it
// around the tile, and so does every read.
func TestNoRoutingThatRoutingAgainChangesIsReported(t *testing.T) {
	at := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	var notes []model.Object
	for i, frame := range []model.Frame{{X: 50, Y: 300, W: 20, H: 50}, {X: 100, Y: 350, W: 140, H: 20}} {
		notes = append(notes, model.Object{ID: fmt.Sprintf("obj_note%d", i), Type: model.Note, Frame: frame, Z: float64(i), Rev: 1,
			CreatedBy: model.Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at, ContentUpdatedAt: at, Props: map[string]any{"markdown": "note"}})
	}
	r, b := openArrowBoard(t, notes)
	a := &afresh{t: t, r: r, b: b}
	for i := range 2 {
		a.read(fmt.Sprintf("read %d of the notes", i+1))
	}
	loop := map[string]any{"from": map[string]any{"object": notes[0].ID}, "to": map[string]any{"object": notes[0].ID}, "route": "avoid"}
	result := callOK(t, r, "object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.create", "params": map[string]any{"type": "arrow", "props": loop}},
	}})
	reported := result["results"].([]any)[0].(map[string]any)["object"].(map[string]any)
	if frame := reported["frame"].(map[string]any); frame["w"].(float64) < 1 || frame["h"].(float64) < 1 {
		t.Fatalf("the batch reported the arrow as a dot: %v", frame)
	}
	id := reported["id"].(string)
	r.reg.Mu.Lock()
	want := a.next([]string{id})[id]
	r.reg.Mu.Unlock()
	if !exact(reported["frame"], route.Bounds(want).JSON()) {
		t.Fatalf("the batch reported the arrow at %v, routing afresh %v", reported["frame"], want)
	}
	for i := range 3 {
		a.read(fmt.Sprintf("read %d after the batch", i+1))
	}
}

// graphKnowledge is a knowledge graph of nodes f and g, f at `level` and g at level 1, as a
// caller gives it.
func graphKnowledge(level float64) map[string]any {
	return map[string]any{
		"nodes": []any{graphNode("f", "f", map[string]any{"level": level}), graphNode("g", "g", map[string]any{"level": 1.0})},
		"edges": []any{map[string]any{"from": "f", "to": "g"}},
	}
}

// everyEndBoard is arrowBoardObjects with a terminal, a page and an html tile (routing reads only
// their type and frame), a solid shape between the terminal and the page, a code tile and a
// knowledge-graph diagram arrows end in a line and a node of, and a group around the terminal
// and the html tile, with arrows bound to each, one with a free end.
func everyEndBoard(t *testing.T) []model.Object {
	knowledge, problem := graphOf(map[string]any{"knowledge": graphKnowledge(0)})
	if problem != "" {
		t.Fatal(problem)
	}
	objects := arrowBoardObjects(0, 90, 16)
	at := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	add := func(id string, typ model.ObjectType, frame model.Frame, props map[string]any) {
		objects = append(objects, model.Object{ID: id, Type: typ, Frame: frame, Z: float64(len(objects)), Rev: 1,
			CreatedBy: model.Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at, ContentUpdatedAt: at, Props: props})
	}
	add("obj_term", model.Terminal, model.Frame{X: -2400, Y: 600, W: 600, H: 400}, map[string]any{"title": "agent"})
	add("obj_wall", model.Shape, model.Frame{X: -1700, Y: 650, W: 300, H: 300}, map[string]any{"kind": "rect", "fill": "solid"})
	add("obj_page", model.Browser, model.Frame{X: -1200, Y: 600, W: 600, H: 400}, map[string]any{"url": "https://example.com/1"})
	add("obj_html", model.HTML, model.Frame{X: -2400, Y: 1300, W: 400, H: 300}, map[string]any{"html": "<p>1</p>"})
	add("obj_code", model.Code, model.Frame{X: -1200, Y: 1300, W: 500, H: 400}, map[string]any{"path": "src/a.go"})
	add("obj_diagram", model.Diagram, model.Frame{X: -600, Y: 1300, W: 400, H: 300}, map[string]any{"kind": "graph", "knowledge": knowledge})
	add("obj_group", model.Group, model.Frame{X: -2424, Y: 544, W: 648, H: 1080}, map[string]any{"members": []any{"obj_term", "obj_html"}, "title": "agents"})
	add("obj_tp", model.Arrow, model.Frame{}, map[string]any{"from": map[string]any{"object": "obj_term"}, "to": map[string]any{"object": "obj_page"}, "route": "avoid", "label": "drives"})
	add("obj_hc", model.Arrow, model.Frame{}, map[string]any{"from": map[string]any{"object": "obj_html"},
		"to": map[string]any{"object": "obj_code", "lines": map[string]any{"start": 3.0, "end": 4.0}}, "route": "orthogonal"})
	add("obj_pd", model.Arrow, model.Frame{}, map[string]any{"from": map[string]any{"object": "obj_page"}, "to": map[string]any{"object": "obj_diagram", "node": "f"}})
	add("obj_tf", model.Arrow, model.Frame{}, map[string]any{"from": map[string]any{"object": "obj_term"}, "to": map[string]any{"point": []any{-2600.0, 0.0}}})
	return objects
}

// steadyRouting is the board's routing once reads keep it (Board.Settled gives it back without
// routing again); it fails t when they don't.
func (a *afresh) steadyRouting(when string) *route.Result {
	a.t.Helper()
	a.r.reg.Mu.Lock()
	defer a.r.reg.Mu.Unlock()
	labels, _ := a.b.LabelSizes(a.b.Texts)
	kept := a.b.Settled(labels)
	if a.b.Settled(labels) != kept {
		a.t.Fatalf("%s: reads route the board again", when)
	}
	return kept
}

// An edit to what routing reads nothing of (a terminal's agent state or title, a note's text, a
// page's url or title, an html tile's page, stacking, an undo or redo of one) keeps the board's
// routing: board.get after it routes nothing again, and its reads are what routing the board
// afresh on every read gives, to the bit.
func TestEditsRoutingReadsNothingOfKeepTheRouting(t *testing.T) {
	objects := everyEndBoard(t)
	r, b := openArrowBoard(t, objects)
	var note string
	for _, o := range objects {
		if o.Type == model.Note {
			note = o.ID
			break
		}
	}
	a := &afresh{t: t, r: r, b: b}
	for i := range 3 {
		a.read(fmt.Sprintf("read %d", i+1))
	}
	kept := a.steadyRouting("the board as loaded")
	call := func(method string, params map[string]any) func() {
		return func() { callOK(t, r, method, params) }
	}
	for _, e := range []struct {
		name string
		edit func()
	}{
		{"the terminal's agent reports working", call("agent.report", map[string]any{"tile": "obj_term", "kind": "omp", "state": "working"})},
		{"the terminal's agent reports idle", call("agent.report", map[string]any{"tile": "obj_term", "kind": "omp", "state": "idle"})},
		{"the terminal's title", call("object.update", map[string]any{"id": "obj_term", "props": map[string]any{"title": "build"}})},
		{"the terminal's title as the app keeps it", func() {
			r.reg.Mu.Lock()
			defer r.reg.Mu.Unlock()
			if err := b.WriteBookkeeping("obj_term", map[string]any{"title": "build 2"}); err != nil {
				t.Fatal(err)
			}
		}},
		{"a note's text", call("object.update", map[string]any{"id": note, "props": map[string]any{"markdown": "edited"}, "viewer": testViewer, "step": 1.0})},
		{"the undo of the note's text", call("board.undo", map[string]any{"viewer": testViewer, "step": 1.0})},
		{"the redo of the note's text", call("board.redo", map[string]any{"viewer": testViewer, "step": 1.0})},
		{"the page's url", call("object.update", map[string]any{"id": "obj_page", "props": map[string]any{"url": "https://example.com/2"}})},
		{"the page's title", call("object.update", map[string]any{"id": "obj_page", "props": map[string]any{"title": "Example"}})},
		{"the html tile's page", call("object.update", map[string]any{"id": "obj_html", "props": map[string]any{"html": "<p>2</p>"}})},
		{"the terminal's z", call("object.update", map[string]any{"id": "obj_term", "z": 1000.0})},
	} {
		e.edit()
		for i := range 2 {
			a.read(fmt.Sprintf("read %d after %s", i+1, e.name))
			callOK(t, r, "board.get", map[string]any{"board": b.ID()})
		}
		if a.steadyRouting(e.name) != kept {
			t.Fatalf("%s routed the board again", e.name)
		}
	}
}

// Every edit to what routing reads routes the board again on the next read, which is what routing
// the board afresh on every read gives, to the bit: a create, a delete, a move (to -0 from +0
// too), an arrow's route, caption, colour or free end (to -0 from +0), a group's title, padding,
// flow or members, a shape's kind or fill, a code tile's range, zoom or caption and a diagram's
// zoom or node level (each moving the end of an arrow bound to a line or node), a question
// archived or brought back, an undo or redo of a move, and a batch rolled back.
func TestEditsRoutingReadsRouteTheBoardAgain(t *testing.T) {
	objects := everyEndBoard(t)
	r, b := openArrowBoard(t, objects)
	var question, note string
	ends := map[string]bool{}
	for _, o := range objects {
		if o.Type == model.Arrow {
			from, _ := o.Props["from"].(map[string]any)["object"].(string)
			to, _ := o.Props["to"].(map[string]any)["object"].(string)
			ends[from], ends[to] = true, true
		}
	}
	for _, o := range objects {
		switch {
		case o.Type == model.Question:
			question = o.ID
		case o.Type == model.Note && !ends[o.ID] && note == "":
			note = o.ID
		}
	}
	a := &afresh{t: t, r: r, b: b}
	for i := range 3 {
		a.read(fmt.Sprintf("read %d", i+1))
	}
	call := func(method string, params map[string]any) func() {
		return func() { callOK(t, r, method, params) }
	}
	update := func(id string, params map[string]any) func() {
		params["id"] = id
		return call("object.update", params)
	}
	props := func(id string, props map[string]any) func() { return update(id, map[string]any{"props": props}) }
	page := func(x float64) map[string]any { return map[string]any{"x": x, "y": 600.0, "w": 600.0, "h": 400.0} }
	free := func(y float64) map[string]any {
		return map[string]any{"to": map[string]any{"point": []any{-2600.0, y}}}
	}
	negZero := math.Copysign(0, -1)
	// moved is the arrow whose end each edit to a code tile or diagram moves: its `to`, bound to
	// a line or node of it.
	moved := map[string]string{
		"the code tile's range": "obj_hc", "the code tile's zoom": "obj_hc", "the code tile's caption": "obj_hc",
		"the diagram's zoom": "obj_pd", "a diagram node's level": "obj_pd",
	}
	for _, e := range []struct {
		name string
		edit func()
	}{
		{"a note created", call("object.create", map[string]any{"type": "note", "frame": map[string]any{"x": -1700.0, "y": 1100.0, "w": 200.0, "h": 120.0}, "props": map[string]any{"markdown": "new"}})},
		{"a note deleted", call("object.delete", map[string]any{"id": note})},
		{"the page moved", update("obj_page", map[string]any{"frame": page(-1170)})},
		{"the page moved to x +0", update("obj_page", map[string]any{"frame": page(0)})},
		{"the page moved to x -0", update("obj_page", map[string]any{"frame": page(negZero)})},
		{"the page moved back, as a viewer's step", update("obj_page", map[string]any{"frame": page(-1200), "viewer": testViewer, "step": 1.0})},
		{"the move undone", call("board.undo", map[string]any{"viewer": testViewer, "step": 1.0})},
		{"the move redone", call("board.redo", map[string]any{"viewer": testViewer, "step": 1.0})},
		{"an arrow's route", props("obj_tp", map[string]any{"route": "orthogonal"})},
		{"an arrow's label", props("obj_tp", map[string]any{"label": "steers"})},
		{"an arrow's colour", props("obj_tp", map[string]any{"color": "red"})},
		{"an arrow's free end", props("obj_tf", free(10))},
		{"an arrow's free end at y +0", props("obj_tf", free(0))},
		{"an arrow's free end at y -0", props("obj_tf", free(negZero))},
		{"the group's title", props("obj_group", map[string]any{"title": "crew"})},
		{"the group's padding", props("obj_group", map[string]any{"padding": 40.0})},
		{"the group's flow", props("obj_group", map[string]any{"flow": "down"})},
		{"the group's members", props("obj_group", map[string]any{"members": []any{"obj_term"}})},
		{"the shape's kind", props("obj_wall", map[string]any{"kind": "ellipse"})},
		{"the shape's fill", props("obj_wall", map[string]any{"fill": "none"})},
		{"the code tile's range", props("obj_code", map[string]any{"range": map[string]any{"start": 40.0, "end": 44.0}})},
		{"the code tile's zoom", props("obj_code", map[string]any{"zoom": 2.0})},
		{"the code tile's caption", props("obj_code", map[string]any{"caption": "why"})},
		{"the diagram's zoom", props("obj_diagram", map[string]any{"zoom": 2.0})},
		{"a diagram node's level", props("obj_diagram", map[string]any{"knowledge": graphKnowledge(2)})},
		{"the question brought back", props(question, map[string]any{"archived": false})},
		{"the question archived", props(question, map[string]any{"archived": true})},
		{"a batch rolled back", func() {
			reply := r.HandleConn(map[string]any{"id": "r", "method": "object.batch", "params": map[string]any{"ops": []any{
				map[string]any{"method": "object.update", "params": map[string]any{"id": "obj_page", "frame": page(-1000)}},
				map[string]any{"method": "object.delete", "params": map[string]any{"id": "obj_gone"}},
			}}}, &conn{}).(map[string]any)
			if reply["ok"] == true {
				t.Fatalf("the batch deleting a missing object went through: %v", reply)
			}
		}},
	} {
		kept := a.steadyRouting("before " + e.name)
		was := a.last.Paths[moved[e.name]]
		e.edit()
		for i := range 2 {
			a.read(fmt.Sprintf("read %d after %s", i+1, e.name))
		}
		if a.steadyRouting("after "+e.name) == kept {
			t.Fatalf("%s kept the routing from before it", e.name)
		}
		if id := moved[e.name]; id != "" {
			now := a.last.Paths[id]
			if len(was) < 2 || len(now) < 2 || exact(now[len(now)-1], was[len(was)-1]) {
				t.Fatalf("%s left the end of arrow %s at %v, where it was (%v before)", e.name, id, now, was)
			}
		}
	}
}

// openArrowBoard is a router with a board of `objects` open, loaded from its file as easld
// loads it.
func openArrowBoard(tb testing.TB, objects []model.Object) (*Router, *board.Board) {
	tb.Helper()
	dir := tb.TempDir()
	root := filepath.Join(dir, "root")
	if err := os.MkdirAll(root, 0o755); err != nil {
		tb.Fatal(err)
	}
	reg := board.NewRegistry(filepath.Join(dir, "boards"), time.Hour, "")
	r := New(reg)
	format := store.Format
	id := store.PathID(root)
	tb.Cleanup(func() { reg.Store.Cancel(id) }) // no pending save of a seeded board outlives the test
	data, err := (&store.Snapshot{Format: &format, ID: id, Root: root, Revision: 1, Objects: objects}).Encode()
	if err != nil {
		tb.Fatal(err)
	}
	if err := os.WriteFile(reg.Store.Path(id), data, 0o644); err != nil {
		tb.Fatal(err)
	}
	reg.Mu.Lock()
	b, err := reg.Open(root)
	reg.Mu.Unlock()
	if err != nil {
		tb.Fatal(err)
	}
	return r, b
}

func callOK(tb testing.TB, r *Router, method string, params map[string]any) map[string]any {
	reply := decoded(r.HandleConn(map[string]any{"id": "r", "method": method, "params": params}, &conn{}).(map[string]any))
	if reply["ok"] != true {
		tb.Fatalf("%s: %v", method, reply["error"])
	}
	return reply["result"].(map[string]any)
}

// readBoard is a board.get as the server answers one: the reply, encoded as the line a viewer
// reads.
func readBoard(b *testing.B, r *Router, get map[string]any) {
	b.Helper()
	reply := r.HandleConn(map[string]any{"id": "r", "method": "board.get", "params": get}, &conn{})
	if _, err := swiftjson.Encode(reply, false, true); err != nil {
		b.Fatal(err)
	}
}

// BenchmarkBoardGetArrows reads boards of 100, 200, 300 and 600 objects, one in 15 an arrow:
// unchanged, after moving a tile an `avoid` arrow is bound to, and after editing the text of a
// note an arrow is bound to (props, which routing reads nothing of). Each starts timing on a
// settled board, so its first read routes no more than the rest.
func BenchmarkBoardGetArrows(b *testing.B) {
	for _, size := range []struct{ tiles, arrows int }{{92, 6}, {183, 13}, {275, 20}, {550, 40}} {
		objects := arrowBoardObjects(1, size.tiles, size.arrows)
		b.Run(fmt.Sprintf("objects=%d", len(objects)), func(b *testing.B) {
			r, bd := openArrowBoard(b, objects)
			get := map[string]any{"board": bd.ID()}
			// settle reads the board until reads keep its routing, then once more, which keeps the
			// routing of the arrows it leaves out.
			settle := func(b *testing.B) {
				b.Helper()
				for range 10 {
					callOK(b, r, "board.get", get)
					r.reg.Mu.Lock()
					labels, _ := bd.LabelSizes(bd.Texts)
					kept := bd.Settled(labels)
					steady := bd.Settled(labels) == kept
					r.reg.Mu.Unlock()
					if steady {
						callOK(b, r, "board.get", get)
						return
					}
				}
				b.Fatal("reads never keep the board's routing")
			}
			var tile, note model.Object
			stored := bd.Objects()
			for _, o := range objects {
				if o.Type != model.Arrow {
					continue
				}
				from := stored[o.Props["from"].(map[string]any)["object"].(string)]
				if tile.ID == "" && o.Props["route"] == "avoid" {
					tile = from
				}
				if note.ID == "" && from.Type == model.Note {
					note = from
				}
			}
			b.Run("unchanged", func(b *testing.B) {
				settle(b)
				for b.Loop() {
					readBoard(b, r, get)
				}
			})
			b.Run("move", func(b *testing.B) {
				settle(b)
				step := 40.0
				for b.Loop() {
					step = -step
					tile.Frame.X += step
					callOK(b, r, "object.update", map[string]any{"id": tile.ID, "frame": tile.Frame.JSON()})
					readBoard(b, r, get)
				}
			})
			b.Run("props", func(b *testing.B) {
				settle(b)
				edits := 0
				for b.Loop() {
					edits++
					callOK(b, r, "object.update", map[string]any{"id": note.ID, "props": map[string]any{"markdown": fmt.Sprintf("note %d", edits)}})
					readBoard(b, r, get)
				}
			})
		})
	}
}
