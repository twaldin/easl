package board

import (
	"cmp"
	"maps"
	"regexp"
	"slices"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
)

const (
	viewerLimit = 16
	viewerSteps = 200
)

var viewerPattern = regexp.MustCompile(`^vw_[A-Za-z0-9_-]{8,64}$`)

// ViewerEdit is one API write's place in a remote viewer's history: gesture Step of Viewer.
type ViewerEdit struct {
	Viewer string
	Step   int
}

// ValidViewer is whether s is a ViewerId.
func ValidViewer(s string) bool { return viewerPattern.MatchString(s) }

// ParseViewerEdit reads params' viewer and step: nil when neither is given.
func ParseViewerEdit(p map[string]any) (*ViewerEdit, error) {
	viewer, hasViewer := p["viewer"]
	step, hasStep := p["step"]
	if !hasViewer && !hasStep {
		return nil, nil
	}
	if !hasViewer || !hasStep {
		return nil, InvalidParams("viewer and step come together: a remote window's edit names both")
	}
	id, ok := viewer.(string)
	if !ok || !ValidViewer(id) {
		return nil, InvalidParams("viewer must match ^vw_[A-Za-z0-9_-]{8,64}$")
	}
	n, ok := model.Int(step)
	if !ok || n < 1 {
		return nil, InvalidParams("step must be an integer of 1 or more")
	}
	return &ViewerEdit{Viewer: id, Step: n}, nil
}

type viewerStep struct {
	id      int
	changes []change
}

type viewerReceipt struct {
	redo    bool
	step    int
	kept    []string
	touched []string
	pushed  bool
}

type viewerHistory struct {
	undo         []viewerStep
	redo         []viewerStep
	receipts     map[int]viewerReceipt
	floor        int
	receiptFloor int
	used         uint64
}

// ViewerReplay answers board.undo and board.redo with the replayed step and its current effects.
// A retired outcome names the requested step without replaying it or reporting old effects.
type ViewerReplay struct {
	Step    *int
	Changed []model.Object
	Deleted []string
	Kept    []string
	Pushed  bool
	Retired bool
}

// JSON is the replay as the API answers it.
func (r ViewerReplay) JSON(b *Board) map[string]any {
	changed := []any{}
	for _, o := range b.Reported(r.Changed) {
		changed = append(changed, o.APIJSON())
	}
	out := map[string]any{"changed": changed, "deleted": anyList(r.Deleted), "kept": anyList(r.Kept), "pushed": r.Pushed}
	if r.Step != nil {
		out["step"] = float64(*r.Step)
	}
	if r.Retired {
		out["retired"] = true
	}
	return out
}

func anyList(ids []string) []any {
	out := make([]any, len(ids))
	for i, id := range ids {
		out[i] = id
	}
	return out
}

func (b *Board) viewerOf(viewer string, create bool) *viewerHistory {
	h, ok := b.viewers[viewer]
	if !ok {
		if !create {
			return nil
		}
		if len(b.viewers) >= viewerLimit {
			oldest := ""
			for id, other := range b.viewers {
				if oldest == "" || other.used < b.viewers[oldest].used {
					oldest = id
				}
			}
			delete(b.viewers, oldest)
		}
		h = &viewerHistory{receipts: map[int]viewerReceipt{}}
		b.viewers[viewer] = h
	}
	b.viewerTick++
	h.used = b.viewerTick
	return h
}

// AsViewerEdit runs body, one API write, as gesture edit.Step of remote viewer edit.Viewer: what
// it changed joins that step of the viewer's history. A write that fails, or changes nothing,
// files nothing; inside a write running (Sending), it files once that write is let go.
// Without edit it is just body.
func (b *Board) AsViewerEdit(edit *ViewerEdit, body func() error) error {
	if edit == nil {
		return body()
	}
	if b.history.isOpen() {
		return InvalidParams("viewer and step mark a remote window's own edit; they aren't allowed inside object.batch")
	}
	b.history.begin()
	defer b.endStep()
	b.history.edit = *edit
	if err := body(); err != nil {
		return err
	}
	if changes := b.history.openChanges(); len(changes) > 0 {
		b.afterSent(func() { b.viewerOf(edit.Viewer, true).file(changes, edit.Step) })
	}
	return nil
}

