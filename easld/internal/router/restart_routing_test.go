package router

import (
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"syscall"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
)

// restarted is the board of r in an easld started after r's has stopped as it does (Flush).
func restarted(t *testing.T, r *Router, b *board.Board) (*Router, *board.Board) {
	t.Helper()
	r.reg.Flush()
	reg := board.NewRegistry(r.reg.Store.Dir, time.Hour, "")
	next := New(reg)
	reg.Mu.Lock()
	defer reg.Mu.Unlock()
	opened, err := reg.Open(b.Root())
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { reg.Store.Cancel(opened.ID()) })
	return next, opened
}

// Boards read the same whether or not easld restarted since: with edits its last routing hadn't seen
// too, and between two reads of one change, the second of which may route some arrows again.
func TestARestartKeepsTheRouting(t *testing.T) {
	settled := false // whether some change took two reads to settle
	for seed := range uint64(3) {
		objects := arrowBoardObjects(seed, 48, 40)
		stays, a := openArrowBoard(t, objects)
		restarts, b := openArrowBoard(t, objects)
		rng := rand.New(rand.NewPCG(seed, 3))
		read := func(when string, restart bool) any {
			t.Helper()
			if restart {
				restarts, b = restarted(t, restarts, b)
				when += " after a restart"
			}
			var got [2]any
			for i, side := range []struct {
				r *Router
				b *board.Board
			}{{stays, a}, {restarts, b}} {
				got[i] = withoutStamps(callOK(t, side.r, "board.get", map[string]any{"board": side.b.ID()})["objects"])
			}
			if !model.Equal(got[0], got[1]) {
				t.Fatalf("seed %d, %s: the board reads\n%v\nbut had easld not restarted\n%v", seed, when, got[1], got[0])
			}
			return got[0]
		}
		read("opened", false)
		var gone []string
		for step := range 40 {
			o := objects[rng.IntN(48)]
			edit := func(method string, params map[string]any) {
				params["id"] = o.ID
				callOK(t, stays, method, params)
				callOK(t, restarts, method, params)
			}
			did := "nothing"
			switch _, ok := a.Objects()[o.ID]; rng.IntN(10) {
			case 0:
				if ok && len(gone) < 8 {
					did = "deleted " + o.ID
					gone = append(gone, o.ID)
					edit("object.delete", map[string]any{})
				}
			case 1:
			default:
				if ok {
					did = "moved " + o.ID
					edit("object.update", map[string]any{"frame": map[string]any{
						"x": o.Frame.X + float64(rng.IntN(900)-450), "y": o.Frame.Y + float64(rng.IntN(900)-450), "w": o.Frame.W, "h": o.Frame.H}})
				}
			}
			if rng.IntN(4) > 0 {
				first := read(fmt.Sprintf("step %d (%s)", step, did), rng.IntN(2) == 0)
				settled = !model.Equal(read(fmt.Sprintf("step %d (%s), read again", step, did), true), first) || settled
			}
		}
	}
	if !settled {
		t.Fatal("no change took two reads to settle")
	}
}

// A board whose routing was saved is routed from it: moved tiles leave arrows where only routing
// from the last kept them, which routing afresh would not. One saved by another easld, or damaged,
// is routed afresh, and the board opens as it did before easld saved any.
func TestAnUnreadableRoutingIsMadeAfresh(t *testing.T) {
	objects := arrowBoardObjects(1, 48, 14)
	r, b := openArrowBoard(t, objects)
	read := func(r *Router, b *board.Board) any {
		return withoutStamps(callOK(t, r, "board.get", map[string]any{"board": b.ID()})["objects"])
	}
	read(r, b)
	for i, o := range objects[:20] {
		callOK(t, r, "object.update", map[string]any{"id": o.ID, "frame": map[string]any{
			"x": o.Frame.X + float64(i*37%400), "y": o.Frame.Y - float64(i*53%300), "w": o.Frame.W, "h": o.Frame.H}})
		read(r, b)
		read(r, b)
	}
	kept := read(r, b)
	r.reg.Flush()
	file := filepath.Join(r.reg.Store.Dir, "routes", b.ID())
	saved, err := os.ReadFile(file)
	if err != nil {
		t.Fatal(err)
	}
	os.Remove(file)
	afresh := read(restarted(t, r, b))
	if model.Equal(kept, afresh) {
		t.Fatal("routing afresh gives the routing kept: this test tells nothing")
	}
	holding := func(data []byte) func() error {
		return func() error { return os.WriteFile(file, data, 0o600) }
	}
	for name, c := range map[string]struct {
		put  func() error
		want any
	}{
		"as saved":  {holding(saved), kept},
		"cut short": {holding(saved[:len(saved)/2]), afresh},
		"empty":     {holding(nil), afresh},
		"a FIFO":    {func() error { return syscall.Mkfifo(file, 0o600) }, afresh},
	} {
		os.Remove(file)
		if err := c.put(); err != nil {
			t.Fatal(err)
		}
		if got := read(restarted(t, r, b)); !model.Equal(got, c.want) {
			t.Errorf("%s: the board reads %v, want %v", name, got, c.want)
		}
	}
}
