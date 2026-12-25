package router

import (
	"fmt"
	"maps"
	"math/rand/v2"
	"slices"
	"sync"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// cursorReader keeps a board as a client does: from board.get's changes since its last read.
type cursorReader struct {
	cursor  string
	objects map[string]any
	routes  map[string]any // arrows' lines, by id
	partial int
}

func (c *cursorReader) read(t *testing.T, r *Router, board string) {
	t.Helper()
	reply := callOK(t, r, "board.get", map[string]any{"board": board, "cursor": c.cursor, "routes": true})
	c.cursor = reply["cursor"].(string)
	if removed, ok := reply["removed"].([]any); ok {
		c.partial++
		for _, id := range removed {
			delete(c.objects, id.(string))
			delete(c.routes, id.(string))
		}
	} else {
		c.objects, c.routes = map[string]any{}, map[string]any{}
	}
	for _, o := range reply["objects"].([]any) {
		id := o.(map[string]any)["id"].(string)
		c.objects[id] = o
		delete(c.routes, id)
	}
	maps.Copy(c.routes, reply["routes"].(map[string]any))
}

// Readers that apply board.get's changes hold what a whole board.get lists, whatever was written
// between their reads and however many reads others made: arrows routed anew by a tile that moved,
// deletes and the arrows they detach, undos that bring an object back and redos, batches, and refused
// ones, regrouped tiles, new arrows, tiles restacked, attention raised, and the board closed and
// opened again, or easld restarted, after which every reader's cursor names nothing.
func TestCursorReadsAddUpToTheWholeBoard(t *testing.T) {
	const viewer = "vw_cursorreads"
	all, partial := map[string]int{}, make([]int, 3)
	for seed := range uint64(6) {
		r, b := openArrowBoard(t, arrowBoardObjects(seed, 24, 10))
		rng := rand.New(rand.NewPCG(seed, 1))
		readers := []*cursorReader{{}, {}, {}}
		pick := func(types ...model.ObjectType) string {
			var ids []string
			for id, o := range b.Objects() {
				if slices.Contains(types, o.Type) {
					ids = append(ids, id)
				}
			}
			slices.Sort(ids)
			if len(ids) == 0 {
				return ""
			}
			return ids[rng.IntN(len(ids))]
		}
		var group string
		tiles := []model.ObjectType{model.Note, model.HTML, model.Shape, model.Terminal, model.Code}
		accepted := map[string]int{}
		call := func(did, method string, params map[string]any) {
			// A refusal (a batch rolled back, nothing to undo) is one of the cases.
			reply := decoded(r.HandleConn(map[string]any{"id": "w", "method": method, "params": params}, &conn{}).(map[string]any))
			if result, ok := reply["result"].(map[string]any); ok && !(did == "undo" && len(result["changed"].([]any)) == 0) {
				accepted[did]++
			}
		}
		op := func(method string, params map[string]any) any {
			return map[string]any{"method": method, "params": params}
		}
		lastDelete := 0.0
		move := func(id string) map[string]any {
			f := b.Objects()[id].Frame
			return map[string]any{"id": id, "frame": map[string]any{
				"x": f.X + float64(rng.IntN(800)-400), "y": f.Y + float64(rng.IntN(800)-400), "w": f.W, "h": f.H}}
		}
		for step := range 60 {
			note, tile := pick(model.Note), pick(tiles...)
			var did string
			switch did = []string{"text", "move", "delete", "create", "batch", "refused batch", "undo", "nothing", "text", "move", "delete", "undo",
				"redo", "regroup", "arrow", "restack", "resize", "arrow route", "attention", "reopen", "restart"}[rng.IntN(21)]; did {
			case "text":
				if note != "" {
					call(did, "object.update", map[string]any{"id": note, "props": map[string]any{"markdown": fmt.Sprint("step ", step)}})
				}
			case "move":
				if tile != "" {
					call(did, "object.update", move(tile))
				}
			case "delete":
				if tile != "" {
					lastDelete = float64(step + 1)
					call(did, "object.batch", map[string]any{"board": b.ID(), "opening": b.Opening(), "rev": float64(b.Revision()),
						"viewer": viewer, "step": lastDelete, "ops": []any{op("object.delete", map[string]any{"id": tile})}})
				}
			case "create":
				call(did, "object.create", map[string]any{"board": b.ID(), "type": "note", "props": map[string]any{"markdown": fmt.Sprint("made ", step)}})
			case "batch", "refused batch":
				if note != "" && tile != "" {
					ops := []any{
						op("object.update", map[string]any{"id": note, "props": map[string]any{"markdown": fmt.Sprint("batch ", step)}}),
						op("object.delete", map[string]any{"id": tile}),
					}
					if did == "refused batch" {
						ops = append(ops, op("object.delete", map[string]any{"id": "obj_absent"}))
					}
					call(did, "object.batch", map[string]any{"board": b.ID(), "ops": ops})
				}
			case "undo", "redo":
				call(did, "board."+did, map[string]any{"board": b.ID(), "viewer": viewer, "step": lastDelete})
			case "regroup":
				if group = pick(model.Group); group == "" {
					call(did, "object.create", map[string]any{"board": b.ID(), "type": "group", "props": map[string]any{"title": "g", "members": []any{note, tile}}})
				} else {
					call(did, "object.update", map[string]any{"id": group, "props": map[string]any{"members": []any{note, tile}}})
				}
			case "arrow":
				call(did, "object.create", map[string]any{"board": b.ID(), "type": "arrow", "props": map[string]any{
					"from": map[string]any{"object": note}, "to": map[string]any{"object": tile}, "route": "avoid", "label": fmt.Sprint("step ", step)}})
			case "restack":
				call(did, "object.update", map[string]any{"id": tile, "z": float64(rng.IntN(100))})
			case "resize":
				params := move(tile)
				params["frame"].(map[string]any)["w"] = float64(120 + rng.IntN(500))
				call(did, "object.update", params)
			case "arrow route":
				if arrow := pick(model.Arrow); arrow != "" {
					call(did, "object.update", map[string]any{"id": arrow, "props": map[string]any{"route": []string{"straight", "orthogonal", "avoid"}[rng.IntN(3)]}})
				}
			case "attention":
				call(did, "view.attention", map[string]any{"id": tile, "message": fmt.Sprint("step ", step)})
			case "reopen":
				call(did, "board.close", map[string]any{"board": b.ID()})
				callOK(t, r, "board.open", map[string]any{"root": b.Root()})
				b, _ = r.reg.Board(b.ID())
			case "restart":
				accepted[did]++
				r.reg.Flush()
				reg := board.NewRegistry(r.reg.Store.Dir, time.Hour, "")
				t.Cleanup(func() { reg.Store.Cancel(b.ID()) })
				r = New(reg)
				callOK(t, r, "board.open", map[string]any{"root": b.Root()})
				b, _ = reg.Board(b.ID())
			}
			// Routing may take a few reads to come out steady: let it, then compare one routing.
			for range 4 {
				callOK(t, r, "board.get", map[string]any{"board": b.ID()})
			}
			for i, reader := range readers {
				if i > 0 && rng.IntN(3*i*i) > 0 {
					continue // these fall behind, the last by a dozen changes and more
				}
				reader.read(t, r, b.ID())
				whole := map[string]any{}
				reply := callOK(t, r, "board.get", map[string]any{"board": b.ID(), "routes": true})
				for _, o := range reply["objects"].([]any) {
					whole[o.(map[string]any)["id"].(string)] = o
				}
				if !model.Equal(reader.objects, whole) {
					t.Fatalf("seed %d step %d (%s), reader %d: holds %d objects, the board %d: %v",
						seed, step, did, i, len(reader.objects), len(whole), differing(reader.objects, whole))
				}
				if routes := reply["routes"].(map[string]any); !model.Equal(reader.routes, routes) {
					t.Fatalf("seed %d step %d (%s), reader %d: holds %d lines, the board %d: %v",
						seed, step, did, i, len(reader.routes), len(routes), differing(reader.routes, routes))
				}
			}
		}
		if accepted["refused batch"] > 0 {
			t.Fatalf("seed %d: a batch deleting an absent object was accepted", seed)
		}
		for i, reader := range readers {
			partial[i] += reader.partial
		}
		for did, n := range accepted {
			all[did] += n
		}
	}
	for _, did := range []string{"text", "move", "delete", "create", "batch", "undo", "redo", "regroup", "arrow", "restack", "resize", "arrow route",
		"attention", "reopen", "restart"} {
		if all[did] == 0 {
			t.Fatalf("no %s was accepted: %v", did, all)
		}
	}
	if partial[0] < 240 || partial[1] < 40 || partial[2] < 10 {
		t.Fatalf("only %v reads were partial", partial)
	}
}

// Readers and a writer at once: once the writer stops, each reader's next read leaves it the whole board.
func TestCursorReadsWhileTheBoardIsWritten(t *testing.T) {
	objects := arrowBoardObjects(4, 40, 12)
	r, b := openArrowBoard(t, objects)
	var wg sync.WaitGroup
	written := make(chan struct{})
	readers := []*cursorReader{{}, {}, {}, {}}
	for _, reader := range readers {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for {
				reader.read(t, r, b.ID())
				select {
				case <-written:
					return
				default:
				}
			}
		}()
	}
	for i, o := range objects[:40] {
		switch i % 4 {
		case 0:
			callOK(t, r, "object.delete", map[string]any{"id": o.ID})
		case 1:
			callOK(t, r, "object.create", map[string]any{"board": b.ID(), "type": "note", "props": map[string]any{"markdown": fmt.Sprint("made ", i)}})
		default:
			callOK(t, r, "object.update", map[string]any{"id": o.ID, "frame": map[string]any{"x": o.Frame.X + 300, "y": o.Frame.Y - 200, "w": o.Frame.W, "h": o.Frame.H}})
		}
	}
	close(written)
	wg.Wait()
	for range 4 { // routing settles
		callOK(t, r, "board.get", map[string]any{"board": b.ID()})
	}
	whole := map[string]any{}
	for _, o := range callOK(t, r, "board.get", map[string]any{"board": b.ID()})["objects"].([]any) {
		whole[o.(map[string]any)["id"].(string)] = o
	}
	for i, reader := range readers {
		reader.read(t, r, b.ID())
		if !model.Equal(reader.objects, whole) {
			t.Fatalf("reader %d: %v", i, differing(reader.objects, whole))
		}
	}
}

