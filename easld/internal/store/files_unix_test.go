//go:build unix

package store

import (
	"bytes"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
)

// The review of the folder boards a repository's board takes in watched the file a board file in
// the store links to: the repository board's opening opened and read it, as it read every board
// file in the store through any link before it told a link from a file, and a FIFO there would
// hold the opening until something wrote to it. The store's board files are opened only when they
// are regular files, never through a symbolic link: a FIFO, or a link to one, holds no opening,
// is never opened and is no board easld takes in. As the app reads through a link, easld can't
// tell such a file from a legacy per-branch board: with no ledger, it leaves the store to the
// app, as it does one that holds a legacy board.
func TestTheStoresScanOpensOnlyRegularFiles(t *testing.T) {
	for _, ledger := range []bool{true, false} {
		t.Run(fmt.Sprintf("a ledger %v", ledger), func(t *testing.T) {
			dir := t.TempDir()
			repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
			commonDir := repository(t, repo)
			repoID, folderID := RepoID(commonDir), PathID(repo)
			stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(repo), Revision: 1,
				Objects: []model.Object{adoptedObject("obj_kept", model.Note, 0, map[string]any{"markdown": "kept"})}})
			if ledger {
				if err := os.MkdirAll(filepath.Join(boards, BackupFolder), 0o755); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(filepath.Join(boards, BackupFolder, LedgerFile), []byte(earlierRun), 0o644); err != nil {
					t.Fatal(err)
				}
			}
			fifo, behind, linked := filepath.Join(boards, "fifo.json"), filepath.Join(dir, "behind.json"), filepath.Join(boards, "linked.json")
			for _, path := range []string{fifo, behind} {
				if err := syscall.Mkfifo(path, 0o644); err != nil {
					t.Fatal(err)
				}
			}
			if err := os.Symlink(behind, linked); err != nil {
				t.Fatal(err)
			}
			s := New(boards, time.Hour, nil)
			done := make(chan error, 1)
			go func() {
				l, err := s.Loading(repoID, commonDir, adoptedAt)
				if err == nil {
					err = l.Commit()
				}
				done <- err
			}()
			select {
			case err := <-done:
				if err != nil {
					t.Fatal(err)
				}
			case <-time.After(10 * time.Second):
				// Let the opening go: each FIFO is opened for writing, and closed, until it returns.
				for waiting := true; waiting; {
					for _, path := range []string{fifo, behind} {
						if f, err := os.OpenFile(path, os.O_WRONLY|syscall.O_NONBLOCK, 0); err == nil {
							f.Close()
						}
					}
					select {
					case <-done:
						waiting = false
					case <-time.After(10 * time.Millisecond):
					}
				}
				t.Fatal("the opening waited on a FIFO in the store")
			}
			// Nothing has either FIFO open to read: opened for writing without waiting, it finds no
			// reader.
			for _, path := range []string{fifo, behind} {
				f, err := os.OpenFile(path, os.O_WRONLY|syscall.O_NONBLOCK, 0)
				if err == nil {
					f.Close()
				}
				if !errors.Is(err, syscall.ENXIO) {
					t.Errorf("%s has a reader (%v)", path, err)
				}
			}
			if info, err := os.Lstat(fifo); err != nil || info.Mode().Type() != fs.ModeNamedPipe {
				t.Errorf("the FIFO is now %v (%v)", info, err)
			}
			if got, err := os.Readlink(linked); err != nil || got != behind {
				t.Errorf("the link is now %q (%v)", got, err)
			}
			_, err := os.Stat(filepath.Join(boards, folderID+".json"))
			if ledger {
				if got := readStored(t, s, repoID); got.Repo == nil || !slices.Equal(got.Repo.Merged, []string{folderID}) {
					t.Errorf("the folder board wasn't taken in: %+v", got.Repo)
				}
				if !os.IsNotExist(err) {
					t.Errorf("the folder board's file is still in the store: %v", err)
				}
				return
			}
			if got, readErr := s.Read(repoID); err != nil || got != nil || readErr != nil {
				t.Errorf("the folder board was taken in into %v (%v, %v)", got, err, readErr)
			}
			if _, err := os.Lstat(filepath.Join(boards, BackupFolder, LedgerFile)); !os.IsNotExist(err) {
				t.Errorf("wrote a ledger: %v", err)
			}
		})
	}
}

