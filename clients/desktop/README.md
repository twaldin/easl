# Easl desktop

![An easl board on Linux with made-up work: two agent terminals, a call graph, a live web page with one of its rows outlined, code, a question to answer and a note. The Prompt at the bottom names a line of code, a row of the page and a function. The panel at the right lists what needs you, agents, pull requests and tickets.](../../docs/media/desktop.webp)

To use it, [install it](#install-and-launch) and press H for the panel.

This standalone Rust workspace opens API v2 boards in a native GPUI window. On Unix it can start a local `easld`, create boards, reopen recent folders, and close boards. The host saves the boards. The app shows board objects, live terminals, and live browser tiles, with static previews when live content is unavailable. On a connected `easld` board, you can move and resize previews, draw shapes and arrows, create terminals, create, edit, and delete notes, rename groups, edit a shape's text, delete other objects, undo or redo those edits, and answer open asks. Find and the inspector are read-only.

The board uses neutral grays on near-black. Groups and tiles have a title and a quiet border; menus, dialogs and the toolbar float above them on a lighter gray with a soft shadow. Color says a state, or what is selected. A tile looks the same at every zoom, only smaller or larger: its lines break at the same places, and a terminal keeps its rows and columns. Below 35% a tile takes no keys and shows a picture of itself, drawn anew at the pixels that it covers, so it looks the same there. Below 25%, where titles are too small to read, the name of the tile under the pointer is above it. A tile too small for its title has a square outline with at least 3:1 contrast. A ring in the color of its state marks an agent that needs you or is done at any zoom. A note without a title is called by its first line, and a question by who asks it, as in "api asks". The pictures follow what happens on the board; a terminal's is at most a few seconds old. A selected tile, group, shape, or arrow has a 2 px accent ring. Tile bodies show up to 40 whole rows at once. Text is antialiased in grayscale on every platform. `src/palette.rs` holds the colors; its tests check contrast and keep the grays untinted.

The crisp 2×2-pixel dots stay anchored to the board as you pan and fade between spacings as you zoom. Agent-created tiles and groups show a muted `by …` label when the title bar has room. It uses the space the title leaves, and hovering over a truncated mark shows the full name. The label follows the author terminal's name and disappears if the terminal is removed.

A question shows its text and how many options it offers, or how it closed. Other static previews use the object's properties, such as a command, path, range, or URL. Static text previews keep up to 24 lines of 160 characters.

Live image tiles show a centered, aspect-fit preview in the tile body, never larger than the image itself, above its caption. They require an `easld` that reports the board's `opening` in `board.get` and honors `board`, `opening`, and `rev` on `image.preview`. The viewer shows static text on `easld` 0.3.14 and older instead of sending an unguarded read.

When the body is visible and large enough, the viewer requests a preview sized to the display and keeps the last good image while a sharper one loads. Reads use a separate socket or relay from board events and edits. A failed preview can block that size while the result is cached, but the viewer can try another size as you zoom. A missing file blocks every size until the cache entry is removed. The viewer keeps already loaded images when the link drops.

A tile that cannot show what it holds says why at its middle, with the file or the address and a **Retry** button: **File not found**, **Image file unreadable**, **Image file too large**, **Not a file in the board's folder**, **Can't play video**, **Page not responding**, or **Can't reach localhost:3000** with the browser's reason. The mark in its title bar turns red. If the tile showed something before, that stays, dimmed, under a line with the reason. A tile whose content takes longer than a moment says **Loading…**, and one with nothing in it says so in gray, such as **Empty note**, **No changes** or **Empty file**.

The host leaves some files to the viewer: small images, GIF, WebP, SVG, and photos with a rotation or a color profile. The viewer reads those from this machine, or over the board's own SSH link, and checks again that the file is inside the board's folder and at most 4 MiB. A GIF shows its first frame. Over a custom `--relay` the viewer cannot reach the file, and the tile says **No image preview**.

HTML and video tiles show stills from the Chrome, Chromium, or Edge installed on this machine, sharp at every zoom. Without one they show the smaller stills of an attached Mac app. A click on a button in an HTML tile presses it, whether the tile was selected or not, and at every board zoom. Scroll over a page to scroll it; a page that cannot scroll that way leaves the wheel to the board. The first turn of the wheel counts, on every kind of tile, whether you clicked it or not, and what it scrolls keeps the wheel until you pause. Drag the scroll bar of a tile that has one, also without selecting it. The pages with something to click run, up to eight, those nearest the middle of the window first, so that they answer at once and their clocks go on. The others show their last picture and start when you point at them. While the board is zoomed out below 35%, they run so that they take your first click after a zoom: first those that you would see after zooming in at the pointer, on the selection or about the middle, then the largest in view. While the board rests, the picture of a page with a script or a file that can change it is drawn again after a minute, and less often the longer it stays the same. A page that never stops moving redraws twice a second until you use it. A video takes clicks once it is selected. Enter goes into the selected tile, and Esc or **View ▸ Leave Tile** returns to the board. A page that goes out of view runs on for half a minute, and one you used for two minutes, unless those in view need its place. The tile then keeps its last frame, and the next click starts the page anew: that click counts only if the page still looks the same around it. In a video, Space plays and pauses, ← and → seek 5 seconds, and M mutes. **File ▸ New HTML Tile** adds an empty page.

The browser runs hidden, in its own sandbox and with a temporary profile, never your own. It starts when a tile first needs it and ends a minute after the last use. Set `EASL_BROWSER` to use another Chromium-based browser. Without one, and without a Mac app on the board, a tile says **Needs Chrome**. On Windows, HTML and video tiles run the same way in the Chrome, Chromium, or Edge installed there, on boards of that PC and over `--ssh`. Browser tiles do not open pages on Windows yet.

With a browser tile taking the keyboard, press Ctrl+F (Cmd+F on macOS) to find text in the page, including in frames. The bar marks the matches and shows their count. Press Enter or Shift+Enter for the next or previous match, and Esc to give the keyboard back to the page. Find is available for pages drawn by this app’s Chrome.

A board opens with the last picture of each page, video, and browser tile. A tile keeps that picture until it has drawn anew, and its title bar says **Loading…** if that takes a while. You can already click a browser page in its last picture and type: the page gets that once it shows, unless it then looks different where you clicked or took more than eight seconds. Pages in view are drawn first, from the middle of the window outward. The pictures are in `~/.cache/easl-desktop/pictures` (or below `XDG_CACHE_HOME`; `~/Library/Caches/EaslDesktop/pictures` on macOS, `%LOCALAPPDATA%\EaslDesktop\pictures` on Windows), on this machine and readable by you alone. They take up to 256 MB, the oldest go first, and a tile that is deleted takes its picture along. A picture of a browser tile shows what the page showed you. To keep none of a board, add its folder to `noPictures` in `settings.json`: `"noPictures": ["/home/ada/private"]`. That holds for all boards below the folder, and `"/"` for every board. An app started with `--no-recent` keeps none either.

A page can save state, open code, go to other tiles, and answer the agent that made it. Press the page's Submit, or whatever sends your answer, and that agent wakes, reads it, and can change the page, also on an `--ssh` board. One click or key wakes it once; what a page sends by itself waits until the agent looks. If the agent has ended, the page is told why, and keeps what you entered. An agent whose integration takes no messages, such as Claude Code or Codex, is not woken: your answer is saved in the tile, so tell the agent to look. With an `easld` from before Easl Desktop 0.3.3, every answer is only saved. A page reads files only from the board's folder or a worktree of its repository, plus images from the temporary folder on a local board, and reaches only the hosts in its `allowNetwork`. A web link you click opens in a browser tile beside it, and with Alt in your own browser. An `easl:object/…` or `easl:key/…` link goes to that object, as in a note. On an `--ssh` board, pages have no network, and a video, up to 512 MB, is copied to a temporary file before it plays. If an agent changes the page you are in, the tile closes it and says **Page changed.** Click to open the new one. Until you click or press Esc, what you type goes nowhere.

Live Code tiles highlight syntax and line ranges, and follow their file: an edit on disk shows within seconds, and so does its removal. A line longer than its tile goes on in the row below, set in under its start, with `↪` where its number would be. Of a line longer than 512 characters, the tile has only those and ends it with `…`, also in what you copy. One notch of the wheel scrolls three rows. Drag over text and press Ctrl+C (Cmd+C on macOS) to copy. With a Code tile selected, press Ctrl+F (Cmd+F on macOS) to search its whole file in any case, starting with what you have selected on one line. The bar says which match you are at and how many there are. Press Enter or Shift+Enter, or click the arrows, for the next or previous one, and Esc to close. Use `/` to search the board instead. A vertical scroll stays with Code through momentum; a new gesture at the edge can pan the board. Binary and refused files show a notice or static metadata.

A Changes tile lists the files that differ, each with a letter (**A**dded, **M**odified, **D**eleted, **R**enamed, **U**nmerged) and its counts, then shows each file's hunks. Both sides have their line numbers, the code has its colors, and the words that changed in a line are marked. Long lines wrap. The name of the file you read stays at the top. Click a file's name to fold it, or its name in the list to go to it; the number of files over the list hides it. While the tile is in view it follows the files, within seconds, and stays at the line you read. It shows up to 200 new files, and of a diff over 24 MB the first 1 MiB. If the host cannot read the diff, the tile says why.

Click a line's number to open a Code tile at that line. A removed line opens where it was. Drag over the text to select and copy it (Primary+C), or over the numbers to take whole lines.

The tile's first line says what is compared. Click it, or choose **Compare With** in the tile's menu, for the uncommitted changes, all that the branch adds to the default one, or a commit, branch or tag that you type.

**Viewed** marks a file as read and folds it, until its diff changes. The Mac app sees the same marks. In a wide tile with more than one file, **Filter files** keeps those whose name has what you type.

On a writable board, choose **File ▸ Review Changes** to open or refresh the board folder's working-tree diff against `HEAD`. **File ▸ Review Branch** asks for a base ref. Leave it blank to compare from the merge base with the host's default branch. Enter a ref to compare directly against that ref. A missing ref or repository appears on the tile.

Point at the header of a file or a hunk in a Changes tile to **Stage**, **Unstage**, or **Discard** it. Discard asks first: click **Discard?** or press Ctrl+Backspace (Cmd+Delete on macOS) to confirm, or do anything else to keep the change. While lines of a hunk are selected, its buttons act only on the changed ones among them. Git runs on the board's host, also with `--ssh`, and does one change after the other: you can ask for the next at once, and a header says **Staging…** until its turn is over. If a file or hunk is no longer what the tile showed, nothing is touched and the tile reloads. Committed hunks, conflicts, submodules, and comparisons of two commits are read-only.

Click in a Changes tile, or select it and press Enter, to use its keys. A bar marks the hunk they act on:

| Key | Does |
|---|---|
| `j` `k`, Down Up | Next and previous hunk |
| `J` `K`, `]` `[` | Next and previous file |
| Shift+Down Shift+Up | Select lines of the hunk |
| `s` `u` `r` | Stage, Unstage, Discard the hunk or its selected lines; with Shift, the whole file |
| `v` | Viewed, then on to the next file |
| Left Right | Fold and unfold the file |
| `/` | Filter the files; Esc shows all of them again |
| `b` | Choose what to compare with |
| Enter | Open the code |
| Esc | Leave the tile |

Undo takes back a Stage or Unstage while the staged version is as it left it, and a Discard while the file is, including the discard of an untracked file. Otherwise it says **File changed.**, touches nothing, and keeps the step for another try; the next Undo goes on to older steps. Quitting the viewer clears these steps. The discarded bytes stay in the repository's Git folder for 30 days.

Ctrl-click a name in a Code tile (Cmd-click on macOS) to go to its definition. Hold Shift too (Option on macOS) to open it in a new tile. A web address in the code opens as it does in a terminal. The **Code** menu also has **Open Definition in New Tile**, **Find References**, and **Outline**. Type to filter a list, then press Enter to go to a line. **Back** returns to where you were. The viewer uses `rust-analyzer`, `gopls`, `pyright-langserver`, `typescript-language-server`, or `sourcekit-lsp` from the `PATH` of the board's host, starts it at the first question, and ends it after five idle minutes. As in any editor, a language server follows the project's own toolchain settings, so ask only in projects you trust. Without one the viewer searches the text and says **text search**. A tile pinned to another commit has no code navigation.

Choose **File ▸ Open File…** (Ctrl+O, or Cmd+O on macOS) and type a few letters of a file's path. It lists the files in the board's folder that Git tracks or does not ignore, the best match first. Start with `/`, `~`, `./`, or `../` to list a folder instead: Enter or Tab goes into the folder under the cursor. All paths are on the board's host, also over SSH. Add `:line` or `:start-end` to highlight lines. An image or video opens in its own kind of tile, and anything else as code. If a tile shows the file already, Enter goes there; Ctrl+Enter (Cmd+Enter on macOS) opens another one beside the selected tile. A file outside the board's folder opens in its own program if the board is on this machine, and is refused if it is not. Code files over 1 MiB are refused.

Drop files on a board on this machine to open them where they land: images, videos, web pages, PDFs, and anything else as code. Several files make one undo step. Files outside the board's folder, and drops on a remote board, are refused.

Choose **File ▸ New Browser Tile…** on a writable board, enter an address, and press Enter. On Linux and macOS the viewer draws the page itself, in the Chrome, Chromium, or Edge of this machine, and up to twelve visible tiles run at once. On Linux these pages and HTML tiles use the graphics card, so maps and other WebGL pages work. Without one they are drawn on the processor, without WebGL. Agents drive these pages with `easl browser`, and other viewers of the board show them. No Mac is needed. A page with a `file:` address is a file of the board's machine, so on a board over SSH the tile says **The file is on another machine** instead of showing one of yours. Use the tile's Back, Forward, Reload, Stop, and address bar. Enter navigates; Esc discards the draft address. Trackpad scrolling never navigates history.

On a board opened with `--ssh`, `http://localhost:3000` in a browser tile is the web server on the board's host, where your agents started it, as in VS Code over SSH. So are `127.0.0.1`, `[::1]`, `0.0.0.0` and `*.localhost`, and the other local ports that such a page asks for, such as an API on 8080. For that the app takes the same port on this machine, which only this machine can reach, and leads it to the host over an SSH connection of its own. You can open the address in your own browser meanwhile. A tile whose server is not up yet says so, and loads the page once it is.

- A port that something on this machine already has stays that one's, and the tile shows what is there.
- Ports below 1024 are not led to the host, and never more than 16 at a time. While a port leads to one board's host, a tile of another board cannot use it for its own.
- A port is free again a minute after the last tile that needs it, and at once when the board's connection ends or you quit. It comes back with the connection.
- If the host does not allow port forwarding (`AllowTcpForwarding no` in its `sshd_config`), the tile says so.
- A page of the web gets none of this, and HTML tiles of such a board still reach no network.

Each browser profile keeps its cookies and logins in `~/.local/share/easl-desktop/browser/<profile>` (or below `XDG_DATA_HOME`), away from your own browser. Tiles with the same `profile` share one, and it survives a restart. Delete the folder while the app is closed to forget them. Right-click a browser tile and choose **Profile** to give its page another one: the default, one of another tile on the board, or a new one. **Reload When Files Change**, in the same menu, loads a page of this machine again when you save a file behind it: for a page that is a file, one in its folder; for a local server, one in the board's folder. Hidden files and `node_modules` do not count, and the page waits until it is in view. A page is a normal Chrome page to a site: it sends Chrome's own user agent, and `navigator.webdriver` is off.

A pop-up or a link to a new tab opens as a tile beside its page, and a pop-up that closes itself takes its tile with it. Alt-click a link to open it in your own browser. On Linux, a link for another app, such as `mailto:`, opens after you click OK. Ctrl+= and Ctrl+- (0 for 100%) zoom the page you type in. A page's fullscreen button fills just its tile; press Esc to leave fullscreen. A page that nobody sees and no agent uses is hidden after a minute, and closed two minutes later; the tile loads it again when you come back.

On Linux, browser tiles copy and paste text, HTML, and images through your desktop clipboard. A page's Copy button can write to it, but the page gets clipboard contents only when you paste. Selecting text makes it available as the primary selection; middle-click an editor to paste that selection.

A site that needs your camera, microphone, or location can ask at the bottom of the tile. Choose **Allow** or **Don't Allow**; Tab moves between them and Enter chooses. The browser profile remembers your choice for that site. Screen sharing and site notifications are blocked.

Page dropdowns open next to the field. Click an option or press Enter to pick it; use the arrow keys or type its first letter to move. Press Esc or click outside to close without picking.

Use the desktop file picker or drop a file into a page that accepts it. If the page doesn't accept the drop, Easl handles it as a board drop. Downloads go to your Downloads folder, with a number added if the name is taken. Choose **Open Folder** in the download notice, or press Alt+Enter while the page has the keyboard.

Select a browser tile and use **File ▸ Open Page in Browser** to open its address in your usual browser, or **File ▸ Save Page as PDF…** to save a page drawn by this app. **Easl ▸ Clear Browsing Data…** asks before signing you out and clearing site data and permissions for the selected tile's profile. It doesn't clear your usual browser or remove saved downloads.

One machine draws the page of each browser tile, with its own cookies and logins, and the others show it. A tile that you make is drawn where you make it. One that an agent makes is drawn on the machine where you used the board last. If that is not this one, the title bar says so: **on studio**. To move a page, right-click its tile and choose a machine under **Draws On**. The page goes on there at the address where it is. Your logins do not move with it. If you filled in a form, or a sign-in window is open, which the move would lose, the app asks first. It also asks if the other machine can't tell, as with the Mac app. Undo moves the page back.

If the other machine is offline, or does not answer for a few seconds, the tile says so, and **Draw Here** moves the page to this one. Without a browser on this machine, the tile says **Needs Chrome**.

Pages of another machine stream to this one, up to four visible at a time.

Click a page to type in it. Undo and Redo go to the page, not the board. Use **View ▸ Leave Tile** to give the keyboard back to the board. Scroll over a page to give it the gesture first. If the drawing host rejects the gesture, the board takes over the pan and its momentum. Hold Space and drag to pan directly. An unavailable stream shows the last known URL; select the tile and press `r` to retry.
Browser copy and paste use the viewer's clipboard; cut works in the pages that this machine draws. Page alerts, confirmations, and prompts open in a viewer sheet. Press Enter or click OK to accept. Press Esc to acknowledge an alert or cancel a confirmation or prompt. The sheet closes if its stream ends.

Note tiles show Markdown headings, lists, quotes, rules, and fenced code, with inline bold, italics, code, and strikethrough. The text is as large and as closely set as in the Mac app, so a note that fits its tile there fits here. A short line keeps the break you typed after it; a paragraph that was wrapped by hand at 60 characters or more fills the width of the tile. Tables are as wide as their text, with columns of numbers aligned at the right; a click on a task box ticks it. Click a web link to open it in a browser tile beside the note, or with Alt in your own browser. A `path:line` link opens that line in a Code tile, and the path of an image, a video, a web page or a PDF opens it in a tile of its kind. Inline `$…$` and display `$$…$$` math render outside code, with source shown for unsupported formulas. Exact `mermaid` fences render supported flowcharts, sequence diagrams, and state diagrams without a browser or Node.js. If a diagram is still loading or cannot render, the note shows its source.

Use `![label](path)` to show a PNG, JPEG, GIF, WebP, BMP, or TIFF in a note. Use a path in the board's folder, also over SSH. On a local board, an absolute path to an image in a temporary folder also works. The image shrinks to fit the note's width and never grows beyond its original size at 100%. Desktop sizes the raster for the board zoom, note zoom, and display scale. Rasters have a 2,048-pixel long edge at most and share 4,194,304 pixels per note. Lowering raster resolution keeps more images visible without changing their layout.

A note shows up to eight distinct attachment paths. Each file can take up to 16 MiB on disk and measure up to 16,384 pixels per side, subject to a 256 MiB decode limit. Missing, unsupported, or over-limit images show their labels instead, as links when the path can open in a tile. Notes do not fetch images from the web or from custom relays.

If another visible tile already watches the attachment's file, a save refreshes the note too. Otherwise, pan the note out of view and back, or choose **Reconnect** in the host menu, to check for a new or regenerated file. The note does not poll the host for attachments on its own.

A fence that names a file shows the code that is in the file now, with line numbers and the colors of a Code tile: ```` ```rs file=src/cart.rs#L10-24 ````, `symbol=Cart.total` with or without the file, or `file=src/cart.rs@1a2b3c4#L10-24` for the file as it was in a commit. The line over it says which file and lines these are, and a click on it opens them in a Code tile. The note shows the file again when it is saved, and finds lines that moved: "was L10-24". When the code is gone, the note shows what it last was, grayed and marked "stale" with the reason. With `propose` in the first line, the text of the fence is a proposal and shows as a diff against those lines, or as "✓ applied" once the file has it. Pictures of the board show the same, and so do boards on another host, unless its easld is older than 0.3.3: then the fence shows the text that the note has for it. None of this changes the note.

When a live note body comes into view, the viewer reads text beyond the board snapshot's 400-character preview over a separate socket or relay. Captured boards and notes that the host cannot safely read use the available snapshot text. Scroll over a note to read more. The same gesture stays with the note through momentum; a fresh gesture at an edge can pan the board. Large notes end at a marked preview limit. A note whose Markdown shows nothing, such as an empty fence or a note saved with only a title, has no placeholder.

A call graph shows who calls a function to its left and what it calls to its right. An agent makes one with `easl object.create --type diagram --json '{"props": {"symbol": "Cart.total", "path": "src/cart.rs", "direction": "both"}}'`. The app asks the language server on the board's host, as code navigation does, also over SSH, so nothing shows until that has read the project. The graph follows its files as they change, and a function that is gone stays, marked **stale**. Click a function to pick it, and double-click it or press Enter to open its code. The arrow keys pick another one, `+` shows one level more behind it, and `−` hides that again. If there is no graph, the tile says why, such as **No gopls on the PATH of your login shell**.

Authored graph tiles show directed edges and labels, node status, and source badges. Click a node to read or close its Markdown detail. A source badge jumps to a terminal on the current board or explains why it cannot.

Click a note's `[label](easl:object/…)` or `[label](easl:key/…)` link, or select the note, reach the link with Tab, and press Enter. It selects the target on the same open board. While a link has focus, Escape returns keyboard control to the canvas without clearing the selection. A target already visible with room around it leaves the view unchanged; otherwise the viewer centers it or zooms out to fit it. Refused links show a notice on the note.

Over a socket or a relay such as `ssh`, the viewer subscribes to host events before reading a board's snapshot. The active board shows the full scene. Other open tabs follow changes to their Needs-You counts. A closed board keeps its last view with a stale label and updates when the host reopens it. If the connection drops, the last view stays visible while the viewer retries with increasing delays. Press `r` to retry immediately.

A malformed response or one over 32 MiB stops updates rather than displaying a partial board.

`board.list`, `events.subscribe`, `board.get`, and `object.get` do not modify the host's boards. Moving, resizing, drawing, creating tiles, editing, deleting, grouping, undo or redo, and confirming an ask answer can write to the host. Following a file, image or video link creates a tile only when the board has no matching live tile. Dropping files creates tiles. Switching and selecting send no board edits.

## Install and launch

Download your platform's archive from a [`desktop-v*` release](https://github.com/twaldin/easl/releases). Compare the archive's SHA-256 with its line in `SHA256SUMS.txt` before opening it. Use `shasum -a 256 FILE` on macOS, `sha256sum FILE` on Linux, or `Get-FileHash FILE -Algorithm SHA256` in PowerShell.

### macOS (Apple silicon, 14 or later)

Unzip `easl-desktop-macos-arm64.zip`, move `easl-desktop.app` to Applications, and open it in Finder. The release's notes say whether its app is notarized. macOS may block one that is not. If you have verified the archive and trust its source, try to open it, then use **Open Anyway** in **System Settings → Privacy & Security** if macOS offers it.

The app has everything for boards on this Mac and their terminals: `easld`, which keeps the boards, [zmx](https://github.com/neurosnap/zmx) 0.8.1, which keeps terminals running when you quit, and the `easl` command with the files that agents use. If you have a zmx of your own from Homebrew, terminals run in that one. What the app does not bring:

| Needs | For |
| --- | --- |
| Google Chrome, Chromium, or Edge | Web pages, HTML, and video in tiles. A tile without one says **Needs Chrome** |
| [Bun](https://bun.sh) 1.4.3 or later | The `easl` command and agents' states. `easl` says so without it |
| Git, from `xcode-select --install` | Changes, and boards of a repository |

The app makes one link outside itself, `~/.local/share/easl`, to the files that agents use, unless you have your own there. In terminals on boards here, Claude Code, Codex, opencode, and Gemini CLI (before 0.60) report to the board with no setup. For [omp](https://github.com/can1357/oh-my-pi), link the extension once: `ln -sf ~/.local/share/easl/extensions/omp/easl.ts ~/.omp/agent/extensions/easl.ts`.

To use the CLI, run `/Applications/easl-desktop.app/Contents/MacOS/easl-desktop --help` in Terminal.

#### From easl.app

Easl Desktop opens the boards of [easl.app](../../docs/install.md#easlapp), the Mac app before it. There is nothing to move:

- While easl.app runs, Easl Desktop shows its boards, read only, with their terminals.
- Quit easl.app, and Easl Desktop keeps the boards itself a few seconds later. Each board that was open in easl.app has a tab the first time. Terminals that still run go on where they are, and none starts twice. The machines you connected to are in the list.
- To go back, quit Easl Desktop, then open easl.app. Its tabs are as you left them, with the terminals that you started since.

Only one of the two keeps the boards at a time. easl.app opened while Easl Desktop keeps them quits again: up to 0.3.14 without a word, later ones bring Easl Desktop to the front. With [Serve after quit](#serve-boards-after-quit) on, quitting Easl Desktop is not enough. Turn it off, then quit.

Views, drafts, settings, shortcuts, and logins of web pages stay in easl.app. Keep it until the terminals that it started have ended, because they use the `easl` command in it.

#### Uninstall

Delete the terminals on your boards first, because they keep running without the app. If **Serve after quit** is on, turn it off and quit. Then delete `easl-desktop.app` and the link `~/.local/share/easl`. Your settings are in `~/Library/Application Support/EaslDesktop`, and your boards in `~/Library/Application Support/Easl`.

### Linux (x64)

From the download directory, extract the archive and run its installer. It needs no root:

```sh
mkdir easl-desktop && tar -xzf easl-desktop-linux-x64.tar.gz -C easl-desktop
easl-desktop/install-linux.sh
```

Open **Easl Desktop** from your app menu, or run `easl-desktop`. The archive has everything for boards on this machine and their terminals: `easld`, which keeps the boards, [zmx](https://github.com/neurosnap/zmx) 0.8.1, which keeps terminals running when you quit, and the `easl` command with the files that agents use. They [update](#updates) together.

| Path | What |
| --- | --- |
| `~/.local/share/easl-desktop/<version>` | The app and all that comes with it. `current` links to the one in use. The one before it stays, and so does each one that still runs |
| `~/.local/bin/easl-desktop` | A link to the current version |
| `~/.local/bin/easld`, `~/.local/bin/zmx`, `~/.local/bin/easl`, `~/.local/share/easl` | Links to the current version, each only if you had none |
| `~/.local/share/applications`, `~/.local/share/icons/hicolor` | The app menu entry and its icon |

If you have an `easld`, `zmx`, `easl`, or `~/.local/share/easl` of your own, it stays as it is, and the installer says **Kept** with its path. The installer starts and stops nothing: an `easld` that runs, yours or the app's, keeps running until you restart it or quit the app. With [Serve after quit](#serve-boards-after-quit) on, the app's stays after that, until the new app starts. To hand one of them over to the installer, delete yours and install again.

In terminals on boards here, Claude Code, Codex, opencode, and Gemini CLI (before 0.60) report to the board with no setup. For [omp](https://github.com/can1357/oh-my-pi), link the extension once: `ln -s ~/.local/share/easl/extensions/omp/easl.ts ~/.omp/agent/extensions/easl.ts`.

A file named like the app, its menu entry, or its icons that the installer did not make moves aside, to `easl-desktop.before-<version>` for the command. It touches no other file. `XDG_DATA_HOME` replaces `~/.local/share` if you set it, except for `~/.local/share/easl`.

To uninstall, delete the terminals on your boards first, because they keep running without the app. If **Serve after quit** is on, turn it off and quit. Then run `~/.local/share/easl-desktop/current/install-linux.sh --uninstall`. It removes what it made and nothing else. Your settings stay in `~/.config/easl-desktop`, and your boards in `~/.local/state/easl`.

The installer names what is missing on your system and prints the `apt`, `dnf`, or `pacman` command for it:

| Needs | For |
| --- | --- |
| glibc 2.35, `libxkbcommon`, `libxcb`, `libgcc_s`, `fontconfig` | Any start |
| `libvulkan` and a Vulkan driver | Drawing |
| `libwayland-client`, `wl-clipboard` | Wayland, and its clipboard |
| `libxkbcommon-x11` | X11 only |
| Chrome or Chromium | Web, HTML, and video tiles without a Mac |
| [Bun](https://bun.sh) 1.4.3 | The `easl` command and the status of agents, on boards on this machine |

Ubuntu 22.04, Debian 12, Fedora 36, Arch, and anything newer have that glibc.

### Windows (x64)

Extract a tested `easl-desktop-windows-x64.zip` build into a space-free folder such as `C:\Easl` and keep all four `.exe` files (`easl-desktop.exe`, `easl-desktop-launcher.exe`, `easld.exe`, and `easl-session.exe`) together. Double-click `easl-desktop-launcher.exe` in Explorer to open the viewer without a console window. There is no Windows installer or service setup, and the executables are not Authenticode-signed, so SmartScreen may ask you to confirm the launch.

In PowerShell, run `easl-desktop.exe` directly. PowerShell waits for the command and sets `$LASTEXITCODE`. No pipeline is needed.

```powershell
.\easl-desktop.exe --help
.\easl-desktop.exe --version
```

#### Serve a Windows host over OpenSSH

To open Windows-local boards from another machine without exposing a raw board socket:

1. Start `easld.exe --own-terminals` under your Windows user account (by default it serves `%LOCALAPPDATA%\easl\easl.sock` inside a private user-owned directory; never expose the raw board socket publicly or over unauthenticated TCP).
2. In your existing private Windows OpenSSH server (`C:\ProgramData\ssh\sshd_config`), add a subsystem line using a space-free path and restart `sshd`:

   ```text
   Subsystem easl C:/Easl/easld.exe --relay
   ```

   Configure key-based SSH login for the same Windows user account that runs `easld.exe`; `easld.exe --relay` verifies that the socket directory is private to the current user.
3. In Easl Desktop, open **Choose a Machine ▸ SSH Subsystem**, enter `user@host`, and leave **Subsystem** blank for `easl` (or enter your custom subsystem name).

Limitations:

- **SSH Subsystem** on a Windows host currently supports boards only; Windows-native remote terminals over SSH are not supported.
- No Windows installer, service registration, or Authenticode signature is provided.
- Local terminal tiles use ConPTY. Windows `easl` CLI and agent hooks, and live browser tiles, are not included. A browser tile on Windows says **Needs Chrome**, even with Chrome installed.

### Updates

You download the app once. An app from a release looks for a newer `desktop-v*` release every six hours, downloads it in the background, compares it with the release's `SHA256SUMS.txt`, and puts it in its own place. Then the footer shows **Restart for** with the new version. A click opens it with the same tabs. Without a click, the next start does. Terminals keep running meanwhile. **Easl ▸ Check for Updates…** looks at once, and says what went wrong if something does. By itself the app says nothing about a failure and tries that version again a day later.

| | What an update replaces | Needs |
| --- | --- | --- |
| Linux | As `install-linux.sh` does: a new directory beside the others, and the link to it. An app that you only unpacked is installed that way with its first update, and `easl-desktop` in the folder becomes a link to it | `curl` or `wget` |
| macOS | The whole app, in one step. The new one must be signed by the same developer as the one that runs, and notarized by Apple | An app from a release. One that you built and signed ad hoc cannot replace itself |
| Windows | The files in the folder that you extracted. Your own files there stay | Windows 10 1803 or newer |

An app that runs keeps the files it was started with until it ends, and so do its terminals. On macOS and Windows they are meanwhile in a hidden `.easl-update` beside the app, and the next start deletes them. An archive that does not match its checksum is deleted, and nothing in it runs. The app never installs an older version than the one that is there.

On macOS you need not move the app first. If you open it from Downloads, Desktop or Documents, or from a folder that you may not change, its first update goes to Applications, and the app that you open starts that one from then on. You can then delete the first.

An app on Linux or Windows that may not change its own folder shows **Update** with the version instead, and a click opens the release's page.

To turn this off, use **Update automatically** in **Easl ▸ Settings…**, or set `"updates": false` in `settings.json`. **Check for Updates…** then only shows **Update**, and a click on that installs it. A build from source never looks by itself.

### Connect to a host

Without flags, the app goes back to the host you left, local or over SSH, and to its open board tabs in their order, with the board where you last had it. A board that was closed meanwhile is left out. If the host does not answer, **Choose a Machine** opens with that host filled in, and closes by itself if the host answers before you touch it. A custom relay is not saved, since its command can hold a password. Enter it again.

On Linux and macOS there is one window per desktop. If you start the app again, the open window comes forward. With `--ssh`, `--socket`, `--relay`, `--connect`, or `--board`, that window opens what you asked for. `--reply` and `--no-recent` always open a window of their own, and `--no-recent` neither reads nor saves hosts, tabs, views, and pictures of pages.

The first time, and whenever `$EASL_SOCKET` is set, the app opens the local host instead. On Linux and macOS it tries `$EASL_SOCKET`, then the local `easl.sock`. The default home is `$EASL_HOME` if absolute, otherwise `~/Library/Application Support/Easl` on macOS or `${XDG_STATE_HOME:-$HOME/.local/state}/easl` on Linux.

On Linux and macOS, if neither socket answers, the desktop starts `easld --home <default home> --own-terminals` and waits up to 15 seconds for the socket. It stops only the `easld` it started when you quit, unless [Serve after quit](#serve-boards-after-quit) is on. It never manages a system service. It uses the `easld` that came with it, next to `easl-desktop`. An app without one, such as a build from source, looks in the absolute directories on `PATH` and in `~/.local/bin`. To use another, set `EASL_DAEMON_BIN` to the absolute path of the executable. From a source checkout you can build it with `cd easld && go build -o "$HOME/.local/bin/easld" ./cmd/easld`.

On Windows, **This Computer** opens the local host using `easld.exe` and `easl-session.exe` next to the desktop executable. It uses an absolute `$EASL_HOME` if set, or `%LOCALAPPDATA%\easl`. The app only stops a host that it started; to keep serving boards after closing the desktop, start `easld.exe --own-terminals` separately first. **Serve after quit** is not on Windows.

Without `easld`, **This Computer** says what is missing. If startup fails, **Choose a Machine** shows the reason. Use **Start** to retry or choose another host.

Choose the detected local host, enter an SSH target and optional host socket path, choose **SSH Subsystem** with a target and optional subsystem name (default `easl`), or enter a custom relay command. Pass `--connect` to show the launcher without starting a daemon.

Use Tab and Shift+Tab to move between controls, ↑/↓ to move through recent hosts, and Enter to activate or connect. Esc dismisses the sheet, or quits an app that is on no host yet.

Click the machine's name at the right end of the footer for its menu. It says whether the app is connected, and lists the boards that are open there and the machines you used, each a click away. **Add Machine…** (also **File ▸ Open Remote…**) connects to a new one, **Connection Settings…** changes the way to the one that shows, and **Forget Machine** takes another one off the list. A machine that you entered by its IP address goes by its own name once the app has reached it.

The launcher keeps up to 12 recent hosts and up to 12 recent board folders per local socket. It saves SSH targets and socket paths, but never saves a custom relay command or the contents of a board. Re-enter the command when you reopen a recent relay. The default file is `~/.config/easl-desktop/recent.json` on Linux (or under `$XDG_CONFIG_HOME`), `~/Library/Application Support/EaslDesktop/recent.json` on macOS, or `%APPDATA%\EaslDesktop\recent.json` on Windows. Set `EASL_DESKTOP_CONFIG_DIR` to an absolute directory to override it. Set it to an empty value or pass `--no-recent` to skip reading and saving recents.

### Serve boards after quit

On Linux and macOS, **Serve after quit**, on the **Board** page of **Easl ▸ Settings…**, leaves the local host running when you close the window or quit. It is off at first, or set `"keepServing": true` in `settings.json`. Another machine can then go on using the boards on this one, and open those that are closed. The app starts nothing at login, so after you log out or restart, open Easl Desktop once.

The next start uses the host that stayed. After an update, or when the app or its `easld` has moved, it saves the boards and starts the new `easld` in its place. The app does this only to a host that it started. One that you started stays as it is.

Only an app with the same config directory stops or replaces that host. Another copy on the same boards, such as one with its own `EASL_DESKTOP_CONFIG_DIR`, uses it and leaves it running. So does an app that cannot read its `settings.json`, and a window started with `--socket` or `--no-recent`. A host that such a window starts stops with it. While the app runs, it does not stop or replace the host that stayed: turning the setting off takes effect when you quit, and an update when you next start the app.

To stop the host, turn **Serve after quit** off and quit Easl Desktop. The host writes what goes wrong to `desktop-host.log` beside its socket.

### Pass a host on the command line

Pass one way to reach the host that owns the boards. Explicit host flags skip automatic discovery and startup. `--board BOARD_ID` starts on that board. Omit it to start on the first open local board in the host's list. If none are open, choose **New Board** or **Open Board** on a local socket. Press `b` to list again or `r` to retry startup.

On Linux or macOS, the host's own socket is an absolute path to a private Unix socket:

```sh
easl-desktop --socket /absolute/private/easl.sock
```

On Linux and macOS, both `--socket` and automatic discovery apply the same checks. The final path component must be a socket, not a symlink, with no group or other permission bits. The socket file owner and the connected peer must both match the viewer's effective user ID. The viewer rejects other users' sockets even if the OS would allow the connection. Parent directory symlinks are allowed. Use trusted, stable parent directories so the path cannot change between the file check and the connection.

On any platform, including Windows, `--ssh` reaches a host over SSH the way the Mac app opens remote boards. It runs the `ssh` on your `PATH` (OpenSSH; Windows 10 and 11 ship `ssh.exe`) and uses `nc -U` on the host. It adds `-N` when the host's `nc -h` describes shutdown on EOF, as on OpenBSD netcat. The built-in macOS `nc` uses `-N` for a different purpose and needs no extra flag:

```sh
easl-desktop --ssh tim@deckbox --board brd_EXAMPLE
```

For a Mac running Easl in its default location, use `easl-desktop --ssh tim@mac --host-socket "~/Library/Application Support/Easl/easl.sock"`.

A working board connection does not guarantee terminal access. The board uses SSH without a pseudo-terminal, but live terminal tiles request one. If SSH denies allocation, check the host and key policy with `ssh -tt user@host tty`. A restricted key may allow boards but not terminals.

When a host that has too much to do leaves the app without an answer for three seconds, the footer says **Waiting for the host…**. You can go on moving around, selecting, and typing in notes and the Prompt meanwhile, and the terminals go on where they were. You can also switch to a tab of another machine. **Reconnect** in the menu of the machine starts a new connection instead.

SSH never prompts: use a key or agent that logs in without one. The target is a tailnet name, an ssh config alias, a host name, or an IP address, optionally after `user@`. The viewer refuses a target that is empty, starts with `-`, or contains whitespace, control characters, shell metacharacters, or a `/`. It also refuses a `:` anywhere but in a host that is an IPv6 address, so it never passes a URI such as `ssh://host` or `ssh:host`. `--host-socket PATH` names another socket on the host. A leading `~/` stands for the host's `$HOME`, and the rest of the path is quoted for the host's shell, so spaces and quotes stay part of the path. The viewer refuses a host socket that is empty, starts with `-`, or contains a control character.

`--relay COMMAND` runs any other command whose stdin and stdout are the host's socket, for example a host in WSL2 on the same Windows PC:

```powershell
.\easl-desktop.exe --relay "wsl.exe -e nc -U -N /home/you/.local/state/easl/easl.sock" --board brd_EXAMPLE
```

The viewer splits `COMMAND` into words itself and never runs a shell. Whitespace separates words. Text in single quotes is literal. In double quotes, only `\"` and `\\` are escapes. A backslash anywhere else is literal, so Windows paths need no quotes unless they contain spaces. The first word, the program, cannot be empty, but later words can.

A relay lives as long as its link. The viewer drains stderr and keeps the end of it for diagnostics. If the link fails, the error includes the relay's exit status if it failed on its own, and the last line it wrote to stderr. The first reply over a relay may take up to 20 s to allow for SSH connection and login.

When a link ends, the viewer stops its relay and waits for cleanup. An outgoing board's relay can stay open long enough to finish queued strokes while another tab loads. On Unix, relay processes must stay in the viewer-owned process group. Detached helpers are not supported. On Windows, the viewer owns the relay and its descendants in a Job Object that does not allow breakaway, and no relay console opens. The viewer leaves pre-existing SSH multiplexers alone.

To view a saved snapshot, capture a host's `board.get` response as one newline-terminated API v2 reply to request ID `easl-viewer-board`. Pass `--reply FILE --board BOARD_ID`. This mode opens no connection launcher and does not read or save recent hosts.

## View and edit a board

### Manage local boards

Use **+** in the board tab strip or press `b` to open the board picker. Click an open tab or press Ctrl+1–9 (Cmd+1–9 on macOS) to switch. The tab's **×** closes only the tab, not the board on the host. Cameras and unsent drafts stay with their boards when you switch. Open tabs come back at the next launch. The desktop remembers each viewport after quitting unless you launch with `--no-recent`. To open a board on another host, use the **Host** button. On a local socket, the picker also has these commands:

- **New Board** (Ctrl+Alt+N, or Ctrl+Option+Cmd+T on macOS) creates a folder and opens its board. Enter a name to create it under your home directory, or a new folder path with an existing parent. Inside Git, folders share the repository board.
- **Open Board** (Ctrl+Alt+O, or Option+Cmd+O on macOS) shows recent folders. Select one with ↑/↓ and Enter, type an absolute path or `~/folder`, or choose **Browse**. Choose a directory, not an exported JSON file. `board.open` creates a board if none exists.
- **Close Board** closes the current board on the host for all viewers, so it asks first. It keeps terminal sessions and the saved board. If the host refuses, the app shows the reason. On success, the app shows the next open board or the empty host.

A Git repository has one board, whichever of its worktrees or branches you open. Open a worktree's folder and the tab names it after the board, as in **shop fees**; point at the tab for its path and branch. New terminals start in that worktree, and **Review Changes** and **Review Branch** show it. If the board has a region for its branch, the view goes there. The tab keeps the worktree through a restart, until you open the main checkout or remove the worktree. A tile's title is its file's path in the board's folder. For a file in another worktree it starts with that one's folder, as in `shop-fees/src/fees.rs`; the inspector (`I`) has the whole path.

The same commands are in **File**. **Close Window** (Shift+Cmd+W on macOS) closes the app window without closing the board on the host, as Ctrl+Q does.

Ctrl+W (Cmd+W) with nothing selected closes the board's tab in this window alone. With tiles selected it [closes those](#close-tiles).

Over SSH or a custom relay, the picker also lists the boards that the host has saved and closed, after the open ones, marked **Not open**, the most recently saved first. Choosing one opens it on the host, or shows the host's reason for refusing. The app asks for it by the folder path that the host listed. It never sends a local folder path to a remote host. A board whose folder is gone is not listed, and a tab of the last session never opens its board by itself.

### Recover a refused board

If a board is unreadable or needs a newer format, `easld` refuses to open it. The dialog shows the file and reason. This version of `easld` also reports failed startup restores and keeps each failed root for the next launch. It preserves one byte-identical `.unreadable-…` sibling per distinct payload, or reports why it could not make a copy. Older hosts may not report a copy.

**Copy recovery path** copies the location of the unreadable bytes, not a repaired board. Restore a known-good backup to the original path or update the host, then choose **Retry after restore**. To leave the file alone and work elsewhere, choose **Open another**. The desktop never replaces the saved file itself.

### Make it yours

**Easl ▸ Settings…** (Primary+,) sets the theme, fonts, text size, terminal, and prompt bar. Tab moves between its pages, Up and Down between settings, Left and Right between choices. Changes apply at once.

Settings are in `settings.json`: `~/.config/easl-desktop` on Linux, `~/Library/Application Support/EaslDesktop` on macOS, `%APPDATA%\EaslDesktop` on Windows. **settings.json** in the Settings window opens it. Changes to this file or a named theme take effect while the app is open. A file with an error changes nothing, and the footer names the error. Every key is optional:

```json
{
  "theme": "graphite",
  "accent": "blue",
  "colors": { "board": "#0b0b0b", "tile": "#1a1a1a" },
  "uiFont": "Inter",
  "monoFont": "JetBrains Mono",
  "terminal": {
    "font": "Iosevka",
    "fontSize": 14,
    "cursor": "block",
    "copyOnSelect": false,
    "clipboardWrite": true,
    "colors": ["#1b1b1b", "#cd3131"]
  },
  "promptBar": "auto",
  "promptAppearance": { "maxWidth": 640, "corners": 6, "edge": "top" },
  "tileBar": false,
  "tileKeyRepeat": "medium",
  "footer": "slim",
  "updates": true,
  "keepServing": false
}
```

`theme` is `graphite`, `black`, `paper`, `hardcore`, `ink`, `ember`, `custom`, or the name of a theme file, as under [Themes](#themes). `accent` is `blue`, `teal`, `green`, `orange`, `red`, `violet`, or `gray`; without it, the theme has its own. `colors` replaces single colors of any theme; the names are in `src/palette.rs`. `terminal.colors` replaces the 16 ANSI colors in order; `foreground`, `background`, `cursorColor`, and `selectionBackground` replace the others. What `terminal` leaves out comes from your Ghostty config, with its theme and included files: fonts, colors, cursor style, copy on select, clipboard access, and keys bound to `text:`. The font size does not, because it sets how much a tile shows. Set `"ghostty": false` in `terminal` to turn this off. `promptBar` is `auto`, which shows the Prompt while it has text or the keys, or `always`. `tileBar`, `false` unless set, shows the tile bar. `footer` is `slim`, or `full`, which shows the menus and every control. `updates` is the daily look for a new version. On Linux the app brings Inter and JetBrains Mono, its default fonts. HTML tiles get the theme and the fonts too, as the HTML kit's `--canvas-*` variables.

Set `promptAppearance.maxWidth` to cap the Prompt's width (320–1200, default 760) and `promptAppearance.corners` to set its radius (0–32). Omit `corners` to follow the theme. Set `edge` to `top` to place the Prompt and its mod row below the drawing tools, or leave it at `bottom`. The tile bar stays at the bottom. A short window keeps the Prompt at the bottom so there is room to type. None of these settings changes the Prompt's draft.

#### Desktop configuration guide

A normal launch writes `agent-guide/AGENTS.md` and the matching board API types (`generated.ts`) in the Desktop config directory. Use the guide on the machine running Desktop, including when a board is hosted over SSH. An absolute `EASL_DESKTOP_CONFIG_DIR` overrides the default. These two generated files are app-owned; your settings and project files are not. Help, version, and read-only snapshot commands do not install the guide.

### Mods

A JavaScript file in `mods/` next to `settings.json` can add a native panel. Panels float, dock to an edge, or sit above the prompt. Easl writes `mods/AGENTS.md` and `mods/easl.d.ts` with an example and this version's contract. Save a draft to update it while Easl is open, without switching away from the window.

An `agents` item shows live agent names and states from the board in this window. It can filter by a name prefix. Easl draws the list without giving board data to the mod's JavaScript.

Approve the declared permissions in **Settings… ▸ Mods**. Mod code returns panel data. It cannot read keystrokes or use files, the network, or programs directly. Buttons can call approved Easl commands, approved board methods, or run an exact command on the board's computer. Run works with local boards and Unix hosts over SSH, not custom relays or SSH subsystem connections.

A broken edit keeps the last accepted panel, including after restart. **Revoke access** removes a mod's approvals. **Reset desktop configuration** turns mods off without deleting their files. To bring back a mod after the reset, choose **Turn on**. To use visible mod buttons from the board, press **F6**, use the arrows to move the ring, and press Enter or Space. Escape or F6 returns to the board; Tab still moves between tiles.

### Navigate

A board you have not seen before opens where the work is, at a size to read: at the agent that did something last, or else at the largest cluster of tiles, clear of the toolbar and the Prompt. A board you have seen opens where you left it. Press Home (Zoom to Fit) to see all of the board, or its largest cluster if all of it would be under 10%; press Home again to see all of it anyway. Where the view has nothing in it, **Back to content** at the bottom does the same. Click to select a preview, or press Escape to clear selection. Scroll, hold Space and drag, or use the arrow keys to pan. Hold Ctrl (Command on macOS) while scrolling to zoom around the pointer. Press `1`, `2`, `3`, or `4` for 10%, 25%, 50%, or 100%, Ctrl+0 (Cmd+0 on macOS) also for 100%, or `q` to close the window. What you selected comes to the middle. The board draws shapes and arrows as previews: a rectangle or an ellipse with its fill and its text, a text shape, an ink stroke, and an arrow's route with its head and its caption on a chip. Drawings use the seven toolbar colors. Rectangles and ellipses support None, Tint, and Solid fills. The wire gives an arrow its ends, its route style, and the bounds of the route the host drew, not the route's points, so the viewer routes each arrow as the host does. A straight or `orthogonal` arrow leaves a free point where it is, an end bound to a code tile's `lines` on the tile's left or right edge at that line's row, and any other end on the side of its object that faces the other end. An `orthogonal` arrow jogs once halfway between its ends. Arrows between the same two objects ask for 20 px between them, as the host's do, counting the `avoid` arrows among them: their ends move that far apart along those sides, and their jogs across. An end stays a few pixels inside its side's corners, so on a side too short for that, such as a 6 px tall tile's, the arrows share their ends, as on the host. Where that route does not fit its bounds, the host knew what the snapshot does not say, such as the row of a line in a file the viewer does not read. Each end then moves to the nearer of a pair of opposite corners of the bounds, and a free point stays where it is. An `avoid` arrow ends on the sides and ports the host picks. The viewer searches a grid around the tiles, text, and filled shapes in the arrow's way, with the host's costs for length, for turns, and for sides that face away from the other end or against the flow of the arrow's group or the board, and spreads arrows that end on one side along it, 20 px apart or closer on a short side. Then, as the host does, it searches again between each arrow's ports. It draws the route that search finds for the arrow alone, moved inside its bounds, without the room the host makes between arrows that cross or run together. Where the host routed an arrow around others, it can pass a tile on the side the viewer's route does not, leave by another side, or turn before its stub, so moving the route inside its bounds can run it through a tile or leave its ends outside them. A moved route that reaches every side of its bounds, as the host's route does, and runs through no tile stays. For any other, the viewer searches again inside the bounds, out of every tile and the room the host leaves around it, else out of every tile: first between the arrow's own ports, then between the ports on the bounds' edges that the host's route could have, and last through the tiles the host lets the arrow cross, those that hold the middle of one of its ends or lie inside one, crossing as few of them as it can besides those that hold its ports. A port is 6 px off its tile, and a search leaves or enters it at its stub, 12 px further out, or, where the stub lies in a tile, at the point 10 px out from the port, where the host's route can turn once the host moves routes apart. These searches use only the ports whose leg, from the port to where the search leaves or enters it, runs through no tile the search keeps out of, and use the others only where none of those finds a route through no tile. Of the routes these searches find, it draws the one through the fewest tiles it may not cross, then the fewest it may, then the one that leaves the fewest sides of the bounds unreached, and stops at the first through no tile that reaches them all. A route inside the bounds through fewer tiles can exist that these searches do not find. Only where no search fits the bounds does the route stay as first found. On a board too big for the host to search, an `avoid` arrow is orthogonal, as on the host, and where the edges of the board's tiles, text, and filled shapes alone make the grid too big, the viewer finds that before it reads any group's members and does no other routing work. As on the host, an arrow with an end that is malformed, or bound to an object that is gone or archived, draws nothing. The wire has no diamond or line shape: an unknown shape kind is drawn as its bounds. An arrow shows its head from 25% and its caption, its label or else its relation, from 35%. The caption's chip sits on the middle of the arrow's longest segment or, where it would cover the head or the tail there, beside it, as on the host. A rectangle's or an ellipse's text shows from 35%. A text shape's text wraps at its frame's width. Below 35% zoom it shows while its font, 20 px times its `textSize` times the zoom, is at least 8 px. It shows only the whole lines its frame holds, so a frame shorter than a line shows none. An ink stroke is a dot at its first point wherever all its points lie within half a screen pixel of that one, as a stroke of one point always does: `[[1,1],[1.2,1.1]]` is a dot at 100%. It is a dot even in a frame under 3 × 3 px on screen, where any other stroke shows only its bounds. A stroke's line runs through those of its points that keep the rest within a quarter of a screen pixel of it, picked once for each halving of the zoom. Ink is drawn in images of 128 × 128 of the display's pixels, each holding all the ink of one layer that reaches its square of the board, the part the window does not show yet included, so no ink image is larger than that, however long the stroke, and a pan that shows more of a square shows all of its ink. An image is drawn over the first frames that show its square of a snapshot at a zoom and a display scale, shown once all of its ink is drawn, kept while frames show it, and freed in the first frame that does not, so a pan moves images rather than drawing ink again, and the viewer holds about as much ink as the screen shows. A frame stops drawing ink once its work crosses 512 Ki pixels' worth: each image it starts counts its 16,384 pixels, and each line or dot the pixels it reaches. A stroke picks the points its line runs through at a zoom only when an image first draws it there, and each point that measures counts toward the same work. 512 Ki is a threshold, not a cap: a frame starts no image, line, dot, or pick once its work reaches it, but finishes the one that crosses it, so a frame can end past it, and then asks for another frame for the rest. So a frame starts at most 32 images, a square that holds more ink than that takes several frames, and after a zoom a screen crowded with ink fills in across frames, as many as its ink takes, each drawing little more than that threshold however much ink one square holds. Which squares a layer's strokes reach is found once for each view of whole squares: at once for a layer whose strokes all lie inside a box of squares off the view, with no grid of squares for one whose strokes reach none of the view's, and for any other in time that grows with its strokes and the squares round those they reach in the view, but not with how many squares each stroke reaches. So a pan past thousands of layers off screen does little work for each, and a frame that shows the same squares as the one before finds none of them again. Strokes share a layer unless anything else the board draws between them, an arrow's head and caption included, reaches the later one, which then starts a layer, so each stroke shows over what the board draws before it and under what it draws after, however many layers that takes. Strokes that nothing else reaches between them share one layer, however many there are. A stroke that a tile or a group drawn after it hides whole is in no layer, so a stack of notes over ink draws only the ink on top: one of the 64 tiles and groups drawn nearest after the stroke must paint over all that the stroke paints, everywhere 1 px or more inside its edge, rounded corners included. Selection never takes keyboard input away from the canvas. Shortcuts ignore Ctrl, Alt, Command (Super on Linux), and Shift chords except Shift+`n` and the canvas shortcuts below. If your layout needs Shift to type a shortcut character, GPUI counts it as part of the character, not a chord. For example, Shift can type `1`–`4` on French AZERTY.

Zoom is capped at 100% by default. Click **Zoom >100%** in the footer or choose **View ▸ Allow Board Zoom Past 100%** to raise the limit to 400%. The choice carries across launches. `+` and `-` step through the zooms of the Mac app, such as 100%, 90%, 75%, 67%, 50% and 33%, and keep what you selected in view. Click the percentage in the footer to choose one. Pinch, or hold Ctrl (Cmd on macOS) and turn the wheel: the board zooms smoothly around the pointer, three notches for half or double. A trackpad zooms by as much as your fingers move. Turning the option off returns the board to at most 100% without moving the point at the center of the viewport.

Tab goes to the next tile in reading order, and Shift+Tab to the one before it, or only through the tiles of the group you entered. The tile comes into view and gets the keys, so you can type at once: a terminal, a note, or a page. Esc gives the keys back, and Ctrl+Esc does in a terminal or a page. On a question, a digit picks an option. In a note with links, Tab goes through them first.

**Tile bar** in Settings, on the Board page, puts a bar above the Prompt with one tick for each tile, group by group and then the rest, each in rows from the top. Click a tick or the arrows beside them, or scroll over the bar, to go to a tile as a slide: the arrows go round at both ends, and one Back undoes a run of scrolling. A tick has the color of what its tile needs from you, or of a working agent, and a card over it shows the tile when you hover it. In a group you entered, the bar lists only its tiles, after the group's name, which leaves the group.

**View ▸ Previous Tile** and **Next Tile** take the same steps by key, also while you type and with the bar off. Each shows the whole tile, at 100% if there is room. Hold a key to go on: **Held tile keys** in Settings, or `tileKeyRepeat`, sets `slow`, `medium`, `fast`, or `off` for one step a press, and one Back undoes all that it went. **Zoom In to Preset** and **Zoom Out to Preset** show the selected tile at the next of 25, 50, 75, 100, 125, 150, 200, 300, and 400%; levels over 100% need **Zoom >100%**.

**View ▸ Allow Diagonal Board Scrolling** is off by default. Board scrolling follows the dominant axis unless you turn it on. Scrollable tiles get the gesture first and keep its momentum. Space-drag always pans freely in both directions. This choice carries across launches.

**View ▸ Text Size ▸ Increase Chrome Text Size** steps through 100%, 115%, 130%, and 150%. **Decrease Chrome Text Size** steps back; **Reset Chrome Text Size** returns to 100%. The size carries across launches and does not change board zoom or tile content size.

On Linux and Windows the button at the left end of the footer, or F10 while no tile has the keys, opens the app's menu. Set **Bottom bar** to **Full** in Settings to have its **Easl**, **File**, **Edit**, **View**, **Object**, **Draw** and **Code** menus side by side. In any menu, use the arrows, Home, End, Enter and Esc, or type the start of an item's name. → opens a submenu and ← goes back.

Open **Easl ▸ Settings…** to record, clear, or reset a binding. If two actions want the same chord, swap the bindings or cancel. The menus show your current shortcuts.

| Menu | Action | Default |
| --- | --- | --- |
| Object | Bring to Front | Shift+Primary+] |
| Object | Send to Back | Shift+Primary+[ |
| Draw | Draw | P |
| File | New Terminal, New Note | Primary+T, Primary+N; Shift added works too on Linux and Windows, also from a terminal |
| File | Open File… | Primary+O |
| File | Close Tile | Primary+W; Ctrl+Shift+W too on Linux and Windows, also from a terminal |
| File | New Board…, Open Board Folder… | Ctrl+Alt+N, Ctrl+Alt+O; Ctrl+Option+Cmd+T, Option+Cmd+O on macOS |
| File | Open Board… | Shift+Primary+O |
| File | Close Board | Unbound |
| File | Close Window | Shift+Cmd+W on macOS; unbound on Linux and Windows |
| File | Review Changes | Shift+Primary+R |
| File | Review Branch | Ctrl+Alt+Cmd+R on macOS, Ctrl+Alt+Super+R on Linux, Ctrl+Alt+Win+R on Windows |
| File | New HTML Tile | Shift+Primary+H |
| View | Step Left, Step Down, Step Up, Step Right | Ctrl+Alt+←, ↓, ↑, → or Ctrl+Alt+H, J, K, L; Cmd+Option on macOS |
| View | Previous Tile, Next Tile | Ctrl+Alt+Shift+Super+←, → (Win on Windows, Cmd on macOS) |
| View | Zoom In to Preset, Zoom Out to Preset | Ctrl+Alt+Shift+Super+↑, ↓ (Win on Windows, Cmd on macOS) |
| View | Hide Board Chrome | Ctrl+Alt+Y on Linux, Alt+Primary+T on macOS and Windows |
| View | Increase, Decrease, Reset Chrome Text Size | Cmd+Option+=, Cmd+Option+−, Cmd+Option+0 on macOS; unbound on Linux and Windows |
| Object | Zoom Content In, Zoom Content Out, Reset Content Zoom | Ctrl+Cmd+=, Ctrl+Cmd+−, Ctrl+Cmd+0 on macOS; Ctrl+Alt+=, Ctrl+Alt+−, Ctrl+Alt+0 on Linux and Windows, where Super or Win instead of Alt also works |
| View | Allow Diagonal Board Scrolling | Unbound |
| View | Lasso Selection | Unbound |
| Edit | Select All, Copy, Paste | Primary+A, Primary+C, Primary+V |
| Edit | Duplicate Selection | Primary+D |
| Edit | Write Prompt | Primary+I, or Ctrl+Shift+I in a typing terminal on Linux and Windows |
| Edit | Mention, Remove Last Mention | Shift+Primary+M, Alt+Shift+Primary+M |
| Object | Follow Files | Unbound |
| Code | Go to Definition, Open in New Tile | Ctrl+Cmd+J, Ctrl+Alt+Cmd+J on macOS; Super or Win instead of Cmd elsewhere |
| Code | Find References, Outline | Ctrl+Cmd+R, Ctrl+Cmd+O on macOS; Super or Win instead of Cmd elsewhere |

Primary is Cmd on macOS and Ctrl on Linux and Windows. A binding of your own keeps its chord when a default changes, and the action that would have had it goes without.

The **Bring to Front** and **Send to Back** menu items move the selection as one undo step, even while you type in a tile. Their keyboard shortcuts do not intercept tile input. **Hide Board Chrome** hides the author marks and extends the canvas into the tab bar, footer, and Prompt dock without moving the camera. The dot grid stays visible. Press the same shortcut or Esc on the canvas to restore the chrome.

Choose **Draw ▸ Draw** or press `P` on the canvas. Drag to draw a freehand stroke. In Select, click or drag the ink itself to select or move it. Strokes support copy, paste, delete, undo, and redo.

**View ▸ Lasso Selection** is off by default and carries across launches. Turn it on to drag a freehand loop from empty canvas in Select mode. Release to select the objects the loop encloses or touches. Hold Shift when starting the loop to toggle those objects without clearing the rest. Esc cancels the loop. Turn the setting off to use a rectangular marquee again.

**Object ▸ Enter Group** dims the canvas outside the group's padded frame. The title band and gaps between members stay bright. Clicks, marquee selection, and **Select All** are still limited to members. Use **Object ▸ Exit Group** or Esc to return to the board. **Paste** and **Duplicate Selection** each take one undo step and skip terminals and questions. Duplicate does not change the clipboard. Use **Object ▸ Copy Object ID** for IDs, or **Edit ▸ Copy Note as Markdown** for a note's source.

When you copy and paste in the same window on the same board, **Paste** keeps the same tile settings as **Duplicate Selection**. The viewer remembers the source board without writing it to the clipboard. The copies go into the free space beside the originals, as a new tile does. For other clipboard content, **Paste** limits paths and leaves out settings such as HTML network access, browser profiles, and Git refs. The footer reports what Paste left out or skipped, using counts when the list is long. If Paste or Duplicate moves the camera, use **View ▸ Back** to return to the previous view.

Use the **Object ▸ Align** commands with two or more movable objects. **Distribute Horizontally** and **Distribute Vertically** make gaps equal between three or more movable objects. Each command takes one undo step.

**Edit ▸ Mention** adds what you are on to the Prompt dock, as [Point at things](#point-at-things) says. Each is a numbered chip in the text, where you can write around it; click one to go to what it shows, or delete it like a letter. **Remove Last Mention** removes the newest chip. **Clear Mentions** removes all chips. **Paste Mentions into Terminal** pastes into the terminal you're typing in or the first Prompt target, at any board zoom and without submitting the input. If you haven't chosen a target and the dock has none, Paste Mentions falls back to a selected or available terminal.

If another viewer saves first, restart this viewer before retrying your edit. If the shortcut file cannot be read, the viewer uses default bindings without replacing the file. Choose **Restore Defaults** to explicitly replace it.

Live updates and retry keep your pan and zoom. Retry uses the host's current revision, even if the board file was restored from an older copy. When the host deletes or archives an object, the viewer removes it from the selection.

**View ▸ Go to Next Needs-You** (Ctrl+J, or Cmd+J on macOS; Ctrl+Shift+J in a typing terminal on Linux and Windows) visits blocked terminals, open asks, marked tiles, and unseen finished terminals, in that order. It continues through open tabs and wraps. The tab title counts items waiting for you. When the shortcut lands on an ask, press a number to pick an option and Enter to send it.

The board shows who needs you at every zoom. A terminal whose agent waits for you has an orange ring, and a bubble on its upper edge with what it asks. A finished agent's terminal has a thin green ring until you have seen it. A tile marked for you has a pink ring and a bubble with the message, and an open question a blue ring. A selected question has the ring of the selection instead. For what is out of view, a pill beside the toolbar points the way. Where they do not all fit, the last one shows how many more there are. Click a bubble or a pill to go to the tile and type in it. What the open work panel lists in view has no pill, and a terminal you type in has no bubble.

Selecting a marked tile, typing in it, or keeping it in view at a readable zoom acknowledges the marker on the host. **View ▸ Clear Attention Markers** clears markers on the current board. It does not answer asks or change an agent's status. **Back** retraces a jump, including across tabs.

Find, **Go to Next Needs-You**, and links to board objects give the destination a brief highlight.

### Zoom one tile

Each tile has a zoom of its own for what it holds: a terminal, code, changes, note, question, HTML, browser or diagram tile, or a text shape, from 25% to 800%. The tile keeps its size. A terminal gets more or fewer columns and rows, and a page or a note wraps again.

- **Wheel**: hold Ctrl+Alt (Cmd+Option on macOS) and turn the wheel over the tile. It goes in steps of 5% and stops at 100% on the way past. Code, changes, notes and questions zoom around the pointer; a page and a terminal keep their top. Nothing else on the board moves.
- **Title bar**: point at it for `− 100% +`. Click the percentage for 100%. A tile at another zoom always shows its percentage, after its title.
- **Keys**: Ctrl+Alt+=, Ctrl+Alt+− and Ctrl+Alt+0 (Ctrl+Cmd on macOS), also while you type in the tile. Ctrl+Super works too, where the desktop leaves it to apps. In a web page, Ctrl+= and Ctrl+− (Cmd on macOS) do the same.
- **Menu**: right-click ▸ **Content Zoom**.

Several selected tiles zoom together, each from its own level. The zoom is saved on the board. One wheel gesture is one step to undo.

### Use a live terminal

On a writable board, choose **File ▸ New Terminal** (Cmd+T on macOS, Ctrl+T elsewhere) to create a terminal and type in it. What you type before its shell is up goes to it too. An `easld` started with `--own-terminals` starts its shell. With `--socket` or `--ssh`, the viewer uses the board host's reported state directory to find its `zmx` namespace. The board socket can be elsewhere. A terminal with a `host` property attaches directly to that host over SSH instead and still checks the board host's ownership label. The viewer never starts a shell to recover a failed attach. A `--reply` snapshot or a board reached through a custom `--relay` shows static previews.

If an older host does not report its state directory, set `EASL_TERMINAL_HOME` to that directory on the board host. Use an absolute path, or a path starting with `~/` with `--ssh`.

The separate SSH connections for terminal attachments and home lookups use strict host-key checking, including on loopback, without forwarding or credential delegation. They still use your SSH aliases and authentication settings. On macOS and Linux, a `ProxyJump` chain uses the same protections on each hop (with stdio forwarding for the jump itself). Jump entries can use `user@host:port`, `ssh://user@host:port` without URL escapes, or bracketed IPv6 with an optional interface scope (for example, `[fe80::1%lo]:2200`). For another address form, configure an SSH `Host` alias for that hop. The terminal refuses `ProxyCommand`, additional proxy directives on a jump host, and `ProxyJump` on Windows. Use a direct SSH alias or, on macOS and Linux, a plain `ProxyJump` chain, then select the terminal and press `r`.

Click the terminal body to type. Only the typing tile receives keys. Drag to select text, double-click a word, or triple-click a line. Copy with Ctrl+Shift+C (Cmd+C on macOS), and paste with Ctrl+Shift+V (Cmd+V). Use Ctrl-click or Cmd-click to open a link beside the terminal. A web address opens in a browser tile, or in the tile that already shows it; with Shift as well (Option on macOS), without Chrome, or on Windows, it opens in your own browser. A `path:line` link opens in a Code tile, and the path of an image, a video, a web page or a PDF opens it in a tile of its kind. This also works for the links that a program gives its text (OSC 8). An image, a video or a PDF outside a local board's folder opens in the system's viewer. A web page opens as code if it is neither in the board's folder nor in a temporary one, if it is in `node_modules`, or with Alt, and so does one on a remote board, where a PDF opens only on that machine itself. When a terminal app has enabled mouse reporting, it receives the mouse; hold Shift to select text instead. Click the header or press Ctrl+Shift+Escape (Cmd+Shift+Escape) to leave the tile, and Enter to type in the selected one. The header shows agent status, and **Restart** and the closing cross while the pointer is over it. Drag the header to move the tile or use its handles to resize it.

On Linux and Windows, a typing terminal gets Ctrl with any letter, so Ctrl+P, Ctrl+R, and Ctrl+J work in your shell, editor, and agents. Add Shift to use the board's shortcut from there: Ctrl+Shift+W to close the terminal, Ctrl+Shift+T and Ctrl+Shift+N for a new terminal or note beside it, Ctrl+Shift+O for **Open Board…**, Ctrl+Shift+P for **Go to…**, Ctrl+Shift+I for **Write Prompt**, Ctrl+Shift+J for **Go to Next Needs-You**, and Ctrl+Shift+`[` or `]` to retrace it. They mean the same on the board. A shortcut that you set for one of these works in a terminal as it is, unless it is Ctrl with a letter; then add Shift. On macOS, the board's shortcuts use Cmd and the terminal gets every Ctrl key.

On Linux, selected text goes to the primary selection and a middle click pastes it, on X11 and Wayland. Drag with the middle button to move the board instead. Wayland needs `wl-clipboard`. Set `copyOnSelect` to put selected text on the clipboard too.

Keys, colors, and the cursor work as in Ghostty. Programs can tell Shift+Enter and Ctrl+Enter from Enter, and can ask for the kitty keyboard protocol. Input methods, dead keys, and the Compose key type at the cursor. The font, its size, the cursor, and the colors come from `terminal` in the settings and change at once. Prompts and status lines get their icons on Linux from the Nerd Fonts symbols that the app brings, and elsewhere from an installed Nerd Font. Box and block characters are drawn to meet without gaps.

A program can set the clipboard (OSC 52), also over SSH, unless `clipboardWrite` is `false`. It can never read it.

A terminal notification (OSC 9 or 777) or bell can mark the tile for attention, including on a board over SSH. An agent without hooks, such as aider, turns green when it says it is waiting. Looking at the tile clears the marker; sending another prompt or pressing Enter clears the agent's waiting state. An agent with hooks keeps reporting its own state. A bell that answers a key you just pressed never turns the program into an agent.

Paste an image, or drop image files on a live terminal, to give them to the program in it. The viewer copies each image to a private folder on the terminal's host, over SSH if the terminal is remote, and pastes the path. What you type meanwhile lands after the path. The copies expire after seven days. Image paste is not available on Windows.

Opening the **Restart** confirmation cancels mention pastes that have not started. A paste that has already started can still reach the terminal, but its mentions stay in Prompt. The terminal keeps running unless you confirm.

Scroll over the body to read scrollback. A wheel burst stays with its first owner until a 250 ms gap. Ctrl+scroll (Cmd+scroll on macOS) starts a canvas zoom when the canvas owns the scroll. A terminal that you move out of view stays attached for five minutes. After that it shows its last screen when you come back, until it is attached again. Its host session runs on all the while. A terminal has the rows and columns of the app that last typed in it: opening it elsewhere changes nothing for its program. Where that is another app, the tile shows the same screen, scaled to fill it, and takes its own size once you type there. Whatever key you press first, also Esc or Ctrl+C, reaches the program. It gets that key alone if the terminal's host has Perl and zmx 0.8, and else a quote mark before it that is taken back at once. Below 35% zoom a terminal takes no keys: it only shows its screen, a few times a second at most, and with more than twelve in view they take turns. If attachment fails, the tile shows why. Select it and press `r` to retry. A failed connection also retries once after two seconds while the tile is visible, or once when it comes back into view. Configuration errors and ownership refusals require a manual retry.

Scrollback defaults to 10,000 lines. Set `EASL_TERMINAL_SCROLLBACK` before launch to change it (0 disables it; the maximum is 100,000).

Select a terminal and choose **Object ▸ Follow Files** to turn its follow tile on or off. The tile shows the file and lines the agent last read or edited, marks an edit briefly, and lists recent places to click. While you scroll or select in it, it stays where it is for 10 seconds. Closing the tile turns Follow Files off; Undo brings it back.

When no easl window is active, an agent that finishes or needs you sends a system notification, also from another open board tab. Click it to go to that terminal. The notification goes away when the agent moves on. On macOS, allow notifications when asked. Set `EASL_NO_ACTIVATE=1` to turn them off.

### Let agents use the app

Agents reach the app that shows their board through `easl`. This works for every open tab, also in the background, for terminals outside the view, and over `--ssh`.

- `easl agent.prompt` and `easl tell` type a prompt into another agent's terminal and press Enter. While you type there, the prompt waits for two seconds without a key. A line that you leave unsent holds prompts back for as long as it stands, also behind another tab: send it, or clear it with Ctrl+C or Ctrl+U. An agent whose prompt waited for eight seconds gets `conflict`, and nothing is typed.
- `easl agent.read` reads a terminal's text; `--since prompt` reads what came after the last prompt.
- `easl view.get` tells what you see: the part of the board, its zoom, your selection, and the tile you type in.
- `easl text.measure` and `easl object.measure` give sizes as this app draws them. HTML needs Chrome, Chromium, or Edge.
- `easl render` makes a picture of tiles, of several at once, or of an area of the board, as this app draws them. `--scale 2` makes it sharper and `--full` shows all of a long tile. The tiles can be off screen or on a background tab, and your window stays as it is. HTML and video tiles need the same browser. For every tile, the reply says whether it was drawn, and why not. This works on Linux only.
- `easl view.snapshot` makes a picture of the app's window as you see it. The board has to be on the tab that you look at. This works on Linux only.
- `easl agent.read --block last` reads what the last command in a terminal printed, with its exit status and how long it took; `--block -2` reads the one before. It knows the commands that ended since this app attached to the terminal, in bash and zsh with easl's shell integration.

If a Mac app shows the board too, the app that you used last on that board answers.

The Prompt (Primary+I) is at the bottom of the board, and grows with what you type. Its **To** line names where a prompt goes: to the agent you typed to or selected last, or to the terminals you pick there. Until you use one, that is the first agent on the board. Point at a name to see that terminal's screen. Click a name to send to another terminal in its place, **+ Add** to send to more, and × to take one off. The list shows the screen of the one that is highlighted; Up, Down, and Return pick there too. **Send** does what Primary+Return does. If you mention something from another worktree of the repository, the prompt goes to the agent that works there, if there is exactly one and you didn't pick a target yourself. An agent without easl's hooks gets the mentioned tiles as text before the prompt. If that agent waits for you, the dock shows what it asks. **Go to** takes you to its terminal. What you send to it is its answer, and carries no mentions.

Your unsent Prompt and sent history are kept separately for each board, including mentions, when you quit. Press Up in an empty Prompt to recall what you sent to its target. If you leave different drafts in two windows, the last window to close keeps its draft and Up recalls the other one first. These drafts and prompts stay on this computer in the `prompts` folder beside `settings.json`, readable by you alone.

Each installation has an ID in `client-id`, beside `settings.json`. A second copy of the app that runs at the same time gets an ID of its own until it quits. Set `serveAgents` to `false` in `settings.json` to serve no agents.

In a terminal on the board, `open` and `xdg-open` show a web address, a web page, a PDF, an image or a video beside that terminal, whether you or an agent runs them: `open https://example.com`, `open report.pdf`. So does a program that opens a browser through `$BROWSER`. Anything else goes to your desktop, as does a web page or PDF outside the board's folder and the temporary ones. Only an app on the board's own machine can show its web pages and PDFs. If none has the board open there, for example because yours is connected over SSH, a page opens as code, and `open` says that it can't show the PDF. `easl open <path>` also opens code, at a line with `easl open src/main.rs:42`. The board moves only if you are looking at that terminal, and only as far as it takes to show the tile. What you type still goes where it went.

### Point at things

Show an agent what you mean. On Linux, hold Hyper (Ctrl+Alt+Super) with or without Shift. If your window manager reserves Super-click to move windows, use Ctrl+Alt-click instead. On macOS, hold Ctrl+Option+Cmd with or without Shift; on Windows, hold Ctrl+left Alt. Move the pointer to outline what it points at. Click to add it to your next prompt, and click it again to take it out. The click does nothing to what is under it. Release the keys, or press Esc, to end it.

| Where | What you point at |
| --- | --- |
| Code | A line, or the lines you selected. Drag for several lines. |
| Changes | A line. On the line over a hunk, the whole hunk. |
| Note | A paragraph, list item, table row, quote or code block. On a heading, its whole section. |
| Browser and HTML | An element of the page: the agent gets its selector, its text and the page's address. On a picture or a canvas, also the pixel. |
| Terminal | The text you selected. Otherwise a command with its output, if the shell has easl's integration, or a line with those around it. |
| Call graph | A function, or one line of its code. |
| Image | A pixel. |
| Board | A shape or an arrow, with the sketch it is part of. On a group's title, the group with the arrows inside it. Drag from an empty place for all tiles in a box. |

Everywhere else, and below 35% zoom, it is the whole tile. The agent reads the lines, the text or the output as they are when you send the prompt.

**Mention** in a right-click menu adds what you right-clicked, and says what that is: **Mention Line 42**, **Mention List Item**. Shift+Primary+M adds what the keyboard is on: the selected lines or text, the block of the note you type in, the hunk, the page's focused element, the terminal's last command, or else the selected tiles. Several tiles together are one mention. Use these where the desktop takes Ctrl+Alt with the mouse for itself.

### Right-click menus

Right-click the board, a tile, a drawing, a group or a selection for the commands that apply there. Each item shows its shortcut. The Menu key opens the same menu for the selection, and so does Shift+F10 while no tile has the keys.

A terminal program that uses the mouse, and a web page, get the right button themselves. Hold Shift to get the menu instead.

**New Terminal Here**, **New Note Here**, **Paste** and the other items of the empty board put what they create where you clicked.

**Edit Here** on a line of a code or changes tile opens that file at that line in your editor, in a new terminal tile beside it. It runs on the board's host. The editor is `$VISUAL`, or else `$EDITOR`, as your shell on that host sets them; without either it is `nvim` or `vi`.

**Copy as Image** (Ctrl+Shift+C) and **Save as PNG** (Ctrl+Shift+E) take a picture of the selection alone, at twice its size at 100%, whatever the zoom of the board. The picture has what the tiles show now, not what you would scroll to. A very large selection gets a smaller scale, so that no side is longer than 8000 pixels. This works on Linux only.

**Save as Markdown** writes a note's text to a file. Without a desktop portal for file dialogs, both kinds of file go to `~/Downloads`.

An image tile in view shows its file again when you save it, within two seconds, or four over SSH.

### Select and group

Press `v` for Select, the default tool. Press it to leave another tool without committing a gesture.

Click an object to select it alone. Shift-click to add or remove an object. Drag on empty canvas to draw a marquee and select the objects it intersects. A marquee selects a group only when it crosses the group's header or surrounds the whole group, so a marquee drawn over members inside a group selects just those members. Each selected object shows a ring. Click empty canvas or press Esc to clear the selection. Space-drag still pans.

Select two or more objects other than groups and press Ctrl+G or Cmd+G to group them. The new group fits its members and becomes the selection. With one group selected, press Ctrl+Shift+G or Cmd+Shift+G to ungroup it. The members stay on the board and become the selection.

### Move and resize

Drag a tile, a group by its header, or an exposed rectangle, ellipse, or text shape to move it. Dragging a selected object moves all selected movable objects together, including a selected arrow whose ends are both free points. An arrow bound to an object stays attached and follows that object instead. If both a group and its member are selected, the member moves only once. Shapes leave clicks on tiles underneath them alone. Arrows do not intercept clicks. Space-drag always pans instead.

Click **Move** in the drawing toolbar or press `m` with canvas focus. Drag a tile, an exposed shape, or a group's body or header without changing selection or sending input to a typing tile. Dragging a selected tile moves the selection together. Scrolling in Move pans the board. Press Esc or `v` before release to cancel the drag without saving it.

With one object selected, drag one of its corners or edges to resize it. Its corners have handles when the object has enough room on screen. Groups fit their members and move those members together. They do not have resize handles. A resize stops at 32×24 board units or the object's starting size on an axis that was already smaller.

The viewer previews geometry after 4 pixels of motion. Release to send one edit, or press Esc before release to discard the preview without writing. A move previews its tiles, shapes, and free arrows, a group's included; the host snapshot updates ink and bound arrow routes. The viewer keeps intentional overlaps.

Press Cmd+Z on macOS or Ctrl+Z elsewhere to undo and add Shift to redo (Ctrl+Y also redoes with default bindings on Linux and Windows). When a browser page has the keyboard, the same shortcuts edit that page. On the canvas, Undo takes back the last change on the board, also one that an agent or another window made, and the footer says what it was and whose: **Undid: api moved 3 notes**. Each press goes one change further back, up to 200, and Redo makes them again until someone changes the board. What nobody chose to change is no step and stays as it is, such as an agent's state, a page's title, or the file a follow tile shows. Nor is what an agent writes on its own tiles, unless you wrote there last, or its questions: the page it refreshes all day never comes between you and your last move. An undo that would close a terminal in which something runs asks first. The host keeps these changes until the board closes, also while you switch boards or reconnect. A host before 0.3.3, or the Mac app as the host, keeps only each window's own: there, Undo and Redo act on this window's edits, leave what someone else changed since, and start over when you switch boards, close the board, or disconnect. Undo also takes back an answer to a question, or its dismissal: the question is open again, and its agent does not get an answer that it has not read yet.

The footer says what an edit did for a few seconds. It keeps saying what is still going on, or that an edit's outcome is unknown.

### Get around with the mouse

Double-click a tile's title bar to see the tile at 100%, or as wide as the window has room for. Double-click it again to go back. Zoomed out, double-click anywhere on the tile. A terminal or a browser page has the keys then. Double-click a group to enter it. Double-click a drawing's text to edit it.

Drag with the middle button to move the board from anywhere, also from over a tile. A terminal program that reads the mouse, and a page, keep the middle button while you type in them.

### Where new tiles go

A new terminal, note, page, or file goes into the free space beside the selected tile, or else nearest the middle of the view, and never on top of another tile. The board moves only as far as it takes to show it. A file that you drop, and what you create from the menu of the empty canvas, goes to the free space nearest the pointer.

### Close tiles

A terminal without a name of its own is called what its program calls it, else by its folder. A title bar starts with a mark for the kind of tile. On an agent's terminal, the mark says that the agent works, needs you, or is done. Point at the title bar for the controls: the zoom, **Restart** on a terminal, and the cross.

Press Ctrl+W (Cmd+W on macOS) to close the selected tiles, or click the cross at the right end of a title bar. The key then selects the nearest tile left, so you can press it again. Undo brings them back in one step.

Closing a terminal ends what runs in it, so it asks first, and on Linux names the programs of a terminal on this machine: `Closing it ends omp and 1 background process (next dev).` Enter and Esc keep the terminal. Click **Close** or press Ctrl+Backspace (⌘⌫) to end it. Undo then brings the tile back with a new session.

In a terminal, Ctrl+W belongs to the shell on Linux and Windows. Press Ctrl+Shift+W there.

An intervening host edit or deletion can cancel the drag or cause the host to refuse the release. The footer reports the outcome and the viewer shows the host's geometry. If the connection ends before the reply arrives, the viewer does not retry the write. Reconnect to see what the host saved.

Use **+**, `b`, or **File ▸ Open Board…** to list the boards open on the connected host, and over SSH or a relay [its closed boards](#manage-local-boards) too. Type to filter by title or ID. Right-click a tab to close it or the others, or to copy the path of its folder. A middle click closes a tab too. Move with ↑/↓ or Ctrl+P/Ctrl+N (`k`/`j` with an empty filter), then press Enter or click a board. Press Esc or click outside to dismiss. The first visit fits the board if no viewport was saved.

Board picker shortcuts don't take keys away from the ask composer. An answer draft stays with its board; review it if the board or ask changed before sending.

### Draw on the canvas

Use the drawing toolbar at the top center, or press `V`, `M`, `R`, `O`, `A`, `T`, or `P` for Select, Move, Rectangle, Ellipse, Arrow, Text, or Draw.

While one of these draws, or a drawing is selected, a second bar below holds the colors and the fill. Choose Default/Black, Grey, Blue, Green, Orange, Red, or Violet. **Fill** cycles through **None**, **Tint**, and **Solid** for rectangles and ellipses. Select a drawing and choose a color to change it. Select a rectangle or ellipse and use **Fill** to change its fill. If another client changes that color or fill on one object in a batch, Undo reverts the other objects and reports the number it skipped.

Choose Rectangle or Ellipse and drag on the canvas. The preview starts after 4 px of pointer motion. Each side must span at least 8 board units to create the shape on release. Then type its label at once, or press Enter or `e` on it later.

Press `t` for Text and click where it goes, then type. It grows with its text and wraps at 320 px, or at the width you drag. Enter, Esc, or a click elsewhere keeps it, Shift+Enter starts a new line, and a text without letters goes away again.

Press `a` for Arrow. Drag from one end to the other to draw a straight arrow. An end on an object attaches to it. An end on empty canvas stays at the point where you placed it. An arrow's label sits on its middle. When the arrow is too short for it, the label moves to the nearest free place, and a dashed line leads to it.

Type right after you drew an arrow to label it. Click its line or its label to select it, and double-click it or press Enter to change the label. Drag one of its ends to attach it to another object or to put it elsewhere. While you drag tiles, their arrows and the frame of their group move along.

Press Esc before release to discard a drawing without writing. Press `v` to return to Select. A finished drawing is one undoable edit. When the connection stops, `r` still retries when offered. In the work panel, `a` still starts an answer.

Freehand strokes save to the board where you drew them, even if you switch tabs before the host replies. Closing the tab or losing the connection can leave queued strokes unsaved. The footer reports that separately from any edit whose outcome is unknown. Long strokes preserve the shape along the full path within the 512-point limit.

### Notes and deletion

Press Ctrl+N (Cmd+N on macOS) and type: a new note opens in [free space](#where-new-tiles-go), and goes away again if you leave it empty. `n` alone still selects the next open ask.

You type in a note right on its tile. Click in its text to type there, or select it by its title bar and press Enter or `e`. Esc leaves the text and keeps the note selected; a second Esc selects nothing. Drag over its text to select some; its title bar moves the note. The note keeps its size and its zoom, and shows its Markdown as plain text with quiet colors. Enter goes on with a list, numbered or not, or with a quote, and ends it on an empty item; Shift+Enter starts a plain line. Tab and Shift+Tab move the lines of a list in and out. A long note scrolls with the wheel or its scroll bar and keeps the caret in view. You can pan and zoom the board meanwhile. A click on a task box ticks it when you are not typing in the note.

Everything you typed is saved once you leave: with Esc or Ctrl+Enter (⌘↩ on macOS), or by a click elsewhere, another tile, a tool, another tab, or as you quit. While you type, Ctrl+Z takes back what you typed. After you leave, one Ctrl+Z on the board takes back the whole edit. Nothing is written if the text is as it was.

A group's title and the text of a rectangle, an ellipse, or a text work the same way. Enter saves there, and Shift+Enter starts a new line in a shape.

Every text field has a caret: a note or a label, an answer's note, Find's query, and the switcher's filter. ←/→ move it a character, Ctrl+←/→ (Option on macOS) a word, Home/End (also ⌘←/→ on macOS) to the ends of the line, and Ctrl+Home/End (⌘↑/↓ on macOS) to the ends of the field; in a field of several lines, ↑/↓ move it a line and keep its column. A `\r\n` line break, as another client may write one, counts as one character: no key stops between its two. Shift with any of them selects, and Ctrl+A (⌘A) selects everything. Typing replaces the selection, even with the same text. Backspace and Delete erase it, or the character before or after the caret, and Ctrl+Backspace and Ctrl+Delete (Option on macOS) a word. Ctrl+C, Ctrl+X, and Ctrl+V (⌘ on macOS) copy, cut, and paste, and neither reads nor writes the clipboard on the window's thread. On Wayland, Copy and Cut use `wl-copy`, as a paste uses `wl-paste`; without it, nothing is copied. On macOS they put the text on the pasteboard as plain text, exactly as typed, even text that starts as RTF or EPS does, from a process of the viewer's own that begins to change the pasteboard only while the Copy or Cut still has time: a pasteboard that AppKit cannot reach ends that process alone, and the Copy or Cut did not take. On X11 the viewer holds the clipboard itself, on a connection and a thread of its own, and hands the text to whoever asks for it at a time while it held the clipboard, by the X server's clock, or at no time, and to each target of a `MULTIPLE` request, up to 1,024 of them; a request for a kind of text it does not offer, or one that the X server does not tell the time for within 2 seconds, it refuses alone, and keeps the clipboard and its text. It takes the clipboard for a Copy or Cut only in its turn, never while the one before it is still on its way, and then reads the clipboard back: the Copy or Cut took only if the clipboard hands back the same text within 2 seconds, setting up each connection and the last reply included. An auth file that stalls holds up no Copy or Cut past its 2 seconds, nor the ones after it, and once nothing waits for it, its read ends, so that the next opens the file anew. Those 2 seconds start when the Copy or Cut is made: one whose time runs out while it waits behind another never reaches the clipboard. When the window closes, a `wl-copy` still at work is stopped and reaped first, and on X11 the viewer hands its text to the clipboard manager, if one runs, also when the manager asks for it with `MULTIPLE`. The window's close gives all of that 20 ms, so a stalled clipboard manager never holds up a quit; a manager that has not taken the text by then goes without it. A paste shows as nothing over what it replaces until the clipboard answers, and a Cut's text goes at once. Keys, typing, pastes, and Cuts after them do as they would had each paste landed the moment you asked for it, and each Cut been taken or refused the moment you made it, whatever order the clipboard answers them in: Backspace right after Ctrl+V erases the end of what the paste brings. So if the clipboard does not take a Cut's text, the text comes back exactly where it was, whole, even between a `\r` and a `\n`, unless what you did since replaced it, as it would have; `b`, then `ac`, cut from `abc` and refused, bring back `abc`, and a Cut that the clipboard took takes only the text it put there. A Copy or Cut made before the one on its way is written gives way to the next, and a Cut that gives way comes back at once. While a Cut waits to hear, its field keeps room for its text, as it does for what a waiting paste replaces, even in a note that the host holds longer than 1 MiB, and an answer with it waits to be sent. A paste brings its text as the clipboard holds it, a `\r` on its own included, with each `\r\n` made a line feed. What the clipboard answers shows at once, though a paste asked for before it still waits, and Ctrl+A in an empty field selects what a waiting paste brings once it lands. A paste whose text can no longer change the field, as once you type over all of where it would land, waits no more, and its read of the clipboard stops unless another paste shares it. Enter in Find or the switcher waits for a paste or Cut in its field, then picks from what that matches; any other key lets it go. A title, Find, and the switcher take only a paste's first line, at most 1 KiB of it, even of a paste longer than a note holds. The selection is lit, the caret does not blink, and a long text shows the lines around the caret, after its size, as in `… (128 KiB)`, when its start is cut.

What an input method composes shows at the caret, in place of the selection, which it replaces only when it commits; if you cancel it, the selection is still there. On macOS, where AppKit ends a composition without committing it, what it composed stays; a range it names while composing counts from the start of what it composes; and a commit over part of a composition commits the rest around it. In every field, an input method that commits nothing over no range, as Windows' Japanese one does when it cancels, deletes nothing. Ctrl+X while an input method composes ends the composition first. On Windows, AltGr and dead-key combinations type their committed characters into a note, Find, the switcher, and an answer's note. Save pressed during a paste runs once after the paste lands, unless the paste fails, the editor is closed, or you change the draft again, compose, or paste again. A failed paste does not stop it when a later paste replaces all of the text whatever the failed one would have brought; a later paste that replaced all of the text only because the earlier one failed does not count, and the editor says the earlier one failed. Backspace or Delete while Save waits counts as a change only if it erases something once the paste lands. Save pressed while a Cut waits to hear is not sent if the clipboard does not take its text: the editor says the text is back, and the next Save sends it. A paste lands over what was selected when you asked for it, in every field, as if it had landed at once: a paste over a selection that holds all of where an earlier one lands replaces what the earlier one brings too, and Ctrl+V twice over one selection pastes twice. One that would make the title or text longer than 1 MiB is refused, and leaves the text and its selection as they were.

If the connection goes while you type, go on: the note says **Not saved yet** and is saved once Ctrl+R (⌘R on macOS) or the viewer itself has reconnected. If someone else, such as an agent, changes the note while you type in it, both texts stay. The note then says **Changed by someone else**: **Keep mine** (Ctrl+Enter) saves yours, and **Keep theirs** (Ctrl+Shift+Enter) takes the other, with yours one Ctrl+Z away. If someone deletes it, what you typed since makes it again. `easld` lists only the first 400 characters of a long note, so typing in one begins once the viewer has read it whole.

Press Delete or Backspace to delete the selection in one undoable step. With terminals in it, it asks first, as [closing them](#close-tiles) does. A deleted group's members stay unless you selected them too. Nothing is deleted while you drag, pan, or type, or while another edit waits for the host.

Undo restores a deletion, reverts a note's text, a group's title, or a shape's text, or removes a note this window created, unless someone changed it since.

Multi-object moves and deletes, grouping, and ungrouping each use one undoable `object.batch`. The host applies the entire batch only if the board is still at the opening and revision the viewer read. Single-object moves and resizes still use `object.update`. A single-object delete still uses `object.delete` and names the board's opening, and so does each terminal of a larger one, all in the same step.

### Step through a board

Press Ctrl+Alt+Arrow, or Ctrl+Alt+H, J, K, or L for left, down, up, or right (Cmd+Option on macOS), from the board or from inside a tile, or choose **Step Left**, **Step Right**, **Step Up**, or **Step Down** in **View ▸ Step Through the Board**. Left and Right follow `next_step` arrows backward and forward. Step Right from a group starts its walkthrough. With nothing selected, it starts the walkthrough nearest the center of the view. At either end, the view stays put.

Without a walkthrough in that direction, the step picks a tile by position and prefers tiles in the same row or column. The opposite arrow reverses a geometric step unless an authored edge or boundary takes priority. A step selects its destination and gives typing to a live terminal or browser that is ready. Back and Forward restore the selection without giving a tile typing.

### Find and inspect

With a visible Code tile selected, Ctrl+F or Cmd+F searches that tile; `/` still opens board Find.

Press `/`, Ctrl+F, or Cmd+F to find an object on the board you're viewing. Type to match titles, kinds, IDs, the title of each group an object is in, a terminal's model, an ask's asker, and the text a tile shows. Every word must match. Exact titles come first, then titles that start with what you typed, then titles with a word that does, then other titles, then the rest. Each set stays in reading order. Find lists the best 50 and counts the rest. Move with ↑/↓, Tab and Shift+Tab, or Ctrl+P/Ctrl+N, or a page of rows at a time with Page Up/Page Down, which stop at the first and last rows, then press Enter or click a row to select that object and center it, zooming to fit it if it's too small to show its title or too big for the view. Press Esc or click outside to close Find. Like the switcher, Find takes no keys from the ask composer. It closes if the link ends or you switch boards.

Use **View ▸ Go to…** or Ctrl+P (Cmd+P on macOS) to go anywhere without first leaving a typing tile. In a typing terminal on Linux and Windows, press Ctrl+Shift+P. It lists what needs you first, then the code you were at last, groups, tiles, and the other open boards. Type to find these, the headings of notes, commands, and the files in the board's folder; every word must match. `path:line` opens a file at that line. When nothing has the name you typed, Go to looks for it among the symbols, in the language server or else in the text. Start with `@` to list only symbols, or with `>` to list only commands. Press the shortcut again to select what you typed. Move with ↑/↓ or Page Up/Page Down: the board shows the tile under the cursor. Enter or click goes there and gives typing to a ready terminal. Ctrl+Enter (Cmd+Enter on macOS) or Ctrl-click opens a file in a new tile beside the selected one. Esc or a click outside puts the view back and returns typing to the previous tile.

Use **View ▸ Back** and **View ▸ Forward**, or Ctrl+`[` and Ctrl+`]` (Cmd on macOS), to retrace Go to, Find, link, and walkthrough jumps. A saved shortcut takes priority over the default Forward shortcut. A typing tile keeps the bracket keys. Use the View menu directly, or choose **View ▸ Leave Tile** before using the shortcuts. In a typing terminal, Ctrl+Shift+`[` and Ctrl+Shift+`]` retrace **Go to Next Needs-You** on Linux and Windows. History restores the view and selection without giving a tile the keyboard. A new jump after Back drops the forward history. Switching boards clears the history.

Press `i`, or choose **Object ▸ Inspect** or **Inspect** in a tile's menu, to inspect the selection (Enter does too, except on a terminal, a page, or an HTML tile, which it gives the keys): a read-only sheet with its title, kind, ID, revision, every group it is in, position and size, asker or model, and all of its text, which a tile cuts to the rows it has room for and lines of 160 characters, and hides when zoomed out. A note shows as on its tile, without its Markdown marks, but whole, and so do a URL, a command, a path, a caption, and a shape's text: ↑/↓ or `k`/`j`, Page Up/Down, Space, Home, and End scroll it. The heading shows two lines of the title at most, and a title it might cut at the window's width shows whole above the text too, as the window narrows or widens. `easld` lists only a long note's first 400 characters, and the sheet says so. The sheet reads and lays out at most 32 KiB of what it shows in all, counting a title it shows above the text, a group's members, an ask's options and their reasons, an ask's state under them, and the spaces that show a tab in a note's code, and says when it shows only the start, in bytes when the two sizes would round alike. Each line of what the object is shows at most the first line and 256 bytes of a kind, an ID, a group's title, an asker, a model, or an expiry, with an ellipsis if there is more. `C` or Copy puts the text on the clipboard as written, with its indentation, blank lines, and line ends, even text of nothing but those, which the sheet shows as none: a note's Markdown, a shape's text, an arrow's caption, a URL, or an image's caption, and then a group's members or an ask's options. It copies up to 4 MiB in all: GPUI's X11 clipboard hands text over in one request, which an X server takes up to 16 MiB of, and the sheet says when Copy takes only the start. The sheet says Copied only once the clipboard took the text, and says so when it did not. An ask that is answered, cancelled, expired, or archived still shows who asked it, its options and their reasons, and copies them, but only an open ask can be answered: on one, `A` or Answer in Needs you opens the drawer on it and starts an answer there, which sends nothing until you confirm it. The sheet follows live updates, says in amber when the host deletes its object, and closes when you switch boards. An object still on the board with nothing to draw, such as an ask resized to no width, is not deleted: the sheet follows it, and it stays selected, so Enter or `i` inspects it again. Press Esc or `i` to close the sheet. A key held down that opens or closes Find, the sheet, or the switcher acts once: until it comes up, its repeats do nothing, so a held `/` types nothing into Find, a held `i` leaves the sheet open, and a held Enter in Find jumps once. Once another window takes the keyboard, the viewer takes every key as up, since X11 gives a key's release to that window: a key let go there acts at its next press once the viewer has the keyboard back. GPUI tells an X11 repeat from a press only by the release before the next press, so a key held down all along repeats into the viewer as presses once it is back, as in other X11 windows.

### See what needs you

Press `h`, or click **Work** in the footer, to open the work panel beside the board. Press `h` again to close it. It stays open while you work on the board, and it is there again at the next start.

- **Needs you** lists the open questions, blocked terminals, and marked tiles of every open tab. What needs you stands out in every section, and what is done or idle steps back. Highlight a question of this board to answer it in the panel.
- **Agents** lists every terminal with an agent: what it does, and for how long. Who has waited longest for you comes first. Idle agents come last. An agent that your own commands list can say more: click it to see its tasks, its subagents, and what it last said.
- **Pull requests** lists your open pull requests, if the board's host has `gh` and you are signed in.

Click a row, or highlight it with ↑/↓ or `k`/`j` and press Enter, to go to its tile or open its page. ←/→ fold a section or a row that opens. Tab moves through a row's buttons, and Enter presses one. Esc closes the panel. A click on the board gives it the keys back, and a click in the panel takes them again. Right-click a section's title, or click **…** in it, to move or hide the section, and right-click a row for what you can do with it. Drag the panel's edge to resize it, and double-click the edge for the default width.

A highlighted question shows all that its tile does. See [Answer a question](#answer-a-question). A context chip for a tile that is gone says so. Press `n` or Shift+`n` to select the next or previous open question without the panel.

Order, folds, hidden sections, and width are in `settings.json` under `workPanel`. Set `"side": "left"` there to put the panel on the left.

#### Add your own work

Commands on the board's host can add to-dos, tickets, messages, or anything else. Name them in `~/.config/easl/work.json` on that host. The app never reads this file from a project folder.

```json
{
  "feeds": [
    { "run": ["my-work", "--json"], "every": 30 }
  ]
}
```

`every` is in seconds, 10 at least. The app runs a command in your home folder with your login shell's `PATH`, only while the panel is open, and stops it after 20 seconds or when the panel closes. With `work.json`, the pull requests come from your commands too, not from `gh`.

A command prints its sections:

```json
{
  "version": 1,
  "sections": [
    {
      "id": "todo",
      "title": "To do",
      "total": 1,
      "items": [
        {
          "id": "todo:1",
          "title": "Renew the certificate",
          "state": "needs_you",
          "project": "website",
          "at": "2026-01-02T09:00:00Z",
          "steps": ["Create a key", "Upload it"],
          "actions": [{ "id": "done", "label": "Done", "command": ["my-work", "done", "1"] }]
        }
      ]
    }
  ]
}
```

- An item needs an `id`, which no other item in its section has, and a `title`. `state` is `needs_you`, `failed`, `working`, `waiting`, `ready`, `done`, or `idle`.
- `status`, `detail`, `project`, `at`, and `progress` (`{"done": 2, "total": 5}`) add to the row.
- `object` is a tile to go to, and `url` a page to open. `image` and `video` are files on the board's host: a picture (`png`, `jpg`, `gif`, `webp`, `svg`, `bmp`, `tif`, `heic`) or a video (`mp4`, `m4v`, `mov`). The app ignores any other file. An absolute path or one from `~/` can be in any folder. A relative path starts at the `root` that the command prints beside `version`, an absolute path, or else at the folder of the board that you see, and `..` cannot leave that folder. `copy` is text for a **Copy** button.
- `items` makes the item a group that folds.
- For something at work, such as an agent, `at` is when it last did something and `since` when it began. Rows of one state go by `since`, so that they keep their place. `facts` are a few words each below the title (`["3 subagents"]`).
- What a click on the row then shows: `said`, the last thing it said, `task`, what it was asked to do, and `sections`, lists of its own in the same shape as the panel's, such as its tasks. They hold 100 rows at most, and no `sections` inside them.
- An action runs once per press. The app then reads the command again.
- The sections `needs_you` and `agents` join the panel's own. An item whose `object` is a question or terminal on an open board shares that tile's row.
- If a source is down, print its last items with `error` and `asOf`, the time they are from.

A section shows 200 rows at most, and a command can print 1 MiB.

### Answer a question

Answer a question on its tile, or in its row of the work panel. Both show the same answer, so you can start in one and finish in the other.

A tile shows the whole question at 35% zoom and more, and scrolls when the question is taller than the tile. The title bar shows who asks, and the time left once that is under an hour. The options show their reasons, and **Recommended** marks the asker's pick. In a small tile the options come first: the question gets shorter, and then moves into the title bar. An answered question says who answered it, when, and who asked. Click a context chip to go to a tile, open a web page, or open a file at its lines in a Code tile beside the question.

Click an option to pick it, and click it again to unpick it. Add a note if you want to, and drag the **Confidence** slider if the question has one. The cross clears the confidence. Then click **Answer**. **Dismiss** takes the question back without an answer.

Drag over the text of a question to select it, open or closed, and copy it with Ctrl+C (Cmd+C on macOS). A double-click on what is no button selects a word, a third click all of that text. The title bar moves the tile.

With the keyboard, select the tile, or highlight the question in the panel:

| Key | On a selected tile | In the panel |
| --- | --- | --- |
| Enter | Starts an answer with the recommended option | Goes to the tile |
| `a` | | Starts an answer with the recommended option |
| `1`–`9` | Picks an option | |
| Tab | Types a note | |

Once an answer is started, the keys are the same in both:

| Key | Action |
| --- | --- |
| `1`–`9`, or ↑/↓ | Picks an option |
| ←/→ | Lowers or raises the confidence by 10% |
| Tab | Goes to the note, and back |
| Enter | Sends the answer |
| Shift+Enter | Starts a new line in the note |
| Esc | Leaves the note, and then drops the answer |

Nothing is sent before Enter or **Answer**. If you select another tile, highlight another row, or lose the connection, the answer stays as you left it. A question without options takes a note alone. One with options takes an option, a note, or both. If a question closes while you type its note, your keys do nothing until you press Esc, so they reach no shortcut and no other question.

A closed question shows the answer, who gave it, and when. If the question has a right answer, it says **Right** or **Wrong** and shows the right option with its reason. Click **Archive** to put it away.

A note holds at most 1 MiB. A paste that would take it past that lands nowhere. The note says `Too long to paste: 40.0 MiB. A note holds at most 1.0 MiB.` On X11 the viewer stops counting at the limit and may report only a minimum size. A key that would take the note past the limit says `The note is full: it holds at most 1.0 MiB.` Either way the note stays as it was, and Enter sends it. An answer is short enough for `easld` to keep and send back.

On X11 a paste reads the clipboard on its own connection, off the window's thread. The clipboard's owner can stall without blocking Esc, Ctrl+Q, or other input. A separate XFixes connection watches clipboard ownership, including when the same window takes ownership again. Pastes in the same stretch of typing can share an in-flight read while the clipboard generation is unchanged. If the viewer cannot establish ownership continuity at the keypress, the paste brings nothing rather than taking a later owner's text. Without XFixes, it cannot establish that continuity for external owners. At most four data reads run at once; when another needs a slot, the oldest gives way. Each read has at most four seconds from when it was first requested, including any wait for a preceding Copy or connection setup. Leaving the field or ending the stretch of typing cancels its reads, so a later stretch reads the clipboard anew. Each paste lands where it was requested if the draft still accepts it. Until then the note says `Waiting for the clipboard…`, and Enter and Answer wait too. On Wayland a paste uses `wl-paste` off the window's thread (if it is missing from `PATH`, the paste brings nothing). macOS uses `pbpaste`, and Windows uses system clipboard calls. On these platforms, pastes can share a read only before it starts reading. On Windows, a read can wait within its four-second deadline while another read or program holds the clipboard open.

An answer is one API v2 request, `object.update` on the question, with no `caller`, so the host records the user as `answer.by` and stamps `answer.at` itself. To `easld`, whose `board.get` names each opening of the board in `opening`, a new one each time it opens the board, the request also names the board the viewer follows, the opening that its snapshot came from, and the step of this window's history that Undo takes back:

```json
{"id": "easl-viewer-answer", "method": "object.update", "params": {"id": "obj_ASK", "board": "brd_0b154c437bd2884c330f", "opening": "6VHN7RGX5OKABMZAJW7PLN2FBL", "viewer": "vw_5d1c0f9a3b7e2468", "step": 4, "rev": 7, "props": {"status": "answered", "answer": {"option": "later", "note": "after the freeze"}}}}
```

`easld` writes it to the question on that board alone, even when another open board, such as one restored from a copy of this board's file, holds an object with the same ID, and only while the board is in that opening. Once `easld` has closed the board and opened it again, even with another question at the same ID and revision, it refuses the answer with `conflict` and changes nothing, however late the viewer hears of the close. A host that reports no `opening`, as the Mac app does, is sent neither. `easld` also refuses, with `too_large` and with nothing changed, an `object.update` that would make the question's `object.get`, its board's `board.get` (attention markers and all), or the update's own reply, a longer line than it can send over a connection: 33,554,432 bytes, room for a request id of up to 128 bytes of JSON included. Those lines are measured as `easld` may yet write them itself, with no write asked of it: a question expired once its `expiresAt` passes and archived once it has closed, an object deleted once its `expires` passes, the groups refit and the arrows let go around what moves or goes, a working terminal marked restored as its board opens again, the receipts of composer prompts that go back to their viewer. What of those it still can't send, on a board that was already longer, it leaves as it is and tries again a minute later, the questions it would archive as the board opens among them. So the panel's own read of the board stays within that line as its asks expire and are archived, and as the host closes and opens the board again.

The answer also takes `confidence`, from 0 to 1. **Dismiss** sends `"props": {"status": "cancelled"}` instead, and **Archive** sends `"props": {"archived": true}`.

`rev` is the revision of the question that you see, so the host refuses an answer to a question that has changed since. If the question, its options, or its context change while you answer, the tile and the panel say `Question changed`. If the board was read again after a lost connection, or was closed and opened again, they say `Board reloaded`. The button then reads **Keep answer**: it keeps what you composed and sends nothing, and the next press sends it. A tile that only moved or changed size needs no such check. A held key and a double click count as one press.

When an answer does not go through, it stays as it was, with the reason beside the buttons:

| Message | What happened |
| --- | --- |
| `Already answered`, `Already cancelled`, `Already expired` | The question closed first. |
| `Changed on the host` | The question changed before the answer arrived. |
| `Gone from the host` | The question was deleted. |
| `Not sent: not connected` | There was no connection. |
| `Not sent: the board is closed`, `Not sent: the board reopened` | The host closed the board before the answer went. |
| `Not sent: the note is too large` | The host could not send the question back with that note. |
| `Connection lost: may not have arrived` | The connection ended before the host replied. Once it is back, the board shows whether the question is still open. |
| `Not recorded` | The host took the answer, but the board came back without it, as from an older copy. |

After a refusal the app reads the board again at once. A board opened with `--reply` has no connection, so its questions show no buttons.

### Themes

**Settings… ▸ Theme** shows each theme as a small board. Choose **Custom** to make your own: it starts as the theme you had. **Background** and **Accent** each have a hue, a color strength, and a lightness, or take a `#rrggbb` that you type or paste. **Contrast** says how far tiles, lines, and text stand apart. **Corners** rounds tiles and controls. The board follows while you drag. Every other color comes from these, for the board, terminals, and HTML tiles, and text stays readable on any background. A background of a middle gray moves to the nearest that text can be read on.

A custom theme is under `custom` in `settings.json`:

```json
{
  "theme": "custom",
  "custom": {
    "background": "#0b0b0b",
    "accent": "#ff7a33",
    "contrast": 50,
    "corners": 8,
    "colors": { "ansiRed": "#f0604f" }
  }
}
```

`contrast` goes from 0 to 100 and `corners` from 0 to 16. `colors` replaces single colors of this theme. To keep a theme under a name, put what `custom` holds in `themes/NAME.json` beside `settings.json`; it then shows with the others. In a custom or named theme, terminals have the theme's background and text color. Their 16 colors stay those of your Ghostty config, unless the theme sets them.

If an edit is invalid, Desktop uses the last good settings, active theme or shortcuts, including after restart if a backup was saved. In **Settings…**, choose **Reset desktop configuration** on either **Theme** or **Mods**. This restores the default appearance and shortcuts and turns mods off without resetting terminal preferences or connections. Desktop keeps replaced config files in `.easl-recovery` and leaves named theme and mod files untouched.

## Build and package locally

From `clients/desktop`, build with Rust 1.100.0:

```sh
cargo build --locked --release -j 4
```

On Debian or Ubuntu, install `libxkbcommon-x11-dev libxcb1-dev libwayland-dev libvulkan-dev` for the build. The Linux build supports X11 and Wayland and loads fontconfig at runtime. It needs neither `pkg-config` nor fontconfig's headers.

The macOS build uses font-kit and runtime Metal shaders. The Windows build needs Microsoft's MSVC tools and the Windows SDK for GPUI's Direct3D renderer. GPUI finds the SDK's `fxc.exe` through the registry, `PATH`, or `GPUI_FXC_PATH`. Build on Windows, not from Linux. In PowerShell, set `$env:RUSTFLAGS = '-C target-feature=+crt-static'` before building to make the `.exe` run without the Visual C++ redistributable.

Run the packaging script on the matching platform and architecture. On Linux, pass the built executable, `easld`, `zmx`, and a directory for the archive:

```sh
CGO_ENABLED=0 go build -C ../../easld -o "$PWD/target/easld" ./cmd/easld
packaging/package-linux.sh "${CARGO_TARGET_DIR:-$PWD/target}/release/easl-desktop" \
  target/easld "$(../../scripts/fetch-zmx.sh target)" target/dist
```

On Apple silicon, pass `packaging/package-macos.sh` the same four. The script needs Python 3.11 or newer to read the version from `Cargo.toml`. On Windows, `cargo build --locked --release -j 4` builds both `easl-desktop.exe` and `easl-session.exe`; build `easld.exe` with Go 1.26 and package all three in PowerShell:

```powershell
$env:CGO_ENABLED = '0'
go build -C ..\..\easld -trimpath -ldflags '-s -w' -o .\target\easld.exe .\cmd\easld
.\packaging\package-windows.ps1 -Binary .\target\release\easl-desktop.exe -Easld .\target\easld.exe -Session .\target\release\easl-session.exe -OutputDirectory .\target\dist
```

The script verifies the PE binaries and uses `rustc` to build the Explorer launcher.

The `desktop` workflow builds, tests, and packages the app on all three platforms. The `Desktop release` workflow uses the same builds. It publishes on a `desktop-v*` tag push when the tag matches the version in `clients/desktop/Cargo.toml`. To stage a draft manually, leave the tag input blank. The workflow builds the selected ref and derives `desktop-v<VERSION>` from its Cargo version. To build an existing desktop tag instead, enter that tag. Manual runs leave the release as a draft unless you set `draft` to false.

`Desktop release` signs and notarizes the macOS app with `packaging/notarize-macos.sh` when the repository has the signing secrets of the Mac app ([docs/releasing.md](../../docs/releasing.md#one-time-setup)). Without them the archive keeps its ad-hoc signature. `packaging/notarize-macos.sh --dry-run ARCHIVE OUTPUT` signs ad hoc in the same way and submits nothing; the `desktop` workflow runs it each time.

## Verify in private

The Rust contract and stream tests do not need GPUI or a display. `stdio_transport` runs on every platform: it spawns relays, including one given `--ssh`'s exact arguments, from its own test binary:

```sh
cargo test --locked --release -j 4 --no-default-features --lib --test contract --test live_transport --test stdio_transport
```

To check the viewer's labels, camera, keyboard navigation, and command line, run `cargo test --locked --release -j 4 --bin easl-desktop`.

On Linux, run the native check with the built viewer, an existing `easld` binary, Python with Pillow, Xvfb, xauth, xdotool, setxkbmap, and FFmpeg with `x11grab`. The kernel must let unprivileged users create user, network, and mount namespaces, and `/tmp/.X11-unix` must exist, as systemd creates it at boot. In a container without it, run `mkdir -m 1777 /tmp/.X11-unix` first. Give the script a new output directory. It serves only a synthetic board in a private daemon home and renders it in a private X11 display, inside its own user, network, and mount namespaces. Do not supply a live socket or board file.

The native check also needs Mesa's lavapipe Vulkan driver. The script looks for `lvp_icd*.json` in `/usr/share/vulkan/icd.d`.

Run all proofs with one command:

```sh
python3 tests/prove_all_x11.py \
  --viewer "${CARGO_TARGET_DIR:-$PWD/target}/release/easl-desktop" \
  --easld /absolute/path/to/easld \
  --zmx /absolute/path/to/zmx \
  --out /absolute/path/to/new-evidence
```

It prints one line for each: `PASS`, `FAIL` with the step it stopped at, or `SKIP` with the program that this machine does not have. Name some to run only those, such as `x11:notes terminal`; `--help` lists the names. All need Tesseract, xclip, and Git too. Time limits grow with the load of the machine. On a machine with twice the work it has room for, a proof that fails runs once more, and its line says so. `--jobs` sets how many run at once.

The replay without an option checks what a board looks like:

```sh
python3 tests/prove_x11.py \
  --viewer "${CARGO_TARGET_DIR:-$PWD/target}/release/easl-desktop" \
  --easld /absolute/path/to/easld \
  --out /absolute/path/to/new-evidence
```

Run `tests/prove_m13_x11.py` with the same viewer and daemon, plus `--zmx /absolute/path/to/zmx` and `--scratch-parent /absolute/path/to/private/tmp`. The replay also needs `tesseract` and `xinput`. It checks dot placement on wide windows, author marks, the undimmed group frame, and reveal fade, then checks saved strokes and partial Undo against the private daemon.

Run `tests/prove_m14_x11.py` with the same arguments. It checks image files that the host leaves to the viewer, dropped files, Open File, and images pasted and dropped into a live terminal, on a local socket and through a fake `ssh`. It fails if a pan key takes 50 ms or more to redraw, also while twelve 24-megapixel images decode, or if the idle board redraws. The 50 ms leaves out time the viewer's main thread waited for a busy host to run it. Add `--baseline /absolute/path/to/viewer` to capture and time an earlier build on the same board.

These take the same arguments and check one feature each: `tests/prove_notifications_x11.py` (needs `dbus-daemon`), `tests/prove_follow_files_x11.py`, `tests/prove_terminal_x11.py` (needs `xclip`), `tests/prove_changes_actions_x11.py`, `tests/prove_code_nav_x11.py` and `tests/prove_call_graphs_x11.py` (need `rust-analyzer`), `tests/prove_client_link_x11.py` (needs `bun`), `tests/prove_pictures_x11.py` (needs `bun`, Git, and Chrome), `tests/prove_host_ports_x11.py` (needs Chrome and `sshd`), `tests/prove_browser_host_x11.py` (needs `bun`, Chrome, `dbus-daemon`, and `python3-dbus`), `tests/prove_draws_on_x11.py` (needs `bun` and Chrome), `tests/prove_menus_x11.py` (needs `xclip`), `tests/prove_point_at_x11.py` (needs Chrome), `tests/prove_live_web_x11.py` (needs Chrome and FFmpeg), and `tests/prove_scroll_x11.py` (needs Chrome, Git, and `xclip`).

Run `tests/prove_work_panel_x11.py` with `--viewer`, `--easld`, `--out`, and `--scratch-parent`. It needs Tesseract. It answers a question in the work panel, runs an action once, and checks that an open panel redraws once a minute at most. It also checks that every command ends when the panel closes, the connection drops, or the app quits, on this machine, through a stand-in for `ssh`, and, if `sshd` is installed, through one of its own on a private loopback.

Run `tests/prove_ask_tile_x11.py` with the same arguments. It needs Tesseract too. It answers one question on its tile with the mouse and one with the keyboard, then one that changes under its answer, and dismisses and archives another. It checks what the host recorded each time.

`tests/prove_install_x11.py` takes `--viewer`, `--easld`, `--zmx`, and `--out`, and needs Tesseract and binutils. It installs the package in a private home without `easld` and `zmx`, opens a board there and types in a terminal, starts the app from the desktop entry, reopens tabs over a stand-in for SSH, and updates from a local server while the terminal runs. In a second home it checks that an `easld` that runs there keeps its files and its process.

Add `--code` to check live code-tile pixels, range highlights, wheel ownership, window boundaries, and idle work against a private `easld`.

Add `--notes-only` to check live Markdown note tiles over a local socket and a relay. The proof checks pixels past the snapshot preview, wheel ownership, edit refresh, viewport-gated reads, and idle work. Use `--notes` for typing in notes.

`tests/prove_note_images_x11.py VIEWER EASLD OUT` checks four wide images and a tall image at 2× display scale, a late chart, a saved text edit, and a regenerated chart. Add `--ssh` to use private OpenSSH and check that panning away or switching to a local board stops slow attachment reads.

Add `--note-link-keys` to check that Tab and Shift+Tab move among note links, Enter follows a link, and board shortcuts cannot delete, edit, or quit while a link has focus. Escape gives the canvas its keyboard shortcuts back without clearing the selection.
The same replay opens **File ▸ New Note** with a link focused and checks that the first typed character reaches the note without Escape.

Add `--changes-only` to check live changes tiles over a local socket and a relay against a real git repository. The proof checks each visible row's kind and number against `git diff`, wheel ownership, the window past the first 200 rows, revision refresh, viewport-gated reads, idle work, and the static fallback when the host refuses `changes.preview`.

The replay also runs the viewer with `GPUI_X11_SCALE_FACTOR` set to 1, 1.25, 1.5, and 2. At each scale, every side of a titled tile must have an edge as many device pixels wide as GPUI's own 1 px border. A selected tile must have one ring as wide as GPUI's 2 px border on every side, and a selected shape a thin one around it. Selecting a tile must not move anything inside its ring. The arrow's own line, run from corner to corner, must end in a head. A five-point ink stroke must show its line at both ends and not along its bounds, and a one-point stroke must show a dot.

To replay the Needs you drawer instead, add `--drawer`. The replay checks the highlighted ask's options, recommendation, note placeholder, and context at 960×690 and at 560 px wide. It clicks context chips to check that one for a tile that is gone does nothing and one for a tile centers it. It also checks keyboard navigation, ignored modifier chords, and host cancellations while the drawer is open. The command fails if the viewer sends anything other than `events.subscribe` and `board.get`: browsing the drawer never writes. It uses software rendering and `EASL_CAPTURE_VIEWER_LIB_DIR` as described below.

Add `--switcher` to replay live board discovery and switching on a private `easld`, including camera restoration and a check that the viewer sends no writes. With beta shown, the filter `beta`, Ctrl+A, Ctrl+V of `alpha` while `xclip` is stopped, and Enter must leave the switcher open, its emptied filter listing every board, until the paste lands, then switch to alpha.

It also holds the board-list reply until after the clipboard supplies the filter. Enter must still open the matching board, with one `board.get`.

Add `--edit` to replay move, resize, undo, and redo against a private `easld`, over a Unix socket and the test SSH relay. It checks the preview before release, counts the writes, and reads the host's geometry after the edits. It also checks zero writes on click, Space-drag, and Escape, plus resize limits, held-key undo, and host conflicts, close, reopen, and disconnect.

Add `--notes` to replay typing in notes, labels and texts against a private `easld`, over a Unix socket and the test SSH relay. It checks each request and what the host holds after it: a new note and its text are one step to undo, and one left empty goes again; a click types where it lands; Esc and a click elsewhere save once, and an unchanged text writes nothing. It writes a note as an agent meanwhile and keeps either text. It closes and reopens the board, and stops the relay, while a note is typed, and nothing typed may be lost. A note longer than the 400 characters `easld` lists is read whole first. A key in a 900 KiB note must take less than 50 ms of the window thread. A `--reply` capture types in nothing and deletes nothing.

A third viewer, on a board of its own, edits a note in the middle of its text, then checks the clipboard in the note and in Find: Copy, Cut and Paste, a Cut that the clipboard refuses in each way it can, and text typed around a paste while `xclip` is stopped.

The X11 clipboard probes also check what the viewer answers other clients: the ownership timestamp, a refused read for a time past the server's, the `SAVE_TARGETS` marker, and `MULTIPLE` requests with one unsupported target and with 65 and 200 pairs, also while another client holds the X server past the 2 seconds that the viewer has to answer. A clipboard manager must keep a Cut's text once the viewer quits.

Add `--multiselect` to replay marquee selection, Shift-click, batch moves and deletes, and group and ungroup on a private `easld`. The replay captures selection rings and checks the exact writes and host snapshots through undo and redo. It also checks that a member moves only once when its group is selected and that a batch deletion leaves terminals in place until selected and deleted alone. A marquee drawn over members inside a group must select only those members. A marquee across the group's header, or around the whole group, must select the group. A note and a free arrow selected together must move together in the preview and in one `layout.translate` that carries both arrow ends, and undo and redo must restore each position.

Add `--draw-tools` to replay Rectangle, Ellipse, Text, Arrow, Move, and Select in a private Xvfb against a private `easld`. It captures neutral previews and selection rings, and checks exact host geometry, free and bound arrow ends, and undo and redo. It also checks that closing or switching boards cancels a gesture, disconnecting drops a new text draft, and a `--reply` capture refuses drawing. `r` still retries a lost link, and `a` still opens an answer in Needs you. The output includes screenshots and `receipt.json`.

Add `--connect` to check the zero-argument launcher, switch between two private hosts over SSH, and reopen a recent host after restarting. The proof checks that each relay is reaped, and also exercises automatic local connection, `--connect` with a ready socket, and `--no-recent`.

Add `--terminal` to test real terminal input, scrollback, resizing, and detach in private Xvfb. The proof starts its own `easld --own-terminals` and zmx directory. Pass `--zmx /absolute/path/to/zmx` if zmx 0.8.1 is not installed at `~/.local/bin/zmx`. Use an `easld` built from this checkout so the proof can make edits against a named board opening. The output includes screenshots and `receipt.json`.

Add `--find-inspect` to replay Find and the inspector on a private `easld`: jumps by keys and a held Enter that jumps once, a held `/`, `i`, and `b` that each open their dialog once and type nothing into it, and that act at their next press when let go while another window has the keyboard, also when that press waits in the viewer's queue right behind the keyboard's return, scrolling, Copy as `xclip` reads it, a host edit and a deletion under the sheet, an open ask that the host resizes to no width under the sheet, which must stay neutral, follow its new revision, and open again with `i`, a double click and `A` on an ask, the link ending under Find, and a board switch from the sheet. On the 600-object board of `--perf`, the window's thread must take at most 50 ms of CPU to open Find and for each key typed into it. An ask on a board of its own that the host cancels and then archives under the sheet must still show who asked it and copy its option and reason, and `A` must do nothing. A saved reply then checks what a tile cuts: the window's thread must take at most 25 ms of CPU to inspect a 21.8 MB note and to copy it, and `xclip` must read its first 4 MiB; a 247-character URL must copy whole; with a 6,480-character title, the text must scroll and a click on Copy must copy; a shape's text and an arrow's caption with indentation, a blank line, CRLF line ends, and a final line end must copy byte for byte, and so must a shape's text and an arrow's caption of nothing but spaces, CRLF line ends, a blank line, and a tab; a 32 KiB note under a 48-byte title must show its last line at 960 px wide, and at 360 px, where the title shows above the text, must not, so that the sheet shows at most 32 KiB in all, as the window narrows, widens, and narrows again; at 320 px wide, the caret after 46 `W`s typed into Find must show at the end of the field, and an `X` typed after them must show there too; a note in two groups must be found by each group's title and by both; an ask of 32 KiB, its question, recommended option and reason, must say that the sheet shows only the start, with the ask's state on its last line, at 960, 360, 505, and 506 px wide, and copy all of it; an ask whose option's reason is a 255,010-byte, 3,000-line log, an ask whose reason passes 4 MiB, a group of 3,000 members, and a 32 KiB note whose fenced code shows as 54,599 bytes of plain text must each open inside 25 ms of the window thread's CPU, say that the sheet shows only the start, and copy all of it, or the first 4 MiB cut on a character; and an ask whose asker's name is 256 KiB must open inside 25 ms too, with the start of the name on one line. A board of a group with 599 members and a 128 KiB title then checks that Find lists the members by the group's title, that the viewer's resident memory grows by at most 4 MiB as Find opens and takes the word, from the board as drawn once Home has taken the viewer's first key, which by itself grows lavapipe's memory by some 4.5 MiB, and that the window's thread takes at most 50 ms of CPU to open Find and for each key. Every dialog's panel must be neutral gray, and the viewer may send only `events.subscribe`, `board.list`, and `board.get`.

`--find-inspect` also lets keys go while the viewer's thread is stopped, so that they wait in its queue together, and they must come up all the same: `f` let go 40 ms before Ctrl, once Ctrl+F has opened Find, must type itself pressed again, so must `/` let go and pressed again 5 ms later, and a click after Space and then `x` let go must select rather than drag. The same holds when another window has had the keyboard and it comes back while the thread is stopped, right before those keys: `f`, `/`, and `b`, which must type itself into the switcher, and a click after Space let go 20 ms before `g`, or just before `x` or Ctrl. Ctrl let go while `f` repeats must type none of them into Find, and `x` held in Find must repeat. Keys held down while another window takes the keyboard and gives it back, live or while the thread is stopped, stay held: `/`, Ctrl+F, and `b` must open their dialog once and type nothing into it, and Enter must jump once and inspect nothing. So must `/` held while Shift goes down, and `/` held once Caps Lock, which the viewer started with as Escape, is mapped back with `setxkbmap` and tapped, or Shift and the Caps Lock key are tapped under `caps:escape_shifted_capslock`. Space held over a drag, behind `x` tapped, must pan the board, live or while the thread is stopped. A saved reply of five notes then checks that `go go` selects `2 mango go go` before `1 tango go`, above it, and that the window's thread takes at most 50 ms of CPU for each U+0301 typed into Find, with a title of `a` and 8,192 of them.

Each replay makes its scratch directory in `/tmp`, or in `--scratch-parent DIR`, an existing absolute directory. `DIR` may be at most 37 bytes long, so that the longest socket path under it fits a Unix socket's 107 bytes; a longer one fails at once and says so.

To replay answering instead, add `--answer`. A private `easld` serves a board of seven asks, first through a forwarder in front of its socket that records every request and can hold back or drop the host's events or the connection, then through the `--ssh` link below. The replay checks that:

1. Moving, selecting, `A`, picking and Esc send nothing: the viewer has sent only `events.subscribe` and `board.get` until the first confirmed answer.
2. A click on an option, `A` with Up and `2`, and typing a note each pick, and Answer or Enter sends exactly one `object.update` with the expected `id`, `rev` and `props`, even when Answer is clicked twice or Enter pressed twice at once. The request carries the `board` the viewer follows and the `opening` that `easld` reports for it, and no `caller` or `step`.
3. The private `easld` records each answer as the user's (`answer.by`, `answer.at`), and the drawer loses the ask. A note typed with every shortcut letter, a Control chord, the Super key and Shift+Enter in it reaches the host whole and the viewer stays open.
4. An option and a note go together. An ask that the host cancelled, and one that it edited, while the viewer was kept from the host's events, are refused with the host's `invalid_params` and `conflict`, and the host's questions do not change. Each refusal reads the board again with no event to prompt it: the cancelled ask leaves the drawer, and the edited one asks for review.
5. Enter on the edited ask only keeps the answer for its new revision. After the connection ends, Enter sends nothing and says so, `r` reconnects, and the answer is still there, waiting for review of the board as the new connection reads it: Enter keeps it, and the next Enter sends it with the new revision.
6. Through `--ssh`, the same answers travel over the one relay that follows the board, which is killed and reaped before its viewer exits.
7. Then thirty-three cases, each with a private `easld` and viewer of its own. Use `--answer-case NAME` to run only that case; repeat the flag to run several:
   - `cancel`: while a note types, the host cancels its ask. What is typed next, with `q`, `h` and Enter in it, reaches neither the draft that takes the row nor a shortcut, and nor do Tab, `a` and Enter after it. Esc, then `A`, sends that draft as it was.
   - `dismiss`: a double click on Dismiss, 170 ms apart, takes back the highlighted ask alone. The ask that takes its place, with its own Dismiss under the pointer, stays open.
   - `footer`: with the drawer open, a double click on the footer's `Needs you`, 170 ms apart, closes the drawer, and it stays closed. A single press there then opens it again.
   - `review`: the host rewords a question after its answer was started. The drawer shows the amber notice, the first Enter sends nothing, and the second sends the answer with the new revision.
   - `held`: as in `review`, but Return is held down for 850 ms, past X11's delay before it repeats. That only keeps the answer, and the next Return sends it.
   - `held_find_paste`: Return chooses a Find result once a delayed paste lands. Holding Return past that point must not activate the drawer's highlighted ask.
   - `crlf_paste`: an answer note contains `a\rX\nb`. Replace `X` with a delayed paste of `Y`, then type `!`. The answer must contain `a\rY!\nb`.
   - `double`: as in `review`, but Keep answer is double-clicked. That only keeps the answer, and the next Return sends it.
   - `double_scrolled`: as in `double`, in a 960 × 500 window, with the drawer scrolled to the end of the last ask and the double click 5 px below the middle of Keep answer, 170 ms apart. Neither button moves when the notice goes, and the next Return sends the answer.
   - `leave`: a note waits behind a held `board.get` on its way. Esc leaves it, Esc closes the drawer, and Ctrl+Q exits within 50 ms.
   - `queued`: an answer waits behind a held `board.get` when the connection ends. It says it was not sent. Once `r` reconnects, it waits for review, Return keeps it, and the next Return sends it.
   - `closed`: an answer waits behind a held `board.get` while the host closes the board. The panel lists the ask no longer, and no `object.update` reaches the wire once the read comes. Once the board reopens, it waits for review, Return keeps it, and the next Return sends it.
   - `closed_six`: six answers wait behind a held `board.get` while the host closes the board. All six say within 300 ms that they were not sent, while the read is still held, and none is written once it comes.
   - `reopened`: an answer waits behind a held `board.get` while the host closes the board, restores another question with the same ID and revision, and opens it again, all on the same connection. Once the read comes, no `object.update` reaches the wire, and the drawer asks for review.
   - `reopened_sent`: the host records an answer while the snapshot after it is held, then closes the board and opens it restored, on the same connection. The ask is open, the drawer says so, and once Return keeps the answer, it goes again.
   - `reopened_draft`: a note is typed for an ask, and the host closes the board, restores another question with the same ID and revision, and opens it again, on the same connection. The drawer asks for review, the first Return sends nothing, and the second answers the question as it is now.
   - `reopened_race`: with everything the host says to the viewer held back, in order, the host closes the board and opens it again with another question at the same ID and revision, and Return sends the answer composed before. `easld` refuses it with `conflict` for its opening, and the reopened question stays open. Once the host's lines go on, the drawer asks for review, Return keeps the answer, and the next Return sends it with the new opening.
   - `other_board`: `easld` opens a second board, whose ID sorts first, with a reworded copy of the first ask at the same revision. The answer to the first ask goes to the board the viewer follows and leaves the copy open, and a bare-ID `object.update` of that ask is refused with `invalid_params`.
   - `conflict`: with the host's events withheld, a conflict is followed by a `board.get`, and the answer waits for review.
   - `restored`: the host records an answer while the snapshot after it is held, then dies and returns with the board as it was. After `r`, the ask is open, the drawer says so, and once Return keeps the answer, it goes again.
   - `paste`: `xclip`, which this case needs, owns the clipboard. A paste lands in the note. Then, with `xclip` stopped, Esc after Ctrl+V shows within 1 s, and nothing that `xclip` hands over once it resumes lands. Sixteen Ctrl+V at once against a stopped `xclip` add one thread and one file descriptor, the viewer's CPU time and scheduling slices while they wait and once they give up stay within a few of what it took idle before them, and `q` after another Ctrl+V exits within 50 ms.
   - `abandoned_paste`: with `xclip` stopped, Ctrl+V and then Esc leave a note, which ends the read for it and its thread. In another ask's note, once a second `xclip` owns the clipboard, Ctrl+V lands that text within 800 ms, and once the first `xclip` resumes, the answer is still the second's text.
   - `order`: with `xclip` stopped, `A`, two Ctrl+V and `B` are typed, and Return sends nothing. Once `xclip` resumes, Return answers `A[P][P]B`.
   - `leading_edge`: with `xclip` stopped, `Team` is typed, `am` selected, then Ctrl+V, Left and `!`, and Return sends nothing. Once `xclip` resumes, Return answers `Te!X`.
   - `cut_waits`: `keep!` is typed and `!` cut while the read back that would confirm the write cannot set up its connection. Tab and Return send nothing. Once the read back gives up at its 2 seconds, `!` is back, and Return answers `keep!`.
   - `abandoned_answered`: with `xclip` stopped, `B` is typed, then Ctrl+V at its start, `B` copied, and Ctrl+V at the start again, which reads what was copied at once and lands at once. Tab before `xclip` resumes: the first paste never lands, and Return answers `BB`, never with `xclip`'s text.
   - `long_paste`: a 128 KiB paste is answered whole. With another in the drawer, Esc, Esc and Ctrl+Q exit within 50 ms.
   - `huge_paste`: `xclip` owns 40 MiB of `a`. In a note that says `kept`, Ctrl+V four times: each paste is refused in at most 25 ms of the window thread's CPU time, and the drawer says so in red. Enter puts `kept` on the wire within 50 ms, in at most 25 ms of that thread.
   - `huge_paste_offline`: as in `huge_paste`, once the connection has ended. Each paste and Enter take at most 25 ms of the window thread's CPU time, and Enter says that nothing was sent.
   - `blank_line_paste`: `xclip` owns a line break and then 1 MiB, whose first line, all that the read of a paste so long keeps of its start, is empty. In a note that says `kept`, Ctrl+V must say in red that the paste is too long, and Enter must answer `kept`.
   - `too_large`: an `object.update` sent straight to `easld` answers a question with 40 MiB of note, and is refused with `too_large`. The board is as it was, the viewer stays connected and reads it again after an edit, and a short note then answers the question.
   - `note`: a click on the note of an ask without options, and of one with them, types into it, and the note alone answers.
   - `digits`: with two options, `3`, `4` and `9` neither pick nor change the board's zoom.

To prove the `--ssh` link instead, add `--ssh`. Like `--drawer`, it uses software rendering and `EASL_CAPTURE_VIEWER_LIB_DIR`. A private `easld` serves the synthetic board on a socket under a private home, and a fake `ssh` comes first on the viewer's `PATH`. The fake `ssh` fails unless the viewer passes exactly the arguments above. It has `/bin/sh`, with `HOME` set to that private home, split the remote command as `sshd` would. It then relays stdin and stdout to the socket the command names, as `nc -U` does, but keeps the socket open once its stdin ends, so that only the viewer can end it. Each fake `ssh` records any earlier relay that still has a process, even an unreaped one. The journey checks these steps:

1. The viewer refuses `--ssh -oProxyCommand=false`, `--ssh ssh:deckbox`, `--ssh urn:example:host`, and `--ssh mailto:fixture@example.test` with exit status 2, without opening a window or starting `ssh`.
2. The board opens live over the relay, and a host edit reaches the viewer.
3. When the relay is killed, the board stays visible, the footer turns stale, and the viewer reaps the relay. The viewer's error names the relay's signal.
4. Pressing `r` starts one new relay, which loads the host's latest revision. Ctrl+Q then closes the viewer, which exits only once that relay is killed and reaped.
5. A `--host-socket` with a space and a quote, `~/easl state/it's.sock`, reaches the same host.
6. A board the host does not have shows as unavailable while its link stays up. Pressing `r` three times at once starts exactly one new relay, which finds the board unavailable again.
7. No relay starts while an earlier one still has a process, no relay outlives its viewer, and each relay carries only `events.subscribe` and `board.get` for its board.

The default replay, `--drawer`, `--ssh`, `--answer`, and `--edit` write `receipt.json` with `ok` false before they start the private display, then replace the whole file with the result when they end. The private Xvfb listens only on an abstract socket in the command's network namespace. It creates nothing in `/tmp`, and its socket goes away when Xvfb exits, even if it is killed. In its mount namespace, the command covers `/tmp/.X11-unix` with an empty, read-only file system, so that once Xvfb exits, its clients cannot reach an X11 socket on the host there either. The rest of `/tmp` is the host's. Without `/tmp/.X11-unix`, there is nothing to cover, and a host display could create it during the run, so the command fails before it starts anything. On SIGINT, SIGTERM, or SIGHUP, every mode stops the Xvfb, `easld`, viewers, and socket relay thread it started, then removes its scratch directory in `/tmp`. If a signal skips that removal, the command removes the directory again as it exits. A signal that arrives while the command makes or removes that directory, starts or stops a process or the thread that relays the viewer's socket, or writes a file takes effect once that step is done. A signal that arrives while Xvfb starts takes effect once Xvfb reports its display. If Xvfb does not report it within 8 s, the command fails with that timeout instead of the signal. A process still running 4 s after SIGTERM gets SIGKILL. The default replay, `--drawer`, `--ssh`, and `--perf` record the signal as the failure, with `ok` false. If the command is already failing with an error when the signal arrives, that error stays the failure. Every mode prints `PASS` before it writes its passing `receipt.json` or `manifest.json`, and fails instead if the print fails or a signal interrupts it. A signal that arrives once the command starts writing a passing result is ignored, so a passing receipt or manifest always comes with exit status 0. SIGKILL cannot be caught: it leaves those processes running, the scratch directory in place, and the receipt or manifest as it last was. To clean up after SIGKILL, run the command in a container or service manager unit that you can stop as a whole, then remove any `/tmp/easl-viewer-proof-*` directory it left.

### Capture screens for comparison

Use the same Linux dependencies and Python 3.11 or newer. Pass an explicit locked release build for each viewer you want to compare. Use the same `easld` build and a new output directory for each run:

```sh
python3 tests/prove_x11.py --capture-set \
  --viewer /absolute/path/to/easl-desktop \
  --easld /absolute/path/to/easld \
  --out /absolute/path/to/new-capture-set
```

If the viewer needs a shared library outside the system search path, set `EASL_CAPTURE_VIEWER_LIB_DIR` to the absolute directory that contains it. The command sets the loader path for the viewer only. Pass the viewer binary itself, not a launcher script, so the manifest hashes the executable under test.

The command captures the 960×690 viewer window in authenticated Xvfb at 96 DPI, with software rendering. It saves these PNGs in order:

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

1. `open`: Launch a fresh viewer, which opens at the first tile of the board. Each run launches five times and keeps its last viewer.
2. `pan-fit`: Press Home, then pan with 20 Space-drags at the fitted zoom, which shows every tile. Each run pans five laps of 20 drags.
3. `zoom-25`, `zoom-50`, `zoom-100`: Press `2`, `3`, or `4`, then pan five laps of 20 drags at that zoom. Below 35% each tile is a picture.
4. `presets`: Press Home, `2`, `3`, and `4` in turn, five times over. Each run makes five laps of these 20 zoom changes.

Each launch, key, and drag waits for a capture at the expected camera position. The check skips the Prompt dock and drawing toolbar. The tile interiors must be painted, and the areas outside the tiles and arrow routes must be clear except for the dot grid. The check samples each tile's body and header colors and checks for ink on visible arrow routes. A camera 2 px or 2% off fails the check, as does a frame that only changes the footer. The three runs take turns at each launch and lap. An earlier, uncounted run fills the private shader cache.

`manifest.json` records each launch, zoom key, and lap. For each run, it also records:

- CPU time per phase: user plus system time of all viewer threads, from `/proc/<pid>/stat` in 10 ms ticks. Each launch, key, or lap counts from just before its first input until the viewer goes idle. `open` is the mean of the run's five launches. Every other phase is the CPU time of the key that starts it, if any, plus that of its five laps, divided by five. For example, `zoom-50` = (`3` + lap 1 + … + lap 5) ÷ 5. So a slow zoom key shows in its zoom phase and, 15 times a lap, in `presets`.
- Peak RSS: `VmHWM` from `/proc/<pid>/status`, after the last phase.
- First frame: The median of the run's launches, from launch until a capture shows the board. It includes capture overhead.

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