func differing(got, want map[string]any) []string {
	var out []string
	for id, o := range want {
		if !model.Equal(got[id], o) {
			out = append(out, fmt.Sprintf("%s is %v, want %v", id, got[id], o))
		}
	}
	for id := range got {
		if _, ok := want[id]; !ok {
			out = append(out, id+" is gone")
		}
	}
	return out
}

// A board of a few objects is always listed whole, with no cursor: its reply must fit the line a
// write leaves room for, which counts no cursor.
func TestASmallBoardTakesNoCursor(t *testing.T) {
	r, b := openArrowBoard(t, arrowBoardObjects(1, 2, 0)[:2])
	reply := callOK(t, r, "board.get", map[string]any{"board": b.ID(), "cursor": ""})
	if reply["cursor"] != nil || reply["removed"] != nil || len(reply["objects"].([]any)) != 2 {
		t.Fatalf("a board of two objects answers %v", reply)
	}
}

// One edit lists one object; a cursor of another opening, or none of easld's, lists the board; and
// a reader that sends no cursor gets the reply it always has.
func TestACursorReadListsWhatChanged(t *testing.T) {
	r, b := openArrowBoard(t, arrowBoardObjects(1, 24, 0))
	read := func(cursor string) map[string]any {
		return callOK(t, r, "board.get", map[string]any{"board": b.ID(), "cursor": cursor})
	}
	count := func(reply map[string]any) int { return len(reply["objects"].([]any)) }
	all := len(b.Objects())
	first := read("")
	if _, partial := first["removed"]; partial || count(first) != all {
		t.Fatalf("a first read lists %d of %d objects, removed %v", count(first), all, first["removed"])
	}
	cursor := first["cursor"].(string)
	if again := read(cursor); count(again) != 0 || len(again["removed"].([]any)) != 0 {
		t.Fatalf("nothing changed, yet the read lists %v", again)
	}
	var id string
	for id = range b.Objects() {
		break
	}
	callOK(t, r, "object.update", map[string]any{"id": id, "z": 9000.0})
	if after := read(cursor); count(after) != 1 || after["objects"].([]any)[0].(map[string]any)["id"] != id {
		t.Fatalf("one object changed, yet the read lists %v", after["objects"])
	}
	readZero := b.Opening() + ".00000000000001.00000000000000" // reads count from 1
	for _, stale := range []string{"x", "other" + cursor, cursor[:len(cursor)-1] + "f", cursor + "0", readZero} {
		if reply := read(stale); reply["removed"] != nil || count(reply) != all {
			t.Errorf("cursor %q lists %d of %d objects, removed %v", stale, count(reply), all, reply["removed"])
		}
	}
	plain := callOK(t, r, "board.get", map[string]any{"board": b.ID()})
	if plain["cursor"] != nil || plain["removed"] != nil || count(plain) != all {
		t.Fatalf("a read without a cursor changed: %v", plain)
	}
}

