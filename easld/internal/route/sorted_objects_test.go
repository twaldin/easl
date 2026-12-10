package route

import (
	"math/rand/v2"
	"reflect"
	"sort"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// referenceSortedObjects is sortedObjects as it was first written: the kept objects copied out,
// then the copies sorted by id.
func referenceSortedObjects(objects map[string]model.Object, keep func(model.Object) bool) []model.Object {
	var out []model.Object
	for _, o := range objects {
		if keep(o) {
			out = append(out, o)
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	return out
}

func TestSortedObjectsMatchesSortingCopies(t *testing.T) {
	rng := rand.New(rand.NewPCG(5, 5))
	// Ids that order by their bytes, not by length, case or rune: a prefix before what extends
	// it, digits before letters, upper case first, a NUL, multi-byte runes last, and no id.
	odd := map[string]model.Object{}
	for i, id := range []string{"obj_10", "obj_9", "obj_1", "obj_", "Obj_1", "obj_1\x00", "obj_é", "obj_e\u0301", "obj_z", "a", ""} {
		odd[id] = model.Object{ID: id, Type: model.Note, Frame: model.Frame{X: float64(i * 20), W: 10, H: 10}, Props: map[string]any{"markdown": id}}
	}
	boards := map[string]map[string]model.Object{
		"empty": {}, "one object": overlapBoard(rng, 1), "odd ids": odd,
		"40 objects": overlapBoard(rng, 40), "600 objects": overlapBoard(rng, 600), "arrows and groups": scratchBoard(3, 120, 30),
	}
	keeps := map[string]func(model.Object) bool{
		"every":         func(model.Object) bool { return true },
		"none":          func(model.Object) bool { return false },
		"arrows":        func(o model.Object) bool { return o.Type == model.Arrow },
		"blocks routes": BlocksRoutes,
		"groups":        func(o model.Object) bool { return o.Type == model.Group && o.Frame.W > 0 && o.Frame.H > 0 },
	}
	for board, objects := range boards {
		for kept, keep := range keeps {
			got, want := sortedObjects(objects, keep), referenceSortedObjects(objects, keep)
			if len(got) != len(want) {
				t.Errorf("%s, %s: %d objects, want %d", board, kept, len(got), len(want))
				continue
			}
			for i := range want {
				if !reflect.DeepEqual(got[i], want[i]) {
					t.Errorf("%s, %s: object %d is %q, want %q", board, kept, i, got[i].ID, want[i].ID)
					break
				}
			}
		}
	}
}
