# Easl read-only desktop viewer

This standalone Rust workspace opens an API v2 board in a native GPUI window. It shows host geometry and static previews, not running terminals or pages. The viewer does not attach a client, open a board on the host, write through the API, or save a board.

Over a Unix socket, the viewer subscribes before reading the board. Object changes prompt a fresh snapshot of the same board. A closed board keeps its last view with a stale label and updates when the host reopens it. If the host is still closing the board, the viewer rechecks once and keeps listening for edits on the same subscription. If the connection stops, the last view stays visible and says it is disconnected. Press `r` to retry the same socket and board when the viewer offers a retry. The viewer does not reconnect on its own.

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

The window fits the snapshot on open. Press Home to fit it again. Fit can zoom below 10% for wide boards. Click to select a preview, or press Escape to clear selection. Scroll, hold Space and drag, or use the arrow keys to pan. Hold Ctrl (Command on macOS) while scrolling to zoom around the pointer. Press `1`, `2`, `3`, or `4` for 10%, 25%, 50%, or 100%, or `q` to close the window. Shape and arrow outlines show only their bounds and do not intercept clicks. Selection never takes keyboard input away from the canvas.

Live updates and retry keep your pan and zoom. Retry uses the host's current revision, even if the board file was restored from an older copy. Selection follows the object ID and clears if the object is deleted or archived.

The Linux build enables GPUI's X11 and Wayland backends. The macOS build uses font-kit and runtime Metal shaders. On Windows, build with the native MSVC tools and Windows SDK, including `fxc.exe` on `PATH`. Windows uses GPUI's native renderer but has no live socket transport in this viewer. To inspect a snapshot from an existing host on Windows, capture its `board.get` response as one newline-terminated API v2 reply to request ID `easl-viewer-board`, then pass the file with `--reply FILE --board BOARD_ID`. This reads a saved response only. A live Windows connection would need an explicit transport to the existing Unix host, such as the existing SSH and Unix-socket relay protocol. This viewer does not launch that relay or implement Windows-local hosting.

## Verify in private

The Rust contract and stream tests do not need GPUI or a display:

```sh
cargo test --locked --release -j 4 --no-default-features --test contract --test live_transport
```

To check the exact availability labels used by the viewer, run `cargo test --locked --release -j 4 --bin easl-desktop`.

On Linux, run the native check with the built viewer, an existing `easld` binary, Python with Pillow, Xvfb, xauth, xdotool, and FFmpeg with `x11grab`. Give the script a new output directory. It serves only a synthetic board in a private daemon home and renders it in a private X11 display. Do not supply a live socket or board file.

```sh
python3 tests/prove_x11.py \
  --viewer "${CARGO_TARGET_DIR:-$PWD/target}/release/easl-desktop" \
  --easld /absolute/path/to/easld \
  --out /absolute/path/to/new-evidence
```
