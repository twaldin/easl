package measure

import (
	"reflect"
	"testing"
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
