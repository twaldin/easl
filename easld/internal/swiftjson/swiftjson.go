// Package swiftjson writes JSON as Swift's JSONEncoder does, so what easld writes (board files,
// socket replies and events) reads the same as what the app writes: keys sorted, `/` escaped as
// `\/` (unless withoutEscapingSlashes), non-ASCII left as is, numbers as Swift formats a Double,
// and prettyPrinted output indented by two spaces with ` : ` between a key and its value (an
// empty container's lines are blank).
package swiftjson

import (
	"bytes"
	"encoding/json"
	"errors"
	"math"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"sync"
	"unicode/utf8"
	"unsafe"
)

type encoder struct {
	pretty      bool
	escapeSlash bool
	// limit, when positive, is the most bytes the output may take (EncodeWithin); otherwise
	// what an int holds is.
	limit int
	buf   buffer
	err   error
	// keys is where a map's keys are sorted: the tail past what the maps being written hold,
	// so no map allocates its own.
	keys []string
	// keysUsed is the most of keys that held a key since the encoder was released.
	keysUsed int
	// ancestors is the arrays and maps on the way down, past trackAfter, and the pointers, maps
	// and slices of typed values and Writables.
	ancestors above
	// writables is how many Writables are writing, one inside another.
	writables int
}

// buffer is the output so far: appended to as a plain slice, which the compiler inlines where a
// bytes.Buffer's methods are calls, and the escaped strings that dominate a board file's bytes
// go out a run at a time. It grows as bytes.Buffer did: to twice what it holds, or what is
// written if that is more, and to all the allocator rounds that up to, where append's gentler
// growth would have an encoding that starts from nothing allocate several times what it writes,
// and a buffer of just what was asked for would double for the next byte. It stops growing where
// bytes.Buffer did, with bytes.ErrTooLarge, having written what bytes.Buffer had.
type buffer []byte

// minBuffer is what an empty buffer first holds, as bytes.Buffer's was: a short encoding takes one.
const minBuffer = 64

func (b *buffer) Len() int       { return len(*b) }
func (b *buffer) Cap() int       { return cap(*b) }
func (b *buffer) Bytes() []byte  { return *b }
func (b *buffer) String() string { return string(*b) }
func (b *buffer) Reset()         { *b = (*b)[:0] }

// grow makes room for n more bytes.
func (b *buffer) grow(n int) {
	if cap(*b)-len(*b) < n {
		b.expand(n)
	}
}

// expand grows b for n more bytes as bytes.Buffer grew, and fails where it did, with
// bytes.ErrTooLarge: where it is tooLarge, or the allocator can't make what it grows to.
//
//go:noinline
func (b *buffer) expand(n int) {
	if tooLarge(cap(*b), n) || !b.realloc(grown(cap(*b), len(*b)+n)) {
		panic(bytes.ErrTooLarge)
	}
}

// tooLarge is where bytes.Buffer stopped growing a buffer of c bytes that n more don't fit, with
// ErrTooLarge: where twice c and n pass what an int holds.
func tooLarge(c, n int) bool { return c > math.MaxInt-c-n }

// grown is what a buffer of c bytes that must hold l grows to, short of tooLarge (which keeps it
// within what an int holds): twice c, or l if that is more, rounded as far as rounded knows, which
// realloc then allocates (or within the size classes a little more).
func grown(c, l int) int { return rounded(max(2*c, l, minBuffer)) }

// largestSizeClass and allocPage are the runtime's: what is allocated past the largest of its
// size classes takes whole pages, and a power of two up to it is a size class.
const (
	largestSizeClass = 32 << 10
	allocPage        = 8 << 10
)

// rounded is c rounded up as the allocator rounds it, where that is known without allocating: a
// power of two is a size class, or whole pages, as it is, and past the size classes c takes whole
// pages. Any other size's class only the allocator knows: it is c here.
func rounded(c int) int {
	if c&(c-1) != 0 && c > largestSizeClass && c <= math.MaxInt-allocPage {
		return (c + allocPage - 1) &^ (allocPage - 1)
	}
	return c
}

