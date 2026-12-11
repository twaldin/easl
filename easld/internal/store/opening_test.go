package store

import (
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"math"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
)

// ledgerLegacy is the legacy boards' reports of each run of the ledger at path, the first
// repository's of the run.
func ledgerLegacy(t *testing.T, path string) [][]map[string]any {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var ledger struct {
		Runs []struct {
			Repos []struct {
				Legacy []map[string]any `json:"legacy"`
			} `json:"repos"`
		} `json:"runs"`
	}
	if err := json.Unmarshal(data, &ledger); err != nil {
		t.Fatal(err)
	}
	var runs [][]map[string]any
	for _, run := range ledger.Runs {
		if len(run.Repos) == 0 {
			runs = append(runs, nil)
			continue
		}
		runs = append(runs, run.Repos[0].Legacy)
	}
	return runs
}

// regionOf is the id of the group a merge made of snap's objects; "" for none.
func regionOf(snap *Snapshot) string {
	for _, o := range snap.Objects {
		if o.Type == model.Group {
			return o.ID
		}
	}
	return ""
}

// The review of the repository board a merge writes loaded revision 7, KEEP, from the board's own
// file beside a folder board to take in, then restored revision 9, RESTORED, there before the
// opening committed: the commit wrote revision 8, KEEP and the folder board's note, over it,
// RESTORED lost. The commit writes the board over only the file the load read, those bytes: one
// changed since is left as it is, the opening refused, nothing written or moved, and the next
// opening takes the folder board into the board restored.
func TestAMergeWritesOverOnlyTheRepositoryBoardItRead(t *testing.T) {
	u := newUnmigrated(t, false)
	u.s = New(u.boards, time.Hour, nil)
	u.pending = u.s.pendingPath(u.repoID)
	renamed, board := renamedBoard(t, u, nil)
	if err := os.Rename(renamed, u.repoFile); err != nil {
		t.Fatal(err)
	}
	l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
	if err != nil {
		t.Fatal(err)
	}
	if got := l.Snapshot; got == nil || got.Revision != 8 || len(got.Objects) != 3 {
		t.Fatalf("loads %+v, want KEEP, the folder board's note and its region at revision 8", got)
	}
	writeFile(t, u.repoFile, atRevision9(board, "RESTORED"))
	kept := contents(t, u.files())
	if err := l.Commit(); !holding("own file", "changed since the opening read it")(err) {
		t.Fatalf("%v, want the board restored left as it is", err)
	}
	if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
		t.Error("changed the store")
	}
	if got := backups(t, u.boards, u.folderID); len(got) != 0 || u.s.loaded[u.repoID] {
		t.Errorf("backed up %v, loaded %v", got, u.s.loaded[u.repoID])
	}
	if left := temporaries(t, u.boards); len(left) != 0 {
		t.Errorf("left %v", left)
	}
	u.finished(t, "the folder board taken into the board restored")
	got := readStored(t, u.s, u.repoID)
	if notes := objectIDs(t, u); got.Revision != 10 || !slices.Equal(notes, []string{"obj_folder", "obj_repo"}) || got.Objects[0].Props["markdown"] != "RESTORED" {
		t.Errorf("the board holds %v at revision %d, want RESTORED and the folder board's note at revision 10", got.Objects, got.Revision)
	}
}

