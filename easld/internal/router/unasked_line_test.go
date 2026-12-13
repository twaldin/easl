package router

import (
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/session"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// opened is the board open as id, as a test reads it after a close and an open.
func (f *fixture) opened(id string) *board.Board {
	f.t.Helper()
	b, ok := f.router.reg.Board(id)
	if !ok {
		f.t.Fatalf("board %s is not open", id)
	}
	return b
}

// desktopLine is the line easld sends the desktop viewer's own read of board: board.get as
// clients/desktop asks for it, under its request id.
func (f *fixture) desktopLine(board string) int {
	f.t.Helper()
	reply := f.router.HandleConn(map[string]any{"id": "easl-viewer-board", "method": "board.get", "params": map[string]any{"board": board}}, f.conn)
	data, err := swiftjson.Encode(reply, false, true)
	if err != nil {
		f.t.Fatal(err)
	}
	return len(data) + 1
}

// settle has easld expire, then archive, the asks due on board by at, as its expiry timer does.
func (f *fixture) settle(board string, at time.Time) {
	f.t.Helper()
	f.router.reg.Mu.Lock()
	defer f.router.reg.Mu.Unlock()
	b := f.opened(board)
	b.ExpireQuestions(at)
	b.ArchiveQuestions(at.Add(time.Hour))
}

// The review of the answer path queued a composer mention on a board whose viewer's longest
// board.get fit at 709 bytes and closed the board without endSessions: the close returned the
// mention (composer.returned) and kept its receipt for the board's next opening, which the viewer
// then read at 871 bytes. A close is measured by what it returns, as a write is: one whose
// receipt easld couldn't send is refused, the board open with its queue and receipts as they were
// and nothing heard; one that fits goes, and the board opens again within the line.
func TestAnOrdinaryCloseMeasuresTheComposerPromptsItReturns(t *testing.T) {
	f := newFixture(t)
	board, root := f.board.ID(), f.board.Root()
	f.stamped(board)
	term := f.agentTerminal("", map[string]any{})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle"})
	target := idOf(f.result("object.create", note(200, map[string]any{"markdown": "a"})))
	mention := model.Mention{ID: "men_00000000000000000001", Target: map[string]any{"kind": "object", "object": target}, Label: "ref", StagedAt: time.Now()}
	f.board.QueueComposerPrompt("see this", term, []model.Mention{mention}, false, testViewer, time.Now())
	viewers := func() int {
		n, _ := f.line("board.get", map[string]any{"board": board, "since": -1.0, "viewer": testViewer})
		return n
	}
	limit := viewers()
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	requireTooLarge(t, f.call("board.close", map[string]any{"board": board}), "board.get")
	if _, open := f.router.reg.Board(board); !open || len(f.board.ComposerQueues()) != 1 || len(f.board.ComposerReceipts(testViewer)) != 0 || viewers() != limit {
		t.Fatalf("the refused close left the board open %v, the queues %v, the receipts %v, the viewer's board.get %d bytes, not %d",
			open, f.board.ComposerQueues(), f.board.ComposerReceipts(testViewer), viewers(), limit)
	}
	requireUnheard(t, events, heard, "the refused close")
	roomy := limit + 400
	f.limited(board, roomy)
	f.result("board.close", map[string]any{"board": board})
	if _, open := f.router.reg.Board(board); open {
		t.Fatal("the close left the board open")
	}
	requireSendable(t, events, heard, roomy)
	f.result("board.open", map[string]any{"root": root})
	if got, receipts := viewers(), f.opened(board).ComposerReceipts(testViewer); got <= limit || got > roomy || len(receipts) != 1 {
		t.Fatalf("the board opened again with receipts %v and a %d-byte board.get for the viewer, against %d before the close and the %d-byte line", receipts, got, limit, roomy)
	}
}

// The review of the answer path asked one question due to expire on a board at the line board.get
// can send: the ask was taken, and its expiry grew the board's read from 747 to 778 bytes. What an
// ask comes to once easld expires it, and once it archives it, with no write asked of it, is
// measured as it is asked: an ask the line has no room for, so, is refused; one it has room for
// is taken, and its expiry and archiving leave every read within the line.
func TestAnAsksExpiryAndArchivingAreMeasuredAsItIsAsked(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	twin := f.twin(nil)
	due := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	ask := func(on string) map[string]any {
		return f.call("object.create", map[string]any{"board": on, "type": "question", "props": questionProps(map[string]any{"expiresAt": due.Format(time.RFC3339)})})
	}
	if reply := ask(twin); reply["ok"] != true {
		t.Fatalf("the twin's ask: %v", reply["error"])
	}
	asked := f.boardLine(twin)
	f.limited(board, asked)
	requireTooLarge(t, ask(board), "board.get")
	if got := len(f.board.Objects()); got != 0 {
		t.Fatalf("the refused ask left %d objects", got)
	}
	limit := asked + 200
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	id := idOf(ask(board)["result"].(map[string]any))
	f.settle(board, due)
	if q := f.questionOn(board, id); q.Props["status"] != "expired" || q.Props["archived"] != true {
		t.Fatalf("the ask wasn't expired and archived: %v", q.Props)
	}
	f.settle(twin, due)
	if got, grown := f.boardLine(board), f.boardLine(twin); got > limit || grown <= asked {
		t.Fatalf("the expired and archived ask left board.get a %d-byte line against the %d-byte line; on the twin it grew from %d to %d", got, limit, asked, grown)
	}
	if n, _ := f.line("object.get", map[string]any{"id": id, "board": board}); n > limit {
		t.Fatalf("object.get of the settled ask is a %d-byte line, past the %d", n, limit)
	}
	requireSendable(t, events, heard, limit)
}

// The review of the answer path had 48 asks come due together on a board whose desktop read (the
// easl-viewer-board board.get) was 18,640 bytes, against a 19,961-byte line that fit the longest
// read before they expired: expiring them grew the desktop's read to 20,128 bytes. Asked against
// that line, only the asks it has room for, expired and archived too, are taken, and every read,
// the desktop's among them, stays within it as they expire and as they are archived.
func TestAsksExpiringTogetherKeepTheDesktopsReadWithinTheLine(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	twin := f.twin(nil)
	due := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	ask := func(on string, i int) map[string]any {
		return f.call("object.create", map[string]any{"board": on, "type": "question", "props": questionProps(map[string]any{
			"expiresAt": due.Format(time.RFC3339), "question": fmt.Sprintf("Ship build %02d?", i),
		})})
	}
	for i := range 48 {
		if reply := ask(twin, i); reply["ok"] != true {
			t.Fatalf("the twin's ask %d: %v", i, reply["error"])
		}
	}
	limit := f.boardLine(twin)
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	taken := 0
	for i := range 48 {
		if reply := ask(board, i); reply["ok"] == true {
			taken++
		} else {
			requireTooLarge(t, reply, "board.get")
		}
	}
	if taken == 0 {
		t.Fatal("no ask was taken")
	}
	before, desktop := f.boardLine(board), f.desktopLine(board)
	f.settle(board, due)
	expired := 0
	for _, o := range f.board.Objects() {
		if o.Props["status"] == "expired" && o.Props["archived"] == true {
			expired++
		}
	}
	after, desktopAfter := f.boardLine(board), f.desktopLine(board)
	t.Logf("%d of 48 asks taken against a %d-byte line: board.get %d bytes, the desktop's read %d, before they expired; %d and %d once all %d expired and were archived", taken, limit, before, desktop, after, desktopAfter, expired)
	if expired != taken || before > limit || desktop > limit || after > limit || desktopAfter > limit {
		t.Fatalf("%d of %d taken asks expired; against the %d-byte line board.get was %d bytes and the desktop's read %d before, %d and %d after", expired, taken, limit, before, desktop, after, desktopAfter)
	}
	requireSendable(t, events, heard, limit)
}

// The review of the answer path closed and opened again a board whose read, one working terminal
// on it, fit at 698 bytes: opening it marked the terminal restored, as a terminal saved working
// is, and the read grew to 708 bytes. The restored mark a terminal may take is measured with it:
// a report that leaves no room for it is refused; one that does is taken, and the board opens
// again within the line. A close is measured by the board as it opens again, too: on a board
// whose working terminal the line has no room to restore, it is refused.
func TestATerminalRestoredAsItsBoardOpensAgainStaysWithinTheLine(t *testing.T) {
	f := newFixture(t)
	board, root := f.board.ID(), f.board.Root()
	twin := f.twin(nil)
	working := map[string]any{"kind": "omp", "state": "working", "seq": 2.0}
	report := func(tile string, state map[string]any) map[string]any {
		params := map[string]any{"tile": tile}
		for k, v := range state {
			params[k] = v
		}
		return f.call("agent.report", params)
	}
	idle := map[string]any{"kind": "omp", "state": "idle", "seq": 1.0}
	other := f.agentTerminal(twin, map[string]any{"name": "w"})
	report(other, idle)
	report(other, working)
	fit := f.boardLine(twin)
	term := f.agentTerminal(board, map[string]any{"name": "w"})
	report(term, idle)
	f.limited(board, fit)
	requireTooLarge(t, report(term, working), "board.get")
	if state := stateOf(f.board.Objects()[term]); state != "idle" {
		t.Fatalf("the refused report left the terminal %s", state)
	}
	limit := fit + 64
	f.limited(board, limit)
	if reply := report(term, working); reply["ok"] != true {
		t.Fatalf("the report with room for its restored mark: %v", reply["error"])
	}
	f.result("board.close", map[string]any{"board": board})
	f.result("board.open", map[string]any{"root": root})
	restored := f.opened(board).Objects()[term].Props["lifecycle"].(map[string]any)
	if got := f.boardLine(board); restored["restored"] != true || got > limit {
		t.Fatalf("the board opened again at a %d-byte board.get against the %d-byte line, the terminal %v", got, limit, restored)
	}
	if n, _ := f.line("object.get", map[string]any{"id": term}); n > limit {
		t.Fatalf("object.get of the restored terminal is a %d-byte line, past the %d", n, limit)
	}

	// A board taken at no line, then held to the one it reads at: the close that would leave it
	// to open again past that is refused, and goes once the line has room. Its writes stamped a
	// quarter past a second, the whole seconds its board file keeps take back less than the
	// restored mark adds.
	f.stamped(board)
	second := f.agentTerminal(board, map[string]any{"name": "v"})
	report(second, idle)
	report(second, working)
	at := f.boardLine(board)
	f.limited(board, at)
	events := f.listening(board)
	heard := len(events.messages())
	requireTooLarge(t, f.call("board.close", map[string]any{"board": board}), "board.get")
	if _, open := f.router.reg.Board(board); !open {
		t.Fatal("the refused close closed the board")
	}
	requireUnheard(t, events, heard, "the refused close")
	f.unlimited(board)
	f.result("board.close", map[string]any{"board": board})
	f.result("board.open", map[string]any{"root": root})
	if got := f.boardLine(board); got <= at {
		t.Fatalf("the board opened again at %d bytes, which the %d-byte line would have held", got, at)
	}
}

// renamed gives terminal tile n names before name, each left as an alias that still reaches it.
func (f *fixture) renamed(tile string, n int, name string) {
	f.t.Helper()
	for i := range n {
		f.result("object.update", map[string]any{"id": tile, "props": map[string]any{"name": fmt.Sprintf("worker-formerly-known-as-%02d", i)}})
	}
	f.result("object.update", map[string]any{"id": tile, "props": map[string]any{"name": name}})
}

// The review of the answer path gave a terminal 50 old names, each an alias that agent.prompt's
// and agent.restart's replies list, at a 1,200-byte line: a queued agent.prompt was taken with a
// 1,418-byte reply, and an owned agent.restart ended and relaunched the session with a
// 1,317-byte one, though board.get read 741 and 732 bytes. Each reply is measured, to the
// caller's request id, before anything is queued, typed, ended or relaunched: one easld couldn't
// send is refused with nothing done and nothing heard; once it fits, it goes.
func TestAPromptOrRestartWhoseReplyIsPastTheLineDoesNothing(t *testing.T) {
	const limit = 1200
	t.Run("queued prompt", func(t *testing.T) {
		f := newFixture(t)
		board := f.board.ID()
		term := f.agentTerminal("", map[string]any{"name": "worker"})
		f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "protocol": 1.0})
		f.renamed(term, 50, "worker")
		if line := f.boardLine(board); line >= limit {
			t.Fatalf("board.get is a %d-byte line, past the %d-byte limit", line, limit)
		}
		f.limited(board, limit)
		events := f.listening(board)
		heard := len(events.messages())
		requireTooLarge(t, f.call("agent.prompt", map[string]any{"target": "worker", "text": "Nightly failed.", "from": "machine-watch"}), "reply")
		if queued := f.board.Messages(term); len(queued) != 0 {
			t.Fatalf("the refused prompt queued %v", queued)
		}
		requireUnheard(t, events, heard, "the refused prompt")
		f.limited(board, 4*limit)
		if sent := f.result("agent.prompt", map[string]any{"target": "worker", "text": "Nightly failed.", "from": "machine-watch"}); sent["delivery"] != "message" || len(f.board.Messages(term)) != 1 {
			t.Fatalf("the prompt that fits answered %v and queued %v", sent, f.board.Messages(term))
		}
	})
	t.Run("typed prompt", func(t *testing.T) {
		f := newFixture(t)
		board := f.board.ID()
		term := f.agentTerminal("", map[string]any{"name": "worker"})
		f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle"})
		f.renamed(term, 50, "worker")
		typed := map[string]any{"agent": map[string]any{"tile": term}, "submittedAt": "2026-12-12T09:30:00Z", "waitable": true, "delivery": "typed"}
		app := &scriptedClient{router: f.router, replies: []map[string]any{{"ok": true, "result": typed}}}
		attached := f.router.HandleConn(map[string]any{"id": "a", "method": "client.attach", "params": map[string]any{
			"version": float64(api.SchemaVersion), "schema": api.SchemaHash, "serves": []any{"agent.prompt"}, "boards": []any{board},
		}}, app).(map[string]any)
		if attached["ok"] != true {
			t.Fatalf("client.attach: %v", attached)
		}
		f.limited(board, limit)
		requireTooLarge(t, f.call("agent.prompt", map[string]any{"target": "worker", "text": "Nightly failed."}), "reply")
		if len(app.asked) != 0 {
			t.Fatalf("the refused prompt was typed: %v", app.asked)
		}
		f.limited(board, 4*limit)
		if sent := f.result("agent.prompt", map[string]any{"target": "worker", "text": "Nightly failed."}); sent["delivery"] != "typed" || len(app.asked) != 1 {
			t.Fatalf("the prompt that fits answered %v, typed %v", sent, app.asked)
		}
	})
	t.Run("owned restart", func(t *testing.T) {
		f, state := owning(t)
		board := f.board.ID()
		term := f.agentTerminal("", map[string]any{"name": "worker", "command": []any{"omp"}})
		f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "protocol": 1.0, "draft": false})
		f.renamed(term, 50, "worker")
		if line := f.boardLine(board); line >= limit {
			t.Fatalf("board.get is a %d-byte line, past the %d-byte limit", line, limit)
		}
		// The session as it runs, marked: a kill ends it, and its relaunch starts another.
		path := filepath.Join(state, session.Prefix+term)
		started, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		started = append(started, "mark=the old session\n"...)
		if err := os.WriteFile(path, started, 0o600); err != nil {
			t.Fatal(err)
		}
		f.limited(board, limit)
		events := f.listening(board)
		heard := len(events.messages())
		before := f.object(term)
		requireTooLarge(t, f.call("agent.restart", map[string]any{"target": "worker", "mode": "fresh", "force": true}), "reply")
		if now, _ := os.ReadFile(path); string(now) != string(started) {
			t.Fatalf("the refused restart touched the session: %q, was %q", now, started)
		}
		if !reflect.DeepEqual(f.object(term), before) || f.board.AwaitsRelaunchedAgent(term) || len(f.router.restarts) != 0 {
			t.Fatalf("the refused restart left %v, awaited %v, held %v", f.object(term), f.board.AwaitsRelaunchedAgent(term), f.router.restarts)
		}
		requireUnheard(t, events, heard, "the refused restart")
		f.limited(board, 4*limit)
		if got := f.result("agent.restart", map[string]any{"target": "worker", "mode": "fresh", "force": true}); !reflect.DeepEqual(got["command"], []any{"omp"}) {
			t.Fatalf("the restart that fits answered %v", got)
		}
		if now, _ := os.ReadFile(path); string(now) == string(started) {
			t.Fatal("the restart that fits left the old session running")
		}
	})
}
