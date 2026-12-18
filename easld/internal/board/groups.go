package board

import (
	"sort"
	"strings"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
)

// GroupRefitCause is the activity log's cause of a group's re-fit.
const GroupRefitCause = "fit to its members"

// fittedFrame fits a group to its visible members, excluding arrows and zero-area groups.
// An all-hidden group keeps its origin but occupies no area.
func (b *Board) fittedFrame(group model.Object) (model.Frame, bool) {
	if group.Type != model.Group {
		return model.Frame{}, false
	}
	spec, ok := route.ParseGroup(group.Props)
	if !ok {
		return model.Frame{}, false
	}
	var rects []route.Rect
	hasHiddenMembers := false
	for _, id := range spec.Members {
		m, ok := b.objects[id]
		if !ok || m.Type == model.Arrow || m.ID == group.ID {
			continue
		}
		if m.Hidden() || (m.Type == model.Group && (m.Frame.W <= 0 || m.Frame.H <= 0)) {
			hasHiddenMembers = true
			continue
		}
		rects = append(rects, route.RectOf(m.Frame))
	}
	r, ok := spec.FrameAround(rects)
	if !ok {
		if !hasHiddenMembers {
			return model.Frame{}, false
		}
		return model.Frame{X: group.Frame.X, Y: group.Frame.Y}, true
	}
	return r.Frame(), true
}

func groupMembers(o model.Object) []string {
	spec, ok := route.ParseGroup(o.Props)
	if !ok {
		return nil
	}
	return spec.Members
}

// MoveGroup translates a group's members and any group frames that cannot be derived from them.
func (b *Board) MoveGroup(group model.Object, rev *int, frame model.Frame, caller string) (model.Object, error) {
	if err := checkWriteRevision(group, rev); err != nil {
		return group, err
	}
	dx, dy := frame.X-group.Frame.X, frame.Y-group.Frame.Y
	if dx == 0 && dy == 0 {
		return group, nil
	}
	moved := group
	err := b.Atomically(func() error {
		if _, err := b.Translate([]string{group.ID}, dx, dy, caller); err != nil {
			return err
		}
		moved = b.objects[group.ID]
		if moved.Frame.X == group.Frame.X && moved.Frame.Y == group.Frame.Y {
			return Conflict("group %s did not move after refitting its members", group.ID)
		}
		return nil
	})
	return moved, err
}

// refitGroups re-bounds every group listing id, recursively, as part of the caller's change.
func (b *Board) refitGroups(id string, actor Actor, caller string, visited map[string]bool) {
	if b.history.replaying {
		return
	}
	if b.refitDeferral > 0 {
		b.pendingRefits = append(b.pendingRefits, refit{id, actor, caller})
		return
	}
	direct := b.memberGroups[id]
	if len(direct) == 0 {
		return
	}
	var gids []string
	for gid := range direct {
		if !visited[gid] {
			gids = append(gids, gid)
		}
	}
	sort.Strings(gids)
	parents := make([]model.Object, 0, len(gids))
	for _, gid := range gids {
		parents = append(parents, b.objects[gid])
	}
	for _, g := range parents {
		frame, ok := b.fittedFrame(g)
		current, exists := b.objects[g.ID]
		if !ok || (exists && frame == current.Frame) {
			continue
		}
		next := map[string]bool{id: true}
		for k := range visited {
			next[k] = true
		}
		_, _ = b.write(g.ID, nil, &frame, nil, nil, caller, actor, GroupRefitCause, next, false)
	}
}

// deferringRefits holds group re-fits back until body returns, then re-fits each affected
// group once.
func (b *Board) deferringRefits(body func() error) error {
	b.refitDeferral++
	defer func() {
		b.refitDeferral--
		if b.refitDeferral == 0 {
			pending := b.pendingRefits
			b.pendingRefits = nil
			seen := map[string]bool{}
			for _, r := range pending {
				if seen[r.member] {
					continue
				}
				seen[r.member] = true
				b.refitGroups(r.member, r.actor, r.caller, nil)
			}
		}
	}()
	return body()
}

