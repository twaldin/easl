package store

import (
	"cmp"
	"encoding/binary"
	"encoding/json"
	"errors"
	"math"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
)

// lastRevision is the last revision a board file holds exactly, where an int holds it: 2^53, or
// 2^31 - 1 where an int is 32 bits.
const lastRevision = min(1<<53, math.MaxInt)

// noteJSON is a note of id as the app writes one, rest its props and rev and what else it holds.
func noteJSON(t *testing.T, id, rest string) string {
	t.Helper()
	quoted, err := json.Marshal(id)
	if err != nil {
		t.Fatal(err)
	}
	return `{"id":` + string(quoted) + `,"type":"note","frame":{"x":0,"y":0,"w":200,"h":100},"z":1,"createdBy":{"kind":"user"},` +
		`"createdAt":"2026-10-01T12:00:00Z","updatedAt":"2026-10-01T12:00:00Z",` + rest + `}`
}

// repositoryBoardFile is u's repository board as the app may write it, holding objects, top the
// members after them, each with its comma.
func repositoryBoardFile(t *testing.T, u *unmigrated, objects, top string) []byte {
	t.Helper()
	root, err := json.Marshal(CanonicalRoot(u.commonDir))
	if err != nil {
		t.Fatal(err)
	}
	dir, err := json.Marshal(u.commonDir)
	if err != nil {
		t.Fatal(err)
	}
	return []byte(`{"format":3,"id":"` + u.repoID + `","root":` + string(root) + `,"revision":1,"repo":{"commonDir":` + string(dir) +
		`,"worktrees":[]},"objects":[` + objects + `]` + top + `}`)
}

// writeFile writes data to path.
func writeFile(t *testing.T, path string, data []byte) {
	t.Helper()
	if err := os.WriteFile(path, data, 0o644); err != nil {
		t.Fatal(err)
	}
}

// refusedAs: u's opening fails, the files as they were, nothing backed up, the repository board
// not loaded, and the error is what want says.
func refusedAs(t *testing.T, u *unmigrated, files []string, want func(error) bool) {
	t.Helper()
	kept := contents(t, files)
	if err := u.commit(); !want(err) {
		t.Fatalf("%v, not the refusal wanted", err)
	}
	if now := contents(t, files); !reflect.DeepEqual(now, kept) {
		t.Error("changed the store")
	}
	if got := backups(t, u.boards, u.folderID); len(got) != 0 || u.s.loaded[u.repoID] {
		t.Errorf("backed up %v, loaded %v", got, u.s.loaded[u.repoID])
	}
}

// unreadableAt is whether err is the opening refused for the board file at path.
func unreadableAt(path string) func(error) bool {
	return func(err error) bool {
		var unreadable *Unreadable
		return errors.As(err, &unreadable) && unreadable.Path == path
	}
}

// holding is whether err is an error saying each of what.
func holding(what ...string) func(error) bool {
	return func(err error) bool {
		return err != nil && !slices.ContainsFunc(what, func(w string) bool { return !strings.Contains(err.Error(), w) })
	}
}

// objectIDs are the ids of the notes of u's repository board as it is stored, sorted: a region a
// merge made beside them aside.
func objectIDs(t *testing.T, u *unmigrated) []string {
	t.Helper()
	var ids []string
	for _, o := range readStored(t, u.s, u.repoID).Objects {
		if o.Type == model.Note {
			ids = append(ids, o.ID)
		}
	}
	slices.Sort(ids)
	return ids
}

