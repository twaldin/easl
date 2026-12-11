# Easl read-only desktop viewer

This standalone Rust workspace opens an API v2 board in a native GPUI window. It shows host geometry and static previews, not running terminals or pages. The viewer does not attach a client, open a board on the host, write through the API, or save a board.

The board is drawn in neutral grays on near-black, with no tinted surfaces. Each group shows a frame and its title, and each tile a header with its title inside a quiet hairline edge. A tile too small or too far out to show its title is square, with an outline that has at least 3:1 contrast against the board, a group, or a tile it overlaps. A selected tile, group, shape, or arrow has a 2 px accent ring. A tile shows its preview line only if the whole line fits under its header. Text is antialiased in grayscale on every platform, as on macOS. `src/palette.rs` holds every color, and its tests keep the grays untinted and text, rings, and outlines within WCAG contrast.

Over the host's socket, directly or through a relay process such as `ssh`, the viewer subscribes before reading the board. Object changes prompt a fresh snapshot of the same board. The host handles one request at a time, so after a read that takes more than about 13 ms, the viewer waits three times as long as that read took, up to a second, before it reads again. A stream of edits then cannot fill the host's time with the viewer's reads. A closed board keeps its last view with a stale label and updates when the host reopens it. If the host is still closing the board, the viewer rechecks once and keeps listening for edits on the same subscription. If the connection stops, the last view stays visible and says it is disconnected. Press `r` to retry the same link and board when the viewer offers a retry. The viewer does not reconnect on its own.

A malformed response or one over 32 MiB stops updates rather than displaying a partial board.

## Build and open

From `clients/desktop`, build with Rust 1.100.0:

```sh
cargo build --locked --release -j 4
```

On Linux, `.cargo/config.toml` loads fontconfig at run time (`RUST_FONTCONFIG_DLOPEN`), so the build needs neither `pkg-config` nor fontconfig's headers. It still links GPUI's X11 and Wayland libraries: on Debian or Ubuntu, install `libxkbcommon-x11-dev libxcb1-dev libwayland-dev libvulkan-dev`.

Pass the ID of a board already open on its host, and one way to reach that host. Connect to the host that owns the board, not to an app that displays it in a remote tab. The viewer never looks up a socket or board in your environment.

On Linux or macOS, the host's own socket is an absolute path to a private Unix socket:

```sh
./target/release/easl-desktop --socket /absolute/private/easl.sock --board brd_EXAMPLE
```

On any platform, including Windows, `--ssh` reaches a host over SSH the way the Mac app opens remote boards. It runs the `ssh` on your `PATH` (OpenSSH; Windows 10 and 11 ship `ssh.exe`) and speaks to the host's socket through `nc -U -N` on the host, so the host needs OpenBSD netcat or another `nc` whose `-N` closes the socket when its input ends:

```sh
easl-desktop --ssh tim@deckbox --board brd_EXAMPLE
```

This runs `ssh -T -o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=10 -o ServerAliveCountMax=3 -- tim@deckbox nc -U -N "$HOME"/.local/state/easl/easl.sock`. SSH never prompts: use a key or agent that logs in without one. The target is a tailnet name, an ssh config alias, a host name, or an IP address, optionally after `user@`. The viewer refuses a target that is empty, starts with `-`, or contains whitespace, control characters, shell metacharacters, or a `/`. It also refuses a `:` anywhere but in a host that is an IPv6 address, so it never passes a URI such as `ssh://host` or `ssh:host`. `--host-socket PATH` names another socket on the host. A leading `~/` stands for the host's `$HOME`, and the rest of the path is quoted for the host's shell, so spaces and quotes stay part of the path. The viewer refuses a host socket that is empty, starts with `-`, or contains a control character.

`--relay COMMAND` runs any other command whose stdin and stdout are the host's socket, for example a host in WSL2 on the same Windows PC:

```sh
easl-desktop.exe --relay "wsl.exe -e nc -U -N /home/you/.local/state/easl/easl.sock" --board brd_EXAMPLE
```

