package mention

import "github.com/twaldin/easl/easld/internal/model"

// Index is what a board keeps of its objects for a render's freeze to find without walking
// them: every object's frame but an arrow's (a shape neither encloses nor lies on an arrow;
// arrows are found by their ends), each object's arrows (those with an end on it), the arrows with no
// end on an object (loose) by their points, and the groups. A board keeps it as its objects
// change (Add, Remove).
type Index struct {
	frames   map[string]model.Frame
	arrowsOn map[string]map[string]bool
	loose    map[string]looseEnds
	groups   map[string]bool
}

// looseEnds are the points a loose arrow's ends are at, each when it has one (pointEnd).
type looseEnds struct {
	fromX, fromY, toX, toY float64
	from, to               bool
}

// NewIndex is an empty Index.
func NewIndex() Index {
	return Index{frames: map[string]model.Frame{}, arrowsOn: map[string]map[string]bool{}, loose: map[string]looseEnds{}, groups: map[string]bool{}}
}

// Add indexes o, as it now is on the board.
func (x *Index) Add(o model.Object) {
	if o.Type != model.Arrow {
		x.frames[o.ID] = o.Frame
	}
	switch o.Type {
	case model.Group:
		x.groups[o.ID] = true
	case model.Arrow:
		from, to := arrowEnds(o)
		if from == "" && to == "" {
			var ends looseEnds
			ends.fromX, ends.fromY, ends.from = pointEnd(o, "from")
			ends.toX, ends.toY, ends.to = pointEnd(o, "to")
			x.loose[o.ID] = ends
		}
		for _, end := range []string{from, to} {
			if end == "" {
				continue
			}
			if x.arrowsOn[end] == nil {
				x.arrowsOn[end] = map[string]bool{}
			}
			x.arrowsOn[end][o.ID] = true
		}
	}
}

// Remove forgets o, as Add indexed it.
func (x *Index) Remove(o model.Object) {
	delete(x.frames, o.ID)
	delete(x.groups, o.ID)
	delete(x.loose, o.ID)
	if o.Type != model.Arrow {
		return
	}
	from, to := arrowEnds(o)
	for _, end := range []string{from, to} {
		if on := x.arrowsOn[end]; on != nil {
			delete(on, o.ID)
			if len(on) == 0 {
				delete(x.arrowsOn, end)
			}
		}
	}
}

// arrowEnds are the objects an arrow's ends are on ("" for an end on none).
func arrowEnds(arrow model.Object) (from, to string) {
	end := func(key string) string {
		e, _ := arrow.Props[key].(map[string]any)
		id, _ := e["object"].(string)
		return id
	}
	return end("from"), end("to")
}

// indexed is a BoardView that keeps an Index.
type indexed interface {
	MentionIndex() *Index
}

// indexOf is b's Index, or one made of its objects now when it keeps none.
func indexOf(b BoardView) *Index {
	if v, ok := b.(indexed); ok {
		return v.MentionIndex()
	}
	x := NewIndex()
	for _, o := range b.Objects() {
		x.Add(o)
	}
	return &x
}
