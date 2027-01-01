package session

// Owner is an easld that runs the terminals of its boards itself (`--own-terminals`, docs/contracts.md
// "Owned terminals"): what it puts in their sessions. A hosted terminal's session gets the same,
// pointed at a Mac's relayed sockets instead (HostedTerminal.spawnParams); the shared fixture
// Tests/Fixtures/terminal-env.json holds both to it.
type Owner struct {
	// Socket is easld's own socket (`EASL_SOCKET`): the agents' integrations report there, and
	// spool beside it (`agent-reports/`, which easld replays) while it is away.
	Socket string
	// Home is easld's home, the sessions' `canvas.home` (Label): a session labelled with another
	// home is never taken over or ended.
	Home string
	// Resources is easl's files for agents on this machine (Resources).
	Resources string
}

// Request is the spawn of owned terminal `tile`'s session on board `board`, rooted at `root` on
// this machine: `command` in the login shell, in `cwd` (else the root), with its variables (Env)
// over easld's own environment less its cmux variables (cmuxPrefix), and its labels.
func (o Owner) Request(board, tile, root, cwd string, command []string) SpawnRequest {
	if cwd == "" {
		cwd = root
	}
	return SpawnRequest{Tile: tile, Command: command, Cwd: cwd, Env: o.Env(board, tile, root), Labels: o.Labels(board, tile), Unset: []string{cmuxPrefix}}
}

// cmuxPrefix names a terminal's cmux variables (CMUX_SOCKET_PATH, its surface and workspace, the
// socket's password). easld started in an easl tile has that tile's: no owned session gets them.
const cmuxPrefix = "CMUX_"

// Labels are the owner labels of terminal `tile`'s session on board `board` (OwnerLabels).
func (o Owner) Labels(board, tile string) map[string]string {
	return map[string]string{"canvas.board": board, "canvas.tile": tile, HomeLabel: Label(o.Home)}
}

// Label is a path as a zmx label value, which allows only `[A-Za-z0-9._-]`: every other UTF-8
// byte becomes `_` (HostedTerminal.homeLabel).
func Label(path string) string {
	out := []byte(path)
	for i, c := range out {
		if !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' || c == '.' || c == '_' || c == '-') {
			out[i] = '_'
		}
	}
	return string(out)
}
