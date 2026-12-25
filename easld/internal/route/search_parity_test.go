package route

import (
	"crypto/sha256"
	"encoding/hex"
	"flag"
	"fmt"
	"math/rand/v2"
	"os"
	"slices"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// updateParity rewrites testdata/search_parity.txt from the current routing: run it only to pin a
// routing a change meant to alter. The file as committed was written (with %#v, so a nil leader
// and an empty one differ) by the routing as of 1c862e1c, so it holds the search to that
// routing's every route, label and memo, to the bit.
var updateParity = flag.Bool("update-parity", false, "rewrite testdata/search_parity.txt")

const parityFile = "testdata/search_parity.txt"

// parityBoard: a seeded board of 6 to 100 notes, shapes (filled, unfilled, ellipse) and code tiles on
// jittered rows with gaps from one track to several, groups of neighbours (flowing down on some
// seeds), and arrows of every route style between nearby tiles, some captioned, pointing at a
// spot, or looping back to their tile. Coordinates are quarter-points, so sums of lengths round.
func parityBoard(seed uint64) Geometry {
	rng := rand.New(rand.NewPCG(seed, seed*7919+13))
	var b board
	quarter := func(n int) float64 { return float64(rng.IntN(n)) / 4 }
	columns := 2 + rng.IntN(8)
	gap := float64(16 + rng.IntN(6)*34)
	count := 6 + rng.IntN(95)
	var tiles []model.Object
	objects := map[string]model.Object{}
	for i := range count {
		w, h := float64(70+rng.IntN(240))+quarter(4), float64(44+rng.IntN(170))+quarter(4)
		tile := b.tile(float64(i%columns)*(310+gap)+quarter(160), float64(i/columns)*(214+gap)+quarter(120), w, h)
		switch k := rng.IntN(10); {
		case k == 7:
			tile.Type, tile.Props = model.Shape, map[string]any{"kind": "rect"}
		case k == 8:
			tile.Type, tile.Props = model.Shape, map[string]any{"kind": "rect", "fill": "solid"}
		case k == 9:
			tile.Type, tile.Props = model.Shape, map[string]any{"kind": "ellipse"}
		case k == 6:
			tile.Type, tile.Props = model.Code, map[string]any{"path": "a.go"}
		}
		tiles = append(tiles, tile)
		objects[tile.ID] = tile
	}
	var groups []model.Object
	for g := range count / 24 {
		start := rng.IntN(max(1, count-columns-1))
		members := []model.Object{tiles[start], tiles[start+1]}
		if start+columns < count {
			members = append(members, tiles[start+columns])
		}
		flow := []string{"", "down", "right"}[(int(seed)+g)%3]
		group := b.group(members, flow)
		groups = append(groups, group)
		objects[group.ID] = group
	}
	captions := slices.Sorted(func(yield func(string) bool) {
		for caption := range measuredLabels {
			if !yield(caption) {
				return
			}
		}
	})
	labels := map[string]Size{}
	styles := []string{"avoid", "avoid", "orthogonal", "straight"}
	for a := range 2 + rng.IntN(count/3+3) {
		from := rng.IntN(count)
		to := min(count-1, max(0, from+rng.IntN(2*columns+3)-columns-1))
		if to == from {
			to = (from + 1) % count
		}
		arrow := b.arrow(tiles[from], tiles[to], "", styles[(a+rng.IntN(2))%len(styles)])
		switch k := rng.IntN(12); {
		case k == 0:
			arrow.Props["to"] = map[string]any{"point": []any{tiles[to].Frame.X - 40 + quarter(80), tiles[to].Frame.Y + quarter(200)}}
		case k == 1:
			arrow.Props["to"] = arrow.Props["from"]
		case k == 2 && len(groups) > 0:
			// A group's box holds its members, and a tile holds a spot: obstacles the arrow may cross.
			arrow.Props["to"] = map[string]any{"object": groups[rng.IntN(len(groups))].ID}
		case k == 3:
			frame := tiles[to].Frame
			arrow.Props["to"] = map[string]any{"point": []any{frame.X + frame.W/2, frame.Y + frame.H/2}}
		case k < 7:
			arrow.Props["label"] = captions[rng.IntN(len(captions))]
			labels[arrow.ID] = measuredLabels[arrow.Props["label"].(string)]
		}
		objects[arrow.ID] = arrow
	}
	return Geometry{Objects: objects, LabelSizes: labels}
}

// parityEdgeBoards are boards the seeds are unlikely to be: nothing to route, a one-tile board,
// signed zeros, overlapping and zero-size tiles, ends on one line, far-apart tiles whose grid is
// wide, a gap narrower than the grid merges lines over, arrows tied to the same two tiles.
func parityEdgeBoards() map[string]Geometry {
	edges := map[string]Geometry{"empty": {Objects: map[string]model.Object{}}, "signed-zero": signedZeroBoard()}
	build := func(name string, build func(b *board) []model.Object) {
		var b board
		objects := map[string]model.Object{}
		for _, o := range build(&b) {
			objects[o.ID] = o
		}
		edges[name] = Geometry{Objects: objects}
	}
	build("one tile, no arrow", func(b *board) []model.Object { return []model.Object{b.tile(0, 0)} })
	build("overlapping tiles", func(b *board) []model.Object {
		a, c, d := b.tile(0, 0, 300, 200), b.tile(120, 60, 300, 200), b.tile(700, 40)
		return []model.Object{a, c, d, b.arrow(a, d, "", "avoid"), b.arrow(c, d, "", "avoid"), b.arrow(d, a, "", "orthogonal")}
	})
	build("zero-size tile", func(b *board) []model.Object {
		a, c := b.tile(0, 0, 0, 0), b.tile(400, 300, 0, 120)
		return []model.Object{a, c, b.arrow(a, c, "", "avoid"), b.arrow(c, a, "", "avoid")}
	})
	build("one line", func(b *board) []model.Object {
		a, c, d := b.tile(0, 0), b.tile(500, 0), b.tile(1000, 0)
		return []model.Object{a, c, d, b.arrow(a, d, "", "avoid"), b.arrow(d, a, "", "avoid"), b.arrow(a, c, "", "avoid")}
	})
	build("far apart", func(b *board) []model.Object {
		a, c := b.tile(-90000, -40000), b.tile(90000, 40000)
		return []model.Object{a, c, b.tile(0, 0), b.arrow(a, c, "", "avoid"), b.arrow(c, a, "", "avoid")}
	})
	build("merged lines", func(b *board) []model.Object {
		a, c, d := b.tile(0, 0, 200, 100), b.tile(200.005, 0.004, 200, 100), b.tile(400.009, 300.002, 200, 100)
		return []model.Object{a, c, d, b.arrow(a, d, "", "avoid"), b.arrow(c, d, "", "avoid")}
	})
	build("parallel arrows", func(b *board) []model.Object {
		a, c := b.tile(0, 0), b.tile(0, 600)
		out := []model.Object{a, c, b.tile(-300, 280, 700, 40)}
		for range 6 {
			out = append(out, b.arrow(a, c, "", "avoid"))
		}
		return append(out, b.arrow(c, a, "", "avoid"))
	})
	return edges
}

// parityHashes: a short hash of each routing a board goes through, to the bit, one per line: from
// nothing, after a tile an arrow leaves moves (routing on from that), after it moves back, and the
// drawing layer's routing of the board, then of the moved board on from that.
func parityHashes(name string, g Geometry) []string {
	moved := Geometry{Objects: g.Objects, LabelSizes: g.LabelSizes}
	for _, o := range sortedObjects(g.Objects, func(o model.Object) bool { return o.Type == model.Arrow }) {
		if from, ok := o.Props["from"].(map[string]any)["object"].(string); ok {
			tile := g.Objects[from]
			tile.Frame.X += 40
			moved.Objects = map[string]model.Object{}
			for id, o := range g.Objects {
				moved.Objects[id] = o
			}
			moved.Objects[from] = tile
			break
		}
	}
	hash := func(r *Result) string {
		// As %#v prints a Result of only these fields: a nil and an empty leader differ.
		sum := sha256.Sum256(fmt.Appendf(nil, "route.Result{Paths:%#v, Labels:%#v, memo:%#v}", r.Paths, r.Labels, r.memo))
		return hex.EncodeToString(sum[:12])
	}
	fresh := g.Routing(nil)
	movedOn := Geometry{Objects: moved.Objects, LabelSizes: g.LabelSizes, Settled: fresh}.Routing(nil)
	back := Geometry{Objects: g.Objects, LabelSizes: g.LabelSizes, Settled: movedOn}.Routing(nil)
	drawn := g.DrawnRouting(nil)
	drawnMoved := Geometry{Objects: moved.Objects, LabelSizes: g.LabelSizes, Settled: drawn}.DrawnRouting(nil)
	var lines []string
	for i, r := range []*Result{fresh, movedOn, back, drawn, drawnMoved} {
		lines = append(lines, fmt.Sprintf("%s %d %s", name, i, hash(r)))
	}
	return lines
}

// Every routing of 64 seeded boards and 9 edge boards (fresh, after a move, moved back, drawn,
// drawn after a move) is what the routing was before the search's open list sank its entries
// through a hole, skipped the obstacle tests a node or edge no obstacle covers, scored a
// neighbour by its grid indexes, and kept a state's cost, parent and stamp together and left
// expanded states unexpanded again: the same hash of every route, label and memo.
func TestSearchRoutesAsBeforeItsRewrite(t *testing.T) {
	var got []string
	for seed := uint64(1); seed <= 64; seed++ {
		got = append(got, parityHashes(fmt.Sprintf("seed-%d", seed), parityBoard(seed))...)
	}
	edges := parityEdgeBoards()
	for _, name := range slices.Sorted(func(yield func(string) bool) {
		for name := range edges {
			if !yield(name) {
				return
			}
		}
	}) {
		got = append(got, parityHashes(strings.ReplaceAll(name, " ", "-"), edges[name])...)
	}
	if *updateParity {
		if err := os.WriteFile(parityFile, []byte(strings.Join(got, "\n")+"\n"), 0o644); err != nil {
			t.Fatal(err)
		}
		return
	}
	data, err := os.ReadFile(parityFile)
	if err != nil {
		t.Fatal(err)
	}
	want := strings.Split(strings.TrimSpace(string(data)), "\n")
	if len(got) != len(want) {
		t.Fatalf("%d hashes, %d pinned", len(got), len(want))
	}
	for i := range got {
		if got[i] != want[i] {
			t.Errorf("routed %q, pinned %q", got[i], want[i])
		}
	}
}
