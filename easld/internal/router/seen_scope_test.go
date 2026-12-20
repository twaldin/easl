package router

import (
	"maps"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

func doneWithMarker(f *fixture) map[string]any {
	f.t.Helper()
	terminal, err := f.board.Create(model.Terminal, map[string]any{}, &model.Frame{W: 500, H: 200}, "", "")
	if err != nil {
		f.t.Fatal(err)
	}
	f.result("agent.report", map[string]any{"tile": terminal.ID, "kind": "omp", "state": "working"})
	f.result("agent.report", map[string]any{"tile": terminal.ID, "kind": "omp", "state": "idle"})
	f.result("view.attention", map[string]any{"id": terminal.ID})

	// Use the persisted stamp so both boards have exactly the same guard.
	board, root := f.board.ID(), f.board.Root()
	f.result("board.close", map[string]any{"board": board})
	f.result("board.open", map[string]any{"root": root})
	f.board, _ = f.router.reg.Board(board)
	state := f.result("board.get", map[string]any{"board": board})
	done := state["objects"].([]any)[0].(map[string]any)
	return map[string]any{"id": terminal.ID, "rev": done["rev"], "marker": state["attention"].([]any)[0]}
}

func requireUnseen(f *fixture, board string, guard map[string]any) {
	f.t.Helper()
	state := f.result("board.get", map[string]any{"board": board})
	terminal := state["objects"].([]any)[0].(map[string]any)
	lifecycle := propsOf(terminal)["lifecycle"].(map[string]any)
	if terminal["id"] != guard["id"] || terminal["rev"] != guard["rev"] || lifecycle["state"] != "done" || lifecycle["seen"] == true {
		f.t.Fatalf("terminal changed on %s: %v", board, terminal)
	}
	markers, _ := state["attention"].([]any)
	stamp := guard["marker"].(map[string]any)["raisedAt"]
	if len(markers) != 1 || markers[0].(map[string]any)["raisedAt"] != stamp {
		f.t.Fatalf("marker changed on %s: %v", board, markers)
	}
}

func requireAcknowledged(f *fixture, board string, guard map[string]any) {
	f.t.Helper()
	result := f.result("view.seen", guard)
	if result["cleared"] != true || result["seen"] != true {
		f.t.Fatalf("view.seen did not acknowledge both guards: %v", result)
	}
	after := f.result("board.get", map[string]any{"board": board})
	terminal := after["objects"].([]any)[0].(map[string]any)
	lifecycle := propsOf(terminal)["lifecycle"].(map[string]any)
	if after["attention"] != nil || lifecycle["state"] != "idle" || lifecycle["seen"] != true {
		f.t.Fatalf("acknowledgment did not persist on %s: %v", board, after)
	}
}

func TestViewSeenIsScopedToTheNamedBoard(t *testing.T) {
	f := newFixture(t)
	bare := doneWithMarker(f)
	snapshot := f.board.Snapshot()
	snapshot.Root = t.TempDir()
	snapshot.ID = store.PathID(snapshot.Root)
	if err := f.router.reg.Store.Write(snapshot); err != nil {
		t.Fatal(err)
	}
	f.result("board.open", map[string]any{"root": snapshot.Root})
	first, second := min(f.board.ID(), snapshot.ID), max(f.board.ID(), snapshot.ID)

	if code, _ := errorOf(f.call("view.seen", bare)); code != "invalid_params" {
		t.Fatalf("bare ID common to both boards returned %q, want invalid_params", code)
	}
	requireUnseen(f, first, bare)
	requireUnseen(f, second, bare)

	empty := f.result("board.open", map[string]any{"root": t.TempDir()})["board"]
	if code, _ := errorOf(f.call("view.seen", map[string]any{"id": bare["id"], "rev": bare["rev"], "board": empty})); code != "not_found" {
		t.Fatalf("a board without this ID returned %q, want not_found", code)
	}
	scoped := maps.Clone(bare)
	scoped["board"], scoped["opening"] = second, f.openOn(second)
	requireAcknowledged(f, second, scoped)
	requireUnseen(f, first, bare)

	f.result("board.close", map[string]any{"board": second})
	requireAcknowledged(f, first, bare)
}

func TestViewSeenRefusesAnEarlierOpening(t *testing.T) {
	f := newFixture(t)
	guard := doneWithMarker(f)
	board, root := f.board.ID(), f.board.Root()
	first := f.openOn(board)
	f.result("board.close", map[string]any{"board": board})
	f.result("board.open", map[string]any{"root": root})
	second := f.openOn(board)
	requireUnseen(f, board, guard)

	guard["opening"] = second
	if code, _ := errorOf(f.call("view.seen", guard)); code != "invalid_params" {
		t.Fatalf("opening without a board returned %q, want invalid_params", code)
	}
	guard["board"], guard["opening"] = board, first
	if code, _ := errorOf(f.call("view.seen", guard)); code != "conflict" {
		t.Fatalf("stale opening returned %q, want conflict", code)
	}
	requireUnseen(f, board, guard)
	guard["opening"] = second
	requireAcknowledged(f, board, guard)
}
