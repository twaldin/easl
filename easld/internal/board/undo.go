package board

import (
	"maps"
	"math"
	"slices"
	"strconv"
	"strings"

	"github.com/twaldin/easl/easld/internal/model"
)

// The board's own history, which board.undo and board.redo go back and forth in when they name no
// step: every change that a person or an agent made, whoever that was, as the Mac app's board keeps
// it (UndoHistory). In memory only.

const (
	boardSteps = 200
	// What the steps before the latest may hold that the board itself doesn't any more (step.size):
	// easld runs for weeks, and agents write large pages over and over.
	boardStepsSize = 4 << 20
)

// step is one change to take back: an API write, or the writes of one gesture of a window.
type step struct {
	// The board's revision when it was made, its place among the changes also once it is undone.
	at      int
	changes []change
	by      model.Actor
	edit    ViewerEdit
	size    int
	// What it did, in words, once undone: its changes are then those that undid it.
	did string
}

// fileStep ends the open step, and keeps what it changed once the write it is part of has gone on.
func (b *Board) fileStep() {
	moving := b.history.moving
	s := b.history.close()
	if s.by.Kind == "agent" {
		s.changes = boardChanges(s.changes)
	}
	if len(s.changes) == 0 || moving {
		return
	}
	s.at = b.revision
	b.afterSent(func() { b.history.keep(s) })
}

// boardChanges is what of an agent's changes a person would call one to the board: not what the agent
// writes on its own tiles, which some do all day, nor anything about a question. What only moved along
// with that, as a group's frame does, is none by itself.
func boardChanges(changes []change) []change {
	var out []change
	some := false
	for _, c := range changes {
		if c, is := c.toBoard(); is {
			out = append(out, c)
			some = some || !c.follows()
		}
	}
	if !some {
		return nil
	}
	return out
}

// toBoard is an agent's change c without what it wrote on a tile whose content is an agent's, and the
// size that this gave the tile; false when nothing is left.
func (c change) toBoard() (change, bool) {
	switch {
	case c.kind == changeUnstaged:
		return c, true
	case c.object.Type == model.Question:
		return c, false
	case c.kind != changeUpdated || c.byHand:
		return c, true
	}
	if !model.Equal(anyMap(contentProps(c.before)), anyMap(contentProps(c.object))) {
		c.before.Frame.W, c.before.Frame.H = c.object.Frame.W, c.object.Frame.H
	}
	props := maps.Clone(c.object.Props)
	for _, k := range joins[c.object.Type] {
		props[k] = c.before.Props[k]
	}
	c.before.Props, c.before.Expires = props, c.object.Expires
	return c, !sameContent(c.before, c.object)
}

// joins is what says which objects an arrow connects and which a group holds.
var joins = map[model.ObjectType][]string{model.Arrow: {"from", "to"}, model.Group: {"members"}}

// follows: c only goes with another change, as a group's frame with its members' and an arrow's with its ends'.
func (c change) follows() bool {
	if c.kind == changeUnstaged {
		return true
	}
	if c.kind != changeUpdated || c.explicitGroupFrame || c.object.Type != model.Group && c.object.Type != model.Arrow {
		return false
	}
	c.before.Frame = c.object.Frame
	return sameContent(c.before, c.object)
}

// byHand: a person wrote what o says, or made it. For what was written before the board opened, the
// object tells who wrote to it last.
func (b *Board) byHand(o model.Object) bool {
	if o.CreatedBy.Kind != "agent" {
		return true
	}
	if by, known := b.contentByHand[o.ID]; known {
		return by
	}
	return o.UpdatedBy != nil && o.UpdatedBy.Kind != "agent" && o.ContentUpdatedAt.Equal(o.UpdatedAt)
}

// What a person sets of an object by using or joining it, which is no edit of what it says.
var usedProps = map[string]bool{"state": true, "zoom": true, "viewed": true, "members": true, "from": true, "to": true}

// noteHand keeps who wrote what the agent's tile o says, now that actor's write made it of before.
func (b *Board) noteHand(before, o model.Object, actor Actor) {
	if o.CreatedBy.Kind != "agent" {
		return
	}
	by := b.byHand(before)
	if actor != SystemActor && !model.Equal(anyMap(propsWithout(contentProps(before), usedProps)), anyMap(propsWithout(contentProps(o), usedProps))) {
		by = actor == UserActor
	}
	b.setByHand(o.ID, by)
}

func (b *Board) setByHand(id string, by bool) {
	keep(b, b.contentByHand, id)
	b.contentByHand[id] = by
}

