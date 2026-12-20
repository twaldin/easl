# Desktop walkthrough steps

## Entry points

On the Rust desktop viewer, press Ctrl+Alt+Arrow on Linux or Windows and Option+Command+Arrow on macOS. Test all four directions from the keyboard and from **View ▸ Step Left**, **Step Right**, **Step Up**, and **Step Down**. Repeat Step Right with a saved replacement shortcut.

## Sub-features

- `walk-authored`: On a scratch board, connect three notes with `next_step` arrows. Place the second stop to the left of the first. From Fit with no selection, choose Step Right. Confirm that it starts at the first stop, follows the arrow leftward, and stops at the end. Step Left retraces the authored order.
- `walk-spatial`: Outside the authored chain, use Step Up and Step Down between staggered notes. Confirm that the step prefers an aligned tile and that the opposite direction retraces the move.
- `walk-dock`: Resize the window so the full canvas could center a stop under the Prompt dock. Capture the landing and confirm that the title and bottom edge are both visible above the dock.
- `walk-typing`: Put a ready terminal or browser in the middle of the chain. Hold the rebound Step Right as you enter it. Verify that repeats and key-up do not reach the tile. Type a test character, then release and press the same shortcut to step away. Back and Forward restore the view and selection, not tile typing. Repeat with a terminal restarting: selection changes, but typing does not.
- `walk-guards`: Invoke a Step during Space-drag, then continue dragging. Open Code Find or focus Prompt, type text, and choose View Back or Forward. Confirm that the field and its text remain and that the next typed character goes into that field.

On Linux, `clients/desktop/tests/prove_x11.py --walkthrough` drives the private X11 journey and saves frames and a receipt. Use native input for macOS and Windows coverage; the Linux replay does not prove their key delivery.
