package route

import (
	"fmt"
	"math/rand/v2"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
)

// scratchBoard: `tiles` notes in rows of 24 at jittered spots and sizes, a group around three of
// them per 60, and `arrows` avoid arrows between nearby notes; tiles are obj_0000 on.
func scratchBoard(seed uint64, tiles, arrows int) map[string]model.Object {
	rng := rand.New(rand.NewPCG(seed, seed))
	objects := map[string]model.Object{}
	add := func(typ model.ObjectType, frame model.Frame, props map[string]any) {
		id := fmt.Sprintf("obj_%04d", len(objects))
		objects[id] = model.Object{ID: id, Type: typ, Frame: frame, Z: float64(len(objects)), Props: props}
	}
	tile := func(i int) string { return fmt.Sprintf("obj_%04d", i) }
	const columns = 24
	for i := range tiles {
		add(model.Note, model.Frame{
			X: float64(i%columns*520 + rng.IntN(80)), Y: float64(i/columns*420 + rng.IntN(60)),
			W: float64(200 + rng.IntN(240)), H: float64(120 + rng.IntN(220)),
		}, map[string]any{"markdown": "x"})
	}
	for g := range tiles / 60 {
		start := rng.IntN(tiles - columns - 1)
		var members []any
		var union model.Frame
		for i, m := range []int{start, start + 1, start + columns} {
			members = append(members, tile(m))
			f := objects[tile(m)].Frame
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
	for range arrows {
		from := rng.IntN(tiles)
		to := from + 1 + rng.IntN(3)
		if rng.IntN(2) == 0 {
			to = from + columns*(1+rng.IntN(2)) + rng.IntN(3) - 1
		}
		if to = min(max(to, 0), tiles-1); to == from {
			to = (from + 1) % tiles
		}
		add(model.Arrow, model.Frame{W: 1, H: 1}, map[string]any{
			"from": map[string]any{"object": tile(from)}, "to": map[string]any{"object": tile(to)}, "route": "avoid"})
	}
	return objects
}

// A tile an arrow leaves moves 40 points and back, and the board routes again from its last
// routing, as a move then a board.get does; `idle` (untimed) passes between moves, as between
// requests.
func BenchmarkRoutingAfterAMove(b *testing.B) {
	for _, tiles := range []int{100, 200, 300} {
		for _, arrows := range []int{10, 40} {
			for _, idle := range []time.Duration{0, 2 * time.Millisecond} {
				b.Run(fmt.Sprintf("tiles=%d/arrows=%d/idle=%v", tiles, arrows, idle), func(b *testing.B) {
					objects := scratchBoard(1, tiles, arrows)
					settled := Geometry{Objects: objects}.DrawnRouting(nil)
					moved := objects[fmt.Sprintf("obj_%04d", tiles+tiles/60)].Props["from"].(map[string]any)["object"].(string)
					step := 40.0
					b.ReportAllocs()
					for b.Loop() {
						if idle > 0 {
							b.StopTimer()
							time.Sleep(idle)
							b.StartTimer()
						}
						step = -step
						o := objects[moved]
						o.Frame.X += step
						objects[moved] = o
						settled = Geometry{Objects: objects, Settled: settled}.DrawnRouting(nil)
					}
				})
			}
		}
	}
}

// Every other arrow captioned on a board of `tiles` notes and 40 arrows: placing the captions
// along the routed arrows.
func BenchmarkPlaceLabels(b *testing.B) {
	for _, tiles := range []int{100, 300, 600} {
		b.Run(fmt.Sprintf("tiles=%d", tiles), func(b *testing.B) {
			g := Geometry{Objects: scratchBoard(1, tiles, 40), LabelSizes: map[string]Size{}}
			for i, id := range sortedKeys(g.Objects) {
				if g.Objects[id].Type == model.Arrow && i%2 == 0 {
					g.LabelSizes[id] = Size{W: float64(40 + i%5*12), H: 22}
				}
			}
			in := labelInputsOf(g)
			connectors := make([]Connector, len(in.ids))
			for i, id := range in.ids {
				connectors[i] = Connector{ID: id}
				if size, ok := g.LabelSizes[id]; ok {
					connectors[i].Label = &size
				}
			}
			b.ReportAllocs()
			for b.Loop() {
				placeLabels(connectors, in.routes, in.obstacles, in.titles, in.frames, nil)
			}
		})
	}
}