// The review of the runs that only back a folder board up, as it is merged already, found the
// board's revision raised with nothing taken in: revision 7 in renamed.json, listing the folder
// board as merged, its folder board restored to the store, was written to its own file at revision
// 8, the run alreadyMerged; at 2^53 the opening was refused, past what a board file holds. A run
// that only backs boards up writes a board found in another file to its own file at the revision
// it has, and leaves a board in its own file as it is.
func TestARunThatOnlyBacksUpKeepsTheBoardsRevision(t *testing.T) {
	for _, revision := range []int{7, lastRevision} {
		for _, own := range []bool{false, true} {
			t.Run(fmt.Sprintf("revision %d, in its own file %v", revision, own), func(t *testing.T) {
				u := newUnmigrated(t, false)
				u.s = New(u.boards, time.Hour, nil)
				file, board := renamedBoard(t, u, func(_ *testing.T, data []byte) []byte {
					text := strings.Replace(string(data), `"revision":7`, `"revision":`+strconv.Itoa(revision), 1)
					return []byte(strings.Replace(text, `"worktrees":[]`, `"worktrees":[],"merged":["`+u.folderID+`"]`, 1))
				})
				if own {
					if err := os.Rename(file, u.repoFile); err != nil {
						t.Fatal(err)
					}
					file = u.repoFile
				}
				u.finished(t, "the folder board backed up alone")
				got := readStored(t, u.s, u.repoID)
				if got.Revision != revision || len(got.Objects) != 1 || got.Objects[0].Props["markdown"] != "KEEP" {
					t.Errorf("the board holds %v at revision %d, want KEEP at revision %d", got.Objects, got.Revision, revision)
				}
				if data, err := os.ReadFile(file); err != nil || !slices.Equal(data, board) {
					t.Errorf("%s holds %s (%v), want it as it was", file, data, err)
				}
				runs := ledgerLegacy(t, u.ledger)
				if len(runs) != 1 || len(runs[0]) != 1 || runs[0][0]["board"] != u.folderID || runs[0][0]["status"] != "alreadyMerged" || runs[0][0]["region"] != nil {
					t.Errorf("ledger %v, want the folder board backed up alone", runs)
				}
			})
		}
	}
}

// The review of the pending run stopped an opening once the repository board was written,
// revision 8 with the folder board taken into a region, as the folder board's file moved, then
// renamed the board's file, as it was, and opened the board again: the run was dropped as stale,
// the folder board backed up as alreadyMerged with no region, and the board written at revision 9.
// A pending run whose board, in the one other file of the store holding it once its own is gone,
// lists every board it took in is the record of its merge: the opening finishes it as it was, its
// region too, and writes the board to its own file at its revision.
func TestARunWhoseBoardIsRenamedOnceWrittenIsFinishedAsItWas(t *testing.T) {
	for _, fresh := range []bool{false, true} {
		t.Run(fmt.Sprintf("finished by a new easld %v", fresh), func(t *testing.T) {
			u := newUnmigrated(t, false)
			renamed, _ := renamedBoard(t, u, nil)
			if err := os.Rename(renamed, u.repoFile); err != nil {
				t.Fatal(err)
			}
			busy := true
			failRename(t, &busy, func(from, _ string) bool { return from == u.folderFile })
			u.s = New(u.boards, time.Hour, nil)
			u.pending = u.s.pendingPath(u.repoID)
			if err := u.commit(); !errors.Is(err, syscall.EBUSY) {
				t.Fatalf("%v, want EBUSY", err)
			}
			written := readStored(t, u.s, u.repoID)
			region := regionOf(written)
			if written.Revision != 8 || region == "" {
				t.Fatalf("the stopped opening wrote revision %d, region %q, want revision 8 and a region", written.Revision, region)
			}
			data, err := os.ReadFile(u.repoFile)
			if err != nil {
				t.Fatal(err)
			}
			busy = false
			if err := os.Rename(u.repoFile, renamed); err != nil {
				t.Fatal(err)
			}
			if fresh {
				u.s = New(u.boards, time.Hour, nil)
			}
			u.finished(t, "the run finished")
			got := readStored(t, u.s, u.repoID)
			if got.Revision != 8 || !reflect.DeepEqual(got.JSON(), written.JSON()) {
				t.Errorf("the board's own file holds %v at revision %d, want the board written at revision 8", got.Objects, got.Revision)
			}
			if now, err := os.ReadFile(renamed); err != nil || !slices.Equal(now, data) {
				t.Errorf("renamed.json holds %s (%v), want it as it was", now, err)
			}
			runs := ledgerLegacy(t, u.ledger)
			if offset, _ := runs[0][0]["offset"].([]any); len(runs[0]) != 1 || runs[0][0]["status"] != "merged" || runs[0][0]["region"] != region || len(offset) != 2 {
				t.Errorf("ledger %v, want the folder board merged into region %s", runs, region)
			}
		})
	}
}