func byStepID(s viewerStep, id int) int { return cmp.Compare(s.id, id) }

func (h *viewerHistory) file(changes []change, id int) {
	if id <= h.floor {
		return
	}
	h.forget(id)
	h.redo = nil
	if i, found := slices.BinarySearchFunc(h.undo, id, byStepID); found {
		h.undo[i].changes = append(h.undo[i].changes, changes...)
	} else {
		h.undo = slices.Insert(h.undo, i, viewerStep{id, changes})
	}
	if len(h.undo) > viewerSteps {
		h.raise(h.undo[0].id)
	}
	h.trimReceipts()
}

func (h *viewerHistory) forget(id int) {
	maps.DeleteFunc(h.receipts, func(key int, r viewerReceipt) bool {
		if key != id && r.step != id {
			return false
		}
		h.receiptFloor = max(h.receiptFloor, key)
		return true
	})
}

func (h *viewerHistory) raise(f int) {
	h.floor = max(h.floor, f)
	below := func(s viewerStep) bool { return s.id <= h.floor }
	h.undo = slices.DeleteFunc(h.undo, below)
	h.redo = slices.DeleteFunc(h.redo, below)
	maps.DeleteFunc(h.receipts, func(key int, r viewerReceipt) bool {
		if key > h.floor && r.step > h.floor {
			return false
		}
		h.receiptFloor = max(h.receiptFloor, key)
		return true
	})
}

func (h *viewerHistory) holds(id int) bool {
	has := func(s viewerStep) bool { return s.id == id }
	return slices.ContainsFunc(h.undo, has) || slices.ContainsFunc(h.redo, has)
}

func (h *viewerHistory) trimReceipts() {
	var consumed []int
	for key, r := range h.receipts {
		if !h.holds(r.step) {
			consumed = append(consumed, key)
		}
	}
	if len(consumed) <= viewerSteps {
		return
	}
	slices.Sort(consumed)
	for _, key := range consumed[:len(consumed)-viewerSteps] {
		h.receiptFloor = max(h.receiptFloor, key)
		delete(h.receipts, key)
	}
}

func (h *viewerHistory) retired(step int, redo bool) bool {
	stack := h.undo
	if redo {
		stack = h.redo
	}
	return step <= h.receiptFloor && !slices.ContainsFunc(stack, func(s viewerStep) bool { return s.id == step })
}

func (h *viewerHistory) answer(r viewerReceipt, b *Board) ViewerReplay {
	step := r.step
	out := ViewerReplay{Step: &step, Changed: []model.Object{}, Deleted: []string{}, Kept: append([]string{}, r.kept...)}
	for _, id := range r.touched {
		if o, ok := b.objects[id]; ok {
			out.Changed = append(out.Changed, o)
		} else {
			out.Deleted = append(out.Deleted, id)
		}
	}
	opposite := h.redo
	if r.redo {
		opposite = h.undo
	}
	out.Pushed = r.pushed && slices.ContainsFunc(opposite, func(s viewerStep) bool { return s.id == r.step })
	return out
}

