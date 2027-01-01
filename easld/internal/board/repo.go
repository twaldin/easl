package board

import (
	"path/filepath"
	"sort"
	"strings"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

// openedFrom sets the working worktree to a linked checkout and reports whether it added a
// record. Opening from the main checkout clears the working worktree.
func (b *Board) openedFrom(w *store.Worktree) bool {
	if b.Repo == nil || b.Repo.CommonDir != w.CommonDir {
		return false
	}
	if w.IsMain() {
		b.workingWorktree = nil
		return false
	}
	b.workingWorktree = w
	return b.recordWorktree(*w)
}

func (b *Board) recordWorktree(w store.Worktree) bool {
	return b.Repo.Record(w.Toplevel, store.BranchOf(w))
}

// RegionFor is the region to show for the worktree the board was opened from.
func (b *Board) RegionFor(w store.Worktree) string {
	if b.Repo == nil {
		return ""
	}
	return b.Repo.Region(store.BranchOf(w), store.Normalized(w.Toplevel), b.objects)
}

// stampingWorktree stamps a new terminal's worktree and branch from its cwd when that lies in
// the board's repository.
func (b *Board) stampingWorktree(props map[string]any) map[string]any {
	delete(props, "worktree")
	delete(props, "branch")
	cwd, ok := props["cwd"].(string)
	if !ok || cwd == "" {
		return props
	}
	stamp, ok := b.worktreeStamp(store.Standardized(b.AbsolutePath(cwd)))
	if !ok {
		return props
	}
	for k, v := range stamp {
		if v != nil {
			props[k] = v
		}
	}
	return props
}

func (b *Board) worktreeStamp(directory string) (map[string]any, bool) {
	if b.Repo == nil {
		return nil, false
	}
	w := store.Containing(directory)
	if w == nil || w.CommonDir != b.Repo.CommonDir {
		return nil, false
	}
	if !w.IsMain() && b.recordWorktree(*w) {
		b.changed()
	}
	var branch any
	if name, ok := w.Branch(); ok {
		branch = name
	}
	return map[string]any{"worktree": store.Normalized(w.Toplevel), "branch": branch}, true
}

// branchKey begins the key of a branch's region: `branch:<name>`.
const branchKey = "branch:"

// RegionsOfBranch is the groups keyed `branch:<name>`, by id.
func (b *Board) RegionsOfBranch(name string) []string {
	var out []string
	for id, o := range b.objects {
		if o.Type == model.Group && o.Props["key"] == branchKey+name {
			out = append(out, id)
		}
	}
	sort.Strings(out)
	return out
}

// ObjectsOfBranch is board.get's `branch` filter: the branch's regions and what they hold,
// objects whose ref is the branch, terminals that started on it, and the arrows whose every bound
// end is among those, arrows among them however arrows chain (branchIndex.scope).
func (b *Board) ObjectsOfBranch(name string) map[string]bool {
	scope := b.branchIndex().scope(name)
	found := make(map[string]bool, len(scope))
	for _, id := range scope {
		if _, ok := b.objects[id]; ok {
			found[id] = true
		}
	}
	return found
}

// branchIndex is what board.get(branch:) reads of the board (ObjectsOfBranch), for every branch
// at once, read in one pass over its objects.
type branchIndex struct {
	b *Board
	// regions are, by branch, the groups keyed `branch:<name>`; refs, the objects whose ref is the
	// branch and the terminals that started on it.
	regions, refs map[string][]string
	// arrows are, by object, the arrows with an end bound to it; ends, by arrow, its bound ends.
	arrows, ends map[string][]string
	// found holds, by object, the last scope (gen) that found it; stack and kept are what scope
	// reads with, kept for the next.
	found       map[string]int
	gen         int
	stack, kept []string
}

// branchIndex reads every branch of the board (branchIndex) in one pass over its objects.
func (b *Board) branchIndex() *branchIndex {
	x := &branchIndex{b: b, regions: map[string][]string{}, refs: map[string][]string{}, arrows: map[string][]string{}, ends: map[string][]string{}, found: map[string]int{}}
	for id, o := range b.objects {
		if key, ok := o.Props["key"].(string); ok && o.Type == model.Group && strings.HasPrefix(key, branchKey) {
			name := key[len(branchKey):]
			x.regions[name] = append(x.regions[name], id)
		}
		if ref, ok := o.Props["ref"].(string); ok {
			x.refs[ref] = append(x.refs[ref], id)
		}
		if branch, ok := o.Props["branch"].(string); ok && o.Type == model.Terminal {
			x.refs[branch] = append(x.refs[branch], id)
		}
		if o.Type != model.Arrow {
			continue
		}
		for _, k := range []string{"from", "to"} {
			if e, ok := o.Props[k].(map[string]any); ok {
				if end, ok := e["object"].(string); ok {
					x.ends[id] = append(x.ends[id], end)
					x.arrows[end] = append(x.arrows[end], id)
				}
			}
		}
	}
	return x
}

// scope is what board.get(branch: name) keeps, ids the board no longer holds among them (a
// region's member that is gone): the branch's regions and refs and what its groups hold, then
// each arrow whose every bound end (a free end is a point, anywhere) is kept, an arrow ending on
// one kept so among them, until no more is. Whatever order the board is read in, a branch keeps
// the same. Valid until scope is asked again.
func (x *branchIndex) scope(name string) []string {
	x.gen++
	kept := x.kept[:0]
	stack := append(append(x.stack[:0], x.regions[name]...), x.refs[name]...)
	for len(stack) > 0 {
		id := stack[len(stack)-1]
		stack = stack[:len(stack)-1]
		if x.found[id] == x.gen {
			continue
		}
		x.found[id] = x.gen
		kept = append(kept, id)
		if o, ok := x.b.objects[id]; ok && o.Type == model.Group {
			stack = append(stack, groupMembers(o)...)
		}
	}
	for i := 0; i < len(kept); i++ {
		for _, a := range x.arrows[kept[i]] {
			if x.found[a] != x.gen && x.bound(a) {
				x.found[a] = x.gen
				kept = append(kept, a)
			}
		}
	}
	x.stack, x.kept = stack, kept
	return kept
}

// bound is whether the scope being read keeps every bound end of arrow a.
func (x *branchIndex) bound(a string) bool {
	for _, end := range x.ends[a] {
		if x.found[end] != x.gen {
			return false
		}
	}
	return true
}

// --- link roots (LinkRoot.swift) ---

// RefOf is props.ref when set (RefSource.ref(of:)).
func RefOf(props map[string]any) (string, bool) {
	ref := measure.RefOf(props)
	return ref, ref != ""
}

// LinkRoot is the directory a note's or HTML tile's relative paths resolve against
// (Board.linkRoot: with a ref, the board root's place in the worktree that has it checked out).
func (b *Board) LinkRoot(props map[string]any) string { return measure.LinkRoot(props, b.root) }

// CheckLinkRoot: a note or HTML tile's root must be an existing directory in the board's
// repository (or under the board root outside git).
func (b *Board) CheckLinkRoot(value string) error {
	path := store.Standardized(b.AbsolutePath(value))
	if !store.IsDirectory(path) {
		return InvalidParams("root %s is not a directory", value)
	}
	if store.Containing(b.root) != nil {
		if !store.SameRepository(path, b.root) {
			return InvalidParams("root %s is not in this board's repository or one of its worktrees", value)
		}
		return nil
	}
	base := store.Standardized(b.root)
	if path != base {
		if _, within := subpath(base, path); !within {
			return InvalidParams("root %s is outside the board root", value)
		}
	}
	return nil
}

// WorkingDirectory is where a terminal works: as last read, else props.cwd, else the root.
func (b *Board) WorkingDirectory(terminal string) string {
	if d, ok := b.workingDirectories[terminal]; ok {
		return d
	}
	if cwd, ok := b.objects[terminal].Props["cwd"].(string); ok {
		return cwd
	}
	return b.root
}

// CallerCheckout is the checkout caller works in when that is another worktree of the board's
// repository, at the board root's place in it.
func (b *Board) CallerCheckout(caller string) (string, bool) {
	if o, ok := b.objects[caller]; caller == "" || !ok || o.Type != model.Terminal {
		return "", false
	}
	return store.Counterpart(b.root, b.WorkingDirectory(caller))
}

// InCallersCheckout is props with a caller's relative paths meaning its own checkout when it
// works in another worktree of the board's repository (a question's relative `context` paths
// become absolute there, as a code tile's `path`). existing is the tile's props on a re-aim (nil
// on a create).
func (b *Board) InCallersCheckout(props map[string]any, typ model.ObjectType, caller string, existing map[string]any) map[string]any {
	checkout, ok := b.CallerCheckout(caller)
	if props == nil || !ok {
		return props
	}
	fields := model.Clone(props).(map[string]any)
	base := existing
	if base == nil {
		base = map[string]any{}
	}
	merged, _ := model.Merge(base, props).(map[string]any)
	nonEmpty := func(m map[string]any, k string) bool { s, ok := m[k].(string); return ok && s != "" }
	switch typ {
	case model.Code, model.Image, model.Diagram:
		path, ok := fields["path"].(string)
		if !ok || path == "" || strings.HasPrefix(path, "/") || strings.HasPrefix(path, "~") {
			break
		}
		if typ == model.Code && (nonEmpty(merged, "ref") || nonEmpty(merged, "pinnedCommit")) {
			break
		}
		fields["path"] = store.Standardized(filepath.Join(checkout, path))
	case model.Video:
		for _, key := range []string{"path", "poster"} {
			path, ok := fields[key].(string)
			if ok && store.IsRelativeFileReference(path) {
				fields[key] = store.Standardized(filepath.Join(checkout, path))
			}
		}
	case model.Changes, model.Note, model.HTML:
		if existing != nil {
			break
		}
		if r, ok := fields["root"].(string); ok && r != "" {
			break
		}
		if typ == model.Changes && (nonEmpty(fields, "ref") || nonEmpty(fields, "head")) {
			break
		}
		fields["root"] = checkout
	case model.Question:
		items, ok := fields["context"].([]any)
		if !ok {
			break
		}
		for _, item := range items {
			context, ok := item.(map[string]any)
			path, isPath := context["path"].(string)
			if !ok || !isPath || path == "" || strings.HasPrefix(path, "/") || strings.HasPrefix(path, "~") {
				continue
			}
			context["path"] = store.Standardized(filepath.Join(checkout, path))
		}
	}
	return fields
}

// RecordRefSha writes props.refSha (bookkeeping) while the object still anchors to ref.
func (b *Board) RecordRefSha(id, ref, sha string) {
	before, ok := b.objects[id]
	if !ok {
		return
	}
	if current, ok := RefOf(before.Props); !ok || current != ref || before.Props["refSha"] == sha {
		return
	}
	b.commitBookkeeping(before, map[string]any{"refSha": sha})
}

// Reanchor writes a code tile's range re-found by content and the first line it is anchored by,
// as bookkeeping (Board.reanchor: the tile keeps its range on the code it showed; no rev, undo
// step or log). Only a code tile whose range anchors.
func (b *Board) Reanchor(id string, rng model.LineRange, anchor *string) error {
	before, err := b.Object(id)
	if err != nil {
		return err
	}
	_, follow := before.Props["followOf"].(string)
	pinned, _ := before.Props["pinnedCommit"].(string)
	path, _ := before.Props["path"].(string)
	_, hasStart := TruncInt(asJSONMap(before.Props["range"])["start"])
	if before.Type != model.Code || follow || pinned != "" || path == "" || !hasStart {
		return InvalidParams("only a code tile showing a range, not a follow tile or pinned to a commit, is re-anchored")
	}
	var value any
	if anchor != nil {
		value = *anchor
	}
	b.commitBookkeeping(before, map[string]any{"range": rng.JSON(), "anchor": value})
	return nil
}

func asJSONMap(v any) map[string]any {
	m, _ := v.(map[string]any)
	return m
}
