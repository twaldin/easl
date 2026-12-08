package board

import (
	"crypto/sha256"
	"unicode/utf8"
	"unsafe"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
)

// Labels is one call's (an inbox poll's, a prompt's, a serving of waiting polls') knowledge of
// senders' names and titles too long to read under the registry's lock, learnt with it let go
// (Learn): whether each is blank, and a digest of each name compared with another. It is known
// by the string itself, its bytes and length, and holds those strings, so their bytes are no
// other string's, until the call drops it.
type Labels struct {
	blank  map[stringKey]knownBlank
	digest map[stringKey]knownDigest
}

type stringKey struct {
	data *byte
	n    int
}

type knownBlank struct {
	s     string
	blank bool
}

type knownDigest struct {
	s   string
	sum [sha256.Size]byte
}

func keyOf(s string) stringKey { return stringKey{unsafe.StringData(s), len(s)} }

// NewLabels is a call's empty Labels.
func NewLabels() *Labels {
	return &Labels{blank: map[stringKey]knownBlank{}, digest: map[stringKey]knownDigest{}}
}

// lockBudget is how many bytes of senders' names and titles one Senders, one lock hold, reads:
// one past it waits for Learn.
const lockBudget = 64 << 10

// Learn learns, with no lock held, what senders could not read under it.
func (labels *Labels) Learn(senders *Senders) {
	for k, s := range senders.unblanked {
		labels.blank[k] = knownBlank{s, measure.IsBlank(s)}
	}
	for k, s := range senders.undigested {
		labels.digest[k] = knownDigest{s, sha256.Sum256(unsafe.Slice(unsafe.StringData(s), len(s)))}
	}
}

// Unlearnt: senders met a name or title it could not read under the lock (Learn learns it).
func (senders *Senders) Unlearnt() bool {
	return len(senders.unblanked) > 0 || len(senders.undigested) > 0
}

// blank is whether s is blank (measure.IsBlank); known false: Learn learns it.
func (senders *Senders) blank(s string) (blank, known bool) {
	if e, ok := senders.labels.blank[keyOf(s)]; ok {
		return e.blank, true
	}
	if s == "" {
		return true, true
	}
	first, _ := utf8.DecodeRuneInString(s)
	last, _ := utf8.DecodeLastRuneInString(s)
	switch {
	case !measure.IsWS(first) || !measure.IsWS(last):
		return false, true
	case len(s) <= senders.budget:
		senders.budget -= len(s)
		return measure.IsBlank(s), true
	}
	senders.unblanked[keyOf(s)] = s
	return false, false
}

// equal is a == b; known false: Learn learns their digests.
func (senders *Senders) equal(a, b string) (equal, known bool) {
	if len(a) != len(b) {
		return false, true
	}
	if unsafe.StringData(a) == unsafe.StringData(b) {
		return true, true
	}
	da, aKnown := senders.labels.digest[keyOf(a)]
	db, bKnown := senders.labels.digest[keyOf(b)]
	switch {
	case aKnown && bKnown:
		return da.sum == db.sum, true
	case len(a) <= senders.budget:
		senders.budget -= len(a)
		return a == b, true
	}
	if !aKnown {
		senders.undigested[keyOf(a)] = a
	}
	if !bKnown {
		senders.undigested[keyOf(b)] = b
	}
	return false, false
}

// label is PromptLabel(terminal) through senders; known false: it turns on a name or title
// Learn learns.
func (senders *Senders) label(terminal model.Object) (label string, known bool) {
	known = true
	for _, key := range []string{"name", "title"} {
		s, ok := terminal.Props[key].(string)
		if !ok {
			continue
		}
		blank, k := senders.blank(s)
		known = known && k
		if known && !blank {
			return s, true
		}
	}
	if !known {
		return "", false
	}
	return "Terminal", true
}

// nameShared is b.nameShared through senders; known false: it turns on names Learn learns.
func (senders *Senders) nameShared(b *Board, terminal model.Object, name string) (shared, known bool) {
	known = true
	for _, o := range b.objects {
		if o.Type != model.Terminal || o.ID == terminal.ID {
			continue
		}
		other, named := AgentName(o)
		if !named {
			continue
		}
		equal, k := senders.equal(name, other)
		if k && equal {
			return true, true
		}
		known = known && k
	}
	return false, known
}
