package board

import (
	"fmt"
	"math"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/question"
	"github.com/twaldin/easl/easld/internal/store"
)

// requireSent fails t when any event b announced, as recorded in events from the first n on,
// would be a line past b.MaxLine.
func requireSent(t *testing.T, b *Board, events *[]model.Event, n int) {
	t.Helper()
	for _, e := range (*events)[n:] {
		if line := b.eventLineLen(e); line > b.MaxLine {
			t.Fatalf("announced a %d-byte %s line, past the %d easld can send", line, e.Name, b.MaxLine)
		}
	}
}

// dependents builds, write by write, each an API write, a note kept and a note that expires at due
// with what depends on them: shaped by shape, n times. It answers how many of those writes were
// refused too_large, and the note that expires.
func dependents(t *testing.T, b *Board, due time.Time, shape string, n int) (refused int, ending model.Object) {
	t.Helper()
	create := func(typ model.ObjectType, props map[string]any, f *model.Frame, expiry ...Expiry) (model.Object, error) {
		var o model.Object
		err := api(b, func() error {
			var err error
			o, err = b.Create(typ, props, f, "", "", expiry...)
			return err
		})
		return o, err
	}
	kept, err := create(model.Note, map[string]any{"markdown": "Keep"}, frame(0, 0, 200, 100))
	if err != nil {
		t.Fatal(err)
	}
	if ending, err = create(model.Note, map[string]any{"markdown": "Temporary"}, frame(0, 800, 200, 100), Expiry{At: &due}); err != nil {
		t.Fatal(err)
	}
	inner := ""
	for i := range n {
		var err error
		switch shape {
		case "groups":
			_, err = create(model.Group, map[string]any{"members": []any{kept.ID, ending.ID}, "title": fmt.Sprintf("collection %d", i)}, nil)
		case "nested groups":
			if inner == "" {
				var g model.Object
				if g, err = create(model.Group, map[string]any{"members": []any{kept.ID, ending.ID}, "title": "inner"}, nil); err == nil {
					inner = g.ID
				}
				break
			}
			_, err = create(model.Group, map[string]any{"members": []any{inner}, "title": fmt.Sprintf("around %d", i)}, nil)
		case "arrows":
			_, err = create(model.Arrow, map[string]any{"from": map[string]any{"object": kept.ID}, "to": map[string]any{"object": ending.ID}, "label": fmt.Sprintf("link %d", i)}, nil)
		}
		if err != nil {
			requireTooLarge(t, err, shape)
			refused++
		}
	}
	return refused, ending
}

// The review of the answer path made two notes, one to expire, and 80 groups around both, at
// a 25,129-byte line that fit the longest board.get of the same board made with no line: all 82
// were taken, and the expiry, refitting the groups around the note it deleted, grew the
// desktop's read from 22,958 to 25,279 bytes and the longest board.get to 27,425. What an object
// past its expires takes with it is measured as what depends on it is made: the groups it refits,
// however deep, and the arrows it lets go, as wide as their numbers may come. Those the line has
// no room for are refused; the expiry of what was taken goes, and every line stays within it.
func TestAnObjectsExpiryIsMeasuredWithAllItWrites(t *testing.T) {
	due := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	for _, shape := range []string{"groups", "nested groups", "arrows"} {
		t.Run(shape, func(t *testing.T) {
			twin := clockedAt("/r")
			if refused, _ := dependents(t, twin, due, shape, 40); refused != 0 {
				t.Fatalf("%d refused with no line", refused)
			}
			limit, _ := boardGetLine(t, twin)
			b := clockedAt("/r")
			b.MaxLine = limit
			refused, ending := dependents(t, b, due, shape, 40)
			if refused == 0 {
				t.Fatalf("all of what depends on the note was taken at the %d-byte line its board.get read with no line", limit)
			}
			before, _ := boardGetLine(t, b)
			events := recorder(b)
			at := due.Add(345678901)
			b.Clock = func() time.Time { return at }
			if deleted := b.ExpireObjects(at); len(deleted) != 1 || deleted[0] != ending.ID || len(b.settleHeld) != 0 {
				t.Fatalf("expired %v, held %v", deleted, b.settleHeld)
			}
			after, _ := boardGetLine(t, b)
			if after > limit {
				t.Fatalf("%d of 40 taken: board.get grew from %d to %d bytes as the note expired, past the %d-byte line", 40-refused, before, after, limit)
			}
			requireSent(t, b, events, 0)
			for _, o := range b.objects {
				if n := objectGetFrame + ReplyIDLimit + len(encoded(t, b.ReportedOne(o).APIJSON())); n > limit {
					t.Fatalf("object.get of %s %s is a %d-byte line, past the %d", o.Type, o.ID, n, limit)
				}
			}
			t.Logf("%d of 40 taken at the %d-byte line: board.get %d bytes before the expiry, %d after", 40-refused, limit, before, after)
		})
	}
}

