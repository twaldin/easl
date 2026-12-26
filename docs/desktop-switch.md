# What changes for a Mac app user

Each row is something a user of the Mac app (0.3.14) would lose or have to do if Easl Desktop replaced it as it is today. It comes from reading both apps' code, not from a switch on a Mac. Missing features inside a board are the parity list's, not this one's. The gates are in [desktop-release-plan.md](desktop-release-plan.md).

| Area | Mac app | Easl Desktop today | The user would |
| --- | --- | --- | --- |
| Boards | `~/Library/Application Support/Easl/boards`, served by the app itself | The same files, but served by the Mac app or an `easld` that the macOS archive lacks | Lose boards on the Mac until the Mac app runs |
| Running terminals | zmx in its default directory | `easld` looks in `Easl/zmx` | Get a second copy of each agent. The app now refuses to start `easld` there |
| Terminals on other machines | The app starts and ends them | `easld` never does | Not start new ones |
| Open tabs | Folders in `open-boards.json` | Its own `session.json`. `easld` cannot read the Mac app's list | Open each board again |
| Views and drafts | `viewport/` and `composer/` | Its own files | Find each board fitted, and drafts gone |
| Remote hosts | `remote-hosts.json`, `remote-boards.json` | `recent.json` | Enter each host again |
| Settings | `ui-settings.json`, and `defaults` for the board and export folders, lasso, diagonal scrolling, and zoom past 100% | `EaslDesktop/settings.json` | Set them again. Some have no counterpart |
| Shortcuts | In `ui-settings.json` | `easl/shortcuts.json`, in another form | Record each again |
| Browser tiles | WebKit, always there | Chrome, Chromium, or Edge | Install one |
| Logins and extensions | WebKit profiles and Safari extensions | Its own Chrome profiles | Sign in again, and lose the extensions |
| Notifications | Allowed for `net.waldin.easl` | Asks for `sh.easl.desktop` | Allow them again |
| Microphone, camera, automation, folders | Granted to `net.waldin.easl` | Asks again | Allow them again |
| `easl` command | In each terminal, from the app | On a Mac, from the Mac app only | Lose it with the Mac app |
| Agent hooks and skills | From the app's bundle | The same | Lose agent states |
| omp extension | A link into `/Applications/easl.app` | Not in the bundle | Link it again |
| zmx and Bun | From Homebrew | The same. Opened from Finder, `easld` would not find Homebrew's zmx | Set `PATH`, or have no terminals |
| Homebrew | The cask `easl` | None | Install by hand. `brew uninstall` would look for `easl.app` |
| Updates | Checks, installs, and reopens by itself | Looks once a day; a click opens the page | Download and move each version |
| The old updater | Takes only `easl.app` with the same Team ID and a higher version | `easl-desktop.app`, 0.2.2 | Never be offered the new app |
| Automatic updates | Install while the user is away | None | Get another app without asking, once it is offered |
| Name | easl | Easl Desktop, a second app beside the first | Remove the old one, or run both |
| Signing | Developer ID, notarized | Ad hoc. The next release is notarized if the secrets are set | Use **Open Anyway** |
| macOS | 14 or later | Not stated or tested | Find out by trying |
| Intel | Not supported | Not supported | Lose nothing |

## On Linux

There was no Mac app to replace. The archive now brings `easld`, zmx, and the `easl` command. Agents' states and the `easl` command still need [Bun](https://bun.sh) installed.
