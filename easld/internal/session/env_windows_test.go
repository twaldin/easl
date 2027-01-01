//go:build windows

package session

import (
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

func TestOwnedEnvOnWindows(t *testing.T) {
	home := `C:\Users\Tim Space`
	resources := Resources(home)
	if resources == "" {
		t.Fatal("Resources returned empty")
	}
	owner := Owner{
		Socket:    `C:\Users\Tim Space\AppData\Local\easl\easl.sock`,
		Home:      `C:\Users\Tim Space\AppData\Local\easl`,
		Resources: resources,
	}
	got := owner.Env("brd_1", "obj_1", "C:/Users/Tim Space/repo")
	want := map[string]string{
		"EASL_ENV":        "1",
		"EASL_SOCKET":     owner.Socket,
		"EASL_TILE_ID":    "obj_1",
		"EASL_BOARD_ID":   "brd_1",
		"EASL_BOARD_ROOT": "C:/Users/Tim Space/repo",
		"TERM":            "xterm-256color",
		"COLORTERM":       "truecolor",
		"PATH":            filepath.Join(resources, "bin"),
		"PYTHONPATH":      filepath.Join(resources, "clients", "python"),
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("Env\n got %v\nwant %v", got, want)
	}
	for _, posix := range []string{"ZDOTDIR", "PROMPT_COMMAND", "BROWSER", "EASL_GHOSTTY_INTEGRATION"} {
		if _, ok := got[posix]; ok {
			t.Errorf("unexpected POSIX env var %s on Windows", posix)
		}
	}

	inherited := []string{
		`Path=C:\Windows\System32;C:\Windows`,
		`CMUX_SOCKET_PATH=C:\old\cmux.sock`,
		`cmux_surface_id=obj_old`,
		`USERPROFILE=C:\Users\Tim Space`,
	}
	req := owner.Request("brd_1", "obj_1", "C:/Users/Tim Space/repo", "", []string{"claude", "--model", "opus"})
	merged := map[string]string{}
	for _, kv := range environ(inherited, req.Env, req.Unset) {
		k, v, _ := strings.Cut(kv, "=")
		merged[strings.ToUpper(k)] = v
	}
	if wantPath := filepath.Join(resources, "bin") + `;C:\Windows\System32;C:\Windows`; merged["PATH"] != wantPath {
		t.Errorf("PATH = %q, want %q", merged["PATH"], wantPath)
	}
	if _, ok := merged["CMUX_SOCKET_PATH"]; ok {
		t.Error("CMUX_SOCKET_PATH was not unset")
	}
	if _, ok := merged["CMUX_SURFACE_ID"]; ok {
		t.Error("cmux_surface_id was not unset case-insensitively")
	}
}
