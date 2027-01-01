package measure

import (
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestWindowsProtectedReadsRefuseJunctionComponents(t *testing.T) {
	root, outside := RealPath(t.TempDir()), RealPath(t.TempDir())
	write(t, root, "pkg/file.rs", "safe")
	write(t, outside, "file.rs", "outside")
	name := filepath.Join(root, "pkg", "file.rs")
	if data, err := readRegular(name, 0); err != nil || string(data) != "safe\n" {
		t.Fatalf("before swap: %q, %v", data, err)
	}
	junction := filepath.Join(root, "pkg")
	if err := os.RemoveAll(junction); err != nil {
		t.Fatal(err)
	}
	if out, err := exec.Command("cmd.exe", "/d", "/c", "mklink", "/J", junction, outside).CombinedOutput(); err != nil {
		t.Fatalf("create junction: %v: %s", err, out)
	}
	for _, path := range []string{name, junction} {
		data, err := readRegular(path, 0)
		var source *SourceError
		if !errors.As(err, &source) || source.Kind != "refused" || len(data) != 0 {
			t.Fatalf("junction %s: %q, %v", path, data, err)
		}
	}
	if !BoardImagePathRefused(root, "pkg/file.rs") {
		t.Fatal("image policy accepted a junction resolving outside the board")
	}
}

func TestWindowsProtectedNoteReadsDrivePathsButNotStreamsOrDevices(t *testing.T) {
	root := RealPath(t.TempDir())
	name := "space é.txt"
	write(t, root, name, "visible")
	reading := LinkReading{Root: root, Board: root}
	fence := ParseFenceInfo("text file=unused#L1")
	path := filepath.Join(root, name)
	slashed := strings.ToLower(path[:1]) + filepath.ToSlash(path[1:])
	for _, path := range []string{name, path, slashed} {
		fence.Path = &path
		got := reading.NoteExcerpt(fence, nil)
		if got.Status.Kind != "exact" || len(got.Lines) != 1 || got.Lines[0] != "visible" {
			t.Errorf("%q: %+v", path, got)
		}
	}
	git(t, root, "init", "-q", "-b", "main")
	git(t, root, "add", "--", name)
	git(t, root, "commit", "-qm", "note")
	write(t, root, name, "updated")
	fence.Path, fence.Commit = &path, new("HEAD")
	got := reading.NoteExcerpt(fence, nil)
	if got.Status.Kind != "exact" || len(got.Lines) != 1 || got.Lines[0] != "visible" {
		t.Errorf("pinned absolute note: %+v", got)
	}
	fence.Commit = nil
	for _, path := range []string{name + ":extra", `NUL.txt`, `C:relative.txt`, `\\.\C:\Windows\win.ini`} {
		fence.Path = &path
		got := reading.NoteExcerpt(fence, nil)
		if got.Status.Reason != pathRefused || len(got.Lines) != 0 {
			t.Errorf("%q: %+v", path, got)
		}
	}
}

func TestWindowsImageStampTracksFileChangesAndReplacement(t *testing.T) {
	root := RealPath(t.TempDir())
	name := "preview.png"
	path := filepath.Join(root, name)
	pngFile(t, path, 512, 256)
	stamp := func() string {
		t.Helper()
		preview, err := BoardImagePreview(t.Context(), root, name, 32)
		if preview == nil || err != nil || preview.Version.Stamp == "" {
			t.Fatalf("preview=%v err=%v", preview, err)
		}
		return preview.Version.Stamp
	}
	first := stamp()
	if again := stamp(); first != again {
		t.Fatalf("unchanged file produced different stamps: %s, %s", first, again)
	}
	mtime := time.Unix(1_700_000_000, 0)
	if err := os.Chtimes(path, mtime, mtime); err != nil {
		t.Fatal(err)
	}
	second := stamp()
	if first == second {
		t.Fatal("changing the mtime did not invalidate the stamp")
	}
	old, err := openNoFollow(path)
	if err != nil {
		t.Fatal(err)
	}
	defer old.Close()
	replacement := filepath.Join(root, "replacement.png")
	pngFile(t, replacement, 512, 256)
	if err := os.Chtimes(replacement, mtime, mtime); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(path, filepath.Join(root, "old.png")); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(replacement, path); err != nil {
		t.Fatal(err)
	}
	if second == stamp() {
		t.Fatal("replacing the file with the same size and mtime did not invalidate the stamp")
	}
}
