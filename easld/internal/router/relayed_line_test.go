package router

import (
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

// asked is the reply to agent.prompt with params, asked under request id rid.
func (f *fixture) asked(rid string, params map[string]any) map[string]any {
	f.t.Helper()
	return f.router.HandleConn(map[string]any{"id": rid, "method": "agent.prompt", "params": params}, &conn{}).(map[string]any)
}

// The review of the answer path answered a prompt's submission in a 1,251-byte line at a 1,290-byte
// line, then asked for it again, and reconciled it, under a 124-byte request id, the line
// unchanged: its receipt answered both with 1,374-byte successes. A receipt's answer is measured
// to the id that asks for it again, as a repeated message's is: one easld couldn't send is
// refused, the receipt kept, nothing queued again, and the same submission asked under a shorter
// id answers as it first did.
func TestASubmissionsReceiptIsMeasuredToTheIDAskingAgain(t *testing.T) {
	for _, reconcile := range []bool{false, true} {
		t.Run(fmt.Sprint("reconcile=", reconcile), func(t *testing.T) {
			f := newFixture(t)
			board := f.board.ID()
			term := f.agentTerminal("", map[string]any{"name": "worker"})
			f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "protocol": 1.0})
			f.renamed(term, 27, "worker")
			params := receiptParams(f, term, "sub_askagain01")
			params["composer"] = false
			first := f.asked("i", params)
			if first["ok"] != true {
				t.Fatalf("first: %v", first["error"])
			}
			line := lineLen(first)
			f.limited(board, line)
			query := params
			if reconcile {
				query = receiptReconcile(params)
			}
			requireTooLarge(t, f.asked(strings.Repeat("r", 124), query), "reply")
			if _, kept := f.router.promptReceipts["sub_askagain01"]; !kept || len(f.board.Messages(term)) != 1 {
				t.Fatalf("the refused repeat kept the receipt %v and queued %v", kept, f.board.Messages(term))
			}
			again := f.asked("j", query)
			if again["ok"] != true || lineLen(again) != line || !reflect.DeepEqual(again["result"], first["result"]) {
				t.Fatalf("asked again under a short id: %v, not %v", again, first)
			}
		})
	}
}

// The review of the answer path paused an owned restart's relaunch after its record and reply
// were measured at a 1,200-byte line, and renamed the terminal 38 times meanwhile, each rename
// taken: the restart answered with a 1,351-byte success, its agent entry read again once the
// relaunch was up. An owned restart answers with the result measured with its record, as that
// record left the tile, within the line.
func TestAnOwnedRestartAnswersTheResultMeasuredWithItsRecord(t *testing.T) {
	const limit = 1200
	f, state := owning(t)
	term := f.agentTerminal("", map[string]any{"name": "worker", "command": []any{"omp"}})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "protocol": 1.0, "draft": false})
	wrapper := filepath.Join(t.TempDir(), "zmx")
	script := "#!/bin/sh\nif [ \"$1\" = attach ]; then touch \"$ZMX_DIR/.paused\"; for i in $(seq 1 500); do test -f \"$ZMX_DIR/.go\" && break; sleep 0.01; done; fi\nexec '" + f.router.Sessions.Zmx + "' \"$@\"\n"
	if err := os.WriteFile(wrapper, []byte(script), 0o700); err != nil {
		t.Fatal(err)
	}
	f.router.Sessions.Zmx = wrapper
	release := func() { _ = os.WriteFile(filepath.Join(state, ".go"), nil, 0o600) }
	defer release()
	f.limited(f.board.ID(), limit)
	done := make(chan map[string]any, 1)
	go func() {
		done <- f.router.HandleConn(map[string]any{"id": "restart", "method": "agent.restart", "params": map[string]any{"target": term, "mode": "fresh", "force": true}}, &conn{}).(map[string]any)
	}()
	for deadline := time.Now().Add(5 * time.Second); ; time.Sleep(3 * time.Millisecond) {
		if _, err := os.Stat(filepath.Join(state, ".paused")); err == nil {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("the relaunch never reached its spawn")
		}
	}
	for i := range 38 {
		f.result("object.update", map[string]any{"id": term, "props": map[string]any{"name": fmt.Sprintf("renamed-while-it-starts-%02d", i)}})
	}
	release()
	var reply map[string]any
	select {
	case reply = <-done:
	case <-time.After(10 * time.Second):
		t.Fatal("the restart never answered")
	}
	result, _ := reply["result"].(map[string]any)
	agent, _ := result["agent"].(map[string]any)
	if n := lineLen(reply); reply["ok"] != true || n > limit || agent["name"] != "worker" {
		t.Fatalf("answered a %d-byte line against %d: %v", n, limit, reply)
	}
}