// realloc moves what b holds to a buffer of at least c bytes, and of as many more as the
// allocator rounds c up to, which are written before it grows again, as bytes.Buffer's were. A
// size rounded knows the rounding of (a power of two, or one past the size classes) make
// allocates once, even under the race detector, and clears pages a part at a time, where append
// would clear them all at once, out of reach of the garbage collector's preemption. Any other
// size's class append exposes. It is false, and b as it was, where the allocator can't make a
// buffer that large, where bytes.Buffer failed with ErrTooLarge.
func (b *buffer) realloc(c int) (ok bool) {
	defer func() { ok = recover() == nil }()
	var bigger buffer
	if r := rounded(c); r&(r-1) == 0 || r > largestSizeClass {
		bigger = make(buffer, len(*b), r)
	} else {
		bigger = append(buffer(nil), make(buffer, c)...)[:len(*b)]
	}
	copy(bigger, *b)
	*b = bigger
	return true
}

func (b *buffer) WriteByte(c byte) error {
	b.grow(1)
	*b = append(*b, c)
	return nil
}

func (b *buffer) WriteString(s string) {
	b.grow(len(s))
	*b = append(*b, s...)
}

func (b *buffer) Write(p []byte) {
	b.grow(len(p))
	*b = append(*b, p...)
}

// Encode writes v (generic JSON values; a typed value that holds no Writable is written as
// encoding/json writes it and reads it back, one that does is refused) as Swift's
// JSONEncoder would with sortedKeys. Like JSONEncoder it fails on NaN and infinities (NonFinite)
// and then writes nothing.
func Encode(v any, pretty, escapeSlashes bool) ([]byte, error) {
	return EncodeWithin(v, pretty, escapeSlashes, 0)
}

// Raw is JSON that Encode writes as it is, where it is a generic value (v, or a value of a list
// or a map): what easld keeps to the byte as it read it, such as the earlier runs of a migration
// ledger. It must be one JSON value; it is neither checked nor indented.
type Raw []byte

// ErrTooLarge is EncodeWithin's failure once the output would pass its limit, and any
// encoding's once it would pass what an int holds, or tape's once the base64 of a []byte would.
var ErrTooLarge = errors.New("swiftjson: the output passes its limit")

// EncodeWithin is Encode for output of at most limit bytes (what an int holds when limit ≤ 0):
// it stops at the first string that would pass it, before writing that string or escaping more
// of it than the room left, with ErrTooLarge.
func EncodeWithin(v any, pretty, escapeSlashes bool, limit int) ([]byte, error) {
	e := encoders.Get().(*encoder)
	defer e.release()
	e.pretty, e.escapeSlash, e.limit = pretty, escapeSlashes, limit
	e.value(v, 0)
	if e.err != nil {
		return nil, e.err
	}
	return e.out(), nil
}

// out is the output written, which outlives the encoder.
func (e *encoder) out() []byte {
	if e.buf.Cap() > maxKept {
		// release lets this encoder and its buffer go, so the output is the buffer.
		return e.buf.Bytes()
	}
	// Room for the newline of the line the output goes out as, which callers append.
	out := make([]byte, e.buf.Len(), e.buf.Len()+1)
	copy(out, e.buf.Bytes())
	return out
}

// encoders hands encoders, and the buffer each has grown, from one encoding to the next: a
// reply is written in one buffer and copied out once, rather than grown by doubling each time.
var encoders = sync.Pool{New: func() any { return new(encoder) }}

// maxKept is the most an encoder's buffer may have grown to for the pool to keep it, and
// maxKeptKeys the most room for keys: one wide map must not slow every encoding after it.
const (
	maxKept     = 4 << 20
	maxKeptKeys = 1024
)

