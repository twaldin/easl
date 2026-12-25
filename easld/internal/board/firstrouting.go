package board

import (
	"sync"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
)

// FirstRouting is an open board's first routing. It searches a route for every arrow, seconds of
// work on a large board, where each routing after it starts from the last: so it is made from a
// copy of the board, with the registry's lock let go, by whichever request needs it first. Make,
// then Keep.
type FirstRouting struct {
	board    *Board
	geometry route.Geometry
	// edits is the board's when it was copied (Board.edits).
	edits  uint64
	once   sync.Once
	result *route.Result
}

// FirstRouting is the first routing for the caller to make before it reads any of the board's
// arrows, the same one for every caller until it is kept; nil once the board is routed. It starts
// from the routing easld saved of the board, if it did (restoreRoutes).
func (b *Board) FirstRouting() *FirstRouting {
	if b.settled != nil && !b.settled.Restored() {
		return nil
	}
	if b.routing != nil {
		return b.routing
	}
	objects := make(map[string]model.Object, len(b.objects))
	for id, o := range b.objects {
		objects[id] = o.Clone()
	}
	labels, _ := b.LabelSizes(b.Texts)
	b.routing = &FirstRouting{board: b, geometry: route.Geometry{Objects: objects, LabelSizes: labels, Settled: b.settled}, edits: b.edits}
	return b.routing
}

// Make routes, or waits for the caller that does. The registry's lock must not be held.
func (f *FirstRouting) Make() {
	f.once.Do(func() { f.result = f.geometry.SettledRouting(nil) })
}

// Keep gives the board the routing made, with the registry's lock held: what the board's next
// routing starts from, or is, when nothing routing reads has changed meanwhile. One that was never
// finished (a panic) is dropped, for the next caller to make again.
func (f *FirstRouting) Keep() {
	b := f.board
	if b.routing != f {
		return
	}
	b.routing = nil
	if f.result != nil && (b.settled == nil || b.settled.Restored()) {
		b.settled, b.first = f.result, f
	}
}

// taken is the routing f made when it is still the board's, with its arrows' chips at labels.
func (f *FirstRouting) taken(labels map[string]route.Size) (*route.Result, bool) {
	return f.result, f.edits == f.board.edits && sameSizes(f.geometry.LabelSizes, labels)
}
