package swiftjson

import (
	"fmt"
	"math"
	"math/bits"
	"math/rand/v2"
	"strings"
	"testing"
	"unsafe"
)

// writeFunc is a Writable that writes what its function gives the Writer.
type writeFunc func(*Writer)

func (f writeFunc) WriteJSON(w *Writer) { f(w) }

// randomWrites gives w n calls of any Writer method a tape records, in no valid order: brackets
// that close what was never opened or stay open, keys with no value or two in a row, and, below
// depth 2, tapes of the same. The layout of the commas and colons is what is under test, not the
// shape of the JSON.
func randomWrites(w *Writer, rng *rand.Rand, n, nested int) {
	words := []string{"", "a", `q"uote`, `back\slash`, "a/b", "é", "\x00\x1f\x7f", "\xff\xfe", "tab\tnew\nline\r", "</script>", strings.Repeat("long/\"\n ", 40)}
	numbers := []float64{0, math.Copysign(0, -1), 1, -1, 0.5, 1e21, -1e-7, 9007199254740993, 123456789.125, 1 << 62}
	for range n {
		switch rng.IntN(13) {
		case 0:
			w.BeginObject()
		case 1:
			w.EndObject()
		case 2:
			w.BeginArray()
		case 3:
			w.EndArray()
		case 4, 5:
			w.Key(words[rng.IntN(len(words))])
		case 6, 7:
			w.String(words[rng.IntN(len(words))])
		case 8, 9:
			w.Number(numbers[rng.IntN(len(numbers))])
		case 10:
			w.Any([]any{nil, true, false}[rng.IntN(3)])
		case 11:
			if nested > 0 {
				inner := NewTape(0, 0, 0)
				randomWrites(inner.Writer(), rng, 1+rng.IntN(12), nested-1)
				w.Any(inner)
			}
		case 12:
			w.Any(map[string]any{"k/": []any{1.5, "v"}})
		}
	}
}

// A tape played into a compact encoding with no limit, which takes the straight route into its
// buffer, writes what the Writer methods write one by one: the same bytes whatever the order of
// brackets, keys and values, and the Writer left in the same place for what is written after it
// (a comma, or a value waiting for its key). A limit that nothing reaches has the encoding take
// the Writer's own route, so the two are told apart by it alone.
func TestTapeReplayWritesWhatTheWriterWrites(t *testing.T) {
	for seed := uint64(1); seed <= 400; seed++ {
		for _, slashes := range []bool{false, true} {
			t.Run(fmt.Sprintf("seed %d slashes %v", seed, slashes), func(t *testing.T) {
				rng := rand.New(rand.NewPCG(seed, 7))
				tape := NewTape(0, 0, 0)
				randomWrites(tape.Writer(), rng, 1+rng.IntN(60), 2)
				if tape.Err() != nil {
					t.Fatal(tape.Err())
				}
				// The tape carried alone, as a map's value (at depth), and written straight to a
				// Writer partway through what it writes, which may leave it a comma to write, a
				// key's value to follow, or brackets more or fewer open, and is left where the
				// tape's tokens left it.
				prefix, suffix := rng.Uint64(), rng.Uint64()
				carriers := map[string]any{
					"alone":  tape,
					"inside": map[string]any{"a": []any{tape, 1.0, tape}, "b": tape},
					"between": writeFunc(func(w *Writer) {
						randomWrites(w, rand.New(rand.NewPCG(prefix, 1)), 6, 1)
						tape.WriteJSON(w)
						randomWrites(w, rand.New(rand.NewPCG(suffix, 2)), 6, 1)
						tape.WriteJSON(w)
						w.Any(nil)
					}),
				}
				for name, carrier := range carriers {
					want, wantErr := EncodeWithin(carrier, false, slashes, math.MaxInt)
					got, gotErr := EncodeWithin(carrier, false, slashes, 0)
					if wantErr != nil || gotErr != nil {
						t.Fatalf("%s: %v, %v", name, gotErr, wantErr)
					}
					if string(got) != string(want) {
						t.Errorf("%s:\ngot  %s\nwant %s", name, got, want)
					}
				}
			})
		}
	}
}

// writtenBothWays is what write writes, in a compact encoding, by the Writer methods (at a limit
// nothing reaches) and by replay (at none), and what it panics with, which must be the same.
func writtenBothWays(t *testing.T, what string, slashes bool, write func(*Writer)) (out []byte, err error, panicked any) {
	t.Helper()
	run := func(limit int) (out []byte, err error, panicked any) {
		out, err = EncodeWithin(writeFunc(func(w *Writer) {
			defer func() { panicked = recover() }()
			write(w)
		}), false, slashes, limit)
		return
	}
	out, err, panicked = run(math.MaxInt)
	replayed, replayErr, replayPanicked := run(0)
	if string(replayed) != string(out) || fmt.Sprint(replayErr) != fmt.Sprint(err) || fmt.Sprint(replayPanicked) != fmt.Sprint(panicked) {
		t.Errorf("%s: replayed %s, %v, panicked %v; the Writer methods write %s, %v, panic %v", what, replayed, replayErr, replayPanicked, out, err, panicked)
	}
	return
}

