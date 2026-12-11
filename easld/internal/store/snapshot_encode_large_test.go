//go:build !race

package store

import (
	"math"
	"runtime"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// A board file under what the encoder's pool keeps (4 MiB), of an HTML page of short lines, each
// escaped, and a 3 MiB inline image, is written in a buffer the pool keeps: once it holds the last
// one's, a save allocates no more than the copy out of it, rather than three times the file each
// time in a buffer grown for the page a byte each and then again, doubled, for its escapes. The
// race detector drops what the pool is given, so this counts bytes without it.
func TestALargeInlinePageIsWrittenInABufferThePoolKeeps(t *testing.T) {
	page := strings.Repeat("<p class=\"x\">a</p>\n", 4096) + "<img src=\"data:image/png;base64," + strings.Repeat("A", 3<<20) + "\">"
	snap := Snapshot{ID: "bench", Root: "/bench", Objects: []model.Object{{ID: "obj_test", Type: model.HTML, Props: map[string]any{"html": page}}}}
	// The pool empty, as a process's first save finds it.
	runtime.GC()
	runtime.GC()
	least, size := uint64(math.MaxUint64), 0
	for range 4 {
		var before, after runtime.MemStats
		runtime.ReadMemStats(&before)
		data, err := snap.Encode()
		runtime.ReadMemStats(&after)
		if err != nil || len(data) < len(page) || len(data) >= 4<<20 {
			t.Fatalf("%d bytes written (%v)", len(data), err)
		}
		least, size = min(least, after.TotalAlloc-before.TotalAlloc), len(data)
	}
	if least > uint64(size+size/8) {
		t.Errorf("a %d-byte board file took %d bytes to write, at the least of 4 saves", size, least)
	}
}
