# Making Easl Desktop the official easl

Nothing is switched yet. This says what must be true first, and what the day looks like. [desktop-switch.md](desktop-switch.md) lists what a Mac user would notice.

## Gates

All are green before the first step. "Today" is version 0.2.2 plus this branch.

| Gate | Measured by | Today |
| --- | --- | --- |
| Tim says it has enough parity and quality | Both apps side by side on one board, and a list of differences he accepts | Open |
| Nothing needs the Mac app | "Four things need the Mac app" is gone from the desktop README | Red: `easl render` of other tiles, `view.snapshot`, `agent.read` with `block`, call graphs |
| Boards on a Mac without the Mac app | On a Mac home with running agents, each is the same process after the switch, and after going back | Red: no `easld` in the macOS archive. One would start every agent twice, so the app refuses |
| Terminals on another machine (`props.host`) | One starts, restarts, and ends without the Mac app | Red: `easld` leaves them to a Mac |
| Settings, shortcuts, views, tabs, and hosts carry over | A test home from 0.3.14 opens with the same ones | Red: nothing is read |
| Web tiles on a Mac | They work on a Mac without Chrome, or Tim accepts that Chrome is needed | Red: Chrome, Chromium, or Edge only |
| macOS signing | A draft release is notarized, and opens on a Mac that never saw it | Yellow: the workflow is ready, but never ran with the certificate |
| Updates inside the app on macOS | An installed version updates itself and keeps its terminals | Red: a click opens the release's page |
| macOS versions | It starts and passes a board journey on macOS 14 and the newest | Unknown: only built and unit-tested, on macOS 15 |
| Journeys on a Mac | The board, terminal, and browser proofs run there for every release | Red: they run on Linux only |
| Speed on a Mac | No 50 ms stall on a 600-tile board | Unknown: budgets exist on Linux only |
| New Linux user | `tests/prove_install_x11.py` | Green |
| Licenses | Every Rust crate's notice is in the archives | Red: they have those of web libraries, and on Linux of fonts, `easld`, and zmx |

## Choices for Tim

| Choice | Proposal |
| --- | --- |
| Name and bundle ID | `easl.app` and `net.waldin.easl`. macOS should then keep its permissions, and the Mac app's updater and Homebrew can bring it |
| Version | One for all, above the last Mac release: its updater ignores lower ones. Linux and Windows apps look for `desktop-v*` tags, so keep those |
| Existing Mac users | Ask before switching. Some have automatic updates on, and would get another app while away |

## The day

| Step | What | Stop if |
| --- | --- | --- |
| 1 | Publish a last Mac release that says what comes and lets people stay | It has a new bug |
| 2 | Publish the new app as a prerelease, signed, under the final name and version | A gate turns red |
| 3 | Install it over the Mac app on a test Mac, by hand, through the old updater, and with Homebrew | A board, agent, or setting is missing |
| 4 | Go back to the Mac app on that Mac | A board or agent is missing |
| 5 | Tim switches his own Macs and works | He wants to go back |
| 6 | Make it the latest release. Change the cask, README, install page, and docs | A download fails its checksum |
| 7 | Change `easl.sh/latest.json`, which offers it to everyone | Someone lost work |

Steps 1 to 5 change nothing for other people.

## Going back

| Who | How |
| --- | --- |
| Everyone, before step 6 | Nothing to do |
| New downloads | Point the cask, install page, and `latest.json` at the last Mac release again |
| Someone who switched | Install the last Mac release over it. A lower version is never offered as an update |
| Boards | Both apps read the same files. Copy the folder before step 3 and step 5 |

No release may write boards that the last Mac release cannot read while that one is supported.

## What stays of the Mac app

| What | Until |
| --- | --- |
| The last release and its download | It stays |
| Fixes for lost work and security | No gate has turned red over several desktop releases, and Tim agrees |
| `Sources/`, its tests, and `release.yml` | The same moment. A tag keeps them |
| `easld`, the `easl` command, hooks, skills, and SDKs | They are shared, and stay |
