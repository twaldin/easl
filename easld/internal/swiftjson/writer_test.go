package swiftjson

import (
	"bytes"
	"encoding"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"math/bits"
	"math/rand/v2"
	"reflect"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"
	"unicode/utf8"
	"unsafe"
)

// modes are the four layouts an encoding has: pretty or compact, slashes escaped or not.
var modes = []struct{ pretty, slashes bool }{{false, true}, {true, true}, {false, false}, {true, false}}

// writes is a Writable made of what it writes.
type writes func(*Writer)

func (f writes) WriteJSON(w *Writer) { f(w) }

// nested writes n arrays inside one another, the innermost holding a string.
func nested(n int) writes {
	return func(w *Writer) {
		for range n {
			w.BeginArray()
		}
		w.String("a/b")
		for range n {
			w.EndArray()
		}
	}
}

// nestedValue is nested(n) as the generic form holds it.
func nestedValue(n int) any {
	var v any = "a/b"
	for range n {
		v = []any{v}
	}
	return v
}

// A Writable is written as Encode writes the value it spells out, in every layout, alone, in an
// array, and as a key's value; and EncodeCompact fails on a NaN or infinity as Encode does.
func TestWriterWritesWhatEncodeWrites(t *testing.T) {
	props := map[string]any{"b": []any{1.0, "é/\n", nil, true}, "a": map[string]any{}, "z": 1e16}
	object := writes(func(w *Writer) {
		w.BeginObject()
		w.Key("k")
		w.String("v")
		w.Key("n")
		w.Number(0.5)
		w.Key("props")
		w.Any(props)
		w.Key("w")
		w.BeginObject()
		w.EndObject()
		w.EndObject()
	})
	elements := writes(func(w *Writer) {
		w.BeginArray()
		object(w)
		w.BeginObject()
		w.EndObject()
		w.BeginArray()
		w.EndArray()
		w.String("s/")
		w.Number(-3)
		w.Any(map[string]any{"x": []any{}})
		w.EndArray()
	})
	objectValue := map[string]any{"k": "v", "n": 0.5, "props": props, "w": map[string]any{}}
	elementsValue := []any{objectValue, map[string]any{}, []any{}, "s/", -3.0, map[string]any{"x": []any{}}}

	for _, mode := range modes {
		for name, c := range map[string]struct {
			got  any
			want any
		}{
			"alone":     {elements, elementsValue},
			"in a map":  {map[string]any{"list": elements, "n": -3.0}, map[string]any{"list": elementsValue, "n": -3.0}},
			"in a list": {[]any{"first", object, nil}, []any{"first", objectValue, nil}},
		} {
			want, err := Encode(c.want, mode.pretty, mode.slashes)
			if err != nil {
				t.Fatal(err)
			}
			got, err := Encode(c.got, mode.pretty, mode.slashes)
			if err != nil {
				t.Fatal(err)
			}
			if string(got) != string(want) {
				t.Errorf("%+v %s:\ngot  %s\nwant %s", mode, name, got, want)
			}
		}
	}
	compact, err := EncodeCompact(elements)
	if err != nil {
		t.Fatal(err)
	}
	if want, _ := Encode(elementsValue, false, true); string(compact) != string(want) {
		t.Errorf("EncodeCompact:\ngot  %s\nwant %s", compact, want)
	}

	for _, bad := range []float64{math.NaN(), math.Inf(1), math.Inf(-1)} {
		number := writes(func(w *Writer) { w.BeginArray(); w.Number(1); w.Number(bad); w.EndArray() })
		_, err := EncodeCompact(number)
		if nf, ok := err.(NonFinite); !ok || nf.Debug() != (NonFinite{bad}).Debug() {
			t.Errorf("%v: %v", bad, err)
		}
		for _, mode := range modes {
			_, err := Encode(map[string]any{"objects": number}, mode.pretty, mode.slashes)
			if nf, ok := err.(NonFinite); !ok || nf.Debug() != (NonFinite{bad}).Debug() {
				t.Errorf("%+v %v: %v", mode, bad, err)
			}
		}
	}
}

// Keys that differ as Go strings but are written alike (invalid UTF-8 is written as U+FFFD) are
// each written, in every layout: a Writable is never decoded through a map, which would keep one.
func TestWriterKeepsKeysThatAreWrittenAlike(t *testing.T) {
	value := map[string]any{"\xff": 1.0, "\ufffd": 2.0, "a": map[string]any{"\xff": "x", "\ufffd": "y/"}}
	object := writes(func(w *Writer) {
		w.BeginObject()
		w.Key("a")
		w.BeginObject()
		w.Key("\ufffd")
		w.String("y/")
		w.Key("\xff")
		w.String("x")
		w.EndObject()
		w.Key("\ufffd")
		w.Number(2)
		w.Key("\xff")
		w.Number(1)
		w.EndObject()
	})
	for _, mode := range modes {
		want, err := Encode(map[string]any{"objects": value}, mode.pretty, mode.slashes)
		if err != nil {
			t.Fatal(err)
		}
		got, err := Encode(map[string]any{"objects": object}, mode.pretty, mode.slashes)
		if err != nil {
			t.Fatal(err)
		}
		if string(got) != string(want) {
			t.Errorf("%+v:\ngot  %s\nwant %s", mode, got, want)
		}
		if n := countKeys(string(got), "\ufffd"); n != 4 {
			t.Errorf("%+v: %d keys written alike, want 4:\n%s", mode, n, got)
		}
	}
}

func countKeys(s, key string) int {
	n := 0
	for i := 0; i+len(key)+2 <= len(s); i++ {
		if s[i] == '"' && s[i+1:i+1+len(key)] == key && s[i+1+len(key)] == '"' {
			n++
		}
	}
	return n
}

// More arrays inside one another than encoding/json decodes (10,000) are written, in every
// layout, as Encode writes them from the generic form (pretty, that is 100 MB each).
func TestWriterWritesDeeperThanJSONDecodes(t *testing.T) {
	const depth = 10_001
	for _, mode := range modes {
		got, err := Encode(map[string]any{"k": nested(depth)}, mode.pretty, mode.slashes)
		if err != nil {
			t.Fatalf("%+v: %v", mode, err)
		}
		whole, err := Encode(map[string]any{"k": nestedValue(depth)}, mode.pretty, mode.slashes)
		if err != nil {
			t.Fatalf("%+v: %v", mode, err)
		}
		if string(got) != string(whole) {
			t.Errorf("%+v: written %d bytes, want %d", mode, len(got), len(whole))
		}
	}
}

// A tape written to is written out as Encode writes the value it was given, in every layout and
// as often as it is carried; the caller's values may change after it is recorded, and a NaN or
// infinity is the tape's Err when it is recorded.
func TestTapeWritesWhatItWasGiven(t *testing.T) {
	list := []any{1.0, "é/\n", nil, true, false, 3, map[string]any{"\xff": 1.0, "\ufffd": 2.0}}
	props := map[string]any{"b": list, "a": map[string]any{}, "z": 1e16, "s": "x/y"}
	record := func(w *Writer) {
		w.BeginObject()
		w.Key("list")
		w.BeginArray()
		w.String("s/")
		w.Number(-3)
		w.BeginObject()
		w.EndObject()
		w.Any(typed{"t/", 2})
		w.EndArray()
		w.Key("props")
		w.Any(props)
		w.EndObject()
	}
	tape := NewTape(0, 0, 0)
	record(tape.Writer())
	if tape.Err() != nil {
		t.Fatal(tape.Err())
	}
	want := map[string]any{
		"props": map[string]any{"b": []any{1.0, "é/\n", nil, true, false, 3, map[string]any{"\xff": 1.0, "\ufffd": 2.0}}, "a": map[string]any{}, "z": 1e16, "s": "x/y"},
		"list":  []any{"s/", -3.0, map[string]any{}, map[string]any{"name": "t/", "n": 2.0}},
	}
	// What the caller holds changes: the tape does not.
	list[0], list[6].(map[string]any)["a"], props["a"] = 99.0, 5.0, "changed"
	delete(props, "z")
	for _, mode := range modes {
		expected, err := Encode(map[string]any{"objects": want}, mode.pretty, mode.slashes)
		if err != nil {
			t.Fatal(err)
		}
		for range 2 {
			got, err := Encode(map[string]any{"objects": tape}, mode.pretty, mode.slashes)
			if err != nil {
				t.Fatal(err)
			}
			if string(got) != string(expected) {
				t.Errorf("%+v:\ngot  %s\nwant %s", mode, got, expected)
			}
		}
	}

	for _, bad := range []float64{math.NaN(), math.Inf(1), math.Inf(-1)} {
		for name, record := range map[string]func(*Writer){
			"number": func(w *Writer) { w.BeginArray(); w.Number(1); w.Number(bad); w.EndArray() },
			"any":    func(w *Writer) { w.BeginArray(); w.Any([]any{map[string]any{"n": bad}}); w.EndArray() },
			"typed":  func(w *Writer) { w.Any(struct{ N float64 }{bad}) },
		} {
			tape := NewTape(0, 0, 0)
			record(tape.Writer())
			if nf, ok := tape.Err().(NonFinite); !ok || nf.Debug() != (NonFinite{bad}).Debug() {
				t.Errorf("%s %v: %v", name, bad, tape.Err())
			}
		}
	}
}

// A tape that failed to record (a NaN or infinity) fails whatever carries it, in every layout:
// alone, inside a value, and inside another tape, which fails in turn. Nothing of it is written.
func TestFailedTapeFailsTheEncoding(t *testing.T) {
	for _, bad := range []float64{math.NaN(), math.Inf(1), math.Inf(-1)} {
		want := NonFinite{bad}.Debug()
		failed := func() *Tape {
			tape := NewTape(0, 0, 0)
			tape.Writer().Any(map[string]any{"x": bad})
			if tape.Err() == nil {
				t.Fatalf("%v: recorded", bad)
			}
			return tape
		}
		check := func(what string, got []byte, err error) {
			t.Helper()
			if nf, ok := err.(NonFinite); !ok || nf.Debug() != want || got != nil {
				t.Errorf("%s %v: %q, %v", what, bad, got, err)
			}
		}
		for _, mode := range modes {
			got, err := Encode(failed(), mode.pretty, mode.slashes)
			check("alone", got, err)
			got, err = Encode(map[string]any{"k": []any{failed()}}, mode.pretty, mode.slashes)
			check("inside", got, err)

			outer := NewTape(0, 0, 0)
			outer.Writer().Any([]any{"a", failed()})
			if nf, ok := outer.Err().(NonFinite); !ok || nf.Debug() != want {
				t.Errorf("nested %v: %v", bad, outer.Err())
			}
			got, err = Encode(outer, mode.pretty, mode.slashes)
			check("outer", got, err)

			// Written through a Writer, as a tape's own is.
			again := NewTape(0, 0, 0)
			w := again.Writer()
			w.BeginObject()
			w.Key("k")
			failed().WriteJSON(w)
			w.EndObject()
			if nf, ok := again.Err().(NonFinite); !ok || nf.Debug() != want {
				t.Errorf("written %v: %v", bad, again.Err())
			}
		}
		got, err := EncodeCompact(failed().WriteJSON)
		check("compact", got, err)
		got, err = EncodeCompact(func(w *Writer) { w.BeginArray(); w.Any(failed()); w.EndArray() })
		check("compact inside", got, err)
	}
}

// A Writable inside what a tape is given is written as it writes itself, as Encode writes it, in
// every layout; one that fails fails the tape.
func TestTapeRecordsNestedWritables(t *testing.T) {
	custom := func() Writable {
		return writes(func(w *Writer) {
			w.BeginObject()
			w.Key("a/b")
			w.Number(1.5)
			w.Key("c")
			w.Any([]any{"é/", nil})
			w.EndObject()
		})
	}
	inner := func() *Tape {
		tape := NewTape(0, 0, 0)
		tape.Writer().String("inner")
		return tape
	}
	values := map[string]func() any{
		"tape in slice":       func() any { return []any{inner(), "x"} },
		"tape in map":         func() any { return map[string]any{"z": inner(), "a": 1.0} },
		"custom in slice":     func() any { return []any{"x", custom(), 2} },
		"custom in map":       func() any { return map[string]any{"b": custom(), "a": []any{custom()}} },
		"mixed, deep":         func() any { return map[string]any{"k": []any{map[string]any{"i": inner(), "c": custom()}}} },
		"tape of tape":        func() any { outer := NewTape(0, 0, 0); outer.Writer().Any([]any{inner()}); return []any{outer} },
		"custom is a tape":    func() any { return []any{writes(inner().WriteJSON)} },
		"tape is the value":   func() any { return inner() },
		"custom is the value": func() any { return custom() },
	}
	for name, value := range values {
		tape := NewTape(0, 0, 0)
		tape.Writer().Any(value())
		if tape.Err() != nil {
			t.Fatalf("%s: %v", name, tape.Err())
		}
		for _, mode := range modes {
			want, err := Encode(value(), mode.pretty, mode.slashes)
			if err != nil {
				t.Fatal(err)
			}
			for range 2 {
				got, err := Encode(tape, mode.pretty, mode.slashes)
				if err != nil || string(got) != string(want) {
					t.Errorf("%s %+v:\ngot  %s (%v)\nwant %s", name, mode, got, err, want)
				}
			}
			// Recorded as a part of a larger value, too.
			outer := NewTape(0, 0, 0)
			outer.Writer().Any(map[string]any{"v": value()})
			wantOuter, _ := Encode(map[string]any{"v": value()}, mode.pretty, mode.slashes)
			if got, err := Encode(outer, mode.pretty, mode.slashes); err != nil || string(got) != string(wantOuter) {
				t.Errorf("%s in a map %+v:\ngot  %s (%v)\nwant %s", name, mode, got, err, wantOuter)
			}
		}
	}
	if got, _ := Encode(inner(), false, true); string(got) != `"inner"` {
		t.Fatalf("%s", got)
	}
	tape := NewTape(0, 0, 0)
	tape.Writer().Any([]any{inner()})
	if got, _ := Encode(tape, false, true); string(got) != `["inner"]` {
		t.Errorf("got %s", got)
	}

	for _, bad := range []float64{math.NaN(), math.Inf(1), math.Inf(-1)} {
		failing := writes(func(w *Writer) { w.BeginArray(); w.String("s"); w.Number(bad); w.EndArray() })
		for name, value := range map[string]any{
			"in slice": []any{"x", failing},
			"in map":   map[string]any{"k": []any{failing}},
			"alone":    failing,
		} {
			tape := NewTape(0, 0, 0)
			tape.Writer().Any(value)
			if nf, ok := tape.Err().(NonFinite); !ok || nf.Debug() != (NonFinite{bad}).Debug() {
				t.Errorf("%s %v: %v", name, bad, tape.Err())
			}
			for _, mode := range modes {
				if got, err := Encode(tape, mode.pretty, mode.slashes); err == nil || got != nil {
					t.Errorf("%s %v %+v: %q, %v", name, bad, mode, got, err)
				}
			}
		}
	}
}

type typed struct {
	Name string  `json:"name"`
	N    float64 `json:"n"`
}

// pointerWritable is a Writable that cannot be asked to write while it is a nil pointer.
type pointerWritable struct{ N int }

func (p pointerWritable) WriteJSON(w *Writer) { w.Number(float64(p.N)) }

// try runs f, and fails t, rather than ends the run, if it panics.
func try(t *testing.T, what string, f func()) {
	t.Helper()
	defer func() {
		if r := recover(); r != nil {
			t.Errorf("%s: panicked: %v", what, r)
		}
	}()
	f()
}

func goodTape(s string) *Tape {
	tape := NewTape(0, 0, 0)
	tape.Writer().String(s)
	return tape
}

func badTape() *Tape {
	tape := NewTape(0, 0, 0)
	tape.Writer().Any([]any{1.0, math.NaN()})
	return tape
}

// agree encodes v directly, and recorded on a tape (alone, inside a value, and by EncodeCompact),
// in every layout, and fails t unless all of them write the same bytes, or fail alike. It is the
// bytes and failure of the compact layout.
func agree(t *testing.T, what string, v any) ([]byte, error) {
	t.Helper()
	var out []byte
	var outErr error
	for i, mode := range modes {
		try(t, what, func() {
			direct, derr := Encode(v, mode.pretty, mode.slashes)
			recorded := NewTape(0, 0, 0)
			recorded.Writer().Any(v)
			tape, terr := Encode(recorded, mode.pretty, mode.slashes)
			if recorded.Err() != nil && terr == nil {
				t.Errorf("%s %+v: a tape that failed (%v) wrote %s", what, mode, recorded.Err(), tape)
			}
			if string(direct) != string(tape) || (derr == nil) != (terr == nil) {
				t.Errorf("%s %+v:\ndirect %s (%v)\ntape   %s (%v)", what, mode, direct, derr, tape, terr)
			}
			if nf, ok := derr.(NonFinite); ok {
				if tnf, ok := terr.(NonFinite); !ok || nf.Debug() != tnf.Debug() {
					t.Errorf("%s %+v: %v vs %v", what, mode, derr, terr)
				}
			}
			inner := NewTape(0, 0, 0)
			inner.Writer().Any([]any{v, "after"})
			wantInner, werr := Encode([]any{v, "after"}, mode.pretty, mode.slashes)
			gotInner, gerr := Encode(inner, mode.pretty, mode.slashes)
			if string(wantInner) != string(gotInner) || (werr == nil) != (gerr == nil) {
				t.Errorf("%s in an array %+v:\ndirect %s (%v)\ntape   %s (%v)", what, mode, wantInner, werr, gotInner, gerr)
			}
			if i == 0 {
				out, outErr = direct, derr
			}
		})
	}
	try(t, what, func() {
		direct, derr := Encode(v, false, true)
		compact, cerr := EncodeCompact(func(w *Writer) { w.Any(v) })
		if string(direct) != string(compact) || (derr == nil) != (cerr == nil) {
			t.Errorf("%s compact:\ndirect %s (%v)\ncompact %s (%v)", what, direct, derr, compact, cerr)
		}
	})
	return out, outErr
}

// A nil pointer that is a Writable (a *Tape among them) is written as null, by Encode, a Writer
// and a tape, not asked to write.
func TestNilWritableIsNull(t *testing.T) {
	var nilTape *Tape
	for what, v := range map[string]any{
		"tape":            nilTape,
		"custom":          (*pointerWritable)(nil),
		"tape in array":   []any{nilTape, 1.0},
		"custom in array": []any{(*pointerWritable)(nil), 1.0},
		"tape in map":     map[string]any{"k": nilTape},
		"custom in map":   map[string]any{"k": (*pointerWritable)(nil)},
	} {
		out, err := agree(t, what, v)
		if err != nil {
			t.Errorf("%s: %v", what, err)
		}
		if bytes := string(out); !strings.Contains(bytes, "null") {
			t.Errorf("%s: %s", what, bytes)
		}
	}
	try(t, "nil tape written", func() {
		got, err := EncodeCompact(func(w *Writer) { w.BeginArray(); nilTape.WriteJSON(w); w.EndArray() })
		if err != nil || string(got) != "[null]" {
			t.Errorf("%s, %v", got, err)
		}
		outer := NewTape(0, 0, 0)
		w := outer.Writer()
		w.BeginArray()
		nilTape.WriteJSON(w)
		w.EndArray()
		if got, err := Encode(outer, false, true); outer.Err() != nil || err != nil || string(got) != "[null]" {
			t.Errorf("%s, %v, %v", got, err, outer.Err())
		}
	})
}

// A typed struct, slice, array, map or pointer that holds a Writable (a *Tape among them, nil or
// not) is refused with ErrUnsupportedWritableContainer, by Encode, a Writer and a tape alike,
// rather than written as the empty object encoding/json would make of it; the failure is that,
// not one of a Writable inside it.
func TestTypedContainersHoldingWritablesAreRefused(t *testing.T) {
	custom := writes(func(w *Writer) { w.String("c") })
	type holder struct {
		V     *Tape
		Skip  *Tape `json:"-"`
		Named *Tape `json:"named,omitempty"`
		small int
	}
	type wrapped struct {
		holder
		W writes `json:"w"`
	}
	good := func() *Tape { return goodTape("g/") }
	for what, v := range map[string]func() any{
		"struct with a tape":          func() any { return struct{ V *Tape }{good()} },
		"struct with a nil tape":      func() any { return struct{ V *Tape }{} },
		"struct with a bad tape":      func() any { return struct{ V *Tape }{badTape()} },
		"pointer to a struct":         func() any { return &struct{ V *Tape }{good()} },
		"pointer to pointer":          func() any { p := &struct{ V *Tape }{good()}; return &p },
		"slice of tapes":              func() any { return []*Tape{good(), nil} },
		"slice with a bad tape":       func() any { return []*Tape{badTape()} },
		"array of tapes":              func() any { return [2]*Tape{good(), good()} },
		"map of tapes":                func() any { return map[string]*Tape{"b": good()} },
		"map with integer keys":       func() any { return map[int]*Tape{2: good()} },
		"struct with a custom":        func() any { return struct{ W writes }{custom} },
		"slice of customs":            func() any { return []writes{custom} },
		"slice of a Writable":         func() any { return []Writable{custom} },
		"map of customs":              func() any { return map[string]Writable{"k": custom} },
		"a pointer's Writable":        func() any { return []ptrWritable{{1}} },
		"struct with an interface":    func() any { return struct{ V any }{good()} },
		"struct with a bad interface": func() any { return struct{ V any }{badTape()} },
		"slice of maps of tapes":      func() any { return []map[string]any{{"t": good()}} },
		"typed in typed":              func() any { return []struct{ V []*Tape }{{[]*Tape{good()}}} },
		"tags":                        func() any { return holder{V: good(), Skip: badTape()} },
		"embedded":                    func() any { return wrapped{holder{V: good()}, custom} },
		"unexported embedded":         func() any { return struct{ hiddenAny }{hiddenAny{good()}} },
		"tagged unexported embedded": func() any {
			return struct {
				hiddenAny `json:"h"`
			}{hiddenAny{good()}}
		},
		"deep in a generic": func() any { return []any{map[string]any{"k": []struct{ V any }{{good()}}}} },
		"deep in an array":  func() any { return [1][1]struct{ V any }{{{good()}}} },
		"a named slice":     func() any { return anySlice{good()} },
	} {
		out, err := agree(t, what, v())
		if !errors.Is(err, ErrUnsupportedWritableContainer) || out != nil {
			t.Errorf("%s: %s, %v", what, out, err)
		}
		tape := NewTape(0, 0, 0)
		tape.Writer().Any(v())
		if !errors.Is(tape.Err(), ErrUnsupportedWritableContainer) {
			t.Errorf("%s: tape: %v", what, tape.Err())
		}
		if got, err := EncodeCompact(func(w *Writer) { w.Any(v()) }); !errors.Is(err, ErrUnsupportedWritableContainer) || got != nil {
			t.Errorf("%s: compact: %s, %v", what, got, err)
		}
	}
	// What a Writable is in, but encoding/json doesn't write, is not looked at: a field tagged
	// out, an unexported one, and what a marshaler writes for itself.
	for what, c := range map[string]struct {
		value any
		want  string
	}{
		"tagged out": {struct {
			Skip *Tape `json:"-"`
			N    int
		}{good(), 4}, `{"N":4}`},
		"unexported": {struct {
			n *Tape
			N int
		}{good(), 5}, `{"N":5}`},
		"marshaler":       {ptrText{V: good()}, `"text"`},
		"addressable":     {&struct{ M ptrMarshaler }{ptrMarshaler{good()}}, `{"M":"marshaled"}`},
		"addressable el.": {[]ptrMarshaler{{good()}}, `["marshaled"]`},
	} {
		if _, err := agree(t, what, c.value); err != nil {
			t.Errorf("%s: %v", what, err)
		}
		compact, cerr := Encode(c.value, false, true)
		if cerr != nil || string(compact) != c.want {
			t.Errorf("%s: %s, %v; want %s", what, compact, cerr, c.want)
		}
	}
	// Held by value, a pointer's marshaler is not called, so what it holds is written, and refused.
	if _, err := Encode(struct{ M ptrMarshaler }{ptrMarshaler{good()}}, false, true); !errors.Is(err, ErrUnsupportedWritableContainer) {
		t.Errorf("by value: %v", err)
	}
}

