package store

import (
	"encoding/binary"
	"encoding/json"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
)

// withoutFolder is u with no folder board, its store's.
func withoutFolder(t *testing.T) *unmigrated {
	t.Helper()
	u := newUnmigrated(t, false)
	if err := os.Remove(u.folderFile); err != nil {
		t.Fatal(err)
	}
	u.s = New(u.boards, time.Hour, nil)
	return u
}

// atRevision9 is board, u's repository board as renamedBoard writes it, at revision 9 and its note
// saying what instead of KEEP: a board restored since.
func atRevision9(board []byte, what string) []byte {
	return []byte(strings.Replace(strings.Replace(string(board), `"revision":7`, `"revision":9`, 1), `"KEEP"`, `"`+what+`"`, 1))
}

// notCreated: u's repository board has no file of its own, and isn't loaded.
func notCreated(t *testing.T, u *unmigrated) {
	t.Helper()
	if _, err := os.Lstat(u.repoFile); !errors.Is(err, os.ErrNotExist) {
		t.Errorf("wrote the board's own file: %v", err)
	}
	if u.s.loaded[u.repoID] {
		t.Error("counted the board loaded")
	}
}

// The review of the repository board found in another file stored it at revision 7 in
// renamed.json, holding KEEP, beside a folder board holding an object of KEEP's id: with no folder
// board taken in, a run of conflicts alone, board.open opened the board empty at revision 0, and
// its first write saved NEW alone to its own file at revision 1. A merge that takes nothing in
// opens the board as the other file holds it, written to its own file at its revision, the
// conflict recorded and the folder board left where it is.
func TestARunOfConflictsAloneOpensTheBoardFoundInAnotherFile(t *testing.T) {
	u := newUnmigrated(t, false)
	u.s = New(u.boards, time.Hour, nil)
	folder, err := os.ReadFile(u.folderFile)
	if err != nil {
		t.Fatal(err)
	}
	folder = []byte(strings.Replace(string(folder), `"obj_folder"`, `"obj_repo"`, 1))
	writeFile(t, u.folderFile, folder)
	renamed, board := renamedBoard(t, u, nil)
	l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
	if err != nil {
		t.Fatal(err)
	}
	if got := l.Snapshot; got == nil || got.Revision != 7 || len(got.Objects) != 1 || got.Objects[0].Props["markdown"] != "KEEP" {
		t.Fatalf("loads %+v, want the renamed board's note at revision 7", got)
	}
	if err := l.Commit(); err != nil {
		t.Fatal(err)
	}
	if got := readStored(t, u.s, u.repoID); got.Revision != 7 || len(got.Objects) != 1 || got.Objects[0].Props["markdown"] != "KEEP" {
		t.Errorf("its own file holds %+v, want the renamed board's note at revision 7", got)
	}
	if data, err := os.ReadFile(u.folderFile); err != nil || !slices.Equal(data, folder) {
		t.Errorf("the folder board's file holds %q (%v), want it as it was", data, err)
	}
	if data, err := os.ReadFile(renamed); err != nil || !slices.Equal(data, board) {
		t.Errorf("renamed.json holds %q (%v), want it as it was", data, err)
	}
	data, err := os.ReadFile(u.ledger)
	var ledger struct {
		Runs []struct {
			Repos []struct {
				Legacy []struct{ Board, Status string }
			}
		}
	}
	if err != nil || json.Unmarshal(data, &ledger) != nil || len(ledger.Runs) != 1 || len(ledger.Runs[0].Repos) != 1 ||
		!reflect.DeepEqual(ledger.Runs[0].Repos[0].Legacy, []struct{ Board, Status string }{{u.folderID, "conflict"}}) {
		t.Errorf("ledger %s (%v), want the folder board's conflict", data, err)
	}
}

