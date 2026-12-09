package router

import (
	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/check"
	"github.com/twaldin/easl/easld/internal/model"
)

// check is layout.check: the board (by `ids` or `board`) and the scope are the router's; the
// problems are the check package's (BoardGeometry.layoutCheck and ApiRouter.check's fit checks).
// Arrow label sizes, notes, text shapes and captions are measured through the clients (a Mac
// client's AppKit, else the glyph table); HTML pages need the app's WebKit and aren't fit-checked.
//
// Both measurements let the registry's lock go (unlockedTexts), so the boards stay usable while a
// client lays the text out: the board is checked as it is once its labels are measured
// (Board.LabelSizes), and reported as it was when its text went to be measured (check.Env.Texts).
// The board closing, or an object in `ids` going, meanwhile fails the check as it would have
// before it started.
func (r *Router) check(p map[string]any) (any, error) {
	b, ids, rect, err := r.checkScope(p)
	if err != nil {
		return nil, err
	}
	texts := unlockedTexts{r}
	labels, approximate := b.LabelSizes(texts)
	if err := r.stillChecking(b, ids); err != nil {
		return nil, err
	}
	env := check.Env{
		Root: b.Root(), LabelSizes: labels, LabelApproximate: approximate, Settled: b.Settled(labels), Texts: texts,
		NoteRoot: func(o model.Object) string { return pathRoot(b, o.Type, o.Props) },
	}
	result := check.Check(b.Objects(), env, ids, rect)
	if err := r.stillChecking(b, ids); err != nil {
		return nil, err
	}
	return result, nil
}

// checkScope is the board layout.check reads and its scope: `ids` (each on that board), else
// `rect` (nil: the whole board).
func (r *Router) checkScope(p map[string]any) (*board.Board, []string, *model.Frame, error) {
	if _, present := p["ids"].([]any); present {
		ids := strings_(p["ids"])
		if len(ids) == 0 {
			return nil, nil, nil, invalid("ids must not be empty")
		}
		b, err := r.boardForObject(ids[0])
		if err != nil {
			return nil, nil, nil, err
		}
		if err := onBoard(b, ids); err != nil {
			return nil, nil, nil, err
		}
		return b, ids, nil, nil
	}
	b, err := r.boardOf(p)
	if err != nil {
		return nil, nil, nil, err
	}
	v, present := p["rect"]
	if !present {
		return b, nil, nil, nil
	}
	m := asMap(v)
	f, ok := decodeFrame(m)
	if !ok {
		return nil, nil, nil, invalid("%s", frameDecodeError(m))
	}
	return b, nil, &f, nil
}

// stillChecking: once layout.check had the registry's lock back, b is still the open board it
// started on and holds every object in ids.
func (r *Router) stillChecking(b *board.Board, ids []string) error {
	if open, ok := r.reg.Board(b.ID()); !ok || open != b {
		return fail(api.CodeNotFound, "board %s was closed while layout.check measured its text", b.ID())
	}
	if _, err := r.availableBoard(b); err != nil {
		return err
	}
	return onBoard(b, ids)
}

func onBoard(b *board.Board, ids []string) error {
	for _, id := range ids {
		if _, ok := b.Objects()[id]; !ok {
			return board.NotFound("object %s on this board", id)
		}
	}
	return nil
}