// board.get's `routes` are the listed `avoid` arrows' lines as the board draws them, whose bounds are
// their frames: only when asked for, none for an arrow without a line, and left out whole when the
// reply might pass the line limit, however long the rest of it is.
func TestBoardGetRoutes(t *testing.T) {
	r, b := openArrowBoard(t, arrowBoardObjects(2, 48, 21))
	get := map[string]any{"board": b.ID()}
	if reply := callOK(t, r, "board.get", get); reply["routes"] != nil {
		t.Fatalf("routes nobody asked for: %v", reply["routes"])
	}
	get["routes"] = true
	reply := callOK(t, r, "board.get", get)
	routes := reply["routes"].(map[string]any)
	avoid, lineless := 0, 0
	for _, o := range reply["objects"].([]any) {
		o := o.(map[string]any)
		id := o["id"].(string)
		line, routed := routes[id].([]any)
		if o["type"] != "arrow" || o["props"].(map[string]any)["route"] != "avoid" {
			if routed {
				t.Errorf("%s, a %v, has a line", id, o["type"])
			}
			continue
		}
		avoid++
		path := b.ArrowPaths([]string{id})[id]
		if len(path) == 0 {
			lineless++
			if routed {
				t.Errorf("%s isn't drawn, yet has the line %v", id, line)
			}
			continue
		}
		points := make([]any, len(path))
		for i, p := range path {
			points[i] = p.JSON()
		}
		if !model.Equal(line, points) {
			t.Errorf("%s has the line %v, drawn %v", id, line, path)
		}
		if frame := route.Bounds(path).JSON(); !model.Equal(o["frame"], frame) {
			t.Errorf("%s has the frame %v, its line %v", id, o["frame"], frame)
		}
	}
	if avoid < 10 || lineless == 0 {
		t.Fatalf("%d avoid arrows, %d without a line", avoid, lineless)
	}
	line, err := swiftjson.Encode(reply["objects"], false, true)
	if err != nil {
		t.Fatal(err)
	}
	b.MaxLine = len(line) + 5000
	if tight := callOK(t, r, "board.get", get); tight["routes"] != nil || !model.Equal(tight["objects"], reply["objects"]) {
		t.Fatalf("a board at the line limit answers routes %v", tight["routes"])
	}
}

