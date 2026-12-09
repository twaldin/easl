package route

import (
	"math"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// signedZeroBoard: two `avoid` arrows end at x = +0 and x = -0: one grid line, which keeps the
// sign of whichever of them sorts first.
func signedZeroBoard() Geometry {
	var b board
	objects := map[string]model.Object{}
	var tiles []model.Object
	for _, f := range []model.Frame{{X: -198, Y: 84, W: 140, H: 45}, {X: -122, Y: 232, W: 73, H: 72}, {X: 155, Y: -33, W: 159, H: 51}, {X: -167, Y: -292, W: 72, H: 155}} {
		tile := b.tile(f.X, f.Y, f.W, f.H)
		tiles = append(tiles, tile)
		objects[tile.ID] = tile
	}
	for _, end := range []struct {
		from model.Object
		x, y float64
	}{{tiles[1], 0, 148}, {tiles[2], math.Copysign(0, -1), 37}} {
		arrow := b.arrow(end.from, end.from, "", "avoid")
		arrow.Props["to"] = map[string]any{"point": []any{end.x, end.y}}
		objects[arrow.ID] = arrow
	}
	return Geometry{Objects: objects}
}

// Routing a board again gives its routes to the bit: on signedZeroBoard the lines go in in the
// same order every time.
func TestRoutingAgainKeepsTheSignOfZero(t *testing.T) {
	g := signedZeroBoard()
	first := g.Routing(nil).Paths
	for range 64 {
		for id, path := range g.Routing(nil).Paths {
			want := first[id]
			if len(path) != len(want) {
				t.Fatalf("%s routed %v, then %v", id, want, path)
			}
			for i, p := range path {
				if math.Float64bits(p.X) != math.Float64bits(want[i].X) || math.Float64bits(p.Y) != math.Float64bits(want[i].Y) {
					t.Fatalf("%s routed %v, then %v", id, want, path)
				}
			}
		}
	}
}
