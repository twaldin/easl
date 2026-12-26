package session

import (
	"net"
	"os"
	"path/filepath"
	"testing"
)

// Terminals of an easld that kept them in its home run on where the Mac app looks for them, and one
// that is there already is left alone.
func TestMovedSessionsStillAnswer(t *testing.T) {
	// A socket's path is short.
	home, err := os.MkdirTemp("/tmp", "easl-move-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(home) })
	from, to := filepath.Join(home, "from"), filepath.Join(home, "to")
	if err := Move(from, to); err != nil {
		t.Fatalf("nothing to move: %v", err)
	}
	listen := func(dir, name string) {
		t.Helper()
		if err := os.MkdirAll(dir, 0o700); err != nil {
			t.Fatal(err)
		}
		l, err := net.Listen("unix", filepath.Join(dir, name))
		if err != nil {
			t.Fatal(err)
		}
		l.(*net.UnixListener).SetUnlinkOnClose(false)
		t.Cleanup(func() { l.Close() })
	}
	for _, name := range []string{"canvas-obj_1", "canvas-obj_2", "mine"} {
		listen(from, name)
	}
	listen(to, "canvas-obj_2")
	if err := os.MkdirAll(filepath.Join(from, "logs"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := Move(from, to); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{"to/canvas-obj_1", "to/canvas-obj_2", "from/canvas-obj_2", "from/mine"} {
		c, err := net.Dial("unix", filepath.Join(home, path))
		if err != nil {
			t.Errorf("%s: %v", path, err)
			continue
		}
		c.Close()
	}
	if _, err := os.Lstat(filepath.Join(from, "canvas-obj_1")); !os.IsNotExist(err) {
		t.Errorf("a moved session is still in the old place: %v", err)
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
