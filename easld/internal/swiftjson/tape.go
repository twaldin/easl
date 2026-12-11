package swiftjson

import (
	"errors"
	"math"
	"reflect"
	"slices"
)

type tokenKind uint8

const (
	tokBeginObject tokenKind = iota
	tokEndObject
	tokBeginArray
	tokEndArray
	tokKey
	tokString
	tokNumber
	tokNull
	tokTrue
	tokFalse
)

// Tape is a value written to its Writer, held as it was given rather than as JSON: what it
// holds of the caller's values is copied (strings are immutable, so those are not), after which
// the caller's values may change, or go on being read by others, without the tape knowing. It
// is a Writable: it writes the value in the layout of whatever encoding carries it, as often as
// it is carried. A value is recorded under a lock the encoding doesn't hold, and written
// once that is let go: the recording is cheap where the writing is not (the escaping of long
// strings), and is where a NaN or infinity is found (Err).
//
// The tokens are three lists: what each is, and the strings and numbers of the ones that hold
// one, in order; a token is a byte, with the 16 of a string or the 8 of a number.
type Tape struct {
	kinds []tokenKind
	strs  []string
	nums  []float64
	// keys is where a map's keys are sorted: the tail past what the maps being recorded hold.
	keys []string
	// ancestors is the arrays and maps being recorded, past trackAfter, and the pointers, maps
	// and slices of typed values and Writables.
	ancestors above
	// writables is how many Writables are writing to it, one inside another.
	writables int
	err       error
}

// ErrSelfRecording is the failure of a tape written into itself.
var ErrSelfRecording = errors.New("swiftjson: a tape can't be written into itself")

// NewTape is an empty tape with room for tokens (a bracket, key, string, number or literal
// each), of which strings are keys and strings, and numbers numbers.
func NewTape(tokens, strings, numbers int) *Tape {
	return &Tape{kinds: make([]tokenKind, 0, tokens), strs: make([]string, 0, strings), nums: make([]float64, 0, numbers)}
}

// Writer writes to the tape what the caller gives it, in the order the caller gives it.
func (t *Tape) Writer() *Writer { return &Writer{tape: t} }

// Err is the first failure of the tape: a NaN or infinity (NonFinite) written to it, a typed
// value that holds a Writable (ErrUnsupportedWritableContainer) or fails encoding/json, a value
// that holds itself (ErrTooDeep), or a Writable that fails.
func (t *Tape) Err() error { return t.err }

func (t *Tape) add(k tokenKind) {
	if t.err == nil {
		t.kinds = append(t.kinds, k)
	}
}

func (t *Tape) str(k tokenKind, s string) {
	if t.err != nil {
		return
	}
	t.kinds = append(t.kinds, k)
	t.strs = append(t.strs, s)
}

func (t *Tape) fail(err error) {
	if t.err == nil {
		t.err = err
		t.ancestors = nil
	}
}

func (t *Tape) number(v float64) {
	if t.err != nil {
		return
	}
	if math.IsNaN(v) || math.IsInf(v, 0) {
		t.fail(NonFinite{v})
		return
	}
	t.kinds = append(t.kinds, tokNumber)
	t.nums = append(t.nums, v)
}

// value records a generic JSON value as Encode would write it: a map's keys sorted. Nothing
// is recorded, nor any Writable asked to write, once the tape has failed.
func (t *Tape) value(v any, depth int) {
	if t.err != nil {
		return
	}
	switch x := v.(type) {
	case nil:
		t.add(tokNull)
	case bool:
		if x {
			t.add(tokTrue)
		} else {
			t.add(tokFalse)
		}
	case float64:
		t.number(x)
	case int:
		t.number(float64(x))
	case string:
		t.str(tokString, x)
	case []any:
		t.array(x, depth)
	case map[string]any:
		t.object(x, depth)
	case *Tape:
		if x == nil {
			t.add(tokNull)
		} else {
			x.WriteJSON(&Writer{tape: t, base: depth, depth: depth})
		}
	case Writable:
		// Written into this tape as it would be into the encoding: a nested tape's failure is this
		// one's.
		switch {
		case !writesItself(x):
			(&Writer{tape: t, base: depth, depth: depth}).typed(reflect.ValueOf(x), false, 0)
		case nilPointer(x):
			t.add(tokNull)
		default:
			ask(x, &Writer{tape: t, base: depth, depth: depth})
		}
	default:
		(&Writer{tape: t, base: depth, depth: depth}).typed(reflect.ValueOf(x), false, 0)
	}
}

// array records an array, as long as it isn't one that holds itself (ErrTooDeep).
func (t *Tape) array(x []any, depth int) {
	var key visit
	tracked := depth >= trackAfter && len(x) > 0
	if tracked {
		key = sliceKey(x)
		if !t.ancestors.enter(key) {
			t.fail(ErrTooDeep)
			return
		}
	}
	t.add(tokBeginArray)
	for _, item := range x {
		if t.err != nil {
			return
		}
		t.value(item, depth+1)
	}
	t.add(tokEndArray)
	if tracked {
		t.ancestors.leave(key)
	}
}

// object records an object, its keys sorted, as long as it isn't one that holds itself.
func (t *Tape) object(x map[string]any, depth int) {
	var key visit
	tracked := depth >= trackAfter && len(x) > 0
	if tracked {
		key = mapKey(x)
		if !t.ancestors.enter(key) {
			t.fail(ErrTooDeep)
			return
		}
	}
	t.add(tokBeginObject)
	base := len(t.keys)
	for k := range x {
		t.keys = append(t.keys, k)
	}
	keys := t.keys[base:]
	slices.Sort(keys)
	for _, k := range keys {
		if t.err != nil {
			break
		}
		t.str(tokKey, k)
		t.value(x[k], depth+1)
	}
	// The keys of the maps inside are sorted past these, and let go before these are.
	t.keys = t.keys[:base]
	t.add(tokEndObject)
	if tracked {
		t.ancestors.leave(key)
	}
}

// WriteJSON writes the recorded value to w; a nil tape writes null, and one that failed (Err)
// writes nothing, and fails the encoding or tape that carries it. A tape can't be written into
// itself, which fails it. Once w has failed (a limit passed, a tape failed) nothing more is
// written.
func (t *Tape) WriteJSON(w *Writer) {
	if t == nil {
		w.Any(nil)
		return
	}
	// The next item, and the least a value takes, are within the limit before what the tape holds
	// is looked at, as they are for w.Any.
	if !w.next(1) {
		return
	}
	if t.err != nil {
		w.fail(t.err)
		return
	}
	if w.tape == t {
		t.fail(ErrSelfRecording)
		return
	}
	var si, ni int
	for _, kind := range t.kinds {
		if w.failed() {
			return
		}
		switch kind {
		case tokBeginObject:
			w.BeginObject()
		case tokEndObject:
			w.EndObject()
		case tokBeginArray:
			w.BeginArray()
		case tokEndArray:
			w.EndArray()
		case tokKey:
			w.Key(t.strs[si])
			si++
		case tokString:
			w.String(t.strs[si])
			si++
		case tokNumber:
			w.Number(t.nums[ni])
			ni++
		case tokNull:
			w.Any(nil)
		case tokTrue:
			w.Any(true)
		case tokFalse:
			w.Any(false)
		}
	}
}
