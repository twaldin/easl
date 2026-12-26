# Installing easl

The [README](../README.md#install) has the downloads. [The app's manual](../clients/desktop/README.md#install-and-launch) says what each system needs, where files go, and how to uninstall. This page has what both apps share, and [easl.app](#easlapp), the Mac app before Easl Desktop.

## Language servers

Code tiles get hover, Go to Definition, Find References and Outline from a language server. Install the ones you want:

| Language | Server | Install |
| --- | --- | --- |
| Swift | sourcekit-lsp | Comes with Xcode or the Command Line Tools |
| Python | pyright | `npm install -g pyright` |
| TypeScript, JavaScript | typescript-language-server | `npm install -g typescript-language-server typescript@5` |
| Go | gopls | `go install golang.org/x/tools/gopls@latest` |
| Rust | rust-analyzer | `rustup component add rust-analyzer` |

Without one, Go to Definition, Find References and Outline answer by text search.

easl finds a server through your login shell, in this order:

1. the path in `EASL_LSP_<LANGUAGE>` (`EASL_LSP_SWIFT`, `_PYTHON`, `_TYPESCRIPT`, `_GO`, `_RUST`), if set;
2. the command on your login shell's PATH;
3. nvim's mason (`~/.local/share/nvim/mason/bin`), and `~/go/bin` for gopls;
4. `rustup which rust-analyzer` for rust-analyzer.

A server elsewhere (Zed's, a custom build) needs the variable, e.g. in `~/.zprofile`: `export EASL_LSP_RUST=/path/to/rust-analyzer`. easl looks again 30 seconds after a miss, so a server installed while it runs is picked up without a restart; a navigation panel without a server says where easl looked.

## easl.app

The Swift app for macOS 14 or later on Apple silicon. Easl Desktop opens the same boards.

### Install

Requires macOS 14 or later on Apple silicon. easl is signed with a Developer ID and notarized by Apple.

1. Install it with Homebrew. Installing by the full name trusts only this cask, so there's no `brew trust` step.
   ```sh
   brew install --cask twaldin/tap/easl
   ```
   `brew upgrade --cask easl` updates it; it quits easl first, and terminal tiles keep running. After installing, the cask clears the quarantine flag Homebrew puts on what it downloads, so easl opens without Gatekeeper's one-time "downloaded from the Internet" confirmation, also when an agent starts it. If clearing the flag fails, the install still succeeds and the first launch asks as before.
2. Or download `easl-<version>.zip` from the newest `v*` [release](https://github.com/twaldin/easl/releases), unzip it, move `easl.app` to `/Applications` and open it. It's notarized, so it opens like any downloaded app.
3. Install the runtime tools. Terminal tiles need zmx. The `easl` CLI, agent integrations, and host-file helpers need [Bun](https://bun.sh) 1.4.3 or later on each host.
   ```sh
   brew install neurosnap/tap/zmx oven-sh/bun/bun
   ```
   The Python SDK needs Python 3.11 or later; macOS's own `python3` is 3.9 (`brew install python` for a newer one).
4. Optional, for omp: link the easl extension. omp then reports its state, drives follow tiles, and gets the easl skill.
   ```sh
   mkdir -p ~/.omp/agent/extensions
   ln -sf /Applications/easl.app/Contents/Resources/extensions/omp/easl.ts ~/.omp/agent/extensions/easl.ts
   ```
5. Optional, for code navigation: install the language servers you want (sourcekit-lsp, pyright, typescript-language-server, gopls, rust-analyzer). Without one, Go to Definition, Find References and Outline answer by text search. [Language servers](#language-servers) has the install commands and how easl finds a server.

**Updates.** easl.app checks [easl.sh](https://easl.sh/latest.json) a minute after launch and then daily. When a newer version is out, an **Update** button appears at the top right of the window (easl › Check for Updates… checks now). Update downloads the release, checks its SHA-256 as the installer does and its signature and notarization, then quits easl, replaces the app where it is and reopens it; terminal tiles keep running. A Homebrew install updates the same way, and `brew outdated` lists easl until `brew upgrade --cask easl` catches Homebrew's record up.

### Boards

To create a fresh, independent board, select a local board window and choose
File › Open Board… or the tab bar's + button. Click **New Folder**, name a folder **outside any
Git repository**, and choose **Open Board**. No existing easl data is required. A folder inside
a Git repository opens that repository's board instead; it does not create an independent board.
The picker operates on this Mac. While a remote board is active, **New Folder** is unavailable;
opening existing folders keeps its previous behavior.

To start in a different folder when opening easl from Finder, and use that folder as the starting
point for File › Open Board… and the tab bar's + button on local boards or with no board open,
set a default board directory:

```sh
defaults write net.waldin.easl canvas.boardDirectory -string "$HOME/Developer"
```

Use an existing absolute path or a `~/` path. Restart easl after changing it. An explicit `EASL_ROOT`,
command-line folder, or shell working directory still takes precedence at launch. The setting does
not move existing boards, restrict which folders can open, or change where board data is stored.
When a remote board is active, both pickers ignore this preference and retain their existing behavior.
Unset it with `defaults delete net.waldin.easl canvas.boardDirectory`; missing directories, files and
relative paths fall back to the usual home-folder launch and active-board picker behavior.

### Uninstall

1. End the terminal sessions first, or they keep running: `zmx list`, then `zmx kill <name>` for each `canvas-obj_…` session.
2. Delete `/Applications/easl.app`.
3. Delete `~/Library/Application Support/Easl/` (boards, including archived ones, `open-boards.json`, `get-started.json`, `updates/`), and any `~/Library/Application Support/Easl-stale-<time>/` beside it.
4. Delete the browser profiles: `~/Library/WebKit/net.waldin.easl/`, `~/Library/Caches/net.waldin.easl/`, `~/Library/HTTPStorages/net.waldin.easl*`. easl › Clear Browsing Data… clears website data, including extensions' page storage, but is not a substitute for removing these files.
5. `defaults delete net.waldin.easl` (export folder, lasso setting, window frames).
6. Delete `$(getconf DARWIN_USER_CACHE_DIR)net.waldin.easl` and, in `$(getconf DARWIN_USER_TEMP_DIR)`, `net.waldin.easl`, `easl-renders`, `easl-exports`, `canvas-gemini`.
7. Delete `~/.local/state/zmx/logs/canvas-obj_*.log`.
8. Remove the omp extension symlink `~/.omp/agent/extensions/easl.ts`, and `~/.claude/plugins/data/canvas-inline` if you used Claude Code.
9. Optional, the agents' own: Codex's `trust_level` entries for your repos in `~/.codex/config.toml`, and `~/.easl/compositions` if you or your agents wrote any.

easl edits no shell, agent or Ghostty config: Codex's hooks are a per-session override, not written to `~/.codex`. [contracts.md](contracts.md) "On-disk locations" lists every path.