// hiddenAny is a struct that holds an interface, embedded unexported.
type hiddenAny struct{ X any }

// ptrWritable is a Writable by a pointer to it.
type ptrWritable struct{ N int }

func (*ptrWritable) WriteJSON(w *Writer) { w.Number(1) }

// anySlice is a named slice of interfaces.
type anySlice []any

// ptrMarshaler is a json.Marshaler by a pointer to it, which holds an interface.
type ptrMarshaler struct{ V any }

func (*ptrMarshaler) MarshalJSON() ([]byte, error) { return []byte(`"marshaled"`), nil }

// ptrText is a json.Marshaler by value, which holds an interface.
type ptrText struct{ V any }

func (ptrText) MarshalText() ([]byte, error) { return []byte("text"), nil }

type embeddedFields struct {
	Inner int
	Name  string
	Tag   string `json:"tag"`
}

type fidelity struct {
	embeddedFields
	Any      any            `json:"any,omitempty"`
	Quoted   int            `json:"quoted,string"`
	Floats   []float64      `json:"floats"`
	Names    []string       `json:"names,omitempty"`
	Table    map[int]any    `json:"table"`
	ByName   map[string]any `json:"by_name"`
	Pointer  *int           `json:"pointer"`
	Hidden   string         `json:"-"`
	Dash     string         `json:"-,"`
	Name     string         // hides the embedded Name
	Small    float32
	Big      uint64
	When     time.Time
	Raw      json.RawMessage
	Bytes    []byte
	Zero     time.Time `json:"zero,omitzero"`
	Ptr      *embeddedFields
	Nested   struct{ A, B any }
	unseen   int
	Fallback any `json:",omitempty"`
}

// A typed value that holds an interface is written as encoding/json would write it: the fields
// of a struct as it names and leaves them out, the keys of a map as it writes them.
func TestTypedWalkMatchesEncodingJSON(t *testing.T) {
	seven := 7
	values := []any{
		fidelity{},
		fidelity{Any: map[string]any{"b": 1.0, "a": []any{"é/", nil}}, Quoted: 5, Floats: []float64{0.5, 1e16},
			Table: map[int]any{10: "ten", 2: 2.0}, ByName: map[string]any{}, Pointer: &seven, Hidden: "h", Dash: "d", Name: "n",
			Small: 0.1, Big: 1<<63 + 12345, When: time.Date(2026, 1, 2, 3, 4, 5, 6, time.UTC), Raw: json.RawMessage(`{"r":[1,2]}`),
			Bytes: []byte("hi"), Ptr: &embeddedFields{Inner: 1, Name: "p", Tag: "t"}, Fallback: "f"},
		&fidelity{embeddedFields: embeddedFields{Inner: 4, Name: "inner", Tag: "x"}, Any: 3, Names: []string{"a/b"}},
		[]any{fidelity{Any: "x"}, &fidelity{}},
		map[string]fidelity{"k": {Any: []any{1.0}}},
		[]fidelity{{Any: "y"}},
		struct {
			A any
			B []any
			C map[string]any
			D int8
			E uint16
			F string
			G bool
		}{A: int64(5), B: []any{int32(-4), uint8(9), "s", true}, C: map[string]any{"i": uint(3), "j": nil}, D: -3, E: 9, F: "z/\x80", G: true},
		struct{ A any }{},
		[]*int{nil, &seven},
	}
	for i, v := range values {
		data, err := json.Marshal(v)
		if err != nil {
			t.Fatal(err)
		}
		var generic any
		if err := json.Unmarshal(data, &generic); err != nil {
			t.Fatal(err)
		}
		for _, mode := range modes {
			want, werr := Encode(generic, mode.pretty, mode.slashes)
			got, gerr := Encode(v, mode.pretty, mode.slashes)
			if werr != nil || gerr != nil || string(got) != string(want) {
				t.Errorf("%d %+v:\ngot  %s (%v)\nwant %s (%v)", i, mode, got, gerr, want, werr)
			}
		}
	}
	// What encoding/json refuses, it is not asked of: unsupported keys, and non-finite numbers
	// found in the interface.
	if _, err := Encode(struct{ A any }{math.NaN()}, false, true); err == nil {
		t.Errorf("NaN in an interface")
	}
	if _, err := Encode(map[[2]int]any{{1, 2}: 1}, false, true); err == nil {
		t.Errorf("array keys")
	}
	if _, err := Encode(map[[2]int]*Tape{{1, 2}: goodTape("x")}, false, true); err == nil {
		t.Errorf("array keys of tapes")
	}
}

type cycle struct {
	Next *cycle
	V    any
}

// A typed value that holds itself fails, as it does for encoding/json, rather than ends the
// process; the same recorded on a tape.
func TestTypedCycleFails(t *testing.T) {
	c := &cycle{}
	c.Next = c
	c.V = goodTape("x")
	try(t, "cycle", func() {
		if got, err := Encode(c, false, true); err == nil || got != nil {
			t.Errorf("%s, %v", got, err)
		}
		tape := NewTape(0, 0, 0)
		tape.Writer().Any(c)
		if tape.Err() == nil {
			t.Errorf("recorded")
		}
	})
}

// Nothing more is asked once an encoding or tape has failed: a Writable after a failed one is
// not called, a tape after it not written, and a nil one that cannot write is not reached.
func TestNothingFollowsAFailure(t *testing.T) {
	for _, bad := range []float64{math.NaN(), math.Inf(1)} {
		for name, build := range map[string]func(callback Writable) any{
			"slice":  func(cb Writable) any { return []any{badTapeOf(bad), cb, (*Tape)(nil)} },
			"map":    func(cb Writable) any { return map[string]any{"a": badTapeOf(bad), "b": cb, "c": (*Tape)(nil)} },
			"nested": func(cb Writable) any { return []any{map[string]any{"a": badTapeOf(bad)}, []any{cb}, cb} },
			"number": func(cb Writable) any { return []any{bad, cb} },
		} {
			calls := 0
			callback := writes(func(w *Writer) { calls++; w.String("called") })
			try(t, name, func() {
				_, err := Encode(build(callback), false, true)
				if _, ok := err.(NonFinite); !ok {
					t.Errorf("%s: direct: %v", name, err)
				}
				if calls != 0 {
					t.Errorf("%s: direct: called %d times", name, calls)
				}
				tape := NewTape(0, 0, 0)
				tape.Writer().Any(build(callback))
				if _, ok := tape.Err().(NonFinite); !ok {
					t.Errorf("%s: tape: %v", name, tape.Err())
				}
				if calls != 0 {
					t.Errorf("%s: tape: called %d times", name, calls)
				}
				kinds := len(tape.kinds)
				w := tape.Writer()
				w.BeginArray()
				w.String("more")
				w.Number(1)
				w.Any([]any{1.0})
				if len(tape.kinds) != kinds {
					t.Errorf("%s: a failed tape recorded %d tokens more", name, len(tape.kinds)-kinds)
				}
			})
		}
	}
}

func badTapeOf(v float64) *Tape {
	tape := NewTape(0, 0, 0)
	tape.Writer().Number(v)
	return tape
}

// A tape written into itself fails, rather than writes a malformed value: recorded from a value
// that holds it, from a Writable that writes it, and replayed into its own writer.
func TestTapeCannotBeWrittenIntoItself(t *testing.T) {
	record := map[string]func(*Tape){
		"in an array":    func(tape *Tape) { tape.Writer().Any([]any{tape}) },
		"in a map":       func(tape *Tape) { tape.Writer().Any(map[string]any{"k": tape}) },
		"alone":          func(tape *Tape) { tape.Writer().Any(tape) },
		"through a func": func(tape *Tape) { tape.Writer().Any([]any{writes(tape.WriteJSON)}) },
		"replayed":       func(tape *Tape) { tape.WriteJSON(tape.Writer()) },
		"inside a part": func(tape *Tape) {
			w := tape.Writer()
			w.BeginArray()
			tape.WriteJSON(w)
			w.EndArray()
		},
	}
	for name, f := range record {
		try(t, name, func() {
			tape := NewTape(0, 0, 0)
			tape.Writer().Any([]any{"a", 1.0})
			f(tape)
			if tape.Err() == nil {
				got, _ := Encode(tape, false, true)
				t.Errorf("%s: recorded without failing: %s", name, got)
				return
			}
			if !errors.Is(tape.Err(), ErrSelfRecording) {
				t.Errorf("%s: %v", name, tape.Err())
			}
			for _, mode := range modes {
				if got, err := Encode(tape, mode.pretty, mode.slashes); err == nil || got != nil {
					t.Errorf("%s %+v: %q, %v", name, mode, got, err)
				}
			}
		})
	}
	// Another tape's playback into this one is as before.
	tape := NewTape(0, 0, 0)
	other := goodTape("o")
	tape.Writer().Any([]any{other, other})
	if got, err := Encode(tape, false, true); err != nil || string(got) != `["o","o"]` {
		t.Errorf("%s, %v", got, err)
	}
}

// A tape's playback stops once the encoding it is written to has passed its limit: not a string,
// a bracket, or a comma more is written.
func TestTapePlaybackStopsAtTheLimit(t *testing.T) {
	tape := NewTape(0, 0, 0)
	tape.Writer().Any([]any{"aaaa", strings.Repeat("b", 100), "c", "d", []any{"e", "f"}, 1.0, map[string]any{"g": "h"}})
	if tape.Err() != nil {
		t.Fatal(tape.Err())
	}
	for _, mode := range modes {
		e := &encoder{pretty: mode.pretty, escapeSlash: mode.slashes, limit: 30}
		tape.WriteJSON(&Writer{e: e})
		if e.err != ErrTooLarge {
			t.Fatalf("%+v: %v", mode, e.err)
		}
		written := e.buf.String()
		if strings.ContainsAny(written, "cdefgh1") || len(written) > 30 {
			t.Errorf("%+v: wrote on past the limit: %q", mode, written)
		}
		if got, err := EncodeWithin(tape, mode.pretty, mode.slashes, 30); err != ErrTooLarge || got != nil {
			t.Errorf("%+v: %q, %v", mode, got, err)
		}
	}
	// Into another tape, which has failed.
	dest := NewTape(0, 0, 0)
	dest.fail(ErrTooLarge)
	tape.WriteJSON(dest.Writer())
	if len(dest.kinds) != 0 {
		t.Errorf("wrote %d tokens to a failed tape", len(dest.kinds))
	}
}

// recursiveSlice is a slice type of itself, which holds nothing, and cannot hold a Writable.
type recursiveSlice []recursiveSlice

// chain is a struct that holds a pointer to another.
type chain struct{ Next *chain }

// textKey is a map key that writes the same text for any value.
type textKey struct{ A, B int }

func (textKey) MarshalText() ([]byte, error) { return []byte("k"), nil }

// nilSliceWritable is a Writable by value, which is called for a nil slice too.
type nilSliceWritable []int

func (nilSliceWritable) WriteJSON(w *Writer) { w.String("written") }

// nilMapWritable is the same of a map.
type nilMapWritable map[string]int

func (nilMapWritable) WriteJSON(w *Writer) { w.String("written map") }

// nilSliceMarshaler is a json.Marshaler by value, which encoding/json calls for a nil slice.
type nilSliceMarshaler []int

func (nilSliceMarshaler) MarshalJSON() ([]byte, error) { return []byte(`"marshaled"`), nil }

// ptrTextMarshaler is a TextMarshaler by a pointer to it.
type ptrTextMarshaler struct{ N int }

func (p *ptrTextMarshaler) MarshalText() ([]byte, error) {
	return []byte("text/" + strings.Repeat("x", p.N)), nil
}

// valueMarshaler is a json.Marshaler of a string, which the `string` option leaves as it is.
type valueMarshaler struct{ N int }

func (valueMarshaler) MarshalJSON() ([]byte, error) { return []byte(`"vm"`), nil }

// A typed value that holds no Writable is written as encoding/json writes it, in every layout,
// directly and recorded on a tape: its fields, tags, options and marshalers, numbers as they are,
// and what it refuses refused.
func TestTypedValuesWriteAsEncodingJSONDoes(t *testing.T) {
	var nilTime *time.Time
	nilAny := struct {
		A any
		B any
	}{[]any(nil), map[string]any(nil)}
	for what, v := range map[string]any{
		"json.Number":              json.Number("42"),
		"json.Number, fraction":    json.Number("-1.5e3"),
		"json.Number in a struct":  struct{ N json.Number }{"7"},
		"json.Number in an any":    struct{ N any }{json.Number("8")},
		"nil slice and map in any": nilAny,
		"nil slice in a slice":     []struct{ V any }{{[]any(nil)}},
		"unexported embedded":      struct{ hiddenAny }{hiddenAny{"x/y"}},
		"tagged unexported embed": struct {
			hiddenAny `json:"h"`
		}{hiddenAny{[]any{1}}},
		"omitzero any": struct {
			A any `json:"a,omitzero"`
		}{nilTime},
		"omitzero any, a time": struct {
			A any `json:"a,omitzero"`
		}{time.Time{}},
		"omitzero time": struct {
			A time.Time `json:"a,omitzero"`
			B any
		}{},
		"omitempty any": struct {
			A any `json:"a,omitempty"`
		}{[]any{}},
		"omitzero pointer": struct {
			A *int `json:"a,omitzero"`
			B any
		}{},
		"pointer marshaler":        &struct{ M ptrMarshaler }{},
		"pointer marshaler, slice": []ptrMarshaler{{}, {1}},
		"pointer marshaler, array": &[2]ptrMarshaler{},
		"pointer marshaler, value": struct{ M ptrMarshaler }{ptrMarshaler{"v"}},
		"pointer marshaler, map":   map[string]ptrMarshaler{"k": {"v"}},
		"pointer text":             []ptrTextMarshaler{{1}, {2}},
		"pointer text, pointer": &struct {
			T ptrTextMarshaler
			A any
		}{ptrTextMarshaler{3}, 1},
		"text by value": struct{ T ptrText }{ptrText{"v"}},
		"string option marshaler": struct {
			M valueMarshaler `json:"m,string"`
			A any
		}{},
		"string option text": &struct {
			T ptrTextMarshaler `json:"t,string"`
		}{ptrTextMarshaler{1}},
		"string option scalars": struct {
			N int     `json:"n,string"`
			F float64 `json:"f,string"`
			B bool    `json:"b,string"`
			S string  `json:"s,string"`
			A any
		}{1, 2.5, true, "s", nil},
		"duplicate text keys":      map[textKey]int{{1, 2}: 1, {3, 4}: 1, {5, 6}: 1},
		"duplicate text keys, any": map[textKey]any{{1, 2}: "same", {3, 4}: "same"},
		"named nil slice marshal":  nilSliceMarshaler(nil),
		"named nil slice in a any": struct{ V any }{nilSliceMarshaler(nil)},
		"named nil slice in slice": []nilSliceMarshaler{nil, {1}},
		"small ints":               []any{int8(-1), uint16(9), int64(1) << 40, float32(0.1), uint8(1)},
		"typed floats": struct {
			F float32
			G float64
			H any
		}{0.1, 1e21, float32(0.1)},
		"integer keys":           map[int]any{10: 1, 2: "x"},
		"empty recursive":        recursiveSlice(nil),
		"empty recursive slice":  recursiveSlice{},
		"recursive slice":        recursiveSlice{nil, {}, {nil}},
		"empty recursive in any": struct{ V any }{recursiveSlice{}},
		"nil pointers": struct {
			A *int
			B *chain
			C any
		}{},
	} {
		data, err := json.Marshal(v)
		if err != nil {
			t.Fatalf("%s: %v", what, err)
		}
		var generic any
		if err := json.Unmarshal(data, &generic); err != nil {
			t.Fatalf("%s: %v", what, err)
		}
		for _, mode := range modes {
			want, werr := Encode(generic, mode.pretty, mode.slashes)
			got, gerr := Encode(v, mode.pretty, mode.slashes)
			if werr != nil || gerr != nil || string(got) != string(want) {
				t.Errorf("%s %+v:\ngot  %s (%v)\nwant %s (%v) of %s", what, mode, got, gerr, want, werr, data)
			}
		}
		if _, err := agree(t, what, v); err != nil {
			t.Errorf("%s: %v", what, err)
		}
	}

	exact := map[string]struct {
		value any
		want  string
	}{
		"number":             {json.Number("42"), `42`},
		"number in a struct": {struct{ N json.Number }{"-0.5"}, `{"N":-0.5}`},
		"nil in an any":      {struct{ A, B any }{[]any(nil), map[string]any(nil)}, `{"A":null,"B":null}`},
		"omitzero": {struct {
			A any `json:"a,omitzero"`
			B any `json:"b,omitzero"`
		}{nilTime, time.Time{}}, `{"a":null,"b":"0001-01-01T00:00:00Z"}`},
		"tagged embedded": {struct {
			hiddenAny `json:"h"`
		}{hiddenAny{1}}, `{"h":{"X":1}}`},
		"embedded":              {struct{ hiddenAny }{hiddenAny{1}}, `{"X":1}`},
		"pointer marshaler":     {&struct{ M ptrMarshaler }{}, `{"M":"marshaled"}`},
		"pointer marshaler val": {struct{ M ptrMarshaler }{}, `{"M":{"V":null}}`},
		"pointer text":          {&[]ptrTextMarshaler{{2}}, `["text\/xx"]`},
		"string option": {struct {
			M valueMarshaler `json:"m,string"`
		}{}, `{"m":"vm"}`},
		"string option int": {struct {
			N int `json:"n,string"`
		}{5}, `{"n":"5"}`},
		// Not the two "k" members encoding/json writes: a typed container is written as the value it
		// decodes to, and a decoded object holds a key once (as a typed container does in the
		// parent), so TextMarshaler keys that write alike collapse; this is parity of the decoded
		// value, not of duplicate keys on the wire.
		"duplicate keys":        {map[textKey]int{{1, 2}: 1, {3, 4}: 1}, `{"k":1}`},
		"nil Writable slice":    {nilSliceWritable(nil), `"written"`},
		"nil Writable map":      {nilMapWritable(nil), `"written map"`},
		"nil Writable in a any": {[]any{nilSliceWritable(nil), nilMapWritable(nil), (*ptrWritable)(nil)}, `["written","written map",null]`},
		"nil marshaler":         {nilSliceMarshaler(nil), `"marshaled"`},
		"recursive":             {recursiveSlice{nil, {}, {nil}}, `[null,[],[null]]`},
	}
	for what, c := range exact {
		got, err := Encode(c.value, false, true)
		if err != nil || string(got) != c.want {
			t.Errorf("%s: %s, %v; want %s", what, got, err, c.want)
		}
		tape := NewTape(0, 0, 0)
		tape.Writer().Any(c.value)
		if recorded, err := Encode(tape, false, true); err != nil || string(recorded) != c.want {
			t.Errorf("%s: tape: %s, %v; want %s", what, recorded, err, c.want)
		}
	}

	// What encoding/json refuses is refused, never written as null or empty: a number that isn't
	// one, a key that isn't text, a value that holds itself, nesting past what it reads back.
	var cyclic recursiveSlice = recursiveSlice{nil}
	cyclic[0] = cyclic
	var cyclicAny anySlice = anySlice{nil}
	cyclicAny[0] = cyclicAny
	cyclicStruct := &chain{}
	cyclicStruct.Next = cyclicStruct
	var long *chain
	for range 10001 {
		long = &chain{long}
	}
	for what, v := range map[string]any{
		"invalid number":        json.Number("abc"),
		"invalid number nested": struct{ N json.Number }{"1e"},
		"array keys":            map[[2]int]any{{1, 2}: 1},
		"array keys of ints":    map[[2]int]int{{1, 2}: 1},
		"function":              struct{ F func() }{func() {}},
		"channel":               []any{make(chan int)},
		"cyclic slice":          cyclic,
		"cyclic any slice":      cyclicAny,
		"cyclic struct":         cyclicStruct,
		"nested past a decode":  long,
		"NaN in a struct":       struct{ F float64 }{math.NaN()},
		"Inf in an any":         struct{ A any }{math.Inf(-1)},
	} {
		out, err := agree(t, what, v)
		if err == nil || out != nil {
			t.Errorf("%s: %s, %v", what, out, err)
		}
	}
	if _, err := Encode(cyclicAny, false, true); !errors.Is(err, ErrTooDeep) {
		t.Errorf("a slice that holds itself: %v", err)
	}
	if _, err := Encode(map[[2]int]*Tape{{1, 2}: goodTape("x")}, false, true); err == nil {
		t.Errorf("array keys of tapes")
	}
}

// A scalar is as written whether the encoding switches on its type or takes it by reflection,
// and however deep it is: int(1) and int8(1) at the bottom of 10,000 arrays write alike.
func TestScalarsAreWrittenAlikeAtAnyDepth(t *testing.T) {
	for _, depth := range []int{1, 100, 10000, 50000} {
		var want []byte
		for i, leaf := range []any{1, int8(1), int64(1), uint(1), 1.0, float64(1), json.Number("1")} {
			var v any = leaf
			for range depth {
				v = []any{v}
			}
			got, err := Encode(v, false, true)
			if err != nil {
				t.Fatalf("depth %d %T: %v", depth, leaf, err)
			}
			if i == 0 {
				want = got
			} else if string(got) != string(want) {
				t.Errorf("depth %d %T: %.20s…", depth, leaf, got)
			}
			tape := NewTape(0, 0, 0)
			tape.Writer().Any(v)
			if recorded, err := Encode(tape, false, true); err != nil || string(recorded) != string(want) {
				t.Errorf("depth %d %T: tape: %v", depth, leaf, err)
			}
		}
	}
	// Typed containers count too, as what encoding/json reads back.
	for _, depth := range []int{100, 5000} {
		var v any = int8(1)
		for range depth {
			v = []any{v}
		}
		typed := struct{ V any }{v}
		got, err := Encode(typed, false, true)
		want := `{"V":` + strings.Repeat("[", depth) + "1" + strings.Repeat("]", depth) + "}"
		if err != nil || string(got) != want {
			t.Errorf("typed depth %d: %v", depth, err)
		}
	}
}

