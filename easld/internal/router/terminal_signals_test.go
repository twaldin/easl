package router

import "testing"

func TestTerminalSignalsElectOneViewerAndKeepTheMoreUsefulMarker(t *testing.T) {
	f := newFixture(t)
	first, second := f.conn, &conn{}
	t.Cleanup(first.close)
	t.Cleanup(second.close)
	tile := f.agentTerminal("", nil)
	send := func(c *conn, p map[string]any) {
		t.Helper()
		if reply := f.on(c, "terminal.signals", p); reply["ok"] != true {
			t.Fatalf("terminal.signals: %v", reply)
		}
	}
	watch := func(c *conn, focused bool) {
		v := map[string]any{"board": f.board.ID(), "opening": f.board.Opening(), "attached": []any{tile}}
		if focused {
			v["watched"] = tile
		}
		send(c, map[string]any{"watch": v})
	}
	notice := func(c *conn, kind, message string) {
		send(c, map[string]any{"reports": []any{map[string]any{"tile": tile, "kind": kind, "message": message}}})
	}
	watch(first, false)
	watch(second, false)
	notice(second, "notice", "The second viewer was not elected")
	if got := f.board.AttentionMarkers(nil); len(got) != 0 {
		t.Fatalf("unelected viewer raised attention: %v", got)
	}
	notice(first, "notice", "Completed the build")
	before := f.board.AttentionMarkers(nil)
	if len(before) != 1 || before[0]["message"] != "Completed the build" {
		t.Fatalf("notice was not visible on its terminal: %v", before)
	}
	notice(first, "notice", "Completed the build")
	notice(first, "bell", "")
	if got := f.board.AttentionMarkers(nil); len(got) != 1 || got[0]["raisedAt"] != before[0]["raisedAt"] {
		t.Fatalf("a repeated notice or bell replaced the marker: %v", got)
	}
	f.result("view.attention", map[string]any{"id": tile, "clear": true})
	watch(second, true)
	notice(first, "notice", "Another viewer has the keys")
	notice(second, "notice", "Watched at the shell prompt")
	if got := f.board.AttentionMarkers(nil); len(got) != 0 {
		t.Fatalf("the watched terminal raised attention: %v", got)
	}
	watch(second, false)
	first.close()
	notice(second, "notice", "The first viewer closed")
	if got := f.board.AttentionMarkers(nil); len(got) != 1 || got[0]["message"] != "The first viewer closed" {
		t.Fatalf("the remaining viewer did not take over: %v", got)
	}
}
