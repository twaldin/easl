package swiftjson

import (
	"bytes"
	"math"
	"math/bits"
	"runtime"
	"strings"
	"testing"
	"unicode/utf8"
)

// panicked is what f panics with, nil if it returns.
func panicked(f func()) (r any) {
	defer func() { r = recover() }()
	f()
	return nil
}

// tooLargeNULs is a string of NULs that, escaped and quoted (1,073,741,828 bytes), is within what
// an int of 32 bits holds, so not ErrTooLarge, but past the 1 GiB that bytes.Buffer grew no
// further than there (twice it passes what an int holds) from an empty pool's buffer.
const tooLargeNULs = 178_956_971

// collectAfter collects what t leaves once it ends: where an int is 32 bits, a 1 GiB buffer left to
// the collector, which looks for garbage again only once the heap has doubled, leaves the next test
// too little of what a pointer addresses to allocate in, which is fatal.
func collectAfter(t *testing.T) { t.Cleanup(runtime.GC) }

// Where an int is 32 bits, a string past the largest buffer bytes.Buffer grew to panics with
// bytes.ErrTooLarge as bytes.Buffer did, rather than being written in a buffer of just its size.
func TestAStringPastTheLargestBufferPanicsAsBytesBufferDid(t *testing.T) {
	if bits.UintSize != 32 {
		t.Skip("an int of 64 bits holds twice any buffer in memory")
	}
	collectAfter(t)
	nuls := strings.Repeat("\x00", tooLargeNULs)
	// The pool empty, as a process's first encoding finds it.
	runtime.GC()
	runtime.GC()
	var out []byte
	var err error
	if r := panicked(func() { out, err = Encode(nuls, false, false) }); r != bytes.ErrTooLarge {
		t.Errorf("%d bytes written (%v), panicked with %v; want a panic with bytes.ErrTooLarge", len(out), err, r)
	}
}

// What such a string leaves written, for a caller that recovers, is what bytes.Buffer left: the
// 1 GiB it grew to, full, ending partway through an escape (`\u00` written, its hex digits not),
// as bytes.Buffer was given an escape in parts.
func TestAStringPastTheLargestBufferLeavesWrittenWhatBytesBufferDid(t *testing.T) {
	if bits.UintSize != 32 {
		t.Skip("an int of 64 bits holds twice any buffer in memory")
	}
	collectAfter(t)
	nuls := strings.Repeat("\x00", tooLargeNULs)
	runtime.GC()
	runtime.GC()
	var r any
	var held []byte
	Encode(writeFunc(func(w *Writer) {
		defer func() { r, held = recover(), w.e.buf.Bytes() }()
		w.BeginObject()
		w.Key("k")
		w.String(nuls)
	}), false, false)
	const head, nul, tail = `{"k":"`, `\u0000`, `\u00`
	if r != bytes.ErrTooLarge || len(held) != 1<<30 || !bytes.HasPrefix(held, []byte(head)) || !bytes.HasSuffix(held, []byte(tail)) {
		t.Fatalf("panicked with %v, %d bytes written, %.6q…%q; want a panic with bytes.ErrTooLarge, %d bytes, %q…%q", r, len(held), held, held[max(len(held)-6, 0):], 1<<30, head, tail)
	}
	escaped := strings.Repeat(nul, 1<<12)
	for at, rest := len(head), held[len(head):len(held)-len(tail)]; len(rest) > 0; {
		n := min(len(rest), len(escaped))
		if string(rest[:n]) != escaped[:n] {
			t.Fatalf("from byte %d: %.24q…; want NULs, each escaped %q", at, rest[:n], nul)
		}
		at, rest = at+n, rest[n:]
	}
}

// A buffer that bytes.Buffer could not have grown by a byte (twice it and the byte pass what an
// int holds, or the allocator can't make twice it) panics with bytes.ErrTooLarge as bytes.Buffer
// did, having written nothing, for a closing bracket and an empty string alike: not with make's
// failure for a size past what an int holds or what it makes. What it holds isn't there to read.
func TestABufferThatCantGrowPanicsAsBytesBufferDid(t *testing.T) {
	helds := []int{math.MaxInt - 2}
	if bits.UintSize == 64 {
		helds = append(helds, 1<<(bits.UintSize-3))
	}
	for _, held := range helds {
		for what, write := range map[string]func(w *Writer){
			"a closing bracket": func(w *Writer) { w.EndArray() },
			"an empty string":   func(w *Writer) { w.String("") },
		} {
			e, free := nearlyFull(0)
			e.buf = e.buf[:held:held]
			r := panicked(func() { write(&Writer{e: e, depth: 1}) })
			if r != bytes.ErrTooLarge || e.buf.Len() != held || e.err != nil {
				t.Errorf("%s after %d bytes: panicked with %v, %d bytes written (%v); want a panic with bytes.ErrTooLarge", what, held, r, e.buf.Len()-held, e.err)
			}
			free()
		}
	}
}

// What is left of a string written a call at a time (writeEach, where bytes.Buffer would have
// stopped growing) is what finish writes, in a buffer grown to what finish grows it to at once:
// from the opening quote, or from the first escape after a pending run, into a buffer with no
// room or a little.
func TestWritingACallAtATimeWritesWhatFinishDoes(t *testing.T) {
	words := []string{"", "a", `q"uote`, `back\slash`, "a/b", "é", "\x00\x1f\x7f", "x\xff\xfe", "tab\tnew\nline\r", strings.Repeat("long/\"\n ", 400), strings.Repeat("\x00", 5000) + strings.Repeat("é", 20000)}
	for _, table := range []*[256]bool{&plain, &plainButSlash} {
		for _, s := range words {
			// Where write finishes s that the buffer's room runs out for at its first escape.
			at := 0
			for at < len(s) {
				if c := s[at]; table[c] {
					at++
				} else if r, size := utf8.DecodeRuneInString(s[at:]); c >= utf8.RuneSelf && (r != utf8.RuneError || size > 1) {
					at += size
				} else {
					break
				}
			}
			for _, from := range []struct {
				open   bool
				run, i int
			}{{true, 0, 0}, {false, 0, at}} {
				for _, held := range []int{0, 3, 100, 40000} {
					for _, room := range []int{0, 10} {
						e := &encoder{buf: make(buffer, held, held+room)}
						e.finish(e.buf, from.open, s, from.run, from.i, table)
						each := make(buffer, held, held+room)
						each.writeEach(from.open, s, from.run, from.i, table)
						if string(each) != string(e.buf) || cap(each) != cap(e.buf) {
							t.Errorf("%.12q %+v after %d bytes, %d more room: %.40q in %d bytes; finish writes %.40q in %d", s, from, held, room, each[held:], cap(each), e.buf[held:], cap(e.buf))
						}
					}
				}
			}
		}
	}
}
