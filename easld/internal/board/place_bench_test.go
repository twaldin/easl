package board

import (
	"fmt"
	"math/rand/v2"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// BenchmarkPlace puts a 300×200 tile where nobody gave it a frame, as an agent's create without
// one does: beside the agent's terminal, stacked on the agent's last answer, and with no caller
// at the board's center (the origin, with no viewport). On boards of 48, 200 and 500 tiles laid
// out as boards grow (boardFrames), with the terminal among them. And on two boards of 600: tiles
// that share their edges, and tiles packed closer than PlacementGap with the terminal amid them,
// so that the nearest slot is past the board's edge.
func BenchmarkPlace(b *testing.B) {
	run := func(name string, frames []model.Frame, terminal int) {
		bd := New("brd", "/r")
		var term string
		for i, f := range frames {
			if i == terminal {
				o, _ := bd.Create(model.Terminal, nil, &f, "", "")
				term = o.ID
			} else {
				bd.Create(model.Note, map[string]any{"markdown": "x"}, &f, "", "")
			}
		}
		bd.Create(model.Note, map[string]any{"markdown": "answer"}, nil, "", term)
		b.Run(name+"/beside", func(b *testing.B) {
			b.ReportAllocs()
			for b.Loop() {
				_ = bd.Place(300, 200, term, nil, true)
			}
		})
		b.Run(name+"/center", func(b *testing.B) {
			b.ReportAllocs()
			for b.Loop() {
				_ = bd.Place(300, 200, "", nil, false)
			}
		})
	}
	for _, tiles := range []int{48, 200, 500} {
		run(fmt.Sprintf("tiles=%d", tiles), boardFrames(rand.New(rand.NewPCG(1, 2)), tiles), tiles/2)
	}
	run("shared-edges/tiles=600", sharedEdges(rand.New(rand.NewPCG(1, 2)), 600, [][2]float64{{0, 200}, {600, 300}, {1200, 200}}), 300)
	rng := rand.New(rand.NewPCG(1, 2))
	var packed []model.Frame
	for i := range 600 {
		packed = append(packed, model.Frame{X: float64(i%25*230 + rng.IntN(10)), Y: float64(i/25*150 + rng.IntN(10)), W: 200, H: 120})
	}
	run("packed/tiles=600", packed, 12*25+12)
}