func TestAnOwnedRestartRecordsARefusedPostKillWrite(t *testing.T) {
	f, state := owning(t)
	term := f.agentTerminal("", map[string]any{"name": "worker", "command": []any{"omp"}})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "protocol": 1.0, "draft": false})
	wrapper := filepath.Join(t.TempDir(), "zmx")
	script := "#!/bin/sh\nif [ \"$1\" = kill ]; then\n '" + f.router.Sessions.Zmx + "' \"$@\" || exit\n touch \"$ZMX_DIR/.killed\"\n while [ ! -e \"$ZMX_DIR/.relaunch\" ]; do sleep 0.01; done\n exit 0\nfi\nexec '" + f.router.Sessions.Zmx + "' \"$@\"\n"
	if err := os.WriteFile(wrapper, []byte(script), 0o700); err != nil {
		t.Fatal(err)
	}
	f.router.Sessions.Zmx = wrapper
	release := filepath.Join(state, ".relaunch")
	defer os.WriteFile(release, nil, 0o600)
	f.limited(f.board.ID(), 1500)
	done := make(chan map[string]any, 1)
	go func() {
		done <- f.router.HandleConn(map[string]any{
			"id": replyID, "method": "agent.restart", "params": map[string]any{"target": term, "mode": "fresh", "force": true},
		}, &conn{}).(map[string]any)
	}()
	waitCloseFile(t, filepath.Join(state, ".killed"))
	f.result("object.update", map[string]any{"id": term, "props": map[string]any{"name": strings.Repeat("w", 700)}})
	if err := os.WriteFile(release, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	select {
	case reply := <-done:
		requireTooLarge(t, reply, "reply")
	case <-time.After(5 * time.Second):
		t.Fatal("the restart never answered")
	}
	if got := sessions(t, state); len(got) != 0 {
		t.Fatalf("the refused relaunch started a session: %v", got)
	}
	f.unlimited(f.board.ID())
	if said := terminalHistory(f); len(said) != 1 || !strings.Contains(said[0], "couldn't record its relaunch") || !strings.Contains(said[0], "reply") {
		t.Fatalf("history did not explain the refused post-kill write: %q", said)
	}
}

func TestADelegatedPromptRemainsPendingWhenItsNotificationWriteIsRefused(t *testing.T) {
	f := newFixture(t)
	legacy, err := f.board.Create(model.Terminal, map[string]any{"name": "worker", "extra": strings.Repeat("x", 1800)}, nil, "", "")
	if err != nil {
		t.Fatal(err)
	}
	term := legacy.ID
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "working"})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "message": "previous answer", "final": "previous answer"})
	f.result("object.update", map[string]any{"id": term, "props": map[string]any{"lifecycle": map[string]any{"state": "done", "via": "notifications"}}})
	app := &scriptedClient{router: f.router, replies: []map[string]any{{"ok": true, "result": map[string]any{"sent": true}}}}
	attachApp(f, app, map[string]any{"serves": []any{"agent.prompt"}})
	f.limited(f.board.ID(), 1500)
	if got := f.result("agent.prompt", map[string]any{"target": term, "text": "next turn"}); got["delivery"] != "typed" {
		t.Fatalf("submission result %v", got)
	}
	f.unlimited(f.board.ID())
	if lifecycle := asMap(propsOf(f.object(term))["lifecycle"]); lifecycle["state"] != "done" {
		t.Fatalf("the test did not refuse the lifecycle write: %v", lifecycle)
	}
	if code, message := errorOf(f.call("agent.read", map[string]any{"target": term, "final": true})); code != "unavailable" || !strings.Contains(message, "prompted") {
		t.Errorf("reading after the typed prompt answered %s %q, not outstanding work", code, message)
	}
	waiting := &conn{}
	defer waiting.close()
	f.on(waiting, "agent.wait", map[string]any{"target": term, "until": []any{"done"}})
	if replies := waiting.messages(); len(replies) != 0 {
		t.Fatalf("wait completed with the previous turn: %v", replies)
	}
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "working"})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "message": "new answer"})
	replies := waiting.messages()
	if len(replies) != 1 || replies[0]["ok"] != true {
		t.Fatalf("new turn did not complete the wait once: %v", replies)
	}
	agent := asMap(asMap(replies[0]["result"])["agent"])
	if lifecycle := asMap(agent["lifecycle"]); lifecycle["state"] != "done" || lifecycle["message"] != "new answer" {
		t.Fatalf("wait returned the wrong turn: %v", lifecycle)
	}
}

