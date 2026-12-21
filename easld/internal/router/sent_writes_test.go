package router

import (
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
)

// listening is a connection subscribed to every event on board.
func (f *fixture) listening(board string) *conn {
	f.t.Helper()
	events := &conn{}
	f.on(events, "events.subscribe", map[string]any{"board": board})
	return events
}

// requireUnheard fails t when events heard more than its first n messages, or was let go.
func requireUnheard(t *testing.T, events *conn, n int, what string) {
	t.Helper()
	if got := events.messages(); len(got) != n || !events.IsOpen() {
		t.Fatalf("%s was heard: %v", what, got[n:])
	}
}

// requireSendable fails t when events heard, past its first n messages, a line past limit.
func requireSendable(t *testing.T, events *conn, n, limit int) {
	t.Helper()
	for _, m := range events.messages()[n:] {
		if line := sentLine(t, m); line > limit {
			t.Fatalf("heard a %d-byte %v line, past the %d easld can send", line, m["event"], limit)
		}
	}
	if !events.IsOpen() {
		t.Fatal("the subscriber was let go")
	}
}

// The review of the answer path had an agent report a blocked state on a healthy board whose
// line easld can send was 1,900 bytes: agent.report was taken outside any measure, announced a
// 2,179-byte object.updated, and grew board.get from 1,483 to 2,475 bytes. An agent's report is
// an API write as any other: refused, it leaves the terminal, the board and what the report
// recorded beside them (its seq, the approval it waits on) as they were, and is never heard; a
// report that fits goes on, with the same seq.
func TestAnAgentReportPastTheLineIsRefused(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	term := f.agentTerminal("", map[string]any{})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "seq": 1.0})
	const limit = 1900
	if whole := f.boardLine(board); whole >= limit {
		t.Fatalf("board.get is a %d-byte line, past the %d-byte limit", whole, limit)
	}
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	before, terminal := f.boardLine(board), f.object(term)
	blocked := func(message string) map[string]any {
		return map[string]any{"tile": term, "kind": "omp", "state": "blocked", "call": "c1", "message": message, "seq": 2.0}
	}
	requireTooLarge(t, f.call("agent.report", blocked(strings.Repeat("m", limit))), fmt.Sprintf("past the %d", limit))
	if got := f.boardLine(board); got != before || !reflect.DeepEqual(f.object(term), terminal) {
		t.Fatalf("the refused report left board.get a %d-byte line, not %d, and the terminal %v", got, before, f.object(term))
	}
	requireUnheard(t, events, heard, "the refused report")
	// Its seq and its approval were put back: the same seq is taken, and blocks on this message
	// alone.
	f.result("agent.report", blocked("Allow edit?"))
	if lifecycle := propsOf(f.object(term))["lifecycle"].(map[string]any); lifecycle["state"] != "blocked" || lifecycle["message"] != "Allow edit?" {
		t.Fatalf("the report after the refused one left %v", lifecycle)
	}
	requireSendable(t, events, heard, limit)
}

