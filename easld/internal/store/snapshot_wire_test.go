package store

import (
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// Encode writes the snapshot's objects as it writes everything else: the bytes of its JSON, the
// objects' and the board's unknown keys sorted in among the known ones.
func TestEncodeIsTheBytesOfJSON(t *testing.T) {
	at := time.Date(2026, 1, 2, 3, 4, 5, 0, time.UTC)
	format := Format
	snap := &Snapshot{
		Format: &format, ID: "b", Root: "/r/é", Revision: 4, HasTray: true,
		Unknown: map[string]any{"aaa": 1.0, "objects": "overridden", "zzz": []any{"x"}},
		Objects: []model.Object{
			{ID: "obj_1", Type: model.Note, CreatedBy: model.Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at, ContentRev: 2, ContentUpdatedAt: at,
				Props: map[string]any{"markdown": "a/b"}, Unknown: map[string]any{"aaa": 1.0, "frame0": "x", "zzz": nil}},
			{ID: "obj_2", Type: model.Shape, CreatedBy: model.Actor{Kind: "agent", Tile: "t"}, CreatedAt: at, UpdatedAt: at},
		},
		FinalAnswers: map[string]string{"t": "done"},
	}
	want, err := swiftjson.Encode(snap.JSON(), false, true)
	if err != nil {
		t.Fatal(err)
	}
	got, err := snap.Encode()
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != string(want) {
		t.Fatalf("got  %s\nwant %s", got, want)
	}
	snap.Objects = nil
	want, _ = swiftjson.Encode(snap.JSON(), false, true)
	if got, _ = snap.Encode(); string(got) != string(want) {
		t.Fatalf("empty: got  %s\nwant %s", got, want)
	}
}
