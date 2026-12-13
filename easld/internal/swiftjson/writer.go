package swiftjson

import (
	"math"
	"reflect"
	"unsafe"
)

// Writable is a value that writes itself, as the encoding that carries it asks, in whatever
// layout that encoding has: a big value built from what the caller holds a lock over reads those
// once the lock is let go, rather than being copied into the generic form first. WriteJSON
// writes exactly one value, and is its type's own: a struct whose WriteJSON is promoted from a
// field embedded in it is written as a struct. A Writable is carried by the generic form ([]any
// and map[string]any, at any depth), a Writer or a Tape; held by a typed struct, slice, array,
// map or pointer, or embedded in a struct but behind a nil pointer, it is refused
// (ErrUnsupportedWritableContainer).
type Writable interface{ WriteJSON(w *Writer) }

// EncodeCompact writes what write gives its Writer as Encode(…, false, true) would write the
// same value, without the value being built first: the objects and arrays it begins and ends
// are written as they come. Like Encode it fails on NaN and infinities (NonFinite).
func EncodeCompact(write func(*Writer)) ([]byte, error) {
	e := encoders.Get().(*encoder)
	defer e.release()
	if err := e.compact(write); err != nil {
		return nil, err
	}
	return e.out(), nil
}

// CompactLen is the length of what EncodeCompact writes, without the output being kept.
func CompactLen(write func(*Writer)) (int, error) {
	e := encoders.Get().(*encoder)
	defer e.release()
	if err := e.compact(write); err != nil {
		return 0, err
	}
	return e.buf.Len(), nil
}

func (e *encoder) compact(write func(*Writer)) error {
	e.pretty, e.escapeSlash, e.limit = false, true, 0
	write(&Writer{e: e})
	return e.err
}

// Writer writes one JSON value in the layout of the encoding it belongs to (pretty or compact,
// slashes escaped or not), as Encode writes the same value: an object's keys are written in the
// order the caller gives them, sorted, as Encode sorts them, being the caller's to keep.
type Writer struct {
	e *encoder
	// tape, when set, is where everything is written to, as it is given (Tape.Writer).
	tape *Tape
	// base is the depth of the value written; depth, how many of its containers are open.
	base, depth int
	// comma: a value or key was written at this depth, so the next one follows a comma.
	comma bool
	// key: a key was written, so the next thing written is its value.
	key bool
}

// failed is whether what w writes to has failed, so that more written is of no use.
func (w *Writer) failed() bool {
	if w.tape != nil {
		return w.tape.err != nil
	}
	return w.e.full()
}

// ok is whether what w writes to hasn't failed.
func (w *Writer) ok() bool {
	if w.tape != nil {
		return w.tape.err == nil
	}
	return w.e.err == nil
}

// next is whether the next item, and n bytes of it, are within the limit of what w writes to: a
// tape has none.
func (w *Writer) next(n int) bool {
	if w.tape != nil {
		return w.tape.err == nil
	}
	return w.e.room(w.itemLen() + n)
}

// fail fails what w writes to, unless it already has.
func (w *Writer) fail(err error) {
	if w.tape != nil {
		w.tape.fail(err)
	} else {
		w.e.fail(err)
	}
}

// tracked is what w writes to tracks on the way down a value, and how many Writables are writing
// to it, one inside another.
func (w *Writer) tracked() (*above, *int) {
	if w.tape != nil {
		return &w.tape.ancestors, &w.tape.writables
	}
	return &w.e.ancestors, &w.e.writables
}

// ask asks x, a Writable that isn't a nil pointer, to write itself to w. Once trackAfter
// Writables write one inside another, each is tracked by what it holds (writableVisit), so
// that one asked again inside itself fails (ErrTooDeep): a cycle through Writables ends, even
// one that nests no deeper as it goes round, or goes round as a copy of what it holds.
func ask(x Writable, w *Writer) {
	ancestors, writing := w.tracked()
	var key visit
	if *writing >= trackAfter {
		key = writableVisit(x)
		if !ancestors.enter(key) {
			w.fail(ErrTooDeep)
			return
		}
	}
	*writing++
	x.WriteJSON(w)
	*writing--
	if key.t != nil {
		ancestors.leave(key)
	}
}

// writableVisit is what tells x apart from another Writable: its type, and what it holds as it is
// held (where a pointer or map points; a slice's array, length and capacity; the bytes of the
// fields of any other value, the pointers, slices and maps among them), so that a copy of it,
// which writes as it does, is met again as a pointer is.
func writableVisit(x Writable) visit {
	v := reflect.ValueOf(x)
	t := v.Type()
	switch t.Kind() {
	case reflect.Pointer, reflect.Map:
		return visit{p: v.UnsafePointer(), t: t}
	case reflect.Slice:
		return visit{p: v.UnsafePointer(), n: v.Len(), c: v.Cap(), t: t}
	}
	held := reflect.New(t)
	held.Elem().Set(v)
	b := appendHeld(make([]byte, 0, t.Size()), held.UnsafePointer(), t)
	return visit{v: unsafe.String(unsafe.SliceData(b), len(b)), t: t}
}

