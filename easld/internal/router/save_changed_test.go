package router

import (
	"bytes"
	"fmt"
	"math"
	"math/rand/v2"
	"slices"
	"testing"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

// A save writes the bytes of the whole board as it stands, though it encodes only the objects that
// changed since the last: whatever was written between them, deletes and the arrows they detach,
// undos, reordering, agents' reports, batches, and batches refused and rolled back included.
func TestASaveWritesTheWholeBoard(t *testing.T) {
	const viewer = "vw_savechanged"
	for seed := range uint64(3) {
		objects := arrowBoardObjects(seed, 24, 10)
		objects = append(objects, model.Object{ID: "obj_term", Type: model.Terminal, Frame: model.Frame{X: -900, W: 400, H: 300},
			Rev: 1, CreatedBy: model.Actor{Kind: "user"}, Props: map[string]any{}, Unknown: map[string]any{"fromANewerApp": []any{1.0}}})
		r, b := openArrowBoard(t, objects)
		rng := rand.New(rand.NewPCG(seed, 2))
		accepted, lastDelete := map[string]int{}, 0.0
		pick := func(types ...model.ObjectType) string {
			var ids []string
			for id, o := range b.Objects() {
				if slices.Contains(types, o.Type) {
					ids = append(ids, id)
				}
			}
			slices.Sort(ids)
			return ids[rng.IntN(len(ids))]
		}
		op := func(method string, params map[string]any) any {
			return map[string]any{"method": method, "params": params}
		}
		for step := range 80 {
			did := []string{"text", "move", "stack", "delete", "create", "batch", "refused batch", "undo", "report"}[rng.IntN(9)]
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
			case "undo":
				method, params = "board.undo", map[string]any{"board": b.ID(), "viewer": viewer, "step": lastDelete}
			case "report":
				method, params = "agent.report", map[string]any{"tile": "obj_term", "kind": "omp", "state": []string{"working", "idle"}[step%2]}
			}
			reply := decoded(r.HandleConn(map[string]any{"id": "w", "method": method, "params": params}, &conn{}).(map[string]any))
			if result, ok := reply["result"].(map[string]any); ok && !(did == "undo" && len(result["changed"].([]any)) == 0) {
				accepted[did]++
			}
			if rng.IntN(3) == 0 {
				continue // several writes to one save
			}
			whole, err := b.Snapshot().Encode()
			if err != nil {
				t.Fatal(err)
			}
			saved, err := b.Saving().Encode()
			if err != nil || !bytes.Equal(saved, whole) {
				t.Fatalf("seed %d step %d (%s): the save differs from the board (%v):\n%s\n%s", seed, step, did, err, saved, whole)
			}
		}
		for _, did := range []string{"text", "move", "stack", "delete", "create", "batch", "undo", "report"} {
			if accepted[did] == 0 {
				t.Fatalf("seed %d: no %s was accepted: %v", seed, did, accepted)
			}
		}
		if accepted["refused batch"] > 0 {
			t.Fatalf("seed %d: a batch deleting an absent object was accepted", seed)
		}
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
