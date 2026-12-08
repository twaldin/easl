package board

import (
	"unicode/utf8"
	"unsafe"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
)

// Blanks is whether names and titles past an inbox batch are blank (measure.IsBlank), each
// classified with the registry's lock let go (ClassifyBlanks) and known under it by the string
// itself, its bytes and length: none of its bytes is read under the lock. An entry keeps its
// string, so its bytes are no other string's while it is held.
type Blanks map[blankKey]blankEntry

type blankKey struct {
	data *byte
	n    int
}

type blankEntry struct {
	s     string
	blank bool
}

// maxBlanks is how many long strings Blanks holds; past that it starts over.
const maxBlanks = 64

// Blank is whether s is blank; known false: s is past an inbox batch, opens and closes with
// whitespace, and blanks lacks it.
func (blanks Blanks) Blank(s string) (blank, known bool) {
	if len(s) <= InboxBytes {
		return measure.IsBlank(s), true
	}
	first, _ := utf8.DecodeRuneInString(s)
	last, _ := utf8.DecodeLastRuneInString(s)
	if !measure.IsWS(first) || !measure.IsWS(last) {
		return false, true
	}
	e, ok := blanks[blankKey{unsafe.StringData(s), len(s)}]
	return e.blank, ok
}

// ClassifyBlanks is whether each of ss is blank, worked out with no lock held.
func ClassifyBlanks(ss []string) []bool {
	blank := make([]bool, len(ss))
	for i, s := range ss {
		blank[i] = measure.IsBlank(s)
	}
	return blank
}

// Add records ss as ClassifyBlanks classified them.
func (blanks Blanks) Add(ss []string, blank []bool) {
	if len(blanks)+len(ss) > maxBlanks {
		clear(blanks)
	}
	for i, s := range ss {
		blanks[blankKey{unsafe.StringData(s), len(s)}] = blankEntry{s, blank[i]}
	}
}

// unclassified adds ss, long strings blanks lacks, to Unclassified, each once.
func (senders *Senders) unclassified(ss []string) {
	for _, s := range ss {
		if key := (blankKey{unsafe.StringData(s), len(s)}); !senders.pending[key] {
			senders.pending[key] = true
			senders.Unclassified = append(senders.Unclassified, s)
		}
	}
}

// SenderLabelUnknown: m's terminal sender's label turns on a long name or title blanks lacks.
func SenderLabelUnknown(m Message, boards []*Board, blanks Blanks) bool {
	if m.HTML != "" || m.From == "" {
		return false
	}
	for _, b := range boards {
		if tile, ok := b.objects[m.From]; ok {
			_, unknown := labelOf(tile, blanks)
			return unknown != nil
		}
	}
	return false
}

// labelOf is PromptLabel(terminal) through blanks; unknown: the name or title past an inbox
// batch that blanks lacks and the label turns on, so no label.
func labelOf(terminal model.Object, blanks Blanks) (label string, unknown []string) {
	for _, key := range []string{"name", "title"} {
		s, ok := terminal.Props[key].(string)
		if !ok {
			continue
		}
		blank, known := blanks.Blank(s)
		switch {
		case !known:
			unknown = append(unknown, s)
		case !blank && unknown == nil:
			return s, nil
		}
	}
	if unknown != nil {
		return "", unknown
	}
	return "Terminal", nil
}