// The review of the answer path reopened a board whose tray of three mentions was past the line
// easld can send and took one out, with tray.unstage, then with tray.commit: each was taken, and
// announced the two left in a 2,786-byte tray.changed against a 1,900-byte limit. A mention taken
// out is measured by the tray it leaves, which is heard whole: one that leaves a tray easld can't
// send is refused, the tray, what was delivered and every listener as they were; one that leaves a
// tray it can send goes on, however long the tray was.
func TestATrayRemovalIsMeasuredByTheTrayItLeaves(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	const limit = 1900
	stage := func(id, name string) string {
		staged := f.result("tray.stage", map[string]any{"target": map[string]any{"kind": "group", "objects": []any{id}, "name": name}})
		return staged["mention"].(map[string]any)["id"].(string)
	}
	big := func(c string) string { return strings.Repeat(c, 420) }
	noteA := idOf(f.result("object.create", note(0, map[string]any{"markdown": "x", "title": "a"})))
	noteZ := idOf(f.result("object.create", note(600, map[string]any{"markdown": "x", "title": "z"})))
	noteS := idOf(f.result("object.create", note(1200, map[string]any{"markdown": "x", "title": "s"})))
	a, z, s := stage(noteA, big("a")), stage(noteZ, big("z")), stage(noteS, "s")
	trayLine := func(ids ...string) int {
		mentions := []any{}
		for _, m := range f.result("tray.list", map[string]any{})["mentions"].([]any) {
			if slices.Contains(ids, m.(map[string]any)["id"].(string)) {
				mentions = append(mentions, m)
			}
		}
		return sentLine(t, map[string]any{"event": "tray.changed", "board": board, "data": map[string]any{"mentions": mentions}})
	}
	if left, kept, whole := trayLine(a, z), trayLine(z, s), f.boardLine(board); left <= limit || kept > limit || whole >= limit {
		t.Fatalf("the tray left without s is a %d-byte line, without a %d, and board.get %d, against a %d-byte limit", left, kept, whole, limit)
	}
	t.Logf("tray.changed of all three: %d bytes; without s: %d; without a: %d", trayLine(a, z, s), trayLine(a, z), trayLine(z, s))
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	delivered := f.board.Delivered
	unchanged := func(what string, want ...string) {
		t.Helper()
		var ids []string
		for _, m := range f.board.Tray() {
			ids = append(ids, m.ID)
		}
		if !slices.Equal(ids, want) || f.board.Delivered != delivered {
			t.Fatalf("%s left the tray %v, not %v, %d delivered, not %d", what, ids, want, f.board.Delivered, delivered)
		}
		requireUnheard(t, events, heard, what)
	}
	requireTooLarge(t, f.call("tray.unstage", map[string]any{"id": s}), "tray.changed")
	unchanged("the refused unstage", a, z, s)
	requireTooLarge(t, f.call("tray.commit", map[string]any{"ids": []any{s}}), "tray.changed")
	unchanged("the refused commit", a, z, s)
	f.result("tray.unstage", map[string]any{"id": a})
	if got := events.messages(); len(got) != heard+1 || got[heard]["event"] != "tray.changed" {
		t.Fatalf("the unstage that fits was heard as %v", got[heard:])
	}
	heard = len(events.messages())
	unchanged("the unstage that fits", z, s)
	requireSendable(t, events, 0, limit)

	// Past the line again, and back within it by a commit.
	f.unlimited(board)
	a = stage(noteA, big("a"))
	f.limited(board, limit)
	heard = len(events.messages())
	limited := heard
	requireTooLarge(t, f.call("tray.commit", map[string]any{"ids": []any{s}}), "tray.changed")
	unchanged("the refused commit", z, s, a)
	f.result("tray.commit", map[string]any{"ids": []any{a, z}})
	if got := events.messages(); len(got) != heard+1 || got[heard]["event"] != "tray.changed" {
		t.Fatalf("the commit that fits was heard as %v", got[heard:])
	}
	delivered += 2
	heard = len(events.messages())
	unchanged("the commit that fits", s)
	requireSendable(t, events, limited, limit)
}

// An agent's release returns what its composer queued that its agent never drained, a receipt
// for the viewer (composer.returned), which the viewer's board.get lists: a release whose receipt
// would grow that past the line is refused, the agent, the queue and the receipts left as they
// were and nothing heard, and goes once there is room.
func TestAnAgentReleaseMeasuresTheReceiptsItLeaves(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	term := f.agentTerminal("", map[string]any{})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle"})
	target := idOf(f.result("object.create", note(200, map[string]any{"markdown": "a"})))
	var mentions []model.Mention
	for i := range 32 {
		mentions = append(mentions, model.Mention{ID: fmt.Sprintf("men_%020d", i), Target: map[string]any{"kind": "object", "object": target}, Label: "ref", StagedAt: time.Now()})
	}
	f.board.QueueComposerPrompt("see these", term, mentions, false, testViewer, time.Now())
	viewers := func() int {
		n, _ := f.line("board.get", map[string]any{"since": -1.0, "viewer": testViewer})
		return n
	}
	limit := viewers()
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	agent := f.agentProps(term)
	requireTooLarge(t, f.call("agent.release", map[string]any{"tile": term, "kind": "omp"}), "board.get")
	if got := viewers(); got != limit || len(f.board.ComposerReceipts(testViewer)) != 0 || len(f.board.ComposerQueues()) != 1 || !reflect.DeepEqual(f.agentProps(term), agent) {
		t.Fatalf("the refused release left the viewer's board.get at %d bytes, not %d, receipts %v, queues %v, agent %v", got, limit, f.board.ComposerReceipts(testViewer), f.board.ComposerQueues(), f.agentProps(term))
	}
	requireUnheard(t, events, heard, "the refused release")
	f.unlimited(board)
	f.result("agent.release", map[string]any{"tile": term, "kind": "omp"})
	if receipts := f.board.ComposerReceipts(testViewer); len(receipts) != 1 || len(receipts[0]["ids"].([]any)) != 32 || f.agentProps(term) != nil {
		t.Fatalf("the release returned %v and left the agent %v", receipts, f.agentProps(term))
	}
}