// The review of the folder boards a repository's board takes in found the repository board read
// as Go's decoder reads it, then written over with the boards it took in: its objects named twice,
// its note's first, which the app reads, the empty list after it, which Go's decoder reads, lost
// the note, the only backup the folder board's; a rev of 2^53 + 1 was written 2^53, and
// `"\uD800"` U+FFFD. The repository board a merge writes over is read as the app reads it and as
// easld would write it back, as a folder board is, or the opening fails, every file as it was,
// until it is so: then the same easld takes the folder board in beside what it held.
func TestTheRepositoryBoardIsWrittenOverOnlyAsTheAppReadsIt(t *testing.T) {
	const props = `"props":{"markdown":"repo"}`
	for name, board := range map[string]func(*testing.T, *unmigrated) []byte{
		"its objects named twice, its note's first": func(t *testing.T, u *unmigrated) []byte {
			return repositoryBoardFile(t, u, noteJSON(t, "obj_repo", props+`,"rev":1`), `,"objects":[]`)
		},
		"its note's rev 2^53 + 1": func(t *testing.T, u *unmigrated) []byte {
			return repositoryBoardFile(t, u, noteJSON(t, "obj_repo", props+`,"rev":9007199254740993`), "")
		},
		`its note's markdown escaping "\uD800"`: func(t *testing.T, u *unmigrated) []byte {
			return repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":{"markdown":"re\uD800po"},"rev":1`), "")
		},
		"its revision 2^53 + 1": func(t *testing.T, u *unmigrated) []byte {
			return []byte(strings.Replace(string(repositoryBoardFile(t, u, noteJSON(t, "obj_repo", props+`,"rev":1`), "")), `"revision":1`, `"revision":9007199254740993`, 1))
		},
		"its note's props a list": func(t *testing.T, u *unmigrated) []byte {
			return repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":["KEEP",123],"rev":1`), "")
		},
		"a merged board that isn't a string": func(t *testing.T, u *unmigrated) []byte {
			return []byte(strings.Replace(string(repositoryBoardFile(t, u, noteJSON(t, "obj_repo", props+`,"rev":1`), "")), `"worktrees":[]`, `"worktrees":[],"merged":[7]`, 1))
		},
	} {
		t.Run(name, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			writeFile(t, u.repoFile, board(t, u))
			refusedAs(t, u, u.files(), unreadableAt(u.repoFile))
			writeFile(t, u.repoFile, repositoryBoardFile(t, u, noteJSON(t, "obj_repo", props+`,"rev":1`), ""))
			u.finished(t, name+", then as the app writes it")
			if got := objectIDs(t, u); !slices.Equal(got, []string{"obj_folder", "obj_repo"}) {
				t.Errorf("the repository board holds %v, want its note and the folder board's", got)
			}
		})
	}
}

// The review of the folder boards a repository's board takes in found the board a merge writes
// told by its file's name alone: an unrelated folder's board saved at the repository board's file
// was written over, rooted at the repository and holding the folder board it took in; and a
// repository board saved under another name was left out, a new one made of the folder board alone
// in its place, where the app takes the folder boards into the repository board it finds in the
// store (RepoBoardMigration.run). The board a merge writes is the repository's, of its id and its
// commonDir: its own file's, else the one other file of the store holding it, which the merge
// writes to its own file; a board of another, or one easld can't tell (two such files), fails the
// opening, every file as it was.
func TestAFolderBoardIsTakenIntoItsRepositorysOwnBoard(t *testing.T) {
	const repoNote = `"props":{"markdown":"repo"},"rev":1`
	t.Run("an unrelated board at the repository board's file", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		plain := filepath.Join(filepath.Dir(u.boards), "plain")
		if err := os.MkdirAll(plain, 0o755); err != nil {
			t.Fatal(err)
		}
		other := PathID(Standardized(plain))
		root, err := json.Marshal(Standardized(plain))
		if err != nil {
			t.Fatal(err)
		}
		unrelated := []byte(`{"format":3,"id":"` + other + `","root":` + string(root) + `,"revision":4,"objects":[` + noteJSON(t, "obj_plain", `"props":{"markdown":"plain"},"rev":1`) + `]}`)
		writeFile(t, u.repoFile, unrelated)
		refusedAs(t, u, u.files(), holding(other, "not repository board "+u.repoID))
		ownFile := filepath.Join(u.boards, other+".json")
		if err := os.Rename(u.repoFile, ownFile); err != nil {
			t.Fatal(err)
		}
		u.finished(t, "the unrelated board in its own file")
		if data, err := os.ReadFile(ownFile); err != nil || string(data) != string(unrelated) {
			t.Errorf("the unrelated board's file holds %s (%v)", data, err)
		}
		if got := objectIDs(t, u); !slices.Equal(got, []string{"obj_folder"}) {
			t.Errorf("the repository board holds %v", got)
		}
	})
	t.Run("the repository board saved under another name", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		renamed := filepath.Join(u.boards, "renamed-repo.json")
		board := repositoryBoardFile(t, u, noteJSON(t, "obj_repo", repoNote), "")
		writeFile(t, renamed, board)
		u.finished(t, "renamed")
		if got := objectIDs(t, u); !slices.Equal(got, []string{"obj_folder", "obj_repo"}) {
			t.Errorf("the repository board holds %v, want its note and the folder board's", got)
		}
		if data, err := os.ReadFile(renamed); err != nil || string(data) != string(board) {
			t.Errorf("the renamed file holds %s (%v), want it as it was", data, err)
		}
	})
	t.Run("the repository board saved under another name, listing the folder board as merged", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		board := []byte(strings.Replace(string(repositoryBoardFile(t, u, noteJSON(t, "obj_repo", repoNote), "")), `"worktrees":[]`, `"worktrees":[],"merged":["`+u.folderID+`"]`, 1))
		writeFile(t, filepath.Join(u.boards, "renamed-repo.json"), board)
		u.finished(t, "renamed, the folder board backed up alone")
		// Nothing taken in, the board is written to its own file at the revision it had.
		got := readStored(t, u.s, u.repoID)
		if len(got.Objects) != 1 || got.Objects[0].ID != "obj_repo" || got.Revision != 1 {
			t.Errorf("the repository board holds %+v at revision %d, want its note at revision 1", got.Objects, got.Revision)
		}
	})
	t.Run("the repository board in two other files", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		first, second := filepath.Join(u.boards, "renamed-a.json"), filepath.Join(u.boards, "renamed-b.json")
		writeFile(t, first, repositoryBoardFile(t, u, noteJSON(t, "obj_repo", repoNote), ""))
		writeFile(t, second, repositoryBoardFile(t, u, noteJSON(t, "obj_other", repoNote), ""))
		refusedAs(t, u, append(u.files(), first, second), holding("renamed-a.json and renamed-b.json"))
		if err := os.Remove(second); err != nil {
			t.Fatal(err)
		}
		u.finished(t, "one left")
		if got := objectIDs(t, u); !slices.Equal(got, []string{"obj_folder", "obj_repo"}) {
			t.Errorf("the repository board holds %v", got)
		}
	})
	t.Run("another repository's board at the repository board's file", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		board := []byte(strings.Replace(string(repositoryBoardFile(t, u, noteJSON(t, "obj_repo", repoNote), "")), u.commonDir, u.elsewhereDir, 1))
		writeFile(t, u.repoFile, board)
		refusedAs(t, u, u.files(), holding("not repository board "+u.repoID))
	})
}

