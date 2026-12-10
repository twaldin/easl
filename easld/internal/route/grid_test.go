package route

import (
	"fmt"
	"maps"
	"math"
	"math/rand/v2"
	"reflect"
	"slices"
	"sync"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
)

// routingBits: all a routing gives and keeps, every float to the bit (-0 prints as such).
func routingBits(r *Result) string { return fmt.Sprintf("%v", *r) }

// nudged: the board with its first arrow's source 40 points to the right.
func nudged(objects map[string]model.Object) map[string]model.Object {
	out := maps.Clone(objects)
	arrow := sortedObjects(objects, func(o model.Object) bool { return o.Type == model.Arrow })[0]
	id := arrow.Props["from"].(map[string]any)["object"].(string)
	tile := out[id]
	tile.Frame.X += 40
	out[id] = tile
	return out
}

// A board routes the same, to the bit, on fresh scratch and on what boards larger and smaller
// than it left: from nothing, and again from that after a move (kept routes, passes 1–3 around
// them).
func TestABoardRoutesTheSameOnScratchOtherBoardsLeft(t *testing.T) {
	boards := []map[string]model.Object{signedZeroBoard().Objects, scratchBoard(1, 150, 30), scratchBoard(2, 12, 4), scratchBoard(3, 60, 12)}
	route := func(objects map[string]model.Object) [2]string {
		first := Geometry{Objects: objects}.Routing(nil)
		again := Geometry{Objects: nudged(objects), Settled: first}.Routing(nil)
		return [2]string{routingBits(first), routingBits(again)}
	}
	want := make([][2]string, len(boards))
	for i, objects := range boards {
		spare.Lock()
		spare.s = nil // the board's first grid gets new scratch
		spare.Unlock()
		want[i] = route(objects)
	}
	for range 3 {
		for i, objects := range boards {
			if route(objects) != want[i] {
				t.Fatalf("board %d routed differently on scratch other boards left", i)
			}
		}
	}
}

// A scratch whose generation wraps forgets every stamp, past len too: stamps a larger grid left
// there would match the generations it counts again.
func TestScratchForgetsEveryStampWhenItsGenerationWraps(t *testing.T) {
	fresh := func(states int) *scratch {
		return &scratch{best: make([]float64, states), parent: make([]int32, states), stamp: make([]uint32, states)}
	}
	// onGrid: an open n×n grid 20 apart searching on `s` as newScratch passes it on, and a query
	// across it.
	onGrid := func(n int, s *scratch) (*grid, gridQuery) {
		lines := make([]float64, n)
		for i := range lines {
			lines[i] = float64(i * 20)
		}
		g := newGrid(lines, lines, nil, nil)
		states := n * n * 4
		s.tables = g.scratch.tables
		s.best, s.parent, s.stamp = s.best[:states], s.parent[:states], s.stamp[:states]
		g.scratch = s
		end := lines[n-1]
		return g, gridQuery{
			starts: []port{{point: Point{-10, 0}, stub: Point{0, 0}, heading: 2}},
			goals:  []port{{point: Point{end + 10, end}, stub: Point{end, end}, heading: 0}},
			window: [4]int{0, n - 1, 0, n - 1},
		}
	}
	big, query := onGrid(30, fresh(30*30*4))
	want := big.search(query)
	// On its last generation, with stamps a larger grid left of the one it counts after wrapping,
	// over costs no route beats.
	s := fresh(30 * 30 * 4)
	for i := range s.stamp {
		s.stamp[i], s.best[i] = 2, -1
	}
	s.generation = math.MaxUint32
	small, smallQuery := onGrid(5, s)
	if small.search(smallQuery) == nil || s.generation != 1 {
		t.Fatalf("small grid: no route, or generation %d after wrapping", s.generation)
	}
	big, query = onGrid(30, s)
	for range 3 {
		got := big.search(query)
		if got == nil || !slices.Equal(got.nodes, want.nodes) || got.start != want.start || got.goal != want.goal ||
			math.Float64bits(got.cost) != math.Float64bits(want.cost) {
			t.Fatalf("routed %+v on wrapped scratch, %+v on fresh", got, want)
		}
	}
}

