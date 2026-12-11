package router

import (
	"fmt"
	"os"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
)

// The review of the answer path made two notes, one to expire, and 80 groups around both, at the
// 25,129-byte line that fit the longest board.get of the same board made with no line: all 82
// creates were taken, and expiring the note refit the groups, growing the desktop's read from
// 22,958 to 25,279 bytes. It asked a question due to expire and made eight groups around it,
// which left its expiry refused for good. What an expiry refits is measured as what it refits is
// made: what the line has no room for is refused, and what was taken expires, the ask archived
// too, with every read, the desktop's among them, and everything heard within the line.
func TestAnExpiryKeepsTheDesktopsReadWithinTheLine(t *testing.T) {
	due := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	for _, ending := range []string{"note", "ask"} {
		t.Run(ending, func(t *testing.T) {
			f := newFixture(t)
			board := f.board.ID()
			twin := f.twin(nil)
			fill := func(on string) (refused int) {
				var members []any
				create := func(params map[string]any) {
					params["board"] = on
					reply := f.call("object.create", params)
					if reply["ok"] != true {
						requireTooLarge(t, reply, "board.get")
						refused++
						return
					}
					members = append(members, idOf(reply["result"].(map[string]any)))
				}
				if ending == "note" {
					create(note(0, map[string]any{"markdown": "Keep"}))
					expires := note(800, map[string]any{"markdown": "Temporary"})
					expires["expires"] = due.Format(time.RFC3339)
					create(expires)
				} else {
					create(map[string]any{"type": "question", "props": questionProps(map[string]any{"expiresAt": due.Format(time.RFC3339)})})
				}
				if refused != 0 {
					t.Fatalf("what the groups are around was refused on %s", on)
				}
				around := members
				for i := range 40 {
					create(map[string]any{"type": "group", "props": map[string]any{"members": around, "title": fmt.Sprintf("collection %d", i)}})
				}
				return refused
			}
			if refused := fill(twin); refused != 0 {
				t.Fatalf("%d refused with no line", refused)
			}
			limit := f.boardLine(twin)
			f.limited(board, limit)
			refused := fill(board)
			if refused == 0 {
				t.Fatalf("every group was taken at the %d-byte line the board read with no line", limit)
			}
			before, desktop := f.boardLine(board), f.desktopLine(board)
			events := f.listening(board)
			heard := len(events.messages())
			at := due.Add(345678901)
			f.router.reg.Mu.Lock()
			f.board.Clock = func() time.Time { return at }
			gone := f.board.ExpireObjects(at)
			f.router.reg.Mu.Unlock()
			if ending == "note" && len(gone) != 1 {
				t.Fatalf("expired %v", gone)
			}
			f.settle(board, at)
			for _, o := range f.board.Objects() {
				if o.Type == "question" && (o.Props["status"] != "expired" || o.Props["archived"] != true) {
					t.Fatalf("the ask was left %v", o.Props)
				}
			}
			after, desktopAfter := f.boardLine(board), f.desktopLine(board)
			if after > limit || desktopAfter > limit {
				t.Fatalf("%d of 40 groups taken: board.get %d bytes, the desktop's read %d before the expiry; %d and %d after, against the %d-byte line", 40-refused, before, desktop, after, desktopAfter, limit)
			}
			requireSendable(t, events, heard, limit)
			t.Logf("%d of 40 groups taken at the %d-byte line: board.get %d, the desktop's read %d before the expiry; %d and %d after", 40-refused, limit, before, desktop, after, desktopAfter)
		})
	}
}