The viewer splits `COMMAND` into words itself and never runs a shell. Whitespace separates words. Text in single quotes is literal. In double quotes, only `\"` and `\\` are escapes. A backslash anywhere else is literal, so Windows paths need no quotes unless they contain spaces. The first word, the program, cannot be empty, but later words can.

A relay lives as long as its link. The viewer drains its stderr as it runs, so a chatty relay cannot stall, and keeps the end of it. When the link fails, the viewer stops the relay and waits for it to exit. Its error then names the relay's failing exit status, if the relay exited on its own, and the last line the relay wrote to stderr, such as ssh's reason for failing to connect. A relay the viewer leaves is killed, even one that would run on after its input ends. Pressing `r` starts a new relay only once the viewer has killed and reaped the old one, and pressing it again before then does nothing. Closing the window quits the viewer only once its relay is gone the same way. On Windows, a relay opens no console window. The first reply over a relay may take up to 20 s, to allow for ssh's connection and login.

The window fits the snapshot on open. Press Home to fit it again. Fit can zoom below 10% for wide boards. Click to select a preview, or press Escape to clear selection. Scroll, hold Space and drag, or use the arrow keys to pan. Hold Ctrl (Command on macOS) while scrolling to zoom around the pointer. Press `1`, `2`, `3`, or `4` for 10%, 25%, 50%, or 100%, or `q` to close the window. Shape and arrow outlines show only their bounds and do not intercept clicks. Selection never takes keyboard input away from the canvas. Shortcuts ignore Ctrl, Alt, Command (Super on Linux), and Shift chords except Shift+`n`. If your layout needs Shift to type a shortcut character, GPUI counts it as part of the character, not a chord. For example, Shift can type `1`–`4` on French AZERTY.

Live updates and retry keep your pan and zoom. Retry uses the host's current revision, even if the board file was restored from an older copy. Selection follows the object ID and clears if the object is deleted or archived.

When questions on the board wait on you, the footer shows `Needs you (N) · H`. Press `h` or click it to open the drawer on the right, and press Escape to close it. The drawer lists each open ask in reading order with its question, asker, and the model reported by the asker's terminal. The highlighted row also lists the options, the asker's reasons, the recommended option, any valid expiry, and the ask's context. A tile reference shows its title or ID if untitled. A missing tile shows its ID followed by `(gone)`. Click a context chip that points to a drawable tile to select and center it without closing the drawer or moving the highlight. Other references are text only.

Use ↑/↓ or `k`/`j` to move the highlight, then press Enter to select that ask. You can also click a row. Press `n` or Shift+`n` to select the next or previous open ask without changing whether the drawer is open. Selecting an ask on the canvas centers it in the visible area at the current zoom. An `off-canvas` ask can be selected without moving the view.

An ask leaves the drawer once the host answers, cancels, expires, or archives it. The highlight stays on the same ask across updates while that ask remains open. If the highlighted ask leaves, the highlight stays on the same row, or moves to the last row when the list gets shorter. The list comes from the same snapshot as the canvas, so it stays while the view is stale and updates with the next live snapshot or retry.

The Linux build enables GPUI's X11 and Wayland backends. The macOS build uses font-kit and runtime Metal shaders. Windows uses GPUI's native Direct3D renderer. Build it on Windows with Visual Studio 2022's MSVC tools and the Windows SDK, whose `fxc.exe` GPUI finds through the registry, `PATH`, or `GPUI_FXC_PATH`. It cannot be cross-compiled from Linux. Add `RUSTFLAGS="-C target-feature=+crt-static"` to link the C runtime statically, so the `.exe` runs without the Visual C++ redistributable. The `desktop` workflow (`.github/workflows/desktop.yml`) builds and tests the viewer on `windows-2025` and `ubuntu-24.04` and uploads both binaries as artifacts. On Windows, reach a host with `--ssh` or `--relay`, since `--socket` needs Unix sockets. To inspect a saved snapshot instead, capture a host's `board.get` response as one newline-terminated API v2 reply to request ID `easl-viewer-board`, then pass the file with `--reply FILE --board BOARD_ID`.

## Verify in private