// A session report past the line is refused: the terminal as it was, its relaunch still awaited
// (Board.AwaitsRelaunchedAgent), nothing heard; one that fits ends the wait for the relaunch.
func TestASessionReportPastTheLineIsRefused(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	term := f.agentTerminal("", map[string]any{"command": []any{"omp"}})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle"})
	f.router.reg.Mu.Lock()
	err := f.board.RestartedAgent(term, []string{"omp"}, map[string]any{"kind": "omp"})
	f.router.reg.Mu.Unlock()
	if err != nil {
		t.Fatal(err)
	}
	limit := f.boardLine(board) + 200
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	before := f.object(term)
	requireTooLarge(t, f.call("agent.report_session", map[string]any{"tile": term, "kind": "omp", "sessionId": "s1", "model": strings.Repeat("m", limit)}), "past the")
	if !f.board.AwaitsRelaunchedAgent(term) || !reflect.DeepEqual(f.object(term), before) {
		t.Fatalf("the refused session report left the relaunch awaited %v, the terminal %v", f.board.AwaitsRelaunchedAgent(term), f.object(term))
	}
	requireUnheard(t, events, heard, "the refused session report")
	f.result("agent.report_session", map[string]any{"tile": term, "kind": "omp", "sessionId": "s1", "model": "opus"})
	if f.board.AwaitsRelaunchedAgent(term) || f.agentProps(term).(map[string]any)["model"] != "opus" {
		t.Fatalf("the session report left the relaunch awaited, the agent %v", f.agentProps(term))
	}
	requireSendable(t, events, heard, limit)
}

// The user seeing a done terminal is an API write: one whose terminal's object.updated easld
// can't send is refused, and the answer stays unseen (nothing records it seen), so seeing it goes
// once there is room.
func TestASeenPastTheLineIsRefusedAndTheAnswerStaysUnseen(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	term := f.agentTerminal("", map[string]any{"title": strings.Repeat("t", 2000)})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "working"})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle"})
	done := f.object(term)
	if state := propsOf(done)["lifecycle"].(map[string]any)["state"]; state != "done" {
		t.Fatalf("the terminal is %v, not done", state)
	}
	const limit = 1500
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	requireTooLarge(t, f.call("view.seen", map[string]any{"id": term, "rev": done["rev"]}), "past the")
	if !reflect.DeepEqual(f.object(term), done) {
		t.Fatalf("the refused view.seen left %v", f.object(term))
	}
	requireUnheard(t, events, heard, "the refused view.seen")
	f.unlimited(board)
	if seen := f.result("view.seen", map[string]any{"id": term, "rev": done["rev"]}); seen["seen"] != true {
		t.Fatalf("seeing the answer once there is room answered %v", seen)
	}
	if lifecycle := propsOf(f.object(term))["lifecycle"].(map[string]any); lifecycle["state"] != "idle" || lifecycle["seen"] != true {
		t.Fatalf("seen, the terminal is %v", lifecycle)
	}
}

// A drain hands over the tray in its reply: one whose reply easld can't send is refused, the tray
// left whole and nothing heard, and the mentions go once there is room.
func TestADrainWhoseReplyIsPastTheLineIsRefused(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": strings.Repeat("d", 3000)})))
	f.result("tray.stage", map[string]any{"target": map[string]any{"kind": "object", "object": id}})
	drain, _ := f.line("tray.drain", map[string]any{"peek": true})
	limit := drain - 1
	if whole := f.boardLine(board); whole >= limit {
		t.Fatalf("board.get is a %d-byte line, past the drain's %d", whole, limit)
	}
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	_, reply := f.line("tray.drain", map[string]any{})
	requireTooLarge(t, reply, "the reply")
	if len(f.board.Tray()) != 1 || f.board.Delivered != 0 {
		t.Fatalf("the refused drain left the tray %v, %d delivered", f.board.Tray(), f.board.Delivered)
	}
	requireUnheard(t, events, heard, "the refused drain")
	f.unlimited(board)
	if drained := f.result("tray.drain", map[string]any{}); len(drained["mentions"].([]any)) != 1 || len(f.board.Tray()) != 0 {
		t.Fatalf("the drain answered %v and left the tray %v", drained, f.board.Tray())
	}
}

