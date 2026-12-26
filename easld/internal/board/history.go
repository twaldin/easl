package board

import (
	"time"

	"github.com/twaldin/easl/easld/internal/model"
)

type changeKind int

const (
	changeCreated changeKind = iota
	changeUpdated
	changeDeleted
	changeUnstaged
)

type placedMention struct {
	index   int
	mention model.Mention
}

type change struct {
	kind               changeKind
	object             model.Object // created/deleted; updated: after
	before             model.Object // updated
	unstaged           []placedMention
	explicitGroupFrame bool
	byHand             bool // updated: a person had written what before says, or made it
}

var terminalBookkeeping = map[string]bool{"lifecycle": true, "agent": true, "title": true}
var followBookkeeping = map[string]bool{"path": true, "range": true, "lastAction": true, "lastChanges": true, "history": true}

// bookkeeping is the props of object nobody sets on purpose (UndoHistory.bookkeeping).
func bookkeeping(o model.Object) map[string]bool {
	switch o.Type {
	case model.Terminal:
		return terminalBookkeeping
	case model.Browser:
		return map[string]bool{"pageTitle": true}
	case model.Code:
		if _, ok := o.Props["followOf"].(string); ok {
			return followBookkeeping
		}
	case model.Diagram:
		return map[string]bool{"graph": true}
	}
	return nil
}

func propsWithout(props map[string]any, keys map[string]bool) map[string]any {
	if len(keys) == 0 {
		return props
	}
	out := make(map[string]any, len(props))
	for k, v := range props {
		if !keys[k] {
			out[k] = v
		}
	}
	return out
}

func contentProps(o model.Object) map[string]any { return propsWithout(o.Props, bookkeeping(o)) }

func sameContent(a, b model.Object) bool {
	return a.Frame == b.Frame && a.Z == b.Z && a.Parent == b.Parent && sameExpiry(a.Expires, b.Expires) && model.Equal(anyMap(contentProps(a)), anyMap(contentProps(b)))
}

func sameAuthoredPatch(a, b model.Object, patch map[string]any) bool {
	freePoint := func(value any) bool {
		end, _ := value.(map[string]any)
		_, bound := end["object"].(string)
		point, _ := end["point"].([]any)
		return !bound && len(point) == 2
	}
	for key := range patch {
		if (a.Type == model.Group && key == "members") || (a.Type == model.Browser && key == "urlIntent") {
			continue
		}
		if a.Type == model.Arrow && (key == "from" || key == "to") && freePoint(a.Props[key]) && freePoint(b.Props[key]) {
			continue
		}
		if !jsonEqualKey(a.Props, b.Props, key) {
			return false
		}
	}
	return true
}

func sameExpiry(a, b *time.Time) bool {
	if a == nil || b == nil {
		return a == b
	}
	return a.Equal(*b)
}

func anyMap(m map[string]any) any {
	if m == nil {
		return map[string]any{}
	}
	return m
}

// restoring is target's content applied to current, keeping current's bookkeeping props.
func restoring(target, current model.Object) model.Object {
	o := current.Clone()
	o.Frame, o.Z, o.Parent = target.Frame, target.Z, target.Parent
	o.Expires = nil
	if target.Expires != nil {
		at := *target.Expires
		o.Expires = &at
	}
	props := model.Clone(anyMap(contentProps(target))).(map[string]any)
	for k := range bookkeeping(current) {
		if v, ok := current.Props[k]; ok {
			props[k] = model.Clone(v)
		} else {
			delete(props, k)
		}
	}
	o.Props = props
	return o
}

type history struct {
	depth       int
	open        []change
	openUpdates map[string]int
	mergeFloor  int
	replaying   bool
	muted       int
	// Who makes the open step (an agent once one made any of it), and as which gesture of a window.
	by   model.Actor
	edit ViewerEdit
	// The open step is board.undo's or board.redo's own, which moves the step it replays.
	moving bool
	// What anyone did to the board, oldest first (undo.go).
	undo, redo []step
}

func newHistory() *history { return &history{openUpdates: map[string]int{}} }

func (h *history) record(c change, by model.Actor) {
	if h.replaying || h.muted > 0 {
		return
	}
	if by.Kind == "agent" {
		h.by = by
	}
	switch c.kind {
	case changeUpdated:
		if sameContent(c.before, c.object) {
			return
		}
		if i, ok := h.openUpdates[c.object.ID]; ok && i >= h.mergeFloor && h.open[i].kind == changeUpdated {
			h.open[i].object = c.object
			return
		}
		h.openUpdates[c.object.ID] = len(h.open)
	case changeCreated, changeDeleted:
		delete(h.openUpdates, c.object.ID)
	}
	h.open = append(h.open, c)
}

func (h *history) begin()       { h.depth++ }
func (h *history) isOpen() bool { return h.depth > 0 }

func (h *history) openChanges() []change { return append([]change(nil), h.open...) }

func (h *history) mark() int {
	h.mergeFloor = len(h.open)
	return len(h.open)
}

func (h *history) discard(from int) []change {
	dropped := append([]change(nil), h.open[from:]...)
	h.open = h.open[:from]
	for id, i := range h.openUpdates {
		if i >= from {
			delete(h.openUpdates, id)
		}
	}
	return dropped
}

// close ends the step, and is what it recorded.
func (h *history) close() step {
	s := step{changes: h.open, by: h.by, edit: h.edit}
	h.openUpdates = map[string]int{}
	h.mergeFloor = 0
	h.open, h.by, h.edit, h.moving = nil, model.Actor{}, ViewerEdit{}, false
	return s
}

// unrecorded makes changes no one chose (follow tiles, the app's write-backs).
func (b *Board) unrecorded(body func() error) error {
	b.history.muted++
	defer func() { b.history.muted-- }()
	return body()
}

// revert reverts recorded changes, newest first (UndoHistory.revert).
func (b *Board) revert(step []change) {
	b.history.replaying = true
	defer func() { b.history.replaying = false }()
	for i := len(step) - 1; i >= 0; i-- {
		c := step[i]
		switch c.kind {
		case changeCreated:
			b.removeLive(c.object)
		case changeUpdated:
			b.put(c.before)
		case changeDeleted:
			b.put(c.object)
		case changeUnstaged:
			b.restageMentions(c.unstaged)
		}
	}
}

func (b *Board) removeLive(recorded model.Object) {
	live, ok := b.objects[recorded.ID]
	if !ok {
		return
	}
	_ = b.Delete(recorded.ID, "")
	if live.Type == model.Terminal {
		for _, f := range b.FollowTiles(live.ID) {
			_ = b.Delete(f.ID, "")
		}
	}
}

// put brings an object back to target's content: in place when it exists, else re-created with
// the same id and z.
func (b *Board) put(target model.Object) {
	o := target.Clone()
	if current, ok := b.objects[target.ID]; ok {
		o = restoring(target, current)
	}
	o.ContentUpdatedAt = target.ContentTime()
	o.ContentRev = o.Rev
	o.UpdatedAt = time.Now()
	user := model.Actor{Kind: "user"}
	o.UpdatedBy = &user
	intentActor := target.CreatedBy
	if target.UpdatedBy != nil {
		intentActor = *target.UpdatedBy
	}
	b.restore(o, intentActor)
}