// An object's deletion past its expires that easld can't send, on a board held to the line it
// reads at as it was made before any was measured, is left undone and unheard, and isn't tried
// again each time the timer looks: only once settleRetry has passed, when it goes if the line has
// room.
func TestAnObjectsExpiryPastTheLineIsHeldNotRetriedAtOnce(t *testing.T) {
	due := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	b := clockedAt("/r")
	if refused, _ := dependents(t, b, due, "groups", 40); refused != 0 {
		t.Fatalf("%d refused with no line", refused)
	}
	b.MaxLine, _ = boardGetLine(t, b)
	file, events := boardFile(t, b), recorder(b)
	if deleted := b.ExpireObjects(due); len(deleted) != 0 {
		t.Fatalf("deleted %v past the line", deleted)
	}
	held := ""
	for id, until := range b.settleHeld {
		if until != due.Add(settleRetry) {
			t.Fatalf("%s held until %v", id, until)
		}
		held = id
	}
	if got := boardFile(t, b); got != file || len(*events) != 0 || len(b.settleHeld) != 1 {
		t.Fatalf("the refused deletion left %d events, held %v, the board\n%s", len(*events), b.settleHeld, got)
	}
	if deleted := b.ExpireObjects(due.Add(settleRetry - time.Nanosecond)); len(deleted) != 0 {
		t.Fatalf("deleted %v before settleRetry passed", deleted)
	}
	b.MaxLine = math.MaxInt
	if deleted := b.ExpireObjects(due.Add(settleRetry)); len(deleted) != 1 || deleted[0] != held || len(b.settleHeld) != 0 {
		t.Fatalf("deleted %v, held %v", deleted, b.settleHeld)
	}
}

// The review of the answer path asked a question due to expire and made eight groups around it,
// all taken at a 2,850-byte line its board read within, at 2,787 bytes: expiring it shrank it,
// which refit the eight groups, and needed 3,088. The expiry was refused, the ask left open and
// held to be tried again on a board that would never have room for it. What an ask's expiry and
// archiving refit around it is measured as the groups are made: those the line has no room for
// are refused, and the ask expires and is archived within the line.
func TestAGroupedAsksExpiryIsMeasuredAsItsGroupsAreMade(t *testing.T) {
	due := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	build := func(b *Board) (q model.Object, refused int) {
		if err := api(b, func() error { q = ask(t, b, expiring(due), nil, ""); return nil }); err != nil {
			t.Fatal(err)
		}
		for i := range 8 {
			err := api(b, func() error {
				_, err := b.Create(model.Group, map[string]any{"members": []any{q.ID}, "title": fmt.Sprintf("group %d", i)}, nil, "", "")
				return err
			})
			if err != nil {
				requireTooLarge(t, err, "a group around the ask")
				refused++
			}
		}
		return q, refused
	}
	twin := clockedAt("/r")
	build(twin)
	limit, _ := boardGetLine(t, twin)
	b := clockedAt("/r")
	b.MaxLine = limit
	q, refused := build(b)
	if refused == 0 {
		t.Fatalf("all eight groups were taken at the %d-byte line the board read with no line", limit)
	}
	events := recorder(b)
	at := due.Add(123456789)
	b.Clock = func() time.Time { return at }
	if expired := b.ExpireQuestions(at); len(expired) != 1 || len(b.settleHeld) != 0 {
		t.Fatalf("expired %v, the ask %v, held %v", expired, b.objects[q.ID].Props["status"], b.settleHeld)
	}
	if line, _ := boardGetLine(t, b); line > limit {
		t.Fatalf("the expired ask left board.get a %d-byte line, past the %d", line, limit)
	}
	if archived := b.ArchiveQuestions(at.Add(48 * time.Hour)); len(archived) != 1 || len(b.settleHeld) != 0 {
		t.Fatalf("archived %v, held %v", archived, b.settleHeld)
	}
	if line, _ := boardGetLine(t, b); line > limit {
		t.Fatalf("the archived ask left board.get a %d-byte line, past the %d", line, limit)
	}
	requireSent(t, b, events, 0)
}

