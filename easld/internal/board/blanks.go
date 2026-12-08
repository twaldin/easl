package board

import (
	"crypto/sha256"
	"maps"
	"unicode/utf8"
	"unsafe"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// Labels is one call's (an inbox poll's, a prompt's, a serving of waiting polls') knowledge of
// senders' names and titles too long to read under the registry's lock, learnt with it let go
// (Learn): whether each is blank, its size escaped as JSON, and a digest of each name compared
// with another. It is known by the string itself, its bytes and length, and holds those strings,
// so their bytes are no other string's, until the call drops it or a Learn finds them no
// longer met.
type Labels struct {
	known map[stringKey]fact
	// observed: each sender's name and title as the last Learn found them; observedPeers: the
	// terminals named as long as each other on a board (peers) that an address turned on, as the
	// last Learn found them.
	observed      map[string]nameTitle
	observedPeers map[nameLength]peers
}

// peers are the names of a board's terminals named as long as each other, by terminal id.
type peers map[string]stringKey

// nameLength is a board's terminals whose names are n bytes long.
type nameLength struct {
	board string
	n     int
}

// nameTitle is a sender's name and title, by their keys.
type nameTitle struct{ name, title stringKey }

type stringKey struct {
	data *byte
	n    int
}

// fact is what is known of s: each of blank, escaped and digest once its has flag is set.
type fact struct {
	s                               string
	hasBlank, hasEscaped, hasDigest bool
	blank                           bool
	escaped                         int
	digest                          [sha256.Size]byte
}

func keyOf(s string) stringKey { return stringKey{unsafe.StringData(s), len(s)} }

// NewLabels is a call's empty Labels.
func NewLabels() *Labels {
	return &Labels{known: map[stringKey]fact{}, observed: map[string]nameTitle{}, observedPeers: map[nameLength]peers{}}
}

// lockBudget is how many bytes of senders' names and titles one Senders, one lock hold, reads:
// one past it waits for Learn.
const lockBudget = 64 << 10

// Learn learns, with no lock held, what senders could not read under it, and lets go of what
// it knew that senders did not meet: a sender renamed meanwhile holds no string of its old
// names.
func (labels *Labels) Learn(senders *Senders) {
	known := make(map[stringKey]fact, len(senders.used)+len(senders.unlearnt))
	for k := range senders.used {
		if f, ok := labels.known[k]; ok {
			known[k] = f
		}
	}
	for k, want := range senders.unlearnt {
		f, ok := known[k]
		if !ok {
			f = labels.known[k]
		}
		f.s = want.s
		if want.hasBlank && !f.hasBlank {
			f.blank, f.hasBlank = measure.IsBlank(want.s), true
		}
		if want.hasEscaped && !f.hasEscaped {
			f.escaped, f.hasEscaped = swiftjson.EscapedLen(want.s, true, InboxBytes), true
		}
		if want.hasDigest && !f.hasDigest {
			f.digest, f.hasDigest = sha256.Sum256(unsafe.Slice(unsafe.StringData(want.s), len(want.s))), true
		}
		known[k] = f
	}
	labels.known = known
	for sender, seen := range senders.seen {
		labels.observed[sender] = seen
	}
	for length, seen := range senders.seenPeers {
		labels.observedPeers[length] = seen
	}
}

// Unlearnt: senders met a name or title it could not read under the lock (Learn learns it).
func (senders *Senders) Unlearnt() bool { return len(senders.unlearnt) > 0 }

// Renamed: a sender senders met has another name or title than a Learn found it with, or the
// peers an address turned on do: one renamed, gone, or another come (a peer replaced is both).
func (senders *Senders) Renamed() bool {
	for sender, seen := range senders.seen {
		if observed, ok := senders.labels.observed[sender]; ok && observed != seen {
			return true
		}
	}
	for length, seen := range senders.seenPeers {
		if observed, ok := senders.labels.observedPeers[length]; ok && !maps.Equal(observed, seen) {
			return true
		}
	}
	return false
}

// fact is what senders' Labels knows of s, s met.
func (senders *Senders) fact(s string) (fact, stringKey) {
	k := keyOf(s)
	f, ok := senders.labels.known[k]
	if ok {
		senders.used[k] = true
	}
	return f, k
}

// later records that Learn is to learn what want asks of s.
func (senders *Senders) later(k stringKey, s string, want fact) {
	f := senders.unlearnt[k]
	f.s = s
	f.hasBlank = f.hasBlank || want.hasBlank
	f.hasEscaped = f.hasEscaped || want.hasEscaped
	f.hasDigest = f.hasDigest || want.hasDigest
	senders.unlearnt[k] = f
}

// blank is whether s is blank (measure.IsBlank); known false: Learn learns it.
func (senders *Senders) blank(s string) (blank, known bool) {
	f, k := senders.fact(s)
	if f.hasBlank {
		return f.blank, true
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
	senders.later(k, s, fact{hasBlank: true})
	return false, false
}

// escaped is s's size escaped as JSON, or past InboxBytes when it is; known false: Learn
// learns it.
func (senders *Senders) escaped(s string) (n int, known bool) {
	f, k := senders.fact(s)
	switch {
	case f.hasEscaped:
		return f.escaped, true
	case len(s) > InboxBytes:
		return len(s), true
	case len(s) <= senders.budget:
		senders.budget -= len(s)
		return swiftjson.EscapedLen(s, true, InboxBytes), true
	}
	senders.later(k, s, fact{hasEscaped: true})
	return 0, false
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
// The terminals named as long as name on b are found and noted (seenPeers) once per senders
// (sameNames), and counted by name once a name may be shared, however many senders' addresses
// turn on them.
func (senders *Senders) nameShared(b *Board, terminal model.Object, name string) (shared, known bool) {
	g := senders.sameNames(b, len(name))
	_, member := g.peers[terminal.ID]
	others := len(g.peers)
	if member {
		others--
	}
	if others == 0 {
		return false, true
	}
	if !senders.counted(g) {
		return false, false
	}
	if !member && !g.byName {
		// Its digest is only learnt with the peers' when it is one of them.
		if f, k := senders.fact(name); !f.hasDigest {
			senders.later(k, name, fact{hasDigest: true})
			return false, false
		}
	}
	n := g.count[g.keyOf(senders, name)]
	if member {
		n--
	}
	return n > 0, true
}

// shortName is how long a name may be to be counted by itself, read under the lock
// whatever senders' budget; longer ones are counted by their digests unless the budget covers
// all of their length.
const shortName = 64

// sameName is b's terminals whose names are n bytes long (members, peers by id), counted by
// name (count, by keyOf) once counted; known false until every name's digest it needs is
// learnt.
type sameName struct {
	n       int
	members []model.Object
	peers   peers
	count   map[string]int
	counted bool
	byName  bool
	known   bool
}

// keyOf is the key count counts name by: name itself, or its digest.
func (g *sameName) keyOf(senders *Senders, name string) string {
	if g.byName {
		return name
	}
	f, _ := senders.fact(name)
	return string(f.digest[:])
}

// sameNames is b's terminals named n bytes long as senders found them first.
func (senders *Senders) sameNames(b *Board, n int) *sameName {
	length := nameLength{b.id, n}
	if g, ok := senders.byLength[length]; ok {
		return g
	}
	g := &sameName{n: n, members: senders.terminalsByLength(b)[n], peers: peers{}}
	for _, o := range g.members {
		name, _ := AgentName(o)
		g.peers[o.ID] = keyOf(name)
	}
	senders.seenPeers[length] = g.peers
	senders.byLength[length] = g
	return g
}

// counted counts g's names, once: by the names themselves when short or senders' budget covers
// them, else by their digests, known once Learn learnt them all.
func (senders *Senders) counted(g *sameName) (known bool) {
	if g.counted {
		return g.known
	}
	g.counted, g.known, g.count = true, true, map[string]int{}
	total := g.n * len(g.members)
	g.byName = g.n <= shortName || total <= senders.budget
	if g.byName && g.n > shortName {
		senders.budget -= total
	}
	for _, o := range g.members {
		name, _ := AgentName(o)
		if g.byName {
			g.count[name]++
			continue
		}
		f, k := senders.fact(name)
		if !f.hasDigest {
			senders.later(k, name, fact{hasDigest: true})
			g.known = false
			continue
		}
		g.count[string(f.digest[:])]++
	}
	return g.known
}

// terminalsByLength is b's named terminals by their names' length, found once per senders.
func (senders *Senders) terminalsByLength(b *Board) map[int][]model.Object {
	if byLength, ok := senders.terminals[b.id]; ok {
		return byLength
	}
	byLength := map[int][]model.Object{}
	for _, o := range b.objects {
		if o.Type != model.Terminal {
			continue
		}
		if name, named := AgentName(o); named {
			byLength[len(name)] = append(byLength[len(name)], o)
		}
	}
	senders.terminals[b.id] = byLength
	return byLength
}