// keep files s as the latest step. A later write of a window's gesture joins that gesture, and what
// was typed before another gesture, but written after it, goes before that, unless one of the steps
// between touches the same objects: then each write is a step.
func (h *history) keep(s step) {
	h.redo = nil
	i := len(h.undo)
	if s.edit.Step > 0 {
		if j := slices.IndexFunc(h.undo, func(o step) bool { return o.edit == s.edit }); j >= 0 {
			joined := s
			joined.changes = joinedChanges(h.undo[j].changes, s.changes)
			if apart(h.undo[j+1:], joined) {
				s = joined
				h.undo = slices.Delete(h.undo, j, j+1)
				i--
			}
		}
		for i > 0 && h.undo[i-1].edit.Viewer == s.edit.Viewer && h.undo[i-1].edit.Step > s.edit.Step && apart(h.undo[i-1:i], s) {
			i--
			s.at = h.undo[i].at
		}
	}
	if len(netted(s.changes)) == 0 {
		return
	}
	s.size = heldBy(s.changes)
	h.undo = slices.Insert(h.undo, i, s)
	size, first := 0, len(h.undo)-1
	for ; first > 0 && len(h.undo)-first < boardSteps; first-- {
		if size += h.undo[first-1].size; size > boardStepsSize {
			break
		}
	}
	h.undo = slices.Delete(h.undo, 0, first)
}

// joinedChanges is a step's changes and then more, with the writes to an object as one: a text comes whole
// each time that some of it was typed.
func joinedChanges(changes, more []change) []change {
	changes = slices.Clone(changes)
	for _, c := range more {
		i := len(changes) - 1
		for i >= 0 && changes[i].object.ID != c.object.ID {
			i--
		}
		if c.kind == changeUpdated && i >= 0 && (changes[i].kind == changeUpdated || changes[i].kind == changeCreated) {
			changes[i].object = c.object
			changes[i].explicitGroupFrame = changes[i].explicitGroupFrame || c.explicitGroupFrame
			continue
		}
		changes = append(changes, c)
	}
	return changes
}

// heldBy is about how many bytes changes keep of what the board said before them.
func heldBy(changes []change) int {
	n := 0
	for _, c := range changes {
		switch c.kind {
		case changeDeleted:
			n += held(c.object.Props)
		case changeUpdated:
			for k, v := range c.before.Props {
				if !model.Equal(v, c.object.Props[k]) {
					n += held(v)
				}
			}
		}
	}
	return n
}

func held(v any) int {
	n := 16
	switch v := v.(type) {
	case string:
		n += len(v)
	case []any:
		for _, item := range v {
			n += held(item)
		}
	case map[string]any:
		for k, item := range v {
			n += len(k) + held(item)
		}
	}
	return n
}

// apart: none of steps touches an object that s does.
func apart(steps []step, s step) bool {
	touched := touchedBy(s.changes)
	return !slices.ContainsFunc(steps, func(o step) bool {
		return slices.ContainsFunc(touchedBy(o.changes), func(id string) bool { return slices.Contains(touched, id) })
	})
}

// BoardReplay is what taking back, or making again, the board's latest change did.
type BoardReplay struct {
	ViewerReplay
	// The revision the board had when the change was made; 0 when there was none to replay.
	At int
	// What the change did, and who made it, "" for the window that asks.
	Did, By string
	// The terminals it would end, which nobody has agreed to: nothing was replayed.
	Ends []string
}

// JSON is the replay as the API answers it.
func (r BoardReplay) JSON(b *Board) map[string]any {
	out := r.ViewerReplay.JSON(b)
	if r.At > 0 {
		out["at"], out["did"] = float64(r.At), r.Did
	}
	if r.By != "" {
		out["by"] = r.By
	}
	if len(r.Ends) > 0 {
		out["ends"] = anyList(r.Ends)
	}
	return out
}