// A board an opening rewrites (its anchors scrubbed, its asks due archived: Load.Rewrite) is
// written once, as its load commits, and counts as loaded only once all the opening writes is
// written: a rewrite that fails leaves the board's file as it was and the board unloaded, so the
// repository its folder is part of takes it in; one easld can't encode fails before anything is
// written.
func TestABoardWhoseRewriteFailsIsntLoaded(t *testing.T) {
	for name, fail := range map[string]func(t *testing.T, u *unmigrated, l *Load) error{
		"its save fails": func(t *testing.T, u *unmigrated, l *Load) error {
			busy := true
			failRename(t, &busy, func(_, to string) bool { return to == u.folderFile })
			return syscall.EBUSY
		},
		"it can't be encoded": func(t *testing.T, u *unmigrated, l *Load) error {
			l.rewrite.Objects[0].Frame.X = math.NaN()
			return nil
		},
	} {
		t.Run(name, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			l, err := u.s.Loading(u.folderID, "", adoptedAt)
			if err != nil {
				t.Fatal(err)
			}
			rewritten := *l.Snapshot
			rewritten.Objects = []model.Object{adoptedObject("obj_folder", model.Note, 0, map[string]any{"markdown": "rewritten"})}
			l.Rewrite(&rewritten)
			want := fail(t, u, l)
			kept := contents(t, u.files())
			if err := l.Commit(); err == nil || want != nil && !errors.Is(err, want) {
				t.Fatalf("%v, want the opening refused", err)
			}
			if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
				t.Error("changed the store")
			}
			if left := temporaries(t, u.boards); len(left) != 0 || u.s.loaded[u.folderID] {
				t.Errorf("left %v, loaded %v", left, u.s.loaded[u.folderID])
			}
			rename = os.Rename
			u.finished(t, "the folder board taken in")
		})
	}
}