// What an object may come to as easld writes it for what it depends on (a group refit around an
// expiring or settling member, however deep; an arrow let go of an end easld deletes; a terminal
// whose follow tile expires) is measured again as what it depends on changes, and only then: at
// each step every object measured is measured at what it sends and may come to, to the byte.
func TestWhatAnObjectDependsOnIsMeasuredAgainAsItChanges(t *testing.T) {
	due := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	b := clockedAt(t.TempDir())
	b.MaxLine = math.MaxInt
	step := func(what string, write func() error) {
		t.Helper()
		if err := api(b, write); err != nil {
			t.Fatalf("%s: %v", what, err)
		}
		b.boardGetLen()
		measuredMeansSent(t, b, what)
	}
	var kept, ending, other, inner, outer, arrow, term, follow model.Object
	step("made", func() (err error) {
		kept, _ = b.Create(model.Note, map[string]any{"markdown": "keep"}, frame(0, 0, 200, 100), "", "")
		ending, _ = b.Create(model.Note, map[string]any{"markdown": "end"}, frame(0, 300, 200, 100), "", "")
		other, _ = b.Create(model.Note, map[string]any{"markdown": "other"}, frame(600, 0, 200, 100), "", "")
		inner, _ = b.Create(model.Group, map[string]any{"members": []any{kept.ID, ending.ID}}, nil, "", "")
		outer, _ = b.Create(model.Group, map[string]any{"members": []any{inner.ID, other.ID}}, nil, "", "")
		arrow, _ = b.Create(model.Arrow, map[string]any{"from": map[string]any{"object": kept.ID}, "to": map[string]any{"object": other.ID}}, nil, "", "")
		term, _ = b.Create(model.Terminal, map[string]any{"follow": true}, frame(1200, 0, 600, 400), "", "")
		follow, err = b.Create(model.Code, map[string]any{"path": "a.go", "followOf": term.ID}, frame(1200, 600, 600, 400), "", "")
		return err
	})
	if b.sized[outer.ID].later != 0 || b.sized[arrow.ID].later != 0 || b.sized[term.ID].later != 0 {
		t.Fatalf("with nothing to expire: %+v, %+v, %+v", b.sized[outer.ID], b.sized[arrow.ID], b.sized[term.ID])
	}
	step("a member set to expire", func() error {
		_, err := b.Update(ending.ID, nil, nil, nil, nil, "", "", Expiry{At: &due})
		return err
	})
	if b.sized[inner.ID].later == 0 || b.sized[outer.ID].later == 0 {
		t.Fatalf("groups around an expiring note measured at %+v and %+v", b.sized[inner.ID], b.sized[outer.ID])
	}
	step("an arrow's end set to expire", func() error {
		_, err := b.Update(other.ID, nil, nil, nil, nil, "", "", Expiry{At: &due})
		return err
	})
	if b.sized[arrow.ID].later == 0 {
		t.Fatalf("an arrow bound to an expiring note measured at %+v", b.sized[arrow.ID])
	}
	step("a follow tile set to expire", func() error {
		_, err := b.Update(follow.ID, nil, nil, nil, nil, "", "", Expiry{At: &due})
		return err
	})
	if b.sized[term.ID].later == 0 {
		t.Fatalf("a terminal whose follow tile expires measured at %+v", b.sized[term.ID])
	}
	var q model.Object
	step("an ask joins", func() error {
		q = ask(t, b, askProps(map[string]any{"asker": map[string]any{"name": "cos"}}), frame(0, 600, 460, 188), "")
		_, err := b.Update(inner.ID, nil, nil, nil, map[string]any{"members": []any{kept.ID, ending.ID, q.ID}}, "", "")
		return err
	})
	step("the ask is answered", func() error {
		_, err := b.Update(q.ID, nil, nil, nil, map[string]any{"status": "answered", "answer": map[string]any{"option": "a"}}, "", "")
		return err
	})
	limit := b.MaxLine
	b.MaxLine, _ = boardGetLine(t, b)
	if err := api(b, func() error {
		_, err := b.Update(kept.ID, nil, nil, nil, nil, "", "", Expiry{At: &due})
		return err
	}); err == nil {
		t.Fatal("an expiry the line has no room for was taken")
	}
	b.MaxLine = limit
	b.boardGetLen()
	measuredMeansSent(t, b, "a refused expiry put back")
	step("expiries cleared", func() error {
		for _, id := range []string{ending.ID, other.ID, follow.ID} {
			if _, err := b.Update(id, nil, nil, nil, nil, "", "", Expiry{}); err != nil {
				return err
			}
		}
		return nil
	})
	step("a group let go", func() error { return b.Delete(inner.ID, "") })
	if b.sized[outer.ID].later != 0 || b.sized[arrow.ID].later != 0 || b.sized[term.ID].later != 0 {
		t.Fatalf("with nothing left to expire: %+v, %+v, %+v", b.sized[outer.ID], b.sized[arrow.ID], b.sized[term.ID])
	}
}

