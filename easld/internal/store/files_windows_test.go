package store

import (
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/windows"
)

func TestWindowsStorePersistsBoard(t *testing.T) {
	dir := t.TempDir()
	root := filepath.Join(dir, "Mixed Case project")
	if err := os.Mkdir(root, 0o755); err != nil {
		t.Fatal(err)
	}
	id, _ := Identify(root)
	alias := strings.ToLower(root[:1]) + filepath.ToSlash(dir[1:]) + "/mixed case project/"
	if other, _ := Identify(alias); other != id {
		t.Fatalf("two spellings of %s have different board IDs: %s, %s", root, id, other)
	}
	if got := Standardized(root); got != strings.ToUpper(root[:1])+filepath.ToSlash(root[1:]) {
		t.Fatalf("standardized root = %q, want an absolute slash-separated path", got)
	}
	if IsRelativeFileReference(root) || IsRelativeFileReference(`C:relative`) || !IsRelativeFileReference("src/main.go") {
		t.Fatal("Windows drive paths must not be rebased as relative file references")
	}

	boards := filepath.Join(dir, "boards")
	s := New(boards, time.Hour, nil)
	load, err := s.Loading(id, "", time.Now())
	if err != nil {
		t.Fatal(err)
	}
	if load.Snapshot != nil {
		t.Fatalf("new store already holds a snapshot: %+v", load.Snapshot)
	}
	load.Rewrite(&Snapshot{ID: id, Root: Standardized(root), Revision: 1})
	if err := load.Commit(); err != nil {
		t.Fatalf("create board: %v", err)
	}

	s = New(boards, time.Hour, nil)
	load, err = s.Loading(id, "", time.Now())
	if err != nil {
		t.Fatal(err)
	}
	if load.Snapshot == nil || load.Snapshot.Revision != 1 {
		t.Fatalf("after reopening the board: %+v", load.Snapshot)
	}
	load.Snapshot.Revision++
	load.Rewrite(load.Snapshot)
	if err := load.Commit(); err != nil {
		t.Fatalf("replace board: %v", err)
	}

	s = New(boards, time.Hour, nil)
	got, err := s.Read(id)
	if err != nil || got == nil || got.Root != Standardized(root) || got.Revision != 2 {
		t.Fatalf("after replacing and reopening the board: %+v, %v", got, err)
	}
}

func TestWindowsStoreRejectsReparsePoints(t *testing.T) {
	dir, target := t.TempDir(), t.TempDir()
	s := New(target, time.Hour, nil)
	if err := s.Write(&Snapshot{ID: savedID, Root: Standardized(target), Revision: 1}); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct{ name, source, link, board string }{
		{"file link", s.Path(savedID), filepath.Join(dir, "board.json"), filepath.Join(dir, "board.json")},
		{"parent link", target, filepath.Join(dir, "linked"), filepath.Join(dir, "linked", savedID+".json")},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if err := os.Symlink(tc.source, tc.link); err != nil {
				if errors.Is(err, windows.ERROR_PRIVILEGE_NOT_HELD) {
					t.Skipf("Windows does not allow this user to create symlinks: %v", err)
				}
				t.Fatal(err)
			}
			var v boardFileVersion
			if _, err := readBoardFile(tc.board, &v); !errors.Is(err, errNotRegular) {
				t.Fatalf("read through reparse point: %v", err)
			}
		})
	}
}
