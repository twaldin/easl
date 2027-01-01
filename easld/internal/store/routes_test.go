package store

import (
	"bytes"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"
)

const routedBoard = "brd_0123456789abcdef0123"

// saveRoutes has a store of dir write data as routedBoard's routing, as an easld that stops does.
func saveRoutes(dir string, data []byte) *Store {
	s := New(dir, time.Hour, &sync.Mutex{})
	s.ScheduleRoutes(routedBoard, func() func() ([]byte, error) {
		return func() ([]byte, error) { return data, nil }
	})
	s.Flush()
	return s
}

// A routing is read from a regular file in the store's own folder, and from nothing else, nor does
// anything else there hold up the caller, who has the registry's lock.
func TestRoutesAreReadFromARegularFileAlone(t *testing.T) {
	data, outside := []byte("a routing"), t.TempDir()
	if err := os.WriteFile(filepath.Join(outside, routedBoard), data, 0o600); err != nil {
		t.Fatal(err)
	}
	for name, c := range map[string]struct {
		put  func(folder, file string) error
		want []byte
	}{
		"as saved": {func(_, _ string) error { return nil }, data},
		"nothing":  {func(_, file string) error { return os.Remove(file) }, nil},
		"a folder": {func(_, file string) error { os.Remove(file); return os.Mkdir(file, 0o700) }, nil},
		"a link to a file": {func(_, file string) error {
			os.Remove(file)
			return os.Symlink(filepath.Join(outside, routedBoard), file)
		}, nil},
		"in a linked folder": {func(folder, _ string) error { os.RemoveAll(folder); return os.Symlink(outside, folder) }, nil},
	} {
		t.Run(name, func(t *testing.T) {
			s := saveRoutes(t.TempDir(), data)
			file := s.routesPath(routedBoard)
			if err := c.put(filepath.Dir(file), file); err != nil {
				t.Fatal(err)
			}
			checkRoutesRead(t, s, c.want)
		})
	}
}

func checkRoutesRead(t *testing.T, s *Store, want []byte) {
	t.Helper()
	read := make(chan []byte, 1)
	go func() { read <- s.Routes(routedBoard) }()
	select {
	case got := <-read:
		if !bytes.Equal(got, want) {
			t.Errorf("read %q, want %q", got, want)
		}
	case <-time.After(10 * time.Second):
		t.Error("still reading")
	}
}

// A routing is written through no link: whatever a link in the store points at stays as it was.
func TestRoutesAreWrittenThroughNoLink(t *testing.T) {
	data := []byte("a routing")
	for name, c := range map[string]struct {
		link    func(folder, outside string) error
		written bool
	}{
		"the file": {func(folder, outside string) error {
			return os.Symlink(filepath.Join(outside, routedBoard), filepath.Join(folder, routedBoard))
		}, true},
		"a temporary file": {func(folder, outside string) error {
			return os.Symlink(filepath.Join(outside, routedBoard), filepath.Join(folder, routedBoard+".tmp"))
		}, true},
		"the folder": {func(folder, outside string) error { os.Remove(folder); return os.Symlink(outside, folder) }, false},
	} {
		dir, outside := t.TempDir(), t.TempDir()
		folder, kept := filepath.Join(dir, routesFolder), filepath.Join(outside, routedBoard)
		if err := os.Mkdir(folder, 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(kept, []byte("not easld's"), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := c.link(folder, outside); err != nil {
			t.Fatal(err)
		}
		s := saveRoutes(dir, data)
		if got, _ := os.ReadFile(kept); string(got) != "not easld's" {
			t.Errorf("%s a link: the file behind it now holds %q", name, got)
		}
		if entries, _ := os.ReadDir(outside); len(entries) != 1 {
			t.Errorf("%s a link: %v written behind it", name, entries)
		}
		if got := s.Routes(routedBoard); bytes.Equal(got, data) != c.written {
			t.Errorf("%s a link: the store reads %q", name, got)
		}
	}
}

// What an easld that died staged of a routing goes as the next starts; the routing stays, and so does
// what lies behind a folder that is a link.
func TestAStagedRoutingIsRemovedAtStart(t *testing.T) {
	dir, outside := t.TempDir(), t.TempDir()
	s := saveRoutes(dir, []byte("a routing"))
	staged := saveTempPrefix(routedBoard) + "0123456789ab"
	for _, folder := range []string{filepath.Join(dir, routesFolder), outside} {
		if err := os.WriteFile(filepath.Join(folder, staged), nil, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	New(dir, time.Hour, &sync.Mutex{})
	if entries, err := os.ReadDir(filepath.Join(dir, routesFolder)); err != nil || len(entries) != 1 || s.Routes(routedBoard) == nil {
		t.Errorf("after the start the folder holds %v (%v)", entries, err)
	}
	linked := t.TempDir()
	if err := os.Symlink(outside, filepath.Join(linked, routesFolder)); err != nil {
		t.Fatal(err)
	}
	New(linked, time.Hour, &sync.Mutex{})
	if _, err := os.Lstat(filepath.Join(outside, staged)); err != nil {
		t.Errorf("a file behind a link was removed: %v", err)
	}
}