// A terminal's follow tile past its expires is deleted, and the terminal stops following, within
// the line its follow was measured at as the tile was made to expire.
func TestAFollowTilesExpiryStopsItsTerminalWithinTheLine(t *testing.T) {
	due := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	b := clockedAt(t.TempDir())
	term, _ := b.Create(model.Terminal, map[string]any{"follow": true}, frame(0, 0, 600, 400), "", "")
	b.Create(model.Code, map[string]any{"path": "a.go", "followOf": term.ID}, frame(0, 600, 600, 400), "", "", Expiry{At: &due})
	most, _ := b.boardGetExact(nil)
	b.MaxLine = most
	at := due.Add(987654321)
	b.Clock = func() time.Time { return at }
	if deleted := b.ExpireObjects(at); len(deleted) != 1 || b.objects[term.ID].Props["follow"] != false {
		t.Fatalf("deleted %v, the terminal %v", deleted, b.objects[term.ID].Props)
	}
	if line, _ := boardGetLine(t, b); line > most {
		t.Fatalf("board.get is a %d-byte line once the follow tile expired, measured at %d", line, most)
	}
}

// The review of the answer path opened a board whose closed questions were past their archive
// delay, held to the line it read at: opening it archived them in the board file, and board.get
// grew past the line. A board opens with them archived only as far as easld can still send it:
// one the line has no room for is left as it is, on the board and in its file, to be archived
// once settleRetry has passed; one it has room for is archived as before, with no revision. A
// close that would leave the board to open again past the line is refused.
func TestAnArchiveAsTheBoardOpensIsMeasured(t *testing.T) {
	dir := t.TempDir()
	root := filepath.Join(dir, "asks")
	if err := os.MkdirAll(root, 0o755); err != nil {
		t.Fatal(err)
	}
	id := store.PathID(root)
	old := time.Now().UTC().Add(-72 * time.Hour).Truncate(time.Second)
	format := store.Format
	snap := &store.Snapshot{Format: &format, ID: id, Root: root, Revision: 19}
	for i := range 24 {
		snap.Objects = append(snap.Objects, model.Object{
			ID: fmt.Sprintf("obj_cancelled%02d", i), Type: model.Question, Rev: 3, CreatedAt: old, UpdatedAt: old,
			CreatedBy: model.Actor{Kind: "user"}, Frame: model.Frame{X: float64(i) * 500, W: 460, H: 188},
			Props: askProps(map[string]any{"status": "cancelled", "archiveAfter": 60.0, "asker": map[string]any{"name": "cos"}}),
		})
	}
	reg := NewRegistry(filepath.Join(dir, "boards"), time.Hour, "")
	if err := reg.Store.Write(snap); err != nil {
		t.Fatal(err)
	}
	stored, err := os.ReadFile(reg.Store.Path(id))
	if err != nil {
		t.Fatal(err)
	}
	unarchived := FromSnapshot(snap)
	unarchived.opening = strings.Repeat("O", 26)
	limit, _ := boardGetLine(t, unarchived)
	reg.MaxLine = limit
	reg.Mu.Lock()
	defer reg.Mu.Unlock()
	opened := time.Now()
	b, err := reg.Open(root)
	if err != nil {
		t.Fatal(err)
	}
	for _, o := range b.objects {
		if o.Props["archived"] == true {
			t.Fatalf("%s was archived past the line", o.ID)
		}
		if held := b.settleHeld[o.ID]; held.Before(opened.Add(settleRetry)) || held.After(time.Now().Add(settleRetry)) {
			t.Fatalf("%s held until %v, opened at %v", o.ID, held, opened)
		}
	}
	if line, _ := boardGetLine(t, b); line > limit {
		t.Fatalf("the board opened at a %d-byte board.get, past the %d-byte line", line, limit)
	}
	if now, _ := os.ReadFile(reg.Store.Path(id)); string(now) != string(stored) {
		t.Fatal("the board file was written with archives past the line")
	}
	requireTooLarge(t, reg.Close(id, nil, nil), "the close of a board that opens again past the line")
	if _, open := reg.Board(id); !open {
		t.Fatal("the refused close closed the board")
	}
	reg.MaxLine, b.MaxLine = 0, 0
	if err := reg.Close(id, nil, nil); err != nil {
		t.Fatal(err)
	}
	again, err := reg.Open(root)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reg.Close(id, nil, nil) }()
	if again.Revision() != 19 || len(again.dueArchives(time.Now())) != 0 {
		t.Fatalf("opened with room at revision %d, %v still due", again.Revision(), again.dueArchives(time.Now()))
	}
	for _, o := range again.objects {
		if o.Rev != 3 || !question.Read(o.Props).Archived {
			t.Fatalf("%s opened with room at rev %d, %v", o.ID, o.Rev, o.Props)
		}
	}
}