// A follow report creates or re-aims its terminal's follow tile: one whose tile easld can't send
// is refused, no tile and nothing heard, and one that fits goes on.
func TestAFollowReportPastTheLineIsRefused(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	if err := os.WriteFile(filepath.Join(f.board.Root(), "main.go"), []byte("package main\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	term := f.agentTerminal("", map[string]any{})
	limit := f.boardLine(board) + 1200
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	history := f.result("board.history", map[string]any{})
	var changes []any
	for i := range 200 {
		changes = append(changes, map[string]any{"start": float64(i + 1), "end": float64(i + 1)})
	}
	requireTooLarge(t, f.call("follow.report", map[string]any{"tile": term, "path": "main.go", "action": "edit", "changes": changes}), "past the")
	if tiles := f.board.FollowTiles(term); len(tiles) != 0 || !reflect.DeepEqual(f.result("board.history", map[string]any{}), history) {
		t.Fatalf("the refused follow report left %v", tiles)
	}
	requireUnheard(t, events, heard, "the refused follow report")
	f.result("follow.report", map[string]any{"tile": term, "path": "main.go", "action": "read"})
	if tiles := f.board.FollowTiles(term); len(tiles) != 1 {
		t.Fatalf("the follow report left %v", tiles)
	}
	requireSendable(t, events, heard, limit)
}

// A link opened in a browser tile easld can't send is refused: no tile, nothing heard.
func TestAnOpenedLinkPastTheLineIsRefused(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	limit := f.boardLine(board) + 300
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	objects := len(f.board.Objects())
	requireTooLarge(t, f.call("view.open_url", map[string]any{"url": "https://example.com/" + strings.Repeat("u", limit)}), "past the")
	if got := len(f.board.Objects()); got != objects {
		t.Fatalf("the refused link left %d objects, not %d", got, objects)
	}
	requireUnheard(t, events, heard, "the refused link")
	if opened := f.result("view.open_url", map[string]any{"url": "https://example.com/"}); opened["existing"] != false {
		t.Fatalf("the link answered %v", opened)
	}
	requireSendable(t, events, heard, limit)
}

// What the drawing Mac reports of its page is an API write: a title easld can't send is refused,
// the tile as it was and nothing heard.
func TestABrowserReportPastTheLineIsRefused(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	home := &scriptedClient{router: f.router}
	attachDrawing(f, home, "mch_home", "home", true, "browser.call")
	created := f.as(home, "object.create", map[string]any{"type": "browser", "props": map[string]any{"url": "https://example.com/"}, "frame": browserFrame()})
	id := created["result"].(map[string]any)["object"].(map[string]any)["id"].(string)
	limit := f.boardLine(board) + 300
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	before := f.object(id)
	requireTooLarge(t, f.as(home, "browser.report", map[string]any{"id": id, "url": "https://example.com/next", "pageTitle": strings.Repeat("p", limit)}), "past the")
	if !reflect.DeepEqual(f.object(id), before) {
		t.Fatalf("the refused report left %v", f.object(id))
	}
	requireUnheard(t, events, heard, "the refused browser report")
	if reported := f.as(home, "browser.report", map[string]any{"id": id, "url": "https://example.com/next", "pageTitle": "Next"}); reported["ok"] != true {
		t.Fatalf("the report answered %v", reported)
	}
	requireSendable(t, events, heard, limit)
}

// A drawing Mac's attach names it the drawer of the browser tiles that name none: a tile that
// would grow past the line is left without, nothing heard of it, and named once there is room.
func TestADrawingOwnerFillPastTheLineIsLeftUnmade(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	id := idOf(f.result("object.create", map[string]any{"type": "browser", "props": map[string]any{"url": "https://example.com/"}, "frame": browserFrame()}))
	limit, _ := f.line("object.get", map[string]any{"id": id})
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	attachDrawing(f, &scriptedClient{router: f.router}, "mch_home", "home", true, "browser.call")
	if _, named := propsOf(f.object(id))["drawingMachine"]; named {
		t.Fatalf("the fill past the line named %v", propsOf(f.object(id))["drawingMachine"])
	}
	for _, m := range events.messages()[heard:] {
		if m["event"] != "client.changed" {
			t.Fatalf("the refused fill was heard: %v", m)
		}
	}
	requireSendable(t, events, heard, limit)
	f.unlimited(board)
	attachDrawing(f, &scriptedClient{router: f.router}, "mch_other", "work", false, "browser.call")
	if machine, _ := drawingOfResult(t, f.object(id)); machine != "mch_home" {
		t.Fatalf("once there is room the tile is drawn by %q", machine)
	}
}

// A message integration found dead ends there (MessageIntegrationDied): an end whose terminal
// easld can't send is left unwritten and unheard, and the request that found it is refused all
// the same; once there is room, it is written.
func TestAnIntegrationsEndPastTheLineIsLeftUnwritten(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	term := f.agentTerminal("", map[string]any{"title": strings.Repeat("t", 2000)})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "working", "protocol": 1.0, "pid": float64(1 << 30)})
	const limit = 1500
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	before := f.object(term)
	if code, _ := errorOf(f.call("agent.wait", map[string]any{"target": term})); code != "unavailable" {
		t.Fatalf("agent.wait on a dead integration answered %s", code)
	}
	if !reflect.DeepEqual(f.object(term), before) || f.board.AgentExited(term) {
		t.Fatalf("the refused end left %v", f.object(term))
	}
	requireUnheard(t, events, heard, "the refused end")
	f.unlimited(board)
	if code, _ := errorOf(f.call("agent.wait", map[string]any{"target": term})); code != "unavailable" {
		t.Fatalf("agent.wait on a dead integration answered %s", code)
	}
	if _, reported := propsOf(f.object(term))["lifecycle"]; reported {
		t.Fatalf("the dead integration's working terminal wasn't released: %v", propsOf(f.object(term)))
	}
}

