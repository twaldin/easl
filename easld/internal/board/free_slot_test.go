package board

import (
	"fmt"
	"math"
	"math/rand/v2"
	"slices"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// slotQuery is one call of freeSlotAmong.
type slotQuery struct {
	w, h    float64
	anchor  model.Frame
	beside  bool
	minimum *Size
	order   []side
	blocked []model.Frame
	screen  *model.Frame
	within  *float64
}

func (q slotQuery) String() string {
	s := fmt.Sprintf("%vx%v beside=%v anchor=%v order=%v %d blocked", q.w, q.h, q.beside, q.anchor, q.order, len(q.blocked))
	if q.minimum != nil {
		s += fmt.Sprintf(" minimum=%v", *q.minimum)
	}
	if q.screen != nil {
		s += fmt.Sprintf(" screen=%v", *q.screen)
	}
	if q.within != nil {
		s += fmt.Sprintf(" within=%v", *q.within)
	}
	return s
}

// slotCostOf is how freeSlot ranks a slot (cut: cut down onto the screen): the old search's cost
// closure, verbatim.
func slotCostOf(q slotQuery) func(model.Frame, bool) slotCost {
	w, h, anchor, beside, order, screen := q.w, q.h, q.anchor, q.beside, q.order, q.screen
	gap := PlacementGap
	indexOf := func(s side) int {
		for i, x := range order {
			if x == s {
				return i
			}
		}
		return len(order)
	}
	return func(slot model.Frame, cut bool) slotCost {
		outside := 0.0
		if cut {
			outside = 1
		} else if screen != nil {
			switch {
			case screen.Contains(slot):
				outside = 0
			case !screen.Intersects(slot):
				outside = 4
			case slot.Y >= screen.Y && slot.Y < screen.MaxY():
				outside = 2
			default:
				outside = 3
			}
		}
		if !beside {
			return slotCost{outside, 0, 0, math.Hypot(slot.X-anchor.X, slot.Y-anchor.Y), slot.Y, slot.X}
		}
		dx := math.Max(0, math.Max(anchor.X-slot.MaxX(), slot.X-anchor.MaxX()))
		dy := math.Max(0, math.Max(anchor.Y-slot.MaxY(), slot.Y-anchor.MaxY()))
		distance := math.Round(math.Hypot(dx, dy))
		var s side
		var ix, iy float64
		switch {
		case slot.X >= anchor.MaxX():
			s, ix, iy = sideRight, anchor.MaxX()+gap, anchor.Y
		case slot.Y >= anchor.MaxY():
			s, ix, iy = sideBelow, anchor.X, anchor.MaxY()+gap
		case slot.MaxX() <= anchor.X:
			s, ix, iy = sideLeft, anchor.X-w-gap, anchor.Y
		default:
			s, ix, iy = sideAbove, anchor.X, anchor.Y-h-gap
		}
		if distance > NearbyDistance {
			outside = 5
		}
		return slotCost{outside, distance, float64(indexOf(s)), math.Hypot(slot.X-ix, slot.Y-iy), slot.Y, slot.X}
	}
}

// freeSlotEveryCandidate is freeSlotAmong as it was before it pruned: every candidate slot
// tried, sets kept as maps, so in no set order. But for three changes, which freeSlotAmong makes
// too. A NaN edge is no candidate: a slot there misses every frame and costs NaN, so the old
// search kept it or a real slot by map order. A slot no board file holds, at an infinite origin
// or of a size that is not finite, is never taken, and one that costs NaN is taken only when no
// slot that costs a number is clear (slotCost.rank): the old search kept one that costs NaN or a
// real slot by map order, and took one at an infinite origin over one at a finite origin as far.
// And where no slot that costs a number is clear, the edges left of and above the obstacles are
// taken again rounded clear of them (clearedEdge), and those slots tried too: the old search's
// could round back inside an obstacle and leave only slots at an infinite origin clear. So where
// the old search answered a slot at a finite origin that costs a number, that is still the
// answer. ordered is whether every slot it ranked had a cost free of NaN: then only slots cut
// down to the same origin can tie, and the cost of the slot it answers does not hang on map order.
func freeSlotEveryCandidate(q slotQuery) (best model.Frame, found, ordered bool) {
	w, h, anchor, minimum, blocked, screen, within := q.w, q.h, q.anchor, q.minimum, q.blocked, q.screen, q.within
	candidates := func(outward bool) (xs, ys map[float64]bool) {
		xs, ys = map[float64]bool{}, map[float64]bool{}
		edge := func(set map[float64]bool, v float64) {
			if !math.IsNaN(v) {
				set[v] = true
			}
		}
		edge(xs, math.Round(anchor.X))
		edge(xs, math.Round(anchor.MaxX()-w))
		edge(ys, math.Round(anchor.Y))
		edge(ys, math.Round(anchor.MaxY()-h))
		for _, f := range blocked {
			left, top := f.X-w, f.Y-h
			if outward {
				left, top = clearedEdge(f.X, w), clearedEdge(f.Y, h)
			}
			edge(xs, math.Ceil(f.MaxX()))
			edge(xs, math.Floor(left))
			edge(ys, math.Ceil(f.MaxY()))
			edge(ys, math.Floor(top))
		}
		if screen != nil {
			edge(xs, math.Ceil(screen.X))
			edge(xs, math.Floor(screen.MaxX()-w))
			edge(ys, math.Ceil(screen.Y))
			edge(ys, math.Floor(screen.MaxY()-h))
		}
		return xs, ys
	}
	cost := slotCostOf(q)
	cutDown := func(slot model.Frame) (model.Frame, bool) {
		if minimum == nil || screen == nil || screen.Contains(slot) {
			return model.Frame{}, false
		}
		x, y := math.Max(slot.X, math.Ceil(screen.X)), math.Max(slot.Y, math.Ceil(screen.Y))
		c := model.Frame{X: x, Y: y, W: math.Min(slot.MaxX(), math.Floor(screen.MaxX())) - x, H: math.Min(slot.MaxY(), math.Floor(screen.MaxY())) - y}
		if c.W >= minimum.W && c.H >= minimum.H {
			return c, true
		}
		return model.Frame{}, false
	}
	var bestCost slotCost
	bestRank := 0
	ordered = true
	consider := func(slot model.Frame, cut bool) {
		if within != nil && math.Hypot(slot.X-anchor.X, slot.Y-anchor.Y) > *within {
			return
		}
		if !finite(slot) {
			return
		}
		c := cost(slot, cut)
		ordered = ordered && !slices.ContainsFunc(c[:], math.IsNaN)
		r := c.rank()
		if found && (r > bestRank || (r == bestRank && !c.less(bestCost))) {
			return
		}
		for _, f := range blocked {
			if f.Intersects(slot) {
				return
			}
		}
		best, bestCost, bestRank, found = slot, c, r, true
	}
	for _, outward := range []bool{false, true} {
		if outward && found && bestRank == 0 {
			break
		}
		xs, ys := candidates(outward)
		for x := range xs {
			for y := range ys {
				slot := model.Frame{X: x, Y: y, W: w, H: h}
				consider(slot, false)
				if smaller, ok := cutDown(slot); ok {
					consider(smaller, true)
				}
			}
		}
	}
	return best, found, ordered
}

func (q slotQuery) search() (model.Frame, bool) {
	return freeSlotAmong(q.w, q.h, q.anchor, q.beside, q.minimum, q.order, slices.Clone(q.blocked), q.screen, q.within)
}

// takes: slot is clear of every blocker and within reach.
func (q slotQuery) takes(slot model.Frame) bool {
	if q.within != nil && math.Hypot(slot.X-q.anchor.X, slot.Y-q.anchor.Y) > *q.within {
		return false
	}
	return !frameHits(slot, q.blocked)
}

// checkFreeSlot: freeSlotAmong finds a slot when the old search does, a clear one a board file
// holds, and of the old search's rank, which does not hang on map order: one that costs a number
// whenever a clear one does. Where the old search's answer does not hang on map order either, it
// is that answer to the bit, the sign of zero included; but between slots cut down to the same
// origin, which cost the same, it may be either. That is where every slot costs a number
// (ordered), or where the answer is of rank 0, which no slot that costs NaN keeps out; pinned
// reports either.
func checkFreeSlot(t *testing.T, name string, q slotQuery) (ordered, pinned bool) {
	t.Helper()
	want, wantFound, ordered := freeSlotEveryCandidate(q)
	got, found := q.search()
	if found != wantFound {
		t.Fatalf("%s: %v: found %v (%v), every candidate found %v (%v)", name, q, found, got, wantFound, want)
	}
	if !found {
		return ordered, ordered
	}
	if !finite(got) || !q.takes(got) {
		t.Fatalf("%s: %v: answered %v, not a slot it may take", name, q, got)
	}
	cost, cut := slotCostOf(q), func(f model.Frame) bool { return f.W != q.w || f.H != q.h }
	rank := func(f model.Frame) int { return cost(f, cut(f)).rank() }
	if rank(got) != rank(want) {
		t.Fatalf("%s: %v: freeSlotAmong = %v of rank %d, every candidate gives %v of rank %d", name, q, got, rank(got), want, rank(want))
	}
	pinned = ordered || rank(want) == 0
	if !pinned || sameBits(got, want) {
		return ordered, pinned
	}
	if cut(got) && cut(want) && cost(got, true) == cost(want, true) {
		return ordered, pinned
	}
	t.Fatalf("%s: %v: freeSlotAmong = %v (%v), every candidate gives %v (%v)", name, q, got, signs(got), want, signs(want))
	return ordered, pinned
}

var (
	besideOrder  = []side{sideRight, sideBelow, sideLeft, sideAbove}
	stackedOrder = []side{sideBelow, sideRight, sideLeft, sideAbove}
)

// grown is frames grown by PlacementGap on every side, as freeSlot blocks objects.
func grown(frames []model.Frame) []model.Frame {
	out := make([]model.Frame, len(frames))
	for i, f := range frames {
		out[i] = model.Frame{X: f.X - PlacementGap, Y: f.Y - PlacementGap, W: f.W + 2*PlacementGap, H: f.H + 2*PlacementGap}
	}
	return out
}

// randomQuery is a query of each kind callers make, at random, for a w×h tile among blocked:
// beside the tile at anchor (Place: in side order, or stacked below an answer), replacing anchor
// (PlaceIdeal), or replacing anchor within its longer side (RefitFrame). And one no caller makes
// but the search takes: beside anchor, within a reach of its origin.
func randomQuery(rng *rand.Rand, w, h float64, anchor model.Frame, blocked []model.Frame) slotQuery {
	q := slotQuery{w: w, h: h, anchor: anchor, order: besideOrder, blocked: blocked}
	reach := func() *float64 {
		v := math.Max(w, h) * rng.Float64() * 2
		return &v
	}
	switch rng.IntN(5) {
	case 0:
		q.beside = true
	case 1:
		q.beside, q.order = true, stackedOrder
	case 2:
		q.anchor = model.Frame{X: anchor.X, Y: anchor.Y, W: w, H: h}
	case 3:
		q.anchor = model.Frame{X: anchor.X, Y: anchor.Y, W: w, H: h}
		q.within = reach()
	default:
		q.beside, q.within = true, reach()
	}
	return q
}

func TestFreeSlotMatchesEveryCandidateOnBoards(t *testing.T) {
	rng := rand.New(rand.NewPCG(37, 41))
	for _, size := range []struct{ tiles, trials int }{{1, 20}, {2, 20}, {5, 40}, {12, 40}, {48, 40}, {120, 20}, {300, 4}} {
		for trial := range size.trials {
			frames := boardFrames(rng, size.tiles)
			anchor := frames[rng.IntN(len(frames))]
			w, h := float64(1+rng.IntN(700)), float64(1+rng.IntN(500))
			checkFreeSlot(t, fmt.Sprintf("tiles=%d trial=%d", size.tiles, trial), randomQuery(rng, w, h, anchor, grown(frames)))
		}
	}
}

// Small integer frames on a small field tie often: equal distances, equal edges, frames that
// touch without overlapping, empty and inside-out frames, and zeros of either sign, which a
// slot's origin keeps as the last edge that gave it, and which halves round to.
func TestFreeSlotMatchesEveryCandidateOnTies(t *testing.T) {
	rng := rand.New(rand.NewPCG(43, 47))
	signed := func(v float64) float64 {
		if v == 0 && rng.IntN(2) == 0 {
			return math.Copysign(0, -1)
		}
		return v
	}
	small := func(n, from int) float64 {
		v := signed(float64(rng.IntN(n) + from))
		if rng.IntN(5) == 0 {
			v += float64(rng.IntN(3)-1) / 2
		}
		return v
	}
	for trial := range 6000 {
		blocked := make([]model.Frame, 1+rng.IntN(20))
		for i := range blocked {
			blocked[i] = model.Frame{X: small(13, -6), Y: small(13, -6), W: small(6, 0), H: small(6, 0)}
			if rng.IntN(20) == 0 {
				blocked[i].W = -blocked[i].W
			}
		}
		anchor := model.Frame{X: small(9, -4), Y: small(9, -4), W: small(5, 0), H: small(5, 0)}
		checkFreeSlot(t, fmt.Sprintf("trial=%d", trial), randomQuery(rng, small(5, 0), small(5, 0), anchor, blocked))
	}
}

func TestFreeSlotMatchesEveryCandidateOnFractions(t *testing.T) {
	rng := rand.New(rand.NewPCG(53, 59))
	for trial := range 2000 {
		scale := math.Pow(10, float64(rng.IntN(9)-3))
		blocked := make([]model.Frame, 1+rng.IntN(30))
		for i := range blocked {
			blocked[i] = model.Frame{X: (rng.Float64() - 0.5) * scale, Y: (rng.Float64() - 0.5) * scale, W: rng.Float64() * scale / 3, H: rng.Float64() * scale / 3}
		}
		anchor := model.Frame{X: (rng.Float64() - 0.5) * scale, Y: (rng.Float64() - 0.5) * scale, W: rng.Float64() * scale / 4, H: rng.Float64() * scale / 4}
		checkFreeSlot(t, fmt.Sprintf("trial=%d", trial), randomQuery(rng, rng.Float64()*scale/4, rng.Float64()*scale/4, anchor, blocked))
	}
}

// However many tiles share their edges, they give few distinct candidates: fewer than an axis
// keeps without allocating, as many, or more, zeros of either sign among them.
func TestFreeSlotMatchesEveryCandidateOnSharedEdges(t *testing.T) {
	rng := rand.New(rand.NewPCG(61, 67))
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
		anchor := model.Frame{X: signed(float64(rng.IntN(9) - 4)), Y: signed(float64(rng.IntN(9) - 4)), W: float64(1 + rng.IntN(4)), H: float64(1 + rng.IntN(4))}
		checkFreeSlot(t, fmt.Sprintf("trial=%d", trial), randomQuery(rng, float64(1+rng.IntN(4)), float64(1+rng.IntN(4)), anchor, sharedEdges(rng, 2+rng.IntN(300), options)))
	}
	blocked := grown(append([]model.Frame{{W: 50, H: 50}}, sharedEdges(rng, 599, [][2]float64{{0, 10}, {30, 20}, {0, 50}})...))
	for _, q := range []slotQuery{
		{w: 20, h: 20, anchor: model.Frame{W: 50, H: 50}, beside: true, order: besideOrder, blocked: blocked},
		{w: 20, h: 20, anchor: model.Frame{X: 10, Y: 10, W: 20, H: 20}, order: besideOrder, blocked: blocked},
	} {
		checkFreeSlot(t, "three sizes", q)
	}
}