The Rust contract and stream tests do not need GPUI or a display. `stdio_transport` runs on every platform: it spawns relays, including one given `--ssh`'s exact arguments, from its own test binary:

```sh
cargo test --locked --release -j 4 --no-default-features --lib --test contract --test live_transport --test stdio_transport
```

To check the viewer's labels, camera, keyboard navigation, and command line, run `cargo test --locked --release -j 4 --bin easl-desktop`.

On Linux, run the native check with the built viewer, an existing `easld` binary, Python with Pillow, Xvfb, xauth, xdotool, and FFmpeg with `x11grab`. The kernel must let unprivileged users create user, network, and mount namespaces, and `/tmp/.X11-unix` must exist, as systemd creates it at boot. In a container without it, run `mkdir -m 1777 /tmp/.X11-unix` first. Give the script a new output directory. It serves only a synthetic board in a private daemon home and renders it in a private X11 display, inside its own user, network, and mount namespaces. Do not supply a live socket or board file.

The native check also needs Mesa's lavapipe Vulkan driver. The script looks for `lvp_icd*.json` in `/usr/share/vulkan/icd.d`.

```sh
python3 tests/prove_x11.py \
  --viewer "${CARGO_TARGET_DIR:-$PWD/target}/release/easl-desktop" \
  --easld /absolute/path/to/easld \
  --out /absolute/path/to/new-evidence
```

The replay also runs the viewer with `GPUI_X11_SCALE_FACTOR` set to 1, 1.25, 1.5, and 2. At each scale, every side of a titled tile must have an edge as many device pixels wide as GPUI's own 1 px border. A selected tile, shape, and arrow must each have one ring as wide as GPUI's 2 px border on every side, and selecting the tile must not move anything inside its ring. Selected, a 35 px tile, the shortest with a whole corner below its header, must have the same top corners, pixel for pixel, as a 34 px tile. A tile too short for a whole corner below its header must paint its header only where a click selects it.

To replay the Needs you drawer instead, add `--drawer`. The replay checks the highlighted ask's options, recommendation, expiry, and context at 960×660 and at 220 px wide. It clicks context chips to check that only a drawable tile can change the selection or camera. It also checks keyboard navigation, ignored modifier chords, and host cancellations while the drawer is open. The command fails if the viewer sends anything other than `events.subscribe` and `board.get`. It uses software rendering and `EASL_CAPTURE_VIEWER_LIB_DIR` as described below.

To prove the `--ssh` link instead, add `--ssh`. Like `--drawer`, it uses software rendering and `EASL_CAPTURE_VIEWER_LIB_DIR`. A private `easld` serves the synthetic board on a socket under a private home, and a fake `ssh` comes first on the viewer's `PATH`. The fake `ssh` fails unless the viewer passes exactly the arguments above. It has `/bin/sh`, with `HOME` set to that private home, split the remote command as `sshd` would. It then relays stdin and stdout to the socket the command names, as `nc -U` does, but keeps the socket open once its stdin ends, so that only the viewer can end it. Each fake `ssh` records any earlier relay that still has a process, even an unreaped one. The journey checks these steps:

1. The viewer refuses `--ssh -oProxyCommand=false`, `--ssh ssh:deckbox`, `--ssh urn:example:host`, and `--ssh mailto:fixture@example.test` with exit status 2, without opening a window or starting `ssh`.
2. The board opens live over the relay, and a host edit reaches the viewer.
3. When the relay is killed, the board stays visible, the footer turns stale, and the viewer reaps the relay. The viewer's error names the relay's signal.
4. Pressing `r` starts one new relay, which loads the host's latest revision. `q` then closes the viewer, which exits only once that relay is killed and reaped.
5. A `--host-socket` with a space and a quote, `~/easl state/it's.sock`, reaches the same host.
6. A board the host does not have shows as unavailable while its link stays up. Pressing `r` three times at once starts exactly one new relay, which finds the board unavailable again.
7. No relay starts while an earlier one still has a process, no relay outlives its viewer, and each relay carries only `events.subscribe` and `board.get` for its board.

