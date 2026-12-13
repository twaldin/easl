package board

import (
	"fmt"
	"maps"
	"math"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
)

// unaskedBoard is a board holding what easld changes itself with no write asked of it: asks that
// expire and are archived, at zooms whose closed frames take more digits, answered and kept;
// terminals saved working or blocked, and failed ones whose saved health a reopening fills in;
// and composer prompts queued for two viewers, which a close, an exit or their expiry return.
func unaskedBoard(t *testing.T, due time.Time) *Board {
	t.Helper()
	b := clockedAt(t.TempDir())
	b.opening = "OPENINGOPENINGOPENINGOPENI"
	for i, extra := range []map[string]any{
		{"expiresAt": iso(due)},
		{"expiresAt": iso(due), "zoom": 1.37, "context": []any{map[string]any{"url": "https://example.com/a/b"}}},
		{"expiresAt": iso(due), "zoom": 0.73, "askConfidence": true},
		{"expiresAt": iso(due), "keep": true},
		{},
	} {
		props := askProps(map[string]any{"asker": map[string]any{"name": "cos"}, "question": fmt.Sprintf("Ship build %d?", i)})
		maps.Copy(props, extra)
		ask(t, b, props, nil, "")
	}
	// Asks closed since, by the user or an agent: answered, cancelled and kept, expired at once.
	for _, closing := range []struct {
		patch  map[string]any
		caller string
	}{
		{map[string]any{"status": "answered", "answer": map[string]any{"option": "a"}}, ""},
		{map[string]any{"status": "answered", "answer": map[string]any{"option": "b", "note": "later/é"}}, "obj_writer"},
		{map[string]any{"status": "cancelled", "keep": true}, "obj_writer"},
		{map[string]any{"status": "expired", "archiveAfter": 0.0}, ""},
	} {
		closed := ask(t, b, askProps(map[string]any{"asker": map[string]any{"name": "cos"}}), nil, "")
		if _, err := b.Update(closed.ID, nil, nil, nil, closing.patch, closing.caller, ""); err != nil {
			t.Fatal(err)
		}
	}
	long := strings.Repeat("e", 520) + "\x01"
	var terminals []string
	for i, lifecycle := range []map[string]any{
		{"state": "working"},
		{"state": "blocked", "message": "Allow edit?"},
		{"state": "working", "restored": 0.0},
		{"state": "working", "restored": true},
		{"state": "idle", "error": "boom", "message": "boom"},
		{"state": "blocked", "error": long, "message": long, "errorCount": 0.0, "errorSince": ""},
		{"state": "idle"},
	} {
		o, err := b.Create(model.Terminal, map[string]any{"name": fmt.Sprintf("t%d", i), "lifecycle": lifecycle}, frame(float64(i)*700, 3000, 600, 400), "", "")
		if err != nil {
			t.Fatal(err)
		}
		terminals = append(terminals, o.ID)
	}
	target, _ := b.Create(model.Note, map[string]any{"markdown": "a"}, frame(0, 6000, 200, 100), "", "")
	for viewer, n := range map[string]int{"vw_viewer01": 6, "vw_viewer02": 2} {
		for _, terminal := range terminals[:2] {
			var mentions []model.Mention
			for i := range n {
				mentions = append(mentions, model.Mention{ID: fmt.Sprintf("men_%s_%s_%d", viewer, terminal, i), Target: map[string]any{"kind": "object", "object": target.ID}, Label: "ref", StagedAt: due})
			}
			b.QueueComposerPrompt("see these", terminal, mentions, false, viewer, due)
		}
	}
	// What easld stamps later is a later time, to the nanosecond.
	at := due.Add(time.Hour + 123456789)
	b.Clock = func() time.Time { return at }
	return b
}

