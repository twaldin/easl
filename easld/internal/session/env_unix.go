//go:build !windows

package session

import "strings"

// Resources is easl's files for agents under the user's `home`, `~/.local/share/easl`
// (HostedTerminal.resources), which scripts/offload-setup.sh installs: bin, clients, extensions,
// skills, Ghostty's shell integration.
func Resources(home string) string { return home + "/.local/share/easl" }

// Env is the variables of terminal `tile`'s session on board `board`, rooted at `root` on this
// machine: HostedTerminal.spawnParams' (with LoginSession.tileShellIntegration of no inherited
// environment, as there; Spawn puts this PATH before easld's own), with easld's socket and the
// board's root, and without the cmux variables (no browser relay reaches an owned session).
// Ghostty's shell integration is always named: the shell scripts load it only if it is there.
func (o Owner) Env(board, tile, root string) map[string]string {
	env := tileShellIntegration(o.Resources)
	env["PATH"] = o.Resources + "/bin"
	for key, value := range map[string]string{
		"EASL_ENV":        "1",
		"EASL_SOCKET":     o.Socket,
		"EASL_TILE_ID":    tile,
		"EASL_BOARD_ID":   board,
		"EASL_BOARD_ROOT": root,
		// zmx's sessions have no xterm-ghostty terminfo of their own here.
		"TERM":      "xterm-256color",
		"COLORTERM": "truecolor",
	} {
		env[key] = value
	}
	env["EASL_GHOSTTY_INTEGRATION"] = o.Resources + "/ghostty/shell-integration"
	return env
}

// tileShellIntegration is LoginSession.tileShellIntegration of an empty inherited environment:
// easl's `bin/` first on PATH, its Python client on PYTHONPATH, its zsh integration as ZDOTDIR
// and its bash integration in PROMPT_COMMAND, and its `open` shim as BROWSER.
func tileShellIntegration(resources string) map[string]string {
	bin := resources + "/bin"
	return map[string]string{
		"PATH":           bin + ":/usr/bin:/bin",
		"PYTHONPATH":     resources + "/clients/python",
		"ZDOTDIR":        resources + "/extensions/shell/zsh",
		"BROWSER":        bin + "/open",
		"PROMPT_COMMAND": ". '" + strings.ReplaceAll(resources+"/extensions/shell/bash/easl.bash", "'", `'"'"'`) + "'",
	}
}