// The review of the repository board found in another file loaded it at revision 7 from
// renamed.json, then restored revision 9 to the board's own file before the opening committed:
// the commit wrote revision 7 over it. An edit of renamed.json, or a second file holding the board,
// went unseen too. The commit asks the store again that the board is still where the load found
// it, as it was, no file of its own made since, and makes that file only where none is, never over
// one made between that check and its write: refused, every file stays as it was.
func TestABoardRestoredAsItsOpeningCommitsIsNeverWrittenOver(t *testing.T) {
	loading := func(t *testing.T) (*unmigrated, *Load, string, []byte) {
		u := withoutFolder(t)
		renamed, board := renamedBoard(t, u, nil)
		l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
		if err != nil {
			t.Fatal(err)
		}
		return u, l, renamed, board
	}
	// refused: l's commit fails, files as they are now, the board not loaded.
	refused := func(t *testing.T, u *unmigrated, l *Load, files []string, want string) {
		t.Helper()
		kept := contents(t, files)
		if err := l.Commit(); err == nil || !strings.Contains(err.Error(), want) {
			t.Fatalf("%v, want a refusal saying %q", err, want)
		}
		if now := contents(t, files); !reflect.DeepEqual(now, kept) {
			t.Error("changed the store")
		}
		if u.s.loaded[u.repoID] {
			t.Error("counted the board loaded")
		}
	}
	t.Run("revision 9 restored to its own file", func(t *testing.T) {
		u, l, renamed, board := loading(t)
		writeFile(t, u.repoFile, atRevision9(board, "RESTORED"))
		refused(t, u, l, append(u.files(), renamed), "own file was made since")
	})
	t.Run("revision 9 restored to its own file as the commit writes it", func(t *testing.T) {
		u, l, renamed, board := loading(t)
		restored := atRevision9(board, "RESTORED")
		link = func(from, to string) error {
			if to == u.repoFile {
				writeFile(t, u.repoFile, restored)
			}
			return os.Link(from, to)
		}
		t.Cleanup(func() { link = os.Link })
		if err := l.Commit(); err == nil || !strings.Contains(err.Error(), "own file") {
			t.Fatalf("%v, want the restored file kept", err)
		}
		if data, err := os.ReadFile(u.repoFile); err != nil || !slices.Equal(data, restored) {
			t.Errorf("its own file holds %q (%v), want revision 9 as it was restored", data, err)
		}
		if data, err := os.ReadFile(renamed); err != nil || !slices.Equal(data, board) {
			t.Errorf("renamed.json holds %q (%v), want it as it was", data, err)
		}
		if left := temporaries(t, u.boards); len(left) != 0 || u.s.loaded[u.repoID] {
			t.Errorf("left %v, loaded %v", left, u.s.loaded[u.repoID])
		}
	})
	t.Run("renamed.json edited", func(t *testing.T) {
		u, l, renamed, board := loading(t)
		writeFile(t, renamed, []byte(strings.Replace(string(board), `"KEEP"`, `"EDITED"`, 1)))
		refused(t, u, l, append(u.files(), renamed), "changed since the opening read it")
		notCreated(t, u)
	})
	t.Run("a second file holding the board", func(t *testing.T) {
		u, l, renamed, board := loading(t)
		second := filepath.Join(u.boards, "second.json")
		writeFile(t, second, board)
		refused(t, u, l, append(u.files(), renamed, second), "renamed.json and second.json")
		notCreated(t, u)
	})
	t.Run("renamed.json gone", func(t *testing.T) {
		u, l, renamed, _ := loading(t)
		if err := os.Remove(renamed); err != nil {
			t.Fatal(err)
		}
		refused(t, u, l, u.files(), `not in "renamed.json"`)
		notCreated(t, u)
	})
	t.Run("a board made of the folder board alone", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
		if err != nil {
			t.Fatal(err)
		}
		restored := repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":{"markdown":"RESTORED"},"rev":1`), "")
		writeFile(t, u.repoFile, restored)
		refused(t, u, l, u.files(), "own file was made since")
		if got := backups(t, u.boards, u.folderID); len(got) != 0 {
			t.Errorf("backed up %v", got)
		}
	})
}

// The review of the repository board found in another file opened a board at revision 7 from its
// own file, closed it, renamed the file and opened it again in the same easld: it opened empty at
// revision 0, the board counted loaded, and NEW was saved alone to its own file at revision 1. A
// board loaded before is looked for in another file of the store as at its first load: it opens
// as that file holds it, written to its own file, and its folder boards aren't taken in again.
func TestABoardRenamedOnceItClosedOpensAsItWasInTheSameEasld(t *testing.T) {
	u := withoutFolder(t)
	_, board := renamedBoard(t, u, nil)
	renamed := filepath.Join(u.boards, "renamed.json")
	if err := os.Rename(renamed, u.repoFile); err != nil {
		t.Fatal(err)
	}
	opened(t, u.s, u.repoID, u.commonDir)
	if err := os.Rename(u.repoFile, renamed); err != nil {
		t.Fatal(err)
	}
	l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
	if err != nil {
		t.Fatal(err)
	}
	if got := l.Snapshot; got == nil || got.Revision != 7 || len(got.Objects) != 1 || got.Objects[0].Props["markdown"] != "KEEP" {
		t.Fatalf("the same easld loads %+v, want the renamed board's note at revision 7", got)
	}
	if err := l.Commit(); err != nil {
		t.Fatal(err)
	}
	keptAsOwn(t, u, renamed, board)
	t.Run("a board it can't tell is refused there too", func(t *testing.T) {
		again := filepath.Join(u.boards, "again.json")
		if err := os.Rename(u.repoFile, again); err != nil {
			t.Fatal(err)
		}
		files := append(u.files(), renamed, again)
		kept := contents(t, files)
		if _, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt); !holding("again.json and renamed.json")(err) {
			t.Fatalf("%v, want the two files refused", err)
		}
		if now := contents(t, files); !reflect.DeepEqual(now, kept) {
			t.Error("changed the store")
		}
	})
}

