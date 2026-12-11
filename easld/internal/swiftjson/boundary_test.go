//go:build linux || darwin

package swiftjson

import (
	"bytes"
	"fmt"
	"math"
	"math/bits"
	"math/rand/v2"
	"os"
	"runtime"
	"runtime/debug"
	"syscall"
	"testing"
	"unsafe"
)

// mapped is n bytes outside Go's heap, of which the first readable (whole pages) can be read and
// written, and the rest can't be read: reading them faults, which debug.SetPanicOnFault makes a
// panic.
func mapped(t *testing.T, readable, n int) []byte {
	t.Helper()
	m, err := syscall.Mmap(-1, 0, n, syscall.PROT_NONE, syscall.MAP_PRIVATE|syscall.MAP_ANON)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { syscall.Munmap(m) })
	if err := syscall.Mprotect(m[:readable], syscall.PROT_READ|syscall.PROT_WRITE); err != nil {
		t.Fatal(err)
	}
	return m
}

// unreadable is head followed by n bytes that can't be read, from m, mapped with a readable page
// of at least head's bytes before them.
func unreadable(m []byte, page int, head string, n int) string {
	copy(m[page-len(head):], head)
	return unsafe.String(&m[page-len(head)], len(head)+n)
}

// boundary is an encoder at limit (none when 0) whose buffer says it holds held bytes, none of
// which is there to read, and has room for len(room) more, written to room. One that holds 2^61
// bytes can't grow, as twice that is more than the allocator makes, nor can one whose room ends at
// 2^62, as twice that passes what an int holds. free lets the buffer go.
func boundary(limit, held int, room []byte) (e *encoder, free func()) {
	type sliceHeader struct {
		data     unsafe.Pointer
		len, cap int
	}
	e = &encoder{limit: limit}
	header := (*sliceHeader)(unsafe.Pointer(&e.buf))
	*header = sliceHeader{unsafe.Add(unsafe.Pointer(unsafe.SliceData(room)), -held), held, held + len(room)}
	return e, func() { *header = sliceHeader{} }
}

// A string whose opening quote, or a run or an escape of it, is where bytes.Buffer stopped growing
// (twice the buffer and what is written pass what an int holds) panics with bytes.ErrTooLarge as
// bytes.Buffer did, with what it had written, having read no more of the string than it had:
// none past that run or escape, which here can't be read.
func TestAStringWhereTheBufferStopsGrowingIsReadNoFurther(t *testing.T) {
	if bits.UintSize != 64 {
		t.Skip("an int of 32 bits stops a buffer that is in memory, which TestAStringAfterTheLargestBufferIsReadNoFurther fills")
	}
	page := os.Getpagesize()
	text, room := mapped(t, page, page+4096), mapped(t, page, page)
	defer debug.SetPanicOnFault(debug.SetPanicOnFault(true))
	for what, c := range map[string]struct {
		head string
		room int
		want string
	}{
		"its opening quote":       {"", 0, ``},
		"a run":                   {"abcd\x00", 3, `"`},
		"an escape":               {"\x00", 5, `"\u00`},
		"a byte that isn't UTF-8": {"\xff", 4, `"`},
		"a run after an escape":   {"\nabc\t", 5, `"\n`},
	} {
		s := unreadable(text, page, c.head, 4096)
		held := 1<<(bits.UintSize-2) - c.room
		e, free := boundary(0, held, room[:c.room])
		r := panicked(func() { (&Writer{e: e}).String(s) })
		if written := string(room[:e.buf.Len()-held]); r != bytes.ErrTooLarge || written != c.want || e.err != nil {
			t.Errorf("%s: panicked with %v, %q written (%v); want a panic with bytes.ErrTooLarge, %q written", what, r, written, e.err, c.want)
		}
		free()
	}
	if r := panicked(func() {
		if text[page] != 0 {
			t.Error("a byte past the readable page read as written")
		}
	}); r == nil {
		t.Error("reading past the readable page did not fault")
	}
}

// Where an int is 32 bits, a string after a 1 GiB buffer bytes.Buffer grew no further than (it
// holds an array's opening bracket, a string of NULs and a comma) panics with bytes.ErrTooLarge,
// as bytes.Buffer did, at its opening quote or in its first escape, without being read past it:
// not scanned to its end (32 MiB here, which can't be read) first.
func TestAStringAfterTheLargestBufferIsReadNoFurther(t *testing.T) {
	if bits.UintSize != 32 {
		t.Skip("an int of 64 bits holds twice any buffer in memory")
	}
	collectAfter(t)
	page := os.Getpagesize()
	text := mapped(t, page, page+32<<20)
	defer debug.SetPanicOnFault(debug.SetPanicOnFault(true))
	nuls := make([]byte, 178_956_970)
	for what, c := range map[string]struct {
		nuls       int
		head, tail string
	}{
		"its opening quote": {178_956_970, "", `\u0000",`},
		"its first escape":  {178_956_969, "\x00", `\u0000","\u000`},
	} {
		s := unreadable(text, page, c.head, 32<<20)
		runtime.GC()
		runtime.GC()
		w := &Writer{e: &encoder{}}
		r := panicked(func() {
			w.BeginArray()
			w.String(unsafe.String(&nuls[0], c.nuls))
			w.String(s)
		})
		if held := w.e.buf.Bytes(); r != bytes.ErrTooLarge || len(held) != 1<<30 || !bytes.HasSuffix(held, []byte(c.tail)) {
			t.Errorf("%s: panicked with %v, %d bytes written, ending %q; want a panic with bytes.ErrTooLarge, %d bytes, ending %q", what, r, len(held), held[max(len(held)-len(c.tail), 0):], 1<<30, c.tail)
		}
	}
}