// The review of the answer path cancelled 24 asks on a board at the 9,643-byte line it read at,
// their archive delay past and none archived: board.close went, and opening the board again
// archived them in its file, so board.get read 10,027 bytes. A close is measured by the board as
// it opens again, its asks archived: one the line has no room for is refused, the board open and
// nothing heard. A board file closed with room to spare and opened at that line opens with those
// asks as they were, held, its file untouched, and every read within the line.
func TestACloseIsMeasuredByTheAsksArchivedAsTheBoardOpens(t *testing.T) {
	f := newFixture(t)
	board, root := f.board.ID(), f.board.Root()
	f.router.reg.Mu.Lock()
	// No timer archives them while the board is open: as a board held past the line holds them.
	f.board.Lock = nil
	past := time.Now().UTC().Add(-72 * time.Hour).Truncate(time.Second)
	f.board.Clock = func() time.Time { return past }
	f.router.reg.Mu.Unlock()
	var asks []string
	for range 24 {
		q := idOf(f.result("object.create", map[string]any{"type": "question", "props": questionProps(map[string]any{"archiveAfter": 60.0})}))
		f.result("object.update", map[string]any{"id": q, "props": map[string]any{"status": "cancelled"}})
		asks = append(asks, q)
	}
	limit := f.boardLine(board)
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	requireTooLarge(t, f.call("board.close", map[string]any{"board": board}), "board.get")
	if _, open := f.router.reg.Board(board); !open {
		t.Fatal("the refused close closed the board")
	}
	requireUnheard(t, events, heard, "the refused close")

	f.unlimited(board)
	f.result("board.close", map[string]any{"board": board})
	path := f.router.reg.Store.Path(board)
	closed, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	f.router.reg.MaxLine = limit
	f.result("board.open", map[string]any{"root": root})
	b := f.opened(board)
	for _, id := range asks {
		if archived := b.Objects()[id].Props["archived"]; archived == true {
			t.Fatalf("%s was archived as the board opened past the line", id)
		}
	}
	if got, desktop := f.boardLine(board), f.desktopLine(board); got > limit || desktop > limit {
		t.Fatalf("the board opened at a %d-byte board.get, the desktop's read %d, against the %d-byte line", got, desktop, limit)
	}
	if now, _ := os.ReadFile(path); string(now) != string(closed) {
		t.Fatal("opening the board wrote archives past the line to its file")
	}
}

// The review of the answer path attached a client that answered agent.prompt and agent.restart
// with the terminal's agent entry as it has it, an 800-character title set by the program in the
// terminal among it: at a 1,200-byte line both went to the client and answered 1,333- and
// 1,280-byte successes. easld answers a delegated prompt or restart with what it measured before
// it asked the client, nothing the client's answer adds: within the line once it fits, and,
// once its terminal's 50 old names leave no room for it, refused before the client is asked.
func TestADelegatedPromptOrRestartAnswersWhatItMeasured(t *testing.T) {
	const limit = 1200
	for _, method := range []string{"agent.prompt", "agent.restart"} {
		t.Run(method, func(t *testing.T) {
			f := newFixture(t)
			board := f.board.ID()
			term := f.agentTerminal("", map[string]any{"name": "worker", "command": []any{"omp"}})
			f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "draft": false})
			entry := f.router.agentEntry(f.board.Objects()[term], f.board)
			entry["title"] = strings.Repeat("x", 800)
			answer := map[string]any{"agent": entry, "delivery": "typed", "submittedAt": "2026-12-12T09:30:00Z", "waitable": true}
			params := map[string]any{"target": "worker", "text": "Nightly failed."}
			if method == "agent.restart" {
				answer = map[string]any{"agent": entry, "command": []any{"omp"}}
				params = map[string]any{"target": "worker", "mode": "fresh", "force": true}
			}
			app := &scriptedClient{router: f.router, replies: []map[string]any{{"ok": true, "result": answer}}}
			attachApp(f, app, map[string]any{"serves": []any{method}})
			f.limited(board, limit)
			n, reply := f.line(method, params)
			result, _ := reply["result"].(map[string]any)
			agent, _ := result["agent"].(map[string]any)
			if reply["ok"] != true || n > limit || len(app.asked) != 1 || agent["tile"] != term || agent["title"] != nil {
				t.Fatalf("answered a %d-byte line against %d, the client asked %d times: %v", n, limit, len(app.asked), reply)
			}
			f.unlimited(board)
			f.renamed(term, 50, "worker")
			f.limited(board, limit)
			requireTooLarge(t, f.call(method, params), "reply")
			if len(app.asked) != 1 {
				t.Fatalf("the refused %s went to the client: %v", method, app.asked)
			}
		})
	}
}

