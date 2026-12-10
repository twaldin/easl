package route

import (
	"fmt"
	"math"
	"math/rand/v2"
	"reflect"
	"sort"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// referenceOverlaps is Overlaps as it was first written: every solid object sorted by id, every
// pair tested.
func referenceOverlaps(objects map[string]model.Object, scope map[string]bool) [][]string {
	var solid []model.Object
	for _, o := range objects {
		if CountsForOverlaps(o) {
			solid = append(solid, o)
		}
	}
	sort.Slice(solid, func(i, j int) bool { return solid[i].ID < solid[j].ID })
	groupMembers := map[string]map[string]bool{}
	members := func(group model.Object) map[string]bool {
		if cached, ok := groupMembers[group.ID]; ok {
			return cached
		}
		all := map[string]bool{}
		for _, id := range LeafMembers(group.ID, objects) {
			all[id] = true
		}
		queue := []string{group.ID}
		for len(queue) > 0 {
			next := queue[len(queue)-1]
			queue = queue[:len(queue)-1]
			var props any
			if o, ok := objects[next]; ok {
				props = o.Props
			}
			spec, _ := ParseGroup(props)
			for _, member := range spec.Members {
				if o, ok := objects[member]; ok && o.Type == model.Group && !all[member] {
					all[member] = true
					queue = append(queue, member)
				}
			}
		}
		groupMembers[group.ID] = all
		return all
	}
	result := [][]string{}
	for i := range solid {
		a := &solid[i]
		for j := i + 1; j < len(solid); j++ {
			if scope != nil && !scope[a.ID] && !scope[solid[j].ID] {
				continue
			}
			b := &solid[j]
			if !a.Frame.Intersects(b.Frame) {
				continue
			}
			if a.Type == model.Group && members(*a)[b.ID] {
				continue
			}
			if b.Type == model.Group && members(*b)[a.ID] {
				continue
			}
			result = append(result, []string{a.ID, b.ID})
		}
	}
	return result
}

// overlapBoard is a board of tiles, shapes of every kind, hidden questions and groups (nested,
// overlapping, a member of two, one holding itself), on a grid coarse enough that frames touch,
// coincide and cover each other.
func overlapBoard(rng *rand.Rand, n int) map[string]model.Object {
	objects := map[string]model.Object{}
	ids := make([]string, n)
	for i := range ids {
		ids[i] = fmt.Sprintf("obj_%03d", rng.IntN(1000)+i*1000)
	}
	snap := func() float64 { return float64(rng.IntN(12) * 50) }
	for i, id := range ids {
		o := model.Object{ID: id, Frame: model.Frame{X: snap(), Y: snap(), W: float64(rng.IntN(5) * 50), H: float64(rng.IntN(5) * 50)}}
		switch rng.IntN(8) {
		case 0:
			o.Type, o.Props = model.Shape, map[string]any{"kind": "rect"}
		case 1:
			o.Type, o.Props = model.Shape, map[string]any{"kind": "ellipse", "fill": "solid"}
		case 2:
			o.Type, o.Props = model.Shape, map[string]any{"kind": "ink"}
		case 3:
			o.Type, o.Props = model.Question, map[string]any{"archived": rng.IntN(2) == 0}
		case 4:
			o.Type, o.Props = model.Arrow, map[string]any{}
		case 5:
			var members []any
			for range rng.IntN(4) {
				members = append(members, ids[rng.IntN(n)])
			}
			o.Type, o.Props = model.Group, map[string]any{"members": members}
		default:
			o.Type, o.Props = model.Note, map[string]any{"markdown": fmt.Sprint(i)}
		}
		objects[id] = o
	}
	return objects
}

func TestOverlapsMatchTheEveryPairReading(t *testing.T) {
	rng := rand.New(rand.NewPCG(7, 7))
	for round := range 400 {
		objects := overlapBoard(rng, 5+rng.IntN(60)+round%4*40)
		var ids []string
		for id := range objects {
			ids = append(ids, id)
		}
		sort.Strings(ids)
		scopes := []map[string]bool{nil, {}, {"obj_missing": true}}
		for range 4 {
			scope := map[string]bool{}
			for range 1 + rng.IntN(4) {
				scope[ids[rng.IntN(len(ids))]] = rng.IntN(5) > 0
			}
			scopes = append(scopes, scope)
		}
		// Broad scopes, which are swept: a share of the board (some ids switched off), all of it,
		// all of it and ids that are not on it, and more than the widest scope that is scanned.
		for _, share := range []int{2, 4, 1} {
			scope := map[string]bool{}
			for _, id := range ids {
				if rng.IntN(share) == 0 {
					scope[id] = rng.IntN(8) > 0
				}
			}
			scopes = append(scopes, scope)
		}
		everything := map[string]bool{"obj_missing": true}
		for _, id := range ids {
			everything[id] = true
		}
		scopes = append(scopes, everything)
		for _, scope := range scopes {
			want := referenceOverlaps(objects, scope)
			if got := overlaps(objects, scope); !reflect.DeepEqual(got, want) {
				t.Fatalf("round %d scope %v:\n got %v\nwant %v", round, scope, got, want)
			}
			if scope == nil {
				continue
			}
			// Both ways of finding a scope's pairs agree, whichever the scope's width picks.
			groups := &groupMembers{objects: objects, cache: map[string]map[string]bool{}}
			if got := sortedPairs(overlapsAmong(objects, scope, groups)); !reflect.DeepEqual(got, want) {
				t.Fatalf("round %d swept scope %v:\n got %v\nwant %v", round, scope, got, want)
			}
			var targets []solidFrame
			valid := map[string]bool{}
			for id, in := range scope {
				if o, ok := objects[id]; ok && in && CountsForOverlaps(o) {
					valid[id] = true
					targets = append(targets, solidOf(&o))
				}
			}
			if got := sortedPairs(overlapsWith(objects, targets, valid, groups)); !reflect.DeepEqual(got, want) {
				t.Fatalf("round %d scanned scope %v:\n got %v\nwant %v", round, scope, got, want)
			}
		}
		list := []string{}
		for id, in := range scopes[3] {
			if in {
				list = append(list, id)
			}
		}
		if got, want := Overlaps(objects, list), referenceOverlaps(objects, scopes[3]); !reflect.DeepEqual(got, want) {
			t.Fatalf("round %d Overlaps(%v):\n got %v\nwant %v", round, list, got, want)
		}
	}
}

func TestOverlapsKeepEdgeFrames(t *testing.T) {
	huge := math.MaxFloat64
	frames := []model.Frame{
		{X: 0, Y: 0, W: 100, H: 100},
		{X: 100, Y: 0, W: 100, H: 100}, // touches the first: no overlap
		{X: 50, Y: 50, W: 0, H: 0},     // a point inside the first
		{X: 50, Y: 50, W: -80, H: 100}, // a negative width
		{X: -huge, Y: -huge, W: huge, H: huge},
		{X: 0, Y: 0, W: huge, H: huge}, // MaxX overflows to +Inf
		{X: -huge, Y: 0, W: huge * 2, H: 100},
		{X: 25, Y: 25, W: 100, H: 100},
	}
	objects := map[string]model.Object{}
	for i, f := range frames {
		id := fmt.Sprintf("obj_%d", i)
		objects[id] = model.Object{ID: id, Type: model.Note, Frame: f}
	}
	for _, scope := range []map[string]bool{nil, {"obj_5": true}, {"obj_0": true, "obj_7": true}} {
		if got, want := overlaps(objects, scope), referenceOverlaps(objects, scope); !reflect.DeepEqual(got, want) {
			t.Errorf("scope %v:\n got %v\nwant %v", scope, got, want)
		}
	}
}

func overlapBenchmarkBoard(n int) map[string]model.Object {
	objects := map[string]model.Object{}
	for i := range n {
		id := fmt.Sprintf("obj_%04d", i)
		objects[id] = model.Object{ID: id, Type: model.Note, Frame: model.Frame{X: float64(i % 24 * 520), Y: float64(i / 24 * 420), W: 300, H: 200}}
	}
	return objects
}

// BenchmarkOverlaps is the overlap test of one object (what an object write answers with), then
// of every pair, on boards of 100, 200 and 600 objects.
func BenchmarkOverlaps(b *testing.B) {
	for _, n := range []int{100, 200, 600} {
		objects := overlapBenchmarkBoard(n)
		b.Run(fmt.Sprintf("objects=%d/one", n), func(b *testing.B) {
			b.ReportAllocs()
			for b.Loop() {
				Overlaps(objects, []string{"obj_0042"})
			}
		})
		b.Run(fmt.Sprintf("objects=%d/all", n), func(b *testing.B) {
			b.ReportAllocs()
			for b.Loop() {
				Overlaps(objects, nil)
			}
		})
	}
}

// BenchmarkOverlapsScoped is the overlap test of the first 1, 8, 9, 16, 64, 300 and 600 objects of
// a board of 600 disjoint tiles (what layout.check does for that many ids).
func BenchmarkOverlapsScoped(b *testing.B) {
	objects := overlapBenchmarkBoard(600)
	for _, n := range []int{1, 8, 9, 16, 64, 300, 600} {
		scope := make([]string, n)
		for i := range scope {
			scope[i] = fmt.Sprintf("obj_%04d", i)
		}
		b.Run(fmt.Sprintf("ids=%d", n), func(b *testing.B) {
			b.ReportAllocs()
			for b.Loop() {
				Overlaps(objects, scope)
			}
		})
	}
}
