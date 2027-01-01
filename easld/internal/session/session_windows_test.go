//go:build windows

package session

import (
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/winlocal"
)

func fixtureShell() string { return "powershell.exe" }

func fixtureEnv(home string) []string {
	return []string{
		"USERPROFILE=" + home,
		`Path=C:\Windows\System32;C:\Windows`,
		`EASL_SOCKET=C:\inherited\easl.sock`,
	}
}

// On Windows, Spawn passes program arguments directly as argv to `easl-session.exe create`
// (no POSIX shell quoting or `/usr/bin/env`), preserves special characters (` `, `"`, `'`, `%`, `&`),
// merges PATH case-insensitively with `;`, and leaves an already-running session alone.
func TestSpawnStartsTheSessionOnceWindows(t *testing.T) {
	m, state := fixture(t)
	cwd := t.TempDir()
	labels := map[string]string{"canvas.board": "brd_1", "canvas.tile": "obj_a", HomeLabel: "win-1"}
	wantArgs := []string{"claude", "--model", "it's", `a "quoted" & %PATH% value`, "café"}
	name, created, err := m.Spawn(SpawnRequest{
		Tile:    "obj_a",
		Command: wantArgs,
		Cwd:     cwd,
		Env: map[string]string{
			"EASL_SOCKET":  `C:\run\win-1\easl.sock`,
			"EASL_TILE_ID": "obj_a",
			"PATH":         `C:\share\easl\bin`,
		},
		Labels: labels,
	})
	if err != nil || !created || name != "canvas-obj_a" {
		t.Fatalf("spawn: %q %v %v", name, created, err)
	}
	got := record(t, state, "canvas-obj_a")
	if want := "canvas.board=brd_1 canvas.home=win-1 canvas.tile=obj_a"; strings.Join(got["labels"], "|") != want {
		t.Errorf("labels %v, want %v", got["labels"], want)
	}
	if !strings.EqualFold(filepath.Clean(got["cwd"][0]), filepath.Clean(cwd)) {
		t.Errorf("cwd %v, want %s", got["cwd"], cwd)
	}
	if got["socket"][0] != `C:\run\win-1\easl.sock` || got["tile"][0] != "obj_a" {
		t.Errorf("env: socket %v tile %v", got["socket"], got["tile"])
	}
	if got["path"][0] != `C:\share\easl\bin;C:\Windows\System32;C:\Windows` {
		t.Errorf("PATH %v, want easl bin before Windows Path", got["path"])
	}
	if !reflect.DeepEqual(got["arg"], wantArgs) {
		t.Errorf("argv %q, want %q", got["arg"], wantArgs)
	}
	if !reflect.DeepEqual(got["shell"], []string{"powershell.exe"}) {
		t.Errorf("shell %q, want [powershell.exe]", got["shell"])
	}
	if !reflect.DeepEqual(got["after_shell"], []string{"1"}) {
		t.Errorf("after_shell %q, want [1]", got["after_shell"])
	}

	_, created, err = m.Spawn(SpawnRequest{Tile: "obj_a", Command: []string{"other"}, Labels: labels})
	if err != nil || created {
		t.Fatalf("second spawn: created %v err %v", created, err)
	}
	if got := record(t, state, "canvas-obj_a"); !reflect.DeepEqual(got["arg"], wantArgs) {
		t.Errorf("second spawn replaced the session: %q", got["arg"])
	}
}

func TestSpawnWithoutCommandUsesShellOnWindows(t *testing.T) {
	m, state := fixture(t)
	if _, _, err := m.Spawn(SpawnRequest{Tile: "obj_b"}); err != nil {
		t.Fatal(err)
	}
	got := record(t, state, "canvas-obj_b")
	if len(got["arg"]) != 0 {
		t.Errorf("command %q, want none", got["arg"])
	}
	if !reflect.DeepEqual(got["shell"], []string{"powershell.exe"}) {
		t.Errorf("shell %q, want [powershell.exe]", got["shell"])
	}
	if len(got["after_shell"]) != 0 {
		t.Errorf("after_shell %q, want none without command", got["after_shell"])
	}
	if !strings.EqualFold(filepath.Clean(got["cwd"][0]), filepath.Clean(m.Home)) {
		t.Errorf("cwd %v, want %s", got["cwd"], m.Home)
	}
	if got["socket"][0] != `C:\inherited\easl.sock` {
		t.Errorf("inherited env lost: EASL_SOCKET %v", got["socket"])
	}

	m.Shell = ""
	if _, _, err := m.Spawn(SpawnRequest{Tile: "obj_empty"}); err != nil {
		t.Fatal(err)
	}
	if got := record(t, state, "canvas-obj_empty"); len(got["arg"]) != 0 || len(got["shell"]) != 0 {
		t.Errorf("empty shell passed args %q shell %q, want none", got["arg"], got["shell"])
	}
}

func TestWindowsSessionDirUsesPrivateDACLAndEnforcesZmxDir(t *testing.T) {
	m, _ := fixture(t)
	m.Dir = filepath.Join(t.TempDir(), "state", "sessions")
	if _, _, err := m.Spawn(SpawnRequest{Tile: "obj_z", Env: map[string]string{"zmx_dir": t.TempDir()}}); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(m.Dir, "canvas-obj_z")); err != nil {
		t.Errorf("session should be in m.Dir despite zmx_dir in env: %v", err)
	}
	if err := winlocal.PrivateDir(m.Dir); err != nil {
		t.Errorf("m.Dir failed winlocal.PrivateDir: %v", err)
	}

	notDir := filepath.Join(t.TempDir(), "file")
	if err := os.WriteFile(notDir, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	for name, dir := range map[string]string{
		"empty":     "",
		"not a dir": notDir,
	} {
		bad := &Manager{Zmx: m.Zmx, Dir: dir, Shell: m.Shell, Home: m.Home, Env: m.Env}
		if _, _, err := bad.Spawn(SpawnRequest{Tile: "obj_z"}); code(err) != "unavailable" {
			t.Errorf("%s: got %v, want unavailable", name, err)
		}
	}
}

func TestMissingBinaryErrorOnWindows(t *testing.T) {
	if _, _, err := (&Manager{}).Spawn(SpawnRequest{Tile: "obj_f"}); code(err) != "unavailable" || !strings.Contains(err.Error(), "easl-session.exe") {
		t.Errorf("no easl-session.exe: %v", err)
	}
}

func TestLocateOnWindows(t *testing.T) {
	if got := Locate(`C:\custom\easl-session.exe`, t.TempDir()); got != `C:\custom\easl-session.exe` {
		t.Errorf("explicit Locate = %q", got)
	}
}

func TestResumeMatchesWindowsExtensions(t *testing.T) {
	got := ResumeArgv(
		map[string]any{"kind": "claude", "sessionId": "u-9"},
		[]string{`C:\Users\Tim\AppData\Roaming\npm\claude.cmd`, "--model", "opus"},
	)
	want := []string{`C:\Users\Tim\AppData\Roaming\npm\claude.cmd`, "--model", "opus", "--resume", "u-9"}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("ResumeArgv = %q, want %q", got, want)
	}
}
