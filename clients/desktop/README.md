# Easl read-only desktop viewer

This standalone Rust workspace opens an API v2 board in a native GPUI window. It shows host geometry and static previews, not running terminals or pages. The viewer does not attach a client, open a board on the host, write through the API, or save a board.

Over a Unix socket, the viewer subscribes before reading the board. Object changes prompt a fresh snapshot of the same board. The host handles one request at a time, so after a read that takes more than about 13 ms, the viewer waits three times as long as that read took, up to a second, before it reads again. A stream of edits then cannot fill the host's time with the viewer's reads. A closed board keeps its last view with a stale label and updates when the host reopens it. If the host is still closing the board, the viewer rechecks once and keeps listening for edits on the same subscription. If the connection stops, the last view stays visible and says it is disconnected. Press `r` to retry the same socket and board when the viewer offers a retry. The viewer does not reconnect on its own.

A malformed response or one over 32 MiB stops updates rather than displaying a partial board.

## Build and open

From `clients/desktop`, build with Rust 1.100.0:

```sh
cargo build --locked --release -j 4
```

On Linux or macOS, supply an absolute path to a private Unix socket and the ID of a board already open on that host. Connect to the host that owns the board, not to an app that displays it in a remote tab. The viewer never looks up a socket or board in your environment.

```sh
./target/release/easl-desktop --socket /absolute/private/easl.sock --board brd_EXAMPLE
```

The window fits the snapshot on open. Press Home to fit it again. Fit can zoom below 10% for wide boards. Click to select a preview, or press Escape to clear selection. Scroll, hold Space and drag, or use the arrow keys to pan. Hold Ctrl (Command on macOS) while scrolling to zoom around the pointer. Press `1`, `2`, `3`, or `4` for 10%, 25%, 50%, or 100%, or `q` to close the window. Shape and arrow outlines show only their bounds and do not intercept clicks. Selection never takes keyboard input away from the canvas. Shortcuts ignore Ctrl, Alt, Command (Super on Linux), and Shift chords except Shift+`n`. If your layout needs Shift to type a shortcut character, GPUI counts it as part of the character, not a chord. For example, Shift can type `1`–`4` on French AZERTY.

Live updates and retry keep your pan and zoom. Retry uses the host's current revision, even if the board file was restored from an older copy. Selection follows the object ID and clears if the object is deleted or archived.

When questions on the board wait on you, the footer shows `Needs you (N) · H`. Press `h` or click it to open the drawer on the right, and press Escape to close it. The drawer lists each open ask in reading order with its question, asker, and the model reported by the asker's terminal. The highlighted row also lists the options, the asker's reasons, the recommended option, any valid expiry, and the ask's context. A tile reference shows its title or ID if untitled. A missing tile shows its ID followed by `(gone)`. Click a context chip that points to a drawable tile to select and center it without closing the drawer or moving the highlight. Other references are text only.

Use ↑/↓ or `k`/`j` to move the highlight, then press Enter to select that ask. You can also click a row. Press `n` or Shift+`n` to select the next or previous open ask without changing whether the drawer is open. Selecting an ask on the canvas centers it in the visible area at the current zoom. An `off-canvas` ask can be selected without moving the view.

An ask leaves the drawer once the host answers, cancels, expires, or archives it. The highlight stays on the same ask across updates while that ask remains open. If the highlighted ask leaves, the highlight stays on the same row, or moves to the last row when the list gets shorter. The list comes from the same snapshot as the canvas, so it stays while the view is stale and updates with the next live snapshot or retry.

The Linux build enables GPUI's X11 and Wayland backends. The macOS build uses font-kit and runtime Metal shaders. On Windows, build with the native MSVC tools and Windows SDK, including `fxc.exe` on `PATH`. Windows uses GPUI's native renderer but has no live socket transport in this viewer. To inspect a snapshot from an existing host on Windows, capture its `board.get` response as one newline-terminated API v2 reply to request ID `easl-viewer-board`, then pass the file with `--reply FILE --board BOARD_ID`. This reads a saved response only. A live Windows connection would need an explicit transport to the existing Unix host, such as the existing SSH and Unix-socket relay protocol. This viewer does not launch that relay or implement Windows-local hosting.

## Verify in private

The Rust contract and stream tests do not need GPUI or a display:

```sh
cargo test --locked --release -j 4 --no-default-features --test contract --test live_transport
```

To check the viewer's labels, camera, and keyboard navigation, run `cargo test --locked --release -j 4 --bin easl-desktop`.

On Linux, run the native check with the built viewer, an existing `easld` binary, Python with Pillow, Xvfb, xauth, xdotool, and FFmpeg with `x11grab`. Give the script a new output directory. It serves only a synthetic board in a private daemon home and renders it in a private X11 display. Do not supply a live socket or board file.

The native check also needs Mesa's lavapipe Vulkan driver. The script looks for `lvp_icd*.json` in `/usr/share/vulkan/icd.d`.

```sh
python3 tests/prove_x11.py \
  --viewer "${CARGO_TARGET_DIR:-$PWD/target}/release/easl-desktop" \
  --easld /absolute/path/to/easld \
  --out /absolute/path/to/new-evidence
```

To replay the Needs you drawer instead, add `--drawer`. The replay checks the highlighted ask's options, recommendation, expiry, and context at 960×660 and at 220 px wide. It clicks context chips to check that only a drawable tile can change the selection or camera. It also checks keyboard navigation, ignored modifier chords, and host cancellations while the drawer is open. The command fails if the viewer sends anything other than `events.subscribe` and `board.get`. It uses software rendering and `EASL_CAPTURE_VIEWER_LIB_DIR` as described below.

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
