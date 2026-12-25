package router

import (
	"bytes"
	"fmt"
	"math"
	"math/rand/v2"
	"os"
	"slices"
	"sync"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

// A save writes the bytes of the whole board as it stands, though it encodes only the objects that
// changed since the last: whatever was written between them, deletes and the arrows they detach,
// undos and redos, reordering, regrouping, arrows made and restyled, attention, agents' reports,
// batches, and batches refused and rolled back included. A save taken is the board as it was then,
// whatever is written before its bytes are. What the store writes opens again as the same board, after
// a close or in another easld, which then saves it alike.
func TestASaveWritesTheWholeBoard(t *testing.T) {
	const viewer = "vw_savechanged"
	accepted := map[string]int{}
	for seed := range uint64(6) {
		objects := arrowBoardObjects(seed, 24, 10)
		objects = append(objects, model.Object{ID: "obj_term", Type: model.Terminal, Frame: model.Frame{X: -900, W: 400, H: 300},
			Rev: 1, CreatedBy: model.Actor{Kind: "user"}, Props: map[string]any{}, Unknown: map[string]any{"fromANewerApp": []any{1.0}}})
		r, b := openArrowBoard(t, objects)
		rng := rand.New(rand.NewPCG(seed, 2))
		lastDelete := 0.0
		type taken struct {
			step  int
			save  *store.Snapshot
			whole []byte
		}
		var saves []taken // not encoded yet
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
		op := func(method string, params map[string]any) any {
			return map[string]any{"method": method, "params": params}
		}
		for step := range 80 {
			did := []string{"text", "move", "stack", "delete", "create", "batch", "refused batch", "undo", "report",
				"redo", "regroup", "arrow", "arrow route", "attention", "reopen", "restart"}[rng.IntN(16)]
			note, tile := pick(model.Note), pick(model.Note, model.Shape, model.Code)
			var method string
			var params map[string]any
			switch did {
			case "text":
				method, params = "object.update", map[string]any{"id": note, "props": map[string]any{"markdown": fmt.Sprint("step/", step)}}
			case "move":
				f := b.Objects()[tile].Frame
				method, params = "object.update", map[string]any{"id": tile, "frame": map[string]any{"x": f.X + 40, "y": f.Y - 30, "w": f.W, "h": f.H}}
			case "stack":
				method, params = "object.update", map[string]any{"id": tile, "z": float64(rng.IntN(30))}
			case "delete":
				lastDelete = float64(step + 1)
				method, params = "object.batch", map[string]any{"board": b.ID(), "opening": b.Opening(), "rev": float64(b.Revision()),
					"viewer": viewer, "step": lastDelete, "ops": []any{op("object.delete", map[string]any{"id": tile})}}
			case "create":
				method, params = "object.create", map[string]any{"board": b.ID(), "type": "note", "props": map[string]any{"markdown": fmt.Sprint("made ", step)}}
			case "batch", "refused batch":
				ops := []any{op("object.update", map[string]any{"id": note, "props": map[string]any{"markdown": fmt.Sprint("batch ", step)}}),
					op("object.delete", map[string]any{"id": tile})}
				if did == "refused batch" {
					ops = append(ops, op("object.delete", map[string]any{"id": "obj_absent"}))
				}
				method, params = "object.batch", map[string]any{"board": b.ID(), "ops": ops}
			case "undo", "redo":
				method, params = "board."+did, map[string]any{"board": b.ID(), "viewer": viewer, "step": lastDelete}
			case "report":
				method, params = "agent.report", map[string]any{"tile": "obj_term", "kind": "omp", "state": []string{"working", "idle"}[step%2]}
			case "regroup":
				method, params = "object.update", map[string]any{"id": pick(model.Group), "props": map[string]any{"members": []any{note, tile}}}
				if params["id"] == "" {
					method, params = "object.create", map[string]any{"board": b.ID(), "type": "group", "props": map[string]any{"title": "g", "members": []any{note, tile}}}
				}
			case "arrow":
				method, params = "object.create", map[string]any{"board": b.ID(), "type": "arrow", "props": map[string]any{
					"from": map[string]any{"object": note}, "to": map[string]any{"object": tile}, "label": fmt.Sprint("step ", step)}}
			case "arrow route":
				method, params = "object.update", map[string]any{"id": pick(model.Arrow), "props": map[string]any{"route": []string{"straight", "orthogonal", "avoid"}[rng.IntN(3)]}}
			case "attention":
				method, params = "view.attention", map[string]any{"id": tile, "message": fmt.Sprint("step ", step)}
			case "reopen":
				callOK(t, r, "board.close", map[string]any{"board": b.ID()})
				method, params = "board.open", map[string]any{"root": b.Root()}
			case "restart":
				r.reg.Flush()
				reg := board.NewRegistry(r.reg.Store.Dir, time.Hour, "")
				t.Cleanup(func() { reg.Store.Cancel(b.ID()) })
				r = New(reg)
				method, params = "board.open", map[string]any{"root": b.Root()}
			}
			reply := decoded(r.HandleConn(map[string]any{"id": "w", "method": method, "params": params}, &conn{}).(map[string]any))
			if result, ok := reply["result"].(map[string]any); ok && !(did == "undo" && len(result["changed"].([]any)) == 0) {
				accepted[did]++
			}
			b, _ = r.reg.Board(b.ID())
			if rng.IntN(3) == 0 {
				continue // several writes to one save
			}
			whole, err := b.Snapshot().Encode()
			if err != nil {
				t.Fatal(err)
			}
			saves = append(saves, taken{step, b.Saving(), whole})
			if rng.IntN(3) == 0 {
				continue // its bytes are written after the writes to come
			}
			for _, s := range saves {
				if saved, err := s.save.Encode(); err != nil || !bytes.Equal(saved, s.whole) {
					t.Fatalf("seed %d step %d (%s), saved at step %d: the save differs from the board (%v):\n%s\n%s", seed, step, did, s.step, err, saved, s.whole)
				}
			}
			saves = nil
		}
	}
	for _, did := range []string{"text", "move", "stack", "delete", "create", "batch", "undo", "report", "redo", "regroup", "arrow", "arrow route", "attention", "reopen", "restart"} {
		if accepted[did] == 0 {
			t.Fatalf("no %s was accepted: %v", did, accepted)
		}
	}
	if accepted["refused batch"] > 0 {
		t.Fatalf("a batch deleting an absent object was accepted")
	}
}

// Saves write their bytes with the registry's lock let go, while the board is written: under -race,
// no write touches what a save holds, and the last one leaves the file holding the whole board.
func TestSavesWhileTheBoardIsWritten(t *testing.T) {
	objects := arrowBoardObjects(5, 40, 12)
	r, b := openArrowBoard(t, objects)
	var wg sync.WaitGroup
	for i := range 4 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for k, o := range objects[i*10 : i*10+10] {
				if k == 9 {
					callOK(t, r, "object.delete", map[string]any{"id": o.ID})
					continue
				}
				callOK(t, r, "object.update", map[string]any{"id": o.ID, "frame": map[string]any{"x": o.Frame.X + 300, "y": o.Frame.Y - 200, "w": o.Frame.W, "h": o.Frame.H}})
				r.reg.Flush()
			}
		}()
	}
	wg.Wait()
	r.reg.Flush()
	want, err := b.Snapshot().Encode()
	if err != nil {
		t.Fatal(err)
	}
	if got, err := os.ReadFile(r.reg.Store.Path(b.ID())); err != nil || !bytes.Equal(got, want) {
		t.Fatalf("the file holds (%v)\n%s\nthe board\n%s", err, got, want)
	}
}

