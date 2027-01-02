<a href="https://easl.sh"><img src=".github/social-card.png" alt="easl. the board your agents build on. for coding agents. macOS, Windows, Linux. easl.sh · github.com/twaldin/easl" width="100%" /></a>

# the board your agents build on.

hold ctrl+alt (⌃⌥⌘ on a mac) and click a box in a diagram, an element on a page or an item in a note, and your agent gets it with the next prompt. agents run in real terminals on one infinite board, beside your code, call graphs, a browser and html pages.

The diagram, the page and the note are each in another window. The answer scrolls away.

![An easl board with made-up work: agent terminals, a call graph, a live web page with one of its rows outlined, code, a question to answer and a note. The prompt at the bottom names a line of code, a row of the page and a function.](docs/media/desktop.webp)

Why I built easl, and a video of Claude Code explaining it on the board: [the launch post](https://tim.waldin.net/blog/2026-10-04-easl).

- **click what you mean into the next prompt.** Hold ctrl+alt (⌃⌥⌘) and click a shape, a DOM element, a note paragraph or list item, a line of code or a command's output. It becomes a chip in the prompt, and that terminal's agent gets it with what you write. For an agent without easl hooks, **Paste Mentions into Terminal** pastes it.
- **real terminals.** Your own `claude`, `codex` or any CLI, logged in as you, with the colors and font of your Ghostty config. For Claude Code and Codex, a wrapper on the tile's PATH adds easl's hooks for that session only.
- **your code, with your language server.** Code tiles of the whole file, with go to definition, references, an outline and a git gutter against your branch. Reviews of what changed, to stage or discard line by line. Call graphs of who calls what, which follow the code.
- **a browser your agents drive.** Browser tiles on your own Chrome or Chromium. Claude Code, Codex and any CLI use `easl browser` (open, snapshot, click, type, eval, screenshot); omp uses its `browser` tool.
- **notes, html pages and drawing.** Notes you type in, sandboxed HTML pages agents write, and shapes, arrows and ink from you or the agent.
- **who needs you, at every zoom.** A ring and a bubble on the terminal that waits for you, and a panel with your questions, agents, pull requests and whatever else you feed it.
- **agents keep running when you quit.** Terminals live in [zmx](https://github.com/neurosnap/zmx) sessions. Quit, crash or update easl and they keep working. Boards on another machine open over SSH.
- **an opt-in Messages group.** Create it with `easl messages init --board <id>`. Use `easl messages` to read shared updates and find live agents, `easl messages post "update"` or `easl messages reply <note-id> "reply"` to write on the canvas, and `easl tell` when you want to reach an agent directly.

**works with** Claude Code, Codex, opencode and Gemini CLI (before 0.60) with no setup, [omp](https://github.com/can1357/oh-my-pi) with one symlink, and any other CLI by pasting.

A native app for macOS, Windows and Linux, written in Rust with GPUI, with no AI of its own. Free, MIT. Details on [easl.sh](https://easl.sh) and in the [app's manual](clients/desktop/README.md).

## install

Download it once. It updates itself from then on.

| | Download | Then |
| --- | --- | --- |
| **macOS** 14 or later, Apple silicon | [easl-desktop-macos-arm64.zip](https://github.com/twaldin/easl/releases/latest/download/easl-desktop-macos-arm64.zip) | Unzip it and move the app to Applications. It is signed and notarized. |
| **Windows** x64 | [easl-desktop-windows-x64.zip](https://github.com/twaldin/easl/releases/latest/download/easl-desktop-windows-x64.zip) | Unzip it and open `easl-desktop-launcher.exe`. It shows boards on another machine, over SSH or from WSL. |
| **Linux** x64 | [easl-desktop-linux-x64.tar.gz](https://github.com/twaldin/easl/releases/latest/download/easl-desktop-linux-x64.tar.gz) | Unpack it and run `install-linux.sh`. No root. |

On macOS and Linux one command does the same, after it checks the SHA-256 ([read the script](https://easl.sh/install.txt)):

```sh
curl -fsSL https://easl.sh/install | sh
```

Or on macOS with Homebrew: `brew install --cask twaldin/tap/easl-desktop`.

The `easl` command that agents use needs [Bun](https://bun.sh) 1.4.3 or later, and browser and HTML tiles need Chrome or Chromium. For omp and for language servers, see [docs/install.md](docs/install.md).

## first steps

1. Open easl and make a board: **New Board** (Ctrl+Alt+N, ⌃⌥⌘T on a Mac), or **Open Board** on a folder you work in.
2. Press Ctrl+T (⌘T) for a terminal and run your agent: `claude`, `codex`, `opencode`, or `omp`.
3. Press Ctrl+Shift+P (⌘P), type the name of a file and press Enter. Hold ctrl+alt (⌃⌥⌘) and click a line of it. It is now in the prompt at the bottom.
4. Press Ctrl+Shift+I (⌘I), ask something about it, and press Ctrl+Enter (⌘↩).
5. H opens the panel of what needs you. Ctrl+Shift+P goes to anything else too: tiles, boards, a line of code.

## the mac app before it

`easl.app`, written in Swift, came first and stays available for Macs: [docs/install.md](docs/install.md#easlapp) has how to install, update and remove it, and [docs/guide.md](docs/guide.md) describes it. New work goes into the app above. It opens the same boards.

## build from source

[clients/desktop/README.md](clients/desktop/README.md#build-and-package-locally) has the app, with Rust's `cargo`. The host of the boards, `easld`, builds with Go: `cd easld && go build ./cmd/easld`.

`easl.app` needs the Command Line Tools; Xcode is not required. Client generation, the omp extension, and host-file tests need [Bun](https://bun.sh) 1.4.3 or later. The Python SDK's tests need Python 3.11 or later.

```sh
swift build                    # debug build
scripts/bundle.sh release      # assemble .build/easl.app (ad-hoc signed)
swift run CanvasCoreTests      # test suite (an executable target; see Package.swift)
bun scripts/gen-clients.ts     # regenerate the Python/TS clients from schema/easl-api.json
```

`scripts/dev.sh` runs an isolated development instance of it. See [docs/testing.md](docs/testing.md).

## docs

- [clients/desktop/README.md](clients/desktop/README.md): the app's manual.
- [docs/guide.md](docs/guide.md): every feature of `easl.app`, from mentions to the agent API.
- [docs/install.md](docs/install.md): language-server lookup and the full uninstall.
- [docs/design.md](docs/design.md): the design record: principles, architecture and decisions.
- [docs/contracts.md](docs/contracts.md): the API, tile and scene contracts.
- [docs/testing.md](docs/testing.md): behavior tests and a development instance.
- [docs/releasing.md](docs/releasing.md): signing, notarizing and publishing a release.
- [skills/easl/SKILL.md](skills/easl/SKILL.md): how agents work on the board.

## support

Bugs and questions go in [GitHub issues](https://github.com/twaldin/easl/issues). To contribute, build and run the tests above and open a pull request. Report vulnerabilities privately, as [SECURITY.md](SECURITY.md) describes.

## license

MIT. See [LICENSE](LICENSE). easl builds on [Ghostty](https://ghostty.org), [tree-sitter](https://tree-sitter.github.io), [swift-markdown](https://github.com/swiftlang/swift-markdown) and [zmx](https://github.com/neurosnap/zmx); [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) lists every third-party component and its license, including GNU libintl's LGPL 2.1 terms.
