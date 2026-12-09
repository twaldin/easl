package router

import (
	"fmt"
	"math"
	"slices"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
)

// BenchmarkCreateOnTakenSpot is an agent's write of a note at a spot a tile already takes, on
// boards of 100, 200 and 600 objects: moved to the nearest clear spot, then deleted again. One
// create on its own, and one batch of four (each settled after the batch).
func BenchmarkCreateOnTakenSpot(b *testing.B) {
	for _, size := range []struct{ tiles, arrows int }{{92, 6}, {183, 13}, {550, 40}} {
		objects := arrowBoardObjects(1, size.tiles, size.arrows)
		b.Run(fmt.Sprintf("objects=%d", len(objects)), func(b *testing.B) {
			r, bd := openArrowBoard(b, objects)
			var spots []map[string]any
			for _, o := range objects {
				if o.Type == model.Note || o.Type == model.Code {
					spots = append(spots, model.Frame{X: o.Frame.X + 10, Y: o.Frame.Y + 10, W: 300, H: 200}.JSON())
				}
			}
			spots = spots[:16]
			create := func(i int) map[string]any {
				return map[string]any{"board": bd.ID(), "type": "note", "props": map[string]any{"markdown": "finding"}, "frame": spots[i%len(spots)]}
			}
			if moved := callOK(b, r, "object.create", create(0)); moved["placement"] != "moved" {
				b.Fatalf("create on a taken spot = %v", moved)
			} else {
				callOK(b, r, "object.delete", map[string]any{"id": idOf(moved)})
			}
			b.Run("create", func(b *testing.B) {
				b.ReportAllocs()
				i := 0
				for b.Loop() {
					created := callOK(b, r, "object.create", create(i))
					callOK(b, r, "object.delete", map[string]any{"id": idOf(created)})
					i++
				}
			})
			b.Run("batch", func(b *testing.B) {
				b.ReportAllocs()
				i := 0
				for b.Loop() {
					var ops []any
					for range 4 {
						ops = append(ops, map[string]any{"method": "object.create", "params": create(i)})
						i++
					}
					results := callOK(b, r, "object.batch", map[string]any{"board": bd.ID(), "ops": ops})["results"].([]any)
					for _, res := range results {
						callOK(b, r, "object.delete", map[string]any{"id": idOf(res.(map[string]any))})
					}
				}
			})
		})
	}
}

// A write onto a taken spot of a 200-object board moves to the nearest origin clear of every
// blocker (on a tie, the smaller Y, then X), and a batch's moved creates end clear of the board
// and of each other.
func TestCreateOnTakenSpotOfALargeBoard(t *testing.T) {
	objects := arrowBoardObjects(4, 183, 13)
	r, bd := openArrowBoard(t, objects)
	stored := bd.Objects()
	blockers := func(ignoring string) []model.Frame {
		var out []model.Frame
		for _, o := range bd.Objects() {
			if o.ID != ignoring && route.CountsForOverlaps(o) {
				out = append(out, o.Frame)
			}
		}
		return out
	}
	ids := make([]string, 0, len(stored))
	for id, o := range stored {
		if o.Type == model.Note || o.Type == model.Code {
			ids = append(ids, id)
		}
	}
	slices.Sort(ids)
	for _, id := range ids[:24] {
		spot := stored[id].Frame
		requested := model.Frame{X: spot.X + 17, Y: spot.Y + 9, W: 280, H: 160}
		created := callOK(t, r, "object.create", map[string]any{"board": bd.ID(), "type": "note", "props": map[string]any{"markdown": "x"}, "frame": requested.JSON()})
		got := frameAt(created)
		if created["placement"] != "moved" {
			t.Fatalf("create on %s kept %v", id, got)
		}
		for _, f := range blockers(idOf(created)) {
			if got.Intersects(f) {
				t.Fatalf("create on %s moved to %v, onto %v", id, got, f)
			}
		}
		if nearer := nearerClearSlot(requested, got, blockers(idOf(created))); nearer != nil {
			t.Fatalf("create on %s moved to %v, but %v is clear and no farther", id, got, *nearer)
		}
		callOK(t, r, "object.delete", map[string]any{"id": idOf(created)})
	}
	var ops []any
	for _, id := range ids[:6] {
		spot := stored[id].Frame
		ops = append(ops, map[string]any{"method": "object.create", "params": map[string]any{"type": "note", "props": map[string]any{"markdown": id},
			"frame": model.Frame{X: spot.X + 5, Y: spot.Y + 5, W: 240, H: 120}.JSON()}})
	}
	results := callOK(t, r, "object.batch", map[string]any{"board": bd.ID(), "ops": ops})["results"].([]any)
	var placed []string
	for i, res := range results {
		res := res.(map[string]any)
		if res["placement"] != "moved" {
			t.Fatalf("batch create %d kept %v", i, frameAt(res))
		}
		placed = append(placed, idOf(res))
	}
	for _, id := range placed {
		got := bd.Objects()[id].Frame
		for _, f := range blockers(id) {
			if got.Intersects(f) {
				t.Fatalf("batch create %s at %v overlaps %v (%s)", id, got, f, strings.Join(placed, ","))
			}
		}
	}
}

