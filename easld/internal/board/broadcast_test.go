package board

import (
	"fmt"
	"math"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/swiftjson"
)

type lineSink struct{ lines [][]byte }

func (s *lineSink) Send(any) bool                { panic("an event sent to a LineSink unencoded") }
func (s *lineSink) IsOpen() bool                 { return true }
func (s *lineSink) SendEncoded(line []byte) bool { s.lines = append(s.lines, line); return true }

// Every subscriber that hears an event is sent one encoding of it, the line Send would write.
func TestAnEventIsEncodedOnceForItsSubscribers(t *testing.T) {
	r := &Registry{}
	hears, all, elsewhere, deaf := &lineSink{}, &lineSink{}, &lineSink{}, &lineSink{}
	r.Subscribe(hears, "brd_a", []string{"object.updated"})
	r.Subscribe(all, "", nil)
	r.Subscribe(elsewhere, "brd_b", nil)
	r.Subscribe(deaf, "brd_a", []string{"object.deleted"})
	data := map[string]any{"id": "obj_a", "props": map[string]any{"html": "</p>\u2028 é"}}
	r.broadcast("object.updated", data, "brd_a")
	want, err := swiftjson.Encode(map[string]any{"event": "object.updated", "board": "brd_a", "data": data}, false, true)
	if err != nil {
		t.Fatal(err)
	}
	for _, s := range []*lineSink{hears, all} {
		if len(s.lines) != 1 || string(s.lines[0]) != string(want)+"\n" {
			t.Fatalf("sent %q, want %q and its newline", s.lines, want)
		}
	}
	if &hears.lines[0][0] != &all.lines[0][0] {
		t.Error("the event was encoded for each subscriber")
	}
	if len(elsewhere.lines)+len(deaf.lines) != 0 {
		t.Errorf("sent to subscribers that don't hear it: %q %q", elsewhere.lines, deaf.lines)
	}
	r.broadcast("object.updated", math.NaN(), "brd_a")
	if len(hears.lines) != 1 {
		t.Errorf("an event no line can hold was sent as %q", hears.lines[1])
	}
}

// BenchmarkBroadcast is an event of an object whose page is 1 or 300 KB, to 1, 5 and 10 subscribers.
func BenchmarkBroadcast(b *testing.B) {
	for _, kb := range []int{1, 300} {
		data := map[string]any{"id": "obj_a", "props": map[string]any{"html": strings.Repeat("<p>metric/value</p>\n", kb*1024/20)}}
		for _, subscribers := range []int{1, 5, 10} {
			b.Run(fmt.Sprintf("page=%dKB/subscribers=%d", kb, subscribers), func(b *testing.B) {
				r := &Registry{}
				for range subscribers {
					r.Subscribe(&dropSink{}, "", nil)
				}
				b.ReportAllocs()
				for b.Loop() {
					r.broadcast("object.updated", data, "brd_a")
				}
			})
		}
	}
}

type dropSink struct{}

func (*dropSink) Send(v any) bool              { _, err := swiftjson.Encode(v, false, true); return err == nil }
func (*dropSink) IsOpen() bool                 { return true }
func (*dropSink) SendEncoded(line []byte) bool { return true }
