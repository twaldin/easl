package board

import (
	"slices"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

// journal is what the writes running (Sending, Atomically) have changed of the board beside its
// objects, an entry for each change, as it was before it: put back, newest first, when a write is
// refused or fails. Only what a write changes is journaled, so a write costs what it changed,
// however many markers, mentions or queues the board holds.
type journal struct {
	entries []journaled
	// marks are where each write running began in entries, outermost first.
	marks []int
	// tray is how many entries there were once the tray was last kept (keepTray), 0 for none.
	tray int
}

// journaled is one entry of a journal: undo puts it back. marker is the object whose attention
// marker it puts back, "" for none; tray, whether it puts the tray back.
type journaled struct {
	undo   func()
	marker string
	tray   bool
}

// journalBegin starts journaling a write (Sending, Atomically), inside any running.
func (b *Board) journalBegin() {
	if b.journal == nil {
		b.journal = &journal{}
	}
	b.journal.marks = append(b.journal.marks, len(b.journal.entries))
}

// journalEnd ends the innermost write: what it changed stays journaled for the writes around it,
// and goes with the outermost.
func (b *Board) journalEnd() {
	j := b.journal
	j.marks = j.marks[:len(j.marks)-1]
	if len(j.marks) == 0 {
		b.journal = nil
	}
}

// journalUndo puts back what the innermost write has changed, newest first: what was journaled
// since it began, which it returns, and then forgets.
func (b *Board) journalUndo() []journaled {
	j := b.journal
	mark := j.marks[len(j.marks)-1]
	undone := slices.Clone(j.entries[mark:])
	for i := len(undone) - 1; i >= 0; i-- {
		undone[i].undo()
	}
	clear(j.entries[mark:])
	j.entries = j.entries[:mark]
	if j.tray > mark {
		j.tray = 0
	}
	return undone
}

// keep journals m's entry k as it is, before a write running changes it.
func keep[V any](b *Board, m map[string]V, k string) {
	if b.journal == nil {
		return
	}
	old, had := m[k]
	b.journal.entries = append(b.journal.entries, journaled{undo: func() {
		if had {
			m[k] = old
		} else {
			delete(m, k)
		}
	}})
}

// forget deletes m's entry k, journaled, when it has one.
func forget[V any](b *Board, m map[string]V, k string) {
	if _, ok := m[k]; ok {
		keep(b, m, k)
		delete(m, k)
	}
}

// keepValue journals *p as it is, before a write running changes it: a field replaced whole, or a
// slice appended to.
func keepValue[T any](b *Board, p *T) {
	if b.journal == nil {
		return
	}
	old := *p
	b.journal.entries = append(b.journal.entries, journaled{undo: func() { *p = old }})
}

// keepTray journals the tray as it is, before a write running changes it, once for each write.
func (b *Board) keepTray() {
	j := b.journal
	if j == nil || j.tray > j.marks[len(j.marks)-1] {
		return
	}
	old := slices.Clone(b.tray)
	j.entries = append(j.entries, journaled{tray: true, undo: func() { b.tray = old }})
	j.tray = len(j.entries)
}

// keepReceipts journals the composer receipts as they are, before a write running adds to them.
func (b *Board) keepReceipts() {
	if b.journal == nil {
		return
	}
	old := b.composerReceipts
	b.journal.entries = append(b.journal.entries, journaled{undo: func() { b.composerReceipts, b.receiptsLen = old, -1 }})
}

// keepQueue journals terminal's composer queue as it is, before a write running changes it. The
// receipts board.get may come to list are counted again (receiptsListLen), as the queue's
// prompts are counted among them.
func (b *Board) keepQueue(terminal string) {
	b.receiptsLen = -1
	if b.journal == nil {
		return
	}
	old, had := b.composerPrompts[terminal]
	b.journal.entries = append(b.journal.entries, journaled{undo: func() {
		if had {
			b.composerPrompts[terminal] = old
		} else {
			delete(b.composerPrompts, terminal)
		}
		b.receiptsLen = -1
	}})
}

// setMarker puts marker a on its object, journaled.
func (b *Board) setMarker(a store.Attention) {
	b.keepMarker(a.Object)
	b.putMarker(a.Object, a, true)
}

// dropMarker takes the marker on id away, journaled; false when it had none.
func (b *Board) dropMarker(id string) bool {
	if _, ok := b.attention[id]; !ok {
		return false
	}
	b.keepMarker(id)
	b.putMarker(id, store.Attention{}, false)
	return true
}

// keepMarker journals the attention marker on id as it is, before a write running changes it.
func (b *Board) keepMarker(id string) {
	if b.journal == nil {
		return
	}
	old, had := b.attention[id]
	b.journal.entries = append(b.journal.entries, journaled{marker: id, undo: func() { b.putMarker(id, old, had) }})
}

// putMarker leaves a on id, or (has false) no marker, with board.get's attention measured by the
// markers that changed alone.
func (b *Board) putMarker(id string, a store.Attention, has bool) {
	if b.attentionSum >= 0 {
		if old, had := b.attention[id]; had {
			b.attentionSum -= markerLen(old) + 1
		}
		if has {
			b.attentionSum += markerLen(a) + 1
		}
	}
	if has {
		b.attention[id] = a
	} else {
		delete(b.attention, id)
	}
}

// putBackSince puts back, as a failed Atomically does, what the innermost write changed of the
// board beside its objects, and announces what of it changed what the board shows: the attention
// markers raised again, and the tray as it was, its mentions' edited marks too.
func (b *Board) putBackSince() {
	before := b.tray
	var raised []string
	for _, e := range b.journal.entries[b.journal.marks[len(b.journal.marks)-1]:] {
		if _, marked := b.attention[e.marker]; e.marker != "" && !marked && !slices.Contains(raised, e.marker) {
			raised = append(raised, e.marker)
		}
	}
	trayKept := false
	for _, e := range b.journalUndo() {
		trayKept = trayKept || e.tray
	}
	slices.Sort(raised)
	for _, id := range raised {
		if a, ok := b.attention[id]; ok {
			b.emit(EventAttentionChanged, AttentionJSON(a))
		}
	}
	if trayKept && !slices.EqualFunc(before, b.tray, func(x, y model.Mention) bool { return x.ID == y.ID && x.Edited == y.Edited }) {
		b.trayChanged()
	}
}
