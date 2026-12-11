//go:build !race

package swiftjson

import (
	"runtime"
	"strings"
	"testing"
)

// An output too big for the pool is handed over as it was written, not copied again, whether or
// not the pool holds a buffer to start from.
func TestEncodeDoesNotCopyAnOutputThePoolWillNotKeep(t *testing.T) {
	big := strings.Repeat("x", 2*maxKept)
	for _, pool := range []string{"as it is", "holding a buffer just under the most it keeps"} {
		if pool != "as it is" {
			Encode(strings.Repeat("p", maxKept-2), false, false)
		}
		var before, after runtime.MemStats
		runtime.ReadMemStats(&before)
		out, err := Encode(big, false, true)
		runtime.ReadMemStats(&after)
		if err != nil || len(out) != len(big)+2 || out[0] != '"' {
			t.Fatalf("%s: output is %d bytes (%v)", pool, len(out), err)
		}
		// Writing it takes one buffer about its size; copying it out would add another.
		if grown := after.TotalAlloc - before.TotalAlloc; grown >= uint64(3*len(big)/2) {
			t.Errorf("%s: a %d-byte output took %d bytes to write", pool, len(big), grown)
		}
	}
}

// A large string ends where the buffer it was written to has room past it, as bytes.Buffer's
// did, all the allocator rounded it up to, rather than just the string: an array of one closes in
// the buffer the string was written to, which is no larger for the closing bracket, so that one
// of 3 MiB stays within what the pool keeps, and one of 5 MiB takes a buffer about its size.
func TestALargeStringsArrayClosesInTheBufferItWasWrittenTo(t *testing.T) {
	for _, size := range []int{3 << 20, 5 << 20} {
		s := strings.Repeat("x", size)
		w := &Writer{e: &encoder{}}
		w.BeginArray()
		w.String(s)
		written := w.e.buf.Cap()
		w.EndArray()
		if w.e.err != nil || w.e.buf.Len() != size+4 || w.e.buf.Cap() != written || written > size+size/8 {
			t.Errorf("%d bytes: %d written in a buffer of %d, %d once closed (%v)", size, w.e.buf.Len(), written, w.e.buf.Cap(), w.e.err)
		}
	}
}

// A string the buffer has no room for is written in a buffer grown for it at once, to what
// bytes.Buffer grew to as each of its runs and escapes was written, which is all it allocates
// (but what the runtime may for itself as a collection starts, a little for each P): not a step
// at a time (1 MiB of NULs, 6 MiB escaped, doubles to 8 MiB), nor for the string a byte each and
// then again, doubled, for escapes before a long run written as it is (a header of newlines to
// 5 MiB of letters, which bytes.Buffer grows to once the run is written).
func TestALargeStringIsWrittenInABufferGrownOnceForIt(t *testing.T) {
	nuls := strings.Repeat("\x00", 1<<20)
	for _, c := range []struct {
		s    string
		most uint64 // the buffer bytes.Buffer ended in
	}{
		{nuls, 8 << 20},
		{nuls + strings.Repeat("A", 1<<20), 8 << 20},
		{"\n\n" + strings.Repeat("A", 5<<20-4), 5<<20 + 8<<10},
		{strings.Repeat("\n", 16<<10) + strings.Repeat("A", 5<<20), 5<<20 + 40<<10},
	} {
		want := 2 + 6*strings.Count(c.s, "\x00") + 2*strings.Count(c.s, "\n") + strings.Count(c.s, "A")
		e := &encoder{escapeSlash: true}
		var before, after runtime.MemStats
		runtime.ReadMemStats(&before)
		e.str(c.s)
		runtime.ReadMemStats(&after)
		if e.err != nil || e.buf.Len() != want {
			t.Fatalf("%.8q…: %d bytes written, want %d (%v)", c.s, e.buf.Len(), want, e.err)
		}
		if grown := after.TotalAlloc - before.TotalAlloc; grown > c.most+c.most/64 {
			t.Errorf("%.8q…: a %d-byte string took %d bytes to write, want %d", c.s, want, grown, c.most)
		}
	}
}
