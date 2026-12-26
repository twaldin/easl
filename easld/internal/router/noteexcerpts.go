package router

import (
	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/mention"
	"github.com/twaldin/easl/easld/internal/model"
)

type noteKey struct{ board, id string }

// noteText is what the fences of a note showed when they first read the ranges they name, under
// the root their paths were read at then.
type noteText struct {
	root     string
	captured map[string][]string
}

type noteExcerptsRead struct {
	requestID any
	key       noteKey
	root      string
	props     map[string]any
	text      noteText
}

// noteExcerpts is `note.excerpts`: what a note's fences that quote a file show now. Only the app
// that draws the note asks for it, so it is not in the shared schema, and it writes nothing.
func (r *Router) noteExcerpts(p map[string]any) (any, error) {
	id, err := str(p, "id")
	if err != nil {
		return nil, err
	}
	b, err := r.objectBoard(p, id)
	if err != nil {
		return nil, err
	}
	o, err := b.Object(id)
	if err != nil {
		return nil, err
	}
	if o.Type != model.Note {
		return nil, invalid("note.excerpts requires a note object")
	}
	for key := range r.noteTexts {
		if open, ok := r.reg.Board(key.board); !ok || open.Objects()[key.id].Type != model.Note {
			delete(r.noteTexts, key)
		}
	}
	props := map[string]any{}
	for _, key := range [...]string{"markdown", "root", "ref", "refSha"} {
		if value, ok := o.Props[key].(string); ok {
			props[key] = value
		}
	}
	key := noteKey{b.ID(), id}
	return noteExcerptsRead{key: key, root: b.Root(), props: props, text: r.noteTexts[key]}, nil
}

// replyNoteExcerpts reads the files with the registry's lock let go.
func (r *Router) replyNoteExcerpts(c Conn, read noteExcerptsRead) any {
	reading := measure.ReadingFor(c.Context(), read.props, read.root)
	captured := read.text.captured
	if read.text.root != reading.Root {
		captured = nil
	}
	markdown, _ := read.props["markdown"].(string)
	fences, captured := mention.NoteExcerpts(markdown, reading, captured)
	r.reg.Mu.Lock()
	if len(captured) != 0 {
		if r.noteTexts == nil {
			r.noteTexts = map[noteKey]noteText{}
		}
		r.noteTexts[read.key] = noteText{reading.Root, captured}
	} else {
		delete(r.noteTexts, read.key)
	}
	r.reg.Mu.Unlock()
	return okReply(read.requestID, map[string]any{"fences": fences})
}
