package route

import (
	"fmt"
	"maps"
	"math"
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