// A value of a recursive type is written as deep as it is, and a value that holds itself is found,
// rather than overflowing the stack.
func TestRecursiveTypesEnd(t *testing.T) {
	var s recursiveSlice
	for range 100 {
		s = recursiveSlice{s}
	}
	if got, err := Encode(s, false, true); err != nil || string(got) != strings.Repeat("[", 100)+"null"+strings.Repeat("]", 100) {
		t.Errorf("%.40s, %v", got, err)
	}
	// Held in an interface, to be looked at in the value, not just the type.
	cyclic := anySlice{nil}
	cyclic[0] = cyclic
	type holder struct {
		Self *holder
		V    any
	}
	h := &holder{}
	h.Self, h.V = h, 1
	shared := &holder{V: 2}
	for what, v := range map[string]any{
		"slice":       cyclic,
		"in a struct": struct{ V any }{cyclic},
		"pointer":     h,
	} {
		try(t, what, func() {
			if got, err := Encode(v, false, true); err == nil || got != nil {
				t.Errorf("%s: %s, %v", what, got, err)
			}
		})
	}
	// What is shared, not held by itself, is written as often as it is held.
	if got, err := Encode(struct{ A, B *holder }{shared, shared}, false, true); err != nil || string(got) != `{"A":{"Self":null,"V":2},"B":{"Self":null,"V":2}}` {
		t.Errorf("shared: %s, %v", got, err)
	}
}

// An encoding that has failed writes no more: not a comma, key, bracket or value, from the
// generic form, a Writer or a tape's playback, whatever follows; and the first failure is kept.
func TestNothingIsWrittenAfterAFailure(t *testing.T) {
	bad := badTape()
	for _, size := range []int{16, 2048} {
		items := make([]any, size)
		for i := range items {
			items[i] = "item"
		}
		items[0] = bad
		e := &encoder{}
		e.value(items, 0)
		if _, ok := e.err.(NonFinite); !ok || e.buf.String() != "[" {
			t.Errorf("%d: %q, %v", size, e.buf.String(), e.err)
		}
		members := map[string]any{"a": bad}
		for i := range size {
			members["b"+strings.Repeat("x", i%5)+string(rune('A'+i%26))+strings.Repeat("y", i/26)] = "member"
		}
		e = &encoder{}
		e.value(members, 0)
		if _, ok := e.err.(NonFinite); !ok || e.buf.String() != `{"a":` {
			t.Errorf("%d: map: %q, %v", size, e.buf.String(), e.err)
		}
		tape := NewTape(0, 0, 0)
		tape.Writer().Any(items)
		if _, ok := tape.Err().(NonFinite); !ok || len(tape.kinds) != 1 {
			t.Errorf("%d: tape: %d tokens, %v", size, len(tape.kinds), tape.Err())
		}
		tape = NewTape(0, 0, 0)
		tape.Writer().Any(members)
		if _, ok := tape.Err().(NonFinite); !ok || len(tape.kinds) != 2 {
			t.Errorf("%d: tape of a map: %d tokens, %v", size, len(tape.kinds), tape.Err())
		}
	}
	// Written the same in a few steps whether 16 or 2,048 follow the failure.
	cost := func(size int) time.Duration {
		items := make([]any, size)
		for i := range items {
			items[i] = 1.0
		}
		items[0] = bad
		best := time.Hour
		for range 5 {
			start := time.Now()
			for range 2000 {
				e := &encoder{}
				e.value(items, 0)
			}
			best = min(best, time.Since(start))
		}
		return best
	}
	if small, large := cost(16), cost(2048); large > 8*small {
		t.Errorf("a failure at the start of 2,048 items took %v, of 16 %v", large, small)
	}

	// A Writer that has failed writes nothing at all, in every layout.
	for _, mode := range modes {
		e := &encoder{pretty: mode.pretty, escapeSlash: mode.slashes}
		w := &Writer{e: e}
		w.BeginArray()
		w.Number(math.NaN())
		written := e.buf.String()
		w.Number(1)
		w.String("a")
		w.Key("k")
		w.BeginObject()
		w.EndObject()
		w.BeginArray()
		w.EndArray()
		w.Any([]any{1.0})
		w.EndArray()
		bad.WriteJSON(w)
		if e.buf.String() != written || e.err == nil || e.err.(NonFinite).Debug() != (NonFinite{math.NaN()}).Debug() {
			t.Errorf("%+v: %q then %q, %v", mode, written, e.buf.String(), e.err)
		}
	}

	// The first failure is the one reported, not displaced by a later one.
	first := badTapeOf(math.NaN())
	second := badTapeOf(math.Inf(1))
	for what, v := range map[string]any{
		"slice": []any{first, second},
		"map":   map[string]any{"a": first, "b": second},
		"deep":  []any{[]any{map[string]any{"k": first}}, second},
	} {
		_, err := Encode(v, false, true)
		if nf, ok := err.(NonFinite); !ok || nf.Debug() != (NonFinite{math.NaN()}).Debug() {
			t.Errorf("%s: %v", what, err)
		}
		tape := NewTape(0, 0, 0)
		tape.Writer().Any(v)
		if nf, ok := tape.Err().(NonFinite); !ok || nf.Debug() != (NonFinite{math.NaN()}).Debug() {
			t.Errorf("%s: tape: %v", what, tape.Err())
		}
	}
	long := strings.Repeat("x", 100)
	if _, err := EncodeWithin([]any{long, math.NaN()}, false, true, 50); err != ErrTooLarge {
		t.Errorf("a limit then a NaN: %v", err)
	}
	if _, err := EncodeWithin([]any{math.NaN(), long}, false, true, 50); err == ErrTooLarge || err == nil {
		t.Errorf("a NaN then a limit: %v", err)
	}
	if _, err := Encode(struct{ V *Tape }{badTape()}, false, true); !errors.Is(err, ErrUnsupportedWritableContainer) {
		t.Errorf("a container refused is not displaced: %v", err)
	}
}

// A tape of numbers alone stops at the encoding's limit, not after replaying them all: no more is
// written than fits, nor a comma after the number that didn't.
func TestNumberTapePlaybackStopsAtTheLimit(t *testing.T) {
	tape := NewTape(0, 0, 0)
	w := tape.Writer()
	w.BeginArray()
	for i := range 5000 {
		w.Number(float64(i) + 0.5)
	}
	w.EndArray()
	for _, mode := range modes {
		e := &encoder{pretty: mode.pretty, escapeSlash: mode.slashes, limit: 40}
		tape.WriteJSON(&Writer{e: e})
		if e.err != ErrTooLarge || e.buf.Len() > 60 {
			t.Errorf("%+v: %d bytes written, %v", mode, e.buf.Len(), e.err)
		}
		if got, err := EncodeWithin(tape, mode.pretty, mode.slashes, 40); err != ErrTooLarge || got != nil {
			t.Errorf("%+v: %q, %v", mode, got, err)
		}
		if got, err := EncodeWithin(tape, mode.pretty, mode.slashes, 1<<20); err != nil || len(got) < 5000 {
			t.Errorf("%+v: within room: %d bytes, %v", mode, len(got), err)
		}
		// A number that doesn't fit is not written, nor a comma before it.
		e = &encoder{pretty: mode.pretty, escapeSlash: mode.slashes, limit: 4}
		ew := &Writer{e: e}
		ew.BeginArray()
		ew.Number(1)
		ew.Number(123456.5)
		if e.err != ErrTooLarge || strings.ContainsAny(e.buf.String(), "23456") {
			t.Errorf("%+v: %q, %v", mode, e.buf.String(), e.err)
		}
	}
	generic := make([]any, 5000)
	for i := range generic {
		generic[i] = float64(i) + 0.5
	}
	if got, err := EncodeWithin(generic, false, true, 40); err != ErrTooLarge || got != nil {
		t.Errorf("generic: %q, %v", got, err)
	}
	e := &encoder{limit: 40}
	e.value(generic, 0)
	if e.buf.Len() > 40 {
		t.Errorf("generic: %d bytes written past a limit of 40", e.buf.Len())
	}
}

// eachPath hands check what each way a value reaches the encoding gives: Encode and EncodeWithin
// in each layout, a Writer inside a Writable, a tape recorded and played back, and EncodeCompact
// with and without a Writer around the value.
func eachPath(t *testing.T, what string, v any, check func(path string, out []byte, err error)) {
	t.Helper()
	try(t, what, func() {
		for _, mode := range modes {
			out, err := Encode(v, mode.pretty, mode.slashes)
			check("encode", out, err)
			out, err = EncodeWithin(v, mode.pretty, mode.slashes, 1<<20)
			check("within", out, err)
			out, err = Encode(writes(func(w *Writer) { w.BeginArray(); w.Any(v); w.EndArray() }), mode.pretty, mode.slashes)
			check("writable", out, err)
			tape := NewTape(0, 0, 0)
			tape.Writer().Any(v)
			check("recording", nil, tape.Err())
			out, err = Encode(tape, mode.pretty, mode.slashes)
			check("playback", out, err)
		}
		out, err := EncodeCompact(func(w *Writer) { w.Any(v) })
		check("compact", out, err)
		out, err = EncodeCompact(func(w *Writer) { w.BeginObject(); w.Key("k"); w.Any(v); w.EndObject() })
		check("compact writer", out, err)
	})
}

// A value that holds itself fails with ErrTooDeep, whether the generic form or a typed value
// holds it, rather than ends the process, by every path; and what is nested deeper than any
// cycle check is, but is shared rather than held by itself, is written as often as it is held.
func TestCyclesAreTooDeepAlike(t *testing.T) {
	loopArray := []any{nil}
	loopArray[0] = loopArray
	loopMap := map[string]any{}
	loopMap["self"] = loopMap
	pingMap := map[string]any{}
	pong := []any{1.0, pingMap}
	pingMap["pong"] = pong
	var loopTyped recursiveSlice = recursiveSlice{nil}
	loopTyped[0] = loopTyped
	loopChain := &chain{}
	loopChain.Next = loopChain
	loopHolder := &struct {
		Self *struct{}
		V    any
	}{}
	loopHolder.V = loopArray
	for what, v := range map[string]any{
		"array":             loopArray,
		"map":               loopMap,
		"map and array":     pingMap,
		"in an array":       []any{"x", loopMap},
		"in a map":          map[string]any{"a": 1.0, "z": loopArray},
		"typed slice":       loopTyped,
		"typed pointer":     loopChain,
		"generic in typed":  loopHolder,
		"typed in generic":  []any{loopChain},
		"typed in a typed":  []*chain{loopChain},
		"past what decodes": nestedChain(10001),
	} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			// Written as it is met, the indents of 10,001 pretty levels pass a limit of 1 MiB
			// before the depth does: the limit is the failure met first.
			if what == "past what decodes" && path == "within" && err == ErrTooLarge {
				return
			}
			if !errors.Is(err, ErrTooDeep) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
	shared := []any{1.0}
	var deep any = []any{shared, shared, map[string]any{"a": shared}}
	for range 300 {
		deep = []any{deep}
	}
	eachPath(t, "shared", deep, func(path string, out []byte, err error) {
		if err != nil || path != "recording" && strings.Count(string(out), "1") < 3 {
			t.Errorf("shared: %s: %.30s, %v", path, out, err)
		}
	})
}

func nestedChain(n int) *chain {
	var c *chain
	for range n {
		c = &chain{c}
	}
	return c
}

// marshalWritable is a Writable that is also a json.Marshaler.
type marshalWritable struct{}

func (marshalWritable) WriteJSON(w *Writer)          { w.String("writable") }
func (marshalWritable) MarshalJSON() ([]byte, error) { return []byte(`"marshaled"`), nil }

// textWritable is a Writable that is also an encoding.TextMarshaler.
type textWritable struct{}

func (textWritable) WriteJSON(w *Writer)          { w.String("writable") }
func (textWritable) MarshalText() ([]byte, error) { return []byte("text"), nil }

// bothByPointer is a Writable and a json.Marshaler by a pointer to it.
type bothByPointer struct{ N int }

func (*bothByPointer) WriteJSON(w *Writer)          { w.String("writable") }
func (*bothByPointer) MarshalJSON() ([]byte, error) { return []byte(`"marshaled"`), nil }

// writableKey is a string that is a Writable.
type writableKey string

func (writableKey) WriteJSON(w *Writer) { w.String("writable") }

// textWritableKey is a string that is a Writable and writes as text.
type textWritableKey string

func (textWritableKey) WriteJSON(w *Writer)            { w.String("writable") }
func (k textWritableKey) MarshalText() ([]byte, error) { return []byte(k), nil }

// A typed container holds a Writable when one is in it, not when its type could: empty and nil
// containers of Writables are written as encoding/json writes them, and one that is there is
// refused, wherever it is: held by an interface that is a marshaler, by an addressable value
// whose pointer is a marshaler, or as a map's key.
func TestOnlyAWritableInAValueRefusesTheContainer(t *testing.T) {
	var nilTape *Tape
	for what, c := range map[string]struct {
		value any
		want  string
	}{
		"nil slice":            {[]*Tape(nil), `null`},
		"empty slice":          {[]*Tape{}, `[]`},
		"empty array":          {[0]*Tape{}, `[]`},
		"nil map":              {map[string]*Tape(nil), `null`},
		"empty map":            {map[string]*Tape{}, `{}`},
		"empty map of writers": {map[writableKey]int{}, `{}`},
		"nested empty":         {[]map[string][]*Tape{{}, {"a": {}}, {"b": nil}}, `[{},{"a":[]},{"b":null}]`},
		"nil pointer":          {(*struct{ V *Tape })(nil), `null`},
		"nil pointers":         {[]*struct{ V *Tape }{nil}, `[null]`},
		"nil interface":        {struct{ V Writable }{}, `{"V":null}`},
		"nil marshaler":        {struct{ M json.Marshaler }{}, `{"M":null}`},
		"empty in a struct":    {struct{ V []*Tape }{}, `{"V":null}`},
		"empty in an any":      {struct{ V any }{[]*Tape{}}, `{"V":[]}`},
	} {
		eachPath(t, what, c.value, func(path string, out []byte, err error) {
			if err != nil {
				t.Errorf("%s: %s: %v", what, path, err)
				return
			}
		})
		compact, err := Encode(c.value, false, true)
		if err != nil || string(compact) != c.want {
			t.Errorf("%s: %s, %v; want %s", what, compact, err, c.want)
		}
	}
	for what, v := range map[string]any{
		"nil tape in a slice":            []*Tape{nilTape},
		"nil tape in a map":              map[string]*Tape{"a": nilTape},
		"nil tape in an array":           [1]*Tape{},
		"nil tape in a struct":           struct{ V *Tape }{},
		"marshaler interface":            struct{ M json.Marshaler }{marshalWritable{}},
		"marshaler interface in slice":   []json.Marshaler{marshalWritable{}},
		"marshaler interface in map":     map[string]json.Marshaler{"a": marshalWritable{}},
		"text marshaler interface":       struct{ M encoding.TextMarshaler }{textWritable{}},
		"text marshaler interface slice": []encoding.TextMarshaler{textWritable{}},
		"by pointer in a struct":         &struct{ M bothByPointer }{},
		"by pointer in a slice":          []bothByPointer{{}},
		"by pointer by value":            struct{ M bothByPointer }{},
		"by pointer held":                []*bothByPointer{{}},
		"by pointer in an interface":     struct{ M json.Marshaler }{&bothByPointer{}},
		"writable key":                   map[writableKey]int{"a": 1},
		"writable key of a struct":       struct{ M map[writableKey]int }{map[writableKey]int{"a": 1}},
		"text writable key":              map[textWritableKey]int{"a": 1},
		"writable key and a nil":         map[writableKey]*Tape{"a": nil},
		"writable in a marshaler any":    struct{ V any }{[]any{marshalWritable{}}},
		"writable key in an interface":   map[encoding.TextMarshaler]int{textWritable{}: 1},
	} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if !errors.Is(err, ErrUnsupportedWritableContainer) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
}

// Nothing is written once an encoding has failed: not the bracket that closes a container whose
// last element failed, nor the colon after a key that didn't fit.
func TestNothingIsWrittenAfterTheLastElementFails(t *testing.T) {
	for _, mode := range modes {
		for what, c := range map[string]struct {
			value any
			limit int
			want  error
			stop  string
		}{
			"array":    {[]any{1.0, math.NaN()}, 0, nil, `[1,`},
			"object":   {map[string]any{"a": 1.0, "b": math.Inf(1)}, 0, nil, `{"a":1,"b":`},
			"tape":     {[]any{1.0, badTape()}, 0, nil, `[1,`},
			"long key": {map[string]any{"a": 1.0, "b" + strings.Repeat("x", 20): 2.0}, 14, ErrTooLarge, `{"a":1`},
		} {
			e := &encoder{pretty: mode.pretty, escapeSlash: mode.slashes, limit: c.limit}
			e.value(c.value, 0)
			if _, ok := e.err.(NonFinite); c.want == nil && !ok || c.want != nil && e.err != c.want {
				t.Errorf("%s %+v: %v, want %v", what, mode, e.err, c.want)
			}
			// Layout aside, what was written is what came before the failure, and no more.
			if got := strings.NewReplacer("\n", "", " ", "").Replace(e.buf.String()); got != c.stop {
				t.Errorf("%s %+v: wrote %q, want %q", what, mode, got, c.stop)
			}
		}
	}
}

// A byte is checked against the limit before it is written, and before the value it leads to is
// looked at: a limit that is too small for the structure fails with ErrTooLarge, not with what
// the value is, a Writable isn't asked to write, and a map's keys aren't sorted. At every limit
// from 1 on, the encoding is the whole of the output or ErrTooLarge, having written no more than
// the limit, by Encode, a Writer and a tape's playback.
func TestStructuralBytesAreWithinTheLimitBeforeTheValueIsLooked(t *testing.T) {
	if _, err := EncodeWithin(map[string]any{"a": math.NaN()}, false, true, 4); err != ErrTooLarge {
		t.Errorf("a NaN after a prefix that doesn't fit: %v", err)
	}
	if _, err := EncodeWithin(map[string]any{"a": math.NaN()}, false, true, 5); err != ErrTooLarge {
		t.Errorf("a NaN after a prefix with no room for a value: %v", err)
	}
	if _, err := EncodeWithin(map[string]any{"a": math.NaN()}, false, true, 6); !errors.As(err, new(NonFinite)) {
		t.Errorf("a NaN that is looked at: %v", err)
	}
	called := false
	callback := writes(func(w *Writer) { called = true; w.String("x") })
	for _, v := range []any{map[string]any{"a": callback}, []any{1.0, callback}} {
		called = false
		if _, err := EncodeWithin(v, false, true, 3); err != ErrTooLarge || called {
			t.Errorf("%v: a Writable asked to write past the limit: %v, %v", v, called, err)
		}
	}
	keys := map[string]any{}
	for i := range 1000 {
		keys[strings.Repeat("k", i%7)+string(rune('a'+i%26))+strings.Repeat("z", i/26)] = 1.0
	}
	e := &encoder{limit: 3}
	e.value(keys, 0)
	if e.err != ErrTooLarge || e.buf.Len() != 0 || e.keysUsed != 0 || len(e.keys) != 0 {
		t.Errorf("keys collected before the limit was looked at: %v, %q, %d keys", e.err, e.buf.String(), e.keysUsed)
	}

	value := func() any {
		return map[string]any{
			"a": []any{1.0, "two/", nil, true, false, map[string]any{}, []any{}},
			"b": map[string]any{"c": []any{map[string]any{"d": 12345.5}}, "e": ""},
			"f": []any{[]any{[]any{"x"}}},
		}
	}
	writer := writes(func(w *Writer) {
		w.BeginObject()
		w.Key("a")
		w.BeginArray()
		w.Number(1)
		w.String("two/")
		w.Any(nil)
		w.Any(true)
		w.Any(false)
		w.BeginObject()
		w.EndObject()
		w.BeginArray()
		w.EndArray()
		w.EndArray()
		w.Key("b")
		w.Any(map[string]any{"c": []any{map[string]any{"d": 12345.5}}, "e": ""})
		w.Key("f")
		w.Any([]any{[]any{[]any{"x"}}})
		w.EndObject()
	})
	recorded := NewTape(0, 0, 0)
	recorded.Writer().Any(value())
	for _, mode := range modes {
		whole, err := Encode(value(), mode.pretty, mode.slashes)
		if err != nil {
			t.Fatal(err)
		}
		for what, v := range map[string]any{"generic": value(), "writer": writer, "tape": recorded} {
			if what != "tape" {
				if got, err := Encode(v, mode.pretty, mode.slashes); err != nil || string(got) != string(whole) {
					t.Fatalf("%s %+v: %s, %v", what, mode, got, err)
				}
			}
			for limit := 1; limit <= len(whole)+1; limit++ {
				e := &encoder{pretty: mode.pretty, escapeSlash: mode.slashes, limit: limit}
				e.value(v, 0)
				if limit >= len(whole) {
					if e.err != nil || e.buf.String() != string(whole) {
						t.Fatalf("%s %+v limit %d: %q, %v", what, mode, limit, e.buf.String(), e.err)
					}
					continue
				}
				if e.err != ErrTooLarge || e.buf.Len() > limit {
					t.Fatalf("%s %+v limit %d: %d bytes written, %v", what, mode, limit, e.buf.Len(), e.err)
				}
				if got, err := EncodeWithin(v, mode.pretty, mode.slashes, limit); err != ErrTooLarge || got != nil {
					t.Fatalf("%s %+v limit %d: %s, %v", what, mode, limit, got, err)
				}
			}
		}
	}
}

// embeddedA and embeddedB are structs with a MarshalJSON each; a struct that embeds both has
// neither promoted (they are ambiguous), so encoding/json writes the fields of both, not what
// they marshal.
type embeddedA struct{ Payload *Tape }

func (embeddedA) MarshalJSON() ([]byte, error) { return []byte(`"a"`), nil }

type embeddedB struct{ N int }

func (embeddedB) MarshalJSON() ([]byte, error) { return []byte(`"b"`), nil }

// tapeHolder is a plain struct with a tape in it.
type tapeHolder struct{ Payload *Tape }

// otherHolder has the field of tapeHolder's name, of another type.
type otherHolder struct{ Payload int }

// Which Writable is in a struct is as encoding/json has the fields of the structs embedded in it:
// an ambiguous pair of embedded marshalers is looked through, a field a shallower one, or a tag,
// hides is not looked at, one that two hide each other with is not written, and a marshaler that
// is the struct's own is not looked into.
func TestEmbeddedStructsAreLookedThroughAsEncodingJSONDoes(t *testing.T) {
	for what, v := range map[string]any{
		"ambiguous marshalers": struct {
			embeddedA
			embeddedB
		}{embeddedA{goodTape("x")}, embeddedB{}},
		"ambiguous by pointer": &struct {
			*embeddedA
			embeddedB
		}{&embeddedA{goodTape("x")}, embeddedB{}},
		"ambiguous, no tape yet": struct {
			embeddedA
			embeddedB
		}{},
		"ambiguous, in a slice": []struct {
			embeddedA
			embeddedB
		}{{}},
		"not hidden": struct {
			tapeHolder
			Other int
		}{tapeHolder{goodTape("x")}, 7},
	} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if !errors.Is(err, ErrUnsupportedWritableContainer) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
	for what, c := range map[string]struct {
		value any
		want  string
	}{
		"hidden by a field": {struct {
			tapeHolder
			Payload int
		}{tapeHolder{goodTape("x")}, 7}, `{"Payload":7}`},
		"hidden by a tag": {struct {
			tapeHolder
			Other int `json:"Payload"`
		}{tapeHolder{goodTape("x")}, 7}, `{"Payload":7}`},
		"hidden by a deeper marshaler": {struct {
			embeddedA
			Payload int
			N       int
		}{embeddedA{goodTape("x")}, 7, 1}, `"a"`},
		"each hiding the other": {struct {
			tapeHolder
			otherHolder
		}{tapeHolder{goodTape("x")}, otherHolder{7}}, `{}`},
		"a marshaler that is the struct's": {struct{ embeddedA }{embeddedA{goodTape("x")}}, `"a"`},
		"nil embedded pointer": {struct {
			*tapeHolder
			N int
		}{nil, 1}, `{"N":1}`},
	} {
		eachPath(t, what, c.value, func(path string, out []byte, err error) {
			if err != nil {
				t.Errorf("%s: %s: %v", what, path, err)
			}
		})
		if got, err := Encode(c.value, false, true); err != nil || string(got) != c.want {
			t.Errorf("%s: %s, %v; want %s", what, got, err, c.want)
		}
	}
}

