package route

import (
	"fmt"
	"math/rand/v2"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// SettledRouting is what routing a board on from itself comes to, to the bit, and routing that again
// gives it back: of small tiles with arrows from one back to itself too, which may go round it only
// once routed again.
func TestSettledRoutingIsWhereRoutingOnEnds(t *testing.T) {
	const tiles = 6
	settledLater := 0
	for seed := range uint64(200) {
		rng := rand.New(rand.NewPCG(seed, 5))
		g := Geometry{Objects: map[string]model.Object{}}
		for i := range tiles {
			id := fmt.Sprintf("obj_%d", i)
			g.Objects[id] = model.Object{ID: id, Type: model.Note, Props: map[string]any{"markdown": "x"}, Frame: model.Frame{
				X: float64(rng.IntN(800)), Y: float64(rng.IntN(800)), W: float64(10 + rng.IntN(150)), H: float64(10 + rng.IntN(150))}}
			arrow, to := fmt.Sprintf("obj_arrow%d", i), i
			if i%3 > 0 {
				to = rng.IntN(tiles)
			}
			g.Objects[arrow] = model.Object{ID: arrow, Type: model.Arrow, Props: map[string]any{"route": "avoid",
				"from": map[string]any{"object": id}, "to": map[string]any{"object": fmt.Sprintf("obj_%d", to)}}}
		}
		for step := range 6 {
			got := g.SettledRouting(nil)
			first := g.DrawnRouting(nil)
			want, plans := first, 1
			for on := g; !want.Steady(on.Settled) && plans < mostPlans; plans++ {
				on.Settled = want
				want = on.DrawnRouting(nil)
			}
			if routingBits(got) != routingBits(want) {
				t.Fatalf("seed %d step %d: settled on %v, routing on comes to %v", seed, step, routingBits(got), routingBits(want))
			}
			if routingBits(want) != routingBits(first) {
				settledLater++
			}
			g.Settled = got
			if again := g.SettledRouting(nil); plans < mostPlans && routingBits(again) != routingBits(got) {
				t.Fatalf("seed %d step %d: routed again %v, settled on %v", seed, step, routingBits(again), routingBits(got))
			}
			id := fmt.Sprintf("obj_%d", rng.IntN(tiles))
			o := g.Objects[id]
			o.Frame.X += float64(rng.IntN(400) - 200)
			o.Frame.Y += float64(rng.IntN(400) - 200)
			g.Objects[id] = o
		}
	}
	if settledLater < 10 {
		t.Fatalf("only %d routings changed when routed again: this test tells little", settledLater)
	}
}