// An owned restart records the relaunch (Board.RestartedAgent): a record easld can't send is
// refused, the terminal as it was and nothing heard, and nothing relaunched; one that fits goes.
func TestAnOwnedRestartWhoseRecordIsPastTheLineIsRefused(t *testing.T) {
	f, _ := owning(t)
	board := f.board.ID()
	f.stamped(board)
	term := f.agentTerminal("", map[string]any{"name": "worker", "command": []any{"omp"}})
	f.result("agent.report", map[string]any{"tile": term, "kind": "omp", "state": "idle", "protocol": 1.0, "draft": false})
	limit := f.boardLine(board) + 300
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	before := f.object(term)
	requireTooLarge(t, f.call("agent.restart", map[string]any{"target": "worker", "mode": "fresh", "args": []any{strings.Repeat("a", limit)}, "force": true}), "past the")
	if !reflect.DeepEqual(f.object(term), before) || f.board.AwaitsRelaunchedAgent(term) || len(f.router.restarts) != 0 {
		t.Fatalf("the refused restart left %v, awaited %v, held %v", f.object(term), f.board.AwaitsRelaunchedAgent(term), f.router.restarts)
	}
	requireUnheard(t, events, heard, "the refused restart")
	got := f.result("agent.restart", map[string]any{"target": "worker", "mode": "fresh", "args": []any{"--plan", "p.md"}, "force": true})
	if want := []any{"omp", "--plan", "p.md"}; !reflect.DeepEqual(propsOf(f.object(term))["command"], want) || !reflect.DeepEqual(got["command"], want) {
		t.Fatalf("the restart answered %v and left the command %v", got["command"], propsOf(f.object(term))["command"])
	}
	requireSendable(t, events, heard, limit)
}