func (e *encoder) release() {
	if e.buf.Cap() > maxKept {
		return
	}
	e.buf.Reset()
	if cap(e.keys) > maxKeptKeys {
		e.keys = nil
	} else {
		clear(e.keys[:e.keysUsed])
		e.keys = e.keys[:0]
	}
	e.keysUsed = 0
	e.err = nil
	clear(e.ancestors)
	e.writables = 0
	encoders.Put(e)
}

// NonFinite is JSONEncoder's EncodingError.invalidValue for a NaN or infinite Double. Error() is
// its localizedDescription (Cocoa's coderInvalidValue), which board.export reports.
type NonFinite struct{ Value float64 }

func (NonFinite) Error() string {
	return "The data couldn’t be written because it isn’t in the correct format."
}

// Debug is the encoder's debugDescription of the value.
func (n NonFinite) Debug() string {
	what := "Double.nan"
	switch {
	case math.IsInf(n.Value, 1):
		what = "Double.infinity"
	case math.IsInf(n.Value, -1):
		what = "-Double.infinity"
	}
	return "Unable to encode " + what + " directly in JSON."
}

// indent starts a line at depth: a newline, and two spaces a level, written in runs.
func (e *encoder) indent(depth int) {
	const spaces = "                                                                "
	e.buf.WriteByte('\n')
	for n := 2 * depth; n > 0; n -= len(spaces) {
		e.buf.WriteString(spaces[:min(n, len(spaces))])
	}
}

func (e *encoder) value(v any, depth int) {
	if e.err != nil {
		return
	}
	switch x := v.(type) {
	case nil:
		e.lit("null")
	case bool:
		if x {
			e.lit("true")
		} else {
			e.lit("false")
		}
	case float64:
		if math.IsNaN(x) || math.IsInf(x, 0) {
			e.fail(NonFinite{x})
			return
		}
		e.number(x)
	case int:
		e.number(float64(x)) // Swift holds every JSON number as a Double
	case string:
		e.str(x)
	case Raw:
		if e.room(len(x)) {
			e.buf.Write(x)
		}
	case *Tape:
		if x == nil {
			e.lit("null")
		} else {
			x.WriteJSON(&Writer{e: e, base: depth, depth: depth})
		}
	case Writable:
		switch {
		case !writesItself(x):
			(&Writer{e: e, base: depth, depth: depth}).typed(reflect.ValueOf(x), false, 0)
		case nilPointer(x):
			e.lit("null")
		default:
			ask(x, &Writer{e: e, base: depth, depth: depth})
		}
	case []any:
		e.array(x, depth)
	case map[string]any:
		e.object(x, depth)
	default:
		(&Writer{e: e, base: depth, depth: depth}).typed(reflect.ValueOf(x), false, 0)
	}
}

// pad is the bytes that start a pretty element's line: a newline and the indent, which is none
// below depth 0 (where a Writer that closes more than it opens goes). Each depth has written its
// indent before it is reached, so a depth is at most about the square root of what is written,
// and twice it far within what an int holds.
func (e *encoder) pad(depth int) int {
	if e.pretty {
		return 1 + 2*max(depth, 0)
	}
	return 0
}

// empty writes an empty container, whose lines are blank when pretty.
func (e *encoder) empty(open, closing byte, depth int) {
	n := 2
	if e.pretty {
		n += 1 + e.pad(depth)
	}
	if !e.room(n) {
		return
	}
	e.buf.WriteByte(open)
	if e.pretty {
		e.buf.WriteByte('\n')
		e.indent(depth)
	}
	e.buf.WriteByte(closing)
}