// A tape written straight to a Writer partway through what it writes (WriteJSON, where Any
// writes it with a Writer of its own) leaves the Writer where its tokens did, whichever way it is
// played: after a key, with its value written; after an array's element, or none, with the next
// to follow a comma; with the brackets it opens or closes open or closed.
func TestTapeReplayLeavesTheWriterWhereItsTokensDo(t *testing.T) {
	tapeOf := func(write func(w *Writer)) *Tape {
		tape := NewTape(0, 0, 0)
		write(tape.Writer())
		return tape
	}
	value := tapeOf(func(w *Writer) { w.Any(map[string]any{"a": []any{1.0}}) })
	opens := tapeOf(func(w *Writer) { w.BeginArray(); w.Number(1) })
	closes := tapeOf(func(w *Writer) { w.Number(1); w.EndArray() })
	for what, c := range map[string]struct {
		before func(w *Writer)
		tape   *Tape
		after  func(w *Writer)
		want   string
	}{
		"a key's value":                {func(w *Writer) { w.BeginObject(); w.Key("k") }, value, func(w *Writer) { w.Key("l"); w.Number(2); w.EndObject() }, `{"k":{"a":[1]},"l":2}`},
		"an array's element after one": {func(w *Writer) { w.BeginArray(); w.Number(0) }, value, func(w *Writer) { w.Number(2); w.EndArray() }, `[0,{"a":[1]},2]`},
		"an array's first element":     {func(w *Writer) { w.BeginArray() }, value, func(w *Writer) { w.Number(2); w.EndArray() }, `[{"a":[1]},2]`},
		"a bracket it opens":           {func(w *Writer) { w.BeginArray() }, opens, func(w *Writer) { w.Number(2); w.EndArray(); w.EndArray() }, `[[1,2]]`},
		"a bracket it closes":          {func(w *Writer) { w.BeginArray(); w.Number(0) }, closes, func(w *Writer) { w.Number(2) }, `[0,1]2`},
	} {
		for _, slashes := range []bool{false, true} {
			out, err, panicked := writtenBothWays(t, what, slashes, func(w *Writer) {
				c.before(w)
				c.tape.WriteJSON(w)
				c.after(w)
			})
			if string(out) != c.want || err != nil || panicked != nil {
				t.Errorf("%s: %s, %v, panicked %v; want %s", what, out, err, panicked, c.want)
			}
		}
	}
}

// A tape that holds what no Writer records (a token of no kind there is, a NaN or infinity, a
// key, string or number left out of its list, as one is when the lists of a copy of a tape are
// written through another) is replayed as the Writer methods play it, after an array's element:
// what isn't a token is written as nothing, with no comma, and leaves a key waiting for its value;
// a NaN or infinity fails the encoding (NonFinite) before a byte of it, or of a token after it,
// is written; a token left out panics as reading it from its list does, with what is before it
// written and the Writer left after it, where a caller that recovers goes on writing.
func TestCorruptTapesReplayAsTheWriterPlaysThem(t *testing.T) {
	nan := NonFinite{math.NaN()}
	for what, c := range map[string]struct {
		tape     *Tape
		want     string
		err      error
		panicked bool
	}{
		"no kind, before null":           {tape: &Tape{kinds: []tokenKind{tokFalse + 1, tokNull}}, want: `[true,null,false]`},
		"no kind, before a key":          {tape: &Tape{kinds: []tokenKind{tokBeginObject, tokKey, tokTrue, 255, tokKey, tokNull, tokEndObject}, strs: []string{"a", "b"}}, want: `[true,{"a":true,"b":null},false]`},
		"no kind, after a key":           {tape: &Tape{kinds: []tokenKind{tokBeginObject, tokKey, tokTrue, tokKey, 255, tokNull, tokEndObject}, strs: []string{"a", "b"}}, want: `[true,{"a":true,"b":null},false]`},
		"NaN":                            {tape: &Tape{kinds: []tokenKind{tokNumber}, nums: []float64{math.NaN()}}, err: nan},
		"infinity":                       {tape: &Tape{kinds: []tokenKind{tokBeginArray, tokNumber, tokEndArray}, nums: []float64{math.Inf(1)}}, err: NonFinite{math.Inf(1)}},
		"minus infinity, after a number": {tape: &Tape{kinds: []tokenKind{tokNumber, tokNumber}, nums: []float64{1, math.Inf(-1)}}, err: NonFinite{math.Inf(-1)}},
		"NaN, before a string left out":  {tape: &Tape{kinds: []tokenKind{tokNumber, tokString}, nums: []float64{math.NaN()}}, err: nan},
		"a string left out":              {tape: &Tape{kinds: []tokenKind{tokBeginArray, tokString}}, want: `[true,[false]`, panicked: true},
		"a string left out, before NaN":  {tape: &Tape{kinds: []tokenKind{tokString, tokNumber}, nums: []float64{math.NaN()}}, want: `[true,false]`, panicked: true},
		"a key left out":                 {tape: &Tape{kinds: []tokenKind{tokBeginObject, tokKey, tokTrue, tokKey}, strs: []string{"a"}}, want: `[true,{"a":true,false]`, panicked: true},
		"a number left out":              {tape: &Tape{kinds: []tokenKind{tokBeginArray, tokNumber, tokNumber}, nums: []float64{1}}, want: `[true,[1,false]`, panicked: true},
	} {
		for _, slashes := range []bool{false, true} {
			out, err, panicked := writtenBothWays(t, what, slashes, func(w *Writer) {
				w.BeginArray()
				w.Any(true)
				defer func() {
					r := recover()
					w.Any(false)
					w.EndArray()
					if r != nil {
						panic(r)
					}
				}()
				c.tape.WriteJSON(w)
			})
			if string(out) != c.want || fmt.Sprint(err) != fmt.Sprint(c.err) || (panicked != nil) != c.panicked {
				t.Errorf("%s: %s, %v, panicked %v; want %s, %v, a panic %v", what, out, err, panicked, c.want, c.err, c.panicked)
			}
			if got, ok := err.(NonFinite); ok {
				if want, _ := c.err.(NonFinite); fmt.Sprint(got.Value) != fmt.Sprint(want.Value) {
					t.Errorf("%s: NonFinite{%v}; want NonFinite{%v}", what, got.Value, want.Value)
				}
			}
		}
	}
}

