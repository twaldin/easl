use super::code_nav::Listing;
use super::lifecycle::{self, Folder};
use super::{Availability, LIST_ROW, Viewer, chrome_heading, field, list_row, modal, no_rows, short_line};
use crate::answering::Pasted;
use crate::clipboard;
use crate::palette::{MUTED, rgb};
use crate::text_input::{Commit, Composition, Edit, Key, LINE, TextInput, Waiting};
use easl_desktop::{Answers, BoardTarget, HostBoards, OpenBoard};
use gpui::{
    Context, Div, Keystroke, MouseButton, MouseDownEvent, ScrollHandle, Task, Window, div,
    prelude::*, px, };
use std::ops::Range;
use std::path::Path;

pub(super) enum List {
    Loading,
    Ready(HostBoards),
    Failed(String),
    Folder(Folder),
    Code(Listing),
}

/// A row of the board list, where the open boards come before the closed ones.
#[derive(Clone, Copy)]
struct Entry<'a> {
    id: &'a str,
    title: &'a str,
    objects: Option<u64>,
    state: State<'a>,
}

#[derive(Clone, Copy)]
enum State<'a> {
    Open(&'a OpenBoard),
    /// Closed on the host, which listed this root for it.
    Closed(&'a str),
}

fn entry(boards: &HostBoards, index: usize) -> Entry<'_> {
    match boards.open.get(index) {
        Some(board) => Entry { id: &board.id, title: &board.title, objects: board.objects, state: State::Open(board) },
        None => {
            let board = &boards.closed[index - boards.open.len()];
            Entry { id: &board.id, title: &board.title, objects: board.objects, state: State::Closed(&board.root) }
        }
    }
}

fn entries(boards: &HostBoards) -> impl Iterator<Item = Entry<'_>> {
    (0..boards.open.len() + boards.closed.len()).map(|index| entry(boards, index))
}

/// What choosing a row of the board list does.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    /// The board already shows.
    Stay,
    Switch(OpenBoard),
    /// Has the host open the board at this root, its own spelling of it.
    Open(String),
}

pub(super) struct Switcher {
    list: List,
    filter: TextInput,
    /// The pastes that wait for the clipboard to land in the filter, and the Cuts that wait to hear
    /// whether it took their text.
    waiting: Waiting<TextInput>,
    /// What an input method composes in the filter, which goes into it only once it commits.
    composition: Composition,
    /// The stretch of typing that a read of the clipboard for its pastes is for.
    session: u64,
    matches: Vec<usize>,
    cursor: usize,
    /// The filter changed since the switcher opened, or a paste into it landed: the cursor starts
    /// on the first row that matches, whether the list came before the edit or after it, not on
    /// the active board's.
    edited: bool,
    /// Enter is waiting for the list or a clipboard edit before choosing a matching row.
    choosing: bool,
    scroll: ScrollHandle,
    _load: Task<()>,
}

/// The switcher closed: a read of the clipboard that waits for its paste stops.
impl Drop for Switcher {
    fn drop(&mut self) {
        clipboard::abandon(self.session);
    }
}

/// What a key does in the switcher beyond what it changes there.
#[derive(Debug, PartialEq, Eq)]
enum SwitcherKey {
    Changed,
    /// A key that types: the platform commits its text to [`Viewer::switcher_text`], a dead key's
    /// only once the next key composes a character with it.
    Input,
    Close,
    /// Enter, which chooses the cursor's row ([`Switcher::choose`]).
    Choose,
    /// Copy: this text goes on the clipboard.
    Copy(String),
    /// Cut: this text goes on the clipboard, or else back to the filter where it waits as this
    /// paste ([`Switcher::paste`]).
    Cut(String, u64),
    /// Ctrl+V or Cmd+V, which reads the clipboard for this paste.
    Paste(u64),
}


impl Switcher {
    pub(super) fn fail_loading(&mut self, error: String) {
        if matches!(self.list, List::Loading) {
            self.list = List::Failed(error);
            self.choosing = false;
        }
    }

    fn refilter(&mut self, active: Option<&str>) {
        self.matches.clear();
        self.cursor = 0;
        if let List::Ready(boards) = &self.list {
            let filter = self.filter.text().to_lowercase();
            for (index, board) in entries(boards).enumerate() {
                if filter.is_empty()
                    || board.title.to_lowercase().contains(&filter)
                    || board.id.to_lowercase().contains(&filter)
                {
                    if active == Some(board.id) {
                        self.cursor = self.matches.len();
                    }
                    self.matches.push(index);
                }
            }
            if !self.matches.is_empty() {
                self.scroll.scroll_to_item(self.cursor);
            }
        }
        if let List::Folder(Folder::Open(roots)) = &self.list
            && self.filter.text().is_empty()
        {
            self.matches.extend(0..roots.len());
        }
        if let List::Code(listing) = &mut self.list {
            self.matches = listing.filter(self.filter.text());
            listing.reveal(self.cursor);
        }
    }

    /// The filter changed, or a paste into it landed: the rows that match it, the cursor on the
    /// first.
    fn filter_edited(&mut self) {
        self.edited = true;
        self.refilter(None);
    }

    /// The list came: the rows that match the filter, the cursor on `active`'s, the board shown,
    /// unless the filter was edited ([`Self::filter_edited`]).
    fn listed(&mut self, list: List, active: Option<&str>) -> Option<usize> {
        self.list = list;
        self.refilter(active.filter(|_| !self.edited));
        self.chosen()
    }

