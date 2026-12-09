package board

import (
	"fmt"
	"math"
	"math/rand/v2"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// clearOriginEveryCandidate is ClearOrigin as it was before it pruned: every candidate origin
// tested, sets kept as maps. But for two changes, which ClearOrigin makes too: a NaN edge is no
// candidate, and neither is a slot at an infinite edge. The old search took a slot at a NaN edge
// for clear (NaN misses every frame) and kept it or a real slot by map order, so the frame it
// chose came out NaN or not from one call to the next; and it could take a slot at an infinite
// edge, which no board file holds.
func clearOriginEveryCandidate(ideal model.Frame, blocked []model.Frame) model.Frame {
	if !frameHits(ideal, blocked) {
		return ideal
	}
	xs := map[float64]bool{ideal.X: true}
	ys := map[float64]bool{ideal.Y: true}
	edge := func(set map[float64]bool, v float64) {
		if !math.IsNaN(v) {
			set[v] = true
		}
	}
	for _, o := range blocked {
		edge(xs, o.MaxX())
		edge(xs, clearedEdge(o.X, ideal.W))
		edge(ys, o.MaxY())
		edge(ys, clearedEdge(o.Y, ideal.H))
	}
	best := ideal
	bestD := math.Inf(1)
	found := false
	for x := range xs {
		for y := range ys {
			slot := model.Frame{X: x, Y: y, W: ideal.W, H: ideal.H}
			if !finite(slot) || frameHits(slot, blocked) {
				continue
			}
			d := math.Hypot(x-ideal.X, y-ideal.Y)
			if !found || d < bestD || (d == bestD && (y < best.Y || (y == best.Y && x < best.X))) {
				best, bestD, found = slot, d, true
			}
		}
	}
	if !found {
		return ideal
	}
	return best
}

// sameBits: the same frame to the bit, the sign of zero included.
func sameBits(a, b model.Frame) bool {
	return math.Float64bits(a.X) == math.Float64bits(b.X) && math.Float64bits(a.Y) == math.Float64bits(b.Y) &&
		math.Float64bits(a.W) == math.Float64bits(b.W) && math.Float64bits(a.H) == math.Float64bits(b.H)
}

func checkClearOrigin(t *testing.T, name string, ideal model.Frame, blocked []model.Frame) {
	t.Helper()
	want := clearOriginEveryCandidate(ideal, blocked)
	got := ClearOrigin(ideal, append([]model.Frame(nil), blocked...))
	if !sameBits(got, want) {
		t.Fatalf("%s: ClearOrigin(%v, %d blocked) = %v (%v), every candidate gives %v (%v)", name, ideal, len(blocked),
			got, signs(got), want, signs(want))
	}
}

func signs(f model.Frame) string {
	return fmt.Sprintf("signbits %v %v", math.Signbit(f.X), math.Signbit(f.Y))
}

// boardFrames is the overlap blockers of a board laid out as boards grow: tiles in a jittered
// grid, 24 to a row, of mixed sizes, and a group around three of them every 60.
func boardFrames(rng *rand.Rand, tiles int) []model.Frame {
	const columns = 24
	var frames []model.Frame
	for i := range tiles {
		frames = append(frames, model.Frame{
			X: float64(i%columns*520 + rng.IntN(80)), Y: float64(i/columns*420 + rng.IntN(60)),
			W: float64(200 + rng.IntN(240)), H: float64(120 + rng.IntN(220)),
		})
	}
	for range tiles / 60 {
		start := rng.IntN(max(1, tiles-columns-1))
		union := frames[start]
		for _, m := range []int{start + 1, start + columns} {
			if m >= tiles {
				continue
			}
			f := frames[m]
			x0, y0 := min(union.X, f.X), min(union.Y, f.Y)
			union = model.Frame{X: x0, Y: y0, W: max(union.MaxX(), f.MaxX()) - x0, H: max(union.MaxY(), f.MaxY()) - y0}
		}
		frames = append(frames, model.Frame{X: union.X - 24, Y: union.Y - 56, W: union.W + 48, H: union.H + 80})
	}
	return frames
}

func TestClearOriginMatchesEveryCandidateOnBoards(t *testing.T) {
	rng := rand.New(rand.NewPCG(7, 11))
	for _, size := range []struct{ tiles, trials int }{{1, 20}, {2, 20}, {5, 40}, {12, 40}, {48, 40}, {120, 20}, {300, 3}} {
		tiles := size.tiles
		for trial := range size.trials {
			blocked := boardFrames(rng, tiles)
			target := blocked[rng.IntN(len(blocked))]
			ideal := model.Frame{
				X: target.X + float64(rng.IntN(int(target.W))), Y: target.Y + float64(rng.IntN(int(target.H))),
				W: float64(1 + rng.IntN(700)), H: float64(1 + rng.IntN(500)),
			}
			checkClearOrigin(t, fmt.Sprintf("tiles=%d trial=%d", tiles, trial), ideal, blocked)
		}
	}
}

// Small integer frames on a small field tie often: equal distances, equal edges, frames that
// touch without overlapping, empty and inside-out frames, and zeros of either sign, which a
// slot's origin keeps as the last edge that gave it.
func TestClearOriginMatchesEveryCandidateOnTies(t *testing.T) {
	rng := rand.New(rand.NewPCG(3, 5))
	signed := func(v float64) float64 {
		if v == 0 && rng.IntN(2) == 0 {
			return math.Copysign(0, -1)
		}
		return v
	}
	for trial := range 6000 {
		blocked := make([]model.Frame, 1+rng.IntN(20))
		for i := range blocked {
			blocked[i] = model.Frame{X: signed(float64(rng.IntN(13) - 6)), Y: signed(float64(rng.IntN(13) - 6)), W: signed(float64(rng.IntN(6))), H: signed(float64(rng.IntN(6)))}
			if rng.IntN(20) == 0 {
				blocked[i].W = -blocked[i].W
			}
		}
		ideal := model.Frame{X: signed(float64(rng.IntN(9) - 4)), Y: signed(float64(rng.IntN(9) - 4)), W: signed(float64(rng.IntN(5))), H: signed(float64(rng.IntN(5)))}
		if rng.IntN(4) == 0 {
			ideal.X += 0.5
			ideal.H += 0.25
		}
		checkClearOrigin(t, fmt.Sprintf("trial=%d", trial), ideal, blocked)
	}
}

func TestClearOriginMatchesEveryCandidateOnFractions(t *testing.T) {
	rng := rand.New(rand.NewPCG(13, 17))
	for trial := range 2000 {
		scale := math.Pow(10, float64(rng.IntN(9)-3))
		blocked := make([]model.Frame, 1+rng.IntN(30))
		for i := range blocked {
			blocked[i] = model.Frame{X: (rng.Float64() - 0.5) * scale, Y: (rng.Float64() - 0.5) * scale, W: rng.Float64() * scale / 3, H: rng.Float64() * scale / 3}
		}
		ideal := model.Frame{X: (rng.Float64() - 0.5) * scale, Y: (rng.Float64() - 0.5) * scale, W: rng.Float64() * scale / 4, H: rng.Float64() * scale / 4}
		checkClearOrigin(t, fmt.Sprintf("trial=%d", trial), ideal, blocked)
	}
}

// sharedEdges is n blockers that share their edges, as tiles laid out in a grid do: each one's
// origin and size along each axis one of options, picked at random for each axis.
func sharedEdges(rng *rand.Rand, n int, options [][2]float64) []model.Frame {
	blocked := make([]model.Frame, n)
	for i := range blocked {
		x, y := options[rng.IntN(len(options))], options[rng.IntN(len(options))]
		blocked[i] = model.Frame{X: x[0], Y: y[0], W: x[1], H: y[1]}
	}
	return blocked
}

// However many tiles share their edges, they give few distinct candidates: fewer than
// ClearOrigin keeps without allocating, as many, or more, zeros of either sign among them.
func TestClearOriginMatchesEveryCandidateOnSharedEdges(t *testing.T) {
	rng := rand.New(rand.NewPCG(19, 23))
	signed := func(v float64) float64 {
		if v == 0 && rng.IntN(2) == 0 {
			return math.Copysign(0, -1)
		}
		return v
	}
	for trial := range 400 {
		options := make([][2]float64, 1+rng.IntN(12))
		for i := range options {
			options[i] = [2]float64{signed(float64(rng.IntN(13) - 6)), signed(float64(rng.IntN(6)))}
		}
		ideal := model.Frame{X: signed(float64(rng.IntN(9) - 4)), Y: signed(float64(rng.IntN(9) - 4)), W: float64(1 + rng.IntN(4)), H: float64(1 + rng.IntN(4))}
		checkClearOrigin(t, fmt.Sprintf("trial=%d", trial), ideal, sharedEdges(rng, 2+rng.IntN(300), options))
	}
	blocked := append([]model.Frame{{W: 50, H: 50}}, sharedEdges(rng, 599, [][2]float64{{0, 10}, {30, 20}, {0, 50}})...)
	checkClearOrigin(t, "three sizes", model.Frame{X: 10, Y: 10, W: 20, H: 20}, blocked)
}

// Frames whose arithmetic overflowed (a translate past the float range, a stack from there)
// carry infinities and NaN, and so do edges taken from them. A slot at a NaN edge misses every
// frame, but is no place for a tile: ClearOrigin answers a real slot, as the old search did when
// map order had it test a real one first.
func TestClearOriginLeavesOutNaNEdges(t *testing.T) {
	rng := rand.New(rand.NewPCG(29, 31))
	odd := []float64{math.NaN(), math.Inf(1), math.Inf(-1), math.MaxFloat64, -math.MaxFloat64}
	poisoned := func(v float64) float64 {
		if rng.IntN(8) == 0 {
			return odd[rng.IntN(len(odd))]
		}
		return v
	}
	movedBesideNaN := 0
	for trial := range 6000 {
		blocked := make([]model.Frame, 1+rng.IntN(20))
		for i := range blocked {
			blocked[i] = model.Frame{X: poisoned(float64(rng.IntN(13) - 6)), Y: poisoned(float64(rng.IntN(13) - 6)), W: poisoned(float64(rng.IntN(6))), H: poisoned(float64(rng.IntN(6)))}
		}
		ideal := model.Frame{X: float64(rng.IntN(9) - 4), Y: float64(rng.IntN(9) - 4), W: float64(1 + rng.IntN(4)), H: float64(1 + rng.IntN(4))}
		name := fmt.Sprintf("trial=%d", trial)
		checkClearOrigin(t, name, ideal, blocked)
		got := ClearOrigin(ideal, blocked)
		if math.IsNaN(got.X) || math.IsNaN(got.Y) {
			t.Fatalf("%s: ClearOrigin(%v, %v) = %v", name, ideal, blocked, got)
		}
		nan := false
		for _, o := range blocked {
			for _, v := range []float64{o.MaxX(), clearedEdge(o.X, ideal.W), o.MaxY(), clearedEdge(o.Y, ideal.H)} {
				nan = nan || math.IsNaN(v)
			}
		}
		if nan && got != ideal {
			movedBesideNaN++
		}
	}
	if movedBesideNaN < 500 {
		t.Fatalf("only %d trials moved a tile on a board with a NaN edge", movedBesideNaN)
	}
}

func TestClearOriginEdgeCases(t *testing.T) {
	negativeZero := math.Copysign(0, -1)
	tile := model.Frame{W: 100, H: 100}
	// A clear slot a hair right of ideal's column, as far as the one found first in it (Hypot
	// rounds the hair away), wins for its smaller Y.
	hair := model.Frame{X: -20, Y: -100, W: 20 + 1e-9, H: 5}
	m := math.MaxFloat64
	center := model.Frame{X: -5e307, Y: -5e307, W: 1e308, H: 1e308}
	cases := []struct {
		name    string
		ideal   model.Frame
		blocked []model.Frame
		want    *model.Frame
	}{
		{name: "nothing blocks", ideal: model.Frame{X: 5, Y: 5, W: 10, H: 10}, want: &model.Frame{X: 5, Y: 5, W: 10, H: 10}},
		{name: "clear of every blocker", ideal: model.Frame{X: 100, W: 10, H: 10}, blocked: []model.Frame{tile}, want: &model.Frame{X: 100, W: 10, H: 10}},
		{name: "nearest", ideal: model.Frame{X: 25, Y: 0, W: 50, H: 50}, blocked: []model.Frame{tile}, want: &model.Frame{X: 25, Y: -50, W: 50, H: 50}},
		// Right of and below the blocker are both 50 away: the smaller Y wins.
		{name: "equal distances", ideal: model.Frame{X: 50, Y: 50, W: 50, H: 50}, blocked: []model.Frame{tile},
			want: &model.Frame{X: 100, Y: 50, W: 50, H: 50}},
		// Left of and right of it are both 75 away at the same Y: the smaller X wins.
		{name: "left and right tie", ideal: model.Frame{X: 25, Y: -40, W: 50, H: 200}, blocked: []model.Frame{{X: 0, Y: -1000, W: 100, H: 2000}},
			want: &model.Frame{X: -50, Y: -40, W: 50, H: 200}},
		{name: "same blocker twice", ideal: model.Frame{X: 10, Y: 10, W: 50, H: 50}, blocked: []model.Frame{tile, tile, tile}},
		{name: "empty ideal inside", ideal: model.Frame{X: 50, Y: 50}, blocked: []model.Frame{tile}},
		{name: "rounding edge", ideal: model.Frame{X: 0.1, Y: 0.2, W: 0.7, H: 0.3}, blocked: []model.Frame{{X: 0.3, Y: 0.1, W: 0.6, H: 0.6}}},
		{name: "negative zero origin", ideal: model.Frame{X: negativeZero, Y: negativeZero, W: 10, H: 10}, blocked: []model.Frame{{X: -5, Y: -5, W: 10, H: 10}}},
		// The slot's X is 0 from ideal and -0 from the zero-width frame's edge: the last stays.
		{name: "negative zero edge after zero", ideal: model.Frame{X: 0, Y: 0, W: 10, H: 10},
			blocked: []model.Frame{{X: -5, Y: -5, W: 20, H: 10}, {X: negativeZero, Y: 100, W: negativeZero, H: 1}},
			want:    &model.Frame{X: negativeZero, Y: 5, W: 10, H: 10}},
		{name: "zero edge after negative zero", ideal: model.Frame{X: negativeZero, Y: 0, W: 10, H: 10},
			blocked: []model.Frame{{X: -5, Y: -5, W: 20, H: 10}, {X: -3, Y: 100, W: 3, H: 1}},
			want:    &model.Frame{X: 0, Y: 5, W: 10, H: 10}},
		// 0, 10 and -0 are all 5 from ideal's X: the slot at 0 wins the tie with 10 and keeps -0.
		{name: "signed zeros as far as their mirror", ideal: model.Frame{X: 5, Y: 0, W: 1, H: 1},
			blocked: []model.Frame{{X: 1, Y: -100, W: 8.5, H: 200}, {X: 9.5, Y: -100, W: 10, H: 200}, {X: 9, Y: 500, W: 1, H: 1}, {X: negativeZero, Y: 600, W: negativeZero, H: 1}},
			want:    &model.Frame{X: negativeZero, Y: 0, W: 1, H: 1}},
		{name: "tie a hair off the column", ideal: model.Frame{X: 0, Y: 0, W: 10, H: 10},
			blocked: []model.Frame{{X: -500, Y: -90, W: 1000, H: 190}, hair},
			want:    &model.Frame{X: hair.MaxX(), Y: -100, W: 10, H: 10}},
		{name: "edges past the float range", ideal: model.Frame{X: 1e308, Y: 0, W: 1e308, H: 10},
			blocked: []model.Frame{{X: 1.5e308, Y: -1e308, W: 1e308, H: 1.5e308}, {X: -1e308, Y: 5, W: 1.7e308, H: 1}}},
		{name: "far apart", ideal: model.Frame{X: 1e15, Y: -1e15, W: 1, H: 1}, blocked: []model.Frame{{X: 1e15 - 0.5, Y: -1e15 - 0.5, W: 2, H: 2}, {X: -1e15, Y: 1e15, W: 3, H: 3}}},
		// A slot at the NaN edge would miss everything; the nearest real one wins.
		{name: "NaN edge", ideal: model.Frame{W: 1, H: 1}, blocked: []model.Frame{{W: 1, H: 1}, {X: math.NaN(), Y: 100, W: 1, H: 1}},
			want: &model.Frame{Y: -1, W: 1, H: 1}},
		// +Inf plus -Inf: the frame's right edge is NaN, its left one +Inf.
		{name: "infinities cancelled", ideal: model.Frame{W: 1, H: 1}, blocked: []model.Frame{{W: 1, H: 1}, {X: math.Inf(1), Y: 5, W: math.Inf(-1), H: 1}},
			want: &model.Frame{Y: -1, W: 1, H: 1}},
		// Frames that reach past the float range on every side: every slot clear of them is at an
		// infinite edge, which no board file holds, so ideal stays.
		{name: "only infinite slots clear", ideal: center,
			blocked: []model.Frame{{X: -m, Y: -m, W: m, H: m}, {X: 1e293, Y: -m, W: m, H: m}, {X: -m, Y: 1e293, W: m, H: m}, {X: 1e293, Y: 1e293, W: m, H: m}},
			want:    &center},
	}
	for _, c := range cases {
		checkClearOrigin(t, c.name, c.ideal, c.blocked)
		if c.want != nil {
			if got := ClearOrigin(c.ideal, c.blocked); !sameBits(got, *c.want) {
				t.Fatalf("%s: ClearOrigin = %v, want %v", c.name, got, *c.want)
			}
		}
	}
}

// BenchmarkClearOrigin moves a tile off the spot it was asked for on boards of 48, 200 and 500
// tiles, as an agent's create or move onto a taken spot does: each time onto another tile. And
// off a board of 600 tiles that share their edges, three origin and size pairs along each axis.
func BenchmarkClearOrigin(b *testing.B) {
	run := func(name string, ideals, blocked []model.Frame) {
		b.Run(name, func(b *testing.B) {
			b.ReportAllocs()
			i := 0
			for b.Loop() {
				_ = ClearOrigin(ideals[i%len(ideals)], blocked)
				i++
			}
		})
	}
	for _, tiles := range []int{48, 200, 500} {
		rng := rand.New(rand.NewPCG(1, 2))
		blocked := boardFrames(rng, tiles)
		var ideals []model.Frame
		for range 16 {
			target := blocked[rng.IntN(tiles)]
			ideals = append(ideals, model.Frame{X: target.X + 10, Y: target.Y + 10, W: 300, H: 200})
		}
		run(fmt.Sprintf("tiles=%d", tiles), ideals, blocked)
	}
	blocked := append([]model.Frame{{W: 50, H: 50}}, sharedEdges(rand.New(rand.NewPCG(1, 2)), 599, [][2]float64{{0, 10}, {30, 20}, {0, 50}})...)
	run("shared-edges/tiles=600", []model.Frame{{X: 10, Y: 10, W: 20, H: 20}}, blocked)
}
