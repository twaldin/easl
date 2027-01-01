package session

import (
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/session/zmxtest"
)

func fixture(t *testing.T) (*Manager, string) {
	t.Helper()
	dir := t.TempDir()
	state := filepath.Join(dir, "state")
	zmx, err := zmxtest.Install(dir)
	if err != nil {
		t.Fatal(err)
	}
	home := filepath.Join(dir, "home")
	if err := os.MkdirAll(home, 0o755); err != nil {
		t.Fatal(err)
	}
	m := &Manager{Zmx: zmx, Dir: state, Shell: fixtureShell(), Home: home, Env: fixtureEnv(home)}
	if err := m.Secure(); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(state, "logs"), 0o700); err != nil {
		t.Fatal(err)
	}
	return m, state
}

func record(t *testing.T, state, name string) map[string][]string {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(state, name))
	if err != nil {
		t.Fatal(err)
	}
	out := map[string][]string{}
	for _, line := range strings.Split(strings.TrimSpace(string(data)), "\n") {
		line = strings.TrimSuffix(line, "\r")
		key, value, _ := strings.Cut(line, "=")
		out[key] = append(out[key], value)
	}
	return out
}

func code(err error) string {
	var e *Error
	if errors.As(err, &e) {
		return e.Code
	}
	return ""
}

// A session whose owner labels aren't the caller's (another home's: a board copied there has the
// same ids; another board's; one without them) is neither taken over nor ended.
func TestAnotherOwnersSessionIsRefused(t *testing.T) {
	m, state := fixture(t)
	mine := map[string]string{HomeLabel: "mac-1", "canvas.board": "brd_1", "canvas.tile": "obj_c"}
	if _, _, err := m.Spawn(SpawnRequest{Tile: "obj_c", Labels: mine}); err != nil {
		t.Fatal(err)
	}
	for key, other := range map[string]string{HomeLabel: "mac-2", "canvas.board": "brd_2", "canvas.tile": "obj_x"} {
		labels := map[string]string{}
		for k, v := range mine {
			labels[k] = v
		}
		labels[key] = other
		if _, _, err := m.Spawn(SpawnRequest{Tile: "obj_c", Labels: labels}); code(err) != "conflict" || !strings.Contains(err.Error(), mine[key]) {
			t.Errorf("spawn with another %s: %v", key, err)
		}
	}
	if _, err := m.Kill("obj_c", "mac-2"); code(err) != "conflict" {
		t.Errorf("kill from another home: %v", err)
	}
	if _, err := os.Stat(filepath.Join(state, "canvas-obj_c")); err != nil {
		t.Errorf("the session should still run: %v", err)
	}
	if _, created, err := m.Spawn(SpawnRequest{Tile: "obj_c", Labels: mine}); err != nil || created {
		t.Errorf("its owner's spawn: created %v, %v", created, err)
	}

	// A session nobody labelled (started by hand) can't be shown to be the caller's.
	if _, _, err := m.Spawn(SpawnRequest{Tile: "obj_u"}); err != nil {
		t.Fatal(err)
	}
	if _, _, err := m.Spawn(SpawnRequest{Tile: "obj_u", Labels: map[string]string{HomeLabel: "mac-1"}}); code(err) != "conflict" || !strings.Contains(err.Error(), "none") {
		t.Errorf("spawn over an unlabelled session: %v", err)
	}
	if _, err := m.Kill("obj_u", "mac-1"); code(err) != "conflict" {
		t.Errorf("kill of an unlabelled session: %v", err)
	}
}

