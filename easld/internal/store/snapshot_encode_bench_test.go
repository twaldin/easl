package store

import (
	"fmt"
	"math/rand/v2"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
)

// BenchmarkSnapshotEncode is the bytes of a board file's save: a board of tiles with a few HTML
// pages and long notes in it, as boards that carry explainers are.
func BenchmarkSnapshotEncode(b *testing.B) {
	rng := rand.New(rand.NewPCG(1, 1))
	at := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	page := func(size int) string {
		var sb strings.Builder
		for sb.Len() < size {
			fmt.Fprintf(&sb, "<div class=\"card c%d\" style=\"margin:%dpx\">\n  <a href=\"https://example.com/%d\">link %d</a> text, with \\ and é\n</div>\n", rng.IntN(9), rng.IntN(40), rng.IntN(1e6), rng.IntN(100))
		}
		return sb.String()
	}
	for _, size := range []int{48, 200} {
		b.Run(fmt.Sprintf("objects=%d", size), func(b *testing.B) {
			snap := &Snapshot{ID: "bench", Root: "/tmp/bench", Revision: 1}
			for i := range size {
				o := model.Object{ID: fmt.Sprintf("obj_%04d", i), Type: model.Note, Z: float64(i), Rev: 1,
					Frame:     model.Frame{X: float64(i * 40), Y: float64(i%7) * 33.5, W: 320, H: 240},
					CreatedBy: model.Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at,
					Props: map[string]any{"markdown": page(1500), "title": fmt.Sprintf("note %d", i)}}
				if i%10 == 0 {
					o.Type, o.Props = model.HTML, map[string]any{"html": page(30000), "title": "page"}
				}
				snap.Objects = append(snap.Objects, o)
			}
			var data []byte
			b.ReportAllocs()
			for b.Loop() {
				var err error
				if data, err = snap.Encode(); err != nil {
					b.Fatal(err)
				}
			}
			b.SetBytes(int64(len(data)))
		})
	}
}