// The review of the folder boards a repository's board takes in found the store's folder boards
// read once, at the first opening, and trusted for as long as easld ran: a second file made holding
// a folder board since, after another repository's board opened, went unseen, one file taken in and
// the ledger written, and the next easld backed the other up as merged, its text never taken in;
// and a folder board moved back to its own file after an opening refused it in the repository
// board's was never taken in by that easld. Each opening reads the store anew, and the commit asks
// again that each board it moves is in the one file it read, that file as it read it.
func TestAFolderBoardIsLookedForAnewAtEachOpening(t *testing.T) {
	copyOf := func(t *testing.T, u *unmigrated, markdown string) string {
		t.Helper()
		data, err := os.ReadFile(u.folderFile)
		if err != nil {
			t.Fatal(err)
		}
		copied := filepath.Join(u.boards, "copy.json")
		writeFile(t, copied, []byte(strings.Replace(string(data), `"markdown":"folder"`, `"markdown":"`+markdown+`"`, 1)))
		return copied
	}
	t.Run("a copy made once another repository's board opened", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		opened(t, u.s, u.elsewhereID, u.elsewhereDir)
		data, err := os.ReadFile(u.folderFile)
		if err != nil {
			t.Fatal(err)
		}
		copied := copyOf(t, u, "copied")
		refusedAs(t, u, append(u.files(), copied), holding("copy.json"))
		if err := os.Remove(copied); err != nil {
			t.Fatal(err)
		}
		u.finished(t, "the copy gone")
		if got := backups(t, u.boards, u.folderID); got[u.folderID+".json"] != string(data) {
			t.Errorf("backups %q, want the folder board's file", got)
		}
	})
	t.Run("moved back from the repository board's file, in the same easld", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		if err := os.Rename(u.folderFile, u.repoFile); err != nil {
			t.Fatal(err)
		}
		refusedAs(t, u, u.files(), holding("the repository board's own file"))
		if err := os.Rename(u.repoFile, u.folderFile); err != nil {
			t.Fatal(err)
		}
		u.finished(t, "back in its own file")
		if got := objectIDs(t, u); !slices.Equal(got, []string{"obj_folder"}) {
			t.Errorf("the repository board holds %v", got)
		}
	})
	t.Run("a copy made as the opening commits", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
		if err != nil {
			t.Fatal(err)
		}
		copied := copyOf(t, u, "copied")
		files := append(u.files(), copied)
		kept := contents(t, files)
		if err := l.Commit(); err == nil || !strings.Contains(err.Error(), "copy.json") {
			t.Fatalf("%v, want the commit refused for the folder board in two files", err)
		}
		if now := contents(t, files); !reflect.DeepEqual(now, kept) {
			t.Error("changed the store")
		}
		if err := os.Remove(copied); err != nil {
			t.Fatal(err)
		}
		u.finished(t, "the copy gone")
	})
	t.Run("the file rewritten as the opening commits", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
		if err != nil {
			t.Fatal(err)
		}
		data, err := os.ReadFile(u.folderFile)
		if err != nil {
			t.Fatal(err)
		}
		writeFile(t, u.folderFile, []byte(strings.Replace(string(data), `"markdown":"folder"`, `"markdown":"rewritten"`, 1)))
		kept := contents(t, u.files())
		if err := l.Commit(); err == nil {
			t.Fatal("committed a run whose folder board's file changed since it was read")
		}
		if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
			t.Error("changed the store")
		}
		u.finished(t, "read anew")
		if got := readStored(t, u.s, u.repoID); len(got.Objects) != 1 || got.Objects[0].Props["markdown"] != "rewritten" {
			t.Errorf("the repository board holds %+v, want the folder board as rewritten", got.Objects)
		}
	})
}

