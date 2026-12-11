package router

import (
	"encoding/json"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/store"
)

// renamedRepository is a repository made under t's temporary folder, and its board as the app may
// write it, at revision 7 holding a note KEEP, in renamed.json in f's store, edited by edit: the
// repository's folder, the board's id, the file and its bytes.
func renamedRepository(t *testing.T, f *fixture, edit func(map[string]any)) (repo, id, renamed string, board []byte) {
	t.Helper()
	repo = filepath.Join(t.TempDir(), "repo")
	if err := os.MkdirAll(repo, 0o755); err != nil {
		t.Fatal(err)
	}
	git(t, repo, "init", "-q", "-b", "main")
	git(t, repo, "commit", "-q", "--allow-empty", "-m", "init")
	commonDir := store.Containing(repo).CommonDir
	id = store.RepoID(commonDir)
	held := map[string]any{"format": store.Format, "id": id, "root": store.CanonicalRoot(commonDir), "revision": 7,
		"repo": map[string]any{"commonDir": commonDir, "worktrees": []any{}},
		"objects": []any{map[string]any{"id": "obj_keep", "type": "note", "frame": map[string]any{"x": 0, "y": 0, "w": 200, "h": 100}, "z": 1, "rev": 4,
			"createdBy": map[string]any{"kind": "user"}, "createdAt": "2026-10-01T12:00:00Z", "updatedAt": "2026-10-01T12:00:00Z",
			"props": map[string]any{"markdown": "KEEP"}}}}
	if edit != nil {
		edit(held)
	}
	board, err := json.Marshal(held)
	if err != nil {
		t.Fatal(err)
	}
	renamed = filepath.Join(f.router.reg.Store.Dir, "renamed.json")
	if err := os.WriteFile(renamed, board, 0o644); err != nil {
		t.Fatal(err)
	}
	return repo, id, renamed, board
}

// keeps: board id, open, holds KEEP at revision 7; a note written to it, and the board closed,
// its own file holds both at revision 8.
func keeps(t *testing.T, f *fixture, id string) {
	t.Helper()
	got := f.result("board.get", map[string]any{"board": id})
	if objects := got["objects"].([]any); got["revision"] != 7.0 || len(objects) != 1 || objects[0].(map[string]any)["id"] != "obj_keep" {
		t.Fatalf("board.get %v, want the renamed board's note at revision 7", got)
	}
	created := idOf(f.result("object.create", map[string]any{"board": id, "type": "note", "props": map[string]any{"markdown": "NEW"},
		"frame": map[string]any{"x": 300.0, "y": 0.0, "w": 200.0, "h": 100.0}}))
	f.result("board.close", map[string]any{"board": id})
	f.router.reg.Flush()
	saved, err := f.router.reg.Store.Read(id)
	if err != nil || saved == nil {
		t.Fatalf("its own file: %v (%v)", saved, err)
	}
	var ids []string
	for _, o := range saved.Objects {
		ids = append(ids, o.ID)
	}
	slices.Sort(ids)
	if want := []string{created, "obj_keep"}; saved.Revision != 8 || !slices.Equal(ids, slices.Sorted(slices.Values(want))) {
		t.Errorf("its own file holds %v at revision %d, want %v at 8", ids, saved.Revision, want)
	}
}

// The review of the repository board found in another file opened a board from its own file at
// revision 7, closed it, renamed the file and opened the board again in the same easld: it opened
// empty at revision 0, and NEW was saved alone at revision 1. The board opens as the other file
// holds it at each opening, and a write goes on from there.
func TestABoardRenamedOnceItClosedReopensWhole(t *testing.T) {
	f := newFixture(t)
	repo, id, renamed, _ := renamedRepository(t, f, nil)
	own := f.router.reg.Store.Path(id)
	if err := os.Rename(renamed, own); err != nil {
		t.Fatal(err)
	}
	f.result("board.open", map[string]any{"root": repo})
	f.result("board.close", map[string]any{"board": id})
	f.router.reg.Flush()
	if err := os.Rename(own, renamed); err != nil {
		t.Fatal(err)
	}
	if got := f.result("board.open", map[string]any{"root": repo})["board"]; got != id {
		t.Fatalf("opened %v, want %s", got, id)
	}
	keeps(t, f, id)
}

// The review of the repository board found in another file stored a folder board holding an
// object of the id of KEEP's, the board in renamed.json: board.open opened it empty at revision 0,
// the folder board reported in conflict. The board opens as the other file holds it.
func TestARepositoryBoardFoundInAnotherFileOpensWholeBesideAConflict(t *testing.T) {
	f := newFixture(t)
	repo, id, _, _ := renamedRepository(t, f, nil)
	sub := filepath.Join(repo, "sub")
	if err := os.MkdirAll(sub, 0o755); err != nil {
		t.Fatal(err)
	}
	folder, err := json.Marshal(map[string]any{"format": store.Format, "id": store.PathID(sub), "root": store.Standardized(sub), "revision": 2,
		"objects": []any{map[string]any{"id": "obj_keep", "type": "note", "frame": map[string]any{"x": 0, "y": 0, "w": 200, "h": 100}, "z": 1, "rev": 1,
			"createdBy": map[string]any{"kind": "user"}, "createdAt": "2026-10-01T12:00:00Z", "updatedAt": "2026-10-01T12:00:00Z",
			"props": map[string]any{"markdown": "FOLDER"}}}})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(f.router.reg.Store.Path(store.PathID(sub)), folder, 0o644); err != nil {
		t.Fatal(err)
	}
	if got := f.result("board.open", map[string]any{"root": repo})["board"]; got != id {
		t.Fatalf("opened %v, want %s", got, id)
	}
	keeps(t, f, id)
}

// The review of the repository board found in another file opened a board another repository's
// board in renamed.json named, empty; and, given a file of its own holding another board, opened
// that board, which board.get then didn't find. Both are refused, every file as it was.
func TestARepositoryBoardOfAnotherIdentityIsUnavailable(t *testing.T) {
	check := func(t *testing.T, f *fixture, repo, want string, files ...string) {
		t.Helper()
		var kept []string
		for _, file := range files {
			data, _ := os.ReadFile(file)
			kept = append(kept, string(data))
		}
		code, message := errorOf(f.call("board.open", map[string]any{"root": repo}))
		if code != "unavailable" || !strings.Contains(message, want) {
			t.Fatalf("board.open answered %s: %s", code, message)
		}
		for i, file := range files {
			if data, _ := os.ReadFile(file); string(data) != kept[i] {
				t.Errorf("%s changed", file)
			}
		}
	}
	t.Run("another repository's in another file", func(t *testing.T) {
		f := newFixture(t)
		repo, id, renamed, _ := renamedRepository(t, f, func(held map[string]any) {
			held["repo"] = map[string]any{"commonDir": "/elsewhere/.git", "worktrees": []any{}}
		})
		check(t, f, repo, "but not as a repository board of", renamed, f.router.reg.Store.Path(id))
	})
	t.Run("another board in its own file", func(t *testing.T) {
		f := newFixture(t)
		repo, id, renamed, board := renamedRepository(t, f, nil)
		own := f.router.reg.Store.Path(id)
		if err := os.WriteFile(own, []byte(strings.Replace(string(board), id, "brd_00000000000000000000", 1)), 0o644); err != nil {
			t.Fatal(err)
		}
		check(t, f, repo, "holds board brd_00000000000000000000", renamed, own)
	})
}
