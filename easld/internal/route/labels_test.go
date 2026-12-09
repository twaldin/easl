package route

import (
	"fmt"
	"maps"
	"math"
	"math/rand/v2"
	"slices"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// denseBoard is a seeded board of tiles packed in loose rows, a group over two of them, and
// captioned arrows of every route style between near neighbours.
func denseBoard(seed uint64) Geometry {
	rng := rand.New(rand.NewPCG(seed, seed))
	var b board
	objects := map[string]model.Object{}
	var tiles []model.Object
	for i := range 120 {
		t := b.tile(float64(i%12*260+rng.IntN(40)), float64(i/12*200+rng.IntN(30)), float64(120+rng.IntN(100)), float64(60+rng.IntN(80)))
		tiles = append(tiles, t)
		objects[t.ID] = t
	}
	g := b.group(tiles[13:15], "down")
	objects[g.ID] = g
	labels := map[string]Size{}
	styles := []string{"avoid", "straight", "orthogonal"}
	for a := range 30 {
		from := rng.IntN(len(tiles))
		to := min(from+1+rng.IntN(13), len(tiles)-1)
		if to == from {
			to = from - 1
		}
		arrow := b.arrow(tiles[from], tiles[to], fmt.Sprintf("label %d", a), styles[a%len(styles)])
		objects[arrow.ID] = arrow
		labels[arrow.ID] = Size{W: float64(40 + rng.IntN(80)), H: 20}
	}
	return Geometry{Objects: objects, LabelSizes: labels}
}

// negativeWidthBoard is a captioned line along a group's title band, beside a tile whose stored
// width is negative and huge: the tile's own right edge is at -1000, but standardized and inset
// (as a leader is tested against it) its right edge rounds to 0, over the line.
func negativeWidthBoard() Geometry {
	var b board
	tile := b.tile(-1000, -300, -1e22, 295)
	member := b.tile(-200, 40, 300, 100)
	group := b.group([]model.Object{member}, "")
	line := b.line(Point{-90, 0}, Point{-20, 0})
	line.Props["label"] = "calls"
	return Geometry{
		Objects:    map[string]model.Object{tile.ID: tile, member.ID: member, group.ID: group, line.ID: line},
		LabelSizes: map[string]Size{line.ID: {W: 48, H: 20}},
	}
}

// A label's spots collide with the tiles, title bands, and lines near them exactly as with every
// one on the board, as placeLabels asks (alone, short of an acceptable score; among placed labels,
// in full), so it counts only those near.
func TestLabelSpotsCollideWithWhatIsNearThemAsWithEverything(t *testing.T) {
	boards := []Geometry{geometry(t, atlas(t), nil), negativeWidthBoard()}
	for seed := range uint64(3) {
		boards = append(boards, denseBoard(seed))
	}
	for n, g := range boards {
		routing := g.Routing(nil)
		ids := slices.Sorted(maps.Keys(routing.Paths))
		routes := make([][]Point, len(ids))
		for i, id := range ids {
			routes[i] = routing.Paths[id]
		}
		var obstacles, titles, frames []Rect
		for _, o := range sortedObjects(g.Objects, BlocksRoutes) {
			obstacles = append(obstacles, RectOf(o.Frame))
		}
		for _, region := range g.Regions() {
			titles, frames = append(titles, region.Title()), append(frames, region.Frame)
		}
		segs := newLabelSegments(routes, obstacles, titles, frames)
		for owner, id := range ids {
			size, ok := g.LabelSizes[id]
			if !ok {
				continue
			}
			spots := labelCandidates(routes[owner], owner, size, segs)
			near := segs.near(spots)
			type ask struct {
				placed []Rect
				limit  int
			}
			asks := []ask{{nil, underCost}, {[]Rect{spots[0].rect, spots[len(spots)/2].rect}, math.MaxInt}}
			for _, spot := range spots {
				for _, a := range asks {
					if got, want := near.collisions(spot, owner, a.placed, a.limit), segs.collisions(spot, owner, a.placed, a.limit); got != want {
						t.Fatalf("board %d, %s at %+v (limit %d): %d collisions near, %d with everything", n, id, spot.rect, a.limit, got, want)
					}
				}
			}
		}
	}
}
