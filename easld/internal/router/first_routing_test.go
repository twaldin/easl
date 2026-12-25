package router

import (
	"fmt"
	"maps"
	"math/rand/v2"
	"slices"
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

// Whatever is written while a board is first routed (tiles moved and resized, groups and arrows
// changed, deletes, undos and redos, batches and refused ones), the board then reads, then and after
// more writes, as one routed with the lock held before any of it.
func TestWritesDuringTheFirstRouting(t *testing.T) {
	const viewer = "vw_firstrouting"
	accepted := map[string]int{}
	for seed := range uint64(8) {
		objects := arrowBoardObjects(seed, 60, 16)
		held, a := openArrowBoard(t, objects)
		apart, b := openArrowBoard(t, objects)
		get := func(id string) map[string]any {
			return map[string]any{"id": "r", "method": "board.get", "params": map[string]any{"board": id}}
		}
		// held is routed as any board after its first routing, with the lock held.
		held.reg.Mu.Lock()
		labels, _ := a.LabelSizes(a.Texts)
		a.Settled(labels)
		held.reg.Mu.Unlock()
		reply, _, _ := apart.locked(get(b.ID()), &conn{}, false)
		first, ok := reply.(*board.FirstRouting)
		if !ok {
			t.Fatalf("the first board.get answered %T with the lock held", reply)
		}

		rng := rand.New(rand.NewPCG(seed, 4))
		lastDelete, last := 0.0, ""
		write := func(step int) {
			ids := slices.Sorted(maps.Keys(a.Objects()))
			onlyMoves := step < 100 && seed%2 == 0 // which route nothing themselves: the board gets the routing being made
			o := a.Objects()[ids[rng.IntN(len(ids))]]
			for onlyMoves && o.Type == model.Arrow {
				o = a.Objects()[ids[rng.IntN(len(ids))]]
			}
			frame := map[string]any{"x": o.Frame.X + float64(rng.IntN(800)-400), "y": o.Frame.Y + float64(rng.IntN(800)-400), "w": o.Frame.W + 30, "h": o.Frame.H}
			move := map[string]any{"method": "object.update", "params": map[string]any{"id": o.ID, "frame": frame}}
			remove := map[string]any{"method": "object.delete", "params": map[string]any{"id": o.ID}}
			did := []string{"move", "move", "delete", "undo", "redo", "batch", "refused batch", "restyle"}[rng.IntN(8)]
			if onlyMoves {
				did = "move"
			}
			if last == "undo" && rng.IntN(2) == 0 {
				did = "redo"
			}
			last = did
			for _, side := range []struct {
				r *Router
				b *board.Board
			}{{held, a}, {apart, b}} {
				var method string
				params := map[string]any{"board": side.b.ID()}
				switch did {
				case "move":
					method, params = "object.update", move["params"].(map[string]any)
				case "delete":
					lastDelete = float64(step + 1)
					method, params["opening"], params["rev"] = "object.batch", side.b.Opening(), float64(side.b.Revision())
					params["viewer"], params["step"], params["ops"] = viewer, lastDelete, []any{remove}
				case "undo", "redo":
					method, params["viewer"], params["step"] = "board."+did, viewer, lastDelete
				case "batch":
					method, params["ops"] = "object.batch", []any{move, remove}
				case "refused batch":
					method, params["ops"] = "object.batch", []any{move, map[string]any{"method": "object.delete", "params": map[string]any{"id": "obj_absent"}}}
				case "restyle":
					arrows := slices.DeleteFunc(slices.Clone(ids), func(id string) bool { return a.Objects()[id].Type != model.Arrow })
					method, params = "object.update", map[string]any{"id": arrows[step%len(arrows)], "props": map[string]any{"route": []string{"straight", "avoid"}[step%2], "label": fmt.Sprint(step)}}
				}
				reply := decoded(side.r.HandleConn(map[string]any{"id": "w", "method": method, "params": params}, &conn{}).(map[string]any))
				if result, ok := reply["result"].(map[string]any); ok && (did != "undo" && did != "redo" || len(result["changed"].([]any))+len(result["deleted"].([]any)) > 0) {
					accepted[did]++
				}
			}
		}
		same := func(when string) {
			t.Helper()
			got, want := callOK(t, apart, "board.get", get(b.ID())["params"].(map[string]any)), callOK(t, held, "board.get", get(a.ID())["params"].(map[string]any))
			if !model.Equal(withoutStamps(got["objects"]), withoutStamps(want["objects"])) {
				t.Fatalf("seed %d, %s: read %v, want %v", seed, when, got["objects"], want["objects"])
			}
		}
		done := make(chan struct{})
		go func() { defer close(done); first.Make() }()
		for step := range 1 + rng.IntN(11) {
			write(step)
		}
		<-done
		apart.reg.Mu.Lock()
		first.Keep()
		apart.reg.Mu.Unlock()
		same("once routed")
		same("read again")
		for step := range 10 {
			write(100 + step)
			same(fmt.Sprintf("%d writes later", step+1))
		}
	}
	for _, did := range []string{"move", "delete", "undo", "redo", "batch", "restyle"} {
		if accepted[did] == 0 {
			t.Fatalf("no %s was accepted: %v", did, accepted)
		}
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
