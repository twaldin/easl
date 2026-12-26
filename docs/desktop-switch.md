# What changes for a Mac app user

Each row is what a user of easl.app, the Mac app, finds when they open Easl Desktop on the same Mac. Missing features inside a board are not in it. How the two share a Mac is in [contracts.md](contracts.md#owned-terminals).

| Area | easl.app | Easl Desktop | The user |
| --- | --- | --- | --- |
| Boards | `~/Library/Application Support/Easl/boards`, served by the app | The same files, served by easl.app while it runs, else by the `easld` in the app | Finds them, in both |
| Running terminals | zmx in its default directory | The same directory, names, and labels | Finds them running, in both. None starts twice |
| Terminals on other machines | The app starts and ends them | `easld` never does | Sees them, and cannot start new ones |
| Open tabs | Folders in `open-boards.json` | A tab for each, at the first start. Then its own `session.json` | Finds them. Boards opened in easl.app later are in the switcher |
| Remote hosts | `remote-hosts.json`, `remote-boards.json` | Read into `recent.json` at the first use | Finds them in the list of machines |
| Views and drafts | `viewport/` and `composer/` | Its own files | Finds each board fitted, and drafts only in easl.app |
| Settings | `ui-settings.json`, and `defaults` for the board and export folders, lasso, diagonal scrolling, and zoom past 100% | `EaslDesktop/settings.json` | Sets them again. Some have no counterpart |
| Shortcuts | In `ui-settings.json` | `easl/shortcuts.json`, in another form | Records each again |
| Browser tiles | WebKit, always there | Chrome, Chromium, or Edge | Installs one |
| Logins and extensions | WebKit profiles and Safari extensions | Its own Chrome profiles | Signs in again, without the extensions |
| Notifications | Allowed for `net.waldin.easl` | Asks for `sh.easl.desktop` | Allows them again |
| Microphone, camera, automation, folders | Granted to `net.waldin.easl` | Asks again | Allows them again |
| `easl` command, agent hooks, skills | In each terminal, from the app | The same, from this app. A terminal keeps those of the app that started it | Keeps easl.app until its terminals have ended |
| omp extension | A link into `easl.app` | `~/.local/share/easl/extensions/omp/easl.ts` | Links it again before deleting easl.app |
| zmx | From Homebrew | In the app. One from Homebrew goes first, as in easl.app | Does nothing |
| Bun | From Homebrew or its installer | The same | Does nothing |
| Homebrew | The cask `easl` | The cask `easl-desktop` | Installs it beside the other |
| Both open | Quits again while Easl Desktop has the boards | Shows the boards of easl.app, read only while that runs | Quits easl.app to edit here, or Easl Desktop to go back |
| macOS | 14 or later, Apple silicon | The same | Loses nothing |

## On Linux

There was no Mac app to replace. The archive brings `easld`, zmx, and the `easl` command. Agents' states and the `easl` command need [Bun](https://bun.sh).