// The review of the store's listings promoted a board, closed it, and set its own file's
// repo.merged to [null], the file the promotion read left beside it: board.open refused the
// board, but board.list listed it from that other file, and agent.list its terminals. A board
// whose own file is there but holds no board easld reads as it is listed from no other file, as
// it doesn't open; another file of a board's own name, spelled otherwise, leaves it listed from
// its own.
func TestABoardWhoseOwnFileIsUnreadableIsListedFromNoOtherFile(t *testing.T) {
	const id, other = "brd_00000000000000000001", "brd_00000000000000000002"
	board := func(dir, id string, notes ...string) []byte {
		snap := &Snapshot{ID: id, Root: dir, Revision: 1}
		for i, n := range notes {
			snap.Objects = append(snap.Objects, adoptedObject(n, model.Note, float64(i), map[string]any{"markdown": n}))
		}
		return encoded(t, snap)
	}
	listed := func(s *Store) (map[string]int, map[string]int) {
		list, snaps := map[string]int{}, map[string]int{}
		for _, e := range s.List() {
			list[e.ID] = e.ObjectCount
		}
		for _, snap := range s.Snapshots() {
			snaps[snap.ID] = len(snap.Objects)
		}
		return list, snaps
	}
	for name, own := range map[string]func(dir string) []byte{
		"a null among its merged boards": func(dir string) []byte {
			return []byte(strings.Replace(string(board(dir, id, "obj_own")), `"objects"`, `"repo":{"commonDir":"/repo/.git","worktrees":[],"merged":[null]},"objects"`, 1))
		},
		"cut short":      func(dir string) []byte { return board(dir, id, "obj_own")[:40] },
		"another board":  func(dir string) []byte { return board(dir, other, "obj_other") },
		"no JSON at all": func(string) []byte { return []byte("not a board") },
	} {
		t.Run(name, func(t *testing.T) {
			dir := t.TempDir()
			s := New(dir, time.Hour, nil)
			writeFile(t, filepath.Join(dir, "renamed.json"), board(dir, id, "obj_stale"))
			writeFile(t, filepath.Join(dir, id+".json"), own(dir))
			list, snaps := listed(s)
			if _, ok := list[id]; ok {
				t.Errorf("board.list lists %s from renamed.json", id)
			}
			if _, ok := snaps[id]; ok {
				t.Errorf("the closed boards hold %s from renamed.json", id)
			}
			if name == "another board" && (list[other] != 1 || snaps[other] != 1) {
				t.Errorf("board.list lists %v, the closed boards %v, want the other board from %s.json", list, snaps, id)
			}
			if _, err := s.Read(id); !unreadableAt(s.Path(id))(err) {
				t.Errorf("Read: %v, want the board refused", err)
			}
		})
	}
	t.Run("another spelling of its own file's name unreadable", func(t *testing.T) {
		dir := t.TempDir()
		s := New(dir, time.Hour, nil)
		composed := "brd_\u00e9"
		writeFile(t, filepath.Join(dir, composed+".json"), board(dir, composed, "obj_own", "obj_own2"))
		writeFile(t, filepath.Join(dir, "brd_e\u0301.json"), []byte("not a board"))
		writeFile(t, filepath.Join(dir, "renamed.json"), board(dir, composed, "obj_stale"))
		if list, snaps := listed(s); list[composed] != 2 || snaps[composed] != 2 {
			t.Errorf("board.list lists %v, the closed boards %v, want %s from its own file", list, snaps, composed)
		}
	})
}

// The review of the repository board's own file opened one holding the board's id as another
// repository's board, with no folder board to take in, and its close wrote this repository's
// commonDir over the other's. A repository board's own file of another repository fails the
// opening, left as it is, whether or not a folder board is to be taken in, and in an easld that
// opened the board before.
func TestARepositoryBoardsOwnFileOfAnotherRepositoryIsNeverOpened(t *testing.T) {
	foreign := func(t *testing.T, u *unmigrated) []byte {
		dir, err := json.Marshal(u.commonDir)
		if err != nil {
			t.Fatal(err)
		}
		elsewhere, err := json.Marshal(u.elsewhereDir)
		if err != nil {
			t.Fatal(err)
		}
		return []byte(strings.Replace(string(repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":{"markdown":"repo"},"rev":1`), "")), `"commonDir":`+string(dir), `"commonDir":`+string(elsewhere), 1))
	}
	t.Run("with no folder board to take in", func(t *testing.T) {
		u := withoutFolder(t)
		writeFile(t, u.repoFile, foreign(t, u))
		refusedAs(t, u, u.files(), holding("as a repository board of "+u.elsewhereDir, "not of "+u.commonDir))
	})
	t.Run("with a folder board to take in", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		writeFile(t, u.repoFile, foreign(t, u))
		refusedAs(t, u, u.files(), holding("not repository board "+u.repoID))
	})
	t.Run("in an easld that opened the board before", func(t *testing.T) {
		u := withoutFolder(t)
		writeFile(t, u.repoFile, repositoryBoardFile(t, u, "", ""))
		opened(t, u.s, u.repoID, u.commonDir)
		writeFile(t, u.repoFile, foreign(t, u))
		kept := contents(t, u.files())
		if _, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt); !holding("as a repository board of " + u.elsewhereDir)(err) {
			t.Fatalf("%v, want the board refused", err)
		}
		if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
			t.Error("changed the store")
		}
	})
}

