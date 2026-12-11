package model

import (
	"math"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// WriteAPI and WriteFile write an object as Encode writes APIJSON and FileJSON: every optional
// key present and absent, unknown keys sorting before, between and after the known ones, props
// nil, empty and nested.
func TestWriteIsWhatEncodeOfTheMapWrites(t *testing.T) {
	at := time.Date(2026, 3, 4, 5, 6, 7, 891_000_000, time.FixedZone("x", 3600))
	expires := at.Add(90 * time.Minute)
	agent := Actor{Kind: "agent", Tile: "obj_tile"}
	full := Object{
		ID: "obj_1", Type: Note, Frame: Frame{X: -1.5, Y: 2e-5, W: 1e16, H: 320}, Z: 7, Rev: 12,
		Parent: "obj_group", CreatedBy: agent, UpdatedBy: &Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at.Add(time.Second),
		ContentUpdatedAt: at.Add(time.Minute), ContentRev: 3, Expires: &expires,
		Props: map[string]any{"markdown": "a/b é \"q\" \\ \n\u2028", "list": []any{1.0, nil, map[string]any{"k": false}}, "empty": map[string]any{}},
		Unknown: map[string]any{
			"aaa": 1.0, "contentRevision": "between", "frame2": []any{"x"}, "zzz": map[string]any{"b": 1.0, "a": nil},
			"id": "known keys in Unknown are the object's own", "props": "ignored", "contentRev": "ignored",
		},
	}
	bare := Object{ID: "obj_2", Type: Shape, CreatedBy: Actor{Kind: "user"}}
	other := full
	other.Parent, other.UpdatedBy, other.Expires, other.Props, other.Unknown, other.ContentRev, other.ContentUpdatedAt = "", nil, nil, nil, map[string]any{"0": 0.0, "~": "last"}, 0, time.Time{}
	for name, o := range map[string]Object{"every key": full, "bare": bare, "no optional key": other} {
		for kind, c := range map[string]struct {
			write func(Object, *swiftjson.Writer)
			json  map[string]any
		}{
			"api":  {Object.WriteAPI, o.APIJSON()},
			"file": {Object.WriteFile, o.FileJSON()},
		} {
			want, err := swiftjson.Encode(c.json, false, true)
			if err != nil {
				t.Fatal(err)
			}
			got, err := swiftjson.EncodeCompact(func(w *swiftjson.Writer) { c.write(o, w) })
			if err != nil {
				t.Fatal(err)
			}
			if string(got) != string(want) {
				t.Errorf("%s %s:\ngot  %s\nwant %s", name, kind, got, want)
			}
		}
	}
}

// A NaN or infinity in a frame, z, or props fails the write as it fails the map's encoding.
func TestWriteFailsOnNonFiniteNumbers(t *testing.T) {
	for name, o := range map[string]Object{
		"frame": {Frame: Frame{W: math.Inf(1)}},
		"z":     {Z: math.NaN()},
		"props": {Props: map[string]any{"deep": []any{map[string]any{"n": math.Inf(-1)}}}},
	} {
		_, want := swiftjson.Encode(o.APIJSON(), false, true)
		_, got := swiftjson.EncodeCompact(func(w *swiftjson.Writer) { o.WriteAPI(w) })
		nf, ok := got.(swiftjson.NonFinite)
		if !ok || nf.Debug() != want.(swiftjson.NonFinite).Debug() {
			t.Errorf("%s: got %v, want %v", name, got, want)
		}
	}
}