The default replay, `--drawer`, and `--ssh` write `receipt.json` with `ok` false before they start the private display, then replace the whole file with the result when they end. The private Xvfb listens only on an abstract socket in the command's network namespace. It creates nothing in `/tmp`, and its socket goes away when Xvfb exits, even if it is killed. In its mount namespace, the command covers `/tmp/.X11-unix` with an empty, read-only file system, so that once Xvfb exits, its clients cannot reach an X11 socket on the host there either. The rest of `/tmp` is the host's. Without `/tmp/.X11-unix`, there is nothing to cover, and a host display could create it during the run, so the command fails before it starts anything. On SIGINT, SIGTERM, or SIGHUP, every mode stops the Xvfb, `easld`, viewers, and socket relay thread it started, then removes its scratch directory in `/tmp`. If a signal skips that removal, the command removes the directory again as it exits. A signal that arrives while the command makes or removes that directory, starts or stops a process or the thread that relays the viewer's socket, or writes a file takes effect once that step is done. A signal that arrives while Xvfb starts takes effect once Xvfb reports its display. If Xvfb does not report it within 8 s, the command fails with that timeout instead of the signal. A process still running 4 s after SIGTERM gets SIGKILL. The default replay, `--drawer`, `--ssh`, and `--perf` record the signal as the failure, with `ok` false. If the command is already failing with an error when the signal arrives, that error stays the failure. Every mode prints `PASS` before it writes its passing `receipt.json` or `manifest.json`, and fails instead if the print fails or a signal interrupts it. A signal that arrives once the command starts writing a passing result is ignored, so a passing receipt or manifest always comes with exit status 0. SIGKILL cannot be caught: it leaves those processes running, the scratch directory in place, and the receipt or manifest as it last was. To clean up after SIGKILL, run the command in a container or service manager unit that you can stop as a whole, then remove any `/tmp/easl-viewer-proof-*` directory it left.

### Capture screens for comparison

Use the same Linux dependencies and Python 3.11 or newer. Pass an explicit locked release build for each viewer you want to compare. Use the same `easld` build and a new output directory for each run:

```sh
python3 tests/prove_x11.py --capture-set \
  --viewer /absolute/path/to/easl-desktop \
  --easld /absolute/path/to/easld \
  --out /absolute/path/to/new-capture-set
```

If the viewer needs a shared library outside the system search path, set `EASL_CAPTURE_VIEWER_LIB_DIR` to the absolute directory that contains it. The command sets the loader path for the viewer only. Pass the viewer binary itself, not a launcher script, so the manifest hashes the executable under test.

The command captures the 960×660 viewer window in authenticated Xvfb at 96 DPI, with software rendering. It saves these PNGs in order:

1. `01-fit.png`: The synthetic board fits the window.
2. `02-detail.png`: The viewer zooms to 50% with tile text visible.
3. `03-overview-selected.png`: The viewer zooms to 25% and selects the foreground tile.
4. `04-live-panned.png`: The viewer returns to 100%, pans right, and displays the host's tile move.
5. `05-disconnected-retry.png`: The daemon stops. The board stays visible and the footer offers retry.
6. `06-live-after-retry.png`: Pressing R after a host edit recovers the current board at the same camera position.

Use `manifest.json` to match the fixture, display settings, and checkpoints across variants. Compare PNG hashes for repeated runs of the same binaries on the same rendering and font stack, not across variants. The manifest records the workspace's Rust and GPUI pins and the supplied executable hashes. It does not attest how the executables were built.

The command publishes `manifest.json` only after the whole journey passes. If the command fails, use a new output directory for the next run. Use the default replay above for the strict pixel and API checks.

### Check the pan and zoom budget

To check that a large board has not become slower to open, pan, or zoom, or larger in memory, use the same Linux dependencies, Python 3.11 or newer, and a new output directory:

```sh
python3 tests/prove_x11.py --perf \
  --viewer "$(realpath "${CARGO_TARGET_DIR:-target}")/release/easl-desktop" \
  --easld /absolute/path/to/easld \
  --out /absolute/path/to/new-perf-run
```