// array writes an array. Each byte that isn't a value's is checked against the limit before it
// is written, and before the value that follows it is looked at; nothing is written once the
// encoding has failed.
func (e *encoder) array(x []any, depth int) {
	if !e.room(1) {
		return
	}
	if len(x) == 0 {
		e.empty('[', ']', depth)
		return
	}
	var key visit
	tracked := depth >= trackAfter
	if tracked {
		key = sliceKey(x)
		if !e.ancestors.enter(key) {
			e.fail(ErrTooDeep)
			return
		}
	}
	e.buf.WriteByte('[')
	for i, item := range x {
		// The comma, the line, and the least a value takes.
		n := 1 + e.pad(depth+1)
		if i > 0 {
			n++
		}
		if !e.room(n) {
			return
		}
		if i > 0 {
			e.buf.WriteByte(',')
		}
		if e.pretty {
			e.indent(depth + 1)
		}
		e.value(item, depth+1)
	}
	if e.err != nil || !e.room(1+e.pad(depth)) {
		return
	}
	if e.pretty {
		e.indent(depth)
	}
	e.buf.WriteByte(']')
	if tracked {
		e.ancestors.leave(key)
	}
}

// object writes an object, its keys sorted, its bytes checked as array's are.
func (e *encoder) object(x map[string]any, depth int) {
	if !e.room(1) {
		return
	}
	if len(x) == 0 {
		e.empty('{', '}', depth)
		return
	}
	colon := 1
	if e.pretty {
		colon = 3
	}
	// The bracket and the least a first entry takes: an empty key, its colon and a value. This
	// is known before the keys are collected and sorted.
	if !e.room(1 + e.pad(depth+1) + 2 + colon + 1) {
		return
	}
	var key visit
	tracked := depth >= trackAfter
	if tracked {
		key = mapKey(x)
		if !e.ancestors.enter(key) {
			e.fail(ErrTooDeep)
			return
		}
	}
	e.buf.WriteByte('{')
	base := len(e.keys)
	for k := range x {
		e.keys = append(e.keys, k)
	}
	e.keysUsed = max(e.keysUsed, len(e.keys))
	keys := e.keys[base:]
	slices.Sort(keys)
	for i, k := range keys {
		// The comma and the line, the key, its colon and the least a value takes.
		extra := e.pad(depth+1) + colon + 1
		if i > 0 {
			extra++
		}
		if !e.fits(k, extra) {
			break
		}
		if i > 0 {
			e.buf.WriteByte(',')
		}
		if e.pretty {
			e.indent(depth + 1)
		}
		e.write(k)
		if e.pretty {
			e.buf.WriteString(" : ")
		} else {
			e.buf.WriteByte(':')
		}
		e.value(x[k], depth+1)
	}
	e.keys = e.keys[:base]
	if e.err != nil || !e.room(1+e.pad(depth)) {
		return
	}
	if e.pretty {
		e.indent(depth)
	}
	e.buf.WriteByte('}')
	if tracked {
		e.ancestors.leave(key)
	}
}

// nilPointer is whether v is a nil pointer held by an interface, which a Writable that is one
// can't be asked to write.
func nilPointer(v any) bool {
	r := reflect.ValueOf(v)
	return r.Kind() == reflect.Pointer && r.IsNil()
}

// convertError is encoding/json's failure as ours: the NaN or infinity it names is a NonFinite,
// a value that holds itself, or is nested past what it reads back, is ErrTooDeep.
func convertError(err error) error {
	var unsupported *json.UnsupportedValueError
	if errors.As(err, &unsupported) {
		// encoding/json names the unsupported float as "+Inf", "-Inf" or "NaN".
		if f, perr := strconv.ParseFloat(unsupported.Str, 64); perr == nil {
			return NonFinite{f}
		}
		if strings.HasPrefix(unsupported.Str, "encountered a cycle") {
			return ErrTooDeep
		}
	}
	var syntax *json.SyntaxError
	if errors.As(err, &syntax) && strings.HasSuffix(syntax.Error(), "exceeded max depth") {
		return ErrTooDeep
	}
	return err
}

func (e *encoder) fail(err error) {
	if e.err == nil {
		e.err = err
	}
}