// A cycle that runs through a Writable is as deep recorded on a tape as written directly: what
// the Writable writes is written at the depth it is called at.
func TestCyclesThroughWritablesAreTooDeepAlike(t *testing.T) {
	var loop []any
	again := writes(func(w *Writer) { w.Any(loop) })
	loop = []any{again}
	var members map[string]any
	back := writes(func(w *Writer) { w.BeginArray(); w.Any(members); w.EndArray() })
	members = map[string]any{"k": back}
	for what, v := range map[string]any{"array": loop, "map": members, "in an array": []any{1.0, loop}} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if !errors.Is(err, ErrTooDeep) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
	// Not a cycle: the same array written twice, not inside itself.
	once := writes(func(w *Writer) { w.Any(loop[:0]) })
	eachPath(t, "twice", []any{once, once}, func(path string, out []byte, err error) {
		if err != nil {
			t.Errorf("twice: %s: %v", path, err)
		}
	})
}

// counted is a marshaler that counts the times it is called.
var marshaled int

type countedValue struct{ N int }

func (countedValue) MarshalJSON() ([]byte, error) { marshaled++; return []byte(`1`), nil }

type countedKey struct{ N int }

func (countedKey) MarshalText() ([]byte, error) { marshaled++; return []byte("k"), nil }

// A typed value is as bounded as the generic form it becomes: what it has to write is within the
// limit before a marshaler is called or a number looked at, and at every limit it is written or
// fails as that form does.
func TestTypedValuesAreWithinTheLimitBeforeTheyAreLookedAt(t *testing.T) {
	nan := math.NaN()
	// Like the generic form, where a NaN is looked at only once what comes before it fits.
	for _, mode := range modes {
		for what, c := range map[string][2]any{
			"map":    {map[string]float64{"a": nan}, map[string]any{"a": nan}},
			"struct": {struct{ A float64 }{nan}, map[string]any{"A": nan}},
			"slice":  {[]float64{nan}, []any{nan}},
			"deep":   {struct{ M map[string][]float64 }{map[string][]float64{"a": {nan}}}, map[string]any{"M": map[string]any{"a": []any{nan}}}},
			"two":    {[]map[string]float64{{"a": nan}, {"b": nan}}, []any{map[string]any{"a": nan}, map[string]any{"b": nan}}},
		} {
			for limit := 1; limit <= 14; limit++ {
				_, gerr := EncodeWithin(c[0], mode.pretty, mode.slashes, limit)
				_, werr := EncodeWithin(c[1], mode.pretty, mode.slashes, limit)
				if reflect.TypeOf(gerr) != reflect.TypeOf(werr) || (gerr == ErrTooLarge) != (werr == ErrTooLarge) {
					t.Errorf("%s %+v limit %d: %v; the generic form: %v", what, mode, limit, gerr, werr)
				}
			}
		}
	}
	if _, err := EncodeWithin(map[string]float64{"a": nan}, false, true, 4); err != ErrTooLarge {
		t.Errorf("a NaN after a prefix that doesn't fit: %v", err)
	}
	for what, v := range map[string]any{
		"key":            map[countedKey]int{{1}: 1},
		"field":          struct{ F countedValue }{},
		"element":        []countedValue{{}},
		"pointer":        &struct{ F *countedValue }{&countedValue{}},
		"in an any":      []any{struct{ F countedValue }{}},
		"deep":           map[string][]struct{ F countedValue }{"a": {{}}},
		"in an embedded": struct{ embeddedA }{},
	} {
		marshaled = 0
		if _, err := EncodeWithin(v, false, true, 1); err != ErrTooLarge || marshaled != 0 {
			t.Errorf("%s: %d calls at a limit of 1: %v", what, marshaled, err)
		}
		marshaled = 0
		if _, err := EncodeWithin(v, false, true, 1<<10); err != nil && !errors.Is(err, ErrUnsupportedWritableContainer) || marshaled == 0 && what != "in an embedded" {
			t.Errorf("%s: %d calls, %v with room", what, marshaled, err)
		}
	}
	// Whatever the limit, a typed value without a NaN or a refusal is written or fails as the
	// generic form of what it writes: never refused for what it could have been.
	type withOmitted struct {
		A int     `json:"a,omitempty"`
		B *string `json:"b,omitempty"`
		C []int   `json:"c,omitzero"`
	}
	for what, v := range map[string]any{
		"all omitted":    withOmitted{},
		"some omitted":   withOmitted{A: 1},
		"nested omitted": []withOmitted{{}, {A: 2}},
		"nil embedded": struct {
			*tapeHolder
			N int
		}{nil, 1},
		"empty":         []int{},
		"empty map":     map[string]int{},
		"nil map":       map[string]int(nil),
		"bytes":         []byte("hello"),
		"nil pointer":   (*int)(nil),
		"keys":          map[string][]int{"": nil, "long key/": {1, 2}},
		"int keys":      map[int]bool{1: true, 22: false},
		"text keys":     map[textKey]int{{1, 2}: 1, {3, 4}: 1},
		"marshalers":    []countedValue{{}, {}},
		"struct in any": []any{struct{ S string }{"a/b"}},
		"number":        []json.Number{"1.5"},
		"time":          []time.Time{{}},
		"shared":        struct{ A, B []int }{[]int{1}, []int{1}},
	} {
		for _, mode := range modes {
			whole, err := Encode(v, mode.pretty, mode.slashes)
			if err != nil {
				t.Fatalf("%s: %v", what, err)
			}
			var asAny any
			if err := json.Unmarshal(whole, &asAny); err != nil {
				t.Fatalf("%s: %v", what, err)
			}
			for limit := 1; limit <= len(whole)+1; limit++ {
				got, gerr := EncodeWithin(v, mode.pretty, mode.slashes, limit)
				want, werr := EncodeWithin(asAny, mode.pretty, mode.slashes, limit)
				if string(got) != string(want) || gerr != werr {
					t.Fatalf("%s %+v limit %d: %s, %v; the generic form: %s, %v", what, mode, limit, got, gerr, want, werr)
				}
			}
		}
	}
}

// A tape's value is written, or fails, by w.WriteJSON as by w.Any, at every limit: where there is
// no room for it (a comma and a byte) that is the failure, not what the tape holds.
func TestTapeWriteJSONFailsForRoomBeforeItsOwnFailure(t *testing.T) {
	for _, mode := range modes {
		for what, tape := range map[string]*Tape{"bad": badTape(), "good": goodTape("a/b"), "nil": nil} {
			for limit := 1; limit <= 20; limit++ {
				direct, derr := EncodeWithin(writes(func(w *Writer) { w.BeginArray(); w.Number(1); tape.WriteJSON(w); w.EndArray() }), mode.pretty, mode.slashes, limit)
				via, verr := EncodeWithin(writes(func(w *Writer) { w.BeginArray(); w.Number(1); w.Any(tape); w.EndArray() }), mode.pretty, mode.slashes, limit)
				if string(direct) != string(via) || reflect.TypeOf(derr) != reflect.TypeOf(verr) || (derr == ErrTooLarge) != (verr == ErrTooLarge) {
					t.Errorf("%s %+v limit %d: %s, %v; via Any: %s, %v", what, mode, limit, direct, derr, via, verr)
				}
				if what == "bad" && limit == 2 && derr != ErrTooLarge {
					t.Errorf("%+v: no room for a comma and a value: %v", mode, derr)
				}
			}
		}
	}
}

// A typed value fails where the generic form of what it writes fails, at every limit and in every
// layout: a NaN after what passes the limit is not looked at, nor a marshaler after it asked, so
// the failure is ErrTooLarge as it is for the generic form, and as many marshalers are called.
func TestTypedValuesFailWhereTheGenericFormDoes(t *testing.T) {
	nan := math.NaN()
	long := strings.Repeat("x", 30)
	for what, c := range map[string][2]func() any{
		"slice":           {func() any { return []float64{0, nan} }, func() any { return []any{0.0, nan} }},
		"escaped key":     {func() any { return map[string]float64{"\n": nan} }, func() any { return map[string]any{"\n": nan} }},
		"struct":          {func() any { return struct{ A, B float64 }{0, nan} }, func() any { return map[string]any{"A": 0.0, "B": nan} }},
		"named slice":     {func() any { return anySlice{long, nan} }, func() any { return []any{long, nan} }},
		"later entry":     {func() any { return map[string][]float64{"a": {1, 2}, "b": {nan}} }, func() any { return map[string]any{"a": []any{1.0, 2.0}, "b": []any{nan}} }},
		"marshalers":      {func() any { return []countedValue{{}, {}} }, func() any { return []any{countedValue{}, countedValue{}} }},
		"marshaler after": {func() any { return struct{ A, B any }{0.0, countedValue{}} }, func() any { return map[string]any{"A": 0.0, "B": countedValue{}} }},
		"marshaler and NaN": {func() any {
			return struct {
				A countedValue
				B float64
			}{B: nan}
		}, func() any { return map[string]any{"A": countedValue{}, "B": nan} }},
	} {
		for _, mode := range modes {
			for limit := 1; limit <= 60; limit++ {
				marshaled = 0
				got, gerr := EncodeWithin(c[0](), mode.pretty, mode.slashes, limit)
				typedCalls := marshaled
				marshaled = 0
				want, werr := EncodeWithin(c[1](), mode.pretty, mode.slashes, limit)
				if string(got) != string(want) || reflect.TypeOf(gerr) != reflect.TypeOf(werr) || (gerr == ErrTooLarge) != (werr == ErrTooLarge) {
					t.Errorf("%s %+v limit %d: %s, %v; the generic form: %s, %v", what, mode, limit, got, gerr, want, werr)
				}
				if typedCalls != marshaled {
					t.Errorf("%s %+v limit %d: %d marshalers called; the generic form: %d", what, mode, limit, typedCalls, marshaled)
				}
			}
		}
	}
	if _, err := EncodeWithin([]float64{0, nan}, false, true, 2); err != ErrTooLarge {
		t.Errorf("a NaN after a slice's first element filled the limit: %v", err)
	}
	if _, err := EncodeWithin(map[string]float64{"\n": nan}, false, true, 6); err != ErrTooLarge {
		t.Errorf("a NaN after a key whose escape doesn't fit: %v", err)
	}
	marshaled = 0
	if _, err := EncodeWithin(struct{ A, B any }{0.0, countedValue{}}, false, true, 7); err != ErrTooLarge || marshaled != 0 {
		t.Errorf("a marshaler after the limit: %d calls, %v", marshaled, err)
	}
}

// A typed map that can't open within the limit is refused before its entries are looked at: as
// little is done for 16,384 entries as for 8,192, at the top or inside another value.
func TestTypedMapsPastTheLimitAreNotLookedThrough(t *testing.T) {
	floats := func(n int) map[string]float64 {
		m := make(map[string]float64, n)
		for i := range n {
			m[strconv.Itoa(i)] = float64(i)
		}
		return m
	}
	keys := func(n int) map[countedKey]int {
		m := make(map[countedKey]int, n)
		for i := range n {
			m[countedKey{i}] = i
		}
		return m
	}
	for what, c := range map[string]struct {
		build func(n int) any
		limit int
	}{
		"floats":            {func(n int) any { return floats(n) }, 1},
		"floats in a slice": {func(n int) any { return []map[string]float64{floats(n)} }, 2},
		"floats in a field": {func(n int) any { return struct{ M map[string]float64 }{floats(n)} }, 6},
		"text keys":         {func(n int) any { return keys(n) }, 1},
	} {
		small, large := c.build(8192), c.build(16384)
		for _, mode := range modes {
			cost := func(v any) float64 {
				return testing.AllocsPerRun(20, func() {
					if _, err := EncodeWithin(v, mode.pretty, mode.slashes, c.limit); err != ErrTooLarge {
						t.Fatalf("%s %+v: %v", what, mode, err)
					}
				})
			}
			// A few at most, whatever the size (an encoder the pool let go among them), where
			// looking through the entries takes one or two each.
			if s, l := cost(small), cost(large); s > 4 || l > 4 {
				t.Errorf("%s %+v: %v allocations for 8,192 entries, %v for 16,384", what, mode, s, l)
			}
		}
		marshaled = 0
		if _, err := EncodeWithin(large, false, true, c.limit); err != ErrTooLarge || marshaled != 0 {
			t.Errorf("%s: %d keys marshaled, %v", what, marshaled, err)
		}
	}
}

// pairA and pairB are Writables a struct embeds; one that embeds both has neither's WriteJSON
// (they are ambiguous), so encoding/json writes their fields as its own.
type pairA struct{ X int }

func (pairA) WriteJSON(w *Writer) { w.String("a") }

type pairB struct{ Y int }

func (pairB) WriteJSON(w *Writer) { w.String("b") }

type writablePair struct {
	pairA
	pairB
}

// pairHolder embeds the pair by a pointer.
type pairHolder struct {
	*writablePair
	ID int
}

// Writables embedded behind a nil pointer are not there: the struct is written as encoding/json
// writes it, directly and recorded on a tape; once the pointer isn't nil, they are refused.
func TestWritablesEmbeddedBehindANilPointerAreNotThere(t *testing.T) {
	absent := pairHolder{nil, 7}
	if data, err := json.Marshal(absent); err != nil || string(data) != `{"ID":7}` {
		t.Fatalf("encoding/json: %s, %v", data, err)
	}
	eachPath(t, "nil", absent, func(path string, out []byte, err error) {
		if err != nil || out != nil && !strings.Contains(string(out), `"ID"`) {
			t.Errorf("nil: %s: %s, %v", path, out, err)
		}
	})
	if got, err := Encode(absent, false, true); err != nil || string(got) != `{"ID":7}` {
		t.Errorf("nil: %s, %v", got, err)
	}
	tape := NewTape(0, 0, 0)
	tape.Writer().Any(absent)
	if got, err := Encode(tape, false, true); tape.Err() != nil || err != nil || string(got) != `{"ID":7}` {
		t.Errorf("nil: tape: %s, %v, %v", got, err, tape.Err())
	}
	for what, v := range map[string]any{
		"there":               pairHolder{&writablePair{}, 7},
		"there, by a pointer": &pairHolder{&writablePair{}, 7},
		"there, in a slice":   []pairHolder{{nil, 1}, {&writablePair{}, 2}},
	} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if !errors.Is(err, ErrUnsupportedWritableContainer) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
}

// writableNode is a Writable by its pointer that writes the next node with w.Any, inside an
// array when open. nesting counts the nodes writing, one inside another, and deepest the most
// there were; past a guard a node writes no more, so that a cycle that is not found fails the
// test rather than overflows the stack.
type writableNode struct {
	Next             *writableNode
	Open             bool
	nesting, deepest *int
}

func (n *writableNode) WriteJSON(w *Writer) {
	*n.nesting++
	defer func() { *n.nesting-- }()
	*n.deepest = max(*n.deepest, *n.nesting)
	if *n.nesting > 10000 {
		w.String("unguarded")
		return
	}
	if n.Open {
		w.BeginArray()
	}
	w.Any(n.Next)
	if n.Open {
		w.EndArray()
	}
}

// Writables that write one another round a cycle fail with ErrTooDeep, by every path, even when
// they nest no deeper as they go round and no array or map of the generic form is on the way:
// found once trackAfter of them write one inside another, on the next lap.
func TestCyclesOfWritablePointersAreTooDeep(t *testing.T) {
	var nesting, deepest int
	cycle := func(n int, open bool) *writableNode {
		nodes := make([]*writableNode, n)
		for i := range nodes {
			nodes[i] = &writableNode{Open: open, nesting: &nesting, deepest: &deepest}
		}
		for i, node := range nodes {
			node.Next = nodes[(i+1)%n]
		}
		return nodes[0]
	}
	for what, v := range map[string]any{
		"two":                cycle(2, false),
		"two, nesting":       cycle(2, true),
		"itself":             cycle(1, false),
		"three, in an array": []any{"x", cycle(3, false)},
	} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if !errors.Is(err, ErrTooDeep) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
	if deepest > trackAfter+3 {
		t.Errorf("a cycle went %d nodes deep", deepest)
	}
	// Not a cycle: a long line of them that ends.
	var line *writableNode
	for range 1000 {
		line = &writableNode{Next: line, nesting: &nesting, deepest: &deepest}
	}
	eachPath(t, "line", line, func(path string, out []byte, err error) {
		if err != nil || out != nil && !strings.Contains(string(out), "null") {
			t.Errorf("line: %s: %s, %v", path, out, err)
		}
	})
}

// readsBack fails t unless v is written as what encoding/json writes of it reads back: directly
// and recorded on a tape, in every layout, and compactly, slashes escaped, as want.
func readsBack(t *testing.T, what string, v any, want string) {
	t.Helper()
	data, err := json.Marshal(v)
	if err != nil {
		t.Fatalf("%s: encoding/json: %v", what, err)
	}
	var generic any
	if err := json.Unmarshal(data, &generic); err != nil {
		t.Fatalf("%s: %v", what, err)
	}
	for _, mode := range modes {
		wanted, werr := Encode(generic, mode.pretty, mode.slashes)
		got, gerr := Encode(v, mode.pretty, mode.slashes)
		if werr != nil || gerr != nil || string(got) != string(wanted) {
			t.Errorf("%s %+v:\ngot  %s (%v)\nwant %s (%v) of %s", what, mode, got, gerr, wanted, werr, data)
		}
	}
	if got, err := agree(t, what, v); err != nil || string(got) != want {
		t.Errorf("%s: %s, %v; want %s", what, got, err, want)
	}
}

// textOrJSON is a TextMarshaler by value and a json.Marshaler by a pointer to it.
type textOrJSON struct{ N int }

func (textOrJSON) MarshalText() ([]byte, error)  { return []byte("text"), nil }
func (*textOrJSON) MarshalJSON() ([]byte, error) { return []byte(`"json"`), nil }

// jsonOrText is a json.Marshaler by value and a TextMarshaler by a pointer to it.
type jsonOrText struct{ N int }

func (jsonOrText) MarshalJSON() ([]byte, error)  { return []byte(`"json"`), nil }
func (*jsonOrText) MarshalText() ([]byte, error) { return []byte("text"), nil }

// A marshaler is asked as encoding/json asks it: MarshalJSON before MarshalText, a pointer's of a
// value it can address (an element of a slice, what a pointer points to and its fields), and the
// value's own MarshalText of one it can't.
func TestMarshalJSONIsAskedBeforeMarshalText(t *testing.T) {
	for what, c := range map[string]struct {
		value any
		want  string
	}{
		"slice":               {[]textOrJSON{{}}, `["json"]`},
		"field by a pointer":  {&struct{ F textOrJSON }{}, `{"F":"json"}`},
		"pointer field":       {struct{ P *textOrJSON }{&textOrJSON{}}, `{"P":"json"}`},
		"array by a pointer":  {&[1]textOrJSON{}, `["json"]`},
		"pointer":             {&textOrJSON{}, `"json"`},
		"field":               {struct{ F textOrJSON }{}, `{"F":"text"}`},
		"array":               {[1]textOrJSON{}, `["text"]`},
		"map value":           {map[string]textOrJSON{"k": {}}, `{"k":"text"}`},
		"value":               {textOrJSON{}, `"text"`},
		"in an interface":     {[]any{textOrJSON{}}, `["text"]`},
		"MarshalJSON, slice":  {[]jsonOrText{{}}, `["json"]`},
		"MarshalJSON, field":  {struct{ F jsonOrText }{}, `{"F":"json"}`},
		"MarshalJSON, by ptr": {&struct{ F jsonOrText }{}, `{"F":"json"}`},
	} {
		readsBack(t, what, c.value, c.want)
	}
}

// failingMarshaler fails encoding/json.
type failingMarshaler struct{}

func (failingMarshaler) MarshalJSON() ([]byte, error) { return nil, errors.New("refused") }

// selfMap is a map type of itself.
type selfMap map[string]selfMap

