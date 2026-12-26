package store

import (
	"os"
	"path/filepath"
	"slices"
	"testing"
	"time"
)

// The boards open in the Mac app open in easld too. One closed since stays closed, until the Mac app
// had it open again. The Mac app's own list stays as it was.
func TestTheMacAppsBoardsAreTakenInOnce(t *testing.T) {
	home := t.TempDir()
	path, app := filepath.Join(home, "easld-boards.json"), filepath.Join(home, "open-boards.json")
	a, b := filepath.Join(home, "a"), filepath.Join(home, "b")
	for _, dir := range []string{a, b} {
		if err := os.Mkdir(dir, 0o700); err != nil {
			t.Fatal(err)
		}
	}
	now := time.Now().Add(-time.Hour)
	write := func(list string) {
		t.Helper()
		now = now.Add(time.Minute)
		if err := os.WriteFile(app, []byte(list), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := os.Chtimes(app, now, now); err != nil {
			t.Fatal(err)
		}
	}
	takeIn := func(want ...string) {
		t.Helper()
		if err := TakeInMacBoards(path, app); err != nil {
			t.Fatal(err)
		}
		listed, err := ReadReopened(path)
		if err != nil {
			t.Fatal(err)
		}
		var roots []string
		for _, e := range listed {
			if e.Board != PathID(e.Root) {
				t.Errorf("%s is listed as board %s", e.Root, e.Board)
			}
			roots = append(roots, e.Root)
		}
		if !slices.Equal(roots, want) {
			t.Errorf("boards to open %v, want %v", roots, want)
		}
		now = now.Add(time.Minute)
		if _, err := os.Stat(path); err == nil {
			if err := os.Chtimes(path, now, now); err != nil {
				t.Fatal(err)
			}
		}
	}
	takeIn()
	list := `["` + a + `","` + b + `"]`
	write(list)
	takeIn(a, b)
	if err := WriteReopened(path, []Reopened{{Root: b, Board: PathID(b)}}); err != nil {
		t.Fatal(err)
	}
	takeIn(b)
	write(list)
	takeIn(b, a)
	if data, _ := os.ReadFile(app); string(data) != list {
		t.Errorf("the Mac app's list is now %s", data)
	}
	// An easld before this one kept its own list there.
	write(`[{"root":"` + a + `","board":"` + PathID(a) + `"}]`)
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	takeIn(a)
}