// ReplayViewer is board.undo (redo false) or board.redo for remote viewer: an undo replays its
// latest step at or before step (a step whose writes never reached the host has nothing here),
// a redo exactly step, dropping the steps undone after it. Only what is still as the step left
// it goes back; what someone changed since stays, named in Kept, as does what couldn't hold to
// the board as the replay leaves it. A retry of the same request answers what the first did, as
// things are now, and replays nothing. Inside a write running (Sending), the viewer's history
// moves once that write is let go, and not should it be refused.
func (b *Board) ReplayViewer(viewer string, step int, redo bool) (ViewerReplay, error) {
	if b.history.isOpen() {
		return ViewerReplay{}, InvalidParams("board.undo and board.redo replay a remote window's own step; they aren't allowed inside another step")
	}
	h := b.viewerOf(viewer, false)
	if h == nil {
		return ViewerReplay{}, nil
	}
	if r, ok := h.receipts[step]; ok && r.redo == redo {
		return h.answer(r, b), nil
	}
	if step <= h.floor {
		return ViewerReplay{}, Conflict("step %d is older than the %d steps this board keeps for viewer %s", step, viewerSteps, viewer)
	}
	if h.retired(step, redo) {
		return ViewerReplay{Step: &step, Retired: true}, nil
	}
	var stack []viewerStep
	var i int
	if redo {
		stack, i = h.redo, slices.IndexFunc(h.redo, func(s viewerStep) bool { return s.id == step })
	} else {
		var found bool
		stack = h.undo
		if i, found = slices.BinarySearchFunc(h.undo, step, byStepID); !found {
			i--
		}
	}
	if i < 0 {
		return ViewerReplay{}, nil
	}
	t := stack[i]
	plan := inverse(t.changes, b, true)
	// In the board's history it is a change of this window, as any other.
	captured, err := b.replay(plan, redo, ViewerEdit{Viewer: viewer}, false)
	if err != nil {
		return ViewerReplay{}, err
	}
	pushed := len(captured) > 0
	r := viewerReceipt{redo: redo, step: t.id, kept: plan.kept, touched: touchedBy(captured), pushed: pushed}
	b.afterSent(func() {
		if redo {
			h.redo = h.redo[:i]
		} else {
			h.undo = slices.Delete(h.undo, i, i+1)
		}
		if pushed {
			back := viewerStep{t.id, captured}
			if redo {
				j, _ := slices.BinarySearchFunc(h.undo, t.id, byStepID)
				h.undo = slices.Insert(h.undo, j, back)
			} else {
				h.redo = append(h.redo, back)
			}
		}
		h.forget(t.id)
		h.receipts[t.id] = r
		if step != t.id {
			h.receipts[step] = r
		}
		h.trimReceipts()
	})
	// A step pushed is on the opposite stack once the history has moved.
	out := h.answer(r, b)
	out.Pushed = pushed
	return out, nil
}

// replay applies plan as one step, a gesture of a window or one that is moving in the board's own
// history, and is what that changed.
func (b *Board) replay(plan inversePlan, redo bool, edit ViewerEdit, moving bool) ([]change, error) {
	if plan.empty() {
		return nil, nil
	}
	b.replayVerb, b.replayActor = "undo", UserActor
	if redo {
		b.replayVerb = "redo"
	}
	defer func() { b.replayVerb, b.replayActor = "", UserActor }()
	var captured []change
	err := b.Atomically(func() error {
		b.history.edit, b.history.moving = edit, moving
		if err := b.applyInverse(plan); err != nil {
			return err
		}
		captured = b.history.openChanges()
		return nil
	})
	return captured, err
}

func touchedBy(changes []change) []string {
	var ids []string
	for _, c := range changes {
		if c.kind != changeUnstaged && !slices.Contains(ids, c.object.ID) {
			ids = append(ids, c.object.ID)
		}
	}
	return ids
}

type inversePlan struct {
	recreates []model.Object
	patches   []fieldPatch
	removes   []string
	restage   []placedMention
	kept      []string
}

func (p inversePlan) empty() bool {
	return len(p.recreates)+len(p.patches)+len(p.removes) == 0
}

type fieldPatch struct {
	id     string
	frame  *model.Frame
	z      *float64
	props  map[string]any
	expiry []Expiry
}

func (p fieldPatch) empty() bool {
	return p.frame == nil && p.z == nil && p.props == nil && len(p.expiry) == 0
}

// net is what a step came to for one object: before is nil for one it made, after for one it deleted.
type net struct {
	id                 string
	before, after      *model.Object
	explicitGroupFrame bool
}

// netted is what step came to, object by object in the order it touched them, without those that it
// made and deleted again.
func netted(step []change) []*net {
	var order []*net
	nets := map[string]*net{}
	for _, c := range step {
		var before, after *model.Object
		switch c.kind {
		case changeUnstaged:
			continue
		case changeCreated:
			after = &c.object
		case changeUpdated:
			before, after = &c.before, &c.object
		case changeDeleted:
			before = &c.object
		}
		if n, ok := nets[c.object.ID]; ok {
			n.after = after
			n.explicitGroupFrame = n.explicitGroupFrame || c.explicitGroupFrame
		} else {
			n := &net{c.object.ID, before, after, c.explicitGroupFrame}
			order = append(order, n)
			nets[c.object.ID] = n
		}
	}
	return slices.DeleteFunc(order, func(n *net) bool { return n.before == nil && n.after == nil })
}