// BenchmarkReadAfterOneEdit is what one viewer costs the host after each edit of a tile's title:
// the reply to its next read, of the whole board or from its cursor.
func BenchmarkReadAfterOneEdit(b *testing.B) {
	for _, size := range []struct{ tiles, arrows int }{{183, 13}, {550, 40}, {1833, 133}} {
		objects := arrowBoardObjects(1, size.tiles, size.arrows)
		for _, reads := range []string{"whole", "cursor"} {
			b.Run(fmt.Sprintf("objects=%d/%s", len(objects), reads), func(b *testing.B) {
				r, bd := openArrowBoard(b, objects)
				var tile string
				for id, o := range bd.Objects() {
					if o.Type == model.Note && (tile == "" || id < tile) {
						tile = id
					}
				}
				get := map[string]any{"board": bd.ID()}
				for range 4 {
					callOK(b, r, "board.get", get)
				}
				if reads == "cursor" {
					get["cursor"] = callOK(b, r, "board.get", map[string]any{"board": bd.ID(), "cursor": ""})["cursor"]
				}
				size, i := 0, 0
				b.ReportAllocs()
				for b.Loop() {
					i++
					callOK(b, r, "object.update", map[string]any{"id": tile, "props": map[string]any{"title": fmt.Sprint("edit ", i)}})
					reply := r.HandleConn(map[string]any{"id": "r", "method": "board.get", "params": get}, &conn{}).(map[string]any)
					line, err := swiftjson.Encode(reply, false, true)
					if err != nil {
						b.Fatal(err)
					}
					size += len(line)
					if reads == "cursor" {
						get["cursor"] = reply["result"].(map[string]any)["cursor"]
					}
				}
				b.ReportMetric(float64(size)/float64(b.N), "reply-B/op")
			})
		}
	}
}