// Boards routed at once, on scratch passed among them, route as each does alone.
func TestBoardsRoutedAtOnceRouteAsEachAlone(t *testing.T) {
	boards := []map[string]model.Object{scratchBoard(4, 12, 4), scratchBoard(5, 48, 10), scratchBoard(6, 100, 16)}
	want := make([]string, len(boards))
	for i, objects := range boards {
		want[i] = routingBits(Geometry{Objects: objects}.Routing(nil))
	}
	var wg sync.WaitGroup
	for w := range 8 {
		wg.Go(func() {
			for k := range 6 {
				i := (w + k) % len(boards)
				if routingBits(Geometry{Objects: boards[i]}.Routing(nil)) != want[i] {
					t.Errorf("board %d routed differently alongside others", i)
				}
			}
		})
	}
	wg.Wait()
}

// The spare scratch goes once idle for its ttl, while grids take and put it at once; a drop armed
// before the last put leaves that put's scratch.
func TestTheSpareScratchGoesWhenIdle(t *testing.T) {
	held := func() *scratch {
		spare.Lock()
		defer spare.Unlock()
		return spare.s
	}
	withTTL := func(ttl time.Duration) {
		spare.Lock()
		spare.ttl = ttl
		spare.Unlock()
	}
	spare.Lock()
	ttl := spare.ttl
	spare.Unlock()
	t.Cleanup(func() { withTTL(ttl) })
	withTTL(10 * time.Millisecond)
	lines := []float64{0, 20, 40}
	var wg sync.WaitGroup
	for range 8 {
		wg.Go(func() {
			for i := range 50 {
				newGrid(lines, lines, nil, nil).release()
				if i%10 == 0 {
					time.Sleep(15 * time.Millisecond) // drops come due between takes and puts
				}
			}
		})
	}
	wg.Wait()
	for deadline := time.Now().Add(5 * time.Second); held() != nil; time.Sleep(time.Millisecond) {
		if time.Now().After(deadline) {
			t.Fatal("the spare scratch outstayed its ttl")
		}
	}
	withTTL(time.Hour)
	spare.Lock()
	stale := spare.seq
	spare.Unlock()
	newGrid(lines, lines, nil, nil).release()
	put := held()
	dropIdle(stale)
	if put == nil || held() != put {
		t.Fatal("a drop armed before the last put took its scratch")
	}
	dropIdle(stale + 1)
	if held() != nil {
		t.Fatal("the last put's drop left its scratch")
	}
}