// inverse is what takes step back. Guarded, for a history that others' changes are not in, what
// someone changed since stays.
func inverse(step []change, b *Board, guarded bool) inversePlan {
	var unstaged []placedMention
	for _, c := range step {
		unstaged = append(unstaged, c.unstaged...)
	}
	var plan inversePlan
	keep := func(id string) {
		if !slices.Contains(plan.kept, id) {
			plan.kept = append(plan.kept, id)
		}
	}
	for _, n := range slices.Backward(netted(step)) {
		id := n.id
		current, exists := b.objects[id]
		switch {
		case n.before == nil:
			if !exists {
				break
			}
			// A group's frame fit to its members moves with theirs, their own changes; one fit to
			// none is the group's own.
			if fitted, _ := b.fittedFrame(current); fitted.H != 0 {
				current.Frame = n.after.Frame
			}
			if !guarded || sameContent(current, *n.after) {
				plan.removes = append(plan.removes, id)
			} else {
				keep(id)
			}
		case n.after == nil:
			if exists || b.keyHeldByAnother(n.before.Props, id) {
				keep(id)
			} else {
				plan.recreates = append(plan.recreates, n.before.Clone())
			}
		case !exists:
			keep(id)
		default:
			patch, changedSince := fieldsBack(*n.before, *n.after, current, b, n.explicitGroupFrame, guarded)
			if changedSince {
				keep(id)
			}
			if !patch.empty() {
				plan.patches = append(plan.patches, patch)
			}
		}
	}
	slices.SortStableFunc(plan.recreates, func(x, y model.Object) int { return cmp.Compare(x.Z, y.Z) })
	back := map[string]bool{}
	for _, o := range plan.recreates {
		back[o.ID] = true
	}
	for _, id := range plan.removes {
		back[id] = false
	}
	there := func(id string) bool {
		if exists, planned := back[id]; planned {
			return exists
		}
		_, here := b.objects[id]
		return here
	}
	// What goes back holds only to what is there once the replay is done: a follow tile to its
	// terminal, followed by no other tile, and an arrow end to its object. A follow tile or an
	// arrow that can't stays gone, and an arrow end that can't stays free, each named kept.
	followed := map[string]bool{}
	plan.recreates = slices.DeleteFunc(plan.recreates, func(o model.Object) bool {
		of, follows := o.Props["followOf"].(string)
		if !follows || o.Type != model.Code {
			return false
		}
		if there(of) && !followed[of] && len(b.FollowTiles(of)) == 0 {
			followed[of] = true
			return false
		}
		delete(back, o.ID)
		keep(o.ID)
		return true
	})
	unbound := func(end any) bool {
		binding, ok := route.ParseBinding(end)
		return ok && !binding.IsPoint() && !there(binding.Object)
	}
	plan.recreates = slices.DeleteFunc(plan.recreates, func(o model.Object) bool {
		if o.Type != model.Arrow || !(unbound(o.Props["from"]) || unbound(o.Props["to"])) {
			return false
		}
		delete(back, o.ID)
		keep(o.ID)
		return true
	})
	for i := range plan.patches {
		p := &plan.patches[i]
		if b.objects[p.id].Type != model.Arrow {
			continue
		}
		for _, end := range []string{"from", "to"} {
			if unbound(p.props[end]) {
				delete(p.props, end)
				keep(p.id)
			}
		}
		if len(p.props) == 0 {
			p.props = nil
		}
	}
	plan.patches = slices.DeleteFunc(plan.patches, fieldPatch.empty)
	for i, o := range plan.recreates {
		if o.Parent != "" && !there(o.Parent) {
			plan.recreates[i].Parent = ""
		}
	}
	for _, placed := range unstaged {
		if slices.ContainsFunc(model.MentionObjects(placed.mention.Target), func(id string) bool { return back[id] }) {
			plan.restage = append(plan.restage, placed)
		}
	}
	return plan
}