// The review of the answer path queued a composer prompt on a board held to the 452-byte line it
// read at: the composer timer returned it, unmeasured, and board.get grew to 615 bytes, where the
// exit sweep measured the same return and kept the queue. The timer's return is an API write as
// the sweep's is: one easld can't send leaves the queue and receipts as they were, unheard, and
// isn't tried again until settleRetry has passed, when it goes if the line has room.
func TestTheComposerTimersReturnPastTheLineIsHeld(t *testing.T) {
	b := clockedAt("/r")
	term, _ := b.Create(model.Terminal, map[string]any{"name": "worker"}, frame(0, 0, 600, 400), "", "")
	queued := time.Date(2026, 12, 12, 9, 30, 0, 0, time.UTC)
	b.QueueComposerPrompt("one", term.ID, []model.Mention{{ID: "men_source", Target: map[string]any{"kind": "object", "object": term.ID}, Label: "one", StagedAt: queued}}, false, "vw_viewer01", queued)
	b.MaxLine, _ = boardGetLine(t, b)
	file, events := boardFile(t, b), recorder(b)
	due := queued.Add(composerLifetime + time.Second)
	b.ExpireComposerPrompts(due)
	if got := boardFile(t, b); got != file || len(*events) != 0 || len(b.ComposerQueues()) != 1 || len(b.ComposerReceipts("vw_viewer01")) != 0 {
		t.Fatalf("the refused return left %d events, queues %v, receipts %v, the board\n%s", len(*events), b.ComposerQueues(), b.ComposerReceipts("vw_viewer01"), got)
	}
	if held := b.composerHeld[term.ID]; held != due.Add(settleRetry) {
		t.Fatalf("the queue is held until %v", held)
	}
	b.ExpireComposerPrompts(due.Add(settleRetry - time.Nanosecond))
	if len(b.ComposerQueues()) != 1 {
		t.Fatal("the queue was returned before settleRetry passed")
	}
	b.MaxLine += 400
	b.ExpireComposerPrompts(due.Add(settleRetry))
	if len(b.ComposerQueues()) != 0 || len(b.ComposerReceipts("vw_viewer01")) != 1 || len(b.composerHeld) != 0 {
		t.Fatalf("the return with room left queues %v, receipts %v, held %v", b.ComposerQueues(), b.ComposerReceipts("vw_viewer01"), b.composerHeld)
	}
	if line, _ := boardGetLine(t, b); line > b.MaxLine {
		t.Fatalf("the return left board.get a %d-byte line, past the %d", line, b.MaxLine)
	}
}