// A tape that panics where the buffer can't grow (bytes.ErrTooLarge) leaves the Writer as the
// Writer methods leave it, for a caller that recovers and writes on, however far it got: replayed
// (no limit) and played through the methods (a limit nothing reaches), it writes the same, panics
// the same, and leaves the same depth, comma and pending key, after which a NaN fails or panics
// the same. A closed bracket is closed, and a key's value that panics has taken the key.
func TestATapeThatPanicsLeavesTheWriterAsTheWriterMethodsDo(t *testing.T) {
	if bits.UintSize != 64 {
		t.Skip("a tape is replayed only with 2^62 bytes left of what an int holds")
	}
	const held = 1 << (bits.UintSize - 3)
	room := mapped(t, 64<<10, 64<<10)
	// What a tape panics with, writes and leaves of the Writer, then what a NaN written after it
	// panics with, writes in all, and fails the encoding with.
	type outcome struct {
		panicked, written string
		depth             int
		comma, key        bool
		then, writing     string
		err               string
	}
	// run writes tape, at limit, to a Writer as it was, with r bytes of room, then a NaN.
	run := func(tape *Tape, limit, r int, was Writer) (o outcome) {
		e, free := boundary(limit, held, room[:r])
		defer free()
		w := was
		w.e = e
		o.panicked = fmt.Sprint(panicked(func() { tape.WriteJSON(&w) }))
		o.written = string(room[:e.buf.Len()-held])
		o.depth, o.comma, o.key = w.depth, w.comma, w.key
		o.then = fmt.Sprint(panicked(func() { w.Any(math.NaN()) }))
		o.writing, o.err = string(room[:e.buf.Len()-held]), fmt.Sprint(e.err)
		return o
	}
	tapeOf := func(write func(w *Writer)) *Tape {
		tape := NewTape(0, 0, 0)
		write(tape.Writer())
		return tape
	}
	tooLarge, none, nan := fmt.Sprint(bytes.ErrTooLarge), fmt.Sprint(nil), fmt.Sprint(NonFinite{math.NaN()})
	for what, c := range map[string]struct {
		was  Writer
		tape *Tape
		want outcome
	}{
		"a closing bracket": {Writer{depth: 1, comma: true}, tapeOf(func(w *Writer) { w.EndArray() }),
			outcome{panicked: tooLarge, depth: 0, comma: true, then: none, err: nan}},
		"a key's value": {Writer{depth: 1, comma: true, key: true}, tapeOf(func(w *Writer) { w.String("v") }),
			outcome{panicked: tooLarge, depth: 1, comma: true, then: tooLarge, err: none}},
	} {
		if got := run(c.tape, 0, 0, c.was); got != c.want {
			t.Errorf("%s: %+v; want %+v", what, got, c.want)
		}
	}
	var tapes []*Tape
	for _, write := range []func(w *Writer){
		func(w *Writer) { w.BeginObject() },
		func(w *Writer) { w.EndObject() },
		func(w *Writer) { w.BeginArray() },
		func(w *Writer) { w.EndArray() },
		func(w *Writer) { w.Key("k/") },
		func(w *Writer) { w.String("s\x00é\xff") },
		func(w *Writer) { w.Number(-1.5) },
		func(w *Writer) { w.Any(nil) },
		func(w *Writer) { w.Any(true) },
		func(w *Writer) { w.Any(false) },
	} {
		tapes = append(tapes, tapeOf(write))
	}
	for seed := uint64(1); seed <= 40; seed++ {
		rng := rand.New(rand.NewPCG(seed, 11))
		tapes = append(tapes, tapeOf(func(w *Writer) { randomWrites(w, rng, 1+rng.IntN(24), 1) }))
	}
	for i, tape := range tapes {
		for _, was := range []Writer{{}, {comma: true}, {key: true}, {comma: true, key: true}, {depth: 1}, {depth: 1, comma: true}, {depth: 1, key: true}, {depth: 1, comma: true, key: true}} {
			all := run(tape, math.MaxInt, len(room), was)
			if all.panicked != none {
				t.Fatalf("tape %d after %+v: panicked with %s with all the room it takes", i, was, all.panicked)
			}
			for r := range len(all.written) + 1 {
				if played, replayed := run(tape, math.MaxInt, r, was), run(tape, 0, r, was); replayed != played {
					t.Fatalf("tape %d after %+v with %d bytes of room: replayed %+v; the Writer methods %+v", i, was, r, replayed, played)
				}
			}
		}
	}
}