func TestADelegatedPromptRemainsPendingAtTheNotifyingObjectsRevisionCeiling(t *testing.T) {
	f := newFixture(t)
	term := f.agentTerminal("", map[string]any{"name": "worker"})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "unknown"})
	f.result("object.update", map[string]any{"id": term, "props": map[string]any{"lifecycle": map[string]any{"state": "done", "via": "notifications"}}})
	snap := f.board.Snapshot()
	for i := range snap.Objects {
		if snap.Objects[i].ID == term {
			snap.Objects[i].Rev = model.MaxRevision
		}
	}
	f.result("board.close", map[string]any{})
	if err := f.router.reg.Store.Write(snap); err != nil {
		t.Fatal(err)
	}
	f.result("board.open", map[string]any{"root": snap.Root})
	app := &scriptedClient{router: f.router, replies: []map[string]any{{"ok": true, "result": map[string]any{"sent": true}}}}
	attachApp(f, app, map[string]any{"serves": []any{"agent.prompt"}})
	events := f.listening(snap.ID)
	heard := len(events.messages())
	if got := f.result("agent.prompt", map[string]any{"target": term, "text": "next turn"}); got["delivery"] != "typed" {
		t.Fatalf("submission result %v", got)
	}
	if code, message := errorOf(f.call("agent.read", map[string]any{"target": term, "final": true})); code != "unavailable" || !strings.Contains(message, "prompted") {
		t.Errorf("reading after the typed prompt answered %s %q, not outstanding work", code, message)
	}
	requireUnheard(t, events, heard, "the refused lifecycle change")
}

// The review of the answer path had a client refuse a prompt unavailable with a 1,172-byte line:
// relayed to the caller under its own request id, at a 1,200-byte line, it was 1,291 bytes. A
// client's refusal is relayed with its code and as much of its message as the line easld can
// send has room for under the caller's id, cut at a character with "…", and a short one as it is;
// a submission's receipt answers it again so, to the id asking again.
func TestADelegatesRefusalIsCutToTheLineUnderTheCallersID(t *testing.T) {
	const limit = 1200
	message := strings.Repeat("surface diagnostic é. ", 55)
	refusal := func(message string) map[string]any {
		return map[string]any{"ok": false, "error": map[string]any{"code": "unavailable", "message": message}}
	}
	requireCut := func(t *testing.T, reply map[string]any, n int) {
		t.Helper()
		code, got := errorOf(reply)
		if n > limit || n < limit-1 || code != "unavailable" || !strings.HasSuffix(got, "…") || !strings.HasPrefix(message, strings.TrimSuffix(got, "…")) {
			t.Fatalf("relayed a %d-byte line against %d: %s %q", n, limit, code, got)
		}
	}
	t.Run("relayed", func(t *testing.T) {
		f := newFixture(t)
		term := f.agentTerminal("", map[string]any{"name": "worker", "command": []any{"omp"}})
		f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "draft": false})
		app := &scriptedClient{router: f.router, replies: []map[string]any{refusal(message), refusal("Surface unavailable; no input.")}}
		attachApp(f, app, map[string]any{"serves": []any{"agent.prompt"}})
		f.limited(f.board.ID(), limit)
		n, reply := f.line("agent.prompt", map[string]any{"target": term, "text": "hello"})
		requireCut(t, reply, n)
		_, reply = f.line("agent.prompt", map[string]any{"target": term, "text": "hello"})
		if code, got := errorOf(reply); code != "unavailable" || got != "Surface unavailable; no input." {
			t.Fatalf("a short refusal relayed as %s %q", code, got)
		}
	})
	t.Run("answered again", func(t *testing.T) {
		f := newFixture(t)
		term := f.agentTerminal("", map[string]any{"name": "worker"})
		f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "draft": false})
		app := &scriptedClient{router: f.router, replies: []map[string]any{refusal(message)}}
		attachApp(f, app, map[string]any{"serves": []any{"agent.prompt"}})
		f.limited(f.board.ID(), limit)
		params := receiptParams(f, term, "sub_refused01")
		first := f.asked("i", params)
		requireCut(t, first, lineLen(first))
		for _, rid := range []string{"i", replyID} {
			again := f.asked(rid, params)
			if code, got := errorOf(again); code != "unavailable" || lineLen(again) > limit || !strings.HasPrefix(message, strings.TrimSuffix(got, "…")) {
				t.Fatalf("its receipt answered under %d bytes of id a %d-byte line: %s %q", len(rid), lineLen(again), code, got)
			}
			settled := f.asked(rid, receiptReconcile(params))
			result, _ := settled["result"].(map[string]any)
			failure, _ := result["error"].(map[string]any)
			if settled["ok"] != true || lineLen(settled) > limit || result["delivery"] != "not-delivered" || failure["code"] != "unavailable" {
				t.Fatalf("its reconcile answered under %d bytes of id a %d-byte line: %v", len(rid), lineLen(settled), settled)
			}
		}
		if len(app.asked) != 1 {
			t.Fatalf("the client was asked %d times", len(app.asked))
		}
	})
}