// A viewport ranks how much of a slot it shows before the slot's distance, and slots it cuts off
// can be cut down onto it to a minimum size. Every slot is still tried.
func TestFreeSlotMatchesEveryCandidateOnScreen(t *testing.T) {
	rng := rand.New(rand.NewPCG(71, 73))
	for trial := range 3000 {
		blocked := make([]model.Frame, rng.IntN(20))
		for i := range blocked {
			blocked[i] = model.Frame{X: float64(rng.IntN(41) - 20), Y: float64(rng.IntN(41) - 20), W: float64(rng.IntN(12)), H: float64(rng.IntN(12))}
		}
		anchor := model.Frame{X: float64(rng.IntN(21) - 10), Y: float64(rng.IntN(21) - 10), W: float64(1 + rng.IntN(8)), H: float64(1 + rng.IntN(8))}
		q := randomQuery(rng, float64(1+rng.IntN(16)), float64(1+rng.IntN(16)), anchor, blocked)
		q.screen = &model.Frame{X: float64(rng.IntN(21)-15) + 0.5, Y: float64(rng.IntN(21) - 15), W: float64(4 + rng.IntN(30)), H: float64(4+rng.IntN(30)) + 0.5}
		if rng.IntN(2) == 0 {
			q.minimum = &Size{float64(1 + rng.IntN(6)), float64(1 + rng.IntN(6))}
		}
		checkFreeSlot(t, fmt.Sprintf("trial=%d", trial), q)
	}
}