// A board holding a number no file can (NaN) isn't saved, as before: the encoding fails, whichever
// object holds it.
func TestASaveOfNaNFails(t *testing.T) {
	b := board.New("brd_nan", "/fixture")
	for i, x := range []float64{0, math.NaN()} {
		if _, err := b.CreateWithID(fmt.Sprint("obj_", i), model.Note, map[string]any{"markdown": "n", "x": x}, &model.Frame{W: 1, H: 1}, "", ""); err != nil {
			t.Fatal(err)
		}
	}
	if data, err := b.Saving().Encode(); err == nil {
		t.Fatalf("a board holding NaN saved as %s", data)
	}
}

// BenchmarkSaveAfterOneEdit is what a save costs after an edit of one note: the snapshot, taken with
// the registry locked, and its encoding, of every object or of the one that changed.
func BenchmarkSaveAfterOneEdit(b *testing.B) {
	for _, size := range []struct{ tiles, arrows int }{{183, 13}, {550, 40}, {1833, 133}} {
		objects := arrowBoardObjects(1, size.tiles, size.arrows)
		for name, take := range map[string]func(*board.Board) *store.Snapshot{"all": (*board.Board).Snapshot, "changed": (*board.Board).Saving} {
			for _, part := range []string{"locked", "whole"} {
				b.Run(fmt.Sprintf("objects=%d/%s/%s", len(objects), name, part), func(b *testing.B) {
					r, bd := openArrowBoard(b, objects)
					note := ""
					for id, o := range bd.Objects() {
						if o.Type == model.Note && (note == "" || id < note) {
							note = id
						}
					}
					take(bd)
					b.ReportAllocs()
					i := 0
					for b.Loop() {
						i++
						callOK(b, r, "object.update", map[string]any{"id": note, "props": map[string]any{"markdown": fmt.Sprint("edit ", i)}})
						snap := take(bd)
						if part == "locked" {
							continue
						}
						if _, err := snap.Encode(); err != nil {
							b.Fatal(err)
						}
					}
				})
			}
		}
	}
}