// The review of the answer path had a client type a prompt with the terminal focused, as it said
// (`focused: true`), at 11:27:14: easld answered unfocused, at 11:27:16, when it heard. A typed
// prompt's, and a client's restart's, agent entry keeps the keyboard focus the client saw, and a
// prompt's submittedAt the time the client gave, in UTC to the second; easld's own, unfocused and
// when it heard, only when the client says none it can read so. Both are measured as long as
// they may be before the client is asked: the reply goes within the line.
func TestADelegatesFocusAndSubmissionTimeAreKept(t *testing.T) {
	const limit = 1200
	for _, method := range []string{"agent.prompt", "agent.restart"} {
		t.Run(method, func(t *testing.T) {
			f := newFixture(t)
			term := f.agentTerminal("", map[string]any{"name": "worker", "command": []any{"omp"}})
			f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "draft": false})
			answer := func(focused any, submitted string) map[string]any {
				entry := f.router.agentEntry(f.board.Objects()[term], f.board)
				entry["focused"] = focused
				entry["title"] = strings.Repeat("x", 800)
				if method == "agent.restart" {
					return map[string]any{"ok": true, "result": map[string]any{"agent": entry, "command": []any{"omp"}}}
				}
				return map[string]any{"ok": true, "result": map[string]any{"agent": entry, "delivery": "typed", "waitable": true, "submittedAt": submitted}}
			}
			cases := []struct {
				focused   any
				submitted string
				want      bool
				at        string
			}{
				{true, "2026-12-12T12:27:14.250+01:00", true, "2026-12-12T11:27:14Z"},
				{false, "2026-12-12T11:27:14Z", false, "2026-12-12T11:27:14Z"},
				{"yes", "tomorrow", false, ""},
				{nil, "9999-12-31T23:59:59-01:00", false, ""},
			}
			app := &scriptedClient{router: f.router}
			for _, c := range cases {
				app.replies = append(app.replies, answer(c.focused, c.submitted))
			}
			attachApp(f, app, map[string]any{"serves": []any{method}})
			f.limited(f.board.ID(), limit)
			params := map[string]any{"target": term, "text": "Morning."}
			if method == "agent.restart" {
				params = map[string]any{"target": term, "mode": "fresh", "force": true}
			}
			for _, c := range cases {
				before := time.Now().UTC().Truncate(time.Second)
				n, reply := f.line(method, params)
				result, _ := reply["result"].(map[string]any)
				agent, _ := result["agent"].(map[string]any)
				if reply["ok"] != true || n > limit || agent["focused"] != c.want || agent["title"] != nil {
					t.Fatalf("answered %v focused %v: a %d-byte line against %d: %v", c.focused, c.submitted, n, limit, reply)
				}
				if method == "agent.restart" {
					continue
				}
				at, _ := result["submittedAt"].(string)
				if c.at != "" && at != c.at {
					t.Fatalf("submitted %s answered at %s, not %s", c.submitted, at, c.at)
				}
				if heard, err := time.Parse(time.RFC3339, at); c.at == "" && (err != nil || heard.Before(before) || heard.After(time.Now())) {
					t.Fatalf("submitted %s answered at %s, not when easld heard it", c.submitted, at)
				}
			}
		})
	}
}