    fn board(&self, row: usize) -> Option<Entry<'_>> {
        let List::Ready(boards) = &self.list else {
            return None;
        };
        self.matches.get(row).map(|&index| entry(boards, index))
    }

    /// A closed board opens even if it is the `active` one, which then shows what it last held.
    fn choice(&self, row: usize, active: Option<&str>) -> Option<Choice> {
        let board = self.board(row)?;
        Some(match board.state {
            State::Closed(root) => Choice::Open(root.to_owned()),
            State::Open(_) if active == Some(board.id) => Choice::Stay,
            State::Open(open) => Choice::Switch(open.clone()),
        })
    }

    pub(super) fn code(&self) -> Option<&Listing> {
        if let List::Code(listing) = &self.list { Some(listing) } else { None }
    }

    pub(super) fn cursor(&self) -> usize {
        self.cursor
    }

    fn step(&mut self, previous: bool) {
        let count = self.matches.len();
        if count != 0 {
            self.cursor = (self.cursor + if previous { count - 1 } else { 1 }) % count;
            if let List::Code(listing) = &self.list {
                listing.reveal(self.cursor);
            } else {
                self.scroll.scroll_to_item(self.cursor);
            }
        }
    }

    /// What is typed.
    pub(super) fn filter(&self) -> &TextInput {
        &self.filter
    }

    /// What an input method composes in the filter.
    pub(super) fn composition(&self) -> &Composition {
        &self.composition
    }

    /// Text the platform commits, over `range` of the filter as it shows, with what an input
    /// method composes, in UTF-16 units, if it names one, or else over what it composed, or what
    /// the filter selects ([`Composition::commit`]). Typing takes back an Enter that waits for the
    /// filter; a commit that types nothing, as an input method's cancelling does, leaves it.
    /// Returns whether what shows changed.
    fn type_text(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        let commit = self.composition.commit(&self.filter, range, text);
        self.take(commit)
    }

    fn take(&mut self, commit: Commit) -> bool {
        let Commit::Type(at, text) = commit else {
            return commit == Commit::Kept(true);
        };
        self.choosing = false;
        self.waiting.type_text(&mut self.filter, at, &text);
        self.filter_edited();
        true
    }

    /// What an input method composes now in the filter ([`Composition::mark`]), as AppKit counts
    /// the range it names on macOS. Composing takes back an Enter that waits for the filter, as
    /// typing does. Returns whether what shows changed.
    fn compose(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) -> bool {
        let relative = cfg!(target_os = "macos");
        let changed = self
            .composition
            .mark(&self.filter, range, text, selected, relative);
        if changed && !self.composition.is_empty() {
            self.choosing = false;
        }
        changed
    }

    /// The input method stopped composing: what it composed stays if `accept`, as AppKit's
    /// `unmarkText` has it, or else goes. Returns whether what shows changed.
    fn uncompose(&mut self, accept: bool) -> bool {
        if !accept {
            return self.composition.unmark();
        }
        let commit = self.composition.accept(&self.filter);
        self.take(commit)
    }

    /// The clipboard answered paste `id` with `pasted`, the first line of what it holds, or with
    /// nothing; or it refused the text of Cut `id`, `pasted`, or took it. What an input method
    /// composes stays in place of what it replaces. Returns whether what shows changed: the
    /// filter, which the switcher filters by anew, or only where what is composed shows in it.
    fn paste(&mut self, id: u64, pasted: Option<String>) -> bool {
        let mut keep = self.composition.held();
        let changed = self
            .waiting
            .came(&mut self.filter, id, pasted, keep.as_mut_slice())
            .is_some_and(|heard| heard.changed);
        let moved = self.composition.moved(&self.filter, keep);
        if changed {
            self.filter_edited();
        }
        changed || moved
    }

    /// Enter waits for both the list and all pending clipboard edits to the filter.
    fn choose(&mut self) -> Option<usize> {
        self.choosing = true;
        self.chosen()
    }

    fn chosen(&mut self) -> Option<usize> {
        if !self.choosing || matches!(self.list, List::Loading) || !self.waiting.is_empty() {
            return None;
        }
        self.choosing = false;
        Some(self.cursor)
    }

    /// What `stroke` does in the switcher, if it is the switcher's: it moves the cursor, or closes
    /// the switcher or chooses the cursor's row ([`Self::choose`]), or it edits the filter, or it
    /// types. With an empty filter that no paste waits to land in, `k` and `j` move too, unless
    /// they type another character, as AltGr does on X11. Any key but Enter takes back an Enter
    /// that waits for the filter.
    fn key(&mut self, stroke: &Keystroke) -> Option<SwitcherKey> {
        let mods = stroke.modifiers;
        let key = stroke.key.as_str();
        let (list, plain) = (!mods.control && !mods.platform, !mods.alt && !mods.shift);
        if !(key == "enter" && list && plain) {
            self.choosing = false;
        }
        match key {
            "p" | "n" if mods.control && !mods.platform && plain => self.step(key == "p"),
            "up" | "down" if list && plain => self.step(key == "up"),
            "k" | "j"
                if !matches!(self.list, List::Folder(_) | List::Code(_))
                    && list
                    && plain
                    && self.filter.len() == 0
                    && self.composition.is_empty()
                    && !self.waiting.pasting()
                    && stroke.key_char.as_deref().is_none_or(|text| text == key) =>
            {
                self.step(key == "k")
            }
            "escape" if list && plain => return Some(SwitcherKey::Close),
            "enter" if list && plain => {
                self.composition.unmark();
                return Some(SwitcherKey::Choose);
            }
            _ => {
                let edit = match self.filter.key(stroke) {
                    Some(Key::Edit(edit)) => {
                        // A key that moves ends what an input method composes, which stays out of
                        // the filter; one that erases ends it alone.
                        if self.composition.unmark() && matches!(edit, Edit::Erase(_)) {
                            return Some(SwitcherKey::Changed);
                        }
                        if !self.waiting.edit(&mut self.filter, edit) {
                            return Some(SwitcherKey::Changed);
                        }
                        SwitcherKey::Changed
                    }
                    Some(Key::Kept) => return Some(SwitcherKey::Changed),
                    // What it replaces goes at once.
                    Some(Key::Paste) => {
                        // What an input method composes goes first: its place would not follow.
                        self.composition.unmark();
                        let replaces = !self.filter.selection().is_empty();
                        let id = self.waiting.paste(&mut self.filter);
                        if !replaces {
                            return Some(SwitcherKey::Paste(id));
                        }
                        SwitcherKey::Paste(id)
                    }
                    Some(Key::Copy) => {
                        return Some(SwitcherKey::Copy(self.filter.selected().into()));
                    }
                    Some(Key::Cut) => {
                        self.composition.unmark();
                        let cut = self.filter.selected().into();
                        SwitcherKey::Cut(cut, self.waiting.cut(&mut self.filter))
                    }
                    None if list => {
                        stroke
                            .key_char
                            .as_deref()
                            .filter(|text| !text.chars().any(char::is_control))?;
                        return Some(SwitcherKey::Input);
                    }
                    None => return None,
                };
                self.filter_edited();
                return Some(edit);
            }
        }
        Some(SwitcherKey::Changed)
    }

    pub(super) fn render(&self, viewer: &Viewer, cx: &Context<Viewer>) -> Div {
        let chrome = viewer.chrome_text();
        let empty = |message| no_rows(message).text_size(chrome.px(13.));
        let active = viewer.active_board();
        let rows = match &self.list {
            List::Folder(folder) => {
                return folder.render(
                    &self.filter,
                    &self.composition,
                    self.cursor,
                    &self.scroll,
                    chrome,
                    cx,
                );
            }
            List::Code(listing) => {
                return listing.render(&self.filter, &self.composition, chrome, cx);
            }
            List::Loading => vec![empty("Listing boards…".into())],
            List::Failed(error) => vec![empty(format!("Could not list boards: {error}"))],
            List::Ready(boards) if entries(boards).next().is_none() => vec![empty("No open boards".into())],
            List::Ready(_) if self.matches.is_empty() => vec![empty("No matching boards".into())],
            List::Ready(boards) => self
                .matches
                .iter()
                .enumerate()
                .map(|(row, &index)| {
                    let board = entry(boards, index);
                    let closed = matches!(board.state, State::Closed(_));
                    let current = !closed && active == Some(board.id);
                    let twin = entries(boards).any(|other| other.id != board.id && other.title == board.title);
                    // What tells two boards of one name apart: a closed one's folder, else its ID.
                    let apart = twin.then_some(match board.state {
                        State::Closed(root) => root,
                        State::Open(_) => board.id,
                    });
                    let note = |text: String| div().flex_none().text_size(chrome.px(11.)).child(text);
                    list_row(row == self.cursor)
                        .h(chrome.px(LIST_ROW))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(chrome.px(13.))
                                        .child(short_line(board.title)),
                                )
                                .children(apart.map(|apart| {
                                    div()
                                        .truncate()
                                        .text_size(chrome.px(11.))
                                        .text_color(rgb(MUTED))
                                        .child(short_line(apart))
                                })),
                        )
                        .children(board.objects.map(|count| note(format!("{count} objects")).text_color(rgb(MUTED))))
                        .children(closed.then(|| note("Not open".into()).text_color(rgb(MUTED))))
                        .children(current.then(|| note("Active".into())))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |viewer, event: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if event.click_count == 1 {
                                    viewer.choose_board(row, cx);
                                    // The second press may now hit the canvas instead of the row.
                                    viewer.overlay_click = viewer.switcher.is_none();
                                }
                            }),
                        )
                })
                .collect::<Vec<_>>(),
        };
        let closed = matches!(&self.list, List::Ready(boards) if !boards.closed.is_empty());
        let panel = div()
            .max_w(chrome.px(480.))
            .text_size(chrome.px(15.))
            .child(chrome_heading(if closed { "Boards" } else { "Open Boards" }, chrome))
            .child(field(
                &self.filter,
                self.composition.composing(),
                "Find a board",
                chrome,
                cx,
            ))
            .child(
                div()
                    .id("open-boards")
                    .min_h_0()
                    .max_h(px(336.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows),
            )
            .children(
                viewer
                    .connection
                    .local()
                    .then(|| lifecycle::actions(viewer.can_close(), chrome, cx)),
            );
        modal(panel, 56., cx, |viewer| viewer.switcher = None)
    }
}