// The review of the folder boards a repository's board takes in took one in at a revision an int
// doesn't hold one past (2^31 - 1, where an int is 32 bits), the board written at -2^31, and at
// 2^53, which a double holds no whole number past, the board written at 2^53 again. A merge that
// would write the board at a revision a board file doesn't hold exactly fails the opening, every
// file as it was; one a revision below it writes the board at it.
func TestAFolderBoardIsTakenInOnlyAtARevisionABoardFileHolds(t *testing.T) {
	at := func(t *testing.T, u *unmigrated, revision int) []byte {
		return []byte(strings.Replace(string(folderBoard(t, u, noteProps, "")), `"revision":1`, `"revision":`+strconv.Itoa(revision), 1))
	}
	t.Run("the folder board's", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		asFolderBoard(t, u, at(t, u, lastRevision))
		refusedAs(t, u, u.files(), holding("revision"))
		asFolderBoard(t, u, at(t, u, lastRevision-1))
		u.finished(t, "a revision below")
		if got := readStored(t, u.s, u.repoID); got.Revision != lastRevision {
			t.Errorf("the repository board is at revision %d, want %d", got.Revision, lastRevision)
		}
	})
	t.Run("the repository board's", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		board := string(repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":{"markdown":"repo"},"rev":1`), ""))
		writeFile(t, u.repoFile, []byte(strings.Replace(board, `"revision":1`, `"revision":`+strconv.Itoa(lastRevision), 1)))
		refusedAs(t, u, u.files(), holding("revision"))
	})
}