// The review of the answer path, at a 3,200-byte line, sent a viewer's ten prompts that each
// mentioned a note due to expire and one kept: all ten were taken and typed, and the note's
// expiry, which takes one mention of each back and leaves the other queued, couldn't be sent and
// was held. The prompts the line has no room for, as their mentions may go back, are refused, and
// the note expires within the line.
func TestAViewersPromptsMentioningWhatExpiresLeaveItRoomToExpire(t *testing.T) {
	const limit = 3200
	f := newFixture(t)
	id := f.board.ID()
	f.limited(id, limit)
	due := time.Now().Add(25 * time.Second)
	term := f.agentTerminal("", map[string]any{"name": "worker"})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "draft": false})
	kept := idOf(f.result("object.create", note(330, map[string]any{"markdown": "keep"})))
	temporary := note(880, map[string]any{"markdown": "expire"})
	temporary["expires"] = due.UTC().Format(time.RFC3339)
	ending := idOf(f.result("object.create", temporary))
	app := &scriptedClient{router: f.router}
	for range 30 {
		app.replies = append(app.replies, map[string]any{"ok": true, "result": map[string]any{"waitable": true}})
	}
	attachApp(f, app, map[string]any{"serves": []any{"agent.prompt"}})
	taken := 0
	for i := range 30 {
		var staged []any
		for j, o := range []string{ending, kept} {
			staged = append(staged, map[string]any{"id": fmt.Sprintf("men_source_%08d_%d", i, j), "label": "ref", "edited": false, "stagedAt": 1.0, "target": map[string]any{"kind": "object", "object": o}})
		}
		reply := f.call("agent.prompt", map[string]any{"target": term, "composer": true, "text": fmt.Sprintf("look %d", i), "viewer": "vw_viewer001", "staged": staged})
		if reply["ok"] != true {
			requireTooLarge(t, reply, "board.get")
			break
		}
		taken++
	}
	if taken == 30 {
		t.Fatal("all 30 prompts were taken")
	}
	f.router.reg.Mu.Lock()
	gone := f.board.ExpireObjects(due.Add(time.Second))
	f.router.reg.Mu.Unlock()
	if len(gone) != 1 || gone[0] != ending {
		t.Fatalf("%d prompts taken: the note's expiry deleted %v", taken, gone)
	}
	if line := f.boardLine(id); line > limit {
		t.Fatalf("%d prompts taken: board.get is a %d-byte line once the note expired, past the %d", taken, line, limit)
	}
}

