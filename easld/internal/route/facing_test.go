package route

import (
	"math"
	"math/rand/v2"
	"testing"
)

// The nearest rect a line sees is the one looking at every rect finds, to the bit: rects that share
// sides, overlap, are flat, have negative sizes or lie at either zero, and lines along their sides.
func TestNearestIsWhatLookingAtEveryRectFinds(t *testing.T) {
	negZero := math.Copysign(0, -1)
	met := 0
	for seed := range uint64(400) {
		rng := rand.New(rand.NewPCG(seed, 8))
		at := func() float64 {
			return []float64{negZero, 0, -40, -20, -10, 10, 20, 40, 60, math.NaN()}[min(9, rng.IntN(300)/32)]
		}
		rects := make([]Rect, rng.IntN(12))
		for i := range rects {
			rects[i] = Rect{at(), at(), []float64{0, 10, 30, -20}[rng.IntN(4)], []float64{0, 10, 30, -20}[rng.IntN(4)]}
		}
		s := surroundingsOf(rects)
		for range 40 {
			line, low, high, flat := at(), at(), at(), rng.IntN(2) == 0
			right, down, left, up := math.Inf(1), math.Inf(1), math.Inf(-1), math.Inf(-1)
			for _, r := range rects {
				x0, x1, y0, y1 := r.MinX(), r.MaxX(), r.MinY(), r.MaxY()
				if y0 < high && y1 > low {
					if x0 >= line && (flat || !(x1 <= line)) {
						right = swiftMin(right, x0)
					}
					if x1 <= line && (flat || !(x0 >= line)) && x1 > left {
						left = x1
					}
				}
				if x0 < high && x1 > low {
					if y0 >= line && (flat || !(y1 <= line)) {
						down = swiftMin(down, y0)
					}
					if y1 <= line && (flat || !(y0 >= line)) && y1 > up {
						up = y1
					}
				}
			}
			got := [4]float64{s.right.nearest(line, low, high, flat), s.down.nearest(line, low, high, flat),
				-s.left.nearest(-line, low, high, flat), -s.up.nearest(-line, low, high, flat)}
			for side, want := range [4]float64{right, down, left, up} {
				if math.Float64bits(got[side]) != math.Float64bits(want) {
					t.Fatalf("seed %d: past %v between %v and %v (flat %v) of %v, side %d: %v, want %v", seed, line, low, high, flat, rects, side, got[side], want)
				}
				if !math.IsInf(want, 0) {
					met++
				}
			}
		}
	}
	if met < 1000 {
		t.Fatalf("only %d lines met a rect", met)
	}
}
