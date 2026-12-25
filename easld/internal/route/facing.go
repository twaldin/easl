package route

import (
	"cmp"
	"math"
	"slices"
	"sort"
)

// facing is rects seen from one side, nearest first: each one's facing side, as a distance that way,
// its far side, and its extent across.
type facing []struct{ side, far, low, high float64 }

// surroundings is rects as seen toward each side: the nearest one past a stretch of a line is found
// without looking at them all.
type surroundings struct{ right, down, left, up facing }

func surroundingsOf(rects []Rect) surroundings {
	s := surroundings{make(facing, len(rects)), make(facing, len(rects)), make(facing, len(rects)), make(facing, len(rects))}
	for i, r := range rects {
		x0, x1, y0, y1 := r.MinX(), r.MaxX(), r.MinY(), r.MaxY()
		s.right[i].side, s.right[i].far, s.right[i].low, s.right[i].high = x0, x1, y0, y1
		s.left[i].side, s.left[i].far, s.left[i].low, s.left[i].high = -x1, -x0, y0, y1
		s.down[i].side, s.down[i].far, s.down[i].low, s.down[i].high = y0, y1, x0, x1
		s.up[i].side, s.up[i].far, s.up[i].low, s.up[i].high = -y1, -y0, x0, x1
	}
	for _, f := range []facing{s.right, s.down, s.left, s.up} {
		// Stable, a NaN side first: of equal sides (0 and -0) the first given stays first.
		slices.SortStableFunc(f, func(a, b struct{ side, far, low, high float64 }) int { return cmp.Compare(a.side, b.side) })
	}
	return s
}

// nearest is the side of the nearest rect at or past `at` whose extent meets low–high, +Inf without
// one. A rect with no width right at `at` is past it only if `flat`.
func (f facing) nearest(at, low, high float64, flat bool) float64 {
	for _, r := range f[sort.Search(len(f), func(i int) bool { return f[i].side >= at }):] {
		if r.low < high && r.high > low && (flat || r.far > at) {
			return r.side
		}
	}
	return math.Inf(1)
}