// ReplayLatest takes back the latest change of the board, whoever made it, or with redo makes the one taken
// back last again, for the window viewer. Only a change made after revision after, and by revision
// until, counts: a window has steps of its own that the host does not know. All later steps are
// taken back by then, and it restores only what the change changed. It ends no terminal but those of
// ends.
func (b *Board) ReplayLatest(redo bool, viewer string, after, until int, ends []string) (BoardReplay, error) {
	if b.history.isOpen() {
		return BoardReplay{}, InvalidParams("board.undo and board.redo aren't allowed inside another step")
	}
	from, to := &b.history.undo, &b.history.redo
	if redo {
		from, to = to, from
	}
	for n := len(*from) - 1; n >= 0; n-- {
		s := (*from)[n]
		if s.at <= after || s.at > until {
			break
		}
		plan := inverse(s.changes, b, false)
		if plan.empty() {
			// What it changed is gone, as an expired object is.
			continue
		}
		if s.did == "" {
			s.did = summary(s.changes)
		}
		out := BoardReplay{At: s.at, Did: s.did, By: b.madeBy(s, viewer)}
		for _, id := range plan.removes {
			if b.objects[id].Type == model.Terminal && !slices.Contains(ends, id) {
				out.Ends = append(out.Ends, id)
			}
		}
		if len(out.Ends) > 0 {
			return out, nil
		}
		captured, err := b.replay(plan, redo, ViewerEdit{}, true)
		if err != nil {
			return BoardReplay{}, err
		}
		for _, c := range slices.Backward(s.changes) {
			if c.kind == changeUpdated && c.object.CreatedBy.Kind == "agent" {
				b.setByHand(c.object.ID, c.byHand)
			}
		}
		b.afterSent(func() {
			*from = (*from)[:n]
			if len(captured) > 0 {
				s.changes, s.size = captured, heldBy(captured)
				*to = append(*to, s)
			}
		})
		out.Kept, out.Pushed = plan.kept, len(captured) > 0
		for _, id := range touchedBy(captured) {
			if o, ok := b.objects[id]; ok {
				out.Changed = append(out.Changed, o)
			} else {
				out.Deleted = append(out.Deleted, id)
			}
		}
		return out, nil
	}
	return BoardReplay{}, nil
}

// AnyRevision is an until that leaves no change out.
const AnyRevision = math.MaxInt

// madeBy names who made s for the window viewer: the agent's terminal, else its agent's kind; "" for
// that window, or a person whose window nobody named.
func (b *Board) madeBy(s step, viewer string) string {
	if s.by.Kind != "agent" {
		if s.edit.Viewer != "" && s.edit.Viewer != viewer {
			return "another window"
		}
		return ""
	}
	terminal := b.objects[s.by.Tile]
	if name, _ := terminal.Props["name"].(string); name != "" {
		return name
	}
	agent, _ := terminal.Props["agent"].(map[string]any)
	if kind, _ := agent["kind"].(string); kind != "" {
		return kind
	}
	return "an agent"
}

var nouns = map[model.ObjectType][2]string{
	model.Code:     {"a code tile", "code tiles"},
	model.Terminal: {"a terminal", "terminals"},
	model.Note:     {"a note", "notes"},
	model.HTML:     {"an HTML tile", "HTML tiles"},
	model.Changes:  {"a changes tile", "changes tiles"},
	model.Image:    {"an image", "images"},
	model.Video:    {"a video", "videos"},
	model.Diagram:  {"a diagram", "diagrams"},
	model.Question: {"a question", "questions"},
	model.Browser:  {"a browser tile", "browser tiles"},
	model.Shape:    {"a shape", "shapes"},
	model.Arrow:    {"an arrow", "arrows"},
	model.Group:    {"a group", "groups"},
}

// summary is what changes did, for a person: "created 9 code tiles, 6 arrows; moved a note"
// (UndoHistory.Step.summary). A group that was fitted again, or an arrow that was routed again,
// because something else moved is left out beside that.
func summary(changes []change) string {
	type part struct {
		verb  string
		types []model.ObjectType
		count map[model.ObjectType]int
	}
	var parts, cascades []*part
	for _, n := range netted(changes) {
		into, verb, object := &parts, "", n.after
		switch {
		case n.before == nil:
			verb = "created"
		case n.after == nil:
			verb, object = "deleted", n.before
		case !model.Equal(anyMap(contentProps(*n.before)), anyMap(contentProps(*n.after))) || n.before.Parent != n.after.Parent:
			verb = "changed"
		case n.before.Frame.W != n.after.Frame.W || n.before.Frame.H != n.after.Frame.H:
			verb = "resized"
		case n.before.Frame != n.after.Frame:
			verb = "moved"
		default:
			verb = "restacked"
		}
		if (object.Type == model.Group || object.Type == model.Arrow) && (verb == "moved" || verb == "resized") {
			into = &cascades
		}
		i := slices.IndexFunc(*into, func(p *part) bool { return p.verb == verb })
		if i < 0 {
			i = len(*into)
			*into = append(*into, &part{verb: verb, count: map[model.ObjectType]int{}})
		}
		p := (*into)[i]
		if p.count[object.Type]++; p.count[object.Type] == 1 {
			p.types = append(p.types, object.Type)
		}
	}
	if len(parts) == 0 {
		parts = cascades
	}
	said := make([]string, len(parts))
	for i, p := range parts {
		things := make([]string, len(p.types))
		for j, typ := range p.types {
			things[j] = nouns[typ][0]
			if n := p.count[typ]; n > 1 {
				things[j] = strconv.Itoa(n) + " " + nouns[typ][1]
			}
		}
		said[i] = p.verb + " " + strings.Join(things, ", ")
	}
	return strings.Join(said, "; ")
}
