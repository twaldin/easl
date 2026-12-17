package router

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

// The review of the image check found a question posted on a repository board that had
// adopted the folder board during the check: the warning was for an image inside that
// repository's root. The write is for the opening that checked the images; a later opening
// rejects it, and nothing is posted.
func TestQuestionImageCheckRejectsABoardAdoptedDuringTheGap(t *testing.T) {
	f := newFixture(t)
	parent := filepath.Join(t.TempDir(), "parent")
	child := filepath.Join(parent, "child")
	if err := os.MkdirAll(child, 0o755); err != nil {
		t.Fatal(err)
	}
	image := filepath.Join(parent, "shot.png")
	if err := os.WriteFile(image, []byte("png"), 0o644); err != nil {
		t.Fatal(err)
	}
	opened := f.result("board.open", map[string]any{"root": child})
	folderID := opened["board"].(string)
	if folderID != store.PathID(child) {
		t.Fatalf("opened %s, want the folder board", folderID)
	}
	folder := f.result("board.get", map[string]any{"board": folderID})
	folderOpening := folder["opening"].(string)

	checked := false
	var repoID, repoOpening string
	var revision float64
	prev := classifyQuestionImages
	t.Cleanup(func() { classifyQuestionImages = prev })
	classifyQuestionImages = func(root string, paths []string) []string {
		f.result("board.close", map[string]any{"board": folderID})
		git(t, parent, "init", "-q", "-b", "main")
		git(t, parent, "commit", "-q", "--allow-empty", "-m", "init")
		repoID = f.result("board.open", map[string]any{"root": parent})["board"].(string)
		got := f.result("board.get", map[string]any{"board": repoID})
		merged, _ := got["merged"].([]string)
		if got["board"] != repoID || !strings.HasPrefix(image, got["root"].(string)+"/") || !containsString(merged, folderID) {
			t.Fatalf("parent open did not adopt %s: %v", folderID, got)
		}
		repoOpening = got["opening"].(string)
		if repoOpening == "" || repoOpening == folderOpening {
			t.Fatalf("adopted opening %q, folder was %q", repoOpening, folderOpening)
		}
		revision = got["revision"].(float64)
		checked = true
		return refusedImageWarnings(root, paths)
	}

	reply := f.call("object.create", map[string]any{
		"board": folderID, "type": "question",
		"props": questionProps(map[string]any{"context": []any{map[string]any{"path": image}}}),
		"frame": map[string]any{"x": 10.0, "y": 20.0, "w": 460.0, "h": 294.0},
	})
	if !checked {
		t.Fatal("the image check did not run")
	}
	code, message := errorOf(reply)
	if code != "conflict" || !strings.Contains(message, folderOpening) {
		t.Fatalf("adopted during the check: %s: %s", code, message)
	}
	after := f.result("board.get", map[string]any{"board": repoID})
	if after["opening"] != repoOpening || after["revision"] != revision || questionCount(after) != 0 {
		t.Fatalf("the refused write posted on %s: %v", repoID, after)
	}
}

// The review of the image check found a question covering a note created while the check
// ran, both at the requested frame, with no placement:moved. Placement is decided at commit
// from that frame, so the question moves clear.
func TestQuestionMovesClearOfATileCreatedDuringTheImageCheck(t *testing.T) {
	f := newFixture(t)
	if err := os.WriteFile(filepath.Join(f.board.Root(), "shot.png"), []byte("png"), 0o644); err != nil {
		t.Fatal(err)
	}
	requested := model.Frame{X: 10, Y: 20, W: 460, H: 294}
	var note string
	prev := classifyQuestionImages
	t.Cleanup(func() { classifyQuestionImages = prev })
	classifyQuestionImages = func(root string, paths []string) []string {
		note = idOf(f.result("object.create", map[string]any{
			"type": "note", "props": map[string]any{"markdown": "claimed"},
			"frame": requested.JSON(), "overlap": "allow",
		}))
		return refusedImageWarnings(root, paths)
	}

	created := f.result("object.create", map[string]any{
		"type":  "question",
		"props": questionProps(map[string]any{"context": []any{map[string]any{"path": "shot.png"}}}),
		"frame": requested.JSON(),
	})
	if note == "" {
		t.Fatal("the image check did not run")
	}
	got := frameAt(created)
	if created["placement"] != "moved" || got == requested || got.Intersects(f.board.Objects()[note].Frame) {
		t.Fatalf("question %v at %v, note at %v", created["placement"], got, f.board.Objects()[note].Frame)
	}
}

func containsString(list []string, want string) bool {
	for _, s := range list {
		if s == want {
			return true
		}
	}
	return false
}

func questionCount(board map[string]any) int {
	n := 0
	for _, raw := range board["objects"].([]any) {
		if raw.(map[string]any)["type"] == "question" {
			n++
		}
	}
	return n
}