The command seeds a fixed board of 600 objects: 560 tiles with titles and previews in a 28 × 20 grid, and 40 arrows. A private `easld` serves it to viewers in authenticated Xvfb at 96 DPI, with lavapipe software rendering and `EASL_CAPTURE_VIEWER_LIB_DIR` as in the capture set. Three runs each take this journey:

1. `open`: Launch a fresh viewer, which fits the board. Each run launches five times and keeps its last viewer.
2. `pan-fit`: Pan with 20 Space-drags at the fitted zoom, which shows every tile. Each run pans five laps of 20 drags.
3. `zoom-25`, `zoom-50`, `zoom-100`: Press `2`, `3`, or `4`, then pan five laps of 20 drags at that zoom. Tile text appears from 50%.
4. `presets`: Press Home, `2`, `3`, and `4` in turn, five times over. Each run makes five laps of these 20 zoom changes.

Each launch, key, and drag waits for a capture of the board at the camera position the viewer must reach, computed from the fixture the way `Camera` in `src/model.rs` places it. Every canvas pixel whose center is 1 px or more inside a tile, and 1.5 px or more inside its rounded corners, must be painted. Every pixel whose center is 1 px or more from all tiles and arrows must show the backdrop. Each tile must also show its body color near its lower-right corner and, from 50%, its header color near its upper-right corner. GPUI puts each tile edge on a whole pixel, so a camera 1 px off can pass. A camera 2 px or 2% off fails the check, and so does a frame that changes only the footer. The three runs take turns at every launch and lap, so a change in the host's load affects all of them alike. An earlier, uncounted run fills the private shader cache.

`manifest.json` records each launch, zoom key, and lap. For each run, it also records:

- CPU time per phase: user plus system time of all viewer threads, from `/proc/<pid>/stat` in 10 ms ticks. Each launch, key, or lap counts from just before its first input until the viewer goes idle. `open` is the mean of the run's five launches. Every other phase is the CPU time of the key that starts it, if any, plus that of its five laps, divided by five. For example, `zoom-50` = (`3` + lap 1 + … + lap 5) ÷ 5. So a slow zoom key shows in its zoom phase and, 15 times a lap, in `presets`.
- Peak RSS: `VmHWM` from `/proc/<pid>/status`, after the last phase.
- First frame: The median of the run's launches, from launch until a capture shows the fitted board. It includes capture overhead.

The output directory also holds each viewer's log and a PNG of each run at the end of each phase. The command writes `manifest.json` with `ok` false before it starts the private display. It then replaces the whole file after each phase, after each run, and when it ends, with `ok` true or the failure. A manifest with `ok` false and no `failure` comes from a command that is still running or was killed. The command fails if a phase's CPU time or the peak RSS in any run differs from the three-run median by more than 15%, if a median is 0 so that the runs cannot be compared, or if any run exceeds a budget:

| Metric | Budget |
| --- | --- |
| `open` CPU | 200 ms |
| `pan-fit` CPU, per lap of 20 drags | 500 ms |
| `zoom-25` CPU, per lap, with the `2` key | 290 ms |
| `zoom-50` CPU, per lap, with the `3` key | 370 ms |
| `zoom-100` CPU, per lap, with the `4` key | 240 ms |
| `presets` CPU, per lap of 20 keys | 250 ms |
| Peak RSS | 205 MiB |
| First frame | 460 ms |

Each budget is the highest of 18 runs times 1.25, rounded up to the next 10 ms or whole MiB. The runs used an AMD Ryzen 9 7900 that was also running other work, lavapipe from Mesa 25.2.8 with two rasterizer threads, and the GPUI and Rust pins in this workspace. First frame has no 15% limit because it is wall-clock time.

With lavapipe, the CPU draws every frame, so these budgets catch regressions in the viewer's own work relative to earlier builds on similar hardware. They are not frame times on a GPU, and do not show how the viewer feels on a real display. If you change the fixture, journey, GPUI pin, or Mesa, measure again and set each `PERF_BUDGET` value in `tests/prove_x11.py` to the new highest value times 1.25, rounded up the same way.