// The review of the repository board found in another file stored the board's id in renamed.json
// as another repository's board, with no file of its own: board.open opened it empty. And with a
// file of its own holding another board beside a renamed.json holding it, board.open opened the
// other board, whose id board.get then didn't find. A repository board with no file of its own
// that another file holds otherwise than as the repository's board, and a file of its own holding
// another board, fail the opening, every file as it was.
func TestARepositoryBoardOfAnotherIdentityIsNeverOpened(t *testing.T) {
	otherRepository := func(t *testing.T, u *unmigrated) func(*testing.T, []byte) []byte {
		quoted := func(s string) string {
			data, err := json.Marshal(s)
			if err != nil {
				t.Fatal(err)
			}
			return string(data)
		}
		return func(_ *testing.T, data []byte) []byte {
			return []byte(strings.Replace(string(data), `"commonDir":`+quoted(u.commonDir), `"commonDir":`+quoted(u.elsewhereDir), 1))
		}
	}
	t.Run("its id in another file, another repository's", func(t *testing.T) {
		u := withoutFolder(t)
		renamed, _ := renamedBoard(t, u, otherRepository(t, u))
		refusedAs(t, u, append(u.files(), renamed), holding("renamed.json holds board "+u.repoID+", but not as a repository board of"))
	})
	t.Run("its id in another file, another repository's, a folder board to take in", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		renamed, _ := renamedBoard(t, u, otherRepository(t, u))
		refusedAs(t, u, append(u.files(), renamed), holding("but not as a repository board of"))
	})
	t.Run("its id in another file, no repository's", func(t *testing.T) {
		u := withoutFolder(t)
		renamed, _ := renamedBoard(t, u, func(_ *testing.T, data []byte) []byte {
			text := string(data)
			start := strings.Index(text, `,"repo":`)
			end := strings.Index(text, `,"objects"`)
			return []byte(text[:start] + text[end:])
		})
		refusedAs(t, u, append(u.files(), renamed), holding("but not as a repository board of"))
	})
	t.Run("another board in its own file", func(t *testing.T) {
		u := withoutFolder(t)
		renamed, _ := renamedBoard(t, u, nil)
		writeFile(t, u.repoFile, []byte(strings.Replace(string(repositoryBoardFile(t, u, "", "")), u.repoID, u.elsewhereID, 1)))
		refusedAs(t, u, append(u.files(), renamed), unreadableAt(u.repoFile))
		if _, err := u.s.Read(u.repoID); !unreadableAt(u.repoFile)(err) || !strings.Contains(err.Error(), "holds board "+u.elsewhereID) {
			t.Errorf("Read: %v", err)
		}
	})
}

// The review of the repository board found in another file stored a board there with a stale
// pending run in a backup folder easld can read but not write: board.open was refused, the run
// unremovable, once the board's own file was written. A refused opening leaves the board's own
// file unwritten; once easld can remove the run the board opens, the stale run gone. The removal
// fails as it does in such a folder (EACCES), injected: a mode doesn't stop a test run with the
// privilege to write any folder.
func TestARefusedOpeningLeavesTheBoardFoundInAnotherFileUnwritten(t *testing.T) {
	u := newUnmigrated(t, true)
	// The board the stopped run wrote, renamed: it no longer lists the folder board, so the run is
	// stale; and the folder board gone, nothing to take in.
	if err := os.Remove(u.repoFile); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(u.folderFile); err != nil {
		t.Fatal(err)
	}
	u.s = New(u.boards, time.Hour, nil)
	renamed, board := renamedBoard(t, u, nil)
	denied := true
	remove = func(name string) error {
		if denied && name == u.pending {
			return &fs.PathError{Op: "unlink", Path: name, Err: syscall.EACCES}
		}
		return os.Remove(name)
	}
	t.Cleanup(func() { remove = os.Remove })
	refusedAs(t, u, append(u.files(), renamed), holding("stale migration run", "permission denied"))
	denied = false
	opened(t, u.s, u.repoID, u.commonDir)
	if _, err := os.Lstat(u.pending); !errors.Is(err, os.ErrNotExist) {
		t.Errorf("the stale run is still pending: %v", err)
	}
	keptAsOwn(t, u, renamed, board)
}