// appendHeld appends the bytes of the value of type t at p but the padding of its structs, which
// a copy of it need not keep, and their blank fields, which == doesn't look at.
func appendHeld(b []byte, p unsafe.Pointer, t reflect.Type) []byte {
	switch t.Kind() {
	case reflect.Struct:
		for i := range t.NumField() {
			if f := t.Field(i); f.Name != "_" {
				b = appendHeld(b, unsafe.Add(p, f.Offset), f.Type)
			}
		}
		return b
	case reflect.Array:
		if et := t.Elem(); et.Kind() == reflect.Struct || et.Kind() == reflect.Array {
			for i := range t.Len() {
				b = appendHeld(b, unsafe.Add(p, uintptr(i)*et.Size()), et)
			}
			return b
		}
	}
	return append(b, unsafe.Slice((*byte)(p), t.Size())...)
}

// itemLen is the bytes item writes.
func (w *Writer) itemLen() int {
	if w.key || w.depth == w.base {
		return 0
	}
	n := w.e.pad(w.depth)
	if w.comma {
		n++
	}
	return n
}

// item starts a key, or a value that isn't a key's: after the comma between the elements of an
// array or the keys of an object, on a line of its own when the output is pretty.
func (w *Writer) item() {
	if w.key {
		w.key = false
		return
	}
	if w.depth == w.base {
		return
	}
	if w.comma {
		w.e.buf.WriteByte(',')
	}
	if w.e.pretty {
		w.e.indent(w.depth)
	}
}

// open writes the opening bracket of a container, once it and what precedes it are within the
// limit.
func (w *Writer) open(bracket byte) {
	if !w.e.room(w.itemLen() + 1) {
		return
	}
	w.item()
	w.e.buf.WriteByte(bracket)
	w.depth++
	w.comma = false
}

// close writes the closing bracket of a container: on a line of its own when pretty, and after
// a blank one when the container is empty, as Swift writes it.
func (w *Writer) close(bracket byte) {
	n := 1
	if w.e.pretty {
		n += w.e.pad(w.depth - 1)
		if !w.comma {
			n++
		}
	}
	if !w.e.room(n) {
		return
	}
	w.depth--
	if w.e.pretty {
		if !w.comma {
			w.e.buf.WriteByte('\n')
		}
		w.e.indent(w.depth)
	}
	w.e.buf.WriteByte(bracket)
	w.comma = true
}

// Everything written to a Writer that has failed (a limit passed, a NaN or infinity written, a
// tape that failed) is left out: not a bracket, a comma, a key or a value more.

// BeginObject opens an object: Key, then its value, for each key.
func (w *Writer) BeginObject() {
	if w.tape != nil {
		w.record(tokBeginObject, 1)
		return
	}
	w.open('{')
}

// EndObject closes the object.
func (w *Writer) EndObject() {
	if w.tape != nil {
		w.record(tokEndObject, -1)
		return
	}
	w.close('}')
}

// BeginArray opens an array: its elements follow.
func (w *Writer) BeginArray() {
	if w.tape != nil {
		w.record(tokBeginArray, 1)
		return
	}
	w.open('[')
}

// EndArray closes the array.
func (w *Writer) EndArray() {
	if w.tape != nil {
		w.record(tokEndArray, -1)
		return
	}
	w.close(']')
}

// record records a bracket on w's tape, and moves the depth by step as it does, unless the tape
// has failed: the depth is never further from base than the brackets recorded.
func (w *Writer) record(k tokenKind, step int) {
	if w.tape.err == nil {
		w.tape.kinds = append(w.tape.kinds, k)
		w.depth += step
	}
}

// Key writes an object's key; its value is the next one written.
func (w *Writer) Key(k string) {
	if w.tape != nil {
		w.tape.str(tokKey, k)
		return
	}
	if !w.keyFits(k) {
		return
	}
	w.item()
	w.e.write(k)
	if w.e.pretty {
		w.e.buf.WriteString(" : ")
	} else {
		w.e.buf.WriteByte(':')
	}
	w.key = true
}

// keyFits is whether the key k, written next, is within the limit of what w writes to with the
// bytes before it, its colon and the least a value takes, so that nothing is written that a value
// can't follow; it fails w if not. A tape has no limit.
func (w *Writer) keyFits(k string) bool {
	if w.tape != nil {
		return w.tape.err == nil
	}
	colon := 1
	if w.e.pretty {
		colon = 3
	}
	return w.e.fits(k, w.itemLen()+colon+1)
}

// String writes a string.
func (w *Writer) String(s string) {
	if w.tape != nil {
		w.tape.str(tokString, s)
		return
	}
	if !w.e.fits(s, w.itemLen()) {
		return
	}
	w.item()
	w.e.write(s)
	w.comma = true
}

// Number writes a number as JSONEncoder does a Double; NaN and infinities fail the encoding.
func (w *Writer) Number(v float64) {
	if w.tape != nil {
		w.tape.number(v)
		return
	}
	// The bytes before the number, and the least it takes, are checked before the number is.
	if !w.e.room(w.itemLen() + 1) {
		return
	}
	if math.IsNaN(v) || math.IsInf(v, 0) {
		w.e.fail(NonFinite{v})
		return
	}
	var scratch [32]byte
	n := AppendNumber(scratch[:0], v)
	if !w.e.room(w.itemLen() + len(n)) {
		return
	}
	w.item()
	w.e.buf.Write(n)
	w.comma = true
}

// Any writes a generic JSON value, as Encode writes it.
func (w *Writer) Any(v any) {
	if w.tape != nil {
		w.tape.value(v, w.depth)
		return
	}
	if !w.e.room(w.itemLen() + 1) {
		return
	}
	w.item()
	w.e.value(v, w.depth)
	w.comma = true
}