// The review of the board's own file an opening writes traced it linked into the store, then the
// folder board's file moved out of it, the store never synced between: a crash may keep the
// folder board's removal and lose the board that took it in. Nor was the removal of the file the
// board was staged in looked at: one that failed left it beside the board, the opening gone on.
// The store is synced once the board's own file is written, linked or renamed into place, before
// any file leaves it; a store easld can't sync, or a staged file it can't remove, fails the
// opening once the board is written, its run left pending for the next opening to finish, and
// the next start of easld removes the staged file.
func TestABoardsOwnFileIsSyncedBeforeAnyFileLeavesTheStore(t *testing.T) {
	for _, own := range []bool{false, true} {
		t.Run(fmt.Sprintf("in its own file %v", own), func(t *testing.T) {
			u := newUnmigrated(t, false)
			if own {
				renamed, _ := renamedBoard(t, u, nil)
				if err := os.Rename(renamed, u.repoFile); err != nil {
					t.Fatal(err)
				}
			}
			u.s = New(u.boards, time.Hour, nil)
			var steps []string
			link = func(from, to string) error { steps = append(steps, "link "+to); return os.Link(from, to) }
			rename = func(from, to string) error { steps = append(steps, "rename "+to); return os.Rename(from, to) }
			fsync = func(f *os.File) error { steps = append(steps, "sync "+f.Name()); return f.Sync() }
			t.Cleanup(func() { link, rename, fsync = os.Link, os.Rename, (*os.File).Sync })
			opened(t, u.s, u.repoID, u.commonDir)
			written := slices.IndexFunc(steps, func(s string) bool { return s == "link "+u.repoFile || s == "rename "+u.repoFile })
			synced := slices.Index(steps, "sync "+u.boards)
			moved := slices.Index(steps, "link "+filepath.Join(u.boards, BackupFolder, u.folderID+".json"))
			if written < 0 || synced < written || moved < synced {
				t.Errorf("steps %q, want the board written, the store synced, then the folder board moved", steps)
			}
		})
	}
	for name, fail := range map[string]func(u *unmigrated){
		"a staged file it can't remove": func(u *unmigrated) {
			staged := saveTempPrefix(u.repoID + ".json")
			remove = func(name string) error {
				if strings.HasPrefix(filepath.Base(name), staged) {
					return &fs.PathError{Op: "unlink", Path: name, Err: syscall.EACCES}
				}
				return os.Remove(name)
			}
		},
		"a store it can't sync": func(u *unmigrated) {
			fsync = func(f *os.File) error {
				if f.Name() == u.boards {
					return &fs.PathError{Op: "fsync", Path: f.Name(), Err: syscall.EIO}
				}
				return f.Sync()
			}
		},
	} {
		t.Run(name, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			u.pending = u.s.pendingPath(u.repoID)
			t.Cleanup(func() { remove, fsync = os.Remove, (*os.File).Sync })
			fail(u)
			if err := u.commit(); !holding("own file", "is written, but")(err) {
				t.Fatalf("%v, want the opening refused once the board is written", err)
			}
			if u.s.loaded[u.repoID] {
				t.Error("counted the board loaded")
			}
			written := readStored(t, u.s, u.repoID)
			if written.Repo == nil || !slices.Equal(written.Repo.Merged, []string{u.folderID}) {
				t.Fatalf("the board's own file holds %+v, want the folder board taken in", written.Repo)
			}
			if _, err := os.Stat(u.pending); err != nil {
				t.Errorf("the run isn't pending: %v", err)
			}
			if _, err := os.Stat(u.folderFile); err != nil {
				t.Errorf("the folder board left the store: %v", err)
			}
			remove, fsync = os.Remove, (*os.File).Sync
			u.s = New(u.boards, time.Hour, nil)
			if left := temporaries(t, u.boards); len(left) != 0 {
				t.Errorf("the next start left %v", left)
			}
			u.finished(t, "the run finished")
			if got := readStored(t, u.s, u.repoID); !reflect.DeepEqual(got.JSON(), written.JSON()) {
				t.Errorf("finishing the run rewrote the board, now at revision %d", got.Revision)
			}
		})
	}
}
