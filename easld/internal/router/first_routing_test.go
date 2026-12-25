package router

import (
	"fmt"
	"sync"
	"testing"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
)

// A board's first board.get hands its routing out of the registry's lock: other requests are
// answered while it is made, one that moves a tile included, and the read then shows that move with
// the arrows routed as they would have been had the board been read before it.
func TestABoardsFirstRoutingIsMadeWithTheLockLetGo(t *testing.T) {
	objects := arrowBoardObjects(3, 40, 16)
	tile := objects[0]
	edit := func(r *Router) {
		callOK(t, r, "object.update", map[string]any{"id": tile.ID, "frame": map[string]any{
			"x": tile.Frame.X + 900, "y": tile.Frame.Y + 300, "w": tile.Frame.W, "h": tile.Frame.H}})
	}
	read := func(r *Router, b *board.Board) any {
		return callOK(t, r, "board.get", map[string]any{"board": b.ID()})["objects"]
	}

	routedFirst, b := openArrowBoard(t, objects)
	read(routedFirst, b)
	edit(routedFirst)
	want := read(routedFirst, b)

	r, b := openArrowBoard(t, objects)
	get := map[string]any{"id": "r", "method": "board.get", "params": map[string]any{"board": b.ID()}}
	reply, _, _ := r.locked(get, &conn{}, false)
	first, ok := reply.(*board.FirstRouting)
	if !ok {
		t.Fatalf("the first board.get answered %T with the lock held", reply)
	}
	edit(r)
	first.Make()
	r.reg.Mu.Lock()
	first.Keep()
	r.reg.Mu.Unlock()
	if got := read(r, b); !model.Equal(withoutStamps(got), withoutStamps(want)) {
		t.Fatalf("a tile moved while the board was first routed: read %v, want %v", got, want)
	}
	if reply, _, _ := r.locked(get, &conn{}, false); reply == nil || fmt.Sprintf("%T", reply) != "map[string]interface {}" {
		t.Fatalf("a routed board's board.get answered %T", reply)
	}
}

// A read of objects with no arrow among them, a branch's or the whole board's, routes nothing.
func TestAReadWithoutArrowsRoutesNothing(t *testing.T) {
	objects := arrowBoardObjects(6, 20, 8)
	objects[0].Props["ref"] = "topic"
	r, b := openArrowBoard(t, objects)
	reply, _, _ := r.locked(map[string]any{"id": "r", "method": "board.get", "params": map[string]any{"board": b.ID(), "branch": "topic"}}, &conn{}, false)
	if _, routes := reply.(*board.FirstRouting); routes {
		t.Fatal("reading a branch of one tile routes the board's arrows")
	}
	if got := decoded(reply.(map[string]any))["result"].(map[string]any)["objects"].([]any); len(got) != 1 {
		t.Fatalf("the branch lists %d objects, want its one tile", len(got))
	}

	r, b = openArrowBoard(t, arrowBoardObjects(6, 20, 0))
	reply, _, _ = r.locked(map[string]any{"id": "r", "method": "board.get", "params": map[string]any{"board": b.ID()}}, &conn{}, false)
	if _, routes := reply.(*board.FirstRouting); routes {
		t.Fatal("reading a board without arrows routes it")
	}
}

// A write that lets the registry's lock go (SendingAfter) puts back the routing it began with, none,
// whatever was routed meanwhile: the board still reads as it would have.
func TestAFirstRoutingMadeDuringAWriteThatLetTheLockGo(t *testing.T) {
	objects := arrowBoardObjects(5, 40, 16)
	r, b := openArrowBoard(t, objects)
	want := callOK(t, r, "board.get", map[string]any{"board": b.ID()})["objects"]

	r, b = openArrowBoard(t, objects)
	r.reg.Mu.Lock()
	err := b.SendingAfter(func() error { return nil }, func() error {
		first := b.FirstRouting()
		r.reg.Mu.Unlock()
		first.Make()
		r.reg.Mu.Lock()
		first.Keep()
		return nil
	})
	r.reg.Mu.Unlock()
	if err != nil {
		t.Fatal(err)
	}
	if got := callOK(t, r, "board.get", map[string]any{"board": b.ID()})["objects"]; !model.Equal(got, want) {
		t.Fatalf("read %v, want %v", got, want)
	}
}

// Requests that need a board's first routing at once share it, and answer alike.
func TestConcurrentFirstReadsShareTheRouting(t *testing.T) {
	r, b := openArrowBoard(t, arrowBoardObjects(4, 40, 16))
	replies := make([]any, 8)
	var wg sync.WaitGroup
	for i := range replies {
		wg.Add(1)
		go func() {
			defer wg.Done()
			replies[i] = callOK(t, r, "board.get", map[string]any{"board": b.ID()})["objects"]
		}()
	}
	wg.Wait()
	for i, got := range replies {
		if !model.Equal(got, replies[0]) {
			t.Fatalf("reader %d reads another board than reader 0", i)
		}
	}
}

// withoutStamps is objects without when each was written.
func withoutStamps(objects any) []any {
	var out []any
	for _, o := range objects.([]any) {
		m := map[string]any{}
		for k, v := range o.(map[string]any) {
			if k != "createdAt" && k != "updatedAt" {
				m[k] = v
			}
		}
		out = append(out, m)
	}
	return out
}
