package mention

import (
	"reflect"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/measure"
)

// noteBody reads a group member note's body as memberDetail's join of its nonblank lines does,
// CR and CRLF included.
func TestNoteBodyReadsWhatTheJoinedBodySplits(t *testing.T) {
	for _, markdown := range []string{"", "t", "t\n", "t\n\n  \nbody", "t\na\nb\nc\nd\ne\nf\ng\nh", "t\nx\r\r", "t\nx\r\r\n\ny", "\n\nfirst",
		"t\na\r\nb\r\n", "t\n\t\n", "t\nlast\r", "t\n\r", "t\nx\r\ny\r", "title\nbody\n\r\r", "title\nbody\r\r", "title\n\r\r\nbody\n\r\r"} {
		for _, skip := range []bool{false, true} {
			source := measure.NoteLines(markdown)
			if skip {
				source = source[1:]
			}
			var body []string
			for _, l := range source {
				if measure.TrimWS(l) != "" {
					body = append(body, l)
				}
			}
			want := measure.NoteLines(strings.Join(body, "\n"))
			for _, limit := range []int{1, 2, 6} {
				if head, total := noteBody(markdown, skip, limit); total != len(want) || !reflect.DeepEqual(head, want[:min(limit, len(want))]) {
					t.Errorf("noteBody(%q, %v, %d) = %q, %d; joined %q", markdown, skip, limit, head, total, want)
				}
			}
		}
	}
}