// renamedBoard writes u's repository board as the app may write it, a note KEEP on it at revision
// 7, spelled by spell (as it is when nil), to renamed.json in the store; the file and its bytes.
func renamedBoard(t *testing.T, u *unmigrated, spell func(*testing.T, []byte) []byte) (string, []byte) {
	t.Helper()
	board := []byte(strings.Replace(string(repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":{"markdown":"KEEP"},"rev":4`), "")), `"revision":1`, `"revision":7`, 1))
	if spell != nil {
		board = spell(t, board)
	}
	renamed := filepath.Join(u.boards, "renamed.json")
	writeFile(t, renamed, board)
	return renamed, board
}

// keptAsOwn: u's repository board, renamed's (renamedBoard), is in its own file now, at its
// revision, and the next easld opens that; renamed as it was, and no ledger written.
func keptAsOwn(t *testing.T, u *unmigrated, renamed string, board []byte) {
	t.Helper()
	again := New(u.boards, time.Hour, nil)
	l, err := again.Loading(u.repoID, u.commonDir, adoptedAt)
	if err != nil {
		t.Fatal(err)
	}
	if got := l.Snapshot; got == nil || got.Revision != 7 || len(got.Objects) != 1 || got.Objects[0].Props["markdown"] != "KEEP" {
		t.Errorf("the next easld opens %+v, want the renamed board's note at revision 7", got)
	}
	if data, err := os.ReadFile(renamed); err != nil || !slices.Equal(data, board) {
		t.Errorf("renamed.json holds %q (%v), want it as it was", data, err)
	}
	if _, err := os.Lstat(u.ledger); !errors.Is(err, os.ErrNotExist) {
		t.Errorf("wrote a ledger: %v", err)
	}
}

// The review of the repository board a merge writes found the board in another file of the store
// looked for only with a folder board to take in: with none, a repository board saved under
// another name opened empty, and its first write made a new board of its own file at revision 1,
// the board left behind in the other file. With no file of its own, a repository board opens as
// the one other file holding it holds it, read as the app reads it, and is written to its own
// file as it opens, at its revision, the other file left as it is; so in a store the app hasn't
// migrated, which takes no folder board in. The next easld opens its own file.
func TestARepositoryBoardInAnotherFileOpensWithNoBoardToTakeIn(t *testing.T) {
	for name, spell := range map[string]func(*testing.T, []byte) []byte{
		"as easld writes it": nil,
		"in UTF-16 little-endian after its byte order mark": func(_ *testing.T, data []byte) []byte {
			return inUnicode(data, 2, binary.LittleEndian, true)
		},
		"with a comma after the last of its objects, UTF-8 with its byte order mark": func(t *testing.T, data []byte) []byte {
			return withBOM(withTrailingComma(t, data, "objects"))
		},
	} {
		t.Run(name, func(t *testing.T) {
			u := newUnmigrated(t, false)
			if err := os.Remove(u.folderFile); err != nil {
				t.Fatal(err)
			}
			u.s = New(u.boards, time.Hour, nil)
			renamed, board := renamedBoard(t, u, spell)
			l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
			if err != nil {
				t.Fatal(err)
			}
			if got := l.Snapshot; got == nil || got.Revision != 7 || len(got.Objects) != 1 || got.Objects[0].Props["markdown"] != "KEEP" {
				t.Fatalf("loads %+v, want the renamed board's note at revision 7", got)
			}
			if _, err := os.Stat(u.repoFile); !errors.Is(err, os.ErrNotExist) {
				t.Errorf("wrote the board's own file before it opened: %v", err)
			}
			if err := l.Commit(); err != nil {
				t.Fatal(err)
			}
			keptAsOwn(t, u, renamed, board)
		})
	}
	t.Run("in a store the app hasn't migrated, its folder board left to the app", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		stored(t, u.boards, u.snapshot)
		renamed, board := renamedBoard(t, u, nil)
		folder := contents(t, []string{u.folderFile, u.legacyFile})
		opened(t, u.s, u.repoID, u.commonDir)
		keptAsOwn(t, u, renamed, board)
		if now := contents(t, []string{u.folderFile, u.legacyFile}); !reflect.DeepEqual(now, folder) {
			t.Error("moved the folder board or the legacy board")
		}
	})
}

// The review of the repository board a merge writes found a file of the store naming its id
// twice, whose board easld can't tell, let a repository board with no file of its own open empty
// when no folder board was to be taken in, beside the board that file, or another, may hold. With
// no file of its own, a repository board easld can't tell (a file it can't tell, two files
// holding it), or can't read as the app does or holding another board, isn't opened, nor a new
// one in its place, every file as it was, until it can; with a file of its own, it opens from
// that, whatever another file holds.
func TestARepositoryBoardItCantTellIsNeverOpenedNewInItsPlace(t *testing.T) {
	// noFolder is u with no folder board, its store's.
	noFolder := func(t *testing.T) *unmigrated {
		u := newUnmigrated(t, false)
		if err := os.Remove(u.folderFile); err != nil {
			t.Fatal(err)
		}
		u.s = New(u.boards, time.Hour, nil)
		return u
	}
	// unclear writes bad.json, a board naming its id twice.
	unclear := func(t *testing.T, u *unmigrated) string {
		bad := filepath.Join(u.boards, "bad.json")
		writeFile(t, bad, withMember(repositoryBoardFile(t, u, "", ""), `"id":"`+u.repoID+`"`, true))
		return bad
	}
	t.Run("a file naming its id twice, the board in another file", func(t *testing.T) {
		u := noFolder(t)
		renamed, board := renamedBoard(t, u, nil)
		bad := unclear(t, u)
		refusedAs(t, u, append(u.files(), renamed, bad), holding("can't tell whether bad.json"))
		if err := os.Remove(bad); err != nil {
			t.Fatal(err)
		}
		opened(t, u.s, u.repoID, u.commonDir)
		keptAsOwn(t, u, renamed, board)
	})
	t.Run("a file naming its id twice, the board nowhere else", func(t *testing.T) {
		u := noFolder(t)
		bad := unclear(t, u)
		refusedAs(t, u, append(u.files(), bad), holding("can't tell whether bad.json"))
		if err := os.Remove(bad); err != nil {
			t.Fatal(err)
		}
		l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
		if err != nil || l.Snapshot != nil {
			t.Fatalf("loads %+v (%v), want a new board", l, err)
		}
	})
	t.Run("the board in two other files", func(t *testing.T) {
		u := noFolder(t)
		first, second := filepath.Join(u.boards, "renamed-a.json"), filepath.Join(u.boards, "renamed-b.json")
		writeFile(t, first, repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":{"markdown":"a"},"rev":1`), ""))
		writeFile(t, second, repositoryBoardFile(t, u, noteJSON(t, "obj_other", `"props":{"markdown":"b"},"rev":1`), ""))
		refusedAs(t, u, append(u.files(), first, second), holding("renamed-a.json and renamed-b.json"))
	})
	t.Run("another board of the repository in the other file", func(t *testing.T) {
		u := noFolder(t)
		renamed, _ := renamedBoard(t, u, func(_ *testing.T, data []byte) []byte {
			return []byte(strings.Replace(string(data), u.repoID, u.elsewhereID, 1))
		})
		refusedAs(t, u, append(u.files(), renamed), holding("not repository board "+u.repoID))
	})
	t.Run("a board in the other file the app doesn't decode", func(t *testing.T) {
		u := noFolder(t)
		renamed, _ := renamedBoard(t, u, func(_ *testing.T, data []byte) []byte {
			return []byte(strings.Replace(string(data), `"worktrees":[]`, `"worktrees":[],"merged":[null]`, 1))
		})
		refusedAs(t, u, append(u.files(), renamed), unreadableAt(renamed))
	})
	t.Run("with a file of its own beside a file naming its id twice", func(t *testing.T) {
		u := noFolder(t)
		own := repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":{"markdown":"repo"},"rev":1`), "")
		writeFile(t, u.repoFile, own)
		unclear(t, u)
		opened(t, u.s, u.repoID, u.commonDir)
		if data, err := os.ReadFile(u.repoFile); err != nil || !slices.Equal(data, own) {
			t.Errorf("its own file holds %s (%v), want it as it was", data, err)
		}
		if got := objectIDs(t, u); !slices.Equal(got, []string{"obj_repo"}) {
			t.Errorf("the repository board holds %v", got)
		}
	})
}

// The review of the repository board a merge writes found it read as its file's bytes alone,
// where a folder board is read as the app reads it: a repository board in UTF-16, after a byte
// order mark or with a comma after its last member or element, as the app reads it, failed the
// opening, every file as it was, and the folder board was never taken in. The repository board is
// read as a folder board is, in its encoding and with such commas, its own file and another
// holding it alike, and takes the folder board in beside what it held.
func TestTheRepositoryBoardIsReadInItsEncodingAsAFolderBoardIs(t *testing.T) {
	spellings := map[string]func(*testing.T, []byte) []byte{
		"UTF-8 with its byte order mark":             func(_ *testing.T, data []byte) []byte { return withBOM(data) },
		"with a comma after its last member":         func(t *testing.T, data []byte) []byte { return withTrailingComma(t, data, "") },
		"with a comma after the last of its objects": func(t *testing.T, data []byte) []byte { return withTrailingComma(t, data, "objects") },
		"UTF-16 little-endian, its byte order mark": func(_ *testing.T, data []byte) []byte {
			return inUnicode(data, 2, binary.LittleEndian, true)
		},
		"UTF-16 big-endian": func(_ *testing.T, data []byte) []byte { return inUnicode(data, 2, binary.BigEndian, false) },
		"with a comma after its last member, in UTF-32 big-endian after its byte order mark": func(t *testing.T, data []byte) []byte {
			return inUnicode(withTrailingComma(t, data, ""), 4, binary.BigEndian, true)
		},
	}
	for name, spell := range spellings {
		for _, file := range []string{"", "renamed-repo.json"} {
			t.Run(name+", in "+cmp.Or(file, "its own file"), func(t *testing.T) {
				u := newUnmigrated(t, false)
				u.s = New(u.boards, time.Hour, nil)
				path := u.repoFile
				if file != "" {
					path = filepath.Join(u.boards, file)
				}
				writeFile(t, path, spell(t, repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":{"markdown":"repo"},"rev":1`), "")))
				u.finished(t, name)
				if got := objectIDs(t, u); !slices.Equal(got, []string{"obj_folder", "obj_repo"}) {
					t.Errorf("the repository board holds %v, want its note and the folder board's", got)
				}
			})
		}
	}
}

// The review of the repository board a merge writes found a null among its merged boards read as
// none: the board, written over with the folder board it took in, no longer held it, where the
// app's [BoardID] decodes no null. A repository board holding one, alone or after a board id, is
// refused as one holding a number there is, every file as it was; a null list of merged boards is
// the app's none, and the board takes the folder board in.
func TestANullMergedBoardIsRefusedAndANullListIsNone(t *testing.T) {
	merged := func(t *testing.T, u *unmigrated, list string) []byte {
		board := string(repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":{"markdown":"repo"},"rev":1`), ""))
		return []byte(strings.Replace(board, `"worktrees":[]`, `"worktrees":[],"merged":`+list, 1))
	}
	for _, list := range []string{`[null]`, `["brd_00000000000000000000",null]`} {
		t.Run(list, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			writeFile(t, u.repoFile, merged(t, u, list))
			refusedAs(t, u, u.files(), func(err error) bool {
				return unreadableAt(u.repoFile)(err) && strings.Contains(err.Error(), "repo.merged[")
			})
		})
	}
	t.Run("null", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		writeFile(t, u.repoFile, merged(t, u, `null`))
		u.finished(t, "a null list")
		if got := readStored(t, u.s, u.repoID); got.Repo == nil || !slices.Equal(got.Repo.Merged, []string{u.folderID}) {
			t.Errorf("the repository board's merged boards are %+v, want the folder board", got.Repo)
		}
	})
}

// The review of the repository board a merge writes found a board listed twice once its file was
// written to its own and it closed: board.list read each file, the board's own and the other one
// it was found in, still in the store. The store lists each board once, ids one as Swift's `==`
// holds them, from its own file when that holds it, else the first by name that does.
func TestTheStoreListsEachBoardOnceFromItsOwnFile(t *testing.T) {
	dir := t.TempDir()
	s := New(dir, time.Hour, nil)
	board := func(id string, notes ...string) *Snapshot {
		snap := &Snapshot{ID: id, Root: dir, Revision: 1}
		for i, n := range notes {
			snap.Objects = append(snap.Objects, adoptedObject(n, model.Note, float64(i), map[string]any{"markdown": n}))
		}
		return snap
	}
	file := func(name string, snap *Snapshot) {
		writeFile(t, filepath.Join(dir, name), encoded(t, snap))
	}
	const id = "brd_00000000000000000001"
	listed := func() map[string]int {
		counts := map[string]int{}
		for _, e := range s.List() {
			if _, twice := counts[e.ID]; twice {
				t.Errorf("listed %s twice", e.ID)
			}
			counts[e.ID] = e.ObjectCount
		}
		snaps := map[string]int{}
		for _, snap := range s.Snapshots() {
			snaps[snap.ID] = len(snap.Objects)
		}
		if !reflect.DeepEqual(snaps, counts) {
			t.Errorf("snapshots %v, list %v", snaps, counts)
		}
		return counts
	}
	file("a-renamed.json", board(id, "obj_old"))
	file(id+".json", board(id, "obj_a", "obj_b", "obj_c"))
	file("z-renamed.json", board(id, "obj_older"))
	// Two spellings of one id, é composed and not: Swift holds them one.
	file("brd_\u00e9.json", board("brd_\u00e9", "obj_x", "obj_y"))
	file("e.json", board("brd_e\u0301", "obj_z"))
	if got, want := listed(), map[string]int{id: 3, "brd_\u00e9": 2}; !reflect.DeepEqual(got, want) {
		t.Errorf("listed %v, want %v", got, want)
	}
	if err := os.Remove(filepath.Join(dir, id+".json")); err != nil {
		t.Fatal(err)
	}
	if got := listed()[id]; got != 1 {
		t.Errorf("with no file of its own, listed with %d objects, want the first file's 1", got)
	}
}