// The review of the answer path found a board read growing past the line with no write asked of
// it: a close returning a composer mention, 48 asks expiring together, a working terminal marked
// restored as its board opened again. What easld changes itself is measured before it comes:
// each object as it may come to be, and board.get with the receipts still to come. Once every
// prompt is returned, every ask expired and archived and the board opened again, no object reads
// longer than it was measured, and no read of the board longer than board.get was.
func TestWhatEaslChangesItselfIsMeasuredBeforeItComes(t *testing.T) {
	due := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	b := unaskedBoard(t, due)
	b.MaxLine = math.MaxInt
	most, now := b.boardGetLens()
	exactMost, exactNow := b.boardGetExact(b.routedFrames())
	if line, _ := boardGetLine(t, b); exactNow != line || most <= now || exactMost <= exactNow {
		t.Fatalf("board.get reads %d bytes, measured exactly at %d, and %d (counted %d) as it may come to be", line, exactNow, exactMost, most)
	}
	measures := map[string]jsonSizes{}
	for id, o := range b.objects {
		measures[id] = b.sizesOf(o)
		if got := len(encoded(t, o.APIJSON())); got != measures[id].sent {
			t.Fatalf("%s %s measured at %d bytes, sent as %d", o.Type, id, measures[id].sent, got)
		}
	}

	b.returnComposerPrompts()
	if expired := b.ExpireQuestions(due); len(expired) != 4 {
		t.Fatalf("expired %v", expired)
	}
	if archived := b.ArchiveQuestions(due.Add(48 * time.Hour)); len(archived) != 6 {
		t.Fatalf("archived %v", archived)
	}
	if len(b.ComposerQueues()) != 0 || len(b.ComposerReceipts("vw_viewer01")) != 2 {
		t.Fatalf("queues %v, receipts %v", b.ComposerQueues(), b.ComposerReceipts("vw_viewer01"))
	}
	reopened := FromSnapshot(b.Snapshot())
	reopened.opening, reopened.composerReceipts = b.opening, b.composerReceipts
	restored := 0
	for _, id := range slices.Sorted(maps.Keys(reopened.objects)) {
		o := reopened.objects[id]
		if lc, _ := o.Props["lifecycle"].(map[string]any); lc["restored"] == true {
			restored++
		}
		m := measures[id]
		if got := len(encoded(t, o.APIJSON())); got > m.sent+m.later {
			t.Fatalf("%s %s reads %d bytes once settled, measured at %d and %d more to come: %v", o.Type, id, got, m.sent, m.later, o.Props)
		}
	}
	if restored != 5 {
		t.Fatalf("%d terminals were restored", restored)
	}
	for _, settled := range []*Board{b, reopened} {
		if line, _ := boardGetLine(t, settled); line > exactMost {
			t.Fatalf("board.get reads %d bytes once settled, measured at %d as it might come to be", line, exactMost)
		}
	}
	t.Logf("board.get read %d bytes and was measured at %d as it might come to be; settled, it reads %d, opened again %d", exactNow, exactMost, func() int { n, _ := boardGetLine(t, b); return n }(), func() int { n, _ := boardGetLine(t, reopened); return n }())
}

// An ask's expiry that easld can't send, on a board held to the line it reads at as it was taken
// before any was measured, is left unwritten and unheard, and isn't tried again each time the
// timer looks: only once settleRetry has passed, when it goes if the line has room.
func TestAnAsksExpiryPastTheLineIsHeldNotRetriedAtOnce(t *testing.T) {
	due := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	b := clockedAt(t.TempDir())
	q := ask(t, b, expiring(due), nil, "")
	b.MaxLine, _ = boardGetLine(t, b)
	file, events := boardFile(t, b), recorder(b)
	if expired := b.ExpireQuestions(due); len(expired) != 0 {
		t.Fatalf("expired %v past the line", expired)
	}
	if got := boardFile(t, b); got != file || len(*events) != 0 || b.settleHeld[q.ID] != due.Add(settleRetry) {
		t.Fatalf("the refused expiry left %d events, held until %v, the board\n%s", len(*events), b.settleHeld[q.ID], got)
	}
	// Not tried again before settleRetry has passed: one refused again would be held later.
	if expired := b.ExpireQuestions(due.Add(settleRetry - time.Nanosecond)); len(expired) != 0 || b.settleHeld[q.ID] != due.Add(settleRetry) {
		t.Fatalf("expired %v, held until %v", expired, b.settleHeld[q.ID])
	}
	b.MaxLine = math.MaxInt
	if expired := b.ExpireQuestions(due.Add(settleRetry)); len(expired) != 1 || b.Objects()[q.ID].Props["status"] != "expired" || len(b.settleHeld) != 0 {
		t.Fatalf("expired %v, the ask %v, held %v", expired, b.Objects()[q.ID].Props, b.settleHeld)
	}
}

// A composer prompt's return is counted as it is queued: a queue that would leave no room for the
// receipt its return leaves the viewer is refused, the queue as it was.
func TestAComposerPromptIsMeasuredWithTheReceiptItsReturnLeaves(t *testing.T) {
	b := clockedAt(t.TempDir())
	term, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 600, 400), "", "")
	target, _ := b.Create(model.Note, map[string]any{"markdown": "a"}, frame(0, 600, 200, 100), "", "")
	mention := model.Mention{ID: "men_00000000000000000001", Target: map[string]any{"kind": "object", "object": target.ID}, Label: "ref", StagedAt: time.Now()}
	b.MaxLine, _ = boardGetLine(t, b)
	b.MaxLine += 60
	queue := func() error {
		return api(b, func() error {
			b.QueueComposerPrompt("see this", term.ID, []model.Mention{mention}, false, "vw_viewer01", time.Now())
			return nil
		})
	}
	requireTooLarge(t, queue(), "a prompt whose receipt the line has no room for")
	if len(b.ComposerQueues()) != 0 {
		t.Fatalf("the refused prompt left %v", b.ComposerQueues())
	}
	b.MaxLine += 200
	if err := queue(); err != nil {
		t.Fatal(err)
	}
	b.returnComposerPrompts()
	if line, _ := boardGetLine(t, b); line > b.MaxLine || len(b.ComposerReceipts("vw_viewer01")) != 1 {
		t.Fatalf("the returned prompt left board.get a %d-byte line against %d, receipts %v", line, b.MaxLine, b.ComposerReceipts("vw_viewer01"))
	}
}
