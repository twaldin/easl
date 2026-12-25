package mention

import (
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// tried is how many frames t tries for a query: those of each leaf whose bounds, and whose
// parents' bounds, it reaches.
func tried(t *frameTree, reaches func(extent) bool) int {
	if !reaches(t.bounds) {
		return 0
	}
	if t.low == nil {
		return len(t.frames)
	}
	return tried(t.low, reaches) + tried(t.high, reaches)
}

// A poll tries every object on the board against the shapes a message mentions, with the
// registry's lock held, so each may be tried only against the shapes near it.
func TestFrameTreeTriesOnlyTheFramesNearAQuery(t *testing.T) {
	const most = 8
	meets := func(f model.Frame) func(extent) bool {
		e := extentOf(f)
		return e.meets
	}
	check := func(name string, tree *frameTree, queries int, query func(int) func(extent) bool) {
		t.Helper()
		worst := 0
		for i := range queries {
			worst = max(worst, tried(tree, query(i)))
		}
		if worst > most {
			t.Errorf("%s: a query tries %d frames, more than %d", name, worst, most)
		}
	}

	shapes := make([]model.Frame, 512)
	column := func(i int) model.Frame { return model.Frame{Y: 1000 + float64(i)*100, W: 60, H: 60} }
	for i := range shapes {
		shapes[i] = column(i * 97)
	}
	check("shapes in a column", newFrameTree(shapes), 50_000, func(i int) func(extent) bool { return meets(column(i)) })

	for i := range shapes {
		shapes[i] = model.Frame{X: float64(i) * 100, Y: 1000, W: 60, H: 60}
	}
	check("points beside a row", newFrameTree(shapes), 50_000, func(i int) func(extent) bool {
		return meets(model.Frame{X: float64(i%512)*100 + 80, Y: 2000 + float64(i/512)*10})
	})

	// Wide and tall in turn, all centred alike: only their edges part them.
	for i := range shapes {
		long, thin := 400+float64(i/2), 10-float64(i/2)*0.03
		shapes[i] = model.Frame{X: 5000 - long/2, Y: 5000 - thin/2, W: long, H: thin}
		if i%2 == 1 {
			shapes[i] = model.Frame{X: 5000 - thin/2, Y: 5000 - long/2, W: thin, H: long}
		}
	}
	check("shapes centred alike", newFrameTree(shapes), 170*170, func(i int) func(extent) bool {
		return meets(model.Frame{X: 5020 + float64(i%170), Y: 5020 + float64(i/170), W: 2, H: 2})
	})
}