// Closing a board ends its owned terminals' sessions and deletes them: a delete whose tray.changed
// easld can't send is refused, and the board stays open with the terminal and its tray; once the
// tray fits, the close goes.
func TestABoardCloseWhoseDeleteIsPastTheLineIsRefused(t *testing.T) {
	f, state := restorable(t)
	board := f.board.ID()
	f.stamped(board)
	term := idOf(f.result("object.create", terminal(map[string]any{"name": "local"})))
	spool := filepath.Join(f.router.reg.AgentReports, term)
	if err := os.MkdirAll(spool, 0o700); err != nil {
		t.Fatal(err)
	}
	report := filepath.Join(spool, "report.json")
	if err := os.WriteFile(report, []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	stage := func(id, name string) string {
		staged := f.result("tray.stage", map[string]any{"target": map[string]any{"kind": "group", "objects": []any{id}, "name": name}})
		return staged["mention"].(map[string]any)["id"].(string)
	}
	noteA := idOf(f.result("object.create", note(0, map[string]any{"markdown": "x", "title": "a"})))
	noteZ := idOf(f.result("object.create", note(600, map[string]any{"markdown": "x", "title": "z"})))
	a := stage(noteA, strings.Repeat("a", 420))
	stage(noteZ, strings.Repeat("z", 420))
	stage(term, "t")
	const limit = 1900
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	code, message := errorOf(f.call("board.close", map[string]any{"endSessions": true}))
	if code != "unavailable" || !strings.Contains(message, "tray.changed") {
		t.Fatalf("the close answered %s: %s", code, message)
	}
	if _, open := f.router.reg.Board(board); !open || len(f.board.Tray()) != 3 {
		t.Fatalf("the refused close left the board open %v, the tray %v", open, f.board.Tray())
	}
	f.object(term)
	requireUnheard(t, events, heard, "the refused delete")
	if got := sessions(t, state); !reflect.DeepEqual(got, []string{term}) {
		t.Fatalf("the refused close ended the original session: %v", got)
	}
	if _, err := os.Stat(report); err != nil {
		t.Fatalf("the refused close removed the queued report: %v", err)
	}
	f.result("tray.unstage", map[string]any{"id": a})
	f.result("board.close", map[string]any{"endSessions": true})
	if _, open := f.router.reg.Board(board); open {
		t.Fatal("the close left the board open")
	}
	if got := sessions(t, state); len(got) != 0 {
		t.Fatalf("the successful close did not end the original session: %v", got)
	}
	if _, err := os.Stat(spool); !os.IsNotExist(err) {
		t.Fatalf("the successful close left the spool: %v", err)
	}
	requireSendable(t, events, heard, limit)
}

func TestABoardCloseWithAnOversizedReplyRetainsItsSession(t *testing.T) {
	f, state := owning(t)
	term := idOf(f.result("object.create", terminal(map[string]any{"name": strings.Repeat("worker", 300)})))
	f.limited(f.board.ID(), 1200)
	reply := f.call("board.close", map[string]any{"endSessions": true})
	if got := sessions(t, state); !reflect.DeepEqual(got, []string{term}) {
		t.Errorf("refusing the reply ended its session: %v", got)
	}
	requireTooLarge(t, reply, "reply")
	f.unlimited(f.board.ID())
	f.object(term)
	f.result("board.close", map[string]any{"endSessions": true})
	if got := sessions(t, state); len(got) != 0 {
		t.Fatalf("successful close left its session running: %v", got)
	}
}

// A cmux split opens a browser tile: one easld can't send is refused, no tile and nothing heard.
func TestACmuxSplitPastTheLineIsRefused(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	term := f.agentTerminal("", map[string]any{})
	limit := f.boardLine(board) + 300
	f.limited(board, limit)
	events := f.listening(board)
	heard := len(events.messages())
	objects := len(f.board.Objects())
	split := func(url string) error {
		f.router.reg.Mu.Lock()
		defer f.router.reg.Mu.Unlock()
		_, err := f.router.cmuxDispatch(term, "browser.open_split", map[string]any{"url": url})
		return err
	}
	if err := split("https://example.com/" + strings.Repeat("u", limit)); err == nil || !strings.Contains(err.Error(), "past the") {
		t.Fatalf("the split past the line answered %v", err)
	}
	if got := len(f.board.Objects()); got != objects {
		t.Fatalf("the refused split left %d objects, not %d", got, objects)
	}
	requireUnheard(t, events, heard, "the refused split")
	if err := split("https://example.com/"); err != nil {
		t.Fatal(err)
	}
	requireSendable(t, events, heard, limit)
}

// A diagram's graph, computed by a client, is written back as an API write: a graph easld can't
// send is refused, the reload fails with that, and the failure is written in its place, in a line
// easld can send.
func TestADiagramGraphPastTheLineIsRefused(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	id := createDiagram(f)
	limit := f.boardLine(board) + 600
	f.limited(board, limit)
	peer := attachDiagramPeer(t, f)
	events := f.listening(board)
	heard := len(events.messages())
	reply := diagramReload(f, id, 5000)
	request := diagramMessage(t, peer.incoming)
	graph := computedDiagram()
	graph["nodes"].([]any)[0].(map[string]any)["excerpt"] = []any{map[string]any{"line": 3.0, "text": strings.Repeat("x", limit)}}
	answerDiagram(f, peer, request, id, diagramObject(f, id)["rev"], graph)
	requireTooLarge(t, diagramMessage(t, reply), "past the")
	stored := propsOf(diagramObject(f, id))["graph"].(map[string]any)
	if message, _ := stored["error"].(string); !strings.Contains(message, "past the") || len(stored["nodes"].([]any)) != 0 {
		t.Fatalf("the refused graph left %v", stored)
	}
	requireSendable(t, events, heard, limit)
}
