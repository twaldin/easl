package board

import (
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

// The review of the repository board found in another file stored one, of the current format,
// holding a note of 32 MiB of Markdown: board.open opened it and wrote it to its own file, the
// note's object.get a line easld couldn't send, where the same note with a folder board to take in
// was refused with too_large. A board found in another file is measured as a board easld rewrote
// as it loaded it, each object.get too: refused, its own file isn't written, and the board opens
// once easld can send it.
func TestARepositoryBoardFoundInAnotherFileMeasuresItsObjects(t *testing.T) {
	dir := t.TempDir()
	boards, repo := filepath.Join(dir, "boards"), filepath.Join(dir, "repo")
	if err := os.MkdirAll(boards, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(repo, 0o755); err != nil {
		t.Fatal(err)
	}
	commonDir := becomeRepository(t, repo)
	id := store.RepoID(commonDir)
	at := time.Date(2026, 10, 1, 12, 0, 0, 0, time.UTC)
	note := model.Object{ID: "obj_long", Type: model.Note, Frame: model.Frame{W: 400, H: 100}, Z: 1, Rev: 1, CreatedBy: model.Actor{Kind: "user"},
		CreatedAt: at, UpdatedAt: at, Props: map[string]any{"markdown": strings.Repeat("a long note. ", 10_000)}}
	format := store.Format
	snap := &store.Snapshot{Format: &format, ID: id, Root: store.CanonicalRoot(commonDir), Revision: 7, Objects: []model.Object{note},
		Repo: &store.RepoRecord{CommonDir: commonDir, Worktrees: []store.WorktreeRecord{}}}
	data, err := snap.Encode()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(boards, "renamed.json"), data, 0o644); err != nil {
		t.Fatal(err)
	}
	own := filepath.Join(boards, id+".json")

	reg := NewRegistry(boards, time.Hour, "")
	reg.Mu.Lock()
	defer reg.Mu.Unlock()
	// Room for board.get, which cuts a note's Markdown to its start, but not for the note's
	// object.get.
	reg.MaxLine = 64 << 10
	_, err = reg.Open(repo)
	requireTooLarge(t, err, "the repository's board found in another file")
	if !strings.Contains(err.Error(), "object.get of obj_long") {
		t.Fatalf("refused for %v, not the note's object.get", err)
	}
	if _, err := os.Lstat(own); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("wrote the board's own file: %v", err)
	}

	reg.MaxLine = 0
	b, err := reg.Open(repo)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reg.Close(b.ID(), nil, nil) }()
	if line, _ := boardGetLine(t, b); line > 64<<10 {
		t.Fatalf("board.get, a %d-byte line, is past the line too", line)
	}
	if b.Revision() != 7 || b.Objects()[note.ID].Props["markdown"] != note.Props["markdown"] {
		t.Fatalf("opened at revision %d with %v, want the note at revision 7", b.Revision(), b.Objects())
	}
	if _, err := os.Stat(own); err != nil {
		t.Errorf("the board's own file isn't written: %v", err)
	}
}