// The review of the answer path reopened a board whose terminal was saved working, at the line
// the board read at as its file held it, 2,433 of 2,448 bytes: the terminal opened without the
// `restored` mark it had no room for, and once room was freed an ordinary prompt, with no report
// from its agent since, was typed into it. A board opens with its restored marks or not at all: at
// a line that has no room for them it isn't opened, its file left as it is; once its file leaves
// room, it opens with them, and a prompt that isn't forced is refused until its agent reports.
func TestAWorkingTerminalOpensRestoredOrNotAtAll(t *testing.T) {
	f := newFixture(t)
	id, root := f.board.ID(), f.board.Root()
	term := f.agentTerminal("", map[string]any{"name": "worker"})
	filler := idOf(f.result("object.create", note(0, map[string]any{"markdown": strings.Repeat("room ", 40)})))
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "working"})
	f.closeBoard(id)
	path := f.router.reg.Store.Path(id)
	saved, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	// The line it opens at, its terminal marked restored; then its file as it was saved.
	f.result("board.open", map[string]any{"root": root})
	line := f.boardLine(id)
	f.closeBoard(id)
	if err := os.WriteFile(path, saved, 0o644); err != nil {
		t.Fatal(err)
	}
	f.router.reg.Mu.Lock()
	f.router.reg.MaxLine = line - 1
	f.router.reg.Mu.Unlock()
	requireTooLarge(t, f.call("board.open", map[string]any{"root": root}), "board.get")
	if now, _ := os.ReadFile(path); string(now) != string(saved) {
		t.Fatal("the refused opening wrote the board's file")
	}
	if _, open := f.router.reg.Board(id); open {
		t.Fatal("the refused opening left the board open")
	}
	// Room freed in its file, the note gone, at the same line.
	snap, err := store.DecodeSnapshot(saved)
	if err != nil {
		t.Fatal(err)
	}
	kept := snap.Objects[:0]
	for _, o := range snap.Objects {
		if o.ID != filler {
			kept = append(kept, o)
		}
	}
	snap.Objects = kept
	if err := f.router.reg.Store.Write(snap); err != nil {
		t.Fatal(err)
	}
	f.result("board.open", map[string]any{"root": root})
	app := &scriptedClient{router: f.router, replies: []map[string]any{{"ok": true, "result": map[string]any{"waitable": true}}}}
	attachApp(f, app, map[string]any{"serves": []any{"agent.prompt"}})
	code, message := errorOf(f.call("agent.prompt", map[string]any{"target": term, "text": "carry on"}))
	if code != "conflict" || !strings.Contains(message, "was working when easl last closed") || len(app.asked) != 0 {
		t.Fatalf("an unforced prompt to the restored terminal: %s %q, the client asked %d times", code, message, len(app.asked))
	}
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle"})
	if reply := f.call("agent.prompt", map[string]any{"target": term, "text": "carry on"}); reply["ok"] != true || len(app.asked) != 1 {
		t.Fatalf("once its agent reported, the prompt answered %v, the client asked %d times", reply, len(app.asked))
	}
}

