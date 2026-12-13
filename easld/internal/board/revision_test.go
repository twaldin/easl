package board

import (
	"math"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

// lastRevision is the last revision a board file holds exactly, where an int holds it: 2^53, or
// 2^31 - 1 where an int is 32 bits.
const lastRevision = min(1<<53, math.MaxInt)

// The review of the folder boards a repository's board takes in updated a note taken in at rev
// 2^53: the update went through at 2^53 + 1, which its reply and object.get reported as 2^53, a
// double's rounding, and a second update at that rev was refused. A write that would take an
// object's rev, or the board's revision, past the last a board file holds exactly is refused, the
// board as it was; one that takes it there goes through, and reports it exactly.
func TestAWriteNeverTakesARevisionPastWhatABoardFileHolds(t *testing.T) {
	at := time.Date(2026, 10, 1, 12, 0, 0, 0, time.UTC)
	board := func(revision, rev int) *Board {
		return FromSnapshot(&store.Snapshot{ID: "brd_revision", Root: "/r", Revision: revision, Objects: []model.Object{{
			ID: "obj_note", Type: model.Note, Frame: model.Frame{W: 200, H: 100}, Z: 1, Rev: rev, CreatedBy: model.Actor{Kind: "user"},
			CreatedAt: at, UpdatedAt: at, Props: map[string]any{"markdown": "note"},
		}}})
	}
	update := func(b *Board, rev int, markdown string) error {
		return b.Sending(func() error {
			_, err := b.Update("obj_note", &rev, nil, nil, map[string]any{"markdown": markdown}, "", "")
			return err
		}, nil)
	}
	unchanged := func(t *testing.T, b *Board, revision, rev int) {
		t.Helper()
		if o := b.Objects()["obj_note"]; o.Rev != rev || o.Props["markdown"] != "note" || b.Revision() != revision || len(b.Objects()) != 1 {
			t.Errorf("the board is at revision %d, its note %+v, want revision %d and the note at rev %d as it was", b.Revision(), o, revision, rev)
		}
	}
	t.Run("an object at the last rev", func(t *testing.T) {
		b := board(1, lastRevision)
		if err := update(b, lastRevision, "later"); err == nil {
			t.Fatal("updated an object past the last rev a board file holds")
		}
		unchanged(t, b, 1, lastRevision)
	})
	t.Run("an object a rev below it", func(t *testing.T) {
		b := board(1, lastRevision-1)
		if err := update(b, lastRevision-1, "note"); err != nil {
			t.Fatal(err)
		}
		if o := b.Objects()["obj_note"]; o.Rev != lastRevision || int(o.APIJSON()["rev"].(float64)) != lastRevision {
			t.Errorf("the note is at rev %d, reported %v, want %d", o.Rev, o.APIJSON()["rev"], lastRevision)
		}
		if err := update(b, lastRevision, "later"); err == nil {
			t.Error("updated the note past the last rev a board file holds")
		}
	})
	t.Run("a board at the last revision", func(t *testing.T) {
		b := board(lastRevision, 1)
		if err := update(b, 1, "later"); err == nil {
			t.Error("updated an object of a board past the last revision a board file holds")
		}
		if err := b.Sending(func() error {
			_, err := b.Create(model.Note, map[string]any{"markdown": "new"}, nil, "", "")
			return err
		}, nil); err == nil {
			t.Error("created an object on a board past the last revision a board file holds")
		}
		if err := b.Atomically(func() error { return nil }); err == nil {
			t.Error("began a batch past the last revision a board file holds")
		}
		unchanged(t, b, lastRevision, 1)
	})
}