// A grid built on the scratch another left, larger or smaller and dirtied by everything a grid
// does, starts with the tables and finds the routes of one on fresh scratch, whatever heap that
// scratch searched with.
func TestAGridOnUsedScratchIsAsOneOnFreshScratch(t *testing.T) {
	sides := []int{3, 9, 4, 14, 6, 14, 2, 11}
	for seed := uint64(1); seed <= 40; seed++ {
		rng := rand.New(rand.NewPCG(seed, 7))
		build := func(side int, rng *rand.Rand) (*grid, gridQuery) {
			lines := func() []float64 {
				out := make([]float64, side)
				at := 0.0
				for i := range out {
					at += float64(10 + rng.IntN(40))
					out[i] = at
				}
				return out
			}
			xs, ys := lines(), lines()
			var blocks []Rect
			for range rng.IntN(side*side/6 + 1) {
				x0, y0 := xs[rng.IntN(side)], ys[rng.IntN(side)]
				blocks = append(blocks, Rect{x0, y0, float64(rng.IntN(100)), float64(rng.IntN(100))})
			}
			var regions []Region
			if rng.IntN(2) == 0 {
				regions = append(regions, Region{Frame: Rect{xs[0], ys[0], xs[side-1] - xs[0], ys[side-1] - ys[0]}})
			}
			g := newGrid(xs, ys, blocks, regions)
			endX, endY := g.xs[g.nx-1], g.ys[g.ny-1]
			return g, gridQuery{
				starts:     []port{{point: Point{g.xs[0] - 10, g.ys[0]}, stub: Point{g.xs[0], g.ys[0]}, heading: 2}},
				goals:      []port{{point: Point{endX + 10, endY}, stub: Point{endX, endY}, heading: 0}},
				window:     [4]int{0, g.nx - 1, 0, g.ny - 1},
				congestion: true,
			}
		}
		for _, side := range sides {
			boardSeed := rng.Uint64()
			spare.Lock()
			spare.s = nil
			spare.Unlock()
			want, wantQuery := build(side, rand.New(rand.NewPCG(boardSeed, 1)))
			wantTables := want.tables
			wantTables.node = slices.Clone(want.node)
			wantTables.right = slices.Clone(want.right)
			wantTables.down = slices.Clone(want.down)
			wantTables.rightFactor = slices.Clone(want.rightFactor)
			wantTables.downFactor = slices.Clone(want.downFactor)
			wantTables.rightHugs = slices.Clone(want.rightHugs)
			wantTables.downHugs = slices.Clone(want.downHugs)
			wantTables.usedRight = slices.Clone(want.usedRight)
			wantTables.usedDown = slices.Clone(want.usedDown)
			wantFound := want.search(wantQuery)
			want.release()

			// What a grid leaves behind: every table filled, a long heap.
			spare.Lock()
			spare.s = nil
			spare.Unlock()
			dirty, _ := build(sides[int(boardSeed%uint64(len(sides)))], rand.New(rand.NewPCG(boardSeed+1, 2)))
			for _, table := range [][]uint16{dirty.node, dirty.right, dirty.down, dirty.usedRight, dirty.usedDown} {
				for i := range table {
					table[i] = uint16(i%5 + 1)
				}
			}
			for i := range dirty.rightFactor {
				dirty.rightFactor[i], dirty.downFactor[i] = 3, 5
				dirty.rightHugs[i], dirty.downHugs[i] = 2, 2
			}
			for i := range 50 {
				dirty.heap.push(i, float64(50-i))
			}
			dirty.release()

			got, gotQuery := build(side, rand.New(rand.NewPCG(boardSeed, 1)))
			if !reflect.DeepEqual(got.tables, wantTables) {
				t.Fatalf("seed %d, side %d: tables differ on used scratch", seed, side)
			}
			gotFound := got.search(gotQuery)
			if (gotFound == nil) != (wantFound == nil) {
				t.Fatalf("seed %d, side %d: route found on one scratch only", seed, side)
			}
			if gotFound != nil && (!slices.Equal(gotFound.nodes, wantFound.nodes) || gotFound.start != wantFound.start ||
				gotFound.goal != wantFound.goal || math.Float64bits(gotFound.cost) != math.Float64bits(wantFound.cost)) {
				t.Fatalf("seed %d, side %d: routed %+v on used scratch, %+v on fresh", seed, side, gotFound, wantFound)
			}
			got.release()
		}
	}
}

// A scratch keeps the open list's memory for the next grid, up to maxSpareHeap items.
func TestTheSpareScratchKeepsAHeapUpToACap(t *testing.T) {
	lines := []float64{0, 20, 40}
	for _, c := range []struct {
		items int
		kept  bool
	}{{100, true}, {maxSpareHeap + 1, false}} {
		spare.Lock()
		spare.s = nil
		spare.Unlock()
		g := newGrid(lines, lines, nil, nil)
		g.heap.items = make([]heapItem, 3, c.items)
		g.release()
		spare.Lock()
		s := spare.s
		spare.Unlock()
		if s == nil || len(s.heap.items) != 0 || (cap(s.heap.items) == c.items) != c.kept {
			t.Fatalf("a heap of %d items: spare holds %v", c.items, s)
		}
	}
}
