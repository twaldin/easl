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
	"slices"
	"strconv"
	"sync"
	"unicode/utf8"
)

type encoder struct {
	pretty      bool
	escapeSlash bool
	// limit, when positive, is the most bytes the output may take (EncodeWithin).
	limit int
	buf   bytes.Buffer
	err   error
	// keys is where a map's keys are sorted: the tail past what the maps being written hold,
	// so no map allocates its own.
	keys []string
	// keysUsed is the most of keys that held a key since the encoder was released.
	keysUsed int
}

// Encode writes v (generic JSON values; typed ones go through encoding/json first) as Swift's
// JSONEncoder would with sortedKeys. Like JSONEncoder it fails on NaN and infinities (NonFinite)
// and then writes nothing.
func Encode(v any, pretty, escapeSlashes bool) ([]byte, error) {
	return EncodeWithin(v, pretty, escapeSlashes, 0)
}

// ErrTooLarge is EncodeWithin's failure once the output would pass its limit.
var ErrTooLarge = errors.New("swiftjson: the output passes its limit")

// EncodeWithin is Encode for output of at most limit bytes (none when limit ≤ 0): it stops at
// the first string that would pass it, before writing that string or escaping more of it than
// the room left, with ErrTooLarge.
func EncodeWithin(v any, pretty, escapeSlashes bool, limit int) ([]byte, error) {
	e := encoders.Get().(*encoder)
	defer e.release()
	e.pretty, e.escapeSlash, e.limit = pretty, escapeSlashes, limit
	e.value(v, 0)
	if e.err == nil && limit > 0 && e.buf.Len() > limit {
		e.err = ErrTooLarge
	}
	if e.err != nil {
		return nil, e.err
	}
	if e.buf.Cap() > maxKept {
		// release lets this encoder and its buffer go, so the output is the buffer.
		return e.buf.Bytes(), nil
	}
	// Room for the newline of the line the output goes out as, which callers append.
	out := make([]byte, e.buf.Len(), e.buf.Len()+1)
	copy(out, e.buf.Bytes())
	return out, nil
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

func (e *encoder) indent(depth int) {
	e.buf.WriteByte('\n')
	for range depth {
		e.buf.WriteString("  ")
	}
}

func (e *encoder) value(v any, depth int) {
	if e.err != nil {
		return
	}
	switch x := v.(type) {
	case nil:
		e.buf.WriteString("null")
	case bool:
		if x {
			e.buf.WriteString("true")
		} else {
			e.buf.WriteString("false")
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
	case []any:
		e.buf.WriteByte('[')
		if len(x) == 0 {
			if e.pretty {
				e.buf.WriteByte('\n')
				e.indent(depth)
			}
			e.buf.WriteByte(']')
			return
		}
		for i, item := range x {
			if i > 0 {
				e.buf.WriteByte(',')
			}
			if e.pretty {
				e.indent(depth + 1)
			}
			e.value(item, depth+1)
		}
		if e.pretty {
			e.indent(depth)
		}
		e.buf.WriteByte(']')
	case map[string]any:
		e.buf.WriteByte('{')
		if len(x) == 0 {
			if e.pretty {
				e.buf.WriteByte('\n')
				e.indent(depth)
			}
			e.buf.WriteByte('}')
			return
		}
		base := len(e.keys)
		for k := range x {
			e.keys = append(e.keys, k)
		}
		e.keysUsed = max(e.keysUsed, len(e.keys))
		keys := e.keys[base:]
		slices.Sort(keys)
		for i, k := range keys {
			if i > 0 {
				e.buf.WriteByte(',')
			}
			if e.pretty {
				e.indent(depth + 1)
			}
			e.str(k)
			if e.pretty {
				e.buf.WriteString(" : ")
			} else {
				e.buf.WriteByte(':')
			}
			e.value(x[k], depth+1)
		}
		e.keys = e.keys[:base]
		if e.pretty {
			e.indent(depth)
		}
		e.buf.WriteByte('}')
	default:
		// Typed values: round-trip through encoding/json into generic form.
		data, err := json.Marshal(x)
		if err != nil {
			// encoding/json names the unsupported float as "+Inf", "-Inf" or "NaN".
			var unsupported *json.UnsupportedValueError
			if errors.As(err, &unsupported) {
				if f, perr := strconv.ParseFloat(unsupported.Str, 64); perr == nil {
					err = NonFinite{f}
				}
			}
			e.fail(err)
			return
		}
		var generic any
		_ = json.Unmarshal(data, &generic)
		e.value(generic, depth)
	}
}

func (e *encoder) fail(err error) {
	if e.err == nil {
		e.err = err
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

// escapes is how a byte of ASCII that isn't plain is written, but a control character without
// a short escape: `\u00` and two hex digits.
var escapes = [utf8.RuneSelf]string{'"': `\"`, '\\': `\\`, '/': `\/`, '\n': `\n`, '\r': `\r`, '\t': `\t`, '\b': `\b`, '\f': `\f`}

func (e *encoder) str(s string) {
	const hex = "0123456789abcdef"
	// A string writes at least its bytes and two quotes; escaped, it may write more.
	if e.limit > 0 {
		room := e.limit - e.buf.Len() - 2
		if len(s) > room || EscapedLen(s, e.escapeSlash, room) > room {
			e.fail(ErrTooLarge)
			return
		}
	}
	table := &plain
	if e.escapeSlash {
		table = &plainButSlash
	}
	e.buf.WriteByte('"')
	// Bytes that are written as they are go out in runs.
	run := 0
	for i := 0; i < len(s); {
		c := s[i]
		if table[c] {
			i++
			continue
		}
		if c >= utf8.RuneSelf {
			if r, size := utf8.DecodeRuneInString(s[i:]); r != utf8.RuneError || size > 1 {
				i += size
				continue
			}
			e.buf.WriteString(s[run:i])
			e.buf.WriteRune(utf8.RuneError) // a byte that isn't UTF-8
		} else {
			e.buf.WriteString(s[run:i])
			if escape := escapes[c]; escape != "" {
				e.buf.WriteString(escape)
			} else {
				e.buf.WriteString(`\u00`)
				e.buf.WriteByte(hex[c>>4])
				e.buf.WriteByte(hex[c&0xf])
			}
		}
		i++
		run = i
	}
	e.buf.WriteString(s[run:])
	e.buf.WriteByte('"')
}

// EscapedLen is the size of s escaped as str writes it, quotes left out, counted no further
// than past limit: a result past limit only says s's is.
func EscapedLen(s string, escapeSlashes bool, limit int) int {
	n := 0
	for i := 0; i < len(s) && n <= limit; {
		c := s[i]
		if c >= utf8.RuneSelf {
			r, size := utf8.DecodeRuneInString(s[i:])
			n += utf8.RuneLen(r)
			i += size
			continue
		}
		switch {
		case c == '"' || c == '\\' || c == '\n' || c == '\r' || c == '\t' || c == '\b' || c == '\f' || c == '/' && escapeSlashes:
			n += 2
		case c < 0x20:
			n += 6
		default:
			n++
		}
		i++
	}
	return n
}

func (e *encoder) number(v float64) {
	var scratch [32]byte
	e.buf.Write(AppendNumber(scratch[:0], v))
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
