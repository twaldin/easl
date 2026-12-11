package router

import (
	"math"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/board"
)

// renderedItems is a named slice: a typed value, not the generic form.
type renderedItems []any

// An item whose text outgrows a batch doesn't fit, whatever follows the text, the same whether
// it is held by the generic form or a typed value: a NaN after it is never looked at.
func TestRenderedBytesOfAnItemPastABatchIsUnfitAlike(t *testing.T) {
	long := strings.Repeat("x", board.InboxBytes)
	for what, v := range map[string]any{
		"generic":         []any{long, math.NaN()},
		"named slice":     renderedItems{long, math.NaN()},
		"typed in fields": struct{ Text, Then any }{long, math.NaN()},
	} {
		if n, fits := renderedBytes(map[string]any{"text": v}); fits || n != 0 {
			t.Errorf("%s: %d bytes, fits %v", what, n, fits)
		}
	}
}