// The review of the folder boards a repository's board takes in found the repository board's own
// file a FIFO: opening the board waited for a writer, however carefully the scan of the store
// passed over one. A board file is read only if it is a regular file (readBoardFile), a symbolic
// link to a regular file still followed as it always was: a FIFO, or a link to one, fails the
// opening as a board easld can't read, and is neither waited on nor listed.
func TestTheRepositoryBoardsOwnFileIsReadOnlyIfItIsARegularFile(t *testing.T) {
	for _, kind := range []string{"a FIFO", "a symbolic link to a FIFO", "a symbolic link to a board"} {
		t.Run(kind, func(t *testing.T) {
			dir := t.TempDir()
			repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
			commonDir := repository(t, repo)
			repoID := RepoID(commonDir)
			file, behind := filepath.Join(boards, repoID+".json"), filepath.Join(dir, "behind.json")
			if err := os.MkdirAll(boards, 0o755); err != nil {
				t.Fatal(err)
			}
			switch kind {
			case "a FIFO":
				if err := syscall.Mkfifo(file, 0o644); err != nil {
					t.Fatal(err)
				}
			case "a symbolic link to a FIFO":
				if err := syscall.Mkfifo(behind, 0o644); err != nil {
					t.Fatal(err)
				}
				if err := os.Symlink(behind, file); err != nil {
					t.Fatal(err)
				}
			default:
				stored(t, dir, &Snapshot{ID: repoID, Root: CanonicalRoot(commonDir), Revision: 3})
				if err := os.Rename(filepath.Join(dir, repoID+".json"), behind); err != nil {
					t.Fatal(err)
				}
				if err := os.Symlink(behind, file); err != nil {
					t.Fatal(err)
				}
			}
			s := New(boards, time.Hour, nil)
			type result struct {
				snap *Snapshot
				err  error
			}
			done := make(chan result, 1)
			go func() {
				l, err := s.Loading(repoID, commonDir, adoptedAt)
				if err != nil {
					done <- result{nil, err}
					return
				}
				s.List()
				s.Snapshots()
				done <- result{l.Snapshot, l.Commit()}
			}()
			var got result
			select {
			case got = <-done:
			case <-time.After(10 * time.Second):
				// Let the opening go: each FIFO is opened for writing, and closed, until it returns.
				for waiting := true; waiting; {
					for _, path := range []string{file, behind} {
						if f, err := os.OpenFile(path, os.O_WRONLY|syscall.O_NONBLOCK, 0); err == nil {
							f.Close()
						}
					}
					select {
					case <-done:
						waiting = false
					case <-time.After(10 * time.Millisecond):
					}
				}
				t.Fatal("the opening waited on a FIFO")
			}
			if kind == "a symbolic link to a board" {
				if got.err != nil || got.snap == nil || got.snap.Revision != 3 {
					t.Errorf("the board behind the link opened as %+v (%v)", got.snap, got.err)
				}
				return
			}
			var unreadable *Unreadable
			if !errors.As(got.err, &unreadable) || !errors.Is(unreadable.Err, errNotRegular) {
				t.Errorf("opened as %+v (%v), want a board easld can't read", got.snap, got.err)
			}
		})
	}
}

// A crash between writing a save's temporary file and renaming it leaves the file behind;
// opening the store removes such files and nothing else. Saves leave board files 0666 less the
// umask, as Foundation's atomic write does.
func TestStoreFilesAsTheAppLeavesThem(t *testing.T) {
	dir := t.TempDir()
	names := map[string]bool{"." + savedID + ".json.tmp-0a1b2c3d4e5f": false, savedID + ".json": true, "." + savedID + ".json": true,
		"notes.json.tmp-1": true, ".DS_Store": true}
	for name := range names {
		if err := os.WriteFile(filepath.Join(dir, name), []byte("{}"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	old := syscall.Umask(0o022)
	defer syscall.Umask(old)
	s := New(dir, time.Hour, &sync.Mutex{})
	for name, kept := range names {
		if _, err := os.Stat(filepath.Join(dir, name)); (err == nil) != kept {
			t.Errorf("%s: kept %v, want %v", name, err == nil, kept)
		}
	}
	if err := s.Write(&Snapshot{ID: "brd_y", Root: "/y", Revision: 1}); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(s.Path("brd_y"))
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode().Perm() != 0o644 {
		t.Fatalf("board file mode %v", info.Mode())
	}
}

func TestRoutesDoNotWaitForFIFO(t *testing.T) {
	s := saveRoutes(t.TempDir(), []byte("a routing"))
	path := s.routesPath(routedBoard)
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if err := syscall.Mkfifo(path, 0o600); err != nil {
		t.Fatal(err)
	}
	checkRoutesRead(t, s, nil)
}

func TestOpenRewritesOnlyUnchangedCanonicalSymlink(t *testing.T) {
	for _, replace := range []string{"unchanged", "link", "target", "contents"} {
		t.Run(replace, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			file, original := renamedBoard(t, u, nil)
			target := filepath.Join(t.TempDir(), "target")
			writeFile(t, target, original)
			if err := os.Remove(file); err != nil {
				t.Fatal(err)
			}
			if err := os.Symlink(target, u.repoFile); err != nil {
				t.Fatal(err)
			}
			l, err := u.s.Loading(u.repoID, "", adoptedAt)
			if err != nil {
				t.Fatal(err)
			}
			l.Snapshot.Revision++
			l.Rewrite(l.Snapshot)
			want := original
			switch replace {
			case "link":
				replacement := filepath.Join(u.boards, "new-link")
				if err := os.Symlink(target, replacement); err != nil {
					t.Fatal(err)
				}
				if err := os.Rename(replacement, u.repoFile); err != nil {
					t.Fatal(err)
				}
			case "target":
				replacement := target + ".new"
				writeFile(t, replacement, original)
				if err := os.Rename(replacement, target); err != nil {
					t.Fatal(err)
				}
			case "contents":
				want = atRevision9(original, "RESTORED")
				writeFile(t, target, want)
			}
			err = l.Commit()
			if replace == "unchanged" {
				if err != nil {
					t.Fatalf("opening refused an unchanged canonical symlink: %v", err)
				}
				if info, err := os.Lstat(u.repoFile); err != nil || !info.Mode().IsRegular() {
					t.Fatalf("canonical board was not rewritten: %v", err)
				}
				if snap := readStored(t, u.s, u.repoID); snap.Revision != l.Snapshot.Revision {
					t.Errorf("canonical board kept the old revision: %d", snap.Revision)
				}
			} else {
				if err == nil {
					t.Errorf("opening rewrote a changed canonical %s", replace)
				}
				if kept, err := os.Readlink(u.repoFile); kept != target || err != nil {
					t.Errorf("opening replaced the canonical link: %q, %v", kept, err)
				}
			}
			if data, err := os.ReadFile(target); !bytes.Equal(data, want) || err != nil {
				t.Errorf("opening changed the symlink target: %v", err)
			}
		})
	}
}
