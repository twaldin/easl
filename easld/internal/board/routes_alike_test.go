package board

import (
	"math"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
)

// routesAlike keeps the edits routing reads nothing of: a terminal's, a page's, a note's or an
// html tile's props, a question's other than `archived`, z, parent, revision, times and expiry.
// A type, a frame (to the bit, the sign of zero included), a question archived, or a prop of an
// arrow, group, shape, code tile or diagram (to the bit, as the same Go type) routes again.
func TestRoutesAlikeKeepsOnlyEditsRoutingReadsNothingOf(t *testing.T) {
	negZero := math.Copysign(0, -1)
	at := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	of := func(typ model.ObjectType, props map[string]any) model.Object {
		return model.Object{ID: "obj_a", Type: typ, Frame: model.Frame{X: 10, Y: 20, W: 300, H: 200}, Z: 1, Rev: 1, CreatedAt: at, UpdatedAt: at, Props: props}
	}
	arrowTo := func(y any) model.Object {
		return of(model.Arrow, map[string]any{"from": map[string]any{"object": "obj_b"}, "to": map[string]any{"point": []any{0.0, y}}})
	}
	at0 := of(model.Note, map[string]any{})
	at0.Frame.X = 0
	atNaN := of(model.Note, map[string]any{})
	atNaN.Frame.X = math.NaN()
	set := func(key string, v any) func(*model.Object) { return func(o *model.Object) { o.Props[key] = v } }
	for _, c := range []struct {
		name  string
		was   model.Object
		edit  func(*model.Object)
		alike bool
	}{
		{"a terminal's lifecycle", of(model.Terminal, map[string]any{}), set("lifecycle", map[string]any{"state": "working"}), true},
		{"a terminal's title", of(model.Terminal, map[string]any{"title": "a"}), set("title", "b"), true},
		{"a note's text", of(model.Note, map[string]any{"markdown": "a"}), set("markdown", "b"), true},
		{"a page's url", of(model.Browser, map[string]any{"url": "https://a"}), set("url", "https://b"), true},
		{"an html tile's page", of(model.HTML, map[string]any{"html": "a"}), set("html", "b"), true},
		{"a question answered", of(model.Question, map[string]any{"status": "open"}), set("status", "answered"), true},
		{"a note archived", of(model.Note, map[string]any{}), set("archived", true), true},
		{"z, parent, revision, times and expiry", of(model.Note, map[string]any{}), func(o *model.Object) {
			o.Z, o.Parent, o.Rev, o.ContentRev, o.UpdatedAt, o.Expires = 9, "obj_g", 2, 2, at.Add(time.Hour), &at
		}, true},
		{"nothing, at x NaN", atNaN, func(*model.Object) {}, true},
		{"the type", of(model.Note, map[string]any{}), func(o *model.Object) { o.Type = model.Image }, false},
		{"the frame", of(model.Note, map[string]any{}), func(o *model.Object) { o.Frame.W++ }, false},
		{"x from +0 to -0", at0, func(o *model.Object) { o.Frame.X = negZero }, false},
		{"a question archived", of(model.Question, map[string]any{"status": "answered"}), set("archived", true), false},
		{"an arrow's colour", arrowTo(1.0), set("color", "red"), false},
		{"an arrow's free end from +0 to -0", arrowTo(0.0), set("to", map[string]any{"point": []any{0.0, negZero}}), false},
		{"an arrow's free end as an int", arrowTo(1.0), set("to", map[string]any{"point": []any{0.0, 1}}), false},
		{"a group's title", of(model.Group, map[string]any{"members": []any{}, "title": "a"}), set("title", "b"), false},
		{"a shape's fill", of(model.Shape, map[string]any{"kind": "rect"}), set("fill", "solid"), false},
		{"a code tile's range", of(model.Code, map[string]any{"path": "a.go"}), set("range", map[string]any{"start": 40.0}), false},
		{"a diagram's graph", of(model.Diagram, map[string]any{"kind": "calls"}), set("graph", map[string]any{}), false},
	} {
		now := c.was.Clone()
		c.edit(&now)
		if got := routesAlike(c.was, now); got != c.alike {
			t.Errorf("%s: routesAlike = %v, want %v", c.name, got, c.alike)
		}
	}
}
