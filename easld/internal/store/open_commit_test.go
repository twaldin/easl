package store

import (
	"bytes"
	"errors"
	"log"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"syscall"
	"testing"
	"time"
)

func TestOpenRejectsDestinationReplacedDuringStaging(t *testing.T) {
	for _, symlink := range []bool{false, true} {
		name := "different bytes"
		if symlink {
			name = "same-byte symlink"
		}
		t.Run(name, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			u.pending = u.s.pendingPath(u.repoID)
			file, original := renamedBoard(t, u, nil)
			if err := os.Rename(file, u.repoFile); err != nil {
				t.Fatal(err)
			}
			l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
			if err != nil {
				t.Fatal(err)
			}
			want := atRevision9(original, "RESTORED")
			if symlink {
				want = original
				writeFile(t, filepath.Join(u.boards, "target"), original)
			}
			staged := false
			fsync = func(f *os.File) error {
				if err := f.Sync(); err != nil {
					return err
				}
				if strings.HasPrefix(filepath.Base(f.Name()), saveTempPrefix(u.repoID+".json")) {
					staged = true
					if symlink {
						if err := os.Remove(u.repoFile); err != nil {
							return err
						}
						return os.Symlink("target", u.repoFile)
					}
					return os.WriteFile(u.repoFile, want, 0o600)
				}
				return nil
			}
			t.Cleanup(func() { fsync = (*os.File).Sync })
			err = l.Commit()
			if err == nil || !staged {
				t.Fatalf("opening returned %v (replacement during staging: %v), want refusal", err, staged)
			}
			data, err := os.ReadFile(u.repoFile)
			if !bytes.Equal(data, want) || err != nil {
				t.Errorf("canonical board overwritten: %v", err)
			}
			if symlink {
				if target, err := os.Readlink(u.repoFile); target != "target" || err != nil {
					t.Errorf("canonical link overwritten: %s, %v", target, err)
				}
			}
			if _, err := os.Stat(u.folderFile); err != nil {
				t.Errorf("folder moved: %v", err)
			}
			if _, err := os.Stat(u.pending); !os.IsNotExist(err) {
				t.Errorf("failed publication left a pending run: %v", err)
			}
		})
	}
}

func TestBackupOnlyOpenRequiresTheBoardThatAuthorizedTheMove(t *testing.T) {
	u := newUnmigrated(t, false)
	u.s = New(u.boards, time.Hour, nil)
	u.pending = u.s.pendingPath(u.repoID)
	file, original := renamedBoard(t, u, nil)
	if err := os.Remove(file); err != nil {
		t.Fatal(err)
	}
	merged := []byte(strings.Replace(string(original), `"worktrees":[]`, `"worktrees":[],"merged":["`+u.folderID+`"]`, 1))
	writeFile(t, u.repoFile, merged)
	l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
	if err != nil {
		t.Fatal(err)
	}
	writeFile(t, u.repoFile, atRevision9(original, "RESTORED"))
	kept := contents(t, u.files())
	if err := l.Commit(); !holding("changed since the opening read it")(err) {
		t.Errorf("backup-only open returned %v, want refusal", err)
	}
	if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
		t.Fatal("backup-only open changed the store despite the restore")
	}
	u.finished(t, "the folder is merged into the restored board")
	if got := readStored(t, u.s, u.repoID); got.Revision != 10 || strings.Join(objectIDs(t, u), " ") != "obj_folder obj_repo" {
		t.Errorf("restored board reopened at revision %d with %+v, want revision 10 with both notes", got.Revision, got.Objects)
	}
}

func TestPendingOpenRequiresDurableCanonicalBoard(t *testing.T) {
	for _, name := range []string{"canonical", "renamed"} {
		t.Run(name, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			u.pending = u.s.pendingPath(u.repoID)
			fsync = func(f *os.File) error {
				if f.Name() == u.boards {
					return syscall.EIO
				}
				return f.Sync()
			}
			t.Cleanup(func() { fsync = (*os.File).Sync })
			if err := u.commit(); !errors.Is(err, syscall.EIO) {
				t.Fatalf("first open returned %v, want EIO", err)
			}
			if name == "renamed" {
				if err := os.Rename(u.repoFile, filepath.Join(u.boards, "renamed.json")); err != nil {
					t.Fatal(err)
				}
			}
			for range 2 {
				if err := u.commit(); !errors.Is(err, syscall.EIO) {
					t.Errorf("recovery returned %v, want EIO", err)
				}
				if _, err := os.Stat(u.repoFile); err != nil {
					t.Errorf("canonical board not published: %v", err)
				}
				if _, err := os.Stat(u.folderFile); err != nil {
					t.Fatalf("recovery moved the folder before syncing the store: %v", err)
				}
				if _, err := os.Stat(u.pending); err != nil {
					t.Errorf("recovery cleared the receipt before syncing the store: %v", err)
				}
				if _, err := os.Stat(u.ledger); !os.IsNotExist(err) {
					t.Errorf("recovery published the ledger before syncing the store: %v", err)
				}
			}
			fsync = (*os.File).Sync
			u.finished(t, "the store sync recovered")
		})
	}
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