// The review of the answer path had a drawing Mac refuse surface.stream and surface.ack, and a
// client refuse cmux's browser.navigate, each with a message over a thousand bytes, under a
// 128-byte JSON request id at a 1,200-byte line: the refusals went out at 1,271 and 1,268 bytes, as
// neither path cut what it relayed; and a client's error whose code alone left no room went out at
// 1,236 bytes with none of its message. Every refusal easld relays, a batch's op that fits a page
// and a receipt's answer again too, is cut to the line under the caller's id, its code kept, and
// one whose code leaves no room goes as internal, within it.
func TestEveryRelayedRefusalIsCutToTheLine(t *testing.T) {
	const limit = 1200
	message := strings.Repeat("surface diagnostic é. ", 55)
	refusal := map[string]any{"code": "unavailable", "message": message}
	requireCut := func(t *testing.T, reply map[string]any, label string) {
		t.Helper()
		n := lineLen(reply)
		code, got := errorOf(reply)
		if n > limit || code != "unavailable" || !strings.HasSuffix(got, "…") || !strings.HasPrefix(label+message, strings.TrimSuffix(got, "…")) {
			t.Fatalf("relayed a %d-byte line against %d: %s %q", n, limit, code, got)
		}
	}
	surfaceAs := func(f *fixture, v *surfaceViewer, method string, params map[string]any) <-chan map[string]any {
		done := make(chan map[string]any, 1)
		go func() {
			done <- f.router.HandleConn(map[string]any{"id": replyID, "method": method, "params": params}, v).(map[string]any)
		}()
		return done
	}
	for _, method := range []string{"surface.stream", "surface.ack"} {
		t.Run(method, func(t *testing.T) {
			f := newFixture(t)
			drawer := attachDrawer(t, f, "mch_home")
			page := surfaceTile(f, "mch_home")
			viewer := newSurfaceViewer(t, f)
			f.as(viewer, "events.subscribe", map[string]any{"board": f.board.ID(), "events": []any{"surface.frame"}})
			params := map[string]any{"id": page}
			if method == "surface.ack" {
				liveSurface(t, f, viewer, drawer, page, "str_1")
				params = map[string]any{"stream": "str_1", "frame": 0.0}
			}
			f.limited(f.board.ID(), limit)
			answered := surfaceAs(f, viewer, method, params)
			request := diagramMessage(t, drawer.incoming)
			f.router.clients.Answer(drawer, map[string]any{"id": request["id"], "ok": false, "error": refusal})
			requireCut(t, surfaceReply(t, answered), "")
		})
	}
	t.Run("cmux browser.navigate", func(t *testing.T) {
		f := newFixture(t)
		app := &scriptedClient{router: f.router, replies: []map[string]any{{"ok": false, "error": refusal}}}
		attachDrawing(f, app, "mch_home", "home", true, "browser.call")
		term := f.agentTerminal("", map[string]any{})
		page := surfaceTile(f, "mch_home")
		f.limited(f.board.ID(), limit)
		reply := f.router.cmuxHandler(term)(map[string]any{"id": replyID, "method": "browser.navigate", "params": map[string]any{"surface_id": page, "url": "https://example.com/drawn"}}, nil)
		requireCut(t, reply.(map[string]any), "")
	})
	t.Run("object.batch fitting a page", func(t *testing.T) {
		f := newFixture(t)
		app := &scriptedClient{router: f.router, replies: []map[string]any{{"ok": false, "error": refusal}}}
		attachApp(f, app, map[string]any{"focused": f.board.ID()})
		f.limited(f.board.ID(), limit)
		reply := f.router.HandleConn(map[string]any{"id": replyID, "method": "object.batch", "params": map[string]any{"ops": []any{
			map[string]any{"method": "object.create", "params": map[string]any{
				"type": "html", "size": "fit", "props": htmlProps("<p>batch</p>"), "frame": map[string]any{"x": 0.0, "y": 800.0, "w": 640.0},
			}},
		}}}, &conn{}).(map[string]any)
		requireCut(t, reply, "op 0 (object.create): ")
	})
	t.Run("a code with no room", func(t *testing.T) {
		f := newFixture(t)
		term := f.agentTerminal("", map[string]any{"name": "worker"})
		f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "draft": false})
		app := &scriptedClient{router: f.router, replies: []map[string]any{{"ok": false, "error": map[string]any{"code": strings.Repeat("ç", 550), "message": "refused"}}}}
		attachApp(f, app, map[string]any{"serves": []any{"agent.prompt"}})
		f.limited(f.board.ID(), limit)
		params := receiptParams(f, term, "sub_longcode01")
		// Relayed, answered again from its receipt, and reconciled.
		for i, query := range []map[string]any{params, params, receiptReconcile(params)} {
			reply := f.asked(replyID, query)
			code, got := errorOf(reply)
			if i == 2 {
				result, _ := reply["result"].(map[string]any)
				failure, _ := result["error"].(map[string]any)
				code, _ = failure["code"].(string)
				got, _ = failure["message"].(string)
			}
			if n := lineLen(reply); n > limit || code != "internal" || !utf8.ValidString(got) || got == "" {
				t.Fatalf("answer %d: a %d-byte line against %d: %s %q", i, n, limit, code, got)
			}
		}
		if len(app.asked) != 1 {
			t.Fatalf("the client was asked %d times", len(app.asked))
		}
	})
}

// The review of the answer path had a client say a typed prompt went in at
// 2024-01-01T00:00:00+24:00, an offset with no hour RFC 3339 allows: easld answered it as
// 2023-12-31T00:00:00Z, and took +00:60 too. A client's submittedAt is read only in RFC 3339's
// syntax, as a submission's createdAt is: one with a malformed offset is when easld heard it, a
// valid one its time in UTC to the second.
func TestASubmittedAtWithAMalformedOffsetIsWhenEasldHeardIt(t *testing.T) {
	for _, c := range []struct{ submitted, at string }{
		{"2024-01-01T00:00:00+24:00", ""},
		{"2024-01-01T00:00:00+00:60", ""},
		{"2024-01-01T00:00:00-99:00", ""},
		{"2024-01-01T00:00:00+0100", ""},
		{"2024-01-01T00:00:00+23:59", "2023-12-31T00:01:00Z"},
		{"2024-01-01T00:00:00.5-00:59", "2024-01-01T00:59:00Z"},
		{"2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z"},
	} {
		before := time.Now().UTC().Truncate(time.Second)
		got := submittedAt(map[string]any{"submittedAt": c.submitted})
		if c.at != "" {
			if got != c.at {
				t.Errorf("submitted %s answered at %s, not %s", c.submitted, got, c.at)
			}
			continue
		}
		if heard, err := time.Parse(time.RFC3339, got); err != nil || heard.Before(before) || heard.After(time.Now()) {
			t.Errorf("submitted %s answered at %s, not when easld heard it", c.submitted, got)
		}
	}
}