// A session zmx found dead (it deletes the socket as it lists it) is gone: spawn starts the
// tile's session again instead of answering that it runs.
func TestSpawnReplacesASessionZmxFoundDead(t *testing.T) {
	m, state := fixture(t)
	if err := os.WriteFile(filepath.Join(state, "canvas-obj_g"), []byte("dead\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, created, err := m.Spawn(SpawnRequest{Tile: "obj_g", Labels: map[string]string{HomeLabel: "mac-1"}}); err != nil || !created {
		t.Fatalf("spawn: created %v, %v", created, err)
	}
	if got := record(t, state, "canvas-obj_g"); got["labels"][0] != "canvas.home=mac-1" {
		t.Errorf("the new session: %v", got)
	}
}

// Kill ends the session and deletes zmx's log of it; a session that isn't there is `false`.
func TestKillEndsTheSessionAndItsLog(t *testing.T) {
	m, state := fixture(t)
	if _, _, err := m.Spawn(SpawnRequest{Tile: "obj_d", Labels: map[string]string{HomeLabel: "mac-1"}}); err != nil {
		t.Fatal(err)
	}
	log := filepath.Join(state, "logs", "canvas-obj_d.log")
	other := filepath.Join(state, "logs", "canvas-obj_e.log")
	for _, f := range []string{log, other} {
		if err := os.WriteFile(f, []byte("x"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	killed, err := m.Kill("obj_d", "mac-1")
	if err != nil || !killed {
		t.Fatalf("kill: %v %v", killed, err)
	}
	if _, err := os.Stat(log); !os.IsNotExist(err) {
		t.Errorf("the session's log should be gone: %v", err)
	}
	if _, err := os.Stat(other); err != nil {
		t.Errorf("another session's log was touched: %v", err)
	}
	if killed, err := m.Kill("obj_d", "mac-1"); err != nil || killed {
		t.Errorf("second kill: %v %v", killed, err)
	}
}

// End (an owned terminal's delete) also deletes the log of a session already gone, which Kill
// leaves; a live session another home's or another board's (every owner label is checked), and
// its log, it leaves alone, and its own it ends.
func TestEndTakesTheLogOfASessionAlreadyGone(t *testing.T) {
	m, state := fixture(t)
	gone := filepath.Join(state, "logs", "canvas-obj_g.log")
	foreign := filepath.Join(state, "logs", "canvas-obj_h.log")
	for _, f := range []string{gone, foreign} {
		if err := os.WriteFile(f, []byte("x"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	mine := func(tile string) map[string]string {
		return map[string]string{HomeLabel: "mac-1", "canvas.board": "brd_1", "canvas.tile": tile}
	}
	if killed, err := m.Kill("obj_g", "mac-1"); err != nil || killed {
		t.Fatalf("kill: %v %v", killed, err)
	}
	if _, err := os.Stat(gone); err != nil {
		t.Fatalf("Kill took the log of a session that isn't there: %v", err)
	}
	if ended, err := m.End("obj_g", mine("obj_g")); err != nil || ended {
		t.Fatalf("end: %v %v", ended, err)
	}
	if _, err := os.Stat(gone); !os.IsNotExist(err) {
		t.Errorf("the gone session's log is still there: %v", err)
	}
	for owner, labels := range map[string]map[string]string{
		"another home's":  {HomeLabel: "mac-2", "canvas.board": "brd_1", "canvas.tile": "obj_h"},
		"another board's": {HomeLabel: "mac-1", "canvas.board": "brd_2", "canvas.tile": "obj_h"},
	} {
		if _, _, err := m.Spawn(SpawnRequest{Tile: "obj_h", Labels: labels}); err != nil {
			t.Fatal(err)
		}
		if _, err := m.End("obj_h", mine("obj_h")); code(err) != "conflict" {
			t.Errorf("end of %s session: %v", owner, err)
		}
		if _, err := os.Stat(foreign); err != nil {
			t.Errorf("%s log was touched: %v", owner, err)
		}
		if _, err := os.Stat(filepath.Join(state, "canvas-obj_h")); err != nil {
			t.Errorf("%s session was ended: %v", owner, err)
		}
		if err := os.Remove(filepath.Join(state, "canvas-obj_h")); err != nil {
			t.Fatal(err)
		}
	}
	if _, _, err := m.Spawn(SpawnRequest{Tile: "obj_h", Labels: mine("obj_h")}); err != nil {
		t.Fatal(err)
	}
	if ended, err := m.End("obj_h", mine("obj_h")); err != nil || !ended {
		t.Errorf("end of its own session: %v %v", ended, err)
	}
}

// EndIf ends a session only while it is the one a listing found: started again under its name
// since (another process), it is left alone with its log; gone, its log stays too (its terminal
// may have one of its own by then); still the same, it ends with its log. Another owner's is
// refused as End refuses it.
func TestEndIfEndsOnlyTheSessionTheListingFound(t *testing.T) {
	m, state := fixture(t)
	labels := map[string]string{HomeLabel: "easld", "canvas.board": "brd_1", "canvas.tile": "obj_o"}
	path, log := filepath.Join(state, "canvas-obj_o"), filepath.Join(state, "logs", "canvas-obj_o.log")
	plant := func(pid string) {
		t.Helper()
		for file, content := range map[string]string{path: "labels=canvas.board=brd_1 canvas.home=easld canvas.tile=obj_o\npid=" + pid + "\n", log: "x"} {
			if err := os.WriteFile(file, []byte(content), 0o600); err != nil {
				t.Fatal(err)
			}
		}
	}
	plant("2")
	if ended, err := m.EndIf("obj_o", labels, 1); err != nil || ended {
		t.Fatalf("a session started again: %v %v", ended, err)
	}
	for _, file := range []string{path, log} {
		if _, err := os.Stat(file); err != nil {
			t.Errorf("%s is gone though its session was started again: %v", file, err)
		}
	}
	if _, err := m.EndIf("obj_o", map[string]string{HomeLabel: "mac-1"}, 2); code(err) != "conflict" {
		t.Errorf("another home's: %v", err)
	}
	if ended, err := m.EndIf("obj_o", labels, 2); err != nil || !ended {
		t.Fatalf("the same session: %v %v", ended, err)
	}
	for _, file := range []string{path, log} {
		if _, err := os.Stat(file); !os.IsNotExist(err) {
			t.Errorf("%s is still there: %v", file, err)
		}
	}
	if err := os.WriteFile(log, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	if ended, err := m.EndIf("obj_o", labels, 2); err != nil || ended {
		t.Fatalf("a session gone: %v %v", ended, err)
	}
	if _, err := os.Stat(log); err != nil {
		t.Errorf("the log of a session gone was taken: %v", err)
	}
	if _, err := m.EndIf("obj_o", labels, 0); code(err) != "invalid_params" {
		t.Errorf("no pid: %v", err)
	}
}

func TestSpawnChecksItsParams(t *testing.T) {
	m, _ := fixture(t)
	for name, req := range map[string]SpawnRequest{
		"missing cwd":   {Tile: "obj_f", Cwd: filepath.Join(m.Home, "nope")},
		"tile path":     {Tile: "../x"},
		"label value":   {Tile: "obj_f", Labels: map[string]string{"canvas.home": "a b"}},
		"env name":      {Tile: "obj_f", Env: map[string]string{"A=B": "x"}},
		"env value nul": {Tile: "obj_f", Env: map[string]string{"A": "x\x00y"}},
	} {
		if _, _, err := m.Spawn(req); code(err) != "invalid_params" {
			t.Errorf("%s: %v", name, err)
		}
	}
	if _, _, err := (&Manager{}).Spawn(SpawnRequest{Tile: "obj_f"}); code(err) != "unavailable" {
		t.Errorf("no session runner: %v", err)
	}
}

// `zmx list` lines: other sessions are left out, labels kept, one that didn't answer in time
// marked unreachable, and one zmx found dead (and deleted) left out. CRLF lines parse identically.
func TestParseListsCanvasSessions(t *testing.T) {
	out := "  name=dev\tpid=1\tclients=1\tcreated=1\tcwd=file://h/\n" +
		"→ name=canvas-obj_2\tpid=22\tclients=1\tcreated=1\tcwd=file://h/\tcmd=bash -l\tended=5\texit_code=0\tcanvas.home=mac-1\tcanvas.tile=obj_2\n" +
		"  name=canvas-obj_1\terr=Timeout\tstatus=unreachable\n" +
		"  name=canvas-obj_3\terr=ConnectionRefused\tstatus=cleaning up\n"
	for name, text := range map[string]string{
		"lf":   out,
		"crlf": strings.ReplaceAll(out, "\n", "\r\n"),
	} {
		t.Run(name, func(t *testing.T) {
			got := Parse(text)
			if len(got) != 2 || got[0].Name != "canvas-obj_1" || got[1].Name != "canvas-obj_2" {
				t.Fatalf("sessions %+v", got)
			}
			if !got[0].Unreachable || got[0].PID != 0 || got[0].Tile != "obj_1" {
				t.Errorf("unreachable session %+v", got[0])
			}
			if got[1].PID != 22 || got[1].Clients != 1 || got[1].Labels[HomeLabel] != "mac-1" || got[1].Labels["canvas.tile"] != "obj_2" || len(got[1].Labels) != 2 || got[1].Unreachable {
				t.Errorf("session %+v", got[1])
			}
		})
	}
	if len(Parse("no sessions found in /tmp/zmx-1000\n")) != 0 {
		t.Error("an empty list should parse empty")
	}
}

func TestWindowsEnvAndProgramHelpers(t *testing.T) {
	base := []string{
		`Path=C:\Windows\System32;C:\Windows`,
		`CMUX_SOCKET_PATH=C:\old\cmux.sock`,
		`cmux_surface_id=obj_old`,
		`Zmx_Dir=C:\evil`,
		`FOO=old`,
	}
	merged := mergeEnviron(base, map[string]string{
		"PATH": `C:\easl\bin`,
		"foo":  "new",
	}, []string{"CMUX_"}, true, ";")
	if !slices.Contains(merged, `PATH=C:\easl\bin;C:\Windows\System32;C:\Windows`) {
		t.Errorf("merged PATH missing or wrong: %v", merged)
	}
	if !slices.Contains(merged, "foo=new") || slices.Contains(merged, "FOO=old") {
		t.Errorf("case-insensitive override failed: %v", merged)
	}
	for _, kv := range merged {
		key, _, _ := strings.Cut(kv, "=")
		if strings.HasPrefix(strings.ToUpper(key), "CMUX_") {
			t.Errorf("CMUX var not unset case-insensitively: %s", kv)
		}
		if key == "Path" {
			t.Errorf("duplicate mixed-case Path retained: %v", merged)
		}
	}

	enforced := setEnvEntry(merged, "ZMX_DIR", `C:\safe\zmx`, true)
	zmxCount := 0
	for _, kv := range enforced {
		key, val, _ := strings.Cut(kv, "=")
		if strings.EqualFold(key, "ZMX_DIR") {
			zmxCount++
			if key != "ZMX_DIR" || val != `C:\safe\zmx` {
				t.Errorf("unexpected ZMX_DIR entry: %s", kv)
			}
		}
	}
	if zmxCount != 1 {
		t.Errorf("expected 1 ZMX_DIR entry, got %d in %v", zmxCount, enforced)
	}

	for _, c := range []struct {
		argv0, prog string
		want        bool
	}{
		{`C:\Users\Tim\AppData\Roaming\npm\claude.cmd`, "claude", true},
		{`C:\Program Files\Codex\CODEX.EXE`, "codex", true},
		{`omp.BAT`, "omp", true},
		{`C:/Tools/gemini.exe`, "gemini", true},
		{`C:\Windows\System32\cmd.exe`, "claude", false},
	} {
		if got := matchProgram(c.argv0, c.prog, true); got != c.want {
			t.Errorf("matchProgram(%q, %q, true) = %v, want %v", c.argv0, c.prog, got, c.want)
		}
	}
}
