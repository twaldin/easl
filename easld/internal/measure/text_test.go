package measure

import (
	"math/rand/v2"
	"reflect"
	"strings"
	"testing"
	"time"
)

// NoteLinesHead and FirstLineLF read what NoteLines and SplitLFOmittingEmpty split, CRLF,
// trailing newlines and empty lines included.
func TestLineHeadsReadWhatTheSplitsSplit(t *testing.T) {
	for _, text := range []string{"", "\n", "\n\n", "a", "a\n", "a\n\n", "\na", "\n\nab\ncd", "a\r\nb", "a\r\n", "a\r", "a\r\r\n", "a\n\r", "\r\n\r\nx\n", "a\nb\nc\nd\n", "\r", "x\n\r\n"} {
		lines := NoteLines(text)
		for n := range len(lines) + 2 {
			head, total := NoteLinesHead(text, n)
			if want := lines[:min(n, len(lines))]; total != len(lines) || len(head) != len(want) || (len(want) > 0 && !reflect.DeepEqual(head, want)) {
				t.Errorf("NoteLinesHead(%q, %d) = %q, %d; NoteLines %q", text, n, head, total, lines)
			}
		}
		pieces := SplitLFOmittingEmpty(text)
		line, ok := FirstLineLF(text)
		if ok != (len(pieces) > 0) || (ok && line != pieces[0]) {
			t.Errorf("FirstLineLF(%q) = %q, %v; SplitLFOmittingEmpty %q", text, line, ok, pieces)
		}
	}
}

// IsBlank is TrimWS(s) == "": long runs of each whitespace width, a run cut off mid-rune, a
// stray byte or letter past a compared run, and random mixes of them.
func TestIsBlankIsTrimWSEmpty(t *testing.T) {
	pieces := []string{" ", "\t", "\u00a0", "\u3000", "\U00010000", "a", "\xe3", "\x80", "\n"}
	cases := []string{"", " ", "\t", "a", "\xe3\x80", strings.Repeat("\u3000", 300) + "\xe3\x80",
		strings.Repeat(" ", 1000) + "a", strings.Repeat("\u00a0", 500) + "\x80", strings.Repeat(" \t", 400),
		strings.Repeat("\u3000", 64) + "a" + strings.Repeat("\u3000", 400), strings.Repeat("\u2000 ", 300)}
	random := rand.New(rand.NewPCG(1, 2))
	for range 2000 {
		var b strings.Builder
		for range random.IntN(40) {
			b.WriteString(strings.Repeat(pieces[random.IntN(4)], random.IntN(300)))
			if random.IntN(4) == 0 {
				b.WriteString(pieces[random.IntN(len(pieces))])
			}
		}
		cases = append(cases, b.String())
	}
	for _, s := range cases {
		if IsBlank(s) != (TrimWS(s) == "") {
			t.Fatalf("IsBlank(%.80q) = %v (len %d)", s, IsBlank(s), len(s))
		}
	}
}

// IsBlank reads 24 MiB of whitespace of each width in under 10 ms.
func TestIsBlankIsFast(t *testing.T) {
	for _, ws := range []string{" ", "\t", "\u00a0", "\u3000"} {
		s := strings.Repeat(ws, (24<<20)/len(ws))
		started := time.Now()
		if !IsBlank(s) {
			t.Fatalf("%q run not blank", ws)
		}
		if took := time.Since(started); !raceDetector && took > 10*time.Millisecond {
			t.Fatalf("%q: %v", ws, took)
		}
	}
}