// full is whether the encoding can take no more: it has failed, or has written all its limit
// allows, and whatever is written next, if only a comma, passes it, which fails it.
func (e *encoder) full() bool {
	if e.err == nil && e.left() <= 0 {
		e.err = ErrTooLarge
	}
	return e.err != nil
}

// room is whether n more bytes can be written: the encoding hasn't failed and they stay within
// the limit. It fails the encoding, with ErrTooLarge, if they would pass it, so that the bytes
// are checked before they are written and before the work of the value they begin.
func (e *encoder) room(n int) bool {
	if e.err != nil {
		return false
	}
	if n > e.left() {
		e.err = ErrTooLarge
		return false
	}
	return true
}

// left is what is left of the limit, or of what an int holds when there is none. Every byte is
// found within it (room, fits) before it is written, so it is never below 0, and, counted down
// from the limit rather than what is written counted up to it, never past what an int holds.
func (e *encoder) left() int {
	if e.limit > 0 {
		return e.limit - e.buf.Len()
	}
	return math.MaxInt - e.buf.Len()
}

// lit writes a literal.
func (e *encoder) lit(s string) {
	if e.room(len(s)) {
		e.buf.WriteString(s)
	}
}

// plain marks the bytes a string writes as they are: printable ASCII but `"` and `\`, and `/`
// unless slashes are escaped. A byte from 0x80 on is UTF-8, which str looks at whole.
var plain, plainButSlash = func() (a, b [256]bool) {
	for c := 0x20; c < utf8.RuneSelf; c++ {
		a[c] = c != '"' && c != '\\'
		b[c] = a[c] && c != '/'
	}
	return
}()

// escapes is how a byte of ASCII that isn't plain is written: a control character without a
// short escape as `\u00` and two hex digits.
var escapes = func() (e [utf8.RuneSelf]string) {
	const hex = "0123456789abcdef"
	for c := range 0x20 {
		e[c] = `\u00` + string(hex[c>>4]) + string(hex[c&0xf])
	}
	e['"'], e['\\'], e['/'], e['\n'], e['\r'], e['\t'], e['\b'], e['\f'] = `\"`, `\\`, `\/`, `\n`, `\r`, `\t`, `\b`, `\f`
	return
}()

// fits is whether s can be written within the limit after extra more bytes (a separator, the
// colon a key is followed by): it fails the encoding, before anything is written or s escaped
// further than the room left, if not. Nothing fits an encoding that has failed.
func (e *encoder) fits(s string, extra int) bool {
	if e.err != nil {
		return false
	}
	// A string writes at least its bytes and two quotes; escaped, it may write more, but no more
	// than 6 bytes for each of its own, so one short enough fits without being looked at.
	room := e.left() - extra - 2
	if len(s) > room || len(s) > room/6 && EscapedLen(s, e.escapeSlash, room) > room {
		e.fail(ErrTooLarge)
		return false
	}
	return true
}

func (e *encoder) str(s string) {
	if e.fits(s, 0) {
		e.write(s)
	}
}

// write writes s, which fits.
func (e *encoder) write(s string) {
	table := &plain
	if e.escapeSlash {
		table = &plainButSlash
	}
	// Bytes that are written as they are go out in runs, looked at in a loop of their own. A
	// buffer that hasn't room for s a byte each and its quotes, or that s's escapes outgrow (at the
	// first escape that what is left of it may not hold with the rest of s), has what is left of s
	// written by finish.
	buf := e.buf
	if cap(buf)-len(buf) < len(s)+2 {
		e.finish(buf, true, s, 0, 0, table)
		return
	}
	buf = append(buf, '"')
	run := 0
	for i := 0; ; {
		for i < len(s) && table[s[i]] {
			i++
		}
		if i == len(s) {
			break
		}
		c := s[i]
		escape := string(utf8.RuneError) // a byte that isn't UTF-8
		if c < utf8.RuneSelf {
			escape = escapes[c]
		} else if r, size := utf8.DecodeRuneInString(s[i:]); r != utf8.RuneError || size > 1 {
			i += size
			continue
		}
		// The run, the escape, and a byte at least for each byte after it and the closing quote.
		if cap(buf)-len(buf) < len(s)-run+len(escape) {
			e.finish(buf, false, s, run, i, table)
			return
		}
		buf = append(buf, s[run:i]...)
		buf = append(buf, escape...)
		i++
		run = i
	}
	buf = append(buf, s[run:]...)
	e.buf = append(buf, '"')
}