// Frames whose arithmetic overflowed carry infinities and NaN, and so do edges taken from them.
// A slot at a NaN edge misses every frame, but is no place for a tile, so it is no candidate.
// Beside or replacing a small finite anchor at a small size, as here, no slot costs NaN, and the
// answer is the old search's to the bit. Once the anchor or the size overflowed too, a slot can
// cost NaN, which no order ranks, so the old search's answer could hang on map order: every slot
// is still tried, and the answer is a slot to take that a board file holds, one that costs a
// number whenever a clear one does, and then the old search's to the bit.
func TestFreeSlotAmongOverflowedFrames(t *testing.T) {
	rng := rand.New(rand.NewPCG(79, 83))
	odd := []float64{math.NaN(), math.Inf(1), math.Inf(-1), math.MaxFloat64, -math.MaxFloat64, 1e308, -1e308}
	poisoned := func(v float64, often int) float64 {
		if rng.IntN(often) == 0 {
			return odd[rng.IntN(len(odd))]
		}
		return v
	}
	unordered, numbered, nanEdges := 0, 0, 0
	for trial := range 6000 {
		blocked := make([]model.Frame, 1+rng.IntN(20))
		for i := range blocked {
			blocked[i] = model.Frame{X: poisoned(float64(rng.IntN(13)-6), 8), Y: poisoned(float64(rng.IntN(13)-6), 8), W: poisoned(float64(rng.IntN(6)), 8), H: poisoned(float64(rng.IntN(6)), 8)}
		}
		anchor := model.Frame{X: float64(rng.IntN(9) - 4), Y: float64(rng.IntN(9) - 4), W: float64(1 + rng.IntN(4)), H: float64(1 + rng.IntN(4))}
		w, h := float64(1+rng.IntN(4)), float64(1+rng.IntN(4))
		overflowed := trial%2 == 1
		if overflowed {
			anchor = model.Frame{X: poisoned(anchor.X, 3), Y: poisoned(anchor.Y, 3), W: poisoned(anchor.W, 3), H: poisoned(anchor.H, 3)}
			w, h = poisoned(w, 6), poisoned(h, 6)
		}
		name := fmt.Sprintf("trial=%d", trial)
		if ordered, pinned := checkFreeSlot(t, name, randomQuery(rng, w, h, anchor, blocked)); !ordered {
			if !overflowed {
				t.Fatalf("%s: a slot beside a finite anchor costs NaN", name)
			}
			unordered++
			if pinned {
				numbered++
			}
		}
		for _, f := range blocked {
			if slices.ContainsFunc([]float64{f.MaxX(), f.X - w, f.MaxY(), f.Y - h}, math.IsNaN) {
				nanEdges++
				break
			}
		}
	}
	if unordered < 300 || numbered < 30 || nanEdges < 1500 {
		t.Fatalf("%d of 6000 trials had a slot a board file holds that costs NaN, %d of them a clear one that costs a number, %d a NaN edge", unordered, numbered, nanEdges)
	}
}

