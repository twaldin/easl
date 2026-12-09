package router

import (
	"fmt"
	"testing"

	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// BenchmarkBoardGetReply is a settled board read the way easld answers one: the board.get
// handler, then the reply line the connection writes (what every viewer reads again after each
// edit event), on boards of 100, 200 and 600 objects, one in 15 an arrow.
func BenchmarkBoardGetReply(b *testing.B) {
	for _, size := range []struct{ tiles, arrows int }{{92, 6}, {183, 13}, {550, 40}} {
		objects := arrowBoardObjects(1, size.tiles, size.arrows)
		b.Run(fmt.Sprintf("objects=%d", len(objects)), func(b *testing.B) {
			r, bd := openArrowBoard(b, objects)
			get := map[string]any{"board": bd.ID()}
			for range 3 {
				callOK(b, r, "board.get", get)
			}
			var line []byte
			b.ReportAllocs()
			for b.Loop() {
				reply := r.HandleConn(map[string]any{"id": "r", "method": "board.get", "params": get}, &conn{})
				var err error
				if line, err = swiftjson.Encode(reply, false, true); err != nil {
					b.Fatal(err)
				}
			}
			b.SetBytes(int64(len(line)))
		})
	}
}
