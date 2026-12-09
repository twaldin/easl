package swiftjson

import (
	"math"
	"math/rand/v2"
	"sort"
	"strconv"
	"strings"
	"sync"
	"testing"
	"unicode/utf8"
)

// reference is the encoder written the plain way, a rune and a key at a time: what Encode's
// runs of unescaped bytes, shared key scratch and integer fast path must write the same as.
func reference(sb *strings.Builder, v any, pretty, slashes bool, depth int) {
	indent := func(depth int) {
		sb.WriteByte('\n')
		sb.WriteString(strings.Repeat("  ", depth))
	}
	switch x := v.(type) {
	case nil:
		sb.WriteString("null")
	case bool:
		sb.WriteString(strconv.FormatBool(x))
	case float64:
		switch abs := math.Abs(x); {
		case x == 0 && math.Signbit(x):
			sb.WriteString("-0")
		case x == 0:
			sb.WriteString("0")
		case abs > 1<<53 || abs < 1e-4:
			sb.WriteString(strconv.FormatFloat(x, 'e', -1, 64))
		default:
			sb.WriteString(strconv.FormatFloat(x, 'f', -1, 64))
		}
	case string:
		sb.WriteByte('"')
		for i := 0; i < len(x); {
			r, size := utf8.DecodeRuneInString(x[i:])
			i += size
			switch {
			case r == utf8.RuneError || r >= utf8.RuneSelf:
				sb.WriteRune(r)
			case r == '"':
				sb.WriteString(`\"`)
			case r == '\\':
				sb.WriteString(`\\`)
			case r == '/' && slashes:
				sb.WriteString(`\/`)
			case r == '\n':
				sb.WriteString(`\n`)
			case r == '\r':
				sb.WriteString(`\r`)
			case r == '\t':
				sb.WriteString(`\t`)
			case r == '\b':
				sb.WriteString(`\b`)
			case r == '\f':
				sb.WriteString(`\f`)
			case r < 0x20:
				sb.WriteString(`\u00` + string("0123456789abcdef"[r>>4]) + string("0123456789abcdef"[r&0xf]))
			default:
				sb.WriteRune(r)
			}
		}
		sb.WriteByte('"')
	case []any:
		sb.WriteByte('[')
		if len(x) == 0 && pretty {
			sb.WriteByte('\n') // an empty container's lines are blank
			indent(depth)
		}
		for i, item := range x {
			if i > 0 {
				sb.WriteByte(',')
			}
			if pretty {
				indent(depth + 1)
			}
			reference(sb, item, pretty, slashes, depth+1)
		}
		if len(x) > 0 && pretty {
			indent(depth)
		}
		sb.WriteByte(']')
	case map[string]any:
		sb.WriteByte('{')
		if len(x) == 0 && pretty {
			sb.WriteByte('\n')
			indent(depth)
		}
		keys := make([]string, 0, len(x))
		for k := range x {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for i, k := range keys {
			if i > 0 {
				sb.WriteByte(',')
			}
			if pretty {
				indent(depth + 1)
			}
			reference(sb, k, pretty, slashes, depth)
			sb.WriteString(map[bool]string{true: " : ", false: ":"}[pretty])
			reference(sb, x[k], pretty, slashes, depth+1)
		}
		if len(x) > 0 && pretty {
			indent(depth)
		}
		sb.WriteByte('}')
	}
}

// randomValue is a seeded JSON value whose strings hold what an escape or a run could get wrong.
func randomValue(rng *rand.Rand, depth int) any {
	pieces := []string{"a", "word", " ", "/", "\"", "\\", "\n", "\r\t\b\f", "\x00", "\x1f", "\x7f", "é", "☃", "𐀀", "\ufffd", "\xff", "\xe3\x80", "\xed\xa0\x80", "a/b"}
	switch k := rng.IntN(10); {
	case k < 3:
		var sb strings.Builder
		for range rng.IntN(12) {
			sb.WriteString(pieces[rng.IntN(len(pieces))])
		}
		return sb.String()
	case k < 5:
		return []float64{0, math.Copysign(0, -1), 3, -3, 0.5, 1e-4, 9.99e-5, 1 << 53, 1<<53 + 2, -1 << 53, 1e21, 123456789, 72.333, float64(rng.IntN(2000) - 1000), rng.Float64() * 1e6}[rng.IntN(15)]
	case k < 6:
		return rng.IntN(2) == 0
	case k < 7:
		return nil
	case k < 8 || depth > 3:
		return float64(rng.IntN(1000))
	case k < 9:
		list := make([]any, rng.IntN(5))
		for i := range list {
			list[i] = randomValue(rng, depth+1)
		}
		return list
	default:
		m := map[string]any{}
		for range rng.IntN(40) {
			key := randomValue(rng, 9)
			if s, ok := key.(string); ok {
				m[s] = randomValue(rng, depth+1)
			} else {
				m[strconv.Itoa(rng.IntN(100))] = randomValue(rng, depth+1)
			}
		}
		return m
	}
}

func TestEncodeWritesWhatTheReferenceWrites(t *testing.T) {
	rng := rand.New(rand.NewPCG(7, 7))
	for n := range 3000 {
		v := randomValue(rng, 0)
		for _, pretty := range []bool{false, true} {
			for _, slashes := range []bool{false, true} {
				var want strings.Builder
				reference(&want, v, pretty, slashes, 0)
				got, err := Encode(v, pretty, slashes)
				if err != nil {
					t.Fatalf("case %d: %v", n, err)
				}
				if string(got) != want.String() {
					t.Fatalf("case %d (pretty %v, slashes %v):\n got %q\nwant %q", n, pretty, slashes, got, want.String())
				}
			}
		}
	}
}

// Encoders and their buffers are reused: what one encoding leaves behind (its output, a failure
// halfway, keys of a map it was inside of) never shows in the next, in any goroutine.
func TestEncodeIsIndependentOfOtherEncodings(t *testing.T) {
	rng := rand.New(rand.NewPCG(11, 11))
	values := make([]any, 200)
	wants := make([]string, len(values))
	for i := range values {
		values[i] = randomValue(rng, 0)
		var want strings.Builder
		reference(&want, values[i], false, true, 0)
		wants[i] = want.String()
	}
	broken := map[string]any{"a": map[string]any{"b": []any{math.NaN()}}, "z": "x"}
	var wg sync.WaitGroup
	for g := range 8 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for round := range 20 {
				for i, v := range values {
					if (i+g+round)%7 == 0 {
						if _, err := Encode(broken, false, true); err == nil {
							t.Error("NaN encoded")
						}
						if _, err := EncodeWithin(v, false, true, 3); err == nil && wants[i] != "" && len(wants[i]) > 3 {
							t.Error("output past its limit")
						}
					}
					got, err := Encode(v, false, true)
					if err != nil || string(got) != wants[i] {
						t.Errorf("value %d: got %q (%v), want %q", i, got, err, wants[i])
						return
					}
					clear(got) // the caller's bytes are its own
				}
			}
		}()
	}
	wg.Wait()
}

// One wide map must not leave every later encoding clearing and holding its room for keys.
func TestEncodeKeepsNoMoreThanItShould(t *testing.T) {
	wide := make(map[string]any, 32768)
	for i := range 32768 {
		wide["k"+strconv.Itoa(i)] = true
	}
	if _, err := Encode(wide, false, true); err != nil {
		t.Fatal(err)
	}
	// Pooled encoders are per-P: probe the one this goroutine gets back.
	e := encoders.Get().(*encoder)
	if cap(e.keys) > maxKeptKeys || e.keysUsed != 0 || len(e.keys) != 0 {
		t.Errorf("a pooled encoder kept %d slots of keys (%d used, %d held)", cap(e.keys), e.keysUsed, len(e.keys))
	}
	encoders.Put(e)
	if n := testing.AllocsPerRun(100, func() { Encode(true, false, true) }); n > 1 {
		t.Errorf("a small encoding allocated %v times after a wide one", n)
	}
}