impl Viewer {
    pub(super) fn active_board(&self) -> Option<&str> {
        match &self.target {
            BoardTarget::Discover | BoardTarget::HostOnly => None,
            BoardTarget::Explicit(id) => Some(id),
            BoardTarget::Listed(board) => Some(&board.id),
        }
    }

    pub(super) fn board_title(&self) -> &str {
        if let BoardTarget::Listed(board) = &self.target {
            return &board.title;
        }
        self.scene
            .as_ref()
            .map(|scene| {
                Path::new(&scene.root)
                    .file_name()
                    .and_then(|part| part.to_str())
                    .unwrap_or(&scene.board)
            })
            .or_else(|| self.active_board())
            .unwrap_or("Boards")
    }

    pub(super) fn open_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.is_none()
            || matches!(self.availability, Availability::Switching)
            || self.switcher.is_some()
        {
            return;
        }
        if self.host.is_none() {
            self.connect(window, cx);
        }
        let Some(host) = self.host.clone() else {
            return;
        };
        // A click can reach the pill from the composer. It releases the keys but does not send.
        self.leave_tile(window, cx);
        self.space_down = false;
        self.drag = None;
        self.overlay_click = false;
        self.show_switcher(
            List::Loading,
            cx.spawn(async move |this, cx| {
                let listed = host.boards().await;
                let _ = this.update(cx, |viewer, cx| {
                    let active = viewer.active_board().map(str::to_owned);
                    if let Some(switcher) = &mut viewer.switcher
                        && matches!(switcher.list, List::Loading)
                    {
                        let list = match listed {
                            Ok(mut boards) => {
                                // Here Open Board opens folders, and the list stays the open ones.
                                if viewer.connection.local() {
                                    boards.closed.clear();
                                }
                                List::Ready(boards)
                            }
                            Err(error) => List::Failed(error.to_string()),
                        };
                        if let Some(row) = switcher.listed(list, active.as_deref()) {
                            viewer.choose_board(row, cx);
                        }
                        cx.notify();
                    }
                });
            }),
            cx,
        );
    }

    pub(super) fn folder_switcher(&mut self, folder: Folder, cx: &mut Context<Self>) {
        let load = if matches!(folder, Folder::Open(_)) {
            let roots = self.connection.recent_roots();
            cx.spawn(async move |this, cx| {
                let roots = roots.await;
                let _ = this.update(cx, |viewer, cx| {
                    if let Some(sheet) = &mut viewer.switcher
                        && let List::Folder(Folder::Open(recent)) = &mut sheet.list
                    {
                        *recent = roots;
                        sheet.refilter(None);
                        cx.notify();
                    }
                });
            })
        } else {
            Task::ready(())
        };
        self.show_switcher(List::Folder(folder), load, cx);
    }

    pub(super) fn show_switcher(&mut self, list: List, load: Task<()>, cx: &mut Context<Self>) {
        self.switcher = Some(Switcher {
            list,
            filter: TextInput::new(String::new(), LINE),
            waiting: Waiting::default(),
            composition: Composition::default(),
            session: self.answering.stretch(),
            matches: Vec::new(),
            cursor: 0,
            edited: false,
            choosing: false,
            scroll: ScrollHandle::new(),
            _load: load,
        });
        if let Some(switcher) = &mut self.switcher {
            switcher.refilter(None);
        }
        cx.notify();
    }

    pub(super) fn switcher_key(
        &mut self,
        stroke: &Keystroke,
        held: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(switcher) = &mut self.switcher else {
            return;
        };
        let Some(key) = switcher
            .key(stroke)
            .filter(|key| *key != SwitcherKey::Input)
        else {
            // Not the switcher's, or text, which the platform commits to `switcher_text`.
            return;
        };
        let session = switcher.session;
        // What the switcher takes types nothing besides.
        cx.stop_propagation();
        match key {
            SwitcherKey::Changed | SwitcherKey::Input => {}
            SwitcherKey::Close => self.switcher = None,
            SwitcherKey::Choose => {
                if !held {
                    if let Some(row) = switcher.choose() {
                        self.choose_board(row, cx);
                    } else {
                        self.latch_key();
                    }
                }
                return;
            }
            SwitcherKey::Copy(text) => clipboard::write(cx, text).detach(),
            SwitcherKey::Cut(text, id) => {
                Self::cut(window, cx, text, move |viewer, back, _, cx| {
                    let landed = viewer.switcher.as_mut().is_some_and(|switcher| {
                        switcher.session == session && switcher.paste(id, back)
                    });
                    let chose = viewer.switcher_settled(session, cx);
                    landed || chose
                })
            }
            SwitcherKey::Paste(id) => self.paste_filter(session, id, cx),
        }
        cx.notify();
    }

    /// Ctrl+V in the switcher: what the clipboard holds lands in the filter once it is read, if
    /// the switcher is still open.
    fn paste_filter(&self, session: u64, id: u64, cx: &mut Context<Self>) {
        let pasted = clipboard::text(cx, session, id);
        cx.spawn(async move |this, cx| {
            let pasted = pasted.await.map(Pasted::into_line);
            let _ = this.update(cx, |viewer, cx| {
                let landed = viewer.switcher.as_mut().is_some_and(|switcher| {
                    switcher.session == session && switcher.paste(id, pasted)
                });
                if viewer.switcher_settled(session, cx) || landed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// What waited to land in the filter of the switcher of the stretch of typing `session`
    /// landed, or never will: an Enter that waited for it chooses the cursor's row now, of what
    /// matches. Returns whether it did.
    fn switcher_settled(&mut self, session: u64, cx: &mut Context<Self>) -> bool {
        let Some(row) = self
            .switcher
            .as_mut()
            .filter(|switcher| switcher.session == session)
            .and_then(Switcher::chosen)
        else {
            return false;
        };
        self.choose_board(row, cx);
        true
    }

    /// Text the platform commits while the switcher has the keys: what a key typed, AltGr's
    /// character and the one a dead key composes with the next key among them, or an input
    /// method's, over `range` of the filter as it shows in UTF-16 units if it names one
    /// ([`Switcher::type_text`]). Returns whether what shows changed.
    pub(super) fn switcher_text(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        self.switcher
            .as_mut()
            .is_some_and(|switcher| switcher.type_text(range, text))
    }

    /// What an input method composes while the switcher has the keys ([`Switcher::compose`]).
    /// Returns whether what shows changed.
    pub(super) fn switcher_compose(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) -> bool {
        self.switcher
            .as_mut()
            .is_some_and(|switcher| switcher.compose(range, text, selected))
    }

    /// The input method stopped composing in the switcher's filter: what it composed stays if
    /// `accept`, or else goes. Returns whether what shows changed.
    pub(super) fn switcher_uncompose(&mut self, accept: bool) -> bool {
        self.switcher
            .as_mut()
            .is_some_and(|switcher| switcher.uncompose(accept))
    }

    pub(super) fn submit_folder(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        let Some(switcher) = &mut self.switcher else {
            return;
        };
        if !switcher.waiting.is_empty() {
            switcher.choosing = true;
            return;
        }
        let List::Folder(folder) = &switcher.list else {
            return;
        };
        let Some(root) = folder.root(switcher.filter.text(), row.unwrap_or(switcher.cursor)) else {
            return;
        };
        let create = matches!(folder, Folder::New);
        self.open_root(root, create, cx);
    }

    pub(super) fn choose_board(&mut self, row: usize, cx: &mut Context<Self>) {
        if matches!(
            self.switcher.as_ref().map(|s| &s.list),
            Some(List::Folder(_))
        ) {
            self.submit_folder(Some(row), cx);
            return;
        }
        if let Some((switcher, listing)) = self.switcher.as_ref().and_then(|switcher| Some((switcher, switcher.code()?))) {
            if let Some(&row) = switcher.matches.get(row) {
                listing.choose(row, cx);
                self.switcher = None;
                cx.notify();
            }
            return;
        }
        let choice = self.switcher.as_ref().and_then(|switcher| switcher.choice(row, self.active_board()));
        match choice {
            Some(Choice::Stay) => {
                self.switcher = None;
                cx.notify();
            }
            Some(Choice::Switch(board)) => self.select_board(board, cx),
            Some(Choice::Open(root)) => self.open_root(root, false, cx),
            None => {}
        }
    }

    pub(super) fn select_board(&mut self, board: OpenBoard, cx: &mut Context<Self>) {
        if self.park_stroke_queue() {
            self.clear_active_tab();
            self.target = BoardTarget::Listed(board);
            self.availability = Availability::Switching;
            self.board_tabs.connect_switch = true;
            cx.notify();
            return;
        }
        let Some(answers) = self
            .host
            .as_ref()
            .and_then(|host| host.switch(board.clone()).ok())
        else {
            self.board_error(
                "Could not switch boards",
                "Disconnected. Press Esc, then R to retry.".into(),
            );
            cx.notify();
            return;
        };
        self.switch_board(board, answers);
        cx.notify();
    }

    pub(super) fn switch_board(&mut self, board: OpenBoard, answers: Answers) {
        self.park_board();
        self.clear_active_tab();
        self.board_tabs.retry_succeeded();
        self.answers = Some(answers);
        self.target = BoardTarget::Listed(board);
        self.availability = Availability::Switching;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use easl_desktop::ClosedBoard;

    #[test]
    fn matches_title_and_id_and_moves_within_filtered_rows() {
        let mut switcher = Switcher {
            list: open_only(vec![
                OpenBoard {
                    id: "brd_blue".into(),
                    title: "Notes".into(),
                    root: None,
                    objects: None,
                },
                OpenBoard {
                    id: "brd_red".into(),
                    title: "Blue edits".into(),
                    root: None,
                    objects: Some(3),
                },
                OpenBoard {
                    id: "brd_green".into(),
                    title: "Green".into(),
                    root: None,
                    objects: None,
                },
            ]),
            filter: TextInput::new("BLUE".into(), LINE),
            waiting: Waiting::default(),
            composition: Composition::default(),
            session: 0,
            matches: Vec::new(),
            cursor: 0,
            edited: false,
            choosing: false,
            scroll: ScrollHandle::new(),
            _load: Task::ready(()),
        };
        switcher.refilter(Some("brd_red"));
        assert_eq!(switcher.board(switcher.cursor).unwrap().id, "brd_red");
        switcher.step(false);
        assert_eq!(switcher.board(switcher.cursor).unwrap().id, "brd_blue");
        switcher.step(true);
        assert_eq!(switcher.board(switcher.cursor).unwrap().id, "brd_red");
        switcher.filter.set("BLUE!".into());
        switcher.refilter(None);
        switcher.step(false);
        assert!(switcher.board(switcher.cursor).is_none());
    }

    fn board(id: &str, title: &str) -> OpenBoard {
        OpenBoard {
            id: id.into(),
            title: title.into(),
            root: None,
            objects: None,
        }
    }

    fn open_only(open: Vec<OpenBoard>) -> List {
        List::Ready(HostBoards { open, closed: Vec::new() })
    }

    fn listing(boards: Vec<OpenBoard>) -> Switcher {
        let mut switcher = Switcher {
            list: open_only(boards),
            filter: TextInput::new(String::new(), LINE),
            waiting: Waiting::default(),
            composition: Composition::default(),
            session: 0,
            matches: Vec::new(),
            cursor: 0,
            edited: false,
            choosing: false,
            scroll: ScrollHandle::new(),
            _load: Task::ready(()),
        };
        switcher.refilter(None);
        switcher
    }

    #[test]
    fn closed_boards_follow_the_open_ones_filter_alike_and_open_by_the_hosts_root() {
        let mut switcher = listing(Vec::new());
        switcher.list = List::Loading;
        let closed = |id: &str, title: &str, root: &str| ClosedBoard {
            id: id.into(),
            title: title.into(),
            root: root.into(),
            objects: None,
        };
        let boards = List::Ready(HostBoards {
            open: vec![board("brd_live", "Plans")],
            closed: vec![closed("brd_old", "Notes", "/work/notes"), closed("brd_gone", "Plans 2", "~/plans")],
        });
        assert_eq!(switcher.listed(boards, Some("brd_live")), None);
        assert_eq!(switcher.choice(0, Some("brd_live")), Some(Choice::Stay));
        assert_eq!(switcher.choice(0, None), Some(Choice::Switch(board("brd_live", "Plans"))));
        assert_eq!(switcher.choice(1, Some("brd_live")), Some(Choice::Open("/work/notes".into())));
        // A board that still shows what it held when the host closed it.
        assert_eq!(switcher.choice(1, Some("brd_old")), Some(Choice::Open("/work/notes".into())));
        assert!(switcher.type_text(None, "plans"));
        assert_eq!(switcher.choice(0, None), Some(Choice::Switch(board("brd_live", "Plans"))));
        assert_eq!(switcher.choice(1, None), Some(Choice::Open("~/plans".into())));
        assert_eq!(switcher.choice(2, None), None);
    }

    #[test]
    fn keys_type_into_the_filter_altgr_included_and_k_moves_only_when_typed_alone() {
        let mut switcher = listing(vec![board("brd_a", "Plans"), board("brd_b", "Ĳssel ĸ")]);
        let altgr = |key: &str, text: &str| gpui::KeyDownEvent {
            native_key_code: None,
            keystroke: Keystroke {
                modifiers: gpui::Modifiers {
                    control: true,
                    alt: true,
                    ..Default::default()
                },
                key: key.into(),
                key_char: Some(text.into()),
            },
            is_held: false,
            prefer_character_input: true,
        };
        assert_eq!(
            switcher.key(&Keystroke::parse("j").unwrap()),
            Some(SwitcherKey::Changed)
        );
        assert_eq!(switcher.cursor, 1);
        // AltGr+K types "ĸ" on some layouts. On Windows GPUI reports a Ctrl+Alt chord, which does
        // nothing here, and as a field takes it, a key that types; on X11, a `k` that types "ĸ".
        // Neither moves, though `k` alone would.
        let event = altgr("k", "ĸ");
        assert_eq!(switcher.key(&event.keystroke), None);
        let windows = crate::answering::typed_key(&event);
        let x11 = Keystroke {
            modifiers: Default::default(),
            key: "k".into(),
            key_char: Some("ĸ".into()),
        };
        for stroke in [&*windows, &x11] {
            assert_eq!(switcher.key(stroke), Some(SwitcherKey::Input));
        }
        assert_eq!(switcher.cursor, 1);
        assert!(switcher.type_text(None, "ĸ"));
        assert_eq!(switcher.filter.text(), "ĸ");
        assert_eq!(switcher.board(0).unwrap().id, "brd_b");
        assert!(switcher.board(1).is_none());
        assert_eq!(
            switcher.key(&Keystroke::parse("enter").unwrap()),
            Some(SwitcherKey::Choose)
        );
        assert_eq!(
            switcher.key(&Keystroke::parse("escape").unwrap()),
            Some(SwitcherKey::Close)
        );
    }

    #[test]
    fn the_filter_edits_at_its_caret_and_pastes_its_first_line_over_what_it_selects() {
        let mut switcher = listing(vec![board("brd_a", "Plans"), board("brd_b", "Notes")]);
        assert_eq!(
            switcher.key(&Keystroke::parse("j").unwrap()),
            Some(SwitcherKey::Changed),
            "with an empty filter, j moves"
        );
        assert!(switcher.type_text(None, "note"));
        assert_eq!(switcher.board(0).unwrap().id, "brd_b");
        let mut key = |chord: &'static str| switcher.key(&Keystroke::parse(chord).unwrap());
        assert_eq!(key("left"), Some(SwitcherKey::Changed));
        assert_eq!(key("j"), None, "with text in the filter, j is no move");
        assert_eq!(key("shift-home"), Some(SwitcherKey::Changed));
        assert_eq!(key("ctrl-c"), Some(SwitcherKey::Copy("not".into())));
        let Some(SwitcherKey::Cut(text, cut)) = key("ctrl-x") else {
            panic!("Ctrl+X cuts");
        };
        assert_eq!(text, "not");
        let Some(SwitcherKey::Paste(paste)) = key("ctrl-v") else {
            panic!("Ctrl+V pastes");
        };
        // What the clipboard answers shows at once, with the Cut taken meanwhile: the paste's
        // first line lands where the Cut's text went, and the clipboard taking that text, as the
        // filter showed, changes nothing.
        assert!(switcher.paste(paste, Some("PL\r\nignored".into())));
        assert_eq!(switcher.filter.text(), "PLe");
        assert!(!switcher.paste(cut, None));
        assert_eq!(switcher.filter.text(), "PLe");
        assert!(switcher.board(0).is_none());
    }

    /// `A|B`, Ctrl+V while the clipboard's owner is slow, then `!`: the paste lands where it was
    /// asked for, `AX!B`. A Cut whose text the clipboard does not take comes back where it was cut
    /// from, as though it had been refused at once: Right, then `?`, goes after it; and typing
    /// what is selected goes past it.
    #[test]
    fn a_late_paste_lands_where_it_was_asked_for_and_a_refused_cut_comes_back() {
        let mut switcher = listing(vec![board("brd_a", "Plans")]);
        assert!(switcher.type_text(None, "AB"));
        let key = |switcher: &mut Switcher, chord: &'static str| {
            switcher.key(&Keystroke::parse(chord).unwrap())
        };
        key(&mut switcher, "left");
        let Some(SwitcherKey::Paste(paste)) = key(&mut switcher, "ctrl-v") else {
            panic!("Ctrl+V pastes");
        };
        assert!(switcher.type_text(None, "!"));
        assert!(switcher.paste(paste, Some("X".into())));
        assert_eq!(switcher.filter.text(), "AX!B");
        key(&mut switcher, "shift-left");
        key(&mut switcher, "shift-left");
        let Some(SwitcherKey::Cut(text, cut)) = key(&mut switcher, "ctrl-x") else {
            panic!("Ctrl+X cuts");
        };
        assert_eq!((text.as_str(), switcher.filter.text()), ("X!", "AB"));
        key(&mut switcher, "right");
        assert!(switcher.type_text(None, "?"));
        assert_eq!(switcher.filter.text(), "AB?");
        assert!(
            switcher.paste(cut, Some(text)),
            "the clipboard did not take it"
        );
        assert_eq!(switcher.filter.text(), "AX!?B");
        key(&mut switcher, "shift-left");
        assert!(switcher.type_text(None, "?") && switcher.type_text(None, "."));
        assert_eq!(switcher.filter.text(), "AX!?.B");
        // A Cut's text comes back whole, longer than a paste brings; Cuts made from right to
        // left come back in the order of the text, whichever the clipboard refuses first.
        switcher.filter.set("q".repeat(1400));
        key(&mut switcher, "ctrl-a");
        let Some(SwitcherKey::Cut(text, cut)) = key(&mut switcher, "ctrl-x") else {
            panic!("Ctrl+X cuts");
        };
        assert!(switcher.paste(cut, Some(text)));
        assert_eq!(switcher.filter.len(), 1400);
        for refused in [[0, 1], [1, 0]] {
            switcher.filter.set("abc".into());
            let cuts: Vec<_> = (0..2)
                .map(|_| {
                    key(&mut switcher, "shift-left");
                    match key(&mut switcher, "ctrl-x") {
                        Some(SwitcherKey::Cut(text, cut)) => (text, cut),
                        key => panic!("Ctrl+X did {key:?}"),
                    }
                })
                .collect();
            for index in refused {
                let (text, cut) = cuts[index].clone();
                switcher.paste(cut, Some(text));
            }
            assert_eq!(switcher.filter.text(), "abc", "{refused:?}");
        }
    }

    #[test]
    fn the_filter_types_what_the_platform_commits_for_altgr_and_a_dead_key() {
        for keys in crate::answering::altgr_and_dead_keys() {
            let mut switcher = listing(vec![board("brd_a", "Plans")]);
            for (event, commits) in keys {
                let key = switcher.key(&crate::answering::typed_key(&event));
                // Only a key that the switcher takes goes no further.
                if matches!(key, None | Some(SwitcherKey::Input))
                    && let Some(text) = commits
                {
                    assert!(switcher.type_text(None, text));
                }
            }
            assert_eq!(switcher.filter.text(), "@€ñ");
        }
        // A control character is no text.
        let mut switcher = listing(vec![board("brd_a", "Plans")]);
        assert!(!switcher.type_text(None, "\r"));
        assert_eq!(switcher.filter.text(), "");
    }

    /// Nothing committed over no range, as Windows' Japanese input method commits when it cancels
    /// a composition, deletes nothing: the filter and what it selects stay. Nothing over a range
    /// that the platform names deletes it.
    #[test]
    fn nothing_committed_over_no_range_deletes_nothing() {
        let mut switcher = listing(vec![board("brd_a", "Plans")]);
        assert!(switcher.type_text(None, "plans"));
        for _ in 0..2 {
            switcher.key(&Keystroke::parse("shift-left").unwrap());
        }
        assert!(!switcher.type_text(None, ""));
        assert_eq!(
            (switcher.filter.text(), switcher.filter.selection()),
            ("plans", 3..5)
        );
        assert!(switcher.type_text(Some(3..5), ""));
        assert_eq!(switcher.filter.text(), "pla");
    }

    /// As in Find: `team`, then Ctrl+A and a paste of `notes` that waits, and Enter, which chose
    /// the Team board before the paste matched anew. Enter waits for what lands in the filter,
    /// then chooses from what matches it, Notes; another key takes it back.
    #[test]
    fn enter_waits_for_a_paste_into_the_filter_and_chooses_from_what_it_then_matches() {
        let mut switcher = listing(vec![board("brd_team", "Team"), board("brd_notes", "Notes")]);
        assert!(switcher.type_text(None, "team"));
        let key = |switcher: &mut Switcher, chord: &'static str| {
            switcher.key(&Keystroke::parse(chord).unwrap())
        };
        let paste = |switcher: &mut Switcher| match key(switcher, "ctrl-v") {
            Some(SwitcherKey::Paste(paste)) => paste,
            key => panic!("Ctrl+V did {key:?}"),
        };
        key(&mut switcher, "ctrl-a");
        let notes = paste(&mut switcher);
        assert_eq!(key(&mut switcher, "enter"), Some(SwitcherKey::Choose));
        assert_eq!(switcher.choose(), None, "Enter waits for the paste");
        assert_eq!(switcher.board(switcher.cursor).unwrap().id, "brd_team");
        assert!(switcher.paste(notes, Some("notes".into())));
        let row = switcher
            .chosen()
            .expect("Enter chooses once the paste lands");
        assert_eq!(switcher.board(row).unwrap().id, "brd_notes");
        assert_eq!(switcher.chosen(), None, "it chooses once");
        key(&mut switcher, "ctrl-a");
        let team = paste(&mut switcher);
        key(&mut switcher, "enter");
        assert_eq!(switcher.choose(), None);
        assert!(switcher.type_text(None, "!"));
        assert!(switcher.paste(team, Some("team".into())));
        assert_eq!(switcher.chosen(), None, "typing took Enter back");
    }

    /// As in Find (r10): the filter keeps what an input method composes until it commits, all of
    /// it, over part of it that a commit names, and a commit of nothing over no range, as an input
    /// method's cancelling, leaves an Enter that waits for a paste; typing takes it back.
    #[test]
    fn the_filter_keeps_what_is_composed_and_only_typing_takes_back_a_waiting_enter() {
        let mut switcher = listing(vec![board("brd_team", "Team"), board("brd_notes", "Notes")]);
        assert!(switcher.type_text(None, "ab"));
        assert!(switcher.compose(None, "かな", None));
        assert_eq!(switcher.composition.visible(&switcher.filter), "abかな");
        assert!(switcher.type_text(Some(3..4), "奈"));
        assert_eq!(switcher.filter.text(), "abか奈");
        assert!(switcher.composition.is_empty());

        switcher.key(&Keystroke::parse("ctrl-a").unwrap());
        let Some(SwitcherKey::Paste(paste)) = switcher.key(&Keystroke::parse("ctrl-v").unwrap())
        else {
            panic!("Ctrl+V pastes");
        };
        assert_eq!(switcher.choose(), None, "Enter waits for the paste");
        assert!(!switcher.type_text(None, ""), "a cancel types nothing");
        assert!(switcher.paste(paste, Some("notes".into())));
        let row = switcher.chosen().expect("Enter still waited");
        assert_eq!(switcher.board(row).unwrap().id, "brd_notes");
    }

    #[test]
    fn enter_waits_for_both_the_paste_and_the_list_in_either_order() {
        for paste_first in [true, false] {
            let mut switcher = listing(vec![]);
            switcher.list = List::Loading;
            let Some(SwitcherKey::Paste(paste)) =
                switcher.key(&Keystroke::parse("ctrl-v").unwrap())
            else {
                panic!("Ctrl+V did not request a paste");
            };
            assert_eq!(
                switcher.key(&Keystroke::parse("enter").unwrap()),
                Some(SwitcherKey::Choose)
            );
            assert_eq!(switcher.choose(), None);
            let boards = open_only(vec![board("brd_team", "Team"), board("brd_notes", "Notes")]);
            let row = if paste_first {
                assert!(switcher.paste(paste, Some("notes".into())));
                assert_eq!(switcher.chosen(), None, "the list still has no rows");
                switcher.listed(boards, None)
            } else {
                assert_eq!(
                    switcher.listed(boards, None),
                    None,
                    "the filter still waits"
                );
                assert!(switcher.paste(paste, Some("notes".into())));
                switcher.chosen()
            };
            assert_eq!(switcher.board(row.unwrap()).unwrap().id, "brd_notes");
            assert_eq!(switcher.chosen(), None);
        }
    }

    /// As the review found it: two boards match what is pasted into the filter, and the second
    /// is the active one. Enter waits for the paste and the list: with the list first, it chose
    /// the first match; with the paste first, the cursor went to the active board, and Enter
    /// closed the switcher without switching. An edited filter puts the cursor on the first
    /// match, whichever comes first.
    #[test]
    fn an_edited_filter_starts_on_the_first_match_whether_the_list_comes_first_or_last() {
        for paste_first in [true, false] {
            let mut switcher = listing(vec![]);
            switcher.list = List::Loading;
            let Some(SwitcherKey::Paste(paste)) =
                switcher.key(&Keystroke::parse("ctrl-v").unwrap())
            else {
                panic!("Ctrl+V did not request a paste");
            };
            switcher.key(&Keystroke::parse("enter").unwrap());
            assert_eq!(switcher.choose(), None);
            let boards = open_only(vec![
                board("brd_plans_a", "Plans A"),
                board("brd_plans_b", "Plans B"),
                board("brd_notes", "Notes"),
            ]);
            let active = Some("brd_plans_b");
            let row = if paste_first {
                assert!(switcher.paste(paste, Some("plans".into())));
                switcher.listed(boards, active)
            } else {
                assert_eq!(switcher.listed(boards, active), None);
                assert!(switcher.paste(paste, Some("plans".into())));
                switcher.chosen()
            };
            let row = row.expect("Enter chooses once both are in");
            assert_eq!(
                switcher.board(row).unwrap().id,
                "brd_plans_a",
                "paste first: {paste_first}"
            );
        }
        // An untouched filter starts on the active board.
        let mut switcher = listing(vec![]);
        switcher.list = List::Loading;
        let boards = open_only(vec![board("brd_a", "A"), board("brd_b", "B")]);
        assert_eq!(switcher.listed(boards, Some("brd_b")), None);
        assert_eq!(switcher.board(switcher.cursor).unwrap().id, "brd_b");
    }

    /// As the review found it: `pro` pasted into an empty filter while the clipboard's owner was
    /// slow, then `j` or `k`, which moved the cursor, so the filter came to hold `pro` alone. While
    /// a paste waits to land in the filter, `j` and `k` type, after what the paste brings.
    #[test]
    fn j_and_k_type_after_a_paste_that_waits_to_land_in_an_empty_filter() {
        for key in ["j", "k"] {
            let mut switcher = listing(vec![board("brd_a", "Plans"), board("brd_b", "Notes")]);
            let Some(SwitcherKey::Paste(paste)) =
                switcher.key(&Keystroke::parse("ctrl-v").unwrap())
            else {
                panic!("Ctrl+V did not request a paste");
            };
            // As X11 reports the key: it types its own letter.
            let typed = Keystroke {
                modifiers: gpui::Modifiers::default(),
                key: key.into(),
                key_char: Some(key.into()),
            };
            assert_eq!(
                switcher.key(&typed),
                Some(SwitcherKey::Input),
                "{key} moved while a paste waited"
            );
            assert_eq!(switcher.cursor, 0);
            assert!(switcher.type_text(None, key));
            assert!(switcher.paste(paste, Some("pro".into())));
            assert_eq!(switcher.filter.text(), format!("pro{key}"));
            // With nothing waiting and the filter empty again, they move.
            switcher.filter.set(String::new());
            switcher.refilter(None);
            assert_eq!(
                switcher.key(&Keystroke::parse("j").unwrap()),
                Some(SwitcherKey::Changed)
            );
            assert_eq!(switcher.cursor, 1);
        }
    }

    /// As the review found it: Ctrl+V into an empty filter, then Ctrl+A and Delete, which erase
    /// what the paste brings, so that it never lands. Nothing waits to land in the filter: `j`
    /// moves, Enter chooses at once, and the paste's late answer changes nothing.
    #[test]
    fn j_moves_once_an_edit_replaces_what_a_paste_into_an_empty_filter_brings() {
        let mut switcher = listing(vec![board("brd_a", "Plans"), board("brd_b", "Notes")]);
        let mut key = |chord: &'static str| switcher.key(&Keystroke::parse(chord).unwrap());
        let Some(SwitcherKey::Paste(paste)) = key("ctrl-v") else {
            panic!("Ctrl+V did not request a paste");
        };
        assert_eq!(key("ctrl-a"), Some(SwitcherKey::Changed));
        assert_eq!(key("delete"), Some(SwitcherKey::Changed));
        // As X11 reports the key: it types its own letter.
        let j = Keystroke {
            modifiers: gpui::Modifiers::default(),
            key: "j".into(),
            key_char: Some("j".into()),
        };
        assert_eq!(switcher.key(&j), Some(SwitcherKey::Changed));
        assert_eq!(switcher.cursor, 1);
        assert_eq!(switcher.choose(), Some(1));
        assert!(!switcher.paste(paste, Some("pro".into())));
        assert_eq!(switcher.filter.text(), "");
    }

    /// As the review found it, with a paste between: `ab` in the filter, Ctrl+V at its end, whose
    /// answer is slow, then Ctrl+A and Ctrl+V over all of it. Answered with text, the second
    /// replaces all that the first could bring, so the first waits no more, though it is never
    /// answered, and Enter chooses from what it brings at once. Answered with nothing, it leaves
    /// `ab` selected, with what the first may still bring: Delete erases all of it, so the first
    /// waits no more, and with nothing in the filter, `j` moves.
    #[test]
    fn a_paste_that_a_later_paste_or_an_edit_replaced_waits_no_more() {
        for pasted in ["notes", ""] {
            let mut switcher = listing(vec![board("brd_a", "Plans"), board("brd_b", "Notes")]);
            assert!(switcher.type_text(None, "ab"));
            let mut key = |chord: &'static str| switcher.key(&Keystroke::parse(chord).unwrap());
            let Some(SwitcherKey::Paste(stalled)) = key("ctrl-v") else {
                panic!("Ctrl+V did not request a paste");
            };
            assert_eq!(key("ctrl-a"), Some(SwitcherKey::Changed));
            let Some(SwitcherKey::Paste(paste)) = key("ctrl-v") else {
                panic!("Ctrl+V did not request a paste");
            };
            switcher.paste(paste, Some(pasted.into()));
            if pasted.is_empty() {
                assert_eq!(switcher.filter.text(), "ab");
                assert!(
                    switcher.waiting.pasting(),
                    "what the first brings would stay selected"
                );
                assert_eq!(
                    switcher.key(&Keystroke::parse("delete").unwrap()),
                    Some(SwitcherKey::Changed)
                );
                assert!(!switcher.waiting.pasting());
                let j = Keystroke {
                    modifiers: gpui::Modifiers::default(),
                    key: "j".into(),
                    key_char: Some("j".into()),
                };
                assert_eq!(switcher.key(&j), Some(SwitcherKey::Changed));
                assert_eq!(switcher.cursor, 1);
            }
            assert!(!switcher.waiting.pasting());
            assert_eq!(switcher.filter.text(), pasted);
            // `Notes`, what the filter matches, or the row `j` moved to.
            let row = switcher.choose().expect("Enter chooses at once");
            assert_eq!(switcher.board(row).unwrap().id, "brd_b");
            assert!(!switcher.paste(stalled, Some("late".into())));
            assert_eq!(switcher.filter.text(), pasted);
        }
    }

    /// As a review of r11 found it: `語語語`, a paste of `語` asked for at its start, then Home,
    /// Right, Right, Shift+End and Delete, which show `語語`, and an input method that composes
    /// `好` over the first of them, a range it names. The paste lands `語` before what is composed
    /// over, which then shows second, `語好`, though the filter and its caret are as they were:
    /// what shows changed, which the switcher says so that it is drawn again.
    #[test]
    fn a_paste_that_moves_only_what_is_composed_says_what_shows_changed() {
        let mut switcher = listing(vec![board("brd_a", "Plans")]);
        assert!(switcher.type_text(None, "語語語"));
        let mut key = |chord: &'static str| switcher.key(&Keystroke::parse(chord).unwrap());
        key("home");
        let Some(SwitcherKey::Paste(paste)) = key("ctrl-v") else {
            panic!("Ctrl+V pastes");
        };
        for chord in ["home", "right", "right", "shift-end", "delete"] {
            key(chord);
        }
        assert_eq!(switcher.filter.text(), "語語");
        assert!(switcher.compose(Some(0..1), "好", None));
        assert_eq!(switcher.composition.visible(&switcher.filter), "好語");
        let caret = switcher.filter.caret();
        assert!(switcher.paste(paste, Some("語".into())));
        assert_eq!(
            (switcher.filter.text(), switcher.filter.caret()),
            ("語語", caret),
            "the filter and its caret are as they were"
        );
        assert_eq!(switcher.composition.visible(&switcher.filter), "語好");
    }
}
