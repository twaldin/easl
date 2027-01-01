//go:build !windows

package session

import (
	"net"
	"os"
	"path/filepath"
	"testing"
)

// Terminals of an easld that kept them in its home run on where the Mac app looks for them, and an
// app from before still finds them, and those that start later, where they were.
func TestMovedSessionsAnswerInBothPlaces(t *testing.T) {
	home, listen, answers := sessionsIn(t)
	from, to := filepath.Join(home, "from"), filepath.Join(home, "to")
	listen("from/canvas-obj_1")
	if err := os.MkdirAll(filepath.Join(from, "logs"), 0o700); err != nil {
		t.Fatal(err)
	}
	for range 2 { // easld starts, and starts again.
		if err := Move(from, to); err != nil {
			t.Fatal(err)
		}
		answers("to/canvas-obj_1", "from/canvas-obj_1")
	}
	listen("to/canvas-obj_later")
	answers("from/canvas-obj_later")

	// The home moves to another Mac.
	other := filepath.Join(home, "other")
	if err := Move(from, other); err != nil {
		t.Fatal(err)
	}
	listen("other/canvas-obj_there")
	answers("from/canvas-obj_there")
}

func TestASessionWhoseNameIsTakenStaysWhereItRuns(t *testing.T) {
	home, listen, answers := sessionsIn(t)
	for _, path := range []string{"from/canvas-obj_1", "from/canvas-obj_2", "to/canvas-obj_2"} {
		listen(path)
	}
	if err := Move(filepath.Join(home, "from"), filepath.Join(home, "to")); err != nil {
		t.Fatal(err)
	}
	answers("to/canvas-obj_1", "to/canvas-obj_2", "from/canvas-obj_2")
}

// sessionsIn is a directory, what makes a session's socket in it, and what checks that some answer.
func sessionsIn(t *testing.T) (home string, listen func(string), answers func(...string)) {
	home, err := os.MkdirTemp("/tmp", "easl-move-") // A socket's path is short.
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(home) })
	listen = func(path string) {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(filepath.Join(home, path)), 0o700); err != nil {
			t.Fatal(err)
		}
		l, err := net.Listen("unix", filepath.Join(home, path))
		if err != nil {
			t.Fatal(err)
		}
		l.(*net.UnixListener).SetUnlinkOnClose(false)
		t.Cleanup(func() { l.Close() })
	}
	return home, listen, func(paths ...string) {
		t.Helper()
		for _, path := range paths {
			c, err := net.Dial("unix", filepath.Join(home, path))
			if err != nil {
				t.Errorf("%s: %v", path, err)
				continue
			}
			c.Close()
		}
	}
}

func TestTheZmxThatTheSessionsAnswerRunsThem(t *testing.T) {
	home := t.TempDir()
	install := func(dir, status string) string {
		path := filepath.Join(home, dir, "zmx")
		if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
			t.Fatal(err)
		}
		script := "#!/bin/sh\nprintf '  name=canvas-obj_1\\t" + status + "\\n'\n"
		if err := os.WriteFile(path, []byte(script), 0o755); err != nil {
			t.Fatal(err)
		}
		return path
	}
	other := install("bin", `err=Timeout\tstatus=unreachable`)
	same := install(".local/bin", `pid=1\tclients=0`)
	t.Setenv("HOME", home)
	t.Setenv("PATH", filepath.Join(home, "bin")+":/usr/bin:/bin")
	dir := filepath.Join(home, "zmx")
	if got := Locate("", dir); got != other {
		t.Errorf("without a session: %s, not the one on PATH", got)
	}
	if err := os.Mkdir(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "canvas-obj_1"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	if got := Locate("", dir); got != same {
		t.Errorf("with a session of another version: %s, not %s", got, same)
	}
	if got := Locate("/a/zmx", dir); got != "/a/zmx" {
		t.Errorf("a given zmx: %s", got)
	}
}