func TestRecoveryKeepsSourceWhenRestoreInvalidatesCanonicalBoard(t *testing.T) {
	r := interrupt(t, "move")
	r.busy = false
	snap := readStored(t, r.s, r.repoID)
	snap.Repo.Merged, snap.Objects = nil, nil
	restored, err := snap.Encode()
	if err != nil {
		t.Fatal(err)
	}
	replacement := filepath.Join(r.boards, "restored")
	writeFile(t, replacement, restored)
	target := filepath.Join(filepath.Dir(r.ledger), r.folderID+".json")
	placed := false
	fsync = func(f *os.File) error {
		if err := f.Sync(); err != nil {
			return err
		}
		if _, err := os.Stat(target); f.Name() == filepath.Dir(r.ledger) && !placed && err == nil {
			placed = true
			return os.Rename(replacement, r.repoFile)
		}
		return nil
	}
	t.Cleanup(func() { fsync = (*os.File).Sync })
	if err := r.commit(); !placed || !holding("changed since the opening read it")(err) {
		t.Errorf("recovery returned %v after restore (installed: %v), want refusal", err, placed)
	}
	if _, err := os.Stat(r.folderFile); err != nil {
		t.Errorf("recovery removed the folder board after its merge was undone: %v", err)
	}
	if _, err := os.Stat(r.pending); err != nil {
		t.Errorf("invalidated recovery cleared its receipt: %v", err)
	}
	if data, err := os.ReadFile(r.repoFile); !bytes.Equal(data, restored) || err != nil {
		t.Errorf("recovery overwrote the restored board: %v", err)
	}
	if data, err := os.ReadFile(r.ledger); string(data) != earlierRun || err != nil {
		t.Errorf("recovery recorded an invalidated migration: %s, %v", data, err)
	}
}

func TestRecoveryPreservesLedgerUpdatedDuringBackup(t *testing.T) {
	r := interrupt(t, "move")
	r.busy = false
	concurrent := strings.NewReplacer("brd_gone", "brd_restored", "/gone", "/restored").Replace(earlierRun[9 : len(earlierRun)-2])
	replacement := filepath.Join(r.boards, "restored-ledger")
	writeFile(t, replacement, []byte(earlierRun[:len(earlierRun)-2]+","+concurrent+`],"restored":true}`))
	target := filepath.Join(filepath.Dir(r.ledger), r.folderID+".json")
	placed := false
	fsync = func(f *os.File) error {
		if err := f.Sync(); err != nil {
			return err
		}
		if _, err := os.Stat(target); f.Name() == filepath.Dir(r.ledger) && !placed && err == nil {
			placed = true
			return os.Rename(replacement, r.ledger)
		}
		return nil
	}
	t.Cleanup(func() { fsync = (*os.File).Sync })
	if err := r.commit(); err != nil || !placed {
		t.Fatalf("recovery returned %v, external ledger update installed: %v", err, placed)
	}
	want := [][]unresolvedBoard{
		{{Board: "brd_gone", Root: "/gone", Objects: 2}},
		{{Board: "brd_restored", Root: "/restored", Objects: 2}},
		{{Board: "brd_restored", Root: "/restored", Objects: 2}},
	}
	if runs := ledgerRuns(t, r.boards); !reflect.DeepEqual(runs, want) {
		t.Errorf("recovery discarded the concurrent run or its unresolved entry: %v", runs)
	}
	if data, err := os.ReadFile(r.ledger); !bytes.Contains(data, []byte(`"restored" : true`)) || err != nil {
		t.Errorf("recovery discarded the external ledger member: %s, %v", data, err)
	}
}

func TestRecoveryRetainsReceiptUntilLedgerRenameIsDurable(t *testing.T) {
	r := interrupt(t, "move")
	r.busy = false
	fsync = func(f *os.File) error {
		if f.Name() == filepath.Dir(r.ledger) {
			data, err := os.ReadFile(r.ledger)
			if err != nil {
				return err
			}
			if string(data) != earlierRun {
				return syscall.EIO
			}
		}
		return f.Sync()
	}
	t.Cleanup(func() { fsync = (*os.File).Sync })
	for range 2 {
		if err := r.commit(); !errors.Is(err, syscall.EIO) {
			t.Errorf("recovery returned %v, want ledger directory sync failure", err)
		}
		if _, err := os.Stat(r.pending); err != nil {
			t.Errorf("recovery cleared receipt before syncing the ledger rename: %v", err)
		}
		if runs := ledgerRuns(t, r.boards); len(runs) != 2 {
			t.Errorf("ledger doesn't hold exactly one copy of the pending run: %v", runs)
		}
	}
	fsync = (*os.File).Sync
	if err := r.commit(); err != nil {
		t.Fatal(err)
	}
	r.recorded(t)
}