func fieldsBack(before, after, current model.Object, b *Board, explicitGroupFrame, guarded bool) (fieldPatch, bool) {
	patch := fieldPatch{id: current.ID}
	changedSince := false
	replayFrame := current.Type != model.Group
	if explicitGroupFrame {
		fitted, _ := b.fittedFrame(current)
		replayFrame = fitted.H == 0
		// A member added since fits the group: its moved frame stays, as someone else's change.
		changedSince = !replayFrame
	}
	if replayFrame {
		frame, framed := current.Frame, false
		for _, side := range []struct {
			before, after, current float64
			into                   *float64
		}{
			{before.Frame.X, after.Frame.X, current.Frame.X, &frame.X},
			{before.Frame.Y, after.Frame.Y, current.Frame.Y, &frame.Y},
			{before.Frame.W, after.Frame.W, current.Frame.W, &frame.W},
			{before.Frame.H, after.Frame.H, current.Frame.H, &frame.H},
		} {
			if side.before == side.after {
				continue
			}
			if guarded && side.current != side.after {
				changedSince = true
				continue
			}
			*side.into, framed = side.before, true
		}
		if framed {
			patch.frame = &frame
		}
	}
	if before.Z != after.Z {
		if guarded && current.Z != after.Z {
			changedSince = true
		} else {
			z := before.Z
			patch.z = &z
		}
	}
	if !sameExpiry(before.Expires, after.Expires) {
		if guarded && !sameExpiry(current.Expires, after.Expires) {
			changedSince = true
		} else {
			patch.expiry = []Expiry{{At: before.Expires}}
		}
	}
	was, now, is := contentProps(before), contentProps(after), contentProps(current)
	keys := slices.Collect(maps.Keys(was))
	for k := range now {
		if _, ok := was[k]; !ok {
			keys = append(keys, k)
		}
	}
	for _, k := range keys {
		wasValue, wasSet := was[k]
		nowValue, nowSet := now[k]
		if wasSet == nowSet && model.Equal(wasValue, nowValue) {
			continue
		}
		if isValue, isSet := is[k]; guarded && (isSet != nowSet || !model.Equal(isValue, nowValue)) {
			changedSince = true
			continue
		}
		if patch.props == nil {
			patch.props = map[string]any{}
		}
		if previous, ok := wasValue.(map[string]any); k == "state" && current.Type == model.HTML && ok {
			next, _ := nowValue.(map[string]any)
			state := map[string]any{}
			for field, value := range previous {
				if nextValue, set := next[field]; !set || !model.Equal(value, nextValue) {
					state[field] = value
				}
			}
			for field := range next {
				if _, set := previous[field]; !set {
					state[field] = nil
				}
			}
			patch.props[k] = state
		} else {
			patch.props[k] = wasValue
		}
	}
	if b.keyHeldByAnother(patch.props, current.ID) {
		delete(patch.props, "key")
		changedSince = true
		if len(patch.props) == 0 {
			patch.props = nil
		}
	}
	return patch, changedSince
}

func (b *Board) keyHeldByAnother(props map[string]any, id string) bool {
	key, ok := Key(props)
	if !ok {
		return false
	}
	for holder := range b.keyHolders[key] {
		if holder != id {
			return true
		}
	}
	return false
}

func (b *Board) applyInverse(plan inversePlan) error {
	for _, o := range plan.recreates {
		b.recreate(o)
	}
	for _, p := range plan.patches {
		if _, err := b.Update(p.id, nil, p.frame, p.z, p.props, "", "", p.expiry...); err != nil {
			return err
		}
	}
	for _, id := range plan.removes {
		if _, ok := b.objects[id]; !ok {
			continue
		}
		if err := b.Delete(id, ""); err != nil {
			return err
		}
	}
	b.restageMentions(plan.restage)
	return nil
}

func (b *Board) recreate(o model.Object) {
	// A copy: restore writes its props, which a board as it was (mention.Context) may share.
	o = o.Clone()
	// A group comes back around its members as they are now, before the groups around it refit.
	if fitted, ok := b.fittedFrame(o); ok && finite(fitted) {
		o.Frame = fitted
	}
	intentActor := o.CreatedBy
	if o.UpdatedBy != nil {
		intentActor = *o.UpdatedBy
	}
	o.ContentUpdatedAt = o.ContentTime()
	o.ContentRev = o.Rev
	o.UpdatedAt = time.Now()
	user := model.Actor{Kind: "user"}
	o.UpdatedBy = &user
	b.restore(o, intentActor)
	b.history.record(change{kind: changeCreated, object: b.objects[o.ID]}, user)
	if o.Type == model.Terminal {
		keepValue(b, &b.createdTerminals)
		b.createdTerminals = append(b.createdTerminals, o.ID)
	}
	b.refitGroups(o.ID, UserActor, "", nil)
}