// finish writes what is left of a string, s, to the buffer, buf, which hasn't room for it: its
// opening quote if open, the run of bytes written as they are from run to i, s from i escaped, and
// its closing quote. The buffer grows at once (reserve) to what it would have grown to as each of
// those, and each run and escape of s from i, was written: not for s a byte each and then again,
// doubled, for its escapes. The longest run counted for that, s[a:b], is copied without being
// looked at again: a long run after an escape is looked at once. Where bytes.Buffer would have
// stopped growing (with ErrTooLarge) before all of that was written, it is written as bytes.Buffer
// wrote it (writeEach), so that it fails where bytes.Buffer did, having written what it had.
//
//go:noinline
func (e *encoder) finish(buf buffer, open bool, s string, run, i int, table *[256]bool) {
	buf, a, b, ok := reserve(buf, open, i-run, s[i:], table)
	if !ok {
		e.buf = buf
		e.buf.writeEach(open, s, run, i, table)
		return
	}
	if open {
		buf = append(buf, '"')
	}
	buf = append(buf, s[run:i]...)
	buf = appendEscaped(buf, s[i:i+a], table)
	buf = append(buf, s[i+a:i+b]...)
	buf = appendEscaped(buf, s[i+b:], table)
	e.buf = append(buf, '"')
}

// reserve grows buf, which a string is being written to, for what is left of it: its opening
// quote if open, a run of pending bytes, s escaped, and its closing quote. It counts what each of
// those, and each of s's runs and escapes, would have grown the buffer to as it was written
// (expand), and grows it to that at once, but through the sizes only the allocator knows
// (outgrow), so that what it holds then, and the room past it, are as they would have been. It
// returns the longest run in s of bytes written as they are, s[a:b]. It is not ok, having grown
// buf no further than bytes.Buffer had by then, where bytes.Buffer would have stopped growing
// before all of it was written: where one of those writes is tooLarge for what the buffer would
// have held, found before any more of s is looked at (bytes.Buffer failed there, having read no
// further), or the allocator can't make what it grows to. An escape bytes.Buffer was given in
// parts (`\u00`, then each hex digit) is counted whole, which is tooLarge wherever a part is;
// where only the whole is, what is left is written as bytes.Buffer wrote it all the same.
func reserve(buf buffer, open bool, pending int, s string, table *[256]bool) (_ buffer, a, b int, ok bool) {
	l, c := len(buf), cap(buf)
	if open {
		if l++; l > c {
			c = buf.outgrow(c, l, 1)
		}
	}
	if l += pending; l > c {
		c = buf.outgrow(c, l, pending)
	}
	if c == math.MaxInt {
		return buf, 0, 0, false
	}
	// What write writes of s, as its loop finds it, with the bytes of a run looked at in a loop of
	// their own, which what grows the buffer (a call) is kept out of: table is checked for nil once
	// before it, and i, never negative, compared unsigned, so that it checks each byte for nothing
	// else.
	run, i := 0, 0
	_ = table[0]
	for {
		for uint(i) < uint(len(s)) && table[s[i]] {
			i++
		}
		if i == len(s) {
			break
		}
		// A byte that isn't UTF-8, which bytes.Buffer.WriteRune made room for as for any rune.
		escape, room := string(utf8.RuneError), utf8.UTFMax
		if ch := s[i]; ch < utf8.RuneSelf {
			escape, room = escapes[ch], len(escapes[ch])
		} else if r, size := utf8.DecodeRuneInString(s[i:]); r != utf8.RuneError || size > 1 {
			i += size
			continue
		}
		if i-run > b-a {
			a, b = run, i
		}
		// The run, then the room for the escape: neither grows the buffer where both fit.
		if l += i - run; l+room > c {
			if l > c {
				if c = buf.outgrow(c, l, i-run); c == math.MaxInt {
					return buf, 0, 0, false
				}
			}
			if l+room > c {
				if c = buf.outgrow(c, l+room, room); c == math.MaxInt {
					return buf, 0, 0, false
				}
			}
		}
		l += len(escape)
		i++
		run = i
	}
	if len(s)-run > b-a {
		a, b = run, len(s)
	}
	if l += len(s) - run; l > c {
		c = buf.outgrow(c, l, len(s)-run)
	}
	if l++; l > c {
		c = buf.outgrow(c, l, 1)
	}
	if c == math.MaxInt || c > cap(buf) && !buf.realloc(c) {
		return buf, 0, 0, false
	}
	return buf, a, b, true
}

