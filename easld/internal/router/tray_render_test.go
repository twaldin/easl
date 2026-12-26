package router

import (
	"strings"
	"testing"
)

// Easl Desktop stages its mentions itself and pastes them as text: that text is what an agent
// whose hooks drain the tray reads of the same mentions.
func TestStagedMentionsRenderAsTheTrayDrains(t *testing.T) {
	f := newFixture(t)
	codeFile(t, f.board.Root(), "cart.go", "package cart\n\nfunc total() int {\n\treturn 7\n}\n")
	code := codeTile(f, map[string]any{"path": "cart.go"})
	terminal := f.terminal()
	targets := []map[string]any{
		{"kind": "code", "object": code, "path": "cart.go", "lines": map[string]any{"start": 3.0, "end": 4.0}, "symbol": "total"},
		{"kind": "terminal", "object": terminal, "text": "exit 1"},
		{"kind": "object", "object": terminal},
	}
	staged := make([]any, len(targets))
	for i, target := range targets {
		f.result("tray.stage", map[string]any{"target": target})
		staged[i] = map[string]any{"id": "men_" + string(rune('a'+i)), "label": "x", "edited": false, "stagedAt": 1.0, "target": target}
	}
	rendered := f.result("tray.render", map[string]any{"board": f.board.ID(), "staged": staged, "caller": terminal})["context"].(string)
	if !strings.Contains(rendered, "return 7") || !strings.Contains(rendered, "(your terminal)") {
		t.Fatalf("tray.render: %s", rendered)
	}
	if drained := f.result("tray.drain", map[string]any{"caller": terminal})["context"]; rendered != drained {
		t.Fatalf("tray.render:\n%s\ntray.drain:\n%s", rendered, drained)
	}

	f.result("object.delete", map[string]any{"id": terminal})
	gone := f.result("tray.render", map[string]any{"board": f.board.ID(), "staged": staged[2:]})["context"].(string)
	if !strings.Contains(gone, terminal+" (deleted)") {
		t.Fatalf("a mention of a deleted tile: %s", gone)
	}
	if code, _ := errorOf(f.call("tray.render", map[string]any{"board": f.board.ID(), "staged": []any{map[string]any{"id": "men_a"}}})); code != "invalid_params" {
		t.Fatalf("a mention without a target: %s", code)
	}
}