// Near the float range's end, a frame's edge less a size can round back inside it: every slot
// left of or above the frame there is blocked, and the old search could find only slots at an
// infinite origin. Where no slot that costs a number is clear, those edges are taken again
// rounded outward, and a slot there, which the first try never meets, is often the answer: with
// a reach, or with none, where the old search took a slot at +Inf. Here most frames are
// terminals whose right and bottom edges overflowed, at a size over twice the anchor's origin,
// whose edge less it rounds coarser than the frame's own.
func TestFreeSlotMatchesEveryCandidateOnGiantFrames(t *testing.T) {
	rng := rand.New(rand.NewPCG(89, 97))
	giant := func() float64 { return (0.1 + 0.9*rng.Float64()) * math.Pow(10, float64(306+rng.IntN(3))) }
	full := func() float64 { return math.MaxFloat64 * (0.95 + 0.05*rng.Float64()) }
	past := func(v float64) float64 { return math.Min(math.Abs(v)*(2+8*rng.Float64()), 1.7e308) }
	signed := func(v float64) float64 {
		if rng.IntN(2) == 0 {
			return -v
		}
		return v
	}
	outward, unreached, none := 0, 0, 0
	for trial := range 4000 {
		frames := make([]model.Frame, 1+rng.IntN(2))
		for i := range frames {
			frames[i] = model.Frame{X: giant(), Y: giant(), W: full(), H: full()}
			if rng.IntN(4) == 0 {
				frames[i] = model.Frame{X: signed(giant()), Y: signed(giant()), W: giant(), H: giant()}
			}
		}
		anchor := frames[rng.IntN(len(frames))]
		q := randomQuery(rng, past(anchor.X), past(anchor.Y), anchor, grown(frames))
		checkFreeSlot(t, fmt.Sprintf("trial=%d", trial), q)
		got, found := q.search()
		if !found {
			none++
			continue
		}
		for _, f := range q.blocked {
			left, top := math.Floor(clearedEdge(f.X, q.w)), math.Floor(clearedEdge(f.Y, q.h))
			if (got.X == left && left != math.Floor(f.X-q.w)) || (got.Y == top && top != math.Floor(f.Y-q.h)) {
				outward++
				if q.within == nil {
					unreached++
				}
				break
			}
		}
	}
	if outward < 150 || unreached < 15 || none < 100 {
		t.Fatalf("of 4000 trials, %d answered a slot at an edge rounded outward, %d of them with no reach, and %d none", outward, unreached, none)
	}
}

