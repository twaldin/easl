# Changelog

Each version's section is its GitHub release's notes.

## desktop-v0.3.34

**Fixed**
- Returning to a live HTML or video tile after leaving it on macOS restores its emulated viewport size before resuming frames or capturing its still, preventing the tile body from shrinking into a letterboxed band below the title bar.

## desktop-v0.3.33

**Fixed**
- Jumping to a tall tile via Find (`/`) or Go to now frames its title bar and top links clear of the floating drawing toolbar, narrow callout pill row, and top Prompt bar, keeping the tile at readable interactive zoom on short windows.

## desktop-v0.3.32

**Added**
- HTML and video tiles run live on Windows.
- Open closed boards from the picker over SSH and relays, and keep serving local boards after quitting Desktop.

**Fixed**
- Clicking non-input content inside an HTML tile keeps board shortcuts (`/`, `Ctrl+F`, `Ctrl+9`) working immediately without pressing Escape first; clicking an editable field or opening a modal dialog still gives the tile keyboard typing.
- Tile-bar gestures stay on their starting control, and clicks or typing wait for a browser page that is still loading.

## desktop-v0.3.31

**Fixed**
- Fitted boards stop repeatedly redrawing previews of the same HTML tiles.
- Status bubbles and pills stay clear of the tools and Prompt on narrow and read-only boards. A lone pill keeps as much of its tile name as fits.
- An empty, narrow Prompt shows the beginning of its hint instead of the last wrapped word.

## desktop-v0.3.30

**Fixed**
- Crowded status bubbles turn into pills rather than covering the drawing tools or the pills already there.

## desktop-v0.3.29

**Fixed**
- Top status and ask pills move cleanly below the drawing toolbar (and its styles bar) when the canvas is too narrow for them beside it, and keep clear spacing from the toolbar and each other at every window width.

## desktop-v0.3.28

**Added**
- Use Hyper+Left or Right to move through tiles and Hyper+Up or Down to step through zoom presets. These commands also work with the tile bar hidden. Hold an arrow to repeat; Back returns to where that run began.
- Native mod panels can show live agent names and states from the open board, with an optional name filter. The panel updates without reloading the mod or giving it access to board data.

## desktop-v0.3.27

**Added**
- Set `promptAppearance.edge` to `top` to move the Prompt and its native mod controls below the drawing toolbar. The tile bar stays at the bottom, and the Prompt moves back there if the window is too short.

**Fixed**
- In small windows, scroll through the `@` matches with a wheel or the arrow keys. A refused send shows why and keeps the draft.

## desktop-v0.3.26

**Added**
- Save settings, themes, or mods and see the change without reopening Easl. The Prompt can use its own width and corners.
- Reset desktop configuration from Theme or Mods. One button restores appearance and shortcuts and turns off mods without deleting drafts.

**Fixed**
- An incomplete editor save no longer removes the last working settings. Edits to linked theme and settings files are picked up too.
- Recipients scroll inside a narrow Prompt, leaving **+ Add** in reach.

## desktop-v0.3.25

**Added**
- Add native panels from JavaScript files in `mods/`. Float them over the board, dock them to an edge, or put them above Prompt. Approve what a panel can do in **Settings → Mods**. The installed `mods/AGENTS.md` includes an example.

**Fixed**
- A broken settings, theme, shortcuts, or mod edit keeps the last accepted version. Settings can restore appearance and shortcut defaults or turn off mods without discarding your drafts.

## desktop-v0.3.24

**Fixed**
- Find ranks exact tile titles above longer titles, so Enter jumps to `Home` instead of `Home Wi-Fi`.

## desktop-v0.3.23

**Fixed**
- Board-local Markdown images display inside native notes on local and SSH boards, including after a chart file is replaced.

## desktop-v0.3.22

**Fixed**
- The machine menu shows folder paths beside boards with the same name, so you can tell them apart before switching.

## desktop-v0.3.21

**Fixed**
- A question's tile and its card in the Work panel name who asks, without the model that agent runs on.

## desktop-v0.3.20

**Fixed**
- Links you click in HTML tiles open on boards connected over SSH. Links to board objects jump to the object instead of stalling the page.
- On Linux, hold Hyper (Ctrl+Alt+Super), with or without Shift, to point at and mention board content. Use Ctrl+Alt-click if your window manager reserves Super-click.

## desktop-v0.3.19

**Fixed**
- After answering the last open question in the Work panel, the panel now scrolls directly to the **To look at** section and its selected result even across unmeasured rows below the viewport, so finished work is immediately visible and ready to open without manual scrolling.

## desktop-v0.3.18

**Fixed**
- On Linux, changing the theme or fonts in `settings.json` now updates already-open HTML tiles immediately without a restart or losing page state.

## desktop-v0.3.17

**Better**
- Failed rows with explanations in the Work panel (such as "We told you, and it is not so") now wrap their title and detail at the default width so both can be read without opening the row.
- Expanded Work panel rows keep their full title unwrapped even when focus moves to another row.

## desktop-v0.3.16

**New**
- Windows can host boards through **This Computer** and run local terminal tiles. To open or edit those boards from another machine, connect with **SSH Subsystem**. That connection supports boards, not live terminals.

**Better**
- After you answer in the Work panel, the next open question is selected. After the last answer, the panel selects the first result ready to review.

## desktop-v0.3.15

**Fixed**
- On a Mac, the page in a browser tile no longer flashes at twice its size, or half of it, a moment after you zoom in from the overview.

## desktop-v0.3.14

**Fixed**
- After you zoom in from the overview, every HTML tile in view takes your first click at once, not only the one you pointed at. The pages with something to click start while you look at the overview, those nearest to where you would zoom first.
- A browser tile stays sharp through the first zoom. It could be blurred for a moment after a while in the overview.

## desktop-v0.3.13

Tiles are easier to tell apart, and what you can do with them shows without hunting for it.

**Better**
- Title bars stand out from their tiles, and tiles from the board, in every theme.
- The × of a tile is always in its title bar, not only while the pointer is there.
- The head of a table in a note has a band of its own.
- Settings shows a scrollbar where there is more to see, and every shortcut has its **Record** button in view.

## desktop-v0.3.12

**Fixed**
- On reopened boards, drawing old HTML previews no longer takes priority over the page you're about to use.

## desktop-v0.3.11

**Fixed**
- Zooming into an HTML tile away from the middle prepares that page for the first click. Nearby HTML tiles keep clear previews as the board zooms in.

## desktop-v0.3.10

**Fixed**
- An HTML tile that shows a saved picture in the overview prepares its live page too, so the first click after zooming in doesn't wait for the page to open.

## desktop-v0.3.9

**Fixed**
- Browser and HTML tiles start preparing in the overview, so their pages are ready sooner when you zoom in.

## desktop-v0.3.8

The prompt bar is the one of the Mac app now.

**New**
- **The bar names each terminal that gets the prompt,** with the color of its agent's state. Click a name to send to another terminal in its place, **+ Add** for one more, and × to drop one. Point at a name to see its screen.
- **The list of terminals shows their screens.** It has every terminal on the board, and the screen, folder and state of the highlighted one. Up, Down, Return and Escape work in it.
- **Mentions are in the text,** each with its number and name. Click one to see its tile. You stay in the prompt.
- A **Send** button. The closed bar shows the last line of a draft.

**Fixed**
- `easl agent.read --block last` right after an agent made a terminal and ran a command there could say that no command had finished.

## desktop-v0.3.7

Fixes for macOS.

**Fixed**
- **Text from dictation and text expanders arrives as it is.** An app that sends its text as keystrokes, instead of pasting it, got a row of the letter "a" into terminals.
- **Caps Lock** gives capital letters in a terminal.
- With no board open, the menu for opening one is in the middle of the free space, not half behind the work panel. This was so on every system.

## desktop-v0.3.6

Agents that run outside a terminal tile can now show in the work panel what they are doing, not only that they run.

