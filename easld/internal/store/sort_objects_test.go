package store

import (
	"math/rand/v2"
	"slices"
	"sort"
	"strconv"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// SortObjects orders by z then id and leaves objects equal in both as they were, whatever the
// permutation that takes the list there.
func TestSortObjectsIsAStableSortByZThenID(t *testing.T) {
	rng := rand.New(rand.NewPCG(3, 3))
	ids := []string{"a", "b", "obj_1", "obj_2", "obj_10", ""}
	for n := range 300 {
		list := make([]model.Object, rng.IntN(60))
		for i := range list {
			// Few distinct keys: many objects tie on both, and Rev says which came first.
			list[i] = model.Object{ID: ids[rng.IntN(len(ids))], Z: float64(rng.IntN(4)) * 0.5, Rev: i}
		}
		want := slices.Clone(list)
		sort.SliceStable(want, func(i, j int) bool {
			if want[i].Z != want[j].Z {
				return want[i].Z < want[j].Z
			}
			return want[i].ID < want[j].ID
		})
		SortObjects(list)
		if !slices.EqualFunc(list, want, func(a, b model.Object) bool { return a.ID == b.ID && a.Z == b.Z && a.Rev == b.Rev }) {
			t.Fatalf("case %d: got %v, want %v", n, list, want)
		}
	}
}

// BenchmarkSortObjects orders a board of 600 objects as a board file's save and a board read do.
func BenchmarkSortObjects(b *testing.B) {
	rng := rand.New(rand.NewPCG(1, 1))
	shuffled := make([]model.Object, 600)
	for i := range shuffled {
		shuffled[i] = model.Object{ID: "obj_" + strconv.Itoa(i), Z: float64(i), Rev: 1, Props: map[string]any{"title": "x"}}
	}
	rng.Shuffle(len(shuffled), func(i, j int) { shuffled[i], shuffled[j] = shuffled[j], shuffled[i] })
	list := make([]model.Object, len(shuffled))
	b.ReportAllocs()
	for b.Loop() {
		copy(list, shuffled)
		SortObjects(list)
	}
}