// Where less is left of what an int holds than a tape writes (as is where an int is 32 bits, or
// where a string is longer than all an int holds), the tape is too large where the Writer methods
// find it, with no limit as at a limit of the most an int holds, before a byte that doesn't fit
// is written: a literal with a byte left, NULs whose bytes and quotes fit what is left but whose
// escapes (6 bytes each) don't, and a string longer than an int holds but a byte, none of which
// past its first byte is there to read.
func TestTapesPastWhatIsLeftOfWhatAnIntHoldsAreTooLarge(t *testing.T) {
	backing := []byte("x")
	var huge string
	header := (*struct {
		data *byte
		len  int
	})(unsafe.Pointer(&huge))
	header.data, header.len = &backing[0], math.MaxInt-1
	nuls := strings.Repeat("\x00", 100)
	for what, c := range map[string]struct {
		value any
		left  int
	}{
		"true with a byte left":       {true, 1},
		"NULs whose escapes pass it":  {nuls, 6*len(nuls) + 1},
		"a string longer than it all": {huge, math.MaxInt},
	} {
		tape := NewTape(0, 0, 0)
		tape.Writer().Any(c.value)
		for _, limit := range []int{math.MaxInt, 0} {
			try(t, what, func() {
				// What the buffer says it holds, none of which is read.
				e, free := nearlyFull(limit)
				defer free()
				held := math.MaxInt - c.left
				e.buf = e.buf[:held:held]
				tape.WriteJSON(&Writer{e: e})
				if e.err != ErrTooLarge || e.buf.Len() != held {
					t.Errorf("%s at a limit of %d: %d bytes written, %v", what, limit, e.buf.Len()-held, e.err)
				}
			})
		}
	}
}

// Where an int is 32 bits, a tape of a string of 357,913,942 NULs, which escaped and quoted
// takes 2,147,483,654 bytes (past what an int holds), is too large with no limit, rather than
// written as far as memory goes.
func TestTapesWhoseSizePassesWhatAnIntHoldsAreTooLarge(t *testing.T) {
	if bits.UintSize != 32 {
		t.Skip("an int of 64 bits holds the size any tape writes")
	}
	nuls := make([]byte, 357_913_942)
	tape := NewTape(0, 0, 0)
	tape.Writer().String(unsafe.String(&nuls[0], len(nuls)))
	try(t, "NULs", func() {
		if out, err := Encode(tape, false, false); err != ErrTooLarge || out != nil {
			t.Errorf("%.30s, %v", out, err)
		}
	})
}

// A tape that is not recorded at depth 0 is played at the depth its carrier is at, after the
// elements before it and before the ones after it, as an array's element and an object's value.
func TestTapeReplayAtDepth(t *testing.T) {
	tape := NewTape(0, 0, 0)
	tape.Writer().Any(map[string]any{"b": []any{1.0, "x/y", nil}, "a": true})
	for _, slashes := range []bool{false, true} {
		got, err := Encode(map[string]any{"z": []any{1.0, tape, tape, map[string]any{"t": tape}}, "y": tape}, false, slashes)
		if err != nil {
			t.Fatal(err)
		}
		want, err := Encode(map[string]any{"z": []any{1.0, map[string]any{"b": []any{1.0, "x/y", nil}, "a": true}, map[string]any{"b": []any{1.0, "x/y", nil}, "a": true}, map[string]any{"t": map[string]any{"b": []any{1.0, "x/y", nil}, "a": true}}}, "y": map[string]any{"b": []any{1.0, "x/y", nil}, "a": true}}, false, slashes)
		if err != nil {
			t.Fatal(err)
		}
		if string(got) != string(want) {
			t.Errorf("slashes %v:\ngot  %s\nwant %s", slashes, got, want)
		}
	}
}