// The review of the answer path had a client say a typed prompt went in at 2026-12-01t12:40:00z,
// RFC 3339's date-time with the lower-case t and z its §5.6 allows: easld answered it as when it
// heard it. A submittedAt, as a submission's createdAt, is read with its T and Z in either case,
// and answered in UTC to the second, upper-case; a malformed offset is still when easld heard it.
func TestALowerCaseRFC3339SubmittedAtIsItsTimeInUTC(t *testing.T) {
	for _, c := range []struct{ submitted, at string }{
		{"2026-12-01t12:40:00z", "2026-12-01T12:40:00Z"},
		{"2026-12-01t12:40:00.75Z", "2026-12-01T12:40:00Z"},
		{"2026-12-01T12:40:00.5z", "2026-12-01T12:40:00Z"},
		{"2026-12-01t14:40:00+02:00", "2026-12-01T12:40:00Z"},
		{"2026-12-01t12:40:00+24:00", ""},
		{"2026-12-01t12:40:00-00:60", ""},
		{"2026-12-01x12:40:00z", ""},
	} {
		before := time.Now().UTC().Truncate(time.Second)
		got := submittedAt(map[string]any{"submittedAt": c.submitted})
		if c.at != "" {
			if got != c.at {
				t.Errorf("submitted %s answered at %s, not %s", c.submitted, got, c.at)
			}
			continue
		}
		if heard, err := time.Parse(time.RFC3339, got); err != nil || heard.Before(before) || heard.After(time.Now()) {
			t.Errorf("submitted %s answered at %s, not when easld heard it", c.submitted, got)
		}
	}
	f := newFixture(t)
	term := f.agentTerminal("", map[string]any{"name": "worker"})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "protocol": 1.0})
	params := receiptParams(f, term, "sub_lowercase01")
	params["composer"] = false
	submission := params["submission"].(map[string]any)
	submission["createdAt"] = strings.ToLower(submission["createdAt"].(string))
	if reply := f.asked("i", params); reply["ok"] != true {
		t.Fatalf("a submission created at %s: %v", submission["createdAt"], reply["error"])
	}
}

// The review of the answer path had a client refuse a diagram's reload unavailable at a 1,500-byte
// line, in a 1,392-byte line: the refusal, written on the diagram in its graph's place, would have
// made its object.get 1,907 bytes, and the caller was answered too_large about that instead of
// the client's refusal. A diagram's reload answers with the client's refusal, cut to the line,
// whether or not the diagram has room for it; one it hasn't leaves the diagram as it was, unheard.
func TestADiagramReloadAnswersTheClientsRefusalTheDiagramHasNoRoomFor(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	id := createDiagram(f)
	peer := attachDiagramPeer(t, f)
	before := diagramObject(f, id)
	limit := f.boardLine(board) + 300
	message := strings.Repeat("language server diagnostic é. ", limit/29+1)
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	reply := diagramReload(f, id, 5000)
	request := diagramMessage(t, peer.incoming)
	f.router.clients.Answer(peer, map[string]any{"id": request["id"], "ok": false, "error": map[string]any{"code": "unavailable", "message": message}})
	answered := diagramMessage(t, reply)
	code, got := errorOf(answered)
	if n := lineLen(answered); n > limit || code != "unavailable" || !strings.HasSuffix(got, "…") || !strings.HasPrefix(message, strings.TrimSuffix(got, "…")) {
		t.Fatalf("relayed a %d-byte line against %d: %s %q", n, limit, code, got)
	}
	if after := diagramObject(f, id); !reflect.DeepEqual(after, before) {
		t.Fatalf("the refusal the diagram had no room for changed it: %v", asMap(after["props"])["graph"])
	}
	requireUnheard(t, events, heard, "the refusal the diagram had no room for")
}