func TestRecoveryKeepsReceiptWhenUnsyncedBackupLinkDisappears(t *testing.T) {
	r := interrupt(t, "move")
	r.busy = false
	target := filepath.Join(filepath.Dir(r.ledger), r.folderID+".json")
	fsync = func(f *os.File) error {
		if _, err := os.Stat(target); f.Name() == filepath.Dir(r.ledger) && err == nil {
			return syscall.EIO
		}
		return f.Sync()
	}
	t.Cleanup(func() { fsync = (*os.File).Sync })
	if err := r.commit(); !errors.Is(err, syscall.EIO) {
		t.Fatalf("first recovery returned %v, want backup directory sync failure", err)
	}
	if err := os.Remove(target); err != nil {
		t.Fatal(err)
	}
	fsync = (*os.File).Sync
	r.s = New(r.boards, time.Hour, nil)
	if err := r.commit(); err == nil {
		t.Error("recovery reported success without a verified backup")
	}
	if _, err := os.Stat(r.folderFile); err != nil {
		t.Errorf("recovery removed the unbacked source: %v", err)
	}
	if _, err := os.Stat(r.pending); err != nil {
		t.Errorf("recovery cleared the receipt without a backup: %v", err)
	}
	if data, err := os.ReadFile(r.ledger); string(data) != earlierRun || err != nil {
		t.Errorf("recovery recorded an unverified move: %s, %v", data, err)
	}
	if t.Failed() {
		return
	}
	if err := os.Link(r.folderFile, target); err != nil {
		t.Fatal(err)
	}
	if err := r.commit(); err != nil {
		t.Fatal(err)
	}
	r.recorded(t)
}

func TestBrokenCanonicalBoardDoesNotListOrOpenAnAlternate(t *testing.T) {
	for _, kind := range []string{"directory", "dangling", "future", "trailing comma"} {
		t.Run(kind, func(t *testing.T) {
			u := withoutFolder(t)
			renamedBoard(t, u, nil)
			snap := &Snapshot{ID: u.repoID, Root: filepath.Dir(u.commonDir), Revision: 7}
			switch kind {
			case "directory":
				if err := os.Mkdir(u.repoFile, 0o700); err != nil {
					t.Fatal(err)
				}
			case "dangling":
				if err := os.Symlink("missing", u.repoFile); err != nil {
					t.Fatal(err)
				}
			case "future":
				version := Format + 1
				snap.Format = &version
				writeFile(t, u.repoFile, encoded(t, snap))
			case "trailing comma":
				writeFile(t, u.repoFile, withTrailingComma(t, encoded(t, snap), ""))
			}
			if got := u.s.List(); len(got) != 0 {
				t.Errorf("board.list sees %v despite the unusable canonical entry", got)
			}
			if got := u.s.Snapshots(); len(got) != 0 {
				t.Errorf("agent.list sees %d snapshots despite the unusable canonical entry", len(got))
			}
			if _, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt); !unreadableAt(u.repoFile)(err) {
				t.Errorf("open returned %v, want unavailable", err)
			}
			if kind == "dangling" {
				if err := os.Remove(filepath.Join(u.boards, "renamed.json")); err != nil {
					t.Fatal(err)
				}
				if _, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt); !unreadableAt(u.repoFile)(err) {
					t.Errorf("open without alternate returned %v, want unavailable", err)
				}
			}
		})
	}
}

func TestStartupWarnsWhenItCannotRemoveATempFile(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, ".brd_00000000000000000000.json.tmp-000000000001")
	writeFile(t, path, []byte("staged"))
	var output bytes.Buffer
	logger := log.Default()
	writer := logger.Writer()
	logger.SetOutput(&output)
	remove = func(name string) error {
		if name == path {
			return &os.PathError{Op: "remove", Path: name, Err: syscall.EACCES}
		}
		return os.Remove(name)
	}
	t.Cleanup(func() { remove = os.Remove; logger.SetOutput(writer) })
	New(dir, time.Hour, nil)
	if got := output.String(); !strings.Contains(got, path) || !strings.Contains(got, syscall.EACCES.Error()) {
		t.Errorf("startup warning = %q, want the path and failed removal", got)
	}
	if _, err := os.Stat(path); err != nil {
		t.Errorf("expected the temp file to remain after the failed removal: %v", err)
	}
}