// The review of the answer path asked for an owned restart past the line, 50 old names on its
// terminal at a 1,200-byte line, while the session jobs were held: the restart queued its job and
// held the terminal, so a prompt meanwhile was refused as restarting, and only once the jobs ran
// was the restart refused. It is refused before it holds the terminal or queues anything.
func TestAnOwnedRestartPastTheLineTakesNothing(t *testing.T) {
	f, _ := owning(t)
	board := f.board.ID()
	term := f.agentTerminal("", map[string]any{"name": "worker", "command": []any{"omp"}})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "protocol": 1.0, "draft": false})
	f.renamed(term, 50, "worker")
	f.limited(board, 1200)
	r := f.router
	queued := r.queuedSessions()
	r.holdSessions()
	defer r.StartSessions()
	done := make(chan map[string]any, 1)
	go func() {
		done <- r.HandleConn(map[string]any{"id": "restart", "method": "agent.restart", "params": map[string]any{"target": term, "mode": "fresh", "force": true}}, &conn{}).(map[string]any)
	}()
	select {
	case reply := <-done:
		requireTooLarge(t, reply, "reply")
	case <-time.After(5 * time.Second):
		r.reg.Mu.Lock()
		_, held := r.restarts[term]
		r.reg.Mu.Unlock()
		t.Fatalf("the restart past the line waited on its session job: %d queued, the terminal held %v", r.queuedSessions()-queued, held)
	}
	r.reg.Mu.Lock()
	_, held := r.restarts[term]
	r.reg.Mu.Unlock()
	if r.queuedSessions() != queued || held {
		t.Fatalf("the refused restart queued %d jobs and held the terminal %v", r.queuedSessions()-queued, held)
	}
	if code, message := errorOf(f.call("agent.prompt", map[string]any{"target": term, "text": "Next task."})); code == api.CodeConflict {
		t.Fatalf("a prompt after the refused restart: %s", message)
	}
}

// The review of the answer path queued a message under its sender's id, gave its terminal 50 old
// names and sent the same id again at a 1,200-byte line: the repeat answered with a 2,061-byte
// success. A repeat answers with the message queued, measured as any reply: refused when easld
// couldn't send it, with nothing queued again, and answered once it fits.
func TestARepeatedPromptIsMeasuredAsItsFirstWas(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	term := f.agentTerminal("", map[string]any{"name": "worker"})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "protocol": 1.0})
	prompt := map[string]any{"target": term, "text": "Nightly failed.", "message": "msg_nightly001"}
	first := f.result("agent.prompt", prompt)
	f.renamed(term, 50, "worker")
	f.limited(board, 1200)
	requireTooLarge(t, f.call("agent.prompt", prompt), "reply")
	if queued := f.board.Messages(term); len(queued) != 1 {
		t.Fatalf("queued %v", queued)
	}
	f.limited(board, 4800)
	if again := f.result("agent.prompt", prompt); again["duplicate"] != true || again["message"] != first["message"] || len(f.board.Messages(term)) != 1 {
		t.Fatalf("the repeat that fits answered %v, queued %v", again, f.board.Messages(term))
	}
}

// The review of the answer path sent a prompt with a submission past the line, 50 old names on
// its terminal at a 1,200-byte line: it was refused, and its receipt kept the refusal, so the
// same submission was refused again with room to spare. A refusal easld makes because it couldn't
// send the reply leaves no receipt: the same submission goes once it fits, and its receipt then
// answers a repeat.
func TestASubmissionRefusedPastTheLineLeavesNoReceipt(t *testing.T) {
	for _, composer := range []bool{false, true} {
		t.Run(fmt.Sprint("composer=", composer), func(t *testing.T) {
			f := newFixture(t)
			board := f.board.ID()
			term := f.agentTerminal("", map[string]any{"name": "worker"})
			f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "protocol": 1.0})
			f.renamed(term, 50, "worker")
			params := receiptParams(f, term, "sub_0000912")
			params["composer"] = composer
			var app *receiptClient
			if composer {
				app = attachReceiptClient(t, f)
			}
			f.limited(board, 1200)
			requireTooLarge(t, receiptRequest(f, params), "reply")
			if _, kept := f.router.promptReceipts["sub_0000912"]; kept {
				t.Fatal("the refused submission left a receipt")
			}
			f.limited(board, 4800)
			completed := make(chan map[string]any, 1)
			go func() { completed <- receiptRequest(f, params) }()
			if composer {
				forwarded := receiptAwait(t, app.calls)
				f.router.clients.Answer(app, map[string]any{"id": forwarded["id"], "ok": true, "result": map[string]any{"waitable": true}})
			}
			sent := receiptResult(t, receiptAwait(t, completed))
			want := map[bool]string{false: "message", true: "typed"}[composer]
			if sent["delivery"] != want {
				t.Fatalf("the submission that fits answered %v", sent)
			}
			if again := receiptResult(t, receiptRequest(f, params)); !reflect.DeepEqual(again, sent) {
				t.Fatalf("its repeat answered %v, not %v", again, sent)
			}
		})
	}
}