// A tile translated past the float range, then stacked from there, keeps the X the layout
// computed (+Inf, then NaN) though both calls answer an encoding error. A create onto a taken
// spot moves beside the tile it hit, every time, not to a slot at that NaN edge.
func TestCreateOnTakenSpotBesideAnOverflowedTile(t *testing.T) {
	f := newFixture(t)
	unit := func(x, y float64) map[string]any {
		return map[string]any{"type": "note", "props": map[string]any{"markdown": "n"}, "frame": map[string]any{"x": x, "y": y, "w": 1.0, "h": 1.0}}
	}
	f.result("object.create", unit(0, 0))
	far := idOf(f.result("object.create", unit(math.MaxFloat64, 100)))
	f.call("layout.translate", map[string]any{"ids": []any{far}, "dx": math.MaxFloat64, "dy": 0.0})
	f.call("layout.stack", map[string]any{"ids": []any{far}, "origin": map[string]any{"x": 0.0, "y": 100.0}})
	if x := f.board.Objects()[far].Frame.X; !math.IsNaN(x) {
		t.Fatalf("the overflowed tile is at x %v, not NaN", x)
	}
	for range 8 {
		created := f.result("object.create", unit(0, 0))
		if created["placement"] != "moved" || frameAt(created) != (model.Frame{Y: -1, W: 1, H: 1}) {
			t.Fatalf("create onto the tile at the origin = %v", created)
		}
		f.result("object.delete", map[string]any{"id": idOf(created)})
	}
}

// nearerClearSlot is a candidate origin (requested's, or a blocker's edge) clear of blocked and
// nearer requested than got, or as near with a smaller Y, then X; nil when there is none.
func nearerClearSlot(requested, got model.Frame, blocked []model.Frame) *model.Frame {
	xs := []float64{requested.X}
	ys := []float64{requested.Y}
	for _, o := range blocked {
		xs = append(xs, o.MaxX(), o.X-requested.W)
		ys = append(ys, o.MaxY(), o.Y-requested.H)
	}
	gotD := dist(got, requested)
	for _, x := range xs {
		for _, y := range ys {
			slot := model.Frame{X: x, Y: y, W: requested.W, H: requested.H}
			d := dist(slot, requested)
			if d > gotD || (d == gotD && (y > got.Y || (y == got.Y && x >= got.X))) {
				continue
			}
			clear := true
			for _, o := range blocked {
				if slot.Intersects(o) {
					clear = false
					break
				}
			}
			if clear {
				return &slot
			}
		}
	}
	return nil
}

func dist(a, b model.Frame) float64 { return math.Hypot(a.X-b.X, a.Y-b.Y) }
