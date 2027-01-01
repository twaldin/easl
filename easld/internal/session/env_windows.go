//go:build windows

package session

import (
	"os"
	"path/filepath"
	"strings"
)

// Resources is easl's files directory on Windows: `%LOCALAPPDATA%\easl` for the current user,
// or `<home>\AppData\Local\easl` for another home path.
func Resources(home string) string {
	if local := os.Getenv("LOCALAPPDATA"); local != "" {
		if userHome, err := os.UserHomeDir(); err == nil && (home == "" || strings.EqualFold(filepath.Clean(home), filepath.Clean(userHome))) {
			return filepath.Join(local, "easl")
		}
	}
	if home == "" {
		return ""
	}
	return filepath.Join(home, "AppData", "Local", "easl")
}

// Env is the variables of terminal `tile`'s session on board `board`, rooted at `root` on Windows.
// POSIX shell integration variables (ZDOTDIR, PROMPT_COMMAND, BROWSER, Ghostty shell integration)
// are omitted on Windows.
func (o Owner) Env(board, tile, root string) map[string]string {
	env := map[string]string{
		"EASL_ENV":        "1",
		"EASL_SOCKET":     o.Socket,
		"EASL_TILE_ID":    tile,
		"EASL_BOARD_ID":   board,
		"EASL_BOARD_ROOT": root,
		"TERM":            "xterm-256color",
		"COLORTERM":       "truecolor",
	}
	if o.Resources != "" {
		env["PATH"] = filepath.Join(o.Resources, "bin")
		env["PYTHONPATH"] = filepath.Join(o.Resources, "clients", "python")
	}
	return env
}