// outgrow is what a buffer of c bytes, as far as reserve has counted its growth, grows to for n
// more bytes that it must then hold l of (grown), or math.MaxInt (past which reserve counts, and
// looks at, nothing more) where bytes.Buffer stopped growing, as it is tooLarge. One of the size
// classes but a power of two only the allocator knows the size of, which it always makes: b is
// grown to it then, as it would have been.
func (b *buffer) outgrow(c, l, n int) int {
	if tooLarge(c, n) {
		return math.MaxInt
	}
	if c = grown(c, l); c > largestSizeClass || c&(c-1) == 0 {
		return c
	}
	b.realloc(c)
	return cap(*b)
}

// writeEach writes what finish does as bytes.Buffer wrote it, a call at a time, each growing the
// buffer as bytes.Buffer did, or failing where it did: the opening quote if open, the run from run
// to i, then each run of s from i and its escape (a short one whole, `\u00` and each of its hex
// digits apart, a byte that isn't UTF-8 with WriteRune's room for any rune), and the closing
// quote.
func (b *buffer) writeEach(open bool, s string, run, i int, table *[256]bool) {
	if open {
		b.WriteByte('"')
	}
	for i < len(s) {
		c := s[i]
		if table[c] {
			i++
			continue
		}
		escape := string(utf8.RuneError) // a byte that isn't UTF-8
		if c < utf8.RuneSelf {
			escape = escapes[c]
		} else if r, size := utf8.DecodeRuneInString(s[i:]); r != utf8.RuneError || size > 1 {
			i += size
			continue
		}
		b.WriteString(s[run:i])
		switch {
		case c >= utf8.RuneSelf:
			b.grow(utf8.UTFMax)
			*b = append(*b, escape...)
		case len(escape) == 2:
			b.WriteString(escape)
		default:
			b.WriteString(escape[:4])
			b.WriteByte(escape[4])
			b.WriteByte(escape[5])
		}
		i++
		run = i
	}
	b.WriteString(s[run:])
	b.WriteByte('"')
}

// appendEscaped appends s, escaped as write escapes it, to buf, which has room for it: its runs
// looked at as reserve looks at them, and an escape that follows another (a string of NULs)
// appended without an empty run before it.
func appendEscaped(buf buffer, s string, table *[256]bool) buffer {
	run := 0
	_ = table[0]
	for i := 0; ; {
		for uint(i) < uint(len(s)) && table[s[i]] {
			i++
		}
		if i == len(s) {
			break
		}
		c := s[i]
		escape := string(utf8.RuneError) // a byte that isn't UTF-8
		if c < utf8.RuneSelf {
			escape = escapes[c]
		} else if r, size := utf8.DecodeRuneInString(s[i:]); r != utf8.RuneError || size > 1 {
			i += size
			continue
		}
		if run < i {
			buf = append(buf, s[run:i]...)
		}
		buf = append(buf, escape...)
		i++
		run = i
	}
	return append(buf, s[run:]...)
}