// refitStored fits each group to its members as a board file loads them: its frame alone, with
// no revision, stamp or step, groups around groups after them, eight passes at most. Inside a
// write running (Sending), each group it refits is kept to be put back.
func (b *Board) refitStored() {
	gids := sortedKeys(b.groups)
	for range 8 {
		changed := false
		for _, id := range gids {
			g := b.objects[id]
			if f, ok := b.fittedFrame(g); ok && f != g.Frame && finite(f) {
				b.touch(id)
				was := g
				g.Frame = f
				b.indexed(&was, &g)
				b.objects[id] = g
				changed = true
			}
		}
		if !changed {
			break
		}
		b.edits++
	}
}

// GroupsContaining is the groups (transitively) listing id, sorted.
func (b *Board) GroupsContaining(id string) []string {
	if len(b.memberGroups[id]) == 0 {
		return nil
	}
	seen := map[string]bool{}
	b.collectGroupAncestors(id, seen)
	return sortedKeys(seen)
}

func (b *Board) collectGroupAncestors(id string, seen map[string]bool) {
	for gid := range b.memberGroups[id] {
		if !seen[gid] {
			seen[gid] = true
			b.collectGroupAncestors(gid, seen)
		}
	}
}

// --- keys (Board+Keys.swift) ---

// Key is an object's key: its props.key when that is a non-empty string.
func Key(props map[string]any) (string, bool) {
	k, ok := props["key"].(string)
	return k, ok && k != ""
}

func (b *Board) holders(key string) map[string]bool {
	h, ok := b.keyHolders[key]
	if !ok {
		h = map[string]bool{}
		b.keyHolders[key] = h
	}
	return h
}

func (b *Board) reindexKey(id string, old, new map[string]any) {
	before, hadBefore := Key(old)
	after, hasAfter := Key(new)
	if hadBefore == hasAfter && before == after {
		return
	}
	if hadBefore {
		delete(b.keyHolders[before], id)
		if len(b.keyHolders[before]) == 0 {
			delete(b.keyHolders, before)
		}
		if strings.HasPrefix(before, branchKey) {
			b.regionsLen -= valueLen(id) + 1
		}
	}
	if hasAfter {
		b.holders(after)[id] = true
		if strings.HasPrefix(after, branchKey) {
			b.regionsLen += valueLen(id) + 1
		}
	}
}

func sortedKeys(set map[string]bool) []string {
	out := make([]string, 0, len(set))
	for k := range set {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

// CheckKey fails unless props may give object id ("" for one about to be created) its key: a
// non-empty string (or null, which removes it) no other object on the board holds.
func (b *Board) CheckKey(props map[string]any, id string) error {
	value, ok := props["key"]
	if !ok || value == nil {
		return nil
	}
	key, ok := value.(string)
	if !ok || key == "" {
		return InvalidParams("props.key must be a non-empty string")
	}
	for _, holder := range sortedKeys(b.keyHolders[key]) {
		if holder == id {
			continue
		}
		o, ok := b.objects[holder]
		if !ok {
			return nil
		}
		return Conflict("key \"%s\" is held by %s (%s)", key, holder, Describe(o))
	}
	return nil
}

// Holder is the object holding key (ok false when none does); a conflict when two do.
func (b *Board) Holder(key string) (model.Object, bool, error) {
	holders := sortedKeys(b.keyHolders[key])
	if len(holders) == 0 {
		return model.Object{}, false, nil
	}
	if len(holders) > 1 {
		return model.Object{}, false, Conflict("key \"%s\" is held by %s", key, strings.Join(holders, ", "))
	}
	o, ok := b.objects[holders[0]]
	return o, ok, nil
}

// ObjectsWithKeyPrefix is every object whose key starts with prefix, in key order.
func (b *Board) ObjectsWithKeyPrefix(prefix string) []model.Object {
	var keys []string
	for k := range b.keyHolders {
		if strings.HasPrefix(k, prefix) {
			keys = append(keys, k)
		}
	}
	sort.Strings(keys)
	var out []model.Object
	for _, k := range keys {
		for _, id := range sortedKeys(b.keyHolders[k]) {
			if o, ok := b.objects[id]; ok {
				out = append(out, o)
			}
		}
	}
	return out
}