// Of a typed map's keys that read back alike only the value of the last encoding/json writes is
// read back, and written; but encoding/json writes, and fails on, each: a value hidden by a later
// key fails the encoding as it would if it were not, by every path.
func TestValuesOfKeysThatReadBackAlikeAllFail(t *testing.T) {
	nonFinite := func(err error) bool { _, ok := err.(NonFinite); return ok }
	marshaler := func(err error) bool { var m *json.MarshalerError; return errors.As(err, &m) }
	is := func(target error) func(error) bool { return func(err error) bool { return errors.Is(err, target) } }
	loop := selfMap{"\xff": nil}
	loop["\xfe"] = loop
	for what, c := range map[string]struct {
		value any
		fails func(error) bool
	}{
		"NaN":                {map[string]float64{"\xfe": math.NaN(), "\xff": 2}, nonFinite},
		"infinity, in a map": {[]map[string]any{{"\xfe": 1.0, "\uFFFD": math.Inf(1)}}, nonFinite},
		"text keys":          {map[textKey]float64{{1, 2}: math.NaN(), {3, 4}: 1, {5, 6}: math.NaN()}, nonFinite},
		"marshaler":          {struct{ M map[string]any }{map[string]any{"\xfe": failingMarshaler{}, "\xff": 1.0}}, marshaler},
		"Writable":           {struct{ M map[string]any }{map[string]any{"\xfe": goodTape("x"), "\xff": 1.0}}, is(ErrUnsupportedWritableContainer)},
		"itself":             {loop, is(ErrTooDeep)},
	} {
		if _, ok := c.value.(struct{ M map[string]any }); !ok {
			if data, err := json.Marshal(c.value); err == nil {
				t.Errorf("%s: encoding/json wrote %s", what, data)
			}
		}
		eachPath(t, what, c.value, func(path string, out []byte, err error) {
			if !c.fails(err) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
	readsBack(t, "valid", map[string]float64{"\xfe": 1, "\xff": 2}, `{"`+"\uFFFD"+`":2}`)
}

// writableByte is a byte that is a Writable, ptrWritableByte one by a pointer to it.
type writableByte uint8

func (writableByte) WriteJSON(w *Writer) { w.Number(1) }

type ptrWritableByte uint8

func (*ptrWritableByte) WriteJSON(w *Writer) { w.Number(1) }

// jsonByte is a byte that is a json.Marshaler, textByte a TextMarshaler by a pointer to it.
type jsonByte uint8

func (jsonByte) MarshalJSON() ([]byte, error) { return []byte(`"b"`), nil }

type textByte uint8

func (*textByte) MarshalText() ([]byte, error) { return []byte("t"), nil }

// A slice of bytes that are Writables is refused once it holds one, as any other slice of
// Writables is, not written as base64; empty, it is written as encoding/json writes it. A slice of
// bytes that are marshalers is an array of what they write, as encoding/json writes it.
func TestSlicesOfWritableBytesAreRefused(t *testing.T) {
	for what, v := range map[string]any{
		"bytes":              []writableByte{42},
		"bytes by a pointer": []ptrWritableByte{42},
		"in a struct":        struct{ B []writableByte }{[]writableByte{1, 2}},
		"in an interface":    []any{[]ptrWritableByte{1}},
	} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if !errors.Is(err, ErrUnsupportedWritableContainer) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
	for what, c := range map[string]struct {
		value any
		want  string
	}{
		"empty":            {[]writableByte{}, `""`},
		"nil":              {[]ptrWritableByte(nil), `null`},
		"marshalers":       {[]jsonByte{1, 2}, `["b","b"]`},
		"text by pointer":  {[]textByte{1}, `["t"]`},
		"bytes":            {[]byte{0xff, 0xfe}, `"\/\/4="`},
		"bytes in a field": {struct{ B []byte }{[]byte("hi")}, `{"B":"aGk="}`},
	} {
		readsBack(t, what, c.value, c.want)
	}
}

// pairLeft and pairRight each embed the pair of Writables, which a struct that embeds both reaches
// two ways at the same depth.
type pairLeft struct{ *writablePair }

type pairRight struct{ *writablePair }

type pairBranches struct {
	*pairLeft
	*pairRight
	ID int
}

// pairBeside embeds the pair, and pairLeft, which reaches it deeper.
type pairBeside struct {
	*pairLeft
	*writablePair
	ID int
}

// A Writable embedded in a struct is refused whichever way it is reached, whatever other way
// reaches its type first; none there, the struct is written as encoding/json writes it.
func TestWritablesEmbeddedAnyWayAreRefused(t *testing.T) {
	pair := &writablePair{}
	for what, v := range map[string]any{
		"first way":         pairBranches{&pairLeft{pair}, nil, 4},
		"second way":        pairBranches{nil, &pairRight{pair}, 4},
		"both":              pairBranches{&pairLeft{pair}, &pairRight{pair}, 4},
		"second, in slice":  []pairBranches{{nil, nil, 1}, {nil, &pairRight{pair}, 2}},
		"second, by a ptr":  &pairBranches{nil, &pairRight{pair}, 4},
		"deeper way":        pairBeside{&pairLeft{pair}, nil, 4},
		"shallower way":     pairBeside{nil, pair, 4},
		"deeper, in an any": []any{pairBeside{&pairLeft{pair}, nil, 4}},
	} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if !errors.Is(err, ErrUnsupportedWritableContainer) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
	readsBack(t, "neither", pairBranches{nil, nil, 4}, `{"ID":4}`)
	readsBack(t, "ways to no pair", pairBranches{&pairLeft{}, &pairRight{}, 4}, `{"ID":4}`)
	readsBack(t, "beside no pair", pairBeside{&pairLeft{}, nil, 4}, `{"ID":4}`)
}

// valueLink is a Writable by value that writes the link it reaches by a pointer, a slice or a map,
// as a value: a copy of it goes round a cycle without it being a pointer, map or slice. Past a
// guard a link writes no more, so that a cycle that is not found fails the test rather than
// overflows the stack.
type valueLink struct {
	Ptr              *valueLink
	Slice            []valueLink
	Map              map[string]valueLink
	nesting, deepest *int
}

func (l valueLink) WriteJSON(w *Writer) {
	*l.nesting++
	defer func() { *l.nesting-- }()
	*l.deepest = max(*l.deepest, *l.nesting)
	switch {
	case *l.nesting > 10000:
		w.String("unguarded")
	case l.Ptr != nil:
		w.Any(*l.Ptr)
	case len(l.Slice) > 0:
		w.Any(l.Slice[0])
	case l.Map != nil:
		w.Any(l.Map["next"])
	default:
		w.Any(nil)
	}
}

// paddedLink is a Writable by value with padding after its first field, which writes a copy of
// the link it points to whose padding differs each time, as a copy made anew may.
type paddedLink struct {
	Flag    bool
	Next    *paddedLink
	nesting *int
}

func (l paddedLink) WriteJSON(w *Writer) {
	*l.nesting++
	defer func() { *l.nesting-- }()
	if *l.nesting > 10000 {
		w.String("unguarded")
		return
	}
	next := *l.Next
	*(*byte)(unsafe.Add(unsafe.Pointer(&next), 1)) = byte(*l.nesting)
	w.Any(next)
}

// shrinking is a Writable slice that writes itself with a capacity one less, until it has none to
// spare: as many links as its spare capacity, of one array and length, not a cycle.
type shrinking []int

func (s shrinking) WriteJSON(w *Writer) {
	if cap(s) == len(s) {
		w.Number(float64(cap(s)))
		return
	}
	w.Any(s[: len(s) : cap(s)-1])
}

// sameSlice is a Writable slice that writes itself as it is, past a guard.
type sameSlice []int

var sameSliceNesting int

func (s sameSlice) WriteJSON(w *Writer) {
	sameSliceNesting++
	defer func() { sameSliceNesting-- }()
	if sameSliceNesting > 10000 {
		w.String("unguarded")
		return
	}
	w.Any(s)
}

// A Writable written inside itself is found, by every path, as what it holds: a value copied round
// a cycle (by a pointer, a slice or a map it holds) and an empty or nil slice as much as a pointer.
// A line of them that ends is not a cycle, nor one of slices of an array that differ only in their
// capacity.
func TestCyclesOfWritableValuesAreTooDeep(t *testing.T) {
	var nesting, deepest int
	link := func() valueLink { return valueLink{nesting: &nesting, deepest: &deepest} }
	self := new(valueLink)
	*self = link()
	self.Ptr = self
	a, b := new(valueLink), new(valueLink)
	*a, *b = link(), link()
	a.Ptr, b.Ptr = b, a
	slice := make([]valueLink, 1)
	slice[0] = link()
	slice[0].Slice = slice
	byMap := map[string]valueLink{}
	byMap["next"] = valueLink{Map: byMap, nesting: &nesting, deepest: &deepest}
	padded := &paddedLink{Flag: true, nesting: &nesting}
	padded.Next = padded
	for what, v := range map[string]any{
		"by a pointer": *self,
		"two":          *a,
		"by a slice":   slice[0],
		"by a map":     byMap["next"],
		"in an array":  []any{"x", *self},
		"in a map":     map[string]any{"k": slice[0]},
		"empty slice":  sameSlice{},
		"nil slice":    sameSlice(nil),
		"slice":        sameSlice{1},
		"with padding": *padded,
	} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if !errors.Is(err, ErrTooDeep) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
	if deepest > trackAfter+3 {
		t.Errorf("a cycle went %d links deep", deepest)
	}
	// Not cycles: a line of 1,000 links that ends, and 1,000 slices of an array each with less
	// capacity than the last.
	line := link()
	for range 1000 {
		next := line
		line = link()
		line.Ptr = &next
	}
	eachPath(t, "line", line, func(path string, out []byte, err error) {
		if err != nil || out != nil && !strings.Contains(string(out), "null") {
			t.Errorf("line: %s: %.30s, %v", path, out, err)
		}
	})
	eachPath(t, "capacities", shrinking(make([]int, 1, 1001)), func(path string, out []byte, err error) {
		if err != nil || out != nil && !strings.Contains(string(out), "1") {
			t.Errorf("capacities: %s: %.30s, %v", path, out, err)
		}
	})
}

// bytesPerRun is the bytes f allocates on average.
func bytesPerRun(runs int, f func()) uint64 {
	f()
	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	for range runs {
		f()
	}
	runtime.ReadMemStats(&after)
	return (after.TotalAlloc - before.TotalAlloc) / uint64(runs)
}

// What a []byte or a field with the `string` option writes is within the limit, by the least it
// takes, before it is built: 64 KiB of either past the limit is refused having built none of it.
func TestBytesAndQuotedStringsPastTheLimitAreNotBuilt(t *testing.T) {
	type quoted struct {
		S string `json:",string"`
	}
	type quotedNumber struct {
		N json.Number `json:",string"`
	}
	for what, c := range map[string]struct {
		value any
		limit int
	}{
		"bytes":             {make([]byte, 64<<10), 1},
		"bytes in an array": {[]any{make([]byte, 64<<10)}, 2},
		"string option":     {quoted{strings.Repeat("x", 64<<10)}, 6},
		"number option":     {quotedNumber{json.Number(strings.Repeat("1", 64<<10))}, 6},
	} {
		for _, mode := range modes {
			if n := bytesPerRun(10, func() {
				if _, err := EncodeWithin(c.value, mode.pretty, mode.slashes, c.limit); err != ErrTooLarge {
					t.Fatalf("%s %+v: %v", what, mode, err)
				}
			}); n > 8<<10 {
				t.Errorf("%s %+v: %d bytes allocated at a limit of %d", what, mode, n, c.limit)
			}
		}
	}
	// The least is never more than is written: at every limit, as the generic form of it.
	for what, v := range map[string]any{
		"bytes":               []byte{0xff, 0xfe, 0xfd, 0x00},
		"string option":       quoted{"a/\"<b>\n\xff\u2028"},
		"empty":               quoted{},
		"number option":       quotedNumber{"-12.5e3"},
		"empty number option": quotedNumber{},
	} {
		for _, mode := range modes {
			whole, err := Encode(v, mode.pretty, mode.slashes)
			if err != nil {
				t.Fatalf("%s: %v", what, err)
			}
			var asAny any
			if err := json.Unmarshal(whole, &asAny); err != nil {
				t.Fatalf("%s: %v", what, err)
			}
			for limit := 1; limit <= len(whole)+1; limit++ {
				got, gerr := EncodeWithin(v, mode.pretty, mode.slashes, limit)
				want, werr := EncodeWithin(asAny, mode.pretty, mode.slashes, limit)
				if string(got) != string(want) || gerr != werr {
					t.Errorf("%s %+v limit %d: %s, %v; the generic form: %s, %v", what, mode, limit, got, gerr, want, werr)
				}
			}
		}
	}
}

// valW is a Writable by value and ptrW one by a pointer to it: a struct that embeds one has its
// WriteJSON promoted, not one of its own.
type valW struct{ V int }

func (valW) WriteJSON(w *Writer) { w.String("val") }

type ptrW struct{ P int }

func (*ptrW) WriteJSON(w *Writer) { w.String("ptr") }

// These structs have a WriteJSON only as it is promoted from a Writable embedded in them: by a
// pointer (embedsVal, embedsPtr, embedsTape), by value (embedsValue; embedsPtrValue, whose pointer
// alone has it), two levels down (embedsDeep), in a type defined from such a struct
// (definedEmbeds), and generic (embedsGeneric).
type embedsVal struct {
	*valW
	ID int
}

type embedsPtr struct {
	*ptrW
	ID int
}

type embedsTape struct {
	*Tape
	ID int
}

type embedsValue struct {
	valW
	ID int
}

type embedsPtrValue struct {
	ptrW
	ID int
}

type embedsDeep struct {
	*embedsVal
	Name string
}

type definedEmbeds embedsVal

type embedsGeneric[T any] struct {
	*valW
	X T
}

// ownVal and ownPtr declare a WriteJSON of their own, by value and by a pointer, which hides the
// one promoted from what they embed, as ownGeneric, generic, does. definedOwn, defined from
// ownVal, has not ownVal's WriteJSON but the one promoted from what it embeds.
type ownVal struct {
	*valW
	ID int
}

func (ownVal) WriteJSON(w *Writer) { w.String("own") }

type ownPtr struct {
	*ptrW
	ID int
}

func (*ownPtr) WriteJSON(w *Writer) { w.String("own") }

type ownGeneric[T any] struct {
	*valW
	X T
}

func (ownGeneric[T]) WriteJSON(w *Writer) { w.String("own") }

type definedOwn ownVal

// A struct whose WriteJSON is promoted from a Writable embedded in it is a struct, not a Writable:
// it is written as encoding/json writes it, by every path and in every layout, alone, in the
// generic form and in a typed value. A nil pointer embedding the Writable leaves it out; one that
// is there refuses the struct. A struct with a WriteJSON of its own (by value or a pointer,
// generic or not) writes itself, whatever it embeds, and is refused in a typed value.
func TestPromotedWriteJSONIsNotTheStructs(t *testing.T) {
	for what, c := range map[string]struct {
		value any
		want  string
	}{
		"nil *valW":    {embedsVal{nil, 4}, `{"ID":4}`},
		"nil *ptrW":    {embedsPtr{nil, 4}, `{"ID":4}`},
		"nil *Tape":    {embedsTape{nil, 4}, `{"ID":4}`},
		"by a pointer": {&embedsVal{nil, 4}, `{"ID":4}`},
		"nil pointer":  {(*embedsPtr)(nil), `null`},
		"literal": {struct {
			*ptrW
			ID int
		}{nil, 4}, `{"ID":4}`},
		"two levels down, nil": {embedsDeep{nil, "n"}, `{"Name":"n"}`},
		"two levels down":      {embedsDeep{&embedsVal{nil, 4}, "n"}, `{"ID":4,"Name":"n"}`},
		"defined":              {definedEmbeds{nil, 4}, `{"ID":4}`},
		"defined from own":     {definedOwn{nil, 4}, `{"ID":4}`},
		"generic":              {embedsGeneric[int]{nil, 1}, `{"X":1}`},
		"own embedded, nil": {struct {
			*ownVal
			N int
		}{nil, 1}, `{"N":1}`},
		"in an array":      {[]any{embedsVal{nil, 4}, embedsPtr{nil, 5}, embedsTape{nil, 6}}, `[{"ID":4},{"ID":5},{"ID":6}]`},
		"in a map":         {map[string]any{"k": &embedsTape{nil, 4}}, `{"k":{"ID":4}}`},
		"in a typed slice": {[]embedsVal{{nil, 4}}, `[{"ID":4}]`},
		"in a typed map":   {map[string]*embedsPtr{"k": {nil, 4}}, `{"k":{"ID":4}}`},
		"in a field":       {struct{ E embedsTape }{embedsTape{nil, 4}}, `{"E":{"ID":4}}`},
	} {
		readsBack(t, what, c.value, c.want)
	}
	for what, v := range map[string]any{
		"*valW":             embedsVal{&valW{}, 4},
		"*ptrW":             embedsPtr{&ptrW{}, 4},
		"*Tape":             embedsTape{goodTape("x"), 4},
		"valW":              embedsValue{},
		"ptrW":              embedsPtrValue{},
		"ptrW by a pointer": &embedsPtrValue{},
		"two levels down":   embedsDeep{&embedsVal{&valW{}, 4}, "n"},
		"defined":           definedEmbeds{&valW{}, 4},
		"defined from own":  definedOwn{&valW{}, 4},
		"generic":           embedsGeneric[int]{&valW{}, 1},
		"literal": struct {
			*ptrW
			ID int
		}{&ptrW{}, 4},
		"own embedded": struct {
			*ownVal
			N int
		}{&ownVal{}, 1},
		"in an array":      []any{embedsVal{nil, 4}, embedsTape{goodTape("x"), 4}},
		"in a map":         map[string]any{"k": &embedsPtr{&ptrW{}, 4}},
		"in a typed slice": []embedsVal{{nil, 4}, {&valW{}, 5}},
		"own in a field":   struct{ W ownVal }{},
		"own in a slice":   []ownPtr{{}},
		"own generic":      []ownGeneric[int]{{}},
	} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if !errors.Is(err, ErrUnsupportedWritableContainer) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
	for what, v := range map[string]any{
		"by value":                 ownVal{nil, 4},
		"by value, embedding":      ownVal{&valW{}, 4},
		"value by a pointer":       &ownVal{&valW{}, 4},
		"by a pointer":             &ownPtr{&ptrW{}, 4},
		"by a pointer, nil inside": &ownPtr{nil, 4},
		"generic":                  ownGeneric[string]{&valW{}, "x"},
	} {
		if got, err := agree(t, what, v); err != nil || string(got) != `"own"` {
			t.Errorf("%s: %s, %v", what, got, err)
		}
		if got, err := agree(t, what, []any{v, map[string]any{"k": v}}); err != nil || string(got) != `["own",{"k":"own"}]` {
			t.Errorf("%s in the generic form: %s, %v", what, got, err)
		}
	}
}

// embedsBoth embeds a Writable by value and one by a pointer, each by a pointer: it has neither's
// WriteJSON, which are ambiguous.
type embedsBoth struct {
	*valW
	*ptrW
	ID int
}

// A nil pointer that embeds a Writable leaves it out, as it leaves out a struct it embeds: the
// struct is written as encoding/json writes it, by every path and in every layout. A Writable
// that is there refuses it.
func TestNilPointersEmbeddingWritablesLeaveThemOut(t *testing.T) {
	for what, c := range map[string]struct {
		value any
		want  string
	}{
		"both nil":         {embedsBoth{nil, nil, 1}, `{"ID":1}`},
		"by a pointer":     {&embedsBoth{nil, nil, 1}, `{"ID":1}`},
		"in an array":      {[]any{embedsBoth{nil, nil, 1}}, `[{"ID":1}]`},
		"in a typed slice": {[]embedsBoth{{nil, nil, 1}, {nil, nil, 2}}, `[{"ID":1},{"ID":2}]`},
		"embedded": {struct {
			embedsBoth
			N int
		}{embedsBoth{ID: 1}, 2}, `{"ID":1,"N":2}`},
	} {
		readsBack(t, what, c.value, c.want)
	}
	for what, v := range map[string]any{
		"*valW":       embedsBoth{&valW{}, nil, 1},
		"*ptrW":       embedsBoth{nil, &ptrW{}, 1},
		"both":        &embedsBoth{&valW{}, &ptrW{}, 1},
		"in an array": []any{embedsBoth{nil, nil, 1}, embedsBoth{nil, &ptrW{}, 2}},
		"embedded": struct {
			embedsBoth
			N int
		}{embedsBoth{&valW{}, nil, 1}, 2},
	} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if !errors.Is(err, ErrUnsupportedWritableContainer) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
}

// With slashes escaped, a []byte is within the limit by what it writes, each `/` of its base64
// two bytes, before that is built: 64 KiB whose base64 is all but slashes is refused at the limit
// its base64 alone would fit, having built none of it, while 64 KiB without a slash is written at
// that limit, as the first is where slashes are not escaped. Any []byte is written, or refused,
// as the string it writes is, at the limit it takes and one under it.
func TestBytesWithEscapedSlashesPastTheLimitAreNotBuilt(t *testing.T) {
	slashes, plain := []byte(strings.Repeat("\xff", 64<<10)), make([]byte, 64<<10)
	const limit = 2 + 87384 // the quotes and base64 of 64 KiB
	for _, mode := range modes {
		if mode.slashes {
			for what, c := range map[string]struct {
				value any
				limit int
			}{"alone": {slashes, limit}, "in an array": {[]any{slashes}, limit + 2}} {
				if n := bytesPerRun(10, func() {
					if _, err := EncodeWithin(c.value, mode.pretty, true, c.limit); err != ErrTooLarge {
						t.Fatalf("%s %+v: %v", what, mode, err)
					}
				}); n > 8<<10 {
					t.Errorf("%s %+v: %d bytes allocated at a limit of %d", what, mode, n, c.limit)
				}
			}
			// 21,845 groups of three bytes write 4 slashes each, and the last byte, `/w==`, one.
			if got, err := EncodeWithin(slashes, mode.pretty, true, limit+87381); err != nil || len(got) != limit+87381 {
				t.Errorf("%+v: %d bytes, %v at the limit it takes", mode, len(got), err)
			}
			if _, err := EncodeWithin(slashes, mode.pretty, true, limit+87380); err != ErrTooLarge {
				t.Errorf("%+v: %v a byte under the limit it takes", mode, err)
			}
		} else if got, err := EncodeWithin(slashes, mode.pretty, false, limit); err != nil || len(got) != limit {
			t.Errorf("%+v: %d bytes, %v with slashes not escaped", mode, len(got), err)
		}
		want, _ := json.Marshal(plain)
		if got, err := EncodeWithin(plain, mode.pretty, mode.slashes, limit); err != nil || string(got) != string(want) {
			t.Errorf("%+v: %.30s, %v without a slash", mode, got, err)
		}
	}
	var inputs [][]byte
	for i := range 1 << 16 {
		inputs = append(inputs, []byte{byte(i >> 8), byte(i)}, []byte{0xff, byte(i >> 8), byte(i)})
	}
	for i := range 1 << 8 {
		inputs = append(inputs, []byte{byte(i)})
	}
	random := rand.New(rand.NewPCG(1, 2))
	for range 2000 {
		b := make([]byte, 4+random.IntN(60))
		for i := range b {
			b[i] = byte(random.Uint32() | uint32(random.IntN(2))*0xfc)
		}
		inputs = append(inputs, b)
	}
	for _, b := range inputs {
		text := base64.StdEncoding.EncodeToString(b)
		takes := 2 + len(text) + strings.Count(text, "/")
		if got, err := EncodeWithin(b, false, true, takes); err != nil || string(got) != `"`+strings.ReplaceAll(text, "/", `\/`)+`"` {
			t.Fatalf("% x: %s, %v at the limit it takes", b, got, err)
		}
		if _, err := EncodeWithin(b, false, true, takes-1); err != ErrTooLarge {
			t.Fatalf("% x: %v a byte under the limit it takes", b, err)
		}
	}
}

// hiddenMarshaler, hiddenText and hiddenZero are unexported structs with a MarshalJSON by a
// pointer, a MarshalText by value and an IsZero by a pointer: a field that embeds one is
// unexported, and named by its tag, encoding/json writes it as a field.
type hiddenMarshaler struct{ N int }

func (*hiddenMarshaler) MarshalJSON() ([]byte, error) { return []byte(`"marshaled"`), nil }

type hiddenText struct{ N int }

func (hiddenText) MarshalText() ([]byte, error) { return []byte("text"), nil }

type hiddenZero struct{ N int }

func (*hiddenZero) IsZero() bool { return false }

// These embed one each, named by a tag; the field of a method's name hides the method that would
// be promoted, so that each is a struct, not a marshaler.
type (
	embedsHiddenMarshaler struct {
		*hiddenMarshaler `json:"payload"`
		MarshalJSON      int `json:"-"`
	}
	embedsHiddenMarshalerValue struct {
		hiddenMarshaler `json:"payload"`
		MarshalJSON     int `json:"-"`
	}
	embedsHiddenText struct {
		*hiddenText `json:"payload"`
		MarshalText int `json:"-"`
	}
	embedsHiddenTextValue struct {
		hiddenText  `json:"payload"`
		MarshalText int `json:"-"`
	}
	embedsHiddenZero struct {
		*hiddenZero `json:"payload,omitzero"`
		IsZero      int `json:"-"`
		N           int
	}
)

// A marshaler that an unexported embedded field holds is not asked when it is a nil pointer: it is
// null, as encoding/json writes it, by every path; and a nil pointer's IsZero is not asked by
// omitzero, which leaves it out. Where encoding/json asks one that is there, reflect can't hand it
// out and encoding/json panics: the encoding fails (ErrUnexported), by every path, and goes on.
func TestMarshalersOfUnexportedFieldsAreAskedOnlyWhenThere(t *testing.T) {
	for what, c := range map[string]struct {
		value any
		want  string
	}{
		"MarshalJSON":           {embedsHiddenMarshaler{}, `{"payload":null}`},
		"MarshalText":           {embedsHiddenText{}, `{"payload":null}`},
		"by a pointer":          {&embedsHiddenMarshaler{}, `{"payload":null}`},
		"in a slice":            {[]embedsHiddenMarshaler{{}, {}}, `[{"payload":null},{"payload":null}]`},
		"in the generic form":   {map[string]any{"k": embedsHiddenText{}}, `{"k":{"payload":null}}`},
		"omitzero":              {embedsHiddenZero{N: 1}, `{"N":1}`},
		"not addressable":       {embedsHiddenMarshalerValue{hiddenMarshaler{2}, 0}, `{"payload":{"N":2}}`},
		"not addressable, held": {[]any{embedsHiddenMarshalerValue{}}, `[{"payload":{"N":0}}]`},
	} {
		readsBack(t, what, c.value, c.want)
	}
	for what, v := range map[string]any{
		"MarshalJSON":                embedsHiddenMarshaler{&hiddenMarshaler{}, 0},
		"MarshalJSON of addressable": &embedsHiddenMarshalerValue{},
		"MarshalText":                embedsHiddenText{&hiddenText{}, 0},
		"MarshalText by value":       embedsHiddenTextValue{},
		"IsZero":                     embedsHiddenZero{&hiddenZero{}, 0, 1},
		"in a slice":                 []embedsHiddenText{{}, {&hiddenText{}, 0}},
	} {
		func() {
			defer func() { _ = recover() }()
			if data, err := json.Marshal(v); err == nil {
				t.Errorf("%s: encoding/json wrote %s", what, data)
			}
		}()
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if !errors.Is(err, ErrUnexported) || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
}

// A field with the `string` option is within the limit by what it writes before that is built: 64
// KiB of `<`, each escaped by its JSON as six bytes and by the string it is written as as seven,
// is refused, having built none of it, at a limit its bytes alone fit. What is counted is what is
// written, whatever the string holds, in every layout.
func TestQuotedStringsAreWithinTheLimitByWhatTheyWrite(t *testing.T) {
	type quoted struct {
		S string `json:",string"`
	}
	v := quoted{strings.Repeat("<", 1<<16)}
	for _, mode := range modes {
		if n := bytesPerRun(10, func() {
			if _, err := EncodeWithin(v, mode.pretty, mode.slashes, 65552); err != ErrTooLarge {
				t.Fatalf("%+v: %v", mode, err)
			}
		}); n > 8<<10 {
			t.Errorf("%+v: %d bytes allocated at a limit of 65552", mode, n)
		}
	}
	alphabet := []string{"a", "<", ">", "&", `"`, `\`, "/", "\n", "\b", "\f", "\t", "\r", "\x00", "\x1f", "\x7f", "é", "\u2028", "\u2029", "\ufffd", "\xff", "\xe2\x80", "😀"}
	random := rand.New(rand.NewPCG(3, 4))
	for range 3000 {
		var b strings.Builder
		for range random.IntN(12) {
			b.WriteString(alphabet[random.IntN(len(alphabet))])
		}
		s := b.String()
		for _, mode := range modes {
			whole, err := Encode(quoted{s}, mode.pretty, mode.slashes)
			if err != nil {
				t.Fatalf("%q: %v", s, err)
			}
			if !mode.pretty {
				if written := len(whole) - len(`{"S":}`); !fitsQuoted(s, mode.slashes, written) || fitsQuoted(s, mode.slashes, written-1) {
					t.Fatalf("%q %+v: fits in other than the %d bytes written", s, mode, written)
				}
			}
			if got, err := EncodeWithin(quoted{s}, mode.pretty, mode.slashes, len(whole)); err != nil || string(got) != string(whole) {
				t.Fatalf("%q %+v: %s, %v at the limit it takes", s, mode, got, err)
			}
			if _, err := EncodeWithin(quoted{s}, mode.pretty, mode.slashes, len(whole)-1); err != ErrTooLarge {
				t.Fatalf("%q %+v: %v a byte under the limit it takes", s, mode, err)
			}
		}
	}
}

// A []byte whose base64 would take more than an int holds (3<<61 bytes; 1,610,612,736, 3<<29,
// where an int is 32 bits) is too large by every path, with a limit and without one, before the
// size of its base64 is worked out or a byte of it read: none past the first three is there. A
// []byte that an int's worth of base64 holds is written at the limit its base64 takes, in every
// layout, and refused a byte under it.
func TestBytesPastWhatAnIntHoldsAreTooLarge(t *testing.T) {
	backing := make([]byte, 3)
	var huge []byte
	header := (*struct {
		data     *byte
		len, cap int
	})(unsafe.Pointer(&huge))
	header.data, header.len, header.cap = &backing[0], 3<<(bits.UintSize-3), 3<<(bits.UintSize-3)
	for what, v := range map[string]any{"alone": huge, "in an array": []any{huge}, "in a field": struct{ B []byte }{huge}} {
		eachPath(t, what, v, func(path string, out []byte, err error) {
			if err != ErrTooLarge || out != nil {
				t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
			}
		})
	}
	for _, mode := range modes {
		try(t, "at a limit of 1", func() {
			if out, err := EncodeWithin(huge, mode.pretty, mode.slashes, 1); err != ErrTooLarge || out != nil {
				t.Errorf("%+v: %.30s, %v at a limit of 1", mode, out, err)
			}
		})
	}
	for n := range 64 {
		b := make([]byte, n)
		takes := 2 + base64.StdEncoding.EncodedLen(n)
		for _, mode := range modes {
			if got, err := EncodeWithin(b, mode.pretty, mode.slashes, takes); err != nil || len(got) != takes {
				t.Errorf("%d bytes %+v: %s, %v at the limit they take", n, mode, got, err)
			}
			if _, err := EncodeWithin(b, mode.pretty, mode.slashes, takes-1); err != ErrTooLarge {
				t.Errorf("%d bytes %+v: %v a byte under the limit they take", n, mode, err)
			}
		}
	}
}

// A struct that many ways reach (a diamond of structs, each embedding the one below twice, by a
// pointer, twelve deep: 4,096 ways to the bottom one) is looked into for a Writable once: the
// first encoding of the diamond, or of a struct that embeds it beside Writables, allocates little
// rather than walks every way, and each writes, or is refused, as it would be.
func TestStructsReachedManyWaysAreLookedIntoOnce(t *testing.T) {
	diamond := reflect.TypeFor[struct{ N int }]()
	for range 12 {
		diamond = reflect.StructOf([]reflect.StructField{
			{Name: "L", Type: reflect.PointerTo(diamond), Anonymous: true},
			{Name: "R", Type: reflect.PointerTo(diamond), Anonymous: true},
		})
	}
	beside := reflect.StructOf([]reflect.StructField{
		{Name: "EmbedsBoth", Type: reflect.TypeFor[*embedsBoth](), Anonymous: true},
		{Name: "D", Type: reflect.PointerTo(diamond), Anonymous: true},
	})
	besideOf := func(both *embedsBoth, d reflect.Value) any {
		v := reflect.New(beside).Elem()
		v.Field(0).Set(reflect.ValueOf(both))
		if d.IsValid() {
			v.Field(1).Set(d)
		}
		return v.Interface()
	}
	for _, c := range []struct {
		what  string
		value any
	}{{"beside Writables", besideOf(nil, reflect.Value{})}, {"diamond", reflect.New(diamond).Elem().Interface()}} {
		var before, after runtime.MemStats
		runtime.ReadMemStats(&before)
		out, err := Encode(c.value, false, true)
		runtime.ReadMemStats(&after)
		if err != nil || string(out) != `{}` {
			t.Errorf("%s: %s, %v", c.what, out, err)
		}
		if n := after.TotalAlloc - before.TotalAlloc; n > 64<<10 {
			t.Errorf("%s: %d bytes allocated by the first encoding", c.what, n)
		}
	}
	// Each level's pointers both point at one value of the level below.
	full := reflect.New(diamond)
	for v := full.Elem(); v.NumField() == 2; v = v.Field(0).Elem() {
		below := reflect.New(v.Field(0).Type().Elem())
		v.Field(0).Set(below)
		v.Field(1).Set(below)
	}
	readsBack(t, "diamond", full.Elem().Interface(), `{}`)
	readsBack(t, "beside no Writable", besideOf(&embedsBoth{ID: 1}, full), `{"ID":1}`)
	eachPath(t, "beside a Writable", besideOf(&embedsBoth{&valW{}, nil, 1}, full), func(path string, out []byte, err error) {
		if !errors.Is(err, ErrUnsupportedWritableContainer) || out != nil {
			t.Errorf("beside a Writable: %s: %.30s, %v", path, out, err)
		}
	})
}

// cycleA and cycleB embed each other, and only cycleA a Writable, which cycleB reaches through it.
type cycleA struct {
	*cycleB
	*valW
	ID int
}

type cycleB struct{ *cycleA }

// Which structs embed a Writable is found for each, once, as it is for the first struct looked
// into: a struct that embeds a Writable only by way of the one first looked into, round a cycle,
// embeds it.
func TestStructsEmbeddingEachOtherReachTheirWritables(t *testing.T) {
	readsBack(t, "cycleA", cycleA{ID: 1}, `{"ID":1}`)
	readsBack(t, "cycleB", cycleB{&cycleA{ID: 2}}, `{"ID":2}`)
	eachPath(t, "cycleB", cycleB{&cycleA{valW: &valW{}}}, func(path string, out []byte, err error) {
		if !errors.Is(err, ErrUnsupportedWritableContainer) || out != nil {
			t.Errorf("cycleB: %s: %.30s, %v", path, out, err)
		}
	})
}

// A json.Number or a string written with the `string` option whose length alone passes what is
// left of the limit (the most an int holds but one, past which its two quotes more would go
// round) is too large before a byte of it is read: none past the first three is there.
func TestQuotedStringsLongerThanWhatIsLeftAreTooLargeUnread(t *testing.T) {
	backing := []byte("123")
	var huge string
	header := (*struct {
		data *byte
		len  int
	})(unsafe.Pointer(&huge))
	header.data, header.len = &backing[0], math.MaxInt-1
	for what, v := range map[string]any{
		"json.Number": struct {
			N json.Number `json:",string"`
		}{json.Number(huge)},
		"string": struct {
			S string `json:",string"`
		}{huge},
	} {
		for _, mode := range modes {
			try(t, what, func() {
				if out, err := EncodeWithin(v, mode.pretty, mode.slashes, 1<<20); err != ErrTooLarge || out != nil {
					t.Errorf("%s %+v: %.30s, %v", what, mode, out, err)
				}
			})
		}
	}
}

// Where an int is 32 bits, a string whose size written passes what an int holds is too large at
// a limit of the most an int holds, rather than counted round past it to fit. With the `string`
// option, 4 letters and 306,783,377 NULs (each \\u0000) take 2,147,483,649 bytes with their
// quotes; escaped alone, 3 letters and 357,913,941 control characters (each \u0001) take
// 2,147,483,649 bytes besides their quotes.
func TestStringsWhoseSizePassesWhatAnIntHoldsAreTooLarge(t *testing.T) {
	if bits.UintSize != 32 {
		t.Skip("an int of 64 bits holds the size any string writes")
	}
	nuls := make([]byte, 4+306_783_377)
	copy(nuls, "abcd")
	quoted := unsafe.String(&nuls[0], len(nuls))
	if fitsQuoted(quoted, false, math.MaxInt-5) {
		t.Error("quoted: fits in what is left of the most an int holds")
	}
	if out, err := EncodeWithin(struct {
		S string `json:",string"`
	}{quoted}, false, false, math.MaxInt); err != ErrTooLarge || out != nil {
		t.Errorf("quoted: %.30s, %v", out, err)
	}
	nuls, quoted = nil, ""
	controls := make([]byte, 3+357_913_941)
	copy(controls, "abc")
	for i := 3; i < len(controls); i++ {
		controls[i] = 1
	}
	alone := unsafe.String(&controls[0], len(controls))
	if n := EscapedLen(alone, false, math.MaxInt-2); n <= math.MaxInt-2 {
		t.Errorf("alone: EscapedLen is %d", n)
	}
	if out, err := EncodeWithin(alone, false, false, math.MaxInt); err != ErrTooLarge || out != nil {
		t.Errorf("alone: %.30s, %v", out, err)
	}
}

// diamondOf is a diamond of structs levels deep, each embedding the one below twice (L and R) by
// a pointer, the bottom one embedsBoth: 2^levels ways to each of its Writables.
func diamondOf(levels int) reflect.Type {
	diamond := reflect.TypeFor[embedsBoth]()
	for range levels {
		diamond = reflect.StructOf([]reflect.StructField{
			{Name: "L", Type: reflect.PointerTo(diamond), Anonymous: true},
			{Name: "R", Type: reflect.PointerTo(diamond), Anonymous: true},
		})
	}
	return diamond
}

// diamondAlong is a value of a diamond (diamondOf, or one like it) with only the way that takes
// field pick(level) of each level there, ending at bottom.
func diamondAlong(diamond reflect.Type, pick func(level int) int, bottom any) any {
	top := reflect.New(diamond).Elem()
	v := top
	for level := 0; v.Type() != reflect.TypeOf(bottom); level++ {
		f := settable(v.Field(pick(level)))
		f.Set(reflect.New(f.Type().Elem()))
		v = f.Elem()
	}
	v.Set(reflect.ValueOf(bottom))
	return top.Interface()
}

// diamondShared is a value of a diamond whose pointers at each level both point at one value of
// the level below, ending at bottom.
func diamondShared(diamond reflect.Type, bottom any) any {
	top := reflect.New(diamond).Elem()
	v := top
	for v.Type() != reflect.TypeOf(bottom) {
		below := reflect.New(v.Field(0).Type().Elem())
		settable(v.Field(0)).Set(below)
		settable(v.Field(1)).Set(below)
		v = below.Elem()
	}
	v.Set(reflect.ValueOf(bottom))
	return top.Interface()
}

// settable is f, a field of a value that can be set, as one that can be set even when it is
// unexported.
func settable(f reflect.Value) reflect.Value {
	return reflect.NewAt(f.Type(), unsafe.Pointer(f.UnsafeAddr())).Elem()
}

// encodingCost is the least time 20 encodings of v take, of 5 tries.
func encodingCost(v any) time.Duration {
	best := time.Hour
	for range 5 {
		start := time.Now()
		for range 20 {
			Encode(v, false, true)
		}
		best = min(best, time.Since(start))
	}
	return best
}

// refusedBy is a check for eachPath that fails t unless a Writable in the value refuses it.
func refusedBy(t *testing.T, what string) func(path string, out []byte, err error) {
	return func(path string, out []byte, err error) {
		if !errors.Is(err, ErrUnsupportedWritableContainer) || out != nil {
			t.Errorf("%s: %s: %.30s, %v", what, path, out, err)
		}
	}
}

// A diamond of structs fifteen deep whose bottom one embeds two Writables (32,768 ways to each)
// is looked down only as far as its pointers are there. All nil, it writes {}, having allocated
// little the first time and nothing past its output each time after, in about the time a diamond
// one deep takes. A Writable there at the end of any one way (the rightmost, the leftmost, one
// that zigzags) refuses it, by every path; none there, it writes {}, the bottom's ID, reached as
// many ways as deep, being hidden. Each level's pointers pointing at one value of the level
// below, each value is looked into once, so that twenty levels take about the time eight do:
// with no Writable there it writes {}; with one, it is refused. A way tagged out is not looked
// down, and the ID at the end of the one way left is written.
func TestDiamondsEmbeddingWritablesAreLookedDownAsFarAsTheyAreThere(t *testing.T) {
	diamond := diamondOf(15)
	empty := reflect.New(diamond).Elem().Interface()
	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	out, err := Encode(empty, false, true)
	runtime.ReadMemStats(&after)
	if err != nil || string(out) != `{}` {
		t.Fatalf("all nil: %s, %v", out, err)
	}
	if n := after.TotalAlloc - before.TotalAlloc; n > 64<<10 {
		t.Errorf("all nil: %d bytes allocated by the first encoding", n)
	}
	// Its output, on average over enough encodings that an encoder the pool lets go (as it does
	// at random under the race detector) is not counted as one more.
	if n := testing.AllocsPerRun(100, func() { Encode(empty, false, true) }); n > 1 {
		t.Errorf("all nil: %v allocations an encoding after the first", n)
	}
	readsBack(t, "all nil", empty, `{}`)
	if shallow, deep := encodingCost(reflect.New(diamondOf(1)).Elem().Interface()), encodingCost(empty); deep > 16*shallow {
		t.Errorf("all nil: 15 levels took %v, 1 level %v", deep, shallow)
	}
	rightmost := func(int) int { return 1 }
	leftmost := func(int) int { return 0 }
	for what, pick := range map[string]func(int) int{"rightmost": rightmost, "leftmost": leftmost, "zigzag": func(level int) int { return level % 2 }} {
		eachPath(t, what, diamondAlong(diamond, pick, embedsBoth{&valW{}, nil, 1}), refusedBy(t, what))
		eachPath(t, what+", by a pointer", diamondAlong(diamond, pick, embedsBoth{nil, &ptrW{}, 1}), refusedBy(t, what))
		readsBack(t, what+", no Writable", diamondAlong(diamond, pick, embedsBoth{ID: 1}), `{}`)
	}
	readsBack(t, "shared", diamondShared(diamond, embedsBoth{ID: 1}), `{}`)
	eachPath(t, "shared, a Writable", diamondShared(diamond, embedsBoth{nil, &ptrW{}, 1}), refusedBy(t, "shared, a Writable"))
	if shallow, deep := encodingCost(diamondShared(diamondOf(8), embedsBoth{ID: 1})), encodingCost(diamondShared(diamondOf(20), embedsBoth{ID: 1})); deep > 16*shallow {
		t.Errorf("shared: 20 levels took %v, 8 levels %v", deep, shallow)
	}
	tagged := reflect.TypeFor[embedsBoth]()
	for range 15 {
		tagged = reflect.StructOf([]reflect.StructField{
			{Name: "L", Type: reflect.PointerTo(tagged), Anonymous: true},
			{Name: "R", Type: reflect.PointerTo(tagged), Anonymous: true, Tag: `json:"-"`},
		})
	}
	readsBack(t, "tagged out", diamondAlong(tagged, rightmost, embedsBoth{&valW{}, nil, 1}), `{}`)
	readsBack(t, "not tagged out, no Writable", diamondAlong(tagged, leftmost, embedsBoth{ID: 1}), `{"ID":1}`)
	eachPath(t, "not tagged out", diamondAlong(tagged, leftmost, embedsBoth{&valW{}, nil, 1}), refusedBy(t, "not tagged out"))
}

// selfChain embeds itself, which encoding/json does not look into, and a Writable.
type selfChain struct {
	*selfChain
	*valW
	ID int
}

// cycleBoth embeds both structs of a cycle, cycleA and cycleB, each of which embeds the other.
type cycleBoth struct {
	*cycleA
	*cycleB
}

// A struct on a cycle of structs that embed one another is looked into anew each way it is
// reached but through itself: a cycleB met inside the cycleA it embeds is not looked into for
// that cycleA, as encoding/json does not look into a struct embedded in itself, but met again
// first of the cycle it is, and the Writable there refuses the struct. A struct that embeds
// itself is not looked into again, round a cycle of values or not.
func TestStructsOnACycleAreLookedIntoEachWayButThroughThemselves(t *testing.T) {
	b := &cycleB{&cycleA{valW: &valW{}}}
	readsBack(t, "inside itself", cycleBoth{&cycleA{cycleB: b, ID: 1}, nil}, `{"ID":1}`)
	eachPath(t, "first of the cycle", cycleBoth{&cycleA{cycleB: b, ID: 1}, b}, refusedBy(t, "first of the cycle"))
	round := &selfChain{ID: 1}
	round.selfChain = round
	readsBack(t, "round itself", round, `{"ID":1}`)
	readsBack(t, "embedding itself", selfChain{selfChain: &selfChain{valW: &valW{}}, ID: 2}, `{"ID":2}`)
	eachPath(t, "a Writable", selfChain{selfChain: round, valW: &valW{}}, refusedBy(t, "a Writable"))
}

// nearlyFull is an encoder at limit (none when 0) whose buffer says it holds the most an int holds
// but a byte, backed by a single byte: checking the limit reads only how much the buffer holds,
// and nothing is written once a check fails. free lets the buffer go.
func nearlyFull(limit int) (e *encoder, free func()) {
	type sliceHeader struct {
		data     *byte
		len, cap int
	}
	backing := make([]byte, 1)
	e = &encoder{limit: limit}
	header := (*sliceHeader)(unsafe.Pointer(&e.buf))
	*header = sliceHeader{&backing[0], math.MaxInt - 1, math.MaxInt - 1}
	return e, func() { *header = sliceHeader{} }
}

// With the most an int holds but a byte written (2,147,483,646 bytes where an int is 32 bits), at
// a limit of the most an int holds, or none, a byte is left: what is left is counted down from the
// limit, not what would be written counted up past what an int holds, round below 0, where it
// would fit. Two bytes more (a number's, a literal's, a string's quotes, the least of a map's
// entry, a key's quotes, base64's, a quoted string's or json.Number's) are too large before a byte
// of them is written, rather than the buffer panicking as it grows past what an int holds.
func TestWhatIsLeftOfTheMostAnIntHoldsIsCountedDownFromIt(t *testing.T) {
	for what, write := range map[string]func(e *encoder){
		"room":                 func(e *encoder) { e.room(2) },
		"number":               func(e *encoder) { e.number(10) },
		"literal":              func(e *encoder) { e.value(true, 0) },
		"string":               func(e *encoder) { e.value("", 0) },
		"map":                  func(e *encoder) { e.value(map[string]any{"a": 1.0}, 0) },
		"bytes":                func(e *encoder) { e.value([]byte{1}, 0) },
		"Writer number":        func(e *encoder) { (&Writer{e: e}).Number(10) },
		"Writer key":           func(e *encoder) { (&Writer{e: e}).Key("") },
		"quoted string":        func(e *encoder) { (&Writer{e: e}).scalar(reflect.ValueOf(""), true) },
		"quoted json.Number":   func(e *encoder) { (&Writer{e: e}).scalar(reflect.ValueOf(json.Number("1")), true) },
		"pretty map":           func(e *encoder) { e.pretty = true; e.value(map[string]any{"a": 1.0}, 0) },
		"pretty Writer number": func(e *encoder) { e.pretty = true; (&Writer{e: e}).Number(10) },
	} {
		for _, limit := range []int{math.MaxInt, 0} {
			try(t, what, func() {
				e, free := nearlyFull(limit)
				defer free()
				if !e.room(1) || e.full() {
					t.Errorf("%s at a limit of %d: no byte is left (%v)", what, limit, e.err)
					return
				}
				write(e)
				if e.err != ErrTooLarge || e.buf.Len() != math.MaxInt-1 {
					t.Errorf("%s at a limit of %d: %d bytes, %v", what, limit, e.buf.Len(), e.err)
				}
			})
		}
	}
}

// A Writer that closes more than it opens writes the lines past depth 0 with no indent, and finds
// each of their bytes within the limit before it is written, as it does any other: at a limit
// short of what it writes the encoding fails rather than writing past it.
func TestClosingMoreThanIsOpenStaysWithinTheLimit(t *testing.T) {
	closes := writes(func(w *Writer) {
		w.EndArray()
		w.EndObject()
		w.BeginObject()
		w.Key("k")
		w.Number(1)
		w.EndObject()
		w.EndArray()
	})
	for _, mode := range modes {
		all, err := Encode(closes, mode.pretty, mode.slashes)
		if err != nil {
			t.Fatalf("%+v: %v", mode, err)
		}
		for limit := 1; limit <= len(all); limit++ {
			out, err := EncodeWithin(closes, mode.pretty, mode.slashes, limit)
			if limit < len(all) && (err != ErrTooLarge || out != nil) || limit == len(all) && (err != nil || string(out) != string(all)) {
				t.Errorf("%+v at a limit of %d of %d: %q, %v", mode, limit, len(all), out, err)
			}
		}
	}
}

// ring0 to ring15 are a diamond of structs sixteen deep, each embedding the one below twice (the
// second time by its alias), whose bottom, ring16, embeds the top by a pointer, and two Writables:
// every struct of it is on one cycle, round the top.
type (
	ring0 struct {
		*ring1
		*ring1b
	}
	ring1 struct {
		*ring2
		*ring2b
	}
	ring2 struct {
		*ring3
		*ring3b
	}
	ring3 struct {
		*ring4
		*ring4b
	}
	ring4 struct {
		*ring5
		*ring5b
	}
	ring5 struct {
		*ring6
		*ring6b
	}
	ring6 struct {
		*ring7
		*ring7b
	}
	ring7 struct {
		*ring8
		*ring8b
	}
	ring8 struct {
		*ring9
		*ring9b
	}
	ring9 struct {
		*ring10
		*ring10b
	}
	ring10 struct {
		*ring11
		*ring11b
	}
	ring11 struct {
		*ring12
		*ring12b
	}
	ring12 struct {
		*ring13
		*ring13b
	}
	ring13 struct {
		*ring14
		*ring14b
	}
	ring14 struct {
		*ring15
		*ring15b
	}
	ring15 struct {
		*ring16
		*ring16b
	}
	ring16 struct {
		*ring0
		*valW
		*ptrW
		ID int
	}
	ring1b  = ring1
	ring2b  = ring2
	ring3b  = ring3
	ring4b  = ring4
	ring5b  = ring5
	ring6b  = ring6
	ring7b  = ring7
	ring8b  = ring8
	ring9b  = ring9
	ring10b = ring10
	ring11b = ring11
	ring12b = ring12
	ring13b = ring13
	ring14b = ring14
	ring15b = ring15
	ring16b = ring16
)

// A diamond of structs sixteen deep whose bottom embeds its top, so that every struct of it is on
// one cycle, is looked into once for each value: with both pointers of a level pointing at one
// value of the level below, no Writable there and the pointer back to the top nil, it writes {} in
// about the time the one way down its rightmost pointers takes, rather than looking down 65,536
// ways. With the pointer back to the top there, round which the top is not looked into again, it
// writes {} as well. A Writable there at the end of the rightmost way, of one that zigzags, or
// shared, refuses it, by every path.
func TestDiamondsOnACycleAreLookedIntoOnceForEachWayThere(t *testing.T) {
	top := reflect.TypeFor[ring0]()
	rightmost := func(int) int { return 1 }
	zigzag := func(level int) int { return level % 2 }
	// round is a shared diamond whose bottom points back at its top.
	round := func(bottom ring16) *ring0 {
		r := new(ring0)
		bottom.ring0 = r
		*r = diamondShared(top, bottom).(ring0)
		return r
	}
	shared := diamondShared(top, ring16{ID: 1})
	readsBack(t, "shared", shared, `{}`)
	readsBack(t, "round", round(ring16{ID: 1}), `{}`)
	if one, all := encodingCost(diamondAlong(top, rightmost, ring16{ID: 1})), encodingCost(shared); all > 16*one {
		t.Errorf("shared: 16 levels took %v, their rightmost way alone %v", all, one)
	}
	for what, bottom := range map[string]ring16{"a Writable": {valW: &valW{}, ID: 1}, "a Writable by a pointer": {ptrW: &ptrW{}, ID: 1}} {
		eachPath(t, what+", rightmost", diamondAlong(top, rightmost, bottom), refusedBy(t, what+", rightmost"))
		eachPath(t, what+", zigzag", diamondAlong(top, zigzag, bottom), refusedBy(t, what+", zigzag"))
		eachPath(t, what+", shared", diamondShared(top, bottom), refusedBy(t, what+", shared"))
		eachPath(t, what+", round", round(bottom), refusedBy(t, what+", round"))
	}
}

// rcA, rcB and rcC are a cycle of structs embedding one another, rcB embedding rcC twice (the
// second time by its alias); rcSelf embeds itself; rcD and rcE are a cycle that rcB and rcC both
// embed; rcLeaf is on no cycle, and rcRoot embeds structs of each. Writables are embedded across
// them.
type (
	rcA struct {
		*rcB
		*rcC
		*valW
		A int
	}
	rcB struct {
		*rcA
		*rcC
		*rcCb
		*rcD
	}
	rcC struct {
		*rcA
		*rcSelf
		*rcD
		*ptrW
	}
	rcSelf struct {
		*rcSelf
		*rcLeaf
		*valW
	}
	rcD struct {
		*rcE
		*rcLeaf
		*valW
	}
	rcE struct {
		*rcD
		*rcSelf
		*ptrW
	}
	rcLeaf struct {
		*ptrW
		L int
	}
	rcRoot struct {
		*rcA
		*rcB
		*rcD
		*rcLeaf
	}
	rcCb = rcC
)

// thereByHand is whether v, a struct of rcRoot's, holds an embedded Writable that is there,
// looking down every way its embedded pointers take anew, but into a struct on the way down (on).
func thereByHand(v reflect.Value, on map[reflect.Type]bool) bool {
	for i := range v.NumField() {
		f := v.Field(i)
		if !v.Type().Field(i).Anonymous || f.IsNil() {
			continue
		}
		t := f.Type().Elem()
		if t == reflect.TypeFor[valW]() || t == reflect.TypeFor[ptrW]() {
			return true
		}
		if !on[t] {
			on[t] = true
			there := thereByHand(f.Elem(), on)
			delete(on, t)
			if there {
				return true
			}
		}
	}
	return false
}

// A value met first inside a struct of its cycle, which reaches its Writable only through another
// value of that struct, then met again from outside the cycle, is looked into again, and the
// Writable refuses it: what is looked into of a value depends on the structs of its cycle on the
// way to it. Values of structs on cycles of structs that embed one another, and on none, pointing
// at one another at random (each reached many ways, round cycles and not, with Writables there or
// not) are refused when a Writable embedded in them is there, and only then, as looking down every
// way to it anew finds.
func TestStructsOnCyclesReachedManyWaysFindEveryWritableThere(t *testing.T) {
	b := &rcB{rcA: &rcA{valW: &valW{}}}
	eachPath(t, "met again", &rcRoot{rcA: &rcA{rcB: b}, rcB: b}, refusedBy(t, "met again"))
	readsBack(t, "met again, no Writable", &rcRoot{rcA: &rcA{rcB: &rcB{rcA: &rcA{A: 2}}, A: 1}}, `{"A":1}`)
	types := []reflect.Type{
		reflect.TypeFor[rcA](), reflect.TypeFor[rcB](), reflect.TypeFor[rcC](), reflect.TypeFor[rcSelf](),
		reflect.TypeFor[rcD](), reflect.TypeFor[rcE](), reflect.TypeFor[rcLeaf](), reflect.TypeFor[rcRoot](),
	}
	const graphs = 3000
	if refused := refusedAsByHand(t, types, rand.New(rand.NewPCG(310, 12)), graphs); refused < graphs/5 || refused > graphs*4/5 {
		t.Errorf("%d of %d graphs held a Writable", refused, graphs)
	}
}

// ladder is the top of a ladder of structs sixteen rungs deep, each rung two structs of its own
// (rungNa and rungNb) that both embed both structs of the rung below, and the top by a pointer
// back up: every struct of it is on one cycle round the top, and each value of rung N is reached
// 2^(N-1) ways, each with a set of the structs on the way to it of its own. The top embeds a
// Writable (valW), as the structs of the bottom rung do (ptrW), which also embed fan: pointers
// back up at the a struct of each rung above, on some ways down and not others.
type (
	ladder struct {
		*rung1a
		*rung1b
		*valW
		ID int
	}
	rung1a struct {
		*rung2a
		*rung2b
		*ladder
	}
	rung1b struct {
		*rung2a
		*rung2b
		*ladder
	}
	rung2a struct {
		*rung3a
		*rung3b
		*ladder
	}
	rung2b struct {
		*rung3a
		*rung3b
		*ladder
	}
	rung3a struct {
		*rung4a
		*rung4b
		*ladder
	}
	rung3b struct {
		*rung4a
		*rung4b
		*ladder
	}
	rung4a struct {
		*rung5a
		*rung5b
		*ladder
	}
	rung4b struct {
		*rung5a
		*rung5b
		*ladder
	}
	rung5a struct {
		*rung6a
		*rung6b
		*ladder
	}
	rung5b struct {
		*rung6a
		*rung6b
		*ladder
	}
	rung6a struct {
		*rung7a
		*rung7b
		*ladder
	}
	rung6b struct {
		*rung7a
		*rung7b
		*ladder
	}
	rung7a struct {
		*rung8a
		*rung8b
		*ladder
	}
	rung7b struct {
		*rung8a
		*rung8b
		*ladder
	}
	rung8a struct {
		*rung9a
		*rung9b
		*ladder
	}
	rung8b struct {
		*rung9a
		*rung9b
		*ladder
	}
	rung9a struct {
		*rung10a
		*rung10b
		*ladder
	}
	rung9b struct {
		*rung10a
		*rung10b
		*ladder
	}
	rung10a struct {
		*rung11a
		*rung11b
		*ladder
	}
	rung10b struct {
		*rung11a
		*rung11b
		*ladder
	}
	rung11a struct {
		*rung12a
		*rung12b
		*ladder
	}
	rung11b struct {
		*rung12a
		*rung12b
		*ladder
	}
	rung12a struct {
		*rung13a
		*rung13b
		*ladder
	}
	rung12b struct {
		*rung13a
		*rung13b
		*ladder
	}
	rung13a struct {
		*rung14a
		*rung14b
		*ladder
	}
	rung13b struct {
		*rung14a
		*rung14b
		*ladder
	}
	rung14a struct {
		*rung15a
		*rung15b
		*ladder
	}
	rung14b struct {
		*rung15a
		*rung15b
		*ladder
	}
	rung15a struct {
		*rung16a
		*rung16b
		*ladder
	}
	rung15b struct {
		*rung16a
		*rung16b
		*ladder
	}
	rung16a struct {
		*ladder
		*fan
		*ptrW
	}
	rung16b struct {
		*ladder
		*fan
		*ptrW
	}
	fan struct {
		*rung1a
		*rung2a
		*rung3a
		*rung4a
		*rung5a
		*rung6a
		*rung7a
		*rung8a
		*rung9a
		*rung10a
		*rung11a
		*rung12a
		*rung13a
		*rung14a
		*rung15a
	}
)

// climb is a ladder rungs deep, its rungs below those left nil: each pointer down points at the
// value of its struct of the rung below (only the b one's, a single way down, unless both), each
// pointer back up at back(top) unless back is nil, the bottom rung's fans (when fanned) at the
// value of the a struct of each rung above, and the b struct of the bottom rung holds w.
func climb(rungs int, both, fanned bool, back func(top *ladder) *ladder, w *ptrW) *ladder {
	top := &ladder{ID: 1}
	level := []reflect.Value{reflect.ValueOf(top).Elem()}
	fanOut := reflect.New(reflect.TypeFor[fan]())
	for rung := range rungs {
		down := []reflect.Value{reflect.New(level[0].Field(0).Type().Elem()), reflect.New(level[0].Field(1).Type().Elem())}
		for _, v := range level {
			if both {
				settable(v.Field(0)).Set(down[0])
			}
			settable(v.Field(1)).Set(down[1])
		}
		if rung < fanOut.Elem().NumField() {
			settable(fanOut.Elem().Field(rung)).Set(down[0])
		}
		level = []reflect.Value{down[0].Elem(), down[1].Elem()}
		if back != nil {
			for _, v := range level {
				settable(v.FieldByName("ladder")).Set(reflect.ValueOf(back(top)))
			}
		}
	}
	if fanned {
		for _, v := range level {
			settable(v.FieldByName("fan")).Set(fanOut)
		}
	}
	if w != nil {
		settable(level[1].FieldByName("ptrW")).Set(reflect.ValueOf(w))
	}
	return top
}

// valuesLookedInto walks v, a pointer to a struct, for a Writable embedded in it that is there
// as holdsWritable does: whether one is, and how many times a value that a pointer reaches is
// looked into.
func valuesLookedInto(v any) (bool, int) {
	rv := reflect.ValueOf(v).Elem()
	info := fieldsOf(rv.Type())
	k := embedWalk{manyWays: info.manyWays, words: (info.structs + 63) / 64, top: info.embeds, topValue: rv}
	there, _ := k.holds(info.embeds, rv)
	looked := 0
	for _, whys := range k.seen {
		looked += len(whys)
	}
	return there, looked
}

// A ladder of structs sixteen rungs deep (each rung two structs of its own, both pointers down of
// each value pointing at the two values of the rung below) is looked into once for each of its 32
// values, though each is reached as many ways as there are sets of structs on the way to it: the
// ways down from a value meet no struct above it with no pointer back up there, and only the top,
// which every way has, with each pointer back up at the top, or at another top that holds a
// Writable (a struct on the way down, not looked into again). With the bottom rung's fans pointing
// back up at the a struct of each rung, met again on some ways down and not others, no value (the
// fan among them) is looked into twice either: no Writable is below them but in a struct on every
// way down. Each writes {"ID":1} in about the time its single way down takes, rather than looking
// into its values 131,070 times (1,605,632 with the fans), and a Writable at the bottom refuses
// it, by every path.
func TestLaddersOfStructsAreLookedIntoOnceForEachValue(t *testing.T) {
	other := &ladder{valW: &valW{}, ID: 2}
	for what, back := range map[string]func(*ladder) *ladder{
		"no pointer back up":               nil,
		"back up to the top":               func(top *ladder) *ladder { return top },
		"back up to a top with a Writable": func(*ladder) *ladder { return other },
	} {
		for _, fanned := range []bool{false, true} {
			what := what + ", fans: " + strconv.FormatBool(fanned)
			all := climb(16, true, fanned, back, nil)
			if there, looked := valuesLookedInto(all); there || looked > 33 {
				t.Errorf("%s: a Writable there: %v; values looked into %d times", what, there, looked)
			}
			readsBack(t, what, all, `{"ID":1}`)
			if one, many := encodingCost(climb(16, false, fanned, back, nil)), encodingCost(all); many > 16*one {
				t.Errorf("%s: 16 rungs took %v, their single way down %v", what, many, one)
			}
			bottom := what + ", a Writable at the bottom"
			eachPath(t, bottom, climb(16, true, fanned, back, &ptrW{}), refusedBy(t, bottom))
		}
	}
}

// refusedAsByHand makes graphs values of the structs types, three of each, whose embedded pointers
// point at random at one another (a third of them nil, as are those to structs not among types) or
// at Writables (one in twelve), and encodes the first value of a random one of them (every other
// time behind 70 structs, each embedding the next by a pointer, which puts the structs of types
// past the first word of a set of them). It fails t unless the value is refused when a Writable
// embedded in it is there, as thereByHand finds, and only then, and is how many were refused.
func refusedAsByHand(t *testing.T, types []reflect.Type, random *rand.Rand, graphs int) int {
	t.Helper()
	writable := map[reflect.Type]func() reflect.Value{
		reflect.TypeFor[valW](): func() reflect.Value { return reflect.ValueOf(&valW{}) },
		reflect.TypeFor[ptrW](): func() reflect.Value { return reflect.ValueOf(&ptrW{}) },
	}
	refused := 0
	for graph := range graphs {
		values := map[reflect.Type][]reflect.Value{}
		for _, ty := range types {
			values[ty] = []reflect.Value{reflect.New(ty), reflect.New(ty), reflect.New(ty)}
		}
		for _, ty := range types {
			for _, p := range values[ty] {
				for i := range ty.NumField() {
					if !ty.Field(i).Anonymous {
						continue
					}
					f := settable(p.Elem().Field(i))
					if w, ok := writable[f.Type().Elem()]; ok {
						if random.IntN(12) == 0 {
							f.Set(w())
						}
					} else if to, ok := values[f.Type().Elem()]; ok && random.IntN(3) > 0 {
						f.Set(to[random.IntN(3)])
					}
				}
			}
		}
		root := values[types[random.IntN(len(types))]][0]
		if graph%2 == 1 {
			for range 70 {
				outer := reflect.New(reflect.StructOf([]reflect.StructField{{Name: "D", Type: root.Type(), Anonymous: true}}))
				outer.Elem().Field(0).Set(root)
				root = outer
			}
		}
		there := thereByHand(root.Elem(), map[reflect.Type]bool{root.Elem().Type(): true})
		out, err := Encode(root.Interface(), false, true)
		if errors.Is(err, ErrUnsupportedWritableContainer) != there || !there && err != nil {
			t.Fatalf("a %v: %s, %v; a Writable there: %v", root.Type(), out, err, there)
		}
		if there {
			refused++
		}
	}
	return refused
}

// The values of ladders of structs (the top and the first five rungs; the top, the last five
// rungs and their fans back up at the a struct of each of them; two structs of their own each
// rung, every struct on one cycle round the top) pointing at random at one another, down a rung,
// up to the top, back up at a rung or nil, each reached many ways with a set of structs on the way
// of its own, are refused when a Writable embedded in them is there, and only then, as looking
// down every way to it anew finds.
func TestLaddersOfStructsReachedManyWaysFindEveryWritableThere(t *testing.T) {
	for i, window := range [][]any{
		{ladder{}, rung1a{}, rung1b{}, rung2a{}, rung2b{}, rung3a{}, rung3b{}, rung4a{}, rung4b{}, rung5a{}, rung5b{}},
		{ladder{}, fan{}, rung12a{}, rung12b{}, rung13a{}, rung13b{}, rung14a{}, rung14b{}, rung15a{}, rung15b{}, rung16a{}, rung16b{}},
	} {
		var types []reflect.Type
		for _, s := range window {
			types = append(types, reflect.TypeOf(s))
		}
		const graphs = 2000
		if refused := refusedAsByHand(t, types, rand.New(rand.NewPCG(310, 13+uint64(i))), graphs); refused < graphs/10 || refused > graphs*9/10 {
			t.Errorf("window %d: %d of %d graphs held a Writable", i, refused, graphs)
		}
	}
}

// orderedMarshaler is a json.Marshaler that notes that it was asked (asked), in order, and fails
// when fails is set.
type orderedMarshaler struct {
	n     int
	fails bool
}

var asked []int

func (m orderedMarshaler) MarshalJSON() ([]byte, error) {
	asked = append(asked, m.n)
	if m.fails {
		return nil, errors.New("refused " + strconv.Itoa(m.n))
	}
	return []byte(strconv.Itoa(m.n)), nil
}

// textPiece is a map key that is a TextMarshaler of its text.
type textPiece struct{ text string }

func (k textPiece) MarshalText() ([]byte, error) { return []byte(k.text), nil }

// keyPieces are what map keys are made of: bytes that aren't UTF-8 (a byte none begins with, a
// rune cut short, a surrogate, an overlong NUL, a byte that only continues one), U+FFFD and the
// runes about it, and ASCII and other UTF-8, escaped or not. Keys made of them read back alike,
// and order otherwise as they read back than as encoding/json sorts them.
var keyPieces = []string{"a", "z", "\x00", `"`, "/", "<", "\u2028", "é", "€", "\U0001F600", "\uFFFC", "\uFFFD", "\uFFFF", "\xff", "\xfe", "\xef\xbf", "\xed\xa0\x80", "\xc0\x80", "\x80"}

// A typed map's keys are ordered as they read back, each byte that isn't UTF-8 a U+FFFD, and of
// keys that read back alike only the last encoding/json writes is written, as building each key
// read back has them: maps of keys made of keyPieces at random, strings or text, are written as
// what encoding/json writes of them reads back, in every layout and at every limit, a key within
// it by what it writes read back. Each value is asked as encoding/json asks it, in the order of the
// keys as it writes them, so that what is asked, and the failure, are encoding/json's.
func TestTypedMapKeysAreOrderedAsTheyReadBack(t *testing.T) {
	readBack := func(s string) string { return string([]rune(s)) }
	random := rand.New(rand.NewPCG(310, 14))
	for range 200 {
		keys := map[string]bool{}
		for range 1 + random.IntN(8) {
			var k strings.Builder
			for range 1 + random.IntN(3) {
				k.WriteString(keyPieces[random.IntN(len(keyPieces))])
			}
			keys[k.String()] = true
		}
		var order []string
		for k := range keys {
			order = append(order, k)
		}
		slices.SortFunc(order, func(a, b string) int {
			if c := strings.Compare(readBack(a), readBack(b)); c != 0 {
				return c
			}
			return strings.Compare(a, b)
		})
		plain, texts := map[string]int{}, map[textPiece]int{}
		marshalers, failing := map[string]orderedMarshaler{}, map[textPiece]orderedMarshaler{}
		for i, k := range order {
			plain[k], texts[textPiece{k}], marshalers[k] = i, i, orderedMarshaler{n: i}
			failing[textPiece{k}] = orderedMarshaler{i, random.IntN(3) == 0}
		}
		what := strconv.Quote(strings.Join(order, " "))
		data, err := json.Marshal(plain)
		if err != nil {
			t.Fatal(err)
		}
		var generic any
		if err := json.Unmarshal(data, &generic); err != nil {
			t.Fatal(err)
		}
		want, err := Encode(generic, false, true)
		if err != nil {
			t.Fatal(err)
		}
		readsBack(t, what, plain, string(want))
		readsBack(t, what+" as text", texts, string(want))
		for _, mode := range modes {
			whole, _ := Encode(generic, mode.pretty, mode.slashes)
			for limit := 1; limit <= len(whole)+1; limit++ {
				for _, v := range []any{plain, texts} {
					got, gerr := EncodeWithin(v, mode.pretty, mode.slashes, limit)
					wanted, werr := EncodeWithin(generic, mode.pretty, mode.slashes, limit)
					if string(got) != string(wanted) || gerr != werr {
						t.Errorf("%s %T %+v at a limit of %d: %s, %v; read back: %s, %v", what, v, mode, limit, got, gerr, wanted, werr)
					}
				}
			}
		}
		for _, v := range []any{marshalers, failing} {
			asked = nil
			_, werr := json.Marshal(v)
			wanted := asked
			asked = nil
			_, err := Encode(v, false, true)
			if !slices.Equal(asked, wanted) || (err == nil) != (werr == nil) || err != nil && err.Error() != werr.Error() {
				t.Errorf("%s %T: asked %v, %v; encoding/json asks %v, %v", what, v, asked, err, wanted, werr)
			}
		}
	}
}

// tally is a json.Marshaler of how many tallies have been asked, it the last: what it writes is
// the order it was asked in.
type tally struct{}

var tallied int

func (tally) MarshalJSON() ([]byte, error) {
	tallied++
	return strconv.AppendInt(nil, int64(tallied), 10), nil
}

// keyed is a map of keys to what value has of each one's place among them: keys strings, and the
// same keys text.
func keyed[V any](keys []string, value func(int) V) []any {
	plain, texts := map[string]V{}, map[textPiece]V{}
	for i, k := range keys {
		plain[k], texts[textPiece{k}] = value(i), value(i)
	}
	return []any{plain, texts}
}

// A typed map's values are asked as encoding/json asks them, in the order of its keys as it writes
// them, though the entries are written in that of the keys read back: of "\xff" and "\uFFFF" it
// asks the value of "\uFFFF" (0xEF…) first, though "\xff" reads back as U+FFFD, before U+FFFF; of
// "\xfe" and "\xff", which read back alike, it asks both, the value of "\xfeA" between them, and
// reads back the last. Values that write the order they are asked in are written as encoding/json's
// read back, at every limit and in every layout, alone and inside an array, directly and recorded
// on a tape, keys strings or text. Values that fail fail the encoding as the first that
// encoding/json asks does, those asked being those it asks, unless the limit is passed first: at
// each limit, those asked, and the failure, are askedWithin's.
func TestTypedMapValuesAreAskedAsEncodingJSONAsksThem(t *testing.T) {
	limits := []int{1 << 10}
	for limit := range 65 {
		limits = append(limits, limit)
	}
	for _, c := range []struct {
		keys     []string
		fails    []bool
		readBack map[string]any
		asks     []int
	}{
		{[]string{"\xff", "\uFFFF"}, []bool{true, true}, map[string]any{"\uFFFD": 2.0, "\uFFFF": 1.0}, []int{1}},
		{[]string{"\xff", "\uFFFF", "\xfe", "\xfeA"}, []bool{true, false, false, true}, map[string]any{"\uFFFD": 4.0, "\uFFFDA": 3.0, "\uFFFF": 1.0}, []int{1, 2, 3}},
	} {
		what := strconv.Quote(strings.Join(c.keys, " "))
		for i, m := range keyed(c.keys, func(int) tally { return tally{} }) {
			for _, v := range []any{m, []any{m, "after"}} {
				tallied = 0
				data, err := json.Marshal(v)
				if err != nil {
					t.Fatal(err)
				}
				var generic any
				if err := json.Unmarshal(data, &generic); err != nil {
					t.Fatal(err)
				}
				if _, alone := v.(map[string]tally); alone && !reflect.DeepEqual(generic, c.readBack) {
					t.Fatalf("%s: encoding/json reads back %v", what, generic)
				}
				for _, mode := range modes {
					whole, err := Encode(generic, mode.pretty, mode.slashes)
					if err != nil {
						t.Fatal(err)
					}
					for limit := 0; limit <= len(whole)+1; limit++ {
						tallied = 0
						got, gerr := EncodeWithin(v, mode.pretty, mode.slashes, limit)
						want, werr := EncodeWithin(generic, mode.pretty, mode.slashes, limit)
						if string(got) != string(want) || gerr != werr {
							t.Errorf("%s %d %T %+v at a limit of %d: %s, %v; encoding/json read back: %s, %v", what, i, v, mode, limit, got, gerr, want, werr)
						}
					}
					tallied = 0
					recorded := NewTape(0, 0, 0)
					recorded.Writer().Any(v)
					if got, err := Encode(recorded, mode.pretty, mode.slashes); err != nil || string(got) != string(whole) {
						t.Errorf("%s %d %T %+v recorded: %s, %v; encoding/json read back: %s", what, i, v, mode, got, err, whole)
					}
				}
			}
		}
		for i, v := range keyed(c.keys, func(i int) orderedMarshaler { return orderedMarshaler{i, c.fails[i]} }) {
			asked = nil
			_, werr := json.Marshal(v)
			wanted := asked
			if werr == nil || !slices.Equal(wanted, c.asks) {
				t.Fatalf("%s %d: encoding/json asks %v, %v", what, i, wanted, werr)
			}
			for _, mode := range modes {
				for _, limit := range limits {
					within, tooLarge := askedWithin(c.keys, c.fails, i == 1, mode.pretty, mode.slashes, limit)
					asked = nil
					_, err := EncodeWithin(v, mode.pretty, mode.slashes, limit)
					if !slices.Equal(asked, within) || tooLarge && err != ErrTooLarge || !tooLarge && (err == nil || err.Error() != werr.Error() || !slices.Equal(asked, wanted)) {
						t.Errorf("%s %d %+v at a limit of %d: asked %v, %v; want %v, too large: %v (encoding/json asks %v, %v)", what, i, mode, limit, asked, err, within, tooLarge, wanted, werr)
					}
				}
			}
		}
	}
}

// askedWithin is what EncodeWithin asks of a typed map of keys to orderedMarshalers that fail as
// fails has them, at a limit (none, at 0) in a layout, and whether it is too large rather than
// failed by the last asked. The values are asked in the order of the keys as encoding/json writes
// them, each once what is written before it in that order (the entries whose keys read back as a
// later key's left out), its key as it reads back, its colon and the least a value takes are within
// the limit, and written each takes its number. Keys that are text are all asked first: one that,
// read back, passes what is left of the limit once the bracket and the least of a first entry are
// written (one with an empty key) is too large before any value is asked.
func askedWithin(keys []string, fails []bool, text, pretty, slashes bool, limit int) ([]int, bool) {
	readBack := func(s string) string { return string([]rune(s)) }
	left := math.MaxInt
	if limit > 0 {
		left = limit
	}
	colon, pad := 1, 0
	if pretty {
		colon, pad = 3, 3
	}
	// What each key writes, quotes and all.
	written := make([]int, len(keys))
	for i, k := range keys {
		s, _ := Encode(readBack(k), false, slashes)
		written[i] = len(s)
		if text && written[i]-2 > left-(1+pad+2+colon+1) {
			return nil, true
		}
	}
	order := make([]int, len(keys))
	for i := range order {
		order[i] = i
	}
	slices.SortFunc(order, func(a, b int) int { return strings.Compare(keys[a], keys[b]) })
	var asks []int
	used, comma := 1, 0
	for j, i := range order {
		if used+comma+pad+written[i]+colon+1 > left {
			return asks, true
		}
		asks = append(asks, i)
		if fails[i] {
			return asks, false
		}
		if slices.ContainsFunc(order[j+1:], func(l int) bool { return readBack(keys[l]) == readBack(keys[i]) }) {
			continue
		}
		used += comma + pad + written[i] + colon + len(strconv.Itoa(i))
		if used > left {
			return asks, true
		}
		comma = 1
	}
	return asks, false
}

// A typed map's value whose key reads back as a later key's, which is written instead, is asked
// where encoding/json asks it once that key, the bytes before it, its colon and the least a value
// takes would be within the limit written there, as a value written is, and not before: below
// that the map is too large with nothing more asked. Of "\xfe" (its value refused) and "\xff",
// alike as U+FFFD, the value of "\xfe" is asked from a limit of 8 ({"�":0 compactly), 13 pretty;
// after "a" (asked from 6 and 11), from 14 and 24; inside an array, from 9 and 19. Keys that are
// text alike, "k" twice, are asked from 6 and 11. Keys that are text are all asked before any
// value, and none is until each would fit as the first: "a" is asked from 8 and 13 among keys of
// text that read back as U+FFFD. Recorded on a tape, which has no limit, each is asked and fails
// it.
func TestTypedMapValuesOfKeysReadBackAsAnothersAreAskedWithinTheLimit(t *testing.T) {
	refused := orderedMarshaler{1, true}
	for _, c := range []struct {
		what string
		v    any
		// from is the least limit at which each value encoding/json asks is asked, compactly and
		// pretty, in the order it asks them (asks): the last is refused.
		from [][2]int
		asks []int
	}{
		{"alone", map[string]orderedMarshaler{"\xfe": refused, "\xff": {2, false}}, [][2]int{{8, 13}}, []int{1}},
		{"text alone", map[textPiece]orderedMarshaler{{"\xfe"}: refused, {"\xff"}: {2, false}}, [][2]int{{8, 13}}, []int{1}},
		{"after a", map[string]orderedMarshaler{"a": {0, false}, "\xfe": refused, "\xff": {2, false}}, [][2]int{{6, 11}, {14, 24}}, []int{0, 1}},
		{"text after a", map[textPiece]orderedMarshaler{{"a"}: {0, false}, {"\xfe"}: refused, {"\xff"}: {2, false}}, [][2]int{{8, 13}, {14, 24}}, []int{0, 1}},
		{"inside an array", []any{map[string]orderedMarshaler{"\xfe": refused, "\xff": {2, false}}}, [][2]int{{9, 19}}, []int{1}},
		{"text alike", map[sameText]orderedMarshaler{{0}: refused, {1}: refused}, [][2]int{{6, 11}}, []int{1}},
	} {
		asked = nil
		_, werr := json.Marshal(c.v)
		if werr == nil || !slices.Equal(asked, c.asks) {
			t.Fatalf("%s: encoding/json asks %v, %v", c.what, asked, werr)
		}
		for _, mode := range modes {
			layout := 0
			if mode.pretty {
				layout = 1
			}
			for limit := range 33 {
				want := c.asks
				if limit > 0 {
					want = nil
					for j, from := range c.from {
						if limit >= from[layout] {
							want = c.asks[:j+1]
						}
					}
				}
				asked = nil
				out, err := EncodeWithin(c.v, mode.pretty, mode.slashes, limit)
				if len(want) == len(c.asks) {
					if out != nil || err == nil || err.Error() != werr.Error() || !slices.Equal(asked, want) {
						t.Errorf("%s %+v at a limit of %d: %s, asked %v, %v; want %v, %v", c.what, mode, limit, out, asked, err, want, werr)
					}
				} else if out != nil || err != ErrTooLarge || !slices.Equal(asked, want) {
					t.Errorf("%s %+v at a limit of %d: %s, asked %v, %v; want %v, too large", c.what, mode, limit, out, asked, err, want)
				}
			}
		}
		asked = nil
		recorded := NewTape(0, 0, 0)
		recorded.Writer().Any(c.v)
		if err := recorded.Err(); err == nil || err.Error() != werr.Error() || !slices.Equal(asked, c.asks) {
			t.Errorf("%s recorded: asked %v, %v; want %v, %v", c.what, asked, err, c.asks, werr)
		}
	}
}

// sameText is a map key whose MarshalText is "k", whatever it is.
type sameText struct{ n int }

func (sameText) MarshalText() ([]byte, error) { return []byte("k"), nil }

// permuted is a typed map whose keys encoding/json writes in one order and that read back in
// another: the i-th it writes, "\x80"+i (a byte that isn't UTF-8, so that every key reads back
// as U+FFFD and then its letter), reads back place[i]-th, a letter from "a", its value value(i).
func permuted[V any](place []int, value func(int) V) map[string]V {
	m := make(map[string]V, len(place))
	for i, p := range place {
		m[string([]byte{0x80 + byte(i), 'a' + byte(p)})] = value(i)
	}
	return m
}

// placements are orders keys are read back in, from the order encoding/json writes them in: every
// order of 2, 3 and 4 keys, and of 8 keys the same, reversed, rotated one way and the other,
// evens before odds, and at random.
func placements() [][]int {
	var all [][]int
	var each func(place []int, k int)
	each = func(place []int, k int) {
		if k == len(place) {
			all = append(all, slices.Clone(place))
			return
		}
		for i := k; i < len(place); i++ {
			place[k], place[i] = place[i], place[k]
			each(place, k+1)
			place[k], place[i] = place[i], place[k]
		}
	}
	for _, n := range []int{2, 3, 4} {
		place := make([]int, n)
		for i := range place {
			place[i] = i
		}
		each(place, 0)
	}
	const n = 8
	same, reversed, ahead, behind, parity := make([]int, n), make([]int, n), make([]int, n), make([]int, n), make([]int, n)
	for i := range n {
		same[i], reversed[i], ahead[i], behind[i] = i, n-1-i, (i+1)%n, (i+n-1)%n
		parity[i] = i/2 + i%2*(n/2)
	}
	all = append(all, same, reversed, ahead, behind, parity)
	random := rand.New(rand.NewPCG(310, 15))
	for range 16 {
		all = append(all, random.Perm(n))
	}
	return all
}

// A typed map's entries, written in the order encoding/json writes its keys and read back in
// another, are put in that order in place, within what the map writes: of 2, 3, 4 and 8 keys in
// each order placements has, their values strings, arrays, maps of keys in another order and
// arrays of those, each of another size, the map is written as encoding/json's read back in every
// layout into a buffer with room for it and no more, at a limit of its size (a byte less is too
// large), which the buffer keeps, and recorded on a tape with room for its tokens, strings and
// numbers and no more, which the tape keeps.
func TestTypedMapEntriesAreReorderedInPlace(t *testing.T) {
	for _, place := range placements() {
		inner := func(i int) []int {
			p := slices.Clone(place)
			slices.Reverse(p)
			return p[:1+i%len(p)]
		}
		for what, v := range map[string]any{
			"strings": permuted(place, func(i int) string { return strings.Repeat("a/", 1+3*i) }),
			"arrays":  permuted(place, func(i int) []int { return make([]int, i) }),
			"maps":    permuted(place, func(i int) map[string]string { return permuted(inner(i), strconv.Itoa) }),
			"arrays of maps": permuted(place, func(i int) []map[string]int {
				return []map[string]int{permuted(inner(i), func(j int) int { return j }), nil, permuted(place, func(j int) int { return i * j })}
			}),
		} {
			what := fmt.Sprintf("%s %v", what, place)
			data, err := json.Marshal(v)
			if err != nil {
				t.Fatal(err)
			}
			var generic any
			if err := json.Unmarshal(data, &generic); err != nil {
				t.Fatal(err)
			}
			for _, mode := range modes {
				want, err := Encode(generic, mode.pretty, mode.slashes)
				if err != nil {
					t.Fatal(err)
				}
				e := &encoder{pretty: mode.pretty, escapeSlash: mode.slashes, limit: len(want)}
				e.buf = *bytes.NewBuffer(make([]byte, 0, len(want)))
				try(t, what, func() { e.value(v, 0) })
				if e.err != nil || e.buf.String() != string(want) || e.buf.Cap() != len(want) {
					t.Errorf("%s %+v: %s, %v, a buffer of %d bytes; want %s, %d bytes", what, mode, e.buf.Bytes(), e.err, e.buf.Cap(), want, len(want))
				}
				if out, err := EncodeWithin(v, mode.pretty, mode.slashes, len(want)-1); out != nil || err != ErrTooLarge {
					t.Errorf("%s %+v a byte short: %s, %v", what, mode, out, err)
				}
				counted := NewTape(0, 0, 0)
				counted.Writer().Any(v)
				tape := NewTape(len(counted.kinds), len(counted.strs), len(counted.nums))
				try(t, what, func() { tape.Writer().Any(v) })
				got, err := Encode(tape, mode.pretty, mode.slashes)
				if err != nil || string(got) != string(want) || cap(tape.kinds) != len(counted.kinds) || cap(tape.strs) != len(counted.strs) || cap(tape.nums) != len(counted.nums) {
					t.Errorf("%s %+v recorded: %s, %v, room for %d tokens, %d strings, %d numbers; want %s, %d, %d, %d", what, mode, got, err, cap(tape.kinds), cap(tape.strs), cap(tape.nums), want, len(counted.kinds), len(counted.strs), len(counted.nums))
				}
			}
		}
	}
}

// Of entries ranked 0, 1, 2, 4, 3, 5, 6, 7 only the two at 3 and 4 swap places, so reordering
// them with 4 MiB at rank 5, which a merge's empty side is rotated about, takes as long as with
// 4 MiB at rank 7, which nothing is.
func BenchmarkReorderAboutALargeEntry(b *testing.B) {
	ranks := []int{0, 1, 2, 4, 3, 5, 6, 7}
	for _, large := range []int{5, 7} {
		b.Run(fmt.Sprintf("at rank %d", large), func(b *testing.B) {
			entries := make([]placed, len(ranks))
			var size mark
			for i, r := range ranks {
				entries[i] = placed{r, mark{1}}
				if r == large {
					entries[i].size = mark{4 << 20}
				}
				size = size.plus(entries[i].size)
			}
			w := &Writer{e: &encoder{}}
			w.e.buf = *bytes.NewBuffer(make([]byte, size[0]))
			written := make([]placed, len(entries))
			for b.Loop() {
				copy(written, entries)
				w.sortPlaced(mark{}, written)
			}
		})
	}
}

// A typed map's keys that read back in the order encoding/json writes them, those that read back
// alike side by side among them ("\xfe" then "\xff", "\x80" then "\uFFFD": the last is read back),
// are not ranked: readBackRanks allocates nothing for them, no place for each key nor for each
// entry. A map of such keys none alike allocates what one of ASCII keys does.
func TestTypedMapKeysReadBackInOrderAreNotRanked(t *testing.T) {
	for _, keys := range [][]string{
		{"c", "\xfe", "\xff"},
		{"c", "\x80", "\uFFFD"},
		{"\xfe", "\xfeA", "\xff\xff"},
	} {
		list := make([]entry, len(keys))
		for i, k := range keys {
			list[i] = entry{key: k, valid: utf8.ValidString(k)}
		}
		var ranked bool
		if n := testing.AllocsPerRun(100, func() {
			ranks, written := readBackRanks(list)
			ranked = ranks != nil || written != nil
		}); n != 0 || ranked {
			t.Errorf("%q: %v allocations, ranked: %v", keys, n, ranked)
		}
	}
	ascii := map[string]int{"a": 1, "b": 2, "c": 3}
	inOrder := map[string]int{"\xfe": 1, "\xfeA": 2, "\xff\xff": 3}
	for _, mode := range modes {
		want := testing.AllocsPerRun(100, func() { Encode(ascii, mode.pretty, mode.slashes) })
		if got := testing.AllocsPerRun(100, func() { Encode(inOrder, mode.pretty, mode.slashes) }); got != want {
			t.Errorf("%+v: %v allocations; ASCII keys, %v", mode, got, want)
		}
	}
}

// A typed map's key that isn't UTF-8 is within the limit by what it writes, a U+FFFD (three bytes)
// for each byte that isn't UTF-8, before it is built so: 8 KiB of them past a limit of 8 (or 16,
// which a pretty object opens within) is too large having allocated what 8 KiB of ASCII does, a
// few dozen bytes, not the 24 KiB it reads back as and more; recorded on a tape, it is not built
// either.
func TestTypedMapKeysThatArentUTF8AreNotBuilt(t *testing.T) {
	for what, v := range map[string]any{
		"not UTF-8": map[string]int{strings.Repeat("\xff", 8192): 1},
		"ASCII":     map[string]int{strings.Repeat("a", 8192): 1},
	} {
		for _, limit := range []int{8, 16} {
			for _, mode := range modes {
				var err error
				if n := bytesPerRun(100, func() { _, err = EncodeWithin(v, mode.pretty, mode.slashes, limit) }); err != ErrTooLarge || n > 1<<10 {
					t.Errorf("%s %+v at a limit of %d: %d bytes allocated, %v", what, mode, limit, n, err)
				}
			}
		}
		if n := bytesPerRun(100, func() { NewTape(0, 0, 0).Writer().Any(v) }); n > 1<<10 {
			t.Errorf("%s: %d bytes allocated recording it", what, n)
		}
	}
}

// heldText is a map key whose MarshalText hands out the bytes it points at, as they are: asking it
// allocates nothing.
type heldText struct{ text *[]byte }

func (k heldText) MarshalText() ([]byte, error) { return *k.text, nil }

// A typed map's key that a TextMarshaler writes is within the limit by what it writes before it is
// copied: 8 KiB and 64 KiB of bytes that aren't UTF-8, handed out as they are, past a limit of 8
// (or 16, which a pretty object opens within) are too large having allocated a few dozen bytes,
// not a copy of them.
func TestTypedMapKeysOfTextPastTheLimitAreNotCopied(t *testing.T) {
	for _, n := range []int{8 << 10, 64 << 10} {
		text := []byte(strings.Repeat("\xff", n))
		v := map[heldText]int{{&text}: 1}
		for _, limit := range []int{8, 16} {
			for _, mode := range modes {
				var err error
				if got := bytesPerRun(100, func() { _, err = EncodeWithin(v, mode.pretty, mode.slashes, limit) }); err != ErrTooLarge || got > 1<<10 {
					t.Errorf("%d bytes %+v at a limit of %d: %d bytes allocated, %v", n, mode, limit, got, err)
				}
			}
		}
	}
}

// sharedText is a map key whose MarshalText writes its text into the bytes it handed out last, and
// hands out those: what it handed out for one key is another's once that is asked.
type sharedText struct{ text string }

var shared = make([]byte, 0, 64)

func (k sharedText) MarshalText() ([]byte, error) {
	shared = append(shared[:0], k.text...)
	return shared, nil
}

// A typed map's keys that TextMarshalers write into the same bytes are each written as its own, as
// encoding/json, which copies each before it asks the next, writes them: in every layout, at every
// limit, directly and recorded on a tape.
func TestTypedMapKeysOfTextAreCopiedBeforeTheNextIsAsked(t *testing.T) {
	v := map[sharedText]int{}
	for i, k := range []string{"", "a", "b", "zz", "/", "é", "\xff", "\xfe", "\uFFFF", "\uFFFD"} {
		v[sharedText{k}] = i
	}
	data, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	var generic any
	if err := json.Unmarshal(data, &generic); err != nil {
		t.Fatal(err)
	}
	want, err := Encode(generic, false, true)
	if err != nil {
		t.Fatal(err)
	}
	readsBack(t, "shared text", v, string(want))
	for _, mode := range modes {
		whole, _ := Encode(generic, mode.pretty, mode.slashes)
		for limit := 1; limit <= len(whole)+1; limit++ {
			got, gerr := EncodeWithin(v, mode.pretty, mode.slashes, limit)
			wanted, werr := EncodeWithin(generic, mode.pretty, mode.slashes, limit)
			if string(got) != string(wanted) || gerr != werr {
				t.Errorf("%+v at a limit of %d: %s, %v; read back: %s, %v", mode, limit, got, gerr, wanted, werr)
			}
		}
	}
}

// Where an int is 32 bits, a typed map's key of 715,827,883 bytes that aren't UTF-8, which read
// back as 2,147,483,649 bytes (past what an int holds), is too large at a limit of the most an
// int holds, rather than built.
func TestTypedMapKeysReadBackPastWhatAnIntHoldsAreTooLarge(t *testing.T) {
	if bits.UintSize != 32 {
		t.Skip("an int of 64 bits holds the size any key reads back as")
	}
	key := make([]byte, 715_827_883)
	for i := range key {
		key[i] = 0xff
	}
	v := map[string]int{unsafe.String(&key[0], len(key)): 1}
	try(t, "key", func() {
		if out, err := EncodeWithin(v, false, false, math.MaxInt); err != ErrTooLarge || out != nil {
			t.Errorf("%.30s, %v", out, err)
		}
	})
}
