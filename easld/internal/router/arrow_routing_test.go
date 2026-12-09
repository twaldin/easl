package router

import (
	"fmt"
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
	labels, _ := a.b.LabelSizes()
	drawn := route.Geometry{Objects: a.b.Objects(), LabelSizes: labels, Settled: a.last}.DrawnRouting(nil)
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
	labels, _ := a.b.LabelSizes()
	want := route.Geometry{Objects: a.b.Objects(), LabelSizes: labels, Settled: a.last}.DrawnRouting(nil)
	if got := a.b.Settled(); !exact(got, want) {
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

// A read only keeps a routing that routing again gives back. An `avoid` arrow from a tile back to
// itself, created in a batch, routes to a dot when the batch reports it and around the tile the
// next time: a read that kept the batch's routing would report the dot.
func TestAReadKeepsNoRoutingThatRoutingAgainChanges(t *testing.T) {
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
	reply := r.HandleConn(map[string]any{"id": "r", "method": method, "params": params}, &conn{}).(map[string]any)
	if reply["ok"] != true {
		tb.Fatalf("%s: %v", method, reply["error"])
	}
	return reply["result"].(map[string]any)
}

// BenchmarkBoardGetArrows reads a 600-object board with 40 arrows: unchanged, and after moving a
// tile an `avoid` arrow is bound to.
func BenchmarkBoardGetArrows(b *testing.B) {
	objects := arrowBoardObjects(1, 550, 40)
	r, bd := openArrowBoard(b, objects)
	get := map[string]any{"board": bd.ID()}
	callOK(b, r, "board.get", get)
	b.Run("unchanged", func(b *testing.B) {
		for b.Loop() {
			callOK(b, r, "board.get", get)
		}
	})
	b.Run("move", func(b *testing.B) {
		var tile model.Object
		for _, o := range objects {
			if o.Type == model.Arrow && o.Props["route"] == "avoid" {
				tile = bd.Objects()[o.Props["from"].(map[string]any)["object"].(string)]
				break
			}
		}
		step := 40.0
		for b.Loop() {
			step = -step
			tile.Frame.X += step
			callOK(b, r, "object.update", map[string]any{"id": tile.ID, "frame": tile.Frame.JSON()})
			callOK(b, r, "board.get", get)
		}
	})
}