**New**
- **A row from your own command in `work.json` can open.** For an agent it says what it is on, how far it is, and how many subagents it has. Click it to see what it last said, its tasks, each subagent with what it does, and its commits, or whatever lists your command prints. Click a subagent to see what it was asked to do. Rows stay open until you close them, so you can watch several agents at once. [Add your own work](https://github.com/twaldin/easl/blob/main/clients/desktop/README.md#add-your-own-work) has the new fields: `since`, `facts`, `said`, `task` and `sections`.
- The **Agents** title says how many are working.

**Better**
- ← on a row inside an open one closes that one, not the whole section.

## desktop-v0.3.5

The board answers your hand, whatever the host and the agents on it are doing.

**Fixed**
- **A drag always takes the tile.** While an agent worked in a terminal or wrote to a note, dragging that tile did nothing, and with the Move tool a second quick drag could pan the whole board instead. A tile now follows the pointer and stays where you let go, also when agents write to it, the host is slow or the connection drops for a moment.
- **A click no longer gets lost while the host is busy.** Closing a tile, new terminals, browsers and notes, zoom, colors, stacking, grouping, pasting and opened files wait their turn. They used to do nothing, or say that another edit was still being saved.
- **A host that stands still for a while no longer ends the connection.** The footer says "Waiting for the host…", you keep your tools and terminals, and everything goes on when it answers. Meanwhile you can switch to a tab of another machine.
- **A page that an agent opens is drawn on the machine where you used the board last**, not on the one that connected first.
- **Menus that open under the pointer work in web pages on Linux.** Pages were told that there is no mouse. They also see a screen and a window that fit them now, and pages that you draw on feel the mouse button.
- **The buttons in a title bar act when you let go.** Press one and drag, and the tile moves. Before, a drag that began on × closed the tile.
- Zoomed out until a note is too small to read, you move it by its text too, like every other tile.
- A quick click on the × of the open board's tab closes it.

**New**
- **Draws On** in a browser tile's menu moves its page to another machine, at the address where it is. Easl asks first if a filled-in form or a sign-in would be lost, and Undo moves it back. The title bar names the machine if it is another one.
- A browser tile says when the other machine does not answer, and **Draw Here** moves the page to this one.
- **Maps, 3D and other WebGL pages work in browser and HTML tiles on Linux.**

**Better**
- **A terminal you come back to is there at once**: about 0.05 s instead of 1 on a healthy host, and instead of 5 on one that stands still for moments. It stays attached for five minutes out of view, and after that shows its last screen while it attaches again. So do the terminals of a board tab you return to.
- Web pages in tiles on Linux take about a third less processor time while a heavy one scrolls.
- What you type in a terminal shows about 10 ms sooner.

## desktop-v0.3.4

Browser tiles answer at once, and never sit there looking frozen.

**Fixed**
- **A page that does not load says so**, on every machine that shows it: "Can't reach localhost:3000 on studio", the reason, and **Retry**. Before, only the machine that draws the page knew, and yours went on showing the page before. A sign-in whose last step went to a server that was gone looked frozen for good.
- **A tile no longer dies or stays blank as it opens.** On a busy machine that happened to one start in ten.
- **Every browser tile in view takes clicks.** With more than four in view, the others showed an old picture and took none.
- **A half-filled form is still there when you come back.** A page you typed in, or a sign-in with its window, is kept for 30 minutes, the last eight of them. Before, it loaded again from the start after about three.
- **A sign-in window comes to you.** When your click in a streamed page opens a window outside what you see, the board moves just enough to show it, and goes back when it closes. Other viewers stay where they are.
- What you type while a message covers the page does not reach the page under it, and an address with a sign-in code never lands on the board.

**Better**
- **A click shows as fast as the connection allows.** It no longer waits behind the moves of the pointer: 279 ms instead of 430 over a connection with a 100 ms round trip, and 12 instead of 373 on one without delay.
- **A tile you come back to goes on where it was.** Its connection stays open for a minute after it leaves the view, also in another tab, so the first click works after 0.4 s instead of 1.5.

Update every machine of a board: the one with `easld`, the one that draws the page and the one you look at each have a part in this. Older ones still work together with new ones.

## desktop-v0.3.3

Easl Desktop is now the main easl app. You download it once, and it keeps itself up to date.

**New**
- **Point at what you mean.** Hold Ctrl+Alt (Ctrl+Option+Cmd on macOS) and click a line of code, a paragraph, an element of a page, a command, a hunk or a drawing. It becomes part of your next prompt. Click it again to take it back. **Mention** in right-click menus and Ctrl+Shift+M (Cmd+Shift+M) do the same for what you are on, and several selected tiles make one mention.
- **Updates by themselves**, on Linux, macOS and Windows: a new version is downloaded, checked and put in place while you work. It starts with the next launch, or at once with **Restart** in the footer. **Update automatically** in the settings turns it off.
- **Undo what agents did.** Ctrl+Z takes back the last change to the board, also one that an agent or another window made, and the footer says whose it was. What agents write on pages of their own does not count.
- **Worktrees on one board.** Agents that work in different worktrees of a repository share a board, and each terminal's files, changes and new terminals belong to its own worktree.
- **Call graphs**, on every system and over SSH, from the language server on the board's machine. Double-click a function to open it, and click `+` for one level more.
- **Code in notes stays true.** A note shows lines of a file as they are now, says when they have moved or are gone, and shows a proposed change as a diff.
- **Links open on the board.** A web link opens in a browser tile beside it. With Alt it opens in your own browser (in terminals and code, with Ctrl+Shift). In a terminal, `open`, `xdg-open` and `easl open` show pages, PDFs, images and videos on the board.
- **The host's web servers.** On a board opened over SSH, a browser tile at `http://localhost:3000` shows the server on the board's machine.
- **Pages talk to agents.** Submit in a page that an agent made wakes that agent, and `canvasKit.send` reaches its inbox.
- **Find in browser tiles** with Ctrl+F.
- **Notifications of any program.** A terminal notification or a bell marks its terminal and shows in **Work**, also for agents without easl's hooks.
- **Browser tiles do what a browser does.** Copy buttons, text, HTML and pictures share your clipboard. Dropdowns open at their field, and a page takes files that you drag onto it. Camera, microphone and location ask once per site. The menu has **Profile**, **Reload When Files Change**, **Save Page as PDF** and **Clear Browsing Data**.
- **The Mac app is whole.** It brings `easld`, zmx and the `easl` command. It opens the boards of `easl.app` with their running terminals, tabs and machines, and you can go back. It needs macOS 14 or later on Apple silicon.

What agents, pages, notes, worktrees and `open` do needs this version of `easld` on the board's machine.

**Better**
- One click types in a note. Double-click is no longer needed.
- **Find** looks like **Go to**: one line for each tile, with the line that was found, over a board that stays bright.
- Unsent prompts and the history of sent ones survive quitting.
- Ctrl+Shift+P, Ctrl+Shift+I and Ctrl+Shift+J mean the same on the board as in a terminal.
- Ctrl+Shift+click opens a definition in a new tile.
- A Code tile's title is its path in the board's folder.
- A copy lands in the next free place, not on its original.
- The text of a question's tile can be selected and copied.
- Dropped web pages and PDFs show as pages.
- A page that changes by itself is drawn again now and then while it does not run.
- Tiles that show files follow them also while you work in another window.
- An HTML tile is sharp past 100% zoom.
- A terminal with a command starts without waiting for your shell's startup files each time.
- On macOS the title bar follows the theme, and Cmd+Q quits from a terminal too.
- The notice of a download opens its folder.
- A host without open boards offers New Board, Open Board Folder and Open Remote.
- Linux keeps an old version for as long as it runs. On macOS, an app opened from Downloads updates the one in Applications.

**Fixed**
- A terminal that starts on a very busy machine shows what it printed first, and no longer says that it belongs to another board.
- One tile with a value of the wrong kind no longer keeps its board from opening.
- A browser tile shows its page also on a board that is zoomed out from the start.
- A page in which a button opens a window no longer goes dim, with "Debugger paused in another tab".
- A light page no longer has a bright line at its bottom while its tile says what went wrong.
- Ctrl+Q closes the app also over an open dialog.
- Ctrl+1–9 during a switch between boards opens the board you asked for last.
- The board opens where you left it also when the window changes its size at that moment, and is never too small or off center.
- What you type into a page never reaches the board as shortcuts when the page changes under you.
- The first key in a terminal that another window sized reaches the program alone, where the host has Perl. `less` rang and `vi` took a quote mark before it.
- **Commit or Ref…** in a Changes tile asks for the ref at once, also while the board still saves.
- Type right after Ctrl+G to name the group. A note or a title shows only what you type.
- The color bar shows the color and the fill of the drawing that is selected.
- A formula shows its subscripts whole.
- What lights up under the pointer goes dark once the pointer leaves.

## desktop-v0.3.2

Everything up to this version.

- Easl Desktop labels tiles that are missing content and images it cannot read, instead of leaving them blank.
- Easl Desktop draws HTML and video tiles as soon as a board opens. On a board without image or code tiles they stayed blank until something else changed in the window.
- Easl Desktop shows the last picture of each page, video and browser tile at once when a board opens, in place of empty tiles until Chrome has drawn them all. The pictures stay on your machine, readable by you alone; `noPictures` in `settings.json` names the folders of boards that keep none.
- An HTML tile in Easl Desktop is drawn once its fonts and images are there. On a busy machine text could be missing for good. A page that takes too long is tried again a few times before its tile says so.
- Easl Desktop comes to rest with a browser tile zoomed out whose site cannot be reached. Its page started over and over there, and kept Chrome busy.
- An HTML tile in Easl Desktop that waits for something that never comes no longer keeps Chrome busy. It runs once you click it.
- Easl Desktop no longer quits when a tile that needs you goes out of view at the top of the board.
- A page in Easl Desktop on X11 hears at once that you let go of a key. On a busy machine it could take the last one for held until you pressed another.
- A video tile in Easl Desktop always shows its picture. On a busy machine it could stay black.
- The wheel in Easl Desktop scrolls what is under the pointer from its first turn, also in a page that you never clicked, and the board only moves once you turn it again at the end. Up to eight pages in view run at once, so that they scroll and take a click without a wait.
- The scroll bars of notes, questions, and reviews in Easl Desktop can be dragged, also in a tile that is not selected, and a drag over a note's text selects it instead of moving the note.
- Easl Desktop on Linux needs no Mac beside it. Browser tiles run in a local Chrome or Chromium with a profile that lasts, `easl browser` works on them, and agents can prompt, read and measure through the app.
- Easl Desktop has a Work panel (H) with your asks, agents, pull requests, and any list that the commands in `~/.config/easl/work.json` on the board's host print.
- Easl Desktop has new menus. The button at the left end of the footer opens one short menu, with the rest a step away. Right-click menus have icons and submenus. The machine's name at the right end lists the boards that are open there and your other machines. Use the arrows, the start of a name, Enter and Esc in all of them; F10 opens the app's menu.
- Easl Desktop puts a ring and a bubble with the question on a terminal whose agent waits for you, at every zoom, and a pill at the edge of the board when it is out of view. Click either one to go there and answer. The Prompt shows the question too, and can answer it.
- Easl Desktop has themes, accents, fonts, text sizes and terminal colors in **Settings…** and in `settings.json`, and terminals start with the look of your Ghostty config.
- Easl Desktop has right-click menus, Edit Here, content zoom, and pictures of tiles. You can answer a question on its tile. A tile looks like itself at every zoom, text included, only smaller.
- A typing terminal in Easl Desktop on Linux and Windows gets every Ctrl+letter. Press Shift with it for the board's shortcut, such as Ctrl+Shift+P for Go to.
- Easl Desktop zooms what one tile holds with Ctrl+Alt+wheel over it (Cmd+Option on macOS), with `− 100% +` in its title bar, and with Ctrl+Alt+= and Ctrl+Alt+−, also while you type in it. On Linux and Windows, Chrome Text Size has no keys of its own any more.
- Text in an Easl Desktop terminal wraps anew when its tile or its zoom changes. The end of a line was cut off before, and stayed lost.
- A terminal that you also use in another app or window shows its whole screen in Easl Desktop, scaled to fill the tile. Before, old lines stayed in the middle of an agent's text. It takes the tile's own size once you type in it.
- The first key you press in such a terminal always reaches its program. Esc, Ctrl+C, a plain arrow or a letter like é was lost before.
- **Go to** (Ctrl+P or Cmd+P) in Easl Desktop finds everything in one field: what needs you, tiles, headings of notes, open boards, commands, symbols, and the files in the board's folder, also over SSH. `path:line` opens a file at that line, Ctrl+Enter (Cmd+Enter) opens it in a new tile, and the arrows show each tile before you go there. **Open File** is the same field for files, and lists a folder while you type its path.
- The history of a terminal in Easl Desktop is whole. A screenful of it was missing each time the app showed a terminal that had run before, and all of it once a program like vim ended that had been open by then.
- The keys of tiles in Easl Desktop are now those of the Mac app: Ctrl+W (Cmd+W) closes the selected tiles, Ctrl+N writes a note, and Ctrl+O opens a file. On Linux and Windows, add Shift for the first two from a terminal. New Board is Ctrl+Alt+N there and Ctrl+Option+Cmd+T on macOS. Close Board has no keys any more and asks first. Shortcuts that you changed stay.
- Closing a terminal in Easl Desktop asks first, and on Linux names the programs that end with it. A title bar has a cross to close its tile.
- A new terminal, note, page or file in Easl Desktop goes into the free space beside the selected tile, never on top of another one. A new terminal has the keys at once.
- Find in a Code tile in Easl Desktop (Ctrl+F, Cmd+F on macOS) marks every match, says which one you are at and how many there are, and starts with the text that you have selected.
- Double-click a title bar in Easl Desktop to see the tile at 100%, and again to go back. The middle button drags the board from anywhere.
- In Easl Desktop you type in a note right on its tile: click its text, or press Enter. It is saved when you leave it, lists go on with Enter, and a click ticks a task box. If an agent changes the note meanwhile, both texts stay and you pick one.
- Undo in Easl Desktop also takes back an answer to a question.
- Easl Desktop keeps every key that you type while a terminal attaches again or a long note is still read, and types them there once it is ready. A long text that a tool types into a busy window arrives whole.
- A Changes tile in Easl Desktop is now a review: a list of the files, line numbers, code colors, the words that changed in a line, files that fold, **Viewed** marks that the Mac app shares, and a filter. It follows the files as they change. Click a line's number to open the code there, select lines to stage or discard only those, and click the first line to compare with another branch or commit.
- A click below the last line of a short review in Easl Desktop no longer ends the app.
- The letter Q alone no longer closes Easl Desktop. Ctrl+Q does (Cmd+Q on macOS).
- `easl render`, `easl view.snapshot` and `easl agent.read --block` work with only Easl Desktop open. A render draws every tile but call graphs as the app does, also on a background tab. Pictures are made on Linux only, and `view.snapshot` needs this version of `easld` on the board's machine too.
- **Copy as Image** and **Save as PNG** in Easl Desktop draw the selection at twice its size, whatever the board's zoom, and no longer flash the window or ask the desktop for a screenshot.
- Easl Desktop installs on Linux without root, updates itself after it checks the checksum, opens one window per desktop, and starts with your last boards.
- Easl Desktop's Linux archive brings what boards on your machine need: `easld`, zmx, and the `easl` command. An `easld` or zmx of your own stays as it is.
- Easl Desktop steps to the next tile with Ctrl+Alt+H, J, K and L as with the arrows (Cmd+Option on macOS), also from inside a terminal, a page or a note, and slides there.
- In Easl Desktop, click an arrow to select it, drag its ends to aim it anew, and double-click it to write its label. Type right after you draw a shape or an arrow to write in it. Arrows and group frames follow a tile while you drag it, and lines are as thick as in the Mac app.
- Tab in Easl Desktop goes through the tiles of the board in reading order, and gives a terminal or a page the keys. The zoom keys keep the selected tile in view, and a click on the percentage in the footer opens the zoom levels.
- A terminal in Easl Desktop is called what its program calls it, or by its folder. An empty board offers a terminal, a note and a file.
- The label of an arrow in Easl Desktop keeps its place and its size on the board at every zoom, as in the Mac app. Before, it had one size on screen, moved as you zoomed, and was gone below 35%. A long label wraps instead of being cut off, and one between two tiles that are close together no longer goes missing.
- A full board in Easl Desktop pans and zooms several times faster. It draws again only the tiles that changed and the one that you use, and shows the others as they were, sharp as soon as the zoom rests. Scrolling in one tile no longer draws all the others.
- In Easl Desktop a drag right after the Shift+click that adds a note or a shape to the selection moves all that is selected. It opened the note's text before.
- A board in Easl Desktop with hundreds of closed questions answers each key and each pan at once.
- With large text, the sheet that connects Easl Desktop to a machine keeps its buttons and its list inside it in a small window.
- **Stage**, **Unstage** and **Discard** in a Changes tile of Easl Desktop can be clicked in one file right after another. Git does them in turn, and a header says **Staging…** until its own is done. Before, a click while Git was busy did nothing.

## 0.3.16

- Another machine that shows a page this Mac draws sees a change the page makes by itself, such as a sign-in that finishes, after about 50 ms. It took half a second, and up to a second. A page that nobody touches costs a seventh of the CPU time.
- A page that does not load says so on every machine that shows it, with the reason and **Retry**. Before, the others went on showing the page before, as if it were frozen.
- A page you typed in, or a sign-in with its window, stays loaded for 30 minutes after you leave it, the last eight of them.

## 0.3.15

- The new Easl Desktop, for macOS, Windows and Linux, takes the place of this app. A strip at the top of the window says so once, with **Download**, and **easl › Get Easl Desktop…** does the same. It opens the same boards with their running terminals. This app keeps working, but new work goes into the new one.
- `easld` rejects unknown props from agents and scripts without changing the board. Use `props.markdown` for notes, `props.path` for images and videos, and `props.html` for HTML tiles. Create and upsert require that content; update can leave existing content alone. If one batch op fails, none are applied. Viewer edits and saved boards still accept legacy props.

## 0.3.14

- `view.open_file` on an open board, called by a terminal whose own board has since closed, opens files as code, the way a terminal on an SSH host does, and refuses `rendered: true`. A request naming the closed board is still `not_found`. `view.open_file` answers a `rendered` value that isn't true or false with `invalid_params`.
- Opening a video that a tile already plays reuses that tile even when its path is stored as a `file:` URL.
- **Allow Diagonal Board Scrolling** in the View menu lets a trackpad pan the board diagonally instead of along one direction at a time. It is off by default and applies to all open boards. Scrolling inside tiles is unchanged.
- Hyper-click, Hyper-drag and the Hyper hover outline accept ⌃⌥⌘ as well as ⌃⌥⇧⌘, so a Caps Lock rule that sends three modifiers works. Keyboard shortcuts are unchanged: Paste Mentions still defaults to ⌃⌥⇧⌘V.
- Pressing Hyper while dragging a tile, before letting go, still saves the move, and a middle-button drag pans the board while Hyper is held.
- Clicking the composer while a Hyper-click on a page is still resolving keeps the keyboard in the composer, instead of returning it to where it was at the click.
- Switching to another app in the middle of a Hyper-drag cancels the drag and removes its box at once.

## 0.3.13

- easl messages display as IRC cards again in omp 19.4.1.
- Tile placements requested by agents move to the nearest free spot when they would introduce an overlap. Use `overlap: "allow"` to overlap intentionally. User drags and explicit layout commands are unchanged.
- The bundled live stats and orchestration playbooks drop obsolete Home board guidance.

## 0.3.12

- Mouse-wheel gestures over browser tiles scroll the page before panning the board, including nested scrollers such as Google Docs on local and remote boards.

## 0.3.11

- Watched and agent-driven browser tiles keep painting when the drawing app's window is on another Space.
- ⌘-click a PDF named without a line to open it rendered in a browser tile, the way HTML pages already open. ⌘-click an mp4, m4v or mov inside the board to play it in a video tile beside the terminal. These files also become links when named without a path or line.
- File › New Video Tile… picks a video in the board's folder. Files dropped from Finder onto a local board open where they land: videos in video tiles, pages and PDFs in browser tiles, images in image tiles, and anything else as code.
- Agents open files the way a ⌘-click does with `easl open <path[:N[-M]]>` (new `view.open_file` method). In a terminal tile, `open report.pdf` and `open demo.mp4` do the same; files the board would show as code still go to the system's `open`. easld answers `view.open_file` with `unsupported`.
- Holding Hyper from an event-tap remapper (Superkey, Hyperkey) keeps the hover outline under the pointer as the mouse moves, instead of only until the first move.
- **Allow Board Zoom Past 100%** in the View menu raises the manual zoom limit to 400%. It is off by default. Turn it off to bring all open boards back to 100% or less. Zoom to Fit, Go to, walkthrough steps, and mention reveals still zoom in only as far as 100%.

## 0.3.10

easl 0.3.10 makes boards with many question tiles zoom faster and reduces preview memory without lowering image resolution. HTML tiles preserve saved drafts and submit selected saved fields in one undo step. Browser-stream diagnostics retain content-free failure records; they do not fix remote reconnects.

- HTML tile state merges per key on agent updates, preserving saved page drafts. Null deletes one key; `state: null` clears all state. Fit measurement and local or viewer undo/redo follow the same rules.
- `canvasKit.submit(keys)` records saved fields and clears those drafts in one undo step. Local Submit wakes the creating agent through labelled page data. Remote Submit records pending without waking anyone. Agents acknowledge application with `applied`.
- HTML manifests omit full state and show key counts and pending submission IDs. `object.get` still returns full state.
- `group` on create and upsert adds explicit membership atomically and places new tiles beside the group without moving existing members. Reused changes tiles apply the same membership and validation.
- The HTML skill documents the existing light and dark theme variables.
- Browser-stream diagnostics retain content-free host and viewer admission and failure records in macOS unified logs. This adds diagnostics, not a fix for remote reconnects.
- Boards with many question tiles zoom faster by keeping inactive answer controls out of AppKit layout. Drafts, answer choices, confidence and undo stay intact.
- Note and question previews, plus downsampled page previews, use less memory without lowering image resolution.

### Compatibility

- Update every Mac that views an easld-hosted board before updating that easld. A viewer older than the host deletes HTML state keys by omission, so cleared keys can return on reread.
- A 0.3.10 viewer on 0.3.9 easld can read cleared keys as `null`. The state APIs preserve nulls, and `<canvas-decisions>` treats them as unset. Custom pages must accept both `null` and `undefined`. Agent state writes still replace the whole state until easld updates.

## 0.3.9

easl 0.3.9 keeps omp seats in easl tiles working after Anthropic's native compaction, with the app unchanged from 0.3.8 apart from the bundled omp extension. Hosts such as deckbox, where `scripts/offload-setup.sh` installs a separate extension copy, need the new `messages.ts` too.

### Fixed

- omp seats no longer fail requests after native Anthropic compaction removes every easl card from the kept history. Hidden easl guidance stays after the compaction block and its retained assistant turn and tool results.

## 0.3.8

easl 0.3.8 lets content scroll first and pans the board only when that content can't use the scroll, while Space-drag pans anywhere when the board has the keys. Browser tiles hand unused sideways scrolls to the board, with two- and three-finger back/forward swipes turned off. The agent skill is rewritten around ten board playbooks and shared-board hygiene rules.

### easld, the app, and the CLI

Scroll ownership, Space-drag, and the browser swipe policy need the 0.3.8 app, not a new easld or CLI, for content drawn on the viewing Mac. This includes locally drawn browsers on easld-hosted boards. A browser relayed from another Mac needs the 0.3.8 app on both Macs for scroll handoff, plus easld 0.3.8 when easld hosts the board.

The wire adds the optional `scrollGestures` capability, scroll gesture identities, and `surface.scrollUnhandled`. The API schema stays at version 2. A relayed page with an older drawing app or easld keeps page-first input without board handoff because the viewer sends gesture identities only after `scrollGestures` is advertised. Missing private WebKit selectors also leave pages first without handoff.

The mixed-version release check passed all five pairings with 0.3.7 and 0.3.6, including both old/new relay directions, 40 CLI reads, and saved-board round trips. It did not exercise every CLI write method.

The app bundles the agent skill and playbooks. Agents on an easld host use that host's separately installed copy in `~/.local/share/easl/skills/easl`, which must also be updated to get the rewritten skill. Neither needs a new CLI.

### Board format

The board format is unchanged, still format 3. The persisted object model is unchanged from 0.3.7.

### Known limits

- The release check used synthetic input, not a physical trackpad.
- macOS 14 and 15 were checked by code review only, not runtime tests.
- Pages lose native edge bounce. JavaScript pages that block scrolling keep their gesture even at a bound.
- With separate drawing and viewing Macs, a relayed browser shows typed keys, but the relay still does not confirm its frames include the last ones. Command-Z does not undo its page edits. The relay undo fix in #242 is not included.

### Changed

- The easl agent skill is a short core with ten board playbooks and a shared representation guide. It assigns lifetimes at creation, requires cleanup of agents' own task tiles, and records region layout ownership in plain manifest notes. It documents the existing tstack board engine instead of another renderer.
- Detailed client, tile, board and agent instructions remain in the existing skill references. The core and playbooks include content-age cleanup, same-board object links, selection and typing, and the content-first scroll rule.
- The core easl skill forbids keeping questions unless requested and adding tiles to foreign groups, requires overlap checks after multi-tile placement, and gives finished rounds and explainer maps an expiry or immediate cleanup.

### Fixed

- The skill's worked examples move only their new group clear of foreign tiles before layout hand-back. Operator content refreshes check overflow and truncation without rejecting overlaps in the user's layout, and document that headless refreshes defer without live focus.
- Wheel and trackpad scrolling use the first directional axis to choose one owner on local and remote boards, retaining both axes through crossings, edges, and momentum. Phaseless bursts end after a 250 ms gap; initial modifiers and Move choose owner eligibility. Direct board ownership retains per-event pan/zoom modifiers; page handoff retains pan with initial Shift. Space-drag pans anywhere only with board keys, leaves typed spaces untouched, and replays a non-drag click like middle-drag.
- Pages receive wheel input first and hand off only on WebKit's first-event unhandled result. JavaScript pages that prevent default keep their gesture even at a bound; typing terminals without scrollback keep Ghostty's behavior, so a short normal shell may not move. Pages lose native edge bounce. Missing private WebKit selectors or older remote hosts keep page-first input without handoff.
- Unused sideways trackpad scrolls over browser pages pan the board. Browser tiles no longer navigate history with two- or three-finger swipes or record unused swipe-preview snapshots. Back/Forward buttons, page-owned ⌘[ / ⌘], the context menu and browser automation still navigate history.

## 0.3.7

easl 0.3.7 gives a tile typing on selection, including a click on its web page's scrollbar, while marquee, multi-selection, and agent or API selection do not take typing. Delegated text measurement runs off the main thread, and needs-you refreshes no longer decode every question. Save work on the main thread is tagged in metrics, and the new selection rings no longer cause a roughly half-second freeze when Escape in the composer returns keys to a terminal.

### easld, the app, and the CLI

Selection and typing, save metrics spans, text measurement, needs-you refreshes, and the terminal-focus stall fix need the 0.3.7 app. They do not need a new easld or CLI.

The only easld change is the `view.open_url` description and its generated `SchemaHash`. The API schema stays at version 2. The release check exercised the 0.3.7 candidate app with easld 0.3.6 and the 0.3.6 app with candidate easld, including both CLIs against both app and host sockets. All 32 CLI calls passed without a schema-hash warning.

### Board format

The board format is unchanged, still format 3. The persisted object model is unchanged from 0.3.6.

### Known limits

- A selected tile that is not taking typing has a dashed ring. The typing tile has a solid ring. Terminal ring corners are tighter, with radius 5 instead of 9, so the ring stays outside the text.
- An `easl view.open_url` call occasionally opens a second browser instead of reusing the open one. This intermittent was also seen before the terminal-focus stall fix.
- The paired needs-you stress check still recorded three main-thread pauses of about 52 ms each. An earlier check recorded 63.5 ms. Their cause remains unexplained.
- With separate drawing and viewing Macs, a relayed browser page receives and shows typed keys, but the relay does not confirm that its frames include the last ones, and Command-Z does not undo them. This also happens on 0.3.6.
- CI's native tests run on macOS 27. The runtime release check ran on macOS 26.6.2.
- The cross-tile scroll-ownership rule in #235 is not included.

### Fixed

- Main-thread board-save work now has metrics spans for snapshot capture, scheduling, queue bookkeeping, and completion, including close and quit continuations. The metrics HUD shows their timings so stall records can attribute save work.
- Focus-ring styling changes repaint only the perimeter instead of the terminal interior, avoiding the terminal-focus draw stall.
- Selecting one tile by click, Tab, or a chosen Go to result now gives it typing. Note prose edits after one click at the clicked source position, and every HTML body click moves typing synchronously before later keys. Marquee, multi-selection, group selection, and noninteractive tiles keep keys on the board.
- Programmatic navigation preserves the current keyboard owner while changing selection. Existing solid and dashed rings distinguish typing from selection. Command-Escape returns typing to the board without changing selection; plain Escape keeps each tile's behavior, including terminal programs.
- Undo and redo in browser and HTML text fields use that page's own text history, never another page's edits or the board's object history. Note editors keep their own undo history so a hidden note cannot consume a page's undo.
- Scrolling, scrollbar drags, resizing, tile moves, hovers, and pinches preserve selection and typing. A press inside an HTML or browser page, including its own scrollbar, is the one exception: it selects the tile and gives it typing. Wheel and trackpad scrolling never select or take typing. Overview clicks do not force a zoom, and note navigation starts editing at a visible caret.
- A fresh native HTML entry survives its matching page load. Native panels restore an unchanged HTML document or a note's editor and selection. A replacement HTML page retains the tile's native key sink until a fresh Return or click, without letting scripts take the keyboard or inheriting the old document's permission.
- Unhandled keys from typing code, changes or question tiles no longer act on a different programmatically selected tile. First-click note drags select text immediately, rules enter at their Markdown source line, image attachments and unloaded placeholders enter at their source start, and whitespace-only notes or clicks below the last rendered line put the caret at source end.
- Shift-click inside the text control that already has typing extends its text selection. Shift-click on a different tile still changes board selection and leaves keys on the board.
- Completing a prose-note edit with Escape or Command-Return now selects the prompt terminal when typing returns there. Without a prompt terminal, the board keeps the note selected and receives keys.
- Dismissing a single tile's context menu leaves typing in that tile. A group context menu or a menu opened within a multi-selection keeps keys on the board.
- Delegated text measurement now parses and lays out notes, text shapes, labels, arrow captions, and code captions off the Mac's main thread. `layout.check` keeps terminal input responsive without changing measured sizes. Mermaid resolution and SwiftMath view sizing remain on main; only their dimensions enter worker layout.
- Local and remote board refreshes now check whether questions are waiting without decoding options, context, or answers. Window title and open-asks counts skip closed questions' date parsing.

## 0.3.6

easl 0.3.6 moves board-save encoding and writes off the main thread, fixing the save path that froze a real board for 19.5 seconds. HTML tiles and notes can now jump to objects on the same board. `board.stale` judges content age rather than layout activity, and browser automation waits for the real document and answers within its timeout.

### easld, the app, and the CLI

Content-age queries need the 0.3.6 host: the app for local boards, or easld for remote boards. Both hosts and the API schema change. The new CLI's `board.stale --mine` uses the new `createdBy` filter. A 0.3.5 host rejects it with `invalid_params: unknown param createdBy`, without naming the version. So does a 0.3.5 app forwarding the call to a remote board, even on easld 0.3.6. Ordinary `board.stale` still works on an old host, using its old age rules.

Same-board links and background saves run in the 0.3.6 app and do not need a new easld. The browser fixes also run in the app. The release check exercised the 0.3.6 app with easld 0.3.5 and the 0.3.5 app with easld 0.3.6 through edits and saves. The 0.3.5 CLI's ordinary `board.stale` and both CLIs' `app.metrics` worked in every pairing. The new creator filter was refused wherever an old app or easld handled it.

### Board format

The board format is unchanged, still format 3. Objects gain optional `contentUpdatedAt` and `contentRev` fields. When those fields are missing or the content revision no longer matches, content-age queries fall back to `updatedAt`.

### Known limits

- A 0.3.5 Mac that saves a board drops the content-age fields, but keeps its objects and props. A 0.3.5 app editing a remote board on easld 0.3.6 keeps the host's content-age metadata.
- A crash mid-write can leave a complete temporary copy beside the board file. The canonical file stays at its previous complete save.
- A rare untagged main-thread turn of about 200 to 250 ms was seen during deliberately slowed saves. Its cause remains unproven; the release check did not meet its 50 ms responsiveness gate.
- CI's native tests run on macOS 27. The runtime release check ran on macOS 26.6.2.

### Fixed

- A dead remote relay's own error, such as ssh's, is reported instead of `write failed: Broken pipe` (#232). The relay's exit status and last stderr line survive a write failing first. When a write to a relay that is still running fails, easl reports the connection lost up to 300 ms later, after waiting for the relay's own reason. A still-running relay after that grace, or a Unix socket, keeps the write error.
- Board saves now encode and atomically write off the main thread, so a slow disk write does not freeze editing. Close and quit wait for the latest queued board state. Metrics count saves taking at least 250 ms even when the UI stays responsive.
- `board.stale` now measures content age, so moving or resizing a tile, refitting a group, or changing group membership cannot hide old content. Both hosts persist optional `contentUpdatedAt` and `contentRev` fields without changing board format 3. Older objects, and objects edited by an older host, safely fall back to `updatedAt`.
- Browser automation waits now answer within their timeout across document replacement. Other page-JavaScript commands now return `timeout` after 30 seconds, plus 100 ms for result delivery. Eval, actions, and snapshot keep their callbacks across commits, so a cold page's first command is not falsely cancelled. Commands are never replayed.
- A cold browser's first document command now waits for its URL to commit and become interactive instead of acting on the initial placeholder. Admission uses the command's existing deadline. Actions are not retried or replayed.

### Added

- `board.stale` accepts `createdBy: "<tile id>"` to list only one agent's cleanup candidates. The CLI's `--mine` fills it from `EASL_TILE_ID`.
- HTML tiles can link to an open same-board object with `canvasKit.goTo({id} | {key})` or `<canvas-object>`. Notes support `[label](easl:object/<id>)` and `[label](easl:key/<key>)`, with URL-encoded targets. Links select and show the target like question context links, including fitting oversized objects, and support Navigate Back. Remote-board navigation stays on the viewer. HTML navigation requires a fresh native click or Enter; malformed targets and unknown fields, including `zoom`, are refused.

## 0.3.5

easl 0.3.5 is a reliability release that captures the main thread early enough for stall records to show what blocked it. Clear Browsing Data now covers every saved browser profile, including profiles used only on remote boards or closed boards.

The new sampler captures about 150 ms into a turn and keeps records for turns of 250 ms or more. The old sampler started 1 to 2.5 seconds into a stall and mostly saved an idle main thread.

### Measurement change

`app.metrics` main-thread busy time, stretch counts, and the longest stretch now include window-commit observers and autorelease-pool drains. Numbers can read higher than 0.3.4's without easl being slower. Account for this wider timing boundary when comparing versions.

### easld, the app, and the CLI

The new stall capture and Clear Browsing Data fix run in the 0.3.5 app and do not need a new easld. Remote boards work with either easld 0.3.4 or 0.3.5. The release check exercised the 0.3.5 app with easld 0.3.4 and the 0.3.4 app with easld 0.3.5.

The `app.metrics` schema keeps its existing fields, with updated stall descriptions. The release check exercised both CLI directions across 0.3.4 and 0.3.5, including raw `app.metrics` and text output. Those CLI cases had no stall records, so they do not prove mixed-version text output with a saved record.

### Board format

The board format is unchanged, still format 3.

### Known limits

- Clear Browsing Data still clears extensions' own page storage in the default profile, as 0.3.4 did. It keeps `browser.storage.local`.
- Stall sampling is off during measured runs with `EASL_DEV_PERF=1`.
- CI's native tests run on macOS 27. The runtime release check ran on macOS 26.6.

### Changes

- Clear Browsing Data now clears every saved browser profile of this app on this Mac, including profiles used only on remote or closed boards. The sheet names known profiles and warns that extensions' page storage is also cleared, as before.
- Keep note Mermaid functional checks in CI while reporting its upper timing bounds; enforce the unchanged 50 ms, 2.25 s, and 750 ms limits in the GUI guest at release checks and on note-display or diagram-rendering PRs.
- Capture main-thread stacks once near 150 ms and retain records only for turns reaching 250 ms, including late window-commit work. Disarm sampling while the main loop sleeps. A Mach timer port arms and cancels deadlines without per-turn libdispatch timer configuration. Records report CPU or wait state and keep their metrics linkage, five-minute rate limit, and twenty-file retention; discarded short-turn captures do not spend the interval.
- Main-thread busy time, stretch counts, and the longest stretch now include window-commit observers and autorelease-pool drains. Higher reported totals can reflect this wider timing boundary rather than slower work.

## 0.3.4

easl 0.3.4 makes new HTML exports inert, so saving or opening a new export cannot run an agent's scripts outside the tile's network limits. This safety and reliability release also keeps agent errors visible until success, marks pending approvals blocked, and stops new-terminal typing from reaching the board or running only a command's tail.

### easld, the app, and the omp extension

Errors shown on the tile while an agent works need the 0.3.4 app and the new omp extension, and on remote boards also easld 0.3.4. The 0.3.3 app does not show agent errors on tiles.

An old extension on a new easld keeps the idle-only error behavior. A new extension on easld 0.3.3 falls back to idle-only errors after one live report is rejected, resends without the new outcome fields, and preserves final answers. Reports spooled before that rejection are not converted, so a 0.3.3 easld may still show that failed turn as done.

Blocked tool approvals work with easld 0.3.3. Terminal input and HTML export fixes run in the app and do not need a new easld. Updating the app does not replace the extension already loaded in a running omp session. Sessions load the new extension only after they restart.

### Board format

The board format is unchanged, still format 3.

### Known limits

- A remote terminal refuses typing in its first moments until you click it. Local terminals can also refuse early typing. Refused keys are not queued or replayed.
- Approval detection depends on omp's `Allow tool:` dialog title.
- An omp error raised before any request is sent, including the `-p` path, does not show on the tile.
- CI's native tests now run on macOS 27. The runtime release checks ran on macOS 26.6.
- Save as HTML and Open in Browser remain unavailable on remote boards.
- Updating easl does not make older HTML export files safe. Export them again with 0.3.4.

### Changes

- After a terminal refuses a raw key because it is not ready, exited, or reattached, raw keys stay refused until you click the terminal. A new attachment or remote host ID cannot accept only the tail of that command. Nothing is replayed, and Copy and other Ghostty bindings remain available on exited terminals.
- omp tiles now show `blocked` during real tool approval dialogs on omp 18.12.3 and 18.15.0, then resume when the dialog is answered or interrupted. The extension watches `ui.approve` as well as the older `ui.select` path.
- After a live outcome-field rejection, the omp extension keeps v0.3.3 easld's idle-with-error behavior instead of showing a failed turn as done. It retries the report without those fields, preserves final answers, and checks outcome support again when easld reconnects. Reports saved before that rejection are not converted, so offline replay on v0.3.3 can still show a failed turn as done. Outcome-aware daemons keep the current behavior.
- On outcome-aware hosts, failed omp model requests remain visible in `agent.list` and terminal lifecycle props while background work keeps the agent working. `error`, `errorCount`, and `errorSince` persist through starts, heartbeats, aborts, seeing the tile, and agent or daemon restarts while omp sends protocol 4 on every lifecycle report. Delayed spooled reports retain the first failed response's ending timestamp. A successful dispatched model response, including a tool request, clears the run. Normal stops are confirmed before the next assistant response or at `agent_end` to catch late diagnostics without affecting later responses. Outcomes remain separate from the debounced idle/final report. Errors are bounded to 500 Unicode characters. Pre-dispatch throws without an assistant response event are excluded; provider-layer errors emitted as assistant responses are covered. Each report independently selects outcome-aware behavior with protocol 4 or an explicit outcome. Legacy integrations keep idle-only errors that clear on their next working report, even when replacing omp in the same tile.
- Pin macOS CI and release builds to Xcode 27.0 with Swift 6.4. Fail before building if the runner no longer provides the selected Xcode build or Swift minor version.
- Before a remote terminal receives its host ID, Escape, paste, and drawing shortcuts now show the same visible refusal as typing. Close, undo, navigation, and window commands keep their existing routing, including configured Control app shortcuts. Option-only input is refused. Refused input is never queued or replayed.
- Drain queued Ghostty exit messages after freeing a terminal attachment, before allocating its replacement. A stale exit can no longer mark a new local attachment exited and swallow its first key or Enter.
- Report typed prompt delivery only after the full text and Enter are accepted by the same live attachment. When no target accepts the complete submission, the composer keeps its draft. A refused or partial submission warns that text may already be present. The app does not replay it automatically.
- New remote terminals keep keyboard focus when the host assigns their final ID, without taking it back from the composer, another tile, or another window. Typing before that confirmation is visibly refused rather than queued.

### Security

- HTML exports now block scripts and network resources with an export-only content security policy and remove active page content, including attribution-reporting URLs. Save as HTML and Open in Browser keep rendered diagrams, math, code, links, and inlined images without retaining page behaviour.

## 0.3.3

easl 0.3.3 draws Mermaid diagrams in notes and brings back `canvasKit.send` for HTML tiles made by omp agents on local boards. Oversized browser tiles now scroll natively.

Note diagrams use the same Mermaid.js as HTML tiles, in an isolated WebKit process. A slow diagram falls back to its source.

A click or key press in an HTML tile made by an omp agent with the easl extension wakes that agent through `canvasKit.send` on a local board. The agent reads the page data from its inbox, labelled untrusted.

Thanks to @afowic for browser scrolling and the original `canvasKit.send` and note-diagram work.

### easld and the app

None of these features needs easld 0.3.3 on a remote board. Mermaid rendering and browser scrolling run in the app. `canvasKit.send` works only on local boards, regardless of easld version.

A 0.3.2 app shows a Mermaid fence in a note as code and keeps its source. In that app, `canvasKit.send` is undefined, so HTML pages must check for it before calling it.

A 0.3.3 app against easld 0.3.2 renders Mermaid. Its `canvasKit.send` refuses on remote boards, by design in any version. The release-candidate checks exercised both mixed-version directions through edits, saves, and reopening; all six objects kept their props byte for byte.

### Board format

The board format is unchanged, still format 3.

### Known limits

- `canvasKit.send` works only on local boards and requires an omp agent with the easl extension. Other integrations refuse sends. Sends without a click or non-repeating key press are kept but do not wake the agent.
- Note diagrams paint inside WebKit's sandboxed page process rather than its GPU process. That avoided a hang and lowers one layer of WebKit's defence-in-depth.
- Note diagrams have not been run on macOS 14 or 15. If WebKit's private setting is missing there, the note shows the diagram's source.
- Physical trackpad momentum was not tested.

### Changes

- Notes render centred `mermaid` fences with the HTML kit's vendored Mermaid.js and container layout. An isolated WebKit renderer requests process-local painting with a two-second render deadline and bounded bitmap output. Cold startup has a separate ten-second bound; preparation timeouts and renderer failures retry once before failure caching. The painting route avoids shared GPU backlogs but can change GPU-related sandbox restrictions by platform; see the [renderer contract](https://github.com/twaldin/easl/blob/main/docs/contracts.md). Timed-out or invalid diagrams keep their source with a short explanation. Prose edits reuse cached bitmap layers instead of repainting diagrams through text layout. Resizing keeps the previous display until the new width is ready. Remote boards render on the viewing Mac. Board storage is unchanged, so 0.3.2 apps still show the fence as code.
- Development: the cold Mermaid regression requires a raster image and checks preparation and rendering separately against the renderer's deadlines. CI logs both stage times and the retry count.
- Plain wheel scrolling over oversized browser tiles reveals clipped edges before scrolling the page, including streamed browsers. Move-tool panning and Command-scroll zoom are unchanged.
- Restore afowic's `canvasKit.send` for agent-created local HTML tiles. One send per fresh native gesture can wake the creating agent with an ID-only notice. Page content is read only through an explicit labelled, escaped inbox tool result, never a custom message. Notice acknowledgement retains the payload; native retention, send rate, inbox batches and integration queues have explicit limits.
- The native app refuses ordinary `agent.prompt` messages that cannot fit its 256 KiB inbox-response budget. Easld and older apps may still accept larger messages; ordinary items over the omp extension's 1 MiB hold limit remain queued rather than bypassing that limit.
- Reject malformed native inbox negotiation and notice receipts before changing acknowledgements or holds. Oversized HTML singletons report their inbox-message budget rather than a full page queue.

## 0.3.2

easl 0.3.2 adds teaching features contributed by @afowic: math in notes and HTML, knowledge and reasoning graph diagrams, graded questions with confidence, and HTML tiles you can type into. It also adds remote-tab listing, fixes cancelled middle-click pans, and makes relayed browser streaming steadier.

### easld and the app

These changes need easld 0.3.2 for their full effect on remote boards:

- Grading answers and stamping `answer.correct` on the host, with confidence validation and grading in the answer mention.
- Creating, validating, and normalizing authored graphs, including reasoning levels and the 500-node and 2,000-edge limits.
- Normalizing stored question answers, discarding invalid confidence values and recomputing derived correctness.

A 0.3.2 app on easld 0.3.1 renders math, existing graph statuses and sources, and answered questions with grading and confidence. The older host preserves existing new props, but refuses new graph diagrams and graph prop updates with `invalid_params` (`diagram kind must be one of calls`). Frame-only graph moves still work. The older host does not gain the new grading or question normalization rules.

A 0.3.1 app on easld 0.3.2 can still view and edit boards, but shows math as literal TeX source and, in the RC fixture, a knowledge graph as a blank titled diagram. An answered question shows the selected option but omits confidence and the grading explanation. The release-candidate checks exercised both mixed-version directions through edits, saves, restarts, and reopening; all new-object props were kept byte for byte.

Math rendering, HTML keyboard ownership, remote-tab listing, and the middle-click pan fix are app-side changes. The browser-stream retirement fix runs on the Mac encoding the stream; it does not need a new easld.

### Board format

The board format is unchanged, still format 3. New graph data lives in `props.knowledge`, which older apps leave alone even when they refresh the legacy `props.graph` cache.

### Known limits

- Native Mermaid in notes is not in this release. A `mermaid` fence in a note shows as code; HTML tiles still draw Mermaid.
- `canvasKit.send` is not in this release.
- Math falls back to its source beyond its size and depth limits.
- Pan and zoom on boards of 500 or more objects are not smoother yet.

### Changes

- Rapid browser-stream churn drains old compression sessions before creating another encoder. Encoder destruction stays asynchronous; creating a new encoder can wait for retirement.
- Authored graph diagrams store their data in `props.knowledge`, separate from the legacy calls cache. Expanded details scroll within a capped panel while the graph remains visible.
- Diagram measurement respects the diagram kind and reports invalid authored graph input as `invalid_params`, consistent with easld.
- Display math in blockquotes excludes the quote markers from the formula.
- Question tiles can be graded and ask how sure the user is: `correct` marks the right option once answered (✓ or ✗, the right option's why on a wrong pick, and `answer.correct` stamped by easl, never the caller), `askConfidence` adds an optional confidence slider whose value the answer carries, both reach the asker's mention, and `easl ask` takes `--correct` and `--confidence`.
- HTML tiles take the keyboard for their text fields: Return on a selected tile, or a click in an input, textarea, select or contenteditable, gives the page the keyboard (typing, IME, copy/paste and Tab work), Esc or a click on the board hands it back, and a page that focuses a field on its own still cannot take it from the terminal.
- HTML field clicks use an isolated script world and expire after 300 ms. Moving focus, another native click, or a window activation change cancels pending keyboard permission.
- HTML keyboard clicks read the real DOM prototype getters and must land inside the active editable. Named forms and stale DOM focus cannot grant the keyboard for an outside click.
- HTML navigation commits, HTML or asset reloads, and web-content crashes revoke pending and granted keyboard permission. Rewriting a tile's page cannot carry its old keyboard grant into the replacement document.
- Consume the remaining middle-button events after a cancelled canvas pan instead of forwarding a stray release to the tile.
- Development: guard test-child cleanup after a failed spawn so it cannot signal the test runner's process group.
- Development: reconcile the design backlog with shipped remote-board features and restrict update proof to the remaining `agent-gui` guest.
- Host-file helpers require Bun 1.4.3 or later. Older Bun can discard successful subprocess output; CI pins the qualified runtime.
- Development: restore parallel Core CI with at most four active outer test cases per logical CPU. Cap synchronous codec work and isolate contention-sensitive fixtures. Keep linear large-line reads, the retained-runner zmx fixture, and unchanged assertions and deadlines.
- The Mac app's `board.list` includes open remote tabs with their host details, and board-scoped calls resolve their host board IDs while preserving private viewer trays and closed-local ownership, including tab-close requests.
- Notes typeset LaTeX: `$…$` inline and `$$…$$` on its own centered line with SwiftMath (currency, `\$`, code and unparsable formulas stay as written), and HTML tiles load KaTeX only when a page has math; note measurement, `size: "fit"` and `layout.check` account for it.
- Note math preprocessing bounds each entity search to 32 characters, so ampersand-heavy prose does not repeatedly scan the remaining note.
- Native note math separates nesting depth from formula size and typesetting work, so ordinary wide formulas such as matrices need not fall back. Over-limit and malformed formulas keep their monospace source in display and size-to-fit measurement. Native `\textcolor` uses SwiftMath's non-indexing color path.
- Diagram tiles draw caller-supplied knowledge and reasoning graphs (`kind: "graph"`): nodes with click-to-expand markdown detail, provenance that focuses the terminal it came from, and practice status (`taught`, `practiced`, `retained`, `weak`), up to 500 nodes laid out one column per reasoning depth. Nothing in them is computed from code. Authored input and storage use only `props.knowledge`; old apps can refresh `props.graph` without replacing authored data. Unsafe graph levels return `invalid_params` before integer conversion.

## 0.3.1

easl 0.3.1 adds keyboard shortcuts you can change and a Move tool for dragging tiles from their bodies. It also adds prompt delivery that reconciles lost replies without sending twice, safer board-file handling, and faster opening of big boards and remote content on slow links.

### easld and the app

These changes need easld 0.3.1 for their full effect on remote boards:

- Display-sized image reads through `image.preview` (#171).
- Idempotent prompt delivery and receipt-based reconciliation (#166).
- Excluding archived questions from host-side geometry (#169).

A 0.3.1 app on easld 0.3.0 falls back to original image bytes and legacy prompts (#177). Legacy prompts retain the old lost-reply risk: a draft can return after execution, and manually sending it again can duplicate it. The app does not resend automatically. Host-side archived-question geometry stays unchanged until easld updates.

A 0.3.0 app on easld 0.3.1 works, without gaining the new app features. The release-candidate mixed-version matrix exercised both app/host directions. The `release-compatibility` CI gate checks the current app's Core client against the previous easld and the previous Python SDK against the current easld. The coordinator deploys easld on deckbox right after the tag.

The remaining changes are app-side features and fixes, measurement tools, tests, or verification documentation. SSH compression and native terminal activity handling do not need a new easld. The new preview and prompt-receipt methods also exist on Mac hosts.

### Board format

The board format is unchanged since 0.3.0, still format 3. The Mac app now refuses unreadable or newer-format board files and leaves them untouched instead of opening empty replacements (#163).

### Remote performance

These studies measured individual changes, not a final 0.3.0-versus-0.3.1 comparison. They describe specific fixtures and links, not latency guarantees.

On a guest-loopback scratch easld, a 62-tile board was measured before and after distant-preview deferral (#167), image previews, and SSH compression (#171). This comparison does not isolate any one change. With 1 Mbit/s, 80 ms added RTT, and 1% loss in each direction, single observations were:

| Operation | Before | After |
|---|---:|---:|
| `seq 1 20000` | 11.64 s | 3.21 s |
| Code open | 4.16 s | 1.21 s |
| HTML first paint | 11.07 s | 4.12 s |

These are not population percentiles. The poor-link usable-open and browser latency gates were not qualified.

In a separate native-key study over guest-loopback SSH, echo measured 79 ms median / 97 ms p95 at 10 Mbit/s and 35 ms added RTT, with 500 spaced keys. On the 1 Mbit/s, 80 ms added-RTT link with 1% loss each way, the first matched 100-key pair measured 125 / 202 ms before the stale-HID fix and 133 / 216 ms after. The full 500-key poor-link cohorts measured 124 / 193 ms before and 128 / 200 ms after. These native-frame observations include tracing overhead and do not establish a native-key speedup.

For distant-preview deferral (#167), a six-core, 16 GiB macOS guest ran a 500-object fixture with eight terminals producing about 2 KiB/s each. Medians over five runs per variant and board kind were:

| Measurement | Local before / after | Guest-local scratch easld before / after |
|---|---:|---:|
| Open capture bound | 6.395 / 2.843 s | 6.101 / 2.972 s |
| Quiet post-open app RSS | 695.5 / 325.4 MiB | 714.1 / 335.3 MiB |

The open bound includes all eight terminal workers becoming ready and an accepted native viewport capture, not exact first presentation or completion of offscreen tiles. RSS is a main-app snapshot, not whole-system memory.

### Known limits

Pan and zoom on boards of 500 or more objects are not smoother yet. Opening a terminal still pauses the main thread for about 130 ms.

In that 500-object study, whole-board render medians rose from 3.732 to 3.881 s locally and from 7.052 to 7.480 s on guest-local easld. Remote zoom callback-gap p95 rose from 27.37 to 30.58 ms. Callback gaps are not GPU presentation times.

### Changes

- Escape leaves Move and cancels a held drag without moving objects or changing the board revision, including through the active canvas responder.
- Cold offscreen browsers defer their first card preview until they enter the viewport margin.
- Native muted videos prepare without audio output; audio-bearing videos no longer block the app on media selection or a stalled audio stack, and unavailable audio is shown on the tile.
- Respect native app activity for terminal redraws and automatic update idleness when the HID clock is stale; add per-stage remote echo measurements.
- Open saved boards with attached arrow previews while obstacle routing finishes in the background; edits and explicit exports still settle their final routes.
- Remote PNG and JPEG tiles request display-sized previews and load more detail on zoom; older easld hosts use original image bytes and legacy composer prompts. CI checks the app's remote Core paths against the previous release.
- Remote board and terminal SSH connections compress text, code, and metadata.
- Development observers can retain the first complete native window frame without sending input or changing the canvas.
- Archived questions no longer occupy space in layout checks, placement, fit avoidance, graphs, groups, arrow routing, navigation, or board-wide renders on either host; their answers remain readable.
- Defer distant card previews until they approach the viewport, while preserving snapshots of live tiles as they leave it.
- Development: add exact-size board fixtures with mixed static and scripted HTML, native preview checks, and bounded scale measurements that verify all eight terminal streams before the first capture.
- Development browser measurements separate native first-visible response, decoded assignment, and settled sharp assignment. Correct the 0.3.0 click-latency interpretation and retain codec quality 1 without changing production codec or refresh behavior.
- Add a Move tool (M) to the drawing toolbar: drag tiles from their bodies without clicking or focusing their content. Scroll pans the board. V or Escape returns to Select, and Escape during a drag cancels it.
- Composer prompts reconcile lost replies without resending; uncertain delivery stays visible instead of becoming an unsent draft.
- Undo and redo of deleted composer mentions no longer crash the app. Mentions whose tiles still exist keep their editor undo history.
- Japanese and other input-method composition no longer draws the composer's placeholder over the text being composed.
- Refuse unreadable or newer-format local boards instead of opening empty replacements; preserve recovery copies and keep their files unchanged through restore, migration, close, and quit.
- Add Settings › Keyboard Shortcuts with persistent bindings, conflict swaps, per-action reset, and defaults for New Board Tab, Open Remote, and Review Branch.

## 0.3.0

Deckbox-hosted boards on easld now work fully from a Mac. Browser relay, host-backed HTML and video, shared stacking, and whole-board rendering complete the remote-board work deferred from 0.2.8.

**easld and the app should match.** Update the Macs that view or draw boards and easld together. The coordinator deploys easld on deckbox right after the apps update. Running terminal sessions keep going.

The changes since 0.2.8 that need the new easld are:

- Browser relay, drawing-Mac switching, and streamed uploads (#143), plus the relay's adaptive video and refresh handling (#151).
- The `video` object type and exact video fitting (#141). HTML host assets, host-private HTTP, seekable byte reads, and GIF animation ship with the viewer.
- Late delegated diagram failures (#147).
- Browser-owner render routing (#157), including unseen-browser snapshots in whole-board renders (#160).
- Shared stacking and board format 3 (#158).
- Object expiry and `board.stale` (#159).

The other changes are Mac-side: terminal sharpness and scrolling (#99, #100), terminal HTML links (#101), the default board directory and New Folder picker (#150, #155), asynchronous board loading (#146), host-file transport and batching (#154 and the file-read part of #160), and automatic updates (#152, #156). Remote-use deferral needs updated drawing or hosting Macs and viewers; it does not update easld.

**Mixed versions.** Both releases use API schema version 2, so neither pairing is refused solely for its version. A 0.3.0 app can view and edit a board on 0.2.8 easld, but that host lacks browser relay and switching, video objects and fitting, expiry and stale listing, late diagram failures, and browser-owner render routing. New methods or parameters are refused rather than added by the app update. Viewer-side HTML assets, HTTP, GIFs, file-read improvements, and closed-board inspection still work. That host never converts older boards to shared stacking, and the new app draws its stored z values in one order. A shape or arrow drawn before a later tile can therefore appear beneath it until easld is updated. Mixed shape/tile restacking is not preserved when that old host saves and the board later migrates to format 3.

A 0.2.8 app can view and edit objects it knows on 0.3.0 easld, but it does not gain the new viewer features or serve relayed browser streams. A board containing the new `video` type cannot be decoded by that app. Update all viewers before adding video tiles.

**Board format 3.** Both new hosts migrate older boards once, preserving their previous visible stacking before allowing drawings and tiles to share one order. A 0.2.8 Mac app opens a format-3 board containing only types it knows, but draws shapes and arrows above tiles again. Saving with that app writes format 2 with the object's z values, not the format-3 stacking semantics, and drops object-expiry deadlines. On the next 0.3.0 load, migration restores the old tiers and renumbers z, losing any mixed drawing/tile order. If a saved board contains video tiles, the 0.2.8 Mac app cannot decode it and opens an empty board instead. Saving or closing that local board can overwrite its file and lose every object. A 0.2.8 easld instead refuses a format-3 file and leaves it unchanged. Do not open or save upgraded boards with older hosts.

**Auto-update.** easl › Install Updates Automatically is off by default. When on, it installs after 10 minutes with no local or remote use. Explicit installation still proceeds immediately and reports which remote sessions it interrupts.

**Updating from 0.2.4 or 0.2.6.** The update still runs the installed version's own install helper. If Update in 0.2.4 stops with nothing replaced, quit easl and install 0.3.0 from its zip on [GitHub Releases](https://github.com/twaldin/easl/releases), or run `brew upgrade --cask easl` for a Homebrew install. The install-helper fix shipped in 0.2.5, so 0.2.6 can use Check for Updates normally.

### Remote performance

Candidate `18ed11b` was measured in two headless macOS guests on home's network, viewing a scratch easld on deckbox. Each browser action has 30 samples per path. Median / p95 completion times, in milliseconds:

| Browser action | Local WebKit, no stream | Second-Mac relay |
|---|---:|---:|
| Click | 105 / 139 | 243 / 2,901 |
| Typing | 119 / 149 | 252 / 491 |
| Scroll | 107 / 141 | 244 / 621 |

All 180 browser observations completed. These are strict RGB8 image-completion observations, not first-visible response or intrinsic input-to-pixel latency. The original 30-action mixed observer cannot be relabeled as pure settled-sharp assignment. The capture pipeline alone measured 104 / 132 ms; intrinsic local latency is not resolved. The relay uses the candidate's H.264-negotiating path with adaptive fallback. Network, codec and scheduling contributions were not isolated. Relay-click outliers remain in the distribution; this is not a controlled attribution to an app change.

A separate matched 60-per-arm baseline series for 0.3.0 measured first input-covering decoded-and-assigned images at 142.104 / 364.735 ms and settled sharp assignment at 3,206.593 / 5,554.611 ms. Neither assignment endpoint proves native presentation. In particular, the historical 243 / 2,901 ms click row is not first-visible latency.

Thirty opens of the 50-image board all drew every image, with zero open/offline errors: median first full draw **2.045 s**, p95 **4.509 s**, maximum **5.301 s**. HTML first-paint proxy, measured after host JSON rendered and two WebKit animation frames: **447 / 729 ms**. This proxy is not a physical presentation timestamp. Host-language-server ⌘-click navigation, including observed native code pixels: **1.457 / 3.460 s**, after three labelled warmups; this measurement includes a 150 ms input-helper wait, polling and capture overhead.

On 2026-10-19 at 22:17–22:19 UTC, application round trips over the approved guest→home→deckbox route measured **34.97 / 49.91 ms**. Five hash-verified fresh-SSH 8 MiB transfers per direction measured median **8.78 Mbit/s** deckbox→guest and **9.11 Mbit/s** guest→deckbox. Home→deckbox ICMP measured **33.33 / 121.15 ms**, with 30/30 replies. Direct guest→deckbox ICMP received 0/30 replies. Application RPC is not ICMP RTT. These measurements describe this route and session, not promised capacity or latency.

Browser qualification distinguishes native response, decoded assignment, and settled sharp assignment as described in `docs/testing.md`.

### Changes

- Mac boards read their files and check saved anchors off the main thread. Tiles appear before Git checks finish. Unverified anchor metadata stays out of API replies and events, then allowed anchors return without object revisions or undo steps. Undo and redo retain allowed anchors in local and remote viewers. Local and remote windows build their native shell and contents, then appear, on separate main-loop wakes, with shared preparation for concurrent opens. Client metadata loads off the main thread. Startup preserves saved tabs through interrupted restoration and registers background-only loads before API requests resume. Update tab restoration preserves separate groups, restores minimized groups without first showing them, and retains their native Window-menu entries. It does not hold the API behind remote connections and keeps the app running if a concurrent window closes. Closing during a pending open detaches terminal frontends before ending their sessions.
- Native board preparation decodes the app icon off main and preserves Retina representation sizes; a missing or damaged icon no longer prevents windows opening. Terminal command-path checks, shell probes and font-family discovery run off main, and delayed surfaces cannot attach to closed boards or closed remote hosts.
- Mac launch restoration disables background-attachment and Chrome text-size changes until saved settings are applied, so an early menu action cannot overwrite them with defaults.
- Development: performance probes now include late AppKit/Core Animation drawing and report individual long wakes with their matching CPU time. Earlier order-zero measurements are not full wall-budget passes; the board-load 100 ms target remains a separate qualification gate.
- Create a fresh board from File › Open Board… or the tab bar's + button using the picker's New Folder button while a local board is in front. Folder creation is unavailable on remote tabs. A fresh independent board requires a folder outside a Git repository; a folder inside one opens the repository's board. Existing folders still open normally.
- Remote renders use native viewer tiles and the browser's drawing Mac. Whole-board renders capture unseen browsers through the existing single-browser route without starting streams or accepting stale disconnected frames. HTML renders wait for initial loads and board-data fetches instead of capturing early blank pages.
- **HTML tiles load board data and scripts.** JSON, CSV, JavaScript, stylesheets, fonts, images and media use the board's host-file policy on local and remote boards. Loaded-file edits refresh the live page without reopening its tile; briefly parked pages resume without an unnecessary reload.
- **Video clips play on the board.** Create a `video` tile with a board path, optional poster and playback flags, or use `<video>` inside HTML. Both hosts serve seekable bytes in bounded reads, without a viewer-disk copy. MP4/MOV dimensions support exact fitting on easld as well as the Mac. Video file-URI references keep their original source across caller checkouts and repository-board adoption.
- **GIF image tiles animate** while live, locally and remotely, and stop their timers when parked.
- **Remote HTML can load a host-private HTTP page.** An allowlisted `http://localhost:5199` in an iframe or resource URL means the board host, not the viewing Mac. HTTP(S) uses memory-only origin grants and a dedicated SSH transport on that host's existing route and identity, separate from file reads. The host-independent viewer guard shares one canonical rule list across views and launches. This is a GET/HEAD resource proxy, not a cookie/session, POST or private WebSocket tunnel; unhandled requests fail closed.
- Streamed browser tiles select JPEG on fast measured links and bounded predicted H.264 on constrained links, including direct WAN Mac hosts. One settled high-quality H.264 refresh becomes the sharp prediction reference. Small changes retain that quality. Large input changes resume a warm motion encoder with an independent frame instead of encoding and discarding a sharp candidate. Periodic keyframe scheduling is disabled, and sharp IDRs never fall back to motion quality. Refresh uses one 16 KiB chunk per receipt. Input cancels queued refresh work at both source writers, and easld removes only superseded same-stream refresh chunks before the next motion frame. Already committed bytes finish intact. The quality target is maximum RGB error at most 8 and mean at most 1 through 200 documentation caret transitions and 30 transitions on a GitHub file view and dense table. VideoToolbox sessions drain and invalidate off the calling thread. Requires updated viewers, drawing Macs, and easld. Qualification results remain separate from this change description.
- **⌘-click an HTML report to see the page.** Local `.html` and `.htm` references without a line render in a browser tile from the resolved board root or a temp directory. Home-folder boards allow only temp pages. Dependency pages under `node_modules`, hosted and remote-terminal references, modified clicks and line references still open source. A second click goes to the same tile and refreshes changed HTML, including edits or clicks during loading. Adjacent assets are not checked. ⌘[ returns to the previous viewport. Ordinary local-file browser links keep their query and anchor when matching an existing tile.
- **Use the same live browser page from every easld viewer.** Easld relays private frames and input from the tile's drawing Mac, without storing page payloads or replaying input after reconnect. The title-bar selector moves drawing among attached Macs and explains the reload into that Mac's own profile. If the page's input relay cannot be prepared, its stream closes with a clear notice instead of silently losing queued input. Mac-hosted boards still draw only on their host.
- Streamed file inputs open the file picker on the driving viewer, including repeated clicks after choosing or cancelling a file and custom buttons that call `input.click()`. Passive page helpers preserve real user activation between a press and its release. Up to 32 files and 8 MiB total travel in memory, without staging files on easld or the drawing Mac. Folder and iframe uploads remain unavailable.
- Set `canvas.boardDirectory` in macOS user defaults to choose the default startup folder and the starting folder for Open Board… and the tab bar's + button on local boards or with no board open. Remote boards retain their existing picker behavior. Explicit launch roots still win; existing boards and their storage stay where they are.
- Remote host file reads batch small files and use four isolated SSH transports, separate from terminals and language servers. Video ranges and render inputs take the next slot before visible reads and background watches. Canceling a read preserves sibling transfers. Progressing transfers can exceed 20 seconds without failing as SSH status 255. Read-only transport failures get at most three attempts. Real file errors and Git mutations do not retry.
- Remote HTML tiles show the reason when a host image cannot load instead of silently returning not found. These are viewer-side fixes and do not require an easld update.
- **Install updates while your Mac is idle.** Enable easl › Install Updates Automatically, off by default, to download and verify newer releases and install after 10 minutes without input anywhere in your login session. Updates reopen your local and remote tabs without taking focus or changing Spaces. Agents can check with `easl app.update check` or install immediately with `easl app.update install`. Both paths keep the manual updater's signature, Team ID, and Gatekeeper checks. Atomic bundle replacement keeps a complete app at its installed path if interrupted. Failures report why when you next look at easl. Failed board recovery offers Retry or Discard without replacing your normal reopen list on later launches.
- Tiles can expire on both hosts with `expires` or `expiresIn`; `board.stale` lists cleanup candidates without changing the board, and the CLI accepts `--expires 2h` and `board.stale --older-than 7d`.

### Fixed

- Bring to Front and Send to Back order shapes, text, arrows, and ink together with tiles on local and remote boards. Saved boards retain their previous visible stacking until restacked. Update remote hosts and viewers together.
- Automatic updates wait for remote use too. Browser-stream input or changed frames, remote board input, and typing into attached terminals restart the ten-minute idle window. `easl app.update check` explains remote deferral. Explicit installation still proceeds immediately and warns which remote sessions it interrupts.
- Remote diagrams leave "Asking" and show late delegated failures after a zero-timeout reload returns. The last graph stays visible when its aim still matches. Requires the easld host update.
- **Scrolling up or down over a terminal no longer moves the board.** Over a terminal you hadn't clicked into, scrolling up or down panned the board unless the terminal had scrollback, so a full-screen program such as an agent's TUI, or a fresh shell, moved the board out from under the pointer. Vertical scrolling over a terminal now stays with it, focused or not: it scrolls the scrollback or reaches a program that reads the mouse, and over a full-screen program that doesn't it does nothing until you click in, so no stray ↑/↓ reaches a program you aren't typing in. Scrolling sideways still pans, ⇧-scroll with a mouse too, a trackpad gesture keeps whichever it started with, and scrolling over empty board pans as before.
- **Terminal text stays sharp on 1x displays.** On a non-Retina monitor, terminal text looked soft after a pan, a trackpad scroll or a ⌘0 jump, and sometimes from launch. Each live terminal now moves only its surface onto the nearest device pixel. Text is drawn 1:1 at 100% board zoom and content zoom 1 when the terminal's size is a whole number of device pixels. Fractional sizes, including proportional resizes and agent-written frames, can still look soft because Ghostty stretches its whole-pixel image to fit. Tile frames and the scroll origin stay exact, so arrows, `layout.check`, undo and the API keep their geometry. The surface moves by at most half a point on 1x screens and a quarter point on Retina.
- ⇧-wheel pans the board sideways over overflowing code and changes tiles too. Terminals and changes tiles keep a board pan when they missed both the previous gesture's end and the next gesture's start.
- Host language servers stop when their viewer's SSH link ends, including before the viewer receives the host PID. The viewer-supplied launcher owns cleanup on Linux and macOS.
- Host-closed boards allow panning, zooming, scrolling, and read-only text selection, including cached text panned back into view, without enabling edits or removing the closed banner. Cached Changes retain native drawing. Menus, shortcuts, accessibility close actions, code navigation, and links refuse changes while closed. Pending navigation, HTML queue handoffs, Changes applies and card reads cannot start stale work after closure or replace cached content across reopening. Inspection preserves focus, selection, attention markers, and the viewport, and ⌘J skips hidden closed tabs.

## 0.2.8

**Interim release.** Remote HTML loading host files and video, browser relay through easld, closed-board inspection, and faster board loading come in the next release.

**Updating from 0.2.4 or 0.2.6.** The update still runs the installed version's own install helper. If Update in 0.2.4 stops with nothing replaced, quit easl and install 0.2.8 from its zip on [GitHub Releases](https://github.com/twaldin/easl/releases), or run `brew upgrade --cask easl` for a Homebrew install. The install-helper fix shipped in 0.2.5, so 0.2.6 can use Check for Updates normally.

**Host updates.** These changes also need easld updated on the host.

- Viewer-served renders, exact HTML measurement and fits, and inline-image validation (#125).
- Diagram graph persistence and delegated diagram reload (#130). Host language-server navigation itself runs through the viewer's SSH connection.
- Host-generated note and code anchor confinement, and cleanup of saved outside-board anchor metadata (#131, #133, #135).
- Host-close notifications and automatic viewer recovery on reopen (#134).
- Browser drawing-machine assignment, agent browser commands, reload, and private cmux sockets (#137).
- Automatic archiving of closed questions (#138).
- Per-viewer undo and redo, restacking, attention snapshots and seen acknowledgments, and staged composer submissions (#142, schema version 2).

Re-run `scripts/offload-setup.sh <host>` on the Mac, then restart `easld@<user>` on the host. Running terminal sessions keep going. For Mac-hosted boards, update the hosting app too, including for browser streaming (#124).

**Mixed versions.** A 0.2.8 app can view and make basic edits on a 0.2.7 easld. Undo, restacking, and composer sends with staged mentions report that the host needs updating; the other host changes above are absent. Live image, code, changes, and note drawing, terminal file references, host language-server navigation, background attachments, and live HTML are viewer-side updates. Host file reads require Bun and Python 3, plus git for refs. Updating easld alone does not add those viewer features. A 0.2.7 app can still display the board on 0.2.8 easld, but its schema-1 delegated-client attachment is refused with an update message, and composer submissions using the old `mentions` format are rejected.

The release smoke drew the inspected HTML and notes with all four 0.2.7 and release-candidate app/easld combinations. Images drew with the new app on either server. Browsers drew with both updated; the new app with old easld showed "No drawing Mac yet", and the old app drew neither images nor browsers on either server. This is not a claim that this release fixes the reported blank HTML.
- Viewers recognize easld running on macOS before choosing browser rendering and client attachment. Scratch servers retain their isolated home, and default-home easld uses its own zmx directory instead of the installed app's.
- Bundle builds use two Swift jobs, including release bundles.
- **Undo and restack remote boards.** ⌘Z and ⇧⌘Z replay this viewer's own edits on the host, including create, move, resize, text edit and delete. Guarded field inverses keep concurrent edits by agents and other viewers. Bring to Front, Send to Back and API `object.update z` change the host's order for everyone. History is in memory, scoped per viewer, and requires an updated host.
- Remote boards load existing attention markers and acknowledge clears and seen terminal turns on the host. A stale acknowledgment cannot clear a newer marker or mark a newer turn seen.
- **Remote composer mentions stay with their submission.** Both hosts queue full staged mentions per target terminal, in token order, and fold them into the matching submission with numbering from 1, not as agent hand-offs. The viewer withdraws sent chips without an undo step and handles host submission and return notifications. Schema version 2 replaces composer `mentions` with `staged` and `viewer`; agent-to-agent `mentions` are unchanged.
- Closed question tiles leave the board automatically after 10 seconds on Mac hosts and easld. `easl ask --keep` or `props.keep: true` keeps a tile on the board. `props.archiveAfter` overrides the delay in seconds. Set the default for new questions with Mac `ui-settings.json` `questionArchiveAfter` or easld `--question-archive-after`. Archiving preserves the status and answer for `easl ask get` and `easl ask list`. Hosts clean up eligible saved questions when loading a board without an undo step or revision changes.
- Remote boards retain their server home across restarts and dev overrides, including on hosts with several easld homes. Development instances keep zmx sessions, sockets and logs inside their own home.
- **Deckbox agents drive browser tiles on their drawing Mac.** Each browser records a persistent `drawingMachine` identity and machine name. Easld defaults to the creating attached Mac, or the first eligible attachment for an existing unassigned tile; Mac-hosted boards default to their host. The drawing Mac uses its own browser profile and answers `easl browser`, omp's cmux subset and `object.reload`, including with its window closed while background attach is on. Owned sessions receive private caller-bound cmux sockets only after binding. Offline calls and other viewers name the drawing machine instead of moving the page. Page bodies, cookies and profiles are not stored on easld. Relaying the page to a second viewer and the title-bar machine switch remain unit 5b.
- Browser load-state waits follow the latest requested navigation. Remote pages keep Back/Forward navigation instead of reloading an older URL when metadata acknowledgements arrive. Agent credit survives profile rebuilds and browser commands across open boards.
- **Remote boards say when their host closes them.** The viewer shows "<host> closed this board", keeps its last seen viewport (including scrolled terminal rows) read-only, and detaches terminals and browser streams. Reopening on either a Mac host or easld resumes the viewer automatically. Background viewers stop serving the closed board without forgetting its reopen address. Manually closed Mac tabs still accept their agents' reports and notifications. Requires updated hosts and viewers.
- Boards saved by older easld or Mac hosts drop outside-board anchor metadata when the host loads them, before any viewer receives it. The host removes refused note-fence `anchor=` attributes and code `props.anchor`, then saves only changed snapshots. Authored prose, fence bodies, captions, allowed anchors, revisions, and undo history stay unchanged. A second load performs no scrub save. Requires the host update.
- Host-generated code-tile anchors stay inside the board's file policy on easld and Mac hosts, including create, update, and background relocation. Outside paths and escaping symlinks add no source text to `props.anchor`. Inside-board files and permitted worktrees still anchor and relocate. Authored anchors and intentional local display access are unchanged. Code update events precede automatic anchor bookkeeping on both hosts. Requires the host update.
- **Navigate host code on remote boards.** Definitions, references, hover, Outline, and Go to use the host's checkout and language servers, never a local server against host paths. Missing-server messages name the command and host. Diagram tiles draw live call graphs and reload after host edits. easld persists computed graphs without changing the tile's revision or undo history. On easld, diagram `object.reload` requires an attached Mac viewer. Host text, locations, and graphs stay in the viewer's memory.
- Quitting while a language server is still being located no longer lets it start after shutdown.
- Host-generated note anchors stay inside the board's file policy on easld and Mac hosts. Outside paths and escaping symlinks add no source text to markdown and report `path refused`. Registered worktrees, pinned revisions, and permitted source-root overrides still work. Authored markdown and intentional local display access are unchanged. Requires the host update.
- CLI method help (`--help`, `-h`, and `easl help <method>`) stays local, includes parameters and results, and suggests close matches for unknown methods; browser help describes the cmux subset without connecting.
- **Open file references from remote terminals.** ⌘-click a path, a bare filename, or an absolute host path to open its host code tile at the line. One host call resolves the terminal's directory and file index, including wrapped references and pytest definitions. Repeated clicks re-aim the terminal's preview until the user keeps it. Missing files show a notice; outside paths and escaping symlinks are refused on the host. Option or Shift opens a separate tile. Both easld and Mac hosts work without a host upgrade.
- **Remote notes show live host excerpts and images.** Anchored fences, symbol-only fences, proposals, and pinned revisions use host file bytes with the local note renderer. A live note polls host metadata and follows edits, image replacements, and symbol moves. Host files stay in viewer memory, including cards and renders, and files over 4 MiB are refused. A transport failure keeps the last good display.
- **Agents can render an easld board through its Mac viewer.** `view.render` draws notes, HTML, images, code, changes, questions and attached terminals with the real tiles. Host-picture targets fail clearly instead of asking easld to draw them again. Images travel inline from the viewer; requested files are written only on easld's host. HTML `object.measure` and `size:"fit"` use exact WebKit layout with host-file reads while a capable Mac is attached, without `approximate`. With none attached, HTML remains unavailable.
- **Remote easld boards stay attached in the background.** Closing a sole-tab board window keeps its tiles and attachment alive while easl runs. A metadata-only reopen list restores attachments without showing windows. easl › Keep Remote Boards Attached is on by default; turning it off ends hidden attachments. Manually closing a tab beside others or using `board.close` detaches and removes its reopen entry. `client.list` shows each attached app, host and persistent drawing identity. Browser reload goes to the drawing Mac; diagram reload uses an attached viewer's host-bound language service.
- HTML layout waits for images and for fonts first used by asynchronous excerpts. Initial page images load eagerly, including `loading="lazy"`, so exact offscreen sizes do not depend on scrolling.
- Failed HTML dimension reads return `unavailable` rather than an invented exact frame. A failed background-setting save leaves the current setting and attachments unchanged; unreadable reopen metadata prevents close instead of silently leaving an address to reopen later.
- Inline renders reject separately padded base64 fragments rather than returning image data a standard decoder cannot read.
- Large inline render replies no longer hold the viewer's main thread while checking the escaped JSON size against easld's 64 MiB limit.
- Login-shell probes no longer inherit unrelated sockets and pipes, so a shell cannot keep an exited SSH client's output open.
- Concurrent host commands use dedicated threads for blocking process and pipe I/O, leaving GCD workers available for socket handshakes and request delivery.
- Socket connections send requests on their own nonblocking queue instead of waiting for shared GCD workers; large writes resume when their descriptor is ready.
- Streamed requests and replies scan only newly received bytes for line endings instead of repeatedly scanning a partial frame.
- Host-note replies are decoded and interpreted on utility workers, leaving the cooperative executor available for socket handlers.
- Synchronous board-load anchor checks take the next free Git slot ahead of queued background reads, without raising the two-process cap or preempting running commands.
- Quitting tracks SSH process exit independently of output-draining callbacks, so a delayed reader cannot keep an already-reaped child registered.
- Remote metadata polling runs off the main thread; change notifications remain on it and are discarded if cancelled before delivery.
- Symbol-only note fences check the name before the declaration regex, avoiding expensive regex scans of long lines that cannot contain that symbol.
- Development: `browser-surfaces` adds Swift-host conformance for private stream ownership, acknowledgement credit, sequence deduplication, input validation, and dialogs without a listener.
- Development: Core CI keeps its two-job build cap and serial test execution. The flip back to parallel is deferred. Blocking instance-lock fixtures run off the cooperative executor. The slow-subscriber producer yields between its unchanged mutations. Deadlines and assertions are unchanged.
- **Remote image tiles draw on the viewing Mac.** Both easld and Mac-hosted boards use the real image tile, with host bytes held only in memory. A live tile polls host metadata every two seconds and reloads when the file changes. Paths outside the board root, escaping symlinks and files over 4 MiB show a refusal in the tile.
- **Board tabs stay on their Space.** Opening, closing or reopening a board no longer brings a replacement tab onto the Space you're using. Selecting a board on another Space, or in a minimized window, waits until you visit or restore its window instead of switching Spaces. Opening a folder through another easl launch follows the same rule. API close still discards the board's live surfaces immediately; an off-Space native tab finishes closing when its replacement can appear safely. ⌘J skips boards it cannot show and leaves their unseen attention markers untouched.

### Fixed

- Hovering a group's author mark no longer crashes easl while its tooltip appears.
- Remote terminal ⌘-clicks use a valid OSC 7 directory without a session-list subprocess. If session discovery is needed and fails or times out, relative references show a host lookup notice instead of quietly opening a file near the tile's saved directory. The 2-second deadline is unchanged.

## 0.2.7

**Updating from 0.2.4.** The update still runs 0.2.4's own install helper. If Update in 0.2.4 stops with nothing replaced, quit easl and install 0.2.7 from its zip on [GitHub Releases](https://github.com/twaldin/easl/releases), or run `brew upgrade --cask easl` for a Homebrew install.

**Host updates.** Preserving input modes in newly created easld sessions, `board.close` on easld, merged-board ownership metadata for terminal attaches, unattended expiration of pasted images, and keeping failed-turn errors through agent restarts also need easld updated on the host. Re-run `scripts/offload-setup.sh <host>` on the Mac, then restart `easld@<user>` on the host (running sessions keep going). The corrected HTML-measurement error also needs the updated easld. The Linux restart-report fix needs refreshed host integrations, which the same setup command installs. The composer and delegated viewer calls, easld session-directory discovery and restart retries, direct attaches to a hosted terminal's own host, image staging itself, and live remote HTML work by updating the viewing Mac. Live HTML's host-file reads need Bun and Python 3 on the host, and git for refs. On a Mac app host, update that app for merged-board metadata, unattended image expiration, and failed-turn error retention.

- Development: the host-file cancellation regression waits for a complete client-ready PID before cancelling, including delayed process startup during the full native suite.
- Development: `dev.sh start` and `restart` launch unfocused on the current Space without yabai rules or window moves. Removed `dev.sh move` and the parking/testing Space controls.
- Development: `dev.sh shot` captures hidden windows in place without switching Spaces or taking focus. `EASL_DEV_FORBIDDEN_SPACES` can refuse captures on a forbidden showing Space.
- **Paste or drop images into remote terminals.** ⌘V, Edit › Paste, and image-file drops copy the image to the terminal's own machine before pasting its path. omp and Claude Code can attach that file instead of looking for it on the Mac. Ctrl+V also carries an image when the clipboard has no text, while text Ctrl+V still reaches the program unchanged. Local terminals stage under the GUI temporary directory. Ending sessions when closing a Mac board cancels pending input and removes their image copies. Copies are isolated by owning board in private directories and expire after seven days, checked at host startup and hourly while its owner runs. Remote and hosted terminals need the updated host app or easld for unattended expiration.
- **Scrolling text keeps its full width.** The raw note editor, easl Basics, code navigation popovers, and page error messages now keep overlay scroll bars even when macOS prefers legacy scroll bars. A scroll bar no longer narrows or rewraps their text. Fixed-row lists, tables, and the board canvas keep the system's scroll bars.
- **Close a board from an agent.** `easl board.close` and the Python and TypeScript SDKs close an open board on the Mac app or easld. Terminals keep running by default, and reopening the root brings them back. `endSessions:true` ends them instead. The Mac refuses its last open board rather than quitting. Closing a remote tab detaches the viewer without changing its host. Requests to a board while it closes answer `conflict`. Pending prompts cannot resume on a closed board. Closed boards stay in `board.list` with `open:false`, but leave the launch reopen list.
- **Hosted terminals attach when you view their board remotely.** The viewer connects directly to the terminal's `props.host` using its own SSH access instead of waiting for that session on the board host. It checks the board owner's home, tile and current or merged board labels before attaching. A copied tile still shows the owner's labels and refuses to attach. An unreachable terminal host shows ssh's reason and keeps retrying without attaching elsewhere.
- **The composer sends through attached terminals on easld boards.** The Mac viewer attaches as a client and serves prompts, terminal-screen reads, its window state, and exact AppKit text sizes for notes without host-file dependencies. Notes needing host fences or images still use easld's approximate fallback. Without a viewer, easld reports `unavailable` for those terminal and window calls and approximate text sizes. The viewer does not serve `view.render`, `view.snapshot` or `object.reload`, including for live HTML pages. HTML measurement on easld now reports `unavailable` rather than `invalid_params`.
- **Remote terminals find easld's sessions and survive an agent restart.** A Mac viewer now attaches through easld's own `<home>/zmx` directory instead of waiting in zmx's default directory. Mac app hosts keep using their GUI temporary directory. Remote and hosted attaches share one ownership check: the home and tile must match, and the board must be current or one it merged. A copied tile refuses another board's session and shows its owner. If `agent.restart` leaves a gap between sessions, the viewer waits until the new session appears. Deleting the terminal on the host still closes its viewer tile and attach loop. The API's `board.get` now reports optional merged board IDs so the viewer can check ownership.
- **Long-running agents report again after a fast Linux easld restart.** omp and opencode retain the observed socket inode between checks, preventing Linux from hiding a replacement by reusing its inode and timestamps. Previously, those agents could miss the restart and leave their tiles in the restored state.
- Development: lead rotation treats an already-exited CLI child as terminated when shutdown gets `ESRCH`, preserving its interrupted exit status and evidence.
- **Agents on deckbox keep paste and mouse working when first viewed.** A terminal easld started before any Mac attached could lose bracketed paste, mouse reporting, and keyboard modes on its first view. The creator now registers with zmx before it detaches, so the first viewer receives the screen and modes the program already set.
- **Long prompts and question notes show many rows.** The composer grows with its wrapped text to half the board window's height while it has the keyboard, then scrolls. A question's optional note wraps and grows to eight rows, with the page scrolling to keep its options and buttons reachable. Return answers, ⌥Return and ⇧Return add a newline, and Esc returns to the options. Both inputs keep overlay scroll bars, even with legacy scroll bars preferred, so scrolling never takes width from the text.
- **Swift 6.4 builds work with the Command Line Tools.** The test runner resolves swift-testing from the selected toolchain. For SwiftPM navigation, the empty-references hint now gives `swift build --build-system native --enable-index-store`, followed by an easl restart. Swift 6.4's SwiftBuild backend reports an index-store path different from the one it writes. Native builds avoid that upstream bug without symlinks or background builds.
- **Drag with the middle mouse button to pan.** Pressing the middle button and dragging moves the board with the pointer, from empty board or over any tile, as in Figma and Miro. A middle click that doesn't move still goes to what's under it, so a terminal's paste keeps working. Before, a mouse without a trackpad could only pan with the wheel, one notch at a time.
- **A Homebrew install opens without Gatekeeper's prompt.** After `brew install` or `brew upgrade`, the first launch waited on macOS's "downloaded from the Internet" confirmation. That prompt can open on a Space you aren't looking at, so a launch from an agent's shell (`open -g`) hung with nothing shown, and every `easl` command in your terminals waited behind it. The cask now clears the quarantine flag once easl is installed; the zip it installs is the notarized one the release published, pinned by its SHA-256. If clearing the flag fails, the install still succeeds and the first launch asks as before. This applies from the next `brew install` or `brew upgrade` on.
- **A restart keeps showing a turn that ended on an error.** When an agent's turn dies on an error (an API error, an abort), its tile goes `idle` with the error as its message. `agent.restart` (`--mode resume` or `fresh`) cleared that message, and the relaunched agent had no error of its own to report, so its first plain `idle` made the tile look like a healthy agent waiting for a prompt. A lead whose omp died on an API 400 right after compaction sat like that for three days after omp-update's hourly restart. The tile now keeps the error through the restart and through the relaunched agent's reports that start no turn, until the agent starts a turn, the same as without a restart. Looking at the tile doesn't clear it. `agent.list`, and every other result that describes an agent, reports it in the lifecycle's new `error` field, so a script can skip such a tile or tell someone without parsing the message.
- **HTML tiles on remote boards are live pages.** Pages draw on the Mac viewing the board, whether the host is easld or another Mac. They scroll, kit components work, and decisions persist on the host. Page images and code excerpts read the host's files with sandbox checks on that host, including descriptor-relative reads that refuse concurrent symlink swaps. The host needs Bun and Python 3. Clicked links create or reuse a browser tile on the host's board; that browser still shows as a picture. Remote page content stays in the viewer's memory, not its files or caches. Attached viewers do not accept `view.snapshot`, which would write remote content to a viewer-local scratch file. Public network requests use the viewer's network with an allowlist enforced on framed SVG documents too. DNS prefetch, explicit preconnect hints and anchor `ping` requests are disabled on remote HTML pages; the host's localhost and private names are not forwarded. Failed refreshes show the latest error and can be retried without dropping the connection.

## 0.2.6

**Updating from 0.2.4.** The update still runs 0.2.4's own install helper. If Update in 0.2.4 stops with nothing replaced, quit easl and install 0.2.6 from its zip on [GitHub Releases](https://github.com/twaldin/easl/releases), or run `brew upgrade --cask easl` for a Homebrew install.

**Hosted terminals.** The first two fixes below also need easld updated on the machine that hosts the terminals: re-run `scripts/offload-setup.sh <host>` on the Mac, then restart `easld@<user>` on the host (running sessions keep going).

- **Hosted terminals survive a board merge.** A terminal running on another machine was refused after its board merged into a repository board because its running session still named the old board. easl now recognises that merged board id when it attaches and rechecks the session, while sessions belonging to another board, home or tile remain protected. Until the host's easld is updated, new sessions and spawn rechecks on merged boards fail with unknown-parameter errors; those failures leave running sessions alone, but those tiles show an "unknown param merged" banner even while attached. Restarting a terminal still relaunches its session.
- **Hosted agents can report as soon as easld restarts.** Restarting easld removed their relayed sockets until the Mac's next 30 s keepalive, leaving hosted agents unable to report or message. easld now restores those sockets before its own API starts when the Mac's ssh connection survives.
- **A remote board draws the tiles you're looking at, and none of them time out.** Opening another Mac's board with many HTML, code or browser tiles asked the host for every tile's drawing at once. The host draws one request at a time, so on a board of 264 HTML cards 12 of the 20 cards in view said "Not drawn: view.render timed out after 30.0s" for good, and the host spent 80 s drawing cards nobody was looking at. The viewer now asks only for tiles in or near its view, the ones in view first and together in as few requests as the host can send back, with one request out at a time, and a tile asks when you scroll it into view. On a board like that one the cards in view are drawn about 3.5 s after opening (2 s after the board appears), none time out, and the host draws 42 cards instead of 264. It works with hosts on any easl that opens remote boards.

## 0.2.5

**Updating from 0.2.4.** The update that installs 0.2.5 still runs 0.2.4's own install helper, so the updater fix below applies from the next update on. If Update in 0.2.4 stops with nothing replaced, quit easl and install 0.2.5 from its zip on [GitHub Releases](https://github.com/twaldin/easl/releases), or run `brew upgrade --cask easl` for a Homebrew install.

- **easl samples itself when its main thread stalls.** When the board's main thread has been stuck in one piece of work for a second (keys held, nothing redrawing), easl runs the system's `sample` on itself for that second, while the stall is still going, into `~/Library/Application Support/Easl/stalls/<time>.txt` (the development instance's own home under `EASL_HOME`), and the log line naming the stall's cause starts with that file, so a stall nobody caught in the act leaves its backtraces behind. At most one sample every five minutes, the newest twenty kept; `easl metrics` says how many were taken and the newest. Measured runs (`EASL_DEV_PERF=1`) don't sample.
- **Updates install where easl can't change its own app's dates.** Where macOS refuses to change the installed app's dates, Update stopped with nothing replaced. easl now protects the old app for rollback without changing its dates.
- Development: `scripts/rotate-lead.ts` performs a guarded fresh lead restart and an acknowledged out-of-band handoff with reserved delivery time and recorded evidence.

## 0.2.4

- **A folder's board survives `git init`.** A board made for a folder before it was a git repository (`~/dev/tiktok`, then `git init` and a commit) was replaced by a new, empty board when easl reopened the folder: the folder now opens its repository's board, and the step that folds older boards into repository boards ran once per Mac and never looked again. When a repository's board loads, easl now takes in the boards of folders inside that repository that were made before they were in git. On an empty repository board (including the empty one easl 0.2.3 saved in its place) the objects stay where they were, with the same ids and frames; on one you have added to since, they arrive as a region beside your work. Messages queued for its terminals and their old names come along, and a subfolder's notes, HTML pages and diagrams keep reading that subfolder (this also holds for per-branch boards merged at launch, which lost those before). The old file moves to `boards/pre-repo-migration/`, and the repository board lists it in `repo.merged`, so agents still using the old board id reach the repository board. A folder board already loaded in the current session waits for the next launch, even after it is closed. easld does the same, and an easld that reopens its boards at start reopens such a folder's board as its repository's board, its owned terminals' running sessions included, instead of dropping it.
- **A message to an agent on another machine arrives once.** omp's `write agent://name` to an easl tile whose terminal runs on another host (a deckbox) sometimes arrived twice, seconds apart, with two message ids. easl reads such a terminal's text over ssh before it queues the message, which took 2.6 to 10 s. easl's omp extension gave up after 1.5 s and reported the write as failed, though easl still queued the message. The dotfiles' omp-inbox extension then sent the text again with `easl tell`. `agent.prompt` now takes the sender's own message id (`message`, `easl tell --message`): an id already queued for the terminal answers with that message (`duplicate: true`) and queues nothing, even when the first attempt is still reading the terminal. The same id sent to several terminals is a message to each. The extension sends one id for every attempt at a write, waits up to 20 s for easl, and when it still fails it leaves the id in the tool result (`details.easl.message`) for the next handler to send again with. A server on an older release refuses the id before it queues anything, and then gets the write without one. omp-inbox needs its own update to pass that id on.
- **omp tiles resume their session after a reboot.** Killing a terminal's session (a reboot, or zmx stopped and easld restarted) hangs up its omp, and omp ends its session then just as on `/exit`. easl's omp extension took that as the user leaving and released the tile, which erased the session easl had recorded, so the tile came back running its command: a fresh omp with none of the conversation. The extension now releases only when no hangup or SIGTERM came first, so the tile comes back as `omp --resume=<its session file>`; `/exit` still releases, and a tile you ended stays ended. Claude Code tiles keep their session the same way when Claude says it ended for `other` reasons: a hangup or SIGTERM, and any other end Claude files under `other` (its `/exit` says `prompt_input_exit` and still releases). Codex and Gemini CLI give one reason for every end, so easl can't tell and releases their tiles whenever they end, as before. easld and the Mac's tiles now both resume omp by its session file, as `agent.restart` does, or by its id when that file is gone (omp's `/move` renames it; a hosted tile's file is on its host, where the Mac can't check, so it keeps the path), and easld's log says, for each session it starts, whether it resumes the tile's agent or runs its command, and why.
- **Terminals redraw slowly while you're away.** After a minute without input anywhere on the Mac, every terminal redraws at most twice a second (a working agent's spinner still moves); the first key, click or scroll, in easl or any other app, brings back full rate within a second. Only drawing slows: the terminal reads its program's output, titles change, agent reports and `agent.read` answer at full speed, so nothing is missed. Fifteen agent terminals on a visible board kept the GPU and WindowServer busy all night for an empty chair; now they don't. `easl metrics` counts redraws (`terminal.draw`). Programs that ask the terminal to report its visibility (DEC mode 2033; none easl ships does) are told hidden and visible at that rate.
- **A restart keeps the answer you haven't read.** `agent.restart` (`--mode resume` or `fresh`) cleared the tile's lifecycle, its needs-you badge with it: a tile `done` with an answer you hadn't looked at came back unbadged, gone from ⌘J and showing no `done` in `agent.list`, so omp-update, which leaves such tiles alone, skipped them. The tile now stays `done` and unseen throughout the restart, including an early release from the killed agent without withdrawing or posting its notification again, and through the relaunched agent's reports that start no turn (`idle`, or aider's startup `unknown`; its message stays too). Looking at the tile clears it, and so does the relaunched agent starting a turn, as without a restart; a tile you had already seen restarts unbadged as before. `agent.wait` waits for the relaunched agent's first report even after you see the answer or close and reopen the board, and fails within its first-report grace if none arrives; a session report wakes waits already pending.

## 0.2.3

- **easl updates itself.** A minute after launch and then daily, easl reads easl.sh/latest.json; when a newer version is out, an **Update** button appears at the top right of every board window, and easl › Check for Updates… checks now (and says when easl is up to date). Update shows "Update to X? easl quits and reopens; your terminals keep running." with Release Notes beside it, then downloads the release into easl's support folder, checks its size and SHA-256 against latest.json, its signature, Team ID and notarization, and its version, quits easl like ⌘Q, swaps the app where it is and reopens it. Any failure leaves the running easl as it was and says why; if the swap itself fails, the old version is put back and the next launch says why. A Homebrew install updates the same way (`brew outdated` lists easl until `brew upgrade --cask easl`). Testing: `EASL_UPDATE_URL` reads another latest.json, and `scripts/dev.sh` passes it through; development instances never check by themselves.
- **Links in a question open with a click, and its text copies.** A web address an agent writes in a question (`http://twaldin-home:5199/home?studio`, `https://…`) shows in link color, and a click opens it in a browser tile beside the question, as its context links do; the pointer turns to a hand over it, and VoiceOver lists it as a link. Drag over the question's text to select any part of it, from a link too, and copy it with ⌘C or the context menu's Copy. Number keys, Return, the note field and Esc work as before, with text selected and after. This holds for an answered or closed question's text as well, and at any board or content zoom.
- **Restarting an omp tile that hasn't replied yet works on omp 18.8.** omp writes a session's file only once it has a reply, but easl's omp extension reported the session's path from the start, and `agent.restart --mode resume` (and a reboot's resume) relaunched with `omp --resume=<that path>`. omp 18.6 opened a fresh session there; omp 18.8 refuses a path with no file (`Session "…" not found.`) and exits, so a just-started tile, or one after `/new`, came back as a shell with no agent. The extension now has omp put the session on disk before it reports it, as omp's own ACP clients do, so the path always resumes, on omp 18.6 and 18.8 alike.
- **A restarted tile keeps its session when the relaunch doesn't start.** `agent.restart --mode resume` records the relaunch on the tile (its session, model and thinking) once the old session is gone, but the killed omp could still be shutting down and its release, arriving after that, cleared the record. When the relaunch then failed to start (omp-update's restarts of three idle tiles hit a missing `omp` on the relaunch's PATH), two of the tiles were left with no session to resume. A release before the relaunched agent has reported is now taken as the killed agent's and ignored, so the tile keeps what it resumes and can be restarted again.
- **A terminal's command finds what its prompt finds, however easl was opened.** `easl agent spawn --command 'omp …'`, a resumed agent and `agent.restart`'s relaunch run the command in a login shell (`zsh -l -c`). That shell reads `.zprofile` but not `.zshrc` (bash: a `.bashrc` that returns when not interactive), and installers such as bun's and nvm's put their directory on PATH there. Opened from a terminal, easl passed on that terminal's PATH. Opened from Finder, the Dock, `open` or the updater's relaunch, it had launchd's `/usr/bin:/bin:/usr/sbin:/sbin`, and the command failed with `zsh:1: command not found: omp` while `omp` worked at the tile's prompt. The command now runs with the PATH an interactive login shell of yours sets up in the tile's directory, easl's `bin` still first. easl asks once per directory and asks again when a shell startup file changes. The shell after the command is unchanged. A startup file that hangs or fails holds a start up for at most 5 s, and the command then runs as before. easld's terminals (owned and hosted ones, their resumes after a reboot and their relaunches) ask the same of the host's shell at each start. On a deckbox, `node` had resolved to `/usr/bin/node` instead of nvm's.
- **Agents open another Mac's board.** `easl board.open_remote --host twaldin-work --board brd_…` opens that Mac's board in this easl as File › Open Remote… does: a tab of your board window, viewed live over ssh, with your current tab left in front unless `--select true`. The host is a name the picker shows (a tailnet Mac, a host opened before) or any ssh host; a board already open from that host is returned, never opened twice. Nothing about the board is written on this Mac; only the host joins the picker's recent hosts. An offline host fails `unavailable`, a board the host doesn't have open `not_found`.
- **`easl metrics` shows how long keys waited.** A `keys` line counts the keys typed into terminals and says how long they waited for the board's main thread before reaching the terminal (mean and max over the last minute, max since launch) and how long handing them to the terminal took. A main-thread stall holds every key typed during it and releases them together, late; when keys in a second waited 50 ms or more, one log line says how many and the longest wait. The hand-over ends where Ghostty queues the write for its IO thread; the write itself isn't timed yet.
- **A plain shell on a Linux host finds easld's socket.** The TS client, the `easl` CLI and the Python SDK defaulted to the Mac app's `~/Library/Application Support/Easl/easl.sock` everywhere, so on a host that runs easld (a deckbox) `easl` needed `EASL_SOCKET` set by hand outside a terminal tile. Off macOS the default is now easld's own socket: `$EASL_HOME/easl.sock`, else `$XDG_STATE_HOME/easl/easl.sock`, else `~/.local/state/easl/easl.sock`, still only when it exists and still after an explicit value and `EASL_SOCKET`. macOS is unchanged.
- **A remote board redraws its host-drawn tiles after a reconnect.** When the link to the host dropped and came back, the board was read again, but a code, changes, HTML, browser, image or diagram tile whose object hadn't changed kept the drawing it had: a "Not drawn" badge from a render that failed while the link was down, or an image from before the drop. Once both links to the host are back and the board has been read, each of those tiles now asks the host for a fresh drawing, once; ↻ on a tile still asks again.
- **easld runs the terminals of its own boards.** Started with `--own-terminals` (its Linux unit, `easld@.service`, now sets it), easld starts a terminal's session when it is created on one of its boards without `props.host`, and ends it, with zmx's log and the reports spooled for it, when the terminal is deleted. So `easl agent spawn` on a host that runs easld starts a real agent in easld's capped slice with no Mac attached, and `easl tell` reaches it. The session gets a hosted terminal's variables pointed at easld itself (`EASL_SOCKET` its socket, so the agent's reports, messages and spool go there; `EASL_BOARD_ROOT` the board's root there; no cmux variables, even ones easld inherited) and easld's home, the board and the tile as its owner: a session labelled with another home or board is neither taken over nor ended. A batch that fails starts nothing, and a session that can't start or end is logged in the board's history. Off by default, so an easld on a Mac leaves terminals to the app. To turn it on for a host, run `scripts/offload-setup.sh <host>`, then on the host `sudo install -m 0644 ~/.local/share/easl/easld@.service /etc/systemd/system/easld@.service`, `sudo systemctl daemon-reload` (without it the restart keeps the old command line) and `sudo systemctl restart easld@<user>.service`; the setup script prints these when the installed unit differs. Not yet: a Mac's tile attaching to them (attach by hand: docs/contracts.md "Owned terminals").
- **easld's agents come back after a reboot.** An easld that owns its terminals now remembers the boards it opens (`open-boards.json` in its home; a board already open when you update joins the next time it's opened) and reopens them when it starts. After a reboot each terminal there gets its session again: an agent that reported its session resumes it, with the options of the tile's own command (`omp --resume=<id>`, `claude --resume <id>`, `codex resume <id>`, `gemini --resume <id>`, `opencode --session <id>`, as the Mac's tiles resume), and one whose agent exited runs its command. Restarting easld itself starts nothing: sessions that still run are left as they are. A session easld started whose terminal is gone (deleted while easld was down, or one zmx wouldn't end) is ended a minute or so later, and the board's history says so; other homes' and boards' sessions are never touched. The resumed command is checked by easld's and the app's tests against one shared list of cases.
- **`easl agent.restart` works on easld's own agents.** On an easld that owns its terminals, `agent.restart` of one of them no longer needs a Mac: easld ends the session, waits until zmx no longer lists it, and starts the relaunch in a new one, resuming the agent's session (`--mode resume`) or starting it fresh (`--mode fresh`) with its model and thinking setting and your `--args`, as the Mac's tiles do. It refuses what a Mac's restart refuses (an agent working, a prompt or message it hasn't started, a draft, unless `--force`), messages queued for the killed agent come back to their senders, and the tile runs the relaunched command from then on, so a reboot resumes the new session; the killed agent's own exit report, arriving late, no longer wipes the session the relaunch resumes. If zmx stops answering, the restart gives up after 3 s instead of holding up every other terminal start and end. `agent.list` now says whether each of those terminals' sessions runs (`live`) and gives the agent's `pid`, or the session's foreground process when the agent reported none. The relaunched command is checked by easld's and the app's tests against one shared list of cases.

## 0.2.2

- **Signed, notarized, and on Homebrew.** easl is signed with a Developer ID and notarized by Apple, so a downloaded zip opens like any app, with no `xattr` step. `brew install --cask twaldin/tap/easl` installs it, and `brew upgrade --cask easl` updates it (it quits easl first; terminal tiles keep running). Because easl's signature changed, permissions you granted it before (Accessibility, Screen Recording, Full Disk Access) need granting once more: in System Settings › Privacy & Security, remove easl from each of those lists and add it back. From this release on they carry over to updates.
- **Messages from other agents arrive in omp as IRC cards, not as your prompts.** A message from another terminal or a script (`easl tell`, `agent.prompt`, omp's `write agent://…` to an easl tile) is drawn as omp draws its own IRC messages (`💬 IRC ← reviewer@canvas` over the text), and omp's session history and retros print it as `[easl:message] …`, so they tell your prompts from agents' messages. Steering, waking an idle agent, the 20 wakes per sender an hour, Esc and acks work as before, and a turn a message starts gets the easl guidance and the board's standing orders as they are now.
- A board of working agents no longer stalls easl. omp changes a working tile's title every 80 ms (its spinner), and every change had easl walk the process table on the main thread to find what the terminal runs (two `KERN_PROCARGS2` reads parsed with their environments, a process-group listing); with 15 omp tiles that walk saturated the main thread, and the API stopped answering (`agent.prompt` timed out). A terminal now keeps the foreground job it found and, for up to a second, re-checks it with two or three `proc_pidinfo` calls; it walks again when the job has changed or the second is up.
- **Google Docs text is sharp in browser tiles.** A browser tile now tells its page the size and place of its "window" (`window.outerWidth`, `outerHeight`, `screenX`, `screenY`), as Safari does, at any zoom of the board or the tile. Before, outerWidth was 0, and Docs, taking outerWidth / innerWidth for the browser's zoom while the installed Safari is older than 26.4, drew its text at a quarter of the screen's resolution.
- A new browser tile you make without an address (New Browser Here, File › New Browser Tile… left empty) opens Google instead of a blank page. Agents' tiles still start blank.
- **Code tiles stop wrapping lines they have room for.** A new code tile (a ⌘-click on a `path:line`, Go to Definition, a link, an agent's tile without a frame) is as wide as its file's longest line needs, up to 200 columns, and `size: "fit"` widens to 200 columns (1546 pt) instead of about 120 before it wraps. Only longer lines, minified or generated, still wrap. Follow tiles keep their size.
- Bringing a board's tab forward (`board.open --select`, Go to Next Needs-You, Open Remote) while easl's window is on another Space no longer puts that tab on the Space you're working in: macOS switches to easl's Space and the tab comes forward there.
- The board's dots stay put under the tiles after a pinch past 100% (or under 10%). As the pinch bounced back, the dots kept a zoom a hair off the real one, and since they are laid out from a point far off the board, that left them up to 18 points out of place until the next pan.
- Browser tiles no longer depend on two private WebKit preferences being there: if a macOS release drops one, easl skips it instead of failing at every browser tile. docs/design.md lists each private WebKit interface easl uses, and what losing it would cost.
- `app.metrics` counts a request before its reply is sent, so a client that has the reply always finds the call there.
- Development: `scripts/dev.sh` launches through a command of your choice (`EASL_DEV_LAUNCHER`, e.g. a window guard on a shared Mac) instead of `open -g -n`.

## 0.2.1

- **agent control for supervisors.** `agent.list` now covers every board, closed ones included (`open: false`, with `live` from their terminal sessions), and says for each agent its `pid`, whether the user's keyboard is in it (`focused`), whether its omp editor holds an unsent `draft` (a draft omp restores counts), and its `model` and `thinking` setting (`auto` stays `auto`); a terminal on another machine gets `live` from that machine's easld and no `pid`. `agent.restart` relaunches an agent in place, same tile and name, resuming its session (`--mode resume`) or starting fresh (`--mode fresh`) with the same model and thinking setting, on the machine its terminal runs on; it won't while the agent works, has a prompt or message it hasn't started, or waits on you, while you're typing in it, or while its editor may hold an unsent draft (agents other than omp don't say, so they need force), unless forced. Nothing else reaches the agent while it restarts, nothing is relaunched until the old session is confirmed gone, and messages still queued for the killed agent (only a forced restart has any) bounce back to their senders rather than reach the relaunched one. `easl agent spawn` makes a named agent terminal and prompts it once it's ready. A board's note keyed `rules` is its standing orders: every omp agent on the board gets it in its system prompt each turn. Schema: new `agent.restart` (easld forwards it to the board's client, `client.attach` `serves`); `Agent` gains `open`, `focused` (required), `live`, `pid`, `draft`, `model`, `thinking`; `agent.report` takes `draft` and `pid`, `agent.report_session` `model` and `thinking`.
- `bin/easl` finds bun at `~/.bun/bin/bun` or `/opt/homebrew/bin/bun` when it isn't on `PATH` (launchd jobs run with none), and says so when it can't.
- Measuring HTML pages (`object.measure`, `size: "fit"`, `layout.check`) reuses a few web views instead of making one per page, and a write's overlap check looks only at the written object, so an agent's measure-and-write burst costs about 40% less CPU.
- A visible terminal printing now and then no longer starts a new display-link thread for every line: each terminal view keeps its own display link, paused while idle.
- An agent's big `object.batch` no longer holds the main thread for its arrows out of view or the cards of its new tiles: those run after the batch's own stretch, each on its own, so the board keeps drawing between them (the longest stretch of a 101-write batch on a 339-object board went from about 95 to 55 ms).

## 0.2.0

- **remote boards (client mode).** A board another Mac's easl hosts opens in a window of its own, `<board> @ <host>`, over ssh: notes, questions and drawings are native and editable, terminals are the host's live sessions, code, changes, HTML, browser, image and diagram tiles are the host's rendering under a read-only badge (↻ redraws), and the composer prompts the host's agents. Your moves, edits, answers and deletes show at once and go to the host, whose version wins; a lost link shows a banner and keeps the board as last seen. Nothing about a remote board is saved on your Mac, and it has no undo yet. API: `view.render` `inline: true` returns the PNG in the reply (`data`, base64); `agent.prompt` `composer: true` (with `answer`) sends as the user's composer does.
- **agents message each other without typing.** `easl tell bob "…"` (or `agent.prompt`) reaches an omp tile running easl's extension out of band: it arrives as a message naming the sender, a half-typed draft and an open question stay put, a working agent is steered (`--when next-turn` waits for the turn to end), and at most 20 wakes per sender per hour. omp's `write agent://bob` reaches easl tiles too. Addresses are `name@board`; a renamed tile keeps its old name. Scripts send with `--from <label>`. Queued messages survive an app restart and are acked only once omp has recorded them. A message whose agent exits, is killed or starts another session before taking it is never lost: it comes back to the sender as "undelivered to bob@…", or lands in the board's history; a killed agent's tile answers `unavailable` until an agent starts there again. Agents without an integration, and the composer, still type. (Schema: `agent.inbox`, `agent.prompt` `when`/`from`/`delivery`, the `ambiguous` error, history kind `message`.)
- **boards reopen where you left them.** Each board comes back at its zoom and spot on relaunch, kept on your Mac (not in the board file, so shared boards stay yours to look at your way).
- **chrome text size.** View ▸ Increase / Decrease / Reset Chrome Text Size (⌥⌘= / ⌥⌘- / ⌥⌘0) scales the tray and tile title bars to 150%, separate from board zoom and a tile's content zoom.
- **web links open in a browser tile beside where you clicked.** A ⌘-click on a URL in a terminal, a link in an HTML page or a note, a ⌘-click on a URL in code, and `open <url>` or `$BROWSER` run in a terminal tile (the new `view.open_url` call) show the page in a tile beside the source; a tile already showing that address is shown instead of a duplicate. ⌥-click (⌥⌘ in a terminal or code) sends the URL to your default browser; `/usr/bin/open` stays the system's.
- **browser tiles behave like a browser.** Sign-in popups keep `window.opener` (a popup opens in a tile beside its page and closes with it), downloads land in ~/Downloads with a progress pill in the address bar, file uploads, `alert`/`confirm`/`prompt`, HTTP logins and client certificates, per-site camera and microphone prompts, location, Find in Page (⌘F), File › Print Page…, fullscreen video, other apps' links (`mailto:`, `zoommtg:`) after asking, named browser profiles (the tile's Profile menu, `props.profile`), Reload When Files Change for local pages (`props.reloadOnChange`), and a user agent that follows your installed Safari.
- **Password managers and other Safari extensions in browser tiles** (macOS 15.4 or later). Add one from easl › Browser Extensions › Add Extension… (an app such as Bitwarden that includes a Safari extension, an `.appex`, or an unpacked folder), see what it asks for, and click its icon in the address bar to unlock and fill. Passkeys aren't supported.
- **an API conformance suite** (`conformance/`): scripted conversations with the socket API, recorded from the app, that replay against any server and print what differs (docs/testing.md).
- **easld** (`easld/`): the Go server that will own boards and the API. It serves the socket API from the same board files and passes 17 of the 19 conformance scenarios, `view.open_url` and `app.metrics` (its own request, event, write and save counters) included; the app doesn't use it yet. It won't start on a home the app or another easld is using, or take over a socket another server answers on, and it leaves alone a board file it can't fully read (one from a newer app) instead of overwriting it.
- **the composer.** The tray is a prompt box: ⌘I from anywhere, ⌘↩ sends. Hyper-clicks drop inline `[n]` tokens where you type, the words after a token are its note, and deleting a token unstages it. Send one prompt to several terminals at once; a blocked agent's question shows in the composer and your text answers it; ↑ recalls what you sent, and drafts survive board switches and restarts. API: `tray.drain` takes the `prompt` an integration is about to submit, so the drain of a prompt sent from the composer takes exactly its own mentions, however the agent rewrote the text (the bundled hooks and extensions pass it).
- **agent write bursts no longer freeze the board.** An agent writing tile after tile used to re-route every arrow on the main thread once per write (a 139-write burst on a 339-object board: 34 s of CPU, the UI frozen for 45 s). The board now routes once the burst ends, off the main thread, while arrows bound to a written tile follow it as it changes.
- **`easl metrics`** (`app.metrics`, View › Performance HUD): what easl's work costs (main-thread busy time and stretches, per-method API cost, events, writes per agent, routings, saves, live tiles, CPU, memory and wakeups), and an `app.log` line naming the cause of any main-thread stretch over 250 ms.
- **⌘J works across boards.** When the board you're on has nothing more that needs you, ⌘J goes on to the next open board that does, brings its tab (or window) forward and lands on the item; after the last board it starts over. Each board's tab title (and its entry in the Window menu) shows how many things need you there, "easl (2)".
- HTML tiles panned or zoomed out of view and back within 30 s no longer reload their page.
- **agents ask you on the board.** `easl ask "…" --option id=label[:why] … --recommend id` posts a question tile: the question, its options with the recommended one marked and why, links to its context, and who asks. Open questions are on ⌘J after blocked agents and counted beside the drawing toolbar; press a number and Return to answer. The answer reaches the asking terminal with its next prompt, or a script waiting with `easl ask --wait` (which also takes the `{question, options, recommended}` JSON an agent already has). Questions can expire (`--expires 30m`), be cancelled (`easl ask cancel`), and be archived once closed (Archive, or Return on the selected tile, then Return). VoiceOver reads the question, its options and the answer, and presses its options and buttons. API: the `question` object type (`QuestionProps`), validated on create and update, and `object.find` by `type` and `status`.
- **easld serves Mac clients** (schema change: `client.attach`, `text.measure`, `approximate`): a Mac client attaches and serves what needs the app (view.get, view.render, view.snapshot, agent.prompt, agent.read's live modes, object.reload, exact text measurement); easld forwards those calls and answers `unavailable` with no client attached. A client on a newer easl works with an older easld; an older client is refused and told to update. Notes and text shapes are measured from a checked-in glyph table when no client is attached, marked `approximate: true`. easld now passes 23 of the 24 conformance scenarios.
- **File › Open Remote…** lists your tailnet's online Macs and the hosts you opened before (or any ssh host you type), connects to the chosen one's easl over ssh (by its tailnet DNS name, not the name shown, so renamed and namesake Macs reach the right machine), and lists its boards with their root, open state and agent count. An unreachable Mac shows as offline; one without easl running offers to start the installed app (never a development instance). Back and Cancel end the ssh behind them, Retry asks again where it failed, and quitting ends every ssh relay before easl exits (`nc -N` on Linux hosts whose `nc` has it). Picking a board opens it as a remote board (client mode, above). Only the hosts are remembered.

## 0.1.0

easl is a native Mac app: one infinite board where your agents run in real terminals beside your code, a browser, html pages and diagrams.

- **real terminals.** Claude Code, Codex and any CLI agent run unmodified, rendered by libghostty with your Ghostty config.
- **your code, with your language server.** Hover, definitions, references, a git gutter against your branch, and live call graphs.
- **a browser your agents drive**, with the page's errors on the tile.
- **html pages and diagrams** your agents build beside their terminals.
- **reference anything in the next prompt.** Hyper-click a line of code, a DOM element, a note paragraph or a command's output.
- **agents keep running when you quit.** Terminals live in zmx sessions, so quitting or rebuilding easl leaves them working.
- **works with** Claude Code, Codex, opencode and Gemini CLI (before 0.60) with no setup, and omp with one symlink.

Requires macOS 14 or later on Apple silicon.
