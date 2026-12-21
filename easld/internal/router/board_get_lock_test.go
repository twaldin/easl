package router

import (
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// textShapes is `count` shapes each holding `size` bytes of text: a board whose reply is big
// and whose copy for the reply is small.
func textShapes(count, size int) []model.Object {
	text := strings.Repeat("é/x\n", size/5)
	text += strings.Repeat("a", size-len(text))
	at := time.Date(2026, 5, 6, 7, 8, 9, 0, time.UTC)
	objects := make([]model.Object, count)
	for i := range objects {
		objects[i] = model.Object{
			ID: "obj_t" + itoa(i), Type: model.Shape, Z: float64(i), Rev: 1,
			Frame:     model.Frame{X: float64(i%16) * 120, Y: float64(i/16) * 80, W: 100, H: 60},
			CreatedBy: model.Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at,
			Props: map[string]any{"kind": "rect", "text": text, "style": map[string]any{"fill": "#fff"}},
		}
	}
	return objects
}

// openSecondBoard opens another board in r's registry, with one shape, and returns the shape's id.
func openSecondBoard(tb testing.TB, r *Router) (shape string) {
	tb.Helper()
	root := filepath.Join(tb.TempDir(), "other")
	if err := os.MkdirAll(root, 0o755); err != nil {
		tb.Fatal(err)
	}
	r.reg.Mu.Lock()
	b, err := r.reg.Open(root)
	r.reg.Mu.Unlock()
	if err != nil {
		tb.Fatal(err)
	}
	created := callOK(tb, r, "object.create", map[string]any{"board": b.ID(), "type": "shape", "props": map[string]any{"kind": "rect"}})
	return idOf(created)
}

// boardGetRequest is the board.get of the board a big one is read by.
func boardGetRequest(boardID string) map[string]any {
	return map[string]any{"id": "r", "method": "board.get", "params": map[string]any{"board": boardID}}
}

// Reading a big board holds the registry's lock for the copy of what the reply reads, not for
// the writing of the reply: every other board's request waits for the lock, so the writing is
// the time a read may not take under it. The time held, least of many reads, is under a quarter
// of the time the reply takes to write, least of the same reads.
func TestBoardGetHoldsTheLockForTheCopyNotTheEncoding(t *testing.T) {
	r, b := openArrowBoard(t, textShapes(128, 32<<10))
	req := boardGetRequest(b.ID())
	held, encoded := time.Hour, time.Hour
	for range 25 {
		start := time.Now()
		reply, _, _ := r.locked(req, &conn{}, false)
		held = min(held, time.Since(start))
		start = time.Now()
		line, err := swiftjson.Encode(reply, false, true)
		encoded = min(encoded, time.Since(start))
		if err != nil || len(line) < 128*32<<10 {
			t.Fatalf("%d bytes, %v", len(line), err)
		}
	}
	if held*4 > encoded {
		t.Fatalf("board.get held the lock %v, and the reply takes %v to write", held, encoded)
	}
}

// A request for another board waits for a board.get of a big one no longer than it waits for
// the copy: its slowest of many, under reads going on, is far from the time of writing the reply.
func TestUnrelatedBoardWriteIsNotHeldUpByBoardGetEncoding(t *testing.T) {
	if raceDetector {
		t.Skip("timing")
	}
	r, b := openArrowBoard(t, textShapes(128, 32<<10))
	shape := openSecondBoard(t, r)
	readBoardGet(t, r, boardGetRequest(b.ID())) // warm the encoders
	encoded := time.Hour
	for range 15 {
		start := time.Now()
		readBoardGet(t, r, boardGetRequest(b.ID()))
		encoded = min(encoded, time.Since(start))
	}
	stop := make(chan struct{})
	var readers sync.WaitGroup
	for range 2 {
		readers.Add(1)
		go func() {
			defer readers.Done()
			for {
				select {
				case <-stop:
					return
				default:
					readBoardGet(t, r, boardGetRequest(b.ID()))
				}
			}
		}()
	}
	var waits []time.Duration
	for i := range 400 {
		start := time.Now()
		callOK(t, r, "object.update", map[string]any{"id": shape, "props": map[string]any{"textSize": float64(i)}})
		waits = append(waits, time.Since(start))
	}
	close(stop)
	readers.Wait()
	slices.Sort(waits)
	if p90 := waits[len(waits)*9/10]; p90 > encoded/2 {
		t.Fatalf("p90 wait of an update of another board: %v; reading the board takes %v", p90, encoded)
	}
}

func readBoardGet(tb testing.TB, r *Router, req map[string]any) {
	reply := r.HandleConn(req, &conn{})
	if _, err := swiftjson.Encode(reply, false, true); err != nil {
		tb.Error(err)
	}
}

// BenchmarkBoardGetLockHold is the time board.get holds the registry's lock (lock-ns/op; ns/op
// is that and the reply's writing) on a board of 128 shapes holding 32 KiB of text each, and BenchmarkUnrelatedWriteDuringBoardGet the
// time an object.update of another board takes (ns/op is its mean; its median, 99th percentile
// and longest too) while two readers read that one.
func BenchmarkBoardGetLockHold(b *testing.B) {
	r, bd := openArrowBoard(b, textShapes(128, 32<<10))
	req := boardGetRequest(bd.ID())
	var held time.Duration
	for b.Loop() {
		start := time.Now()
		reply, _, _ := r.locked(req, &conn{}, false)
		held += time.Since(start)
		if _, err := swiftjson.Encode(reply, false, true); err != nil {
			b.Fatal(err)
		}
	}
	b.ReportMetric(float64(held.Nanoseconds())/float64(b.N), "lock-ns/op")
}

func BenchmarkUnrelatedWriteDuringBoardGet(b *testing.B) {
	r, bd := openArrowBoard(b, textShapes(128, 32<<10))
	shape := openSecondBoard(b, r)
	stop := make(chan struct{})
	var readers sync.WaitGroup
	for range 2 {
		readers.Add(1)
		go func() {
			defer readers.Done()
			for {
				select {
				case <-stop:
					return
				default:
					readBoardGet(b, r, boardGetRequest(bd.ID()))
				}
			}
		}()
	}
	var waits []time.Duration
	b.ResetTimer()
	for i := 0; b.Loop(); i++ {
		start := time.Now()
		callOK(b, r, "object.update", map[string]any{"id": shape, "props": map[string]any{"textSize": float64(i)}})
		waits = append(waits, time.Since(start))
	}
	b.StopTimer()
	close(stop)
	readers.Wait()
	slices.Sort(waits)
	b.ReportMetric(float64(waits[len(waits)/2].Nanoseconds()), "p50-ns")
	b.ReportMetric(float64(waits[len(waits)*99/100].Nanoseconds()), "p99-ns")
	b.ReportMetric(float64(waits[len(waits)-1].Nanoseconds()), "max-ns")
}
