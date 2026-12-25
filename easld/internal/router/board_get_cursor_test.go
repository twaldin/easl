package router

import (
	"fmt"
	"math/rand/v2"
	"slices"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// cursorReader keeps a board as a client does: from board.get's changes since its last read.
type cursorReader struct {
	cursor  string
	objects map[string]any
	partial int
}

func (c *cursorReader) read(t *testing.T, r *Router, board string) {
	t.Helper()
	reply := callOK(t, r, "board.get", map[string]any{"board": board, "cursor": c.cursor})
	c.cursor = reply["cursor"].(string)
	if removed, ok := reply["removed"].([]any); ok {
		c.partial++
		for _, id := range removed {
			delete(c.objects, id.(string))
		}
	} else {
		c.objects = map[string]any{}
	}
	for _, o := range reply["objects"].([]any) {
		c.objects[o.(map[string]any)["id"].(string)] = o
	}
}

// Readers that apply board.get's changes hold what a whole board.get lists, whatever was written
// between their reads and however many reads others made: arrows routed anew by a tile that moved,
// deletes and the arrows they detach, undos that bring an object back, batches, and refused ones.
func TestCursorReadsAddUpToTheWholeBoard(t *testing.T) {
	const viewer = "vw_cursorreads"
	for seed := range uint64(3) {
		r, b := openArrowBoard(t, arrowBoardObjects(seed, 24, 10))
		rng := rand.New(rand.NewPCG(seed, 1))
		readers := []*cursorReader{{}, {}}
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
			switch did = []string{"text", "move", "delete", "create", "batch", "refused batch", "undo", "nothing"}[rng.IntN(8)]; did {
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
			case "undo":
				call(did, "board.undo", map[string]any{"board": b.ID(), "viewer": viewer, "step": lastDelete})
			}
			// Routing may take a few reads to come out steady: let it, then compare one routing.
			for range 4 {
				callOK(t, r, "board.get", map[string]any{"board": b.ID()})
			}
			for i, reader := range readers {
				if i == 1 && rng.IntN(3) > 0 {
					continue // this one falls behind
				}
				reader.read(t, r, b.ID())
				whole := map[string]any{}
				for _, o := range callOK(t, r, "board.get", map[string]any{"board": b.ID()})["objects"].([]any) {
					whole[o.(map[string]any)["id"].(string)] = o
				}
				if !model.Equal(reader.objects, whole) {
					t.Fatalf("seed %d step %d (%s), reader %d: holds %d objects, the board %d: %v",
						seed, step, did, i, len(reader.objects), len(whole), differing(reader.objects, whole))
				}
			}
		}
		for _, did := range []string{"text", "move", "delete", "create", "batch", "undo"} {
			if accepted[did] == 0 {
				t.Fatalf("seed %d: no %s was accepted: %v", seed, did, accepted)
			}
		}
		if accepted["refused batch"] > 0 {
			t.Fatalf("seed %d: a batch deleting an absent object was accepted", seed)
		}
		if readers[0].partial < 40 || readers[1].partial == 0 {
			t.Fatalf("seed %d: only %d and %d reads were partial", seed, readers[0].partial, readers[1].partial)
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
	for _, stale := range []string{"x", "other" + cursor, cursor[:len(cursor)-1] + "f", cursor + "0"} {
		if reply := read(stale); reply["removed"] != nil || count(reply) != all {
			t.Errorf("cursor %q lists %d of %d objects, removed %v", stale, count(reply), all, reply["removed"])
		}
	}
	plain := callOK(t, r, "board.get", map[string]any{"board": b.ID()})
	if plain["cursor"] != nil || plain["removed"] != nil || count(plain) != all {
		t.Fatalf("a read without a cursor changed: %v", plain)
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