func TestExpiredComposerReturnDoesNotBlockAnotherDrain(t *testing.T) {
	for _, held := range []bool{false, true} {
		t.Run(fmt.Sprint("held=", held), func(t *testing.T) {
			b := clockedAt("/r")
			a, _ := b.Create(model.Terminal, map[string]any{"name": "first"}, frame(0, 0, 600, 400), "", "")
			c, _ := b.Create(model.Terminal, map[string]any{"name": "second"}, frame(0, 0, 600, 400), "", "")
			now := time.Now()
			b.QueueComposerPrompt("current", c.ID, []model.Mention{staged("men_current", c.ID, "second")}, false, "", now)
			b.QueueComposerPrompt("expired", a.ID, []model.Mention{staged("men_expired", a.ID, "first")}, false, "vw_viewer01", now.Add(-composerLifetime-time.Second))
			b.MaxLine, _ = boardGetLine(t, b)
			if held {
				b.ExpireComposerPrompts(now)
				if !b.composerHeld[a.ID].After(now) {
					t.Fatal("the timer should have held the oversized return")
				}
			}
			err := b.Sending(func() error {
				resolved, _ := b.Drain(false, c.ID, "current", false)
				if len(resolved) != 1 {
					t.Errorf("second terminal's drain resolved %d mentions, want one", len(resolved))
				}
				return nil
			}, nil)
			if err != nil {
				t.Fatal(err)
			}
			if queues := b.ComposerQueues(); queues[a.ID] == "" || queues[c.ID] != "" || len(b.ComposerReceipts("vw_viewer01")) != 0 {
				t.Fatalf("drain left queues %v and first terminal receipts %v", queues, b.ComposerReceipts("vw_viewer01"))
			}
			if resolved, _ := b.Drain(true, a.ID, "expired", false); len(resolved) != 0 {
				t.Fatalf("an expired prompt was still claimable: %v", resolved)
			}
		})
	}
}

func TestSharedGroupsReserveEachPathWithoutExpandingIt(t *testing.T) {
	graph := func(depth int) (*Board, model.Object) {
		b := clockedAt("/r")
		due := b.Clock().Add(time.Hour)
		ending, err := b.Create(model.Note, map[string]any{"markdown": "Temporary"}, frame(0, 0, 200, 100), "", "", Expiry{At: &due})
		if err != nil {
			t.Fatal(err)
		}
		members := []any{ending.ID}
		var top model.Object
		for range depth {
			var other model.Object
			top, err = b.Create(model.Group, map[string]any{"members": members}, nil, "", "")
			if err != nil {
				t.Fatal(err)
			}
			other, err = b.Create(model.Group, map[string]any{"members": members}, nil, "", "")
			if err != nil {
				t.Fatal(err)
			}
			members = []any{top.ID, other.ID}
		}
		return b, top
	}
	b, top := graph(12)
	if got, want := b.refitSlack(top), 4*widestNumber-frameLen(top.Frame)+stampSlack(top, 1<<11); got != want {
		t.Fatalf("shared group reserved %d bytes, want %d for all 2048 paths", got, want)
	}
	b, top = graph(40)
	b.MaxLine = 32 << 20
	err := b.Sending(func() error {
		_, err := b.Create(model.Group, map[string]any{"members": []any{top.ID}}, nil, "", "")
		return err
	}, nil)
	requireTooLarge(t, err, "adding another oversized reservation")
	line, _ := boardGetLine(t, b)
	if most, now := b.boardGetExact(nil); most <= b.MaxLine || now != line {
		t.Fatalf("large reservation measured as %d bytes, %d now; want past %d, with %d now", most, now, b.MaxLine, line)
	}
}

func TestCyclicGroupsCountOnlyRoutesWithoutRepeatedGroups(t *testing.T) {
	b := clockedAt("/r")
	due := b.Clock().Add(time.Hour)
	ending, err := b.Create(model.Note, nil, frame(0, 0, 200, 100), "", "", Expiry{At: &due})
	if err != nil {
		t.Fatal(err)
	}
	a, err := b.Create(model.Group, map[string]any{"members": []any{ending.ID}}, nil, "", "")
	if err != nil {
		t.Fatal(err)
	}
	c, err := b.Create(model.Group, map[string]any{"members": []any{a.ID, ending.ID}}, nil, "", "")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := b.Update(a.ID, nil, nil, nil, map[string]any{"members": []any{c.ID, ending.ID}}, "", UserActor); err != nil {
		t.Fatal(err)
	}
	top, err := b.Create(model.Group, map[string]any{"members": []any{a.ID, c.ID}}, nil, "", "")
	if err != nil {
		t.Fatal(err)
	}
	if got, want := b.refitSlack(top), 4*widestNumber-frameLen(top.Frame)+stampSlack(top, 4); got != want {
		t.Fatalf("cyclic group reserved %d bytes, want %d for four routes without repeated groups", got, want)
	}
}
