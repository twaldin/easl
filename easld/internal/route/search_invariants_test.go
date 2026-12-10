package route

import (
	"math"
	"math/rand/v2"
	"slices"
	"testing"
)

// swapHeap is the open list as it was written before it sank entries through a hole: every level
// a swap. The tie order of equal priorities, which decides which of two equal routes the search
// finds, is whatever this does.
type swapHeap struct{ items []heapItem }

func (h *swapHeap) push(state int, priority float64) {
	h.items = append(h.items, heapItem{state, priority})
	child := len(h.items) - 1
	for child > 0 {
		parent := (child - 1) / 2
		if !(h.items[child].priority < h.items[parent].priority) {
			break
		}
		h.items[child], h.items[parent] = h.items[parent], h.items[child]
		child = parent
	}
}

func (h *swapHeap) pop() (int, bool) {
	if len(h.items) == 0 {
		return 0, false
	}
	top := h.items[0]
	last := h.items[len(h.items)-1]
	h.items = h.items[:len(h.items)-1]
	if len(h.items) > 0 {
		h.items[0] = last
		parent := 0
		for {
			left := 2*parent + 1
			right := left + 1
			smallest := parent
			if left < len(h.items) && h.items[left].priority < h.items[smallest].priority {
				smallest = left
			}
			if right < len(h.items) && h.items[right].priority < h.items[smallest].priority {
				smallest = right
			}
			if smallest == parent {
				break
			}
			h.items[parent], h.items[smallest] = h.items[smallest], h.items[parent]
			parent = smallest
		}
	}
	return top.state, true
}

func sameItems(a, b []heapItem) bool {
	return slices.EqualFunc(a, b, func(x, y heapItem) bool {
		return x.state == y.state && math.Float64bits(x.priority) == math.Float64bits(y.priority)
	})
}

// The open list holds its entries in the very places the swapping one does and pops the same state
// each time, through any run of pushes and pops: with priorities repeating over a handful of values
// (all ties), with ±0, ±Inf and NaN among them (the order those take is the comparisons', not a
// sort's), growing to thousands of entries and draining to none.
func TestMinHeapKeepsTheSwappingHeapsLayoutAndTieOrder(t *testing.T) {
	values := []float64{0, math.Copysign(0, -1), 1, 1, 2, 3, 3.5, math.Inf(1), math.Inf(-1), math.NaN()}
	for seed := uint64(1); seed <= 120; seed++ {
		rng := rand.New(rand.NewPCG(seed, 3))
		distinct := 1 + rng.IntN(len(values)) // 1 value: every entry ties
		if seed%3 == 0 {
			distinct = len(values) - 1 // no NaN
		}
		pushBias := 40 + rng.IntN(40)
		var got minHeap
		var want swapHeap
		for op := range 6000 {
			if op > 5000 {
				pushBias = 5 // drain
			}
			if rng.IntN(100) < pushBias {
				priority := values[rng.IntN(distinct)]
				got.push(op, priority)
				want.push(op, priority)
			} else {
				gotState, gotOK := got.pop()
				wantState, wantOK := want.pop()
				if gotState != wantState || gotOK != wantOK {
					t.Fatalf("seed %d op %d: popped (%d, %v), want (%d, %v)", seed, op, gotState, gotOK, wantState, wantOK)
				}
			}
			if !sameItems(got.items, want.items) {
				t.Fatalf("seed %d op %d: entries %v, want %v", seed, op, got.items, want.items)
			}
		}
	}
}

// blockedRef is nodeBlocked and edgeBlocked as they were before they returned early on a node or
// edge no obstacle covers (and nothing extra is added there).
func (g *grid) blockedRef(n int, edge, horizontal bool, q *gridQuery) bool {
	var count int
	switch {
	case !edge:
		count = int(g.node[n])
	case horizontal:
		count = int(g.right[n])
	default:
		count = int(g.down[n])
	}
	if len(q.exempt) == 0 && len(q.extra) == 0 {
		return count > 0
	}
	i, j := n%g.nx, n/g.nx
	covers := func(r Rect) bool {
		switch {
		case !edge:
			return gridInside(r, g.xs[i], g.ys[j])
		case horizontal:
			return spansRight(r, g.xs[i], g.xs[i+1], g.ys[j])
		default:
			return spansDown(r, g.ys[j], g.ys[j+1], g.xs[i])
		}
	}
	if count > 0 {
		exempt := 0
		for _, r := range q.exempt {
			if covers(r) {
				exempt++
			}
		}
		if count > exempt {
			return true
		}
	}
	for _, r := range q.extra {
		if covers(r) {
			return true
		}
	}
	return false
}

// A node or edge is blocked as before for every mix of what covers it, what the query exempts and
// what it adds: bare queries, exempt only, extra only, both, on boxes whose sides sit on, a hair off
// and well off the grid's lines.
func TestBlockedChecksAgreeWithTheLongFormOnEveryNodeAndEdge(t *testing.T) {
	for seed := uint64(1); seed <= 40; seed++ {
		rng := rand.New(rand.NewPCG(seed, 5))
		line := func(n int) []float64 {
			out := make([]float64, n)
			at := 0.0
			for i := range out {
				at += float64(10 + rng.IntN(40))
				out[i] = at
			}
			return out
		}
		xs, ys := line(6+rng.IntN(8)), line(5+rng.IntN(8))
		box := func() Rect {
			side := func(lines []float64) (float64, float64) {
				a, b := lines[rng.IntN(len(lines))], lines[rng.IntN(len(lines))]
				if a > b {
					a, b = b, a
				}
				jitter := []float64{0, 0, 0.0005, -0.0005, 0.002, -0.002, 3}
				return a + jitter[rng.IntN(len(jitter))], b + jitter[rng.IntN(len(jitter))]
			}
			x0, x1 := side(xs)
			y0, y1 := side(ys)
			return Rect{X: x0, Y: y0, W: max(0, x1-x0), H: max(0, y1-y0)}
		}
		boxes := func(n int) []Rect {
			var out []Rect
			for range n {
				out = append(out, box())
			}
			return out
		}
		g := newGrid(xs, ys, boxes(rng.IntN(7)), nil)
		for _, q := range []gridQuery{
			{},
			{exempt: boxes(1 + rng.IntN(3))},
			{extra: boxes(1 + rng.IntN(3))},
			{exempt: boxes(1 + rng.IntN(3)), extra: boxes(1 + rng.IntN(3))},
		} {
			for n := range g.nx * g.ny {
				if got, want := g.nodeBlocked(n, &q), g.blockedRef(n, false, false, &q); got != want {
					t.Fatalf("seed %d node %d blocked %v, long form %v (query %+v)", seed, n, got, want, q)
				}
				for _, horizontal := range []bool{true, false} {
					if horizontal && n%g.nx == g.nx-1 || !horizontal && n/g.nx == g.ny-1 {
						continue // no edge off the grid
					}
					if got, want := g.edgeBlocked(n, horizontal, &q), g.blockedRef(n, true, horizontal, &q); got != want {
						t.Fatalf("seed %d edge %d (horizontal %v) blocked %v, long form %v (query %+v)", seed, n, horizontal, got, want, q)
					}
				}
			}
		}
		g.release()
	}
}