// Canonical validation wins over an alternate, even if the alternate sorts first.
// Swift-equivalent spellings are still one board for listings.
func TestTheStoreListsABoardFromItsOwnFileHoweverItIsSpelled(t *testing.T) {
	dir := t.TempDir()
	s := New(dir, time.Hour, nil)
	board := func(id string, notes ...string) []byte {
		snap := &Snapshot{ID: id, Root: dir, Revision: 1}
		for i, n := range notes {
			snap.Objects = append(snap.Objects, adoptedObject(n, model.Note, float64(i), map[string]any{"markdown": n}))
		}
		return encoded(t, snap)
	}
	listed := func() (map[string][]string, map[string][]string) {
		list := map[string][]string{}
		for _, e := range s.List() {
			list[e.ID] = append(list[e.ID], strings.Repeat("o", e.ObjectCount))
		}
		snaps := map[string][]string{}
		for _, snap := range s.Snapshots() {
			for _, o := range snap.Objects {
				snaps[snap.ID] = append(snaps[snap.ID], o.ID)
			}
		}
		return list, snaps
	}
	const id = "brd_00000000000000000001"
	writeFile(t, filepath.Join(dir, "a.json"), board(id, "obj_old"))
	writeFile(t, filepath.Join(dir, id+".json"), inUnicode(withTrailingComma(t, board(id, "obj_new", "obj_newer"), ""), 2, binary.BigEndian, true))
	// Each board's own file sorts after the other file holding it, which a listing reads first.
	composed, decomposed := "brd_\u00e9", "brd_e\u0301"
	writeFile(t, filepath.Join(dir, "0-composed.json"), board(composed, "obj_stale"))
	writeFile(t, filepath.Join(dir, composed+".json"), board(decomposed, "obj_own"))
	writeFile(t, filepath.Join(dir, "0-tilde.json"), board("brd_\u00f1", "obj_stale"))
	writeFile(t, filepath.Join(dir, "brd_n\u0303.json"), board("brd_\u00f1", "obj_own"))
	list, snaps := listed()
	if want := map[string][]string{decomposed: {"o"}, "brd_\u00f1": {"o"}}; !reflect.DeepEqual(list, want) {
		t.Errorf("board.list lists %v, want %v", list, want)
	}
	if want := map[string][]string{decomposed: {"obj_own"}, "brd_\u00f1": {"obj_own"}}; !reflect.DeepEqual(snaps, want) {
		t.Errorf("the closed boards hold %v, want %v", snaps, want)
	}
}

// The review of the repository board found in another file found a standalone board, one with no
// folder board to take in, holding a null among its merged boards opened: closing it wrote [null]
// back as [] and [id, null] as [id]. A board holding one, or anything but a board id there, is a
// board easld can't read, refused whole and left as it is, as the app's [BoardID] decodes none; a
// null list of merged boards is the app's none.
func TestABoardWithANullMergedBoardIsUnreadable(t *testing.T) {
	merged := func(t *testing.T, u *unmigrated, list string) []byte {
		board := string(repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":{"markdown":"repo"},"rev":1`), ""))
		return []byte(strings.Replace(board, `"worktrees":[]`, `"worktrees":[],"merged":`+list, 1))
	}
	for _, list := range []string{`[null]`, `["brd_00000000000000000000",null]`, `[1]`} {
		t.Run(list, func(t *testing.T) {
			u := withoutFolder(t)
			writeFile(t, u.repoFile, merged(t, u, list))
			refusedAs(t, u, u.files(), func(err error) bool {
				return unreadableAt(u.repoFile)(err) && strings.Contains(err.Error(), "repo.merged[")
			})
			if _, err := DecodeSnapshot(merged(t, u, list)); err == nil {
				t.Error("decoded it")
			}
		})
	}
	t.Run("null", func(t *testing.T) {
		u := withoutFolder(t)
		writeFile(t, u.repoFile, merged(t, u, `null`))
		opened(t, u.s, u.repoID, u.commonDir)
		if got := readStored(t, u.s, u.repoID); got.Repo == nil || got.Repo.Merged != nil {
			t.Errorf("the repository board's merged boards are %+v, want none", got.Repo)
		}
	})
}