// EscapedLen is the size of s escaped as str writes it, quotes left out, counted no further
// than past limit: a result past limit only says s's is. A size past what an int holds is
// math.MaxInt, rather than counted round past it.
func EscapedLen(s string, escapeSlashes bool, limit int) int {
	n := 0
	for i := 0; i < len(s) && n <= limit; {
		c := s[i]
		size, cost := 1, 1
		switch {
		case c >= utf8.RuneSelf:
			var r rune
			r, size = utf8.DecodeRuneInString(s[i:])
			cost = utf8.RuneLen(r)
		case c == '"' || c == '\\' || c == '\n' || c == '\r' || c == '\t' || c == '\b' || c == '\f' || c == '/' && escapeSlashes:
			cost = 2
		case c < 0x20:
			cost = 6
		}
		if cost > math.MaxInt-n {
			return math.MaxInt
		}
		n += cost
		i += size
	}
	return n
}

func (e *encoder) number(v float64) {
	var scratch [32]byte
	if n := AppendNumber(scratch[:0], v); e.room(len(n)) {
		e.buf.Write(n)
	}
}

// above is what is on the way down a value, so that one that holds itself is met again
// (ErrTooDeep): the arrays and maps once they are nested past trackAfter, the pointers, maps and
// slices of a typed value once it is that many values deep, and the Writables once that many
// write one inside another. Only what is nested deeply is held: the nesting of what is written is
// not limited, but a cycle is deeper than any limit.
type above map[visit]struct{}

// trackAfter is the nesting from which what is on the way down is tracked in above.
const trackAfter = 256

// enter notes k as on the way down; it is false when k already was (a cycle).
func (a *above) enter(k visit) bool {
	if _, again := (*a)[k]; again {
		return false
	}
	if *a == nil {
		*a = above{}
	}
	(*a)[k] = struct{}{}
	return true
}

func (a above) leave(k visit) { delete(a, k) }

func sliceKey(x []any) visit {
	return visit{p: unsafe.Pointer(unsafe.SliceData(x)), n: len(x), c: cap(x)}
}

func mapKey(x map[string]any) visit {
	return visit{p: reflect.ValueOf(x).UnsafePointer(), n: -1}
}

// Number is how JSONEncoder writes a Double: Double.description without a trailing `.0`, so
// decimal (`3`, `0.5`, `1234567.5`, `9007199254740992`) from 1e-4 up to 2^53 in magnitude and
// exponential outside that (`9.1e+15`, `1e+16`, `1e-05`), always the shortest digits that read
// back as the same Double.
func Number(v float64) string {
	var scratch [32]byte
	return string(AppendNumber(scratch[:0], v))
}

// AppendNumber appends Number(v) to dst.
func AppendNumber(dst []byte, v float64) []byte {
	if v == 0 {
		if math.Signbit(v) {
			return append(dst, "-0"...)
		}
		return append(dst, '0')
	}
	abs := math.Abs(v)
	if abs > 1<<53 || abs < 1e-4 {
		return strconv.AppendFloat(dst, v, 'e', -1, 64) // two exponent digits at least, as Swift
	}
	if v == math.Trunc(v) {
		return strconv.AppendInt(dst, int64(v), 10)
	}
	return strconv.AppendFloat(dst, v, 'f', -1, 64)
}

// Description is Double.description, which Swift interpolates into messages: Number with `.0`
// on an integral decimal (`3.0`, `9007199254740992.0`), and `nan`, `inf`, `-inf`.
func Description(v float64) string {
	switch {
	case math.IsNaN(v):
		return "nan"
	case math.IsInf(v, 1):
		return "inf"
	case math.IsInf(v, -1):
		return "-inf"
	}
	var scratch [32]byte
	s := AppendNumber(scratch[:0], v)
	if bytes.IndexAny(s, ".e") < 0 {
		s = append(s, ".0"...)
	}
	return string(s)
}
