package mention

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

func BenchmarkCodeMentionShortLines(b *testing.B) {
	const size = 60 << 20
	board := &testBoard{id: "bench", root: b.TempDir()}
	f, err := os.Create(filepath.Join(board.root, "short.txt"))
	if err != nil {
		b.Fatal(err)
	}
	block := bytes.Repeat([]byte("1234567\n"), 1<<15)
	for written := 0; written < size; written += len(block) {
		if _, err := f.Write(block); err != nil {
			f.Close()
			b.Fatal(err)
		}
	}
	if err := f.Close(); err != nil {
		b.Fatal(err)
	}

	for _, tc := range []struct {
		name string
		rows []int
	}{
		{"one", []int{2}},
		{"three", []int{size / 8, 2, size / 16}},
	} {
		b.Run(tc.name, func(b *testing.B) {
			mentions := make([]model.Mention, 0, len(tc.rows))
			for _, row := range tc.rows {
				mentions = append(mentions, model.Mention{Target: map[string]any{
					"kind": "code", "object": "obj_code", "path": "short.txt", "lines": lines(row, row),
				}})
			}
			b.SetBytes(size)
			b.ReportAllocs()
			for b.Loop() {
				reads := NewReads(256 << 10)
				Context(mentions, Reading(board, reads), "", "msg", 1)
				reads.Fetch(b.Context())
				got := Context(mentions, Reading(board, reads), "", "msg", 1)
				if reads.Overflowed() || strings.Count(got, "  > ") != len(mentions) || !strings.Contains(got, "1234567") {
					b.Fatalf("unexpected context: %q", got)
				}
			}
		})
	}
}