func TestFreeSlotEdgeCases(t *testing.T) {
	negativeZero := math.Copysign(0, -1)
	tile := model.Frame{W: 100, H: 100}
	within := func(v float64) *float64 { return &v }
	overflowed := model.Frame{X: 1e308, W: 1e308, H: 100}
	giant := model.Frame{X: 2e307, Y: 2e307, W: 1.7e308, H: 1.7e308}
	everywhere := model.Frame{X: -math.MaxFloat64, Y: -math.MaxFloat64, W: math.Inf(1), H: math.Inf(1)}
	cases := []struct {
		name  string
		query slotQuery
		want  *model.Frame // nil: not found
	}{
		{name: "right of a lone tile", want: &model.Frame{X: 124, W: 50, H: 50},
			query: slotQuery{w: 50, h: 50, anchor: tile, beside: true, order: besideOrder, blocked: grown([]model.Frame{tile})}},
		{name: "below a lone answer", want: &model.Frame{Y: 124, W: 50, H: 50},
			query: slotQuery{w: 50, h: 50, anchor: tile, beside: true, order: stackedOrder, blocked: grown([]model.Frame{tile})}},
		// A wall takes the right: below is nearer than past it.
		{name: "right taken", want: &model.Frame{Y: 124, W: 50, H: 50},
			query: slotQuery{w: 50, h: 50, anchor: tile, beside: true, order: besideOrder, blocked: grown([]model.Frame{tile, {X: 124, Y: -500, W: 10, H: 1000}})}},
		// Hemmed in closer than the gap on every side: the nearest slot is past the wall.
		{name: "walled in", want: &model.Frame{X: 136, Y: 14, W: 50, H: 50},
			query: slotQuery{w: 50, h: 50, anchor: tile, beside: true, order: besideOrder, blocked: grown([]model.Frame{tile,
				{X: 110, Y: -500, W: 2, H: 1000}, {X: -12, Y: -500, W: 2, H: 1000}, {X: -500, Y: 110, W: 1000, H: 2}, {X: -500, Y: -12, W: 1000, H: 2}})}},
		{name: "replacing", want: &model.Frame{X: 124, Y: 10, W: 50, H: 50},
			query: slotQuery{w: 50, h: 50, anchor: model.Frame{X: 60, Y: 10, W: 50, H: 50}, order: besideOrder, blocked: grown([]model.Frame{tile})}},
		{name: "nothing within reach",
			query: slotQuery{w: 50, h: 50, anchor: model.Frame{X: 60, Y: 10, W: 50, H: 50}, order: besideOrder, blocked: grown([]model.Frame{tile}), within: within(63)}},
		{name: "just within reach", want: &model.Frame{X: 124, Y: 10, W: 50, H: 50},
			query: slotQuery{w: 50, h: 50, anchor: model.Frame{X: 60, Y: 10, W: 50, H: 50}, order: besideOrder, blocked: grown([]model.Frame{tile}), within: within(64)}},
		// The slot's X is 0 from the anchor and -0 from a later edge (ceil of -0.5): the last stays.
		{name: "negative zero edge after zero", want: &model.Frame{X: negativeZero, Y: -74, W: 50, H: 50},
			query: slotQuery{w: 50, h: 50, anchor: model.Frame{W: 50, H: 50}, order: besideOrder,
				blocked: grown([]model.Frame{{X: -10, W: 120, H: 100}, {X: -500, Y: 600, W: 475.5, H: 1}})}},
		// And -0 from the anchor (round of -0.4), then 0 from a later edge.
		{name: "zero edge after negative zero", want: &model.Frame{X: 0, Y: -74, W: 50, H: 50},
			query: slotQuery{w: 50, h: 50, anchor: model.Frame{X: -0.4, W: 50, H: 50}, order: besideOrder,
				blocked: grown([]model.Frame{{X: -10, W: 120, H: 100}, {X: -500, Y: 600, W: 476, H: 1}})}},
		// A slot at the NaN edge would miss everything; the nearest real one wins.
		{name: "NaN edge", want: &model.Frame{X: 124, W: 50, H: 50},
			query: slotQuery{w: 50, h: 50, anchor: tile, beside: true, order: besideOrder, blocked: grown([]model.Frame{tile, {X: math.NaN(), Y: 500, W: 1, H: 1}})}},
		// +Inf plus -Inf: the frame's right edge is NaN, its left one +Inf.
		{name: "infinities cancelled", want: &model.Frame{X: 124, W: 50, H: 50},
			query: slotQuery{w: 50, h: 50, anchor: tile, beside: true, order: besideOrder, blocked: grown([]model.Frame{tile, {X: math.Inf(1), Y: 500, W: math.Inf(-1), H: 1}})}},
		// Every field finite, but the terminal's right edge is +Inf: a slot at +Inf beside it is
		// clear, met first or last, and costs NaN. The nearest slot at a finite origin is at
		// 1e308 itself, to its left: 1e308 + 40 rounds to 1e308, where the grown terminal starts.
		{name: "anchor's right edge overflowed", want: &model.Frame{X: 1e308, W: 40, H: 40},
			query: slotQuery{w: 40, h: 40, anchor: overflowed, beside: true, order: besideOrder, blocked: grown([]model.Frame{overflowed})}},
		{name: "stacked on an answer whose right edge overflowed", want: &model.Frame{X: 1e308, W: 280, H: 266},
			query: slotQuery{w: 280, h: 266, anchor: overflowed, beside: true, order: stackedOrder, blocked: grown([]model.Frame{overflowed})}},
		// Its right and bottom edges are +Inf, and 2e307 - 1e308 rounds to -8e307, whose 1e308
		// slot ends past 2e307: the first try finds only slots at +Inf clear. Rounded outward,
		// the edge is a slot clear of it.
		{name: "left of a giant terminal", want: &model.Frame{X: -8.000000000000001e307, Y: 2e307, W: 1e308, H: 1e308},
			query: slotQuery{w: 1e308, h: 1e308, anchor: giant, beside: true, order: besideOrder, blocked: grown([]model.Frame{giant})}},
		{name: "stacked on a giant answer", want: &model.Frame{X: -8.000000000000001e307, Y: 2e307, W: 1e308, H: 1e308},
			query: slotQuery{w: 1e308, h: 1e308, anchor: giant, beside: true, order: stackedOrder, blocked: grown([]model.Frame{giant})}},
		{name: "replacing beside a giant terminal", want: &model.Frame{X: -5e307, Y: -8.000000000000001e307, W: 1e308, H: 1e308},
			query: slotQuery{w: 1e308, h: 1e308, anchor: model.Frame{X: -5e307, Y: -5e307, W: 1e308, H: 1e308}, order: besideOrder, blocked: grown([]model.Frame{giant})}},
		// Only slots at an infinite origin are clear, which no board file holds: none is found,
		// and so neither where a giant terminal's edges are rounded outward too.
		{name: "only infinite origins clear",
			query: slotQuery{w: 1e308, h: 1e308, anchor: model.Frame{W: 10, H: 10}, beside: true, order: besideOrder, blocked: []model.Frame{everywhere}}},
		{name: "only infinite origins clear beside a giant terminal",
			query: slotQuery{w: 1e308, h: 1e308, anchor: giant, beside: true, order: besideOrder, blocked: append(grown([]model.Frame{giant}), everywhere)}},
		{name: "only infinite origins clear replacing",
			query: slotQuery{w: 1e308, h: 1e308, anchor: model.Frame{W: 1e308, H: 1e308}, order: besideOrder, blocked: append(grown([]model.Frame{giant}), everywhere)}},
		// Nor of a size that is not finite.
		{name: "infinite size",
			query: slotQuery{w: math.Inf(1), h: 10, anchor: tile, beside: true, order: besideOrder, blocked: grown([]model.Frame{tile})}},
		// A finite anchor and size, but every clear slot is +Inf away (Hypot overflows): the old
		// search took the one at (-Inf, -Inf), whose Y and X are least. Of those at a finite
		// origin, the least Y, then X.
		{name: "as far as an infinite origin", want: &model.Frame{X: 7.976931348623157e307, Y: -math.MaxFloat64, W: 1e308, H: 1e308},
			query: slotQuery{w: 1e308, h: 1e308, anchor: model.Frame{X: -math.MaxFloat64, Y: -math.MaxFloat64, W: 10, H: 10}, order: besideOrder,
				blocked: []model.Frame{{X: -1e308, Y: -1e308, W: math.MaxFloat64, H: math.MaxFloat64}}}},
		{name: "nothing blocks", want: &model.Frame{X: 7, Y: 9, W: 50, H: 50},
			query: slotQuery{w: 50, h: 50, anchor: model.Frame{X: 7, Y: 9, W: 50, H: 50}, order: besideOrder}},
	}
	if !roundsBack(grown([]model.Frame{giant}), 1e308, 1e308) {
		t.Fatal("the giant terminal's edges less 1e308 do not round back inside it")
	}
	for _, c := range cases {
		checkFreeSlot(t, c.name, c.query)
		got, found := c.query.search()
		if c.want == nil {
			if found {
				t.Fatalf("%s: found %v", c.name, got)
			}
			continue
		}
		if !found || !sameBits(got, *c.want) {
			t.Fatalf("%s: freeSlotAmong = %v %v (%v), want %v (%v)", c.name, got, found, signs(got), *c.want, signs(*c.want))
		}
	}
}

