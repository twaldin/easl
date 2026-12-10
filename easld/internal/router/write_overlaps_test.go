package router

import (
	"fmt"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
)

// BenchmarkWriteOnBusyBoard is the two writes an agent makes most on boards of 100, 200 and 600
// objects, one in 15 an arrow: moving a tile that counts for overlaps (object.update with a frame,
// which answers with the objects it now covers), by a user and by an agent (a terminal tile on
// the board as the caller), and a batch that edits a note's text.
func BenchmarkWriteOnBusyBoard(b *testing.B) {
	for _, size := range []struct{ tiles, arrows int }{{92, 6}, {183, 13}, {550, 40}} {
		objects := arrowBoardObjects(1, size.tiles, size.arrows)
		at := objects[0].CreatedAt
		terminal := model.Object{ID: "obj_terminal", Type: model.Terminal, Frame: model.Frame{X: -2000, Y: -2000, W: 600, H: 400},
			Z: float64(len(objects)), Rev: 1, CreatedBy: model.Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at, ContentUpdatedAt: at, Props: map[string]any{}}
		objects = append(objects, terminal)
		var tile, note model.Object
		for _, o := range objects {
			if o.Type == model.Note && tile.ID == "" {
				tile = o
			}
			if o.Type == model.Note && note.ID == "" {
				note = o
			}
		}
		if tile.ID == "" || !route.CountsForOverlaps(tile) {
			b.Fatalf("the moved tile %q doesn't count for overlaps", tile.ID)
		}
		b.Run(fmt.Sprintf("objects=%d", len(objects)), func(b *testing.B) {
			r, bd := openArrowBoard(b, objects)
			for range 3 {
				callOK(b, r, "board.get", map[string]any{"board": bd.ID()})
			}
			for _, mover := range []struct{ name, caller string }{{"move", ""}, {"move-agent", terminal.ID}} {
				b.Run(mover.name, func(b *testing.B) {
					step := 10.0
					b.ReportAllocs()
					for b.Loop() {
						step = -step
						tile.Frame.X += step
						params := map[string]any{"id": tile.ID, "frame": tile.Frame.JSON()}
						if mover.caller != "" {
							params["caller"] = mover.caller
						}
						callOK(b, r, "object.update", params)
					}
				})
			}
			b.Run("batch", func(b *testing.B) {
				edits := 0
				b.ReportAllocs()
				for b.Loop() {
					edits++
					callOK(b, r, "object.batch", map[string]any{"board": bd.ID(), "ops": []any{
						map[string]any{"method": "object.update", "params": map[string]any{"id": note.ID, "props": map[string]any{"markdown": fmt.Sprintf("note %d", edits)}}},
					}})
				}
			})
		})
	}
}