// On a board, a 1e308 tile beside a terminal at 2e307 that is 1.7e308 wide and high lands just
// left of it, clear of it, where the old search put it at +Inf. Where tiles reaching past the
// float range leave no slot of that size a board file holds, freeSlot finds none, and the tile
// goes at the center anyway, beside a caller or not. A tile whose right edge overflowed grows in
// place from a corner a board file holds: from its top-right, at +Inf less its width, it would
// cover nothing; grown to a width past the float range, it has no such frame, and is refused.
// The board saves after each.
func TestPlacementPastTheFloatRange(t *testing.T) {
	saves := func(b *Board, what string) {
		t.Helper()
		if _, err := b.Snapshot().Encode(); err != nil {
			t.Fatalf("%s: the board does not save: %v", what, err)
		}
	}
	b := New("brd", "/r")
	term, _ := b.Create(model.Terminal, map[string]any{}, frame(2e307, 2e307, 1.7e308, 1.7e308), "", "")
	left := model.Frame{X: -8.000000000000001e307, Y: 2e307, W: 1e308, H: 1e308}
	for _, stacking := range []bool{false, true} {
		if got := b.Place(1e308, 1e308, term.ID, nil, stacking); got != left || got.Intersects(term.Frame) {
			t.Fatalf("beside the giant terminal, stacking %v: %v, want %v", stacking, got, left)
		}
	}
	b.Create(model.Note, map[string]any{"markdown": "n"}, &left, "", term.ID)
	saves(b, "beside the giant terminal")

	m := math.MaxFloat64
	covered := New("brd", "/r")
	var corner model.Object
	for _, at := range [][2]float64{{-m, -m}, {1e293, -m}, {-m, 1e293}, {1e293, 1e293}} {
		corner, _ = covered.Create(model.Terminal, map[string]any{}, frame(at[0], at[1], m, m), "", "")
	}
	if got, ok := covered.freeSlot(1e308, 1e308, corner.Frame, true, nil, besideOrder, nil, nil); ok {
		t.Fatalf("on the covered board freeSlot found %v", got)
	}
	center := model.Frame{X: -5e307, Y: -5e307, W: 1e308, H: 1e308}
	for _, caller := range []string{corner.ID, ""} {
		if got := covered.Place(1e308, 1e308, caller, nil, true); got != center {
			t.Fatalf("on the covered board, caller %q: %v, want %v", caller, got, center)
		}
	}
	covered.Create(model.Note, map[string]any{"markdown": "n"}, &center, "", corner.ID)
	saves(covered, "on the covered board")

	grow := New("brd", "/r")
	tile, _ := grow.Create(model.Note, map[string]any{"markdown": "x"}, frame(1e308, 0, 1e308, 100), "", "")
	grow.Create(model.Note, map[string]any{"markdown": "y"}, frame(1e308, 120, 1e300, 10), "", "")
	got, err := grow.RefitFrame(tile.ID, 1e301, 150)
	if want := (model.Frame{X: 1e308, Y: -50, W: 1e301, H: 150}); err != nil || got != want {
		t.Fatalf("grown in place: %v %v, want %v", got, err, want)
	}
	if _, err := grow.Update(tile.ID, nil, &got, nil, nil, "", ""); err != nil {
		t.Fatal(err)
	}
	saves(grow, "grown in place")
	if got, err := grow.RefitFrame(tile.ID, math.Inf(1), 150); err == nil {
		t.Fatalf("grown in place to an infinite width: %v", got)
	}
}
