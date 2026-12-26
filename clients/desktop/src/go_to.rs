//! Go to: one field over the board that finds what needs the user, tiles, the other boards, commands, and
//! the files and symbols of the board's folder. Open File is the same field for files alone, and lists a
//! folder while its path is typed.
//!
//! What the board and the app know is there at once. What the host has to be asked for comes later, below
//! that, so that nothing under the cursor moves.

#[path = "file_index.rs"]
mod file_index;

use super::Find;
use super::super::{
    Availability, ChromeTextSize, SavedInput, Selection, Viewer, app_menu, attention::{self, Reason}, board_tabs::BoardKey,
    canvas_edit::CodeCreation, code_nav::{self, Named}, code_search, content_links::{live_code_path, normalized, resolved},
    editable, file_open::{self, CODE}, icons::{self, Icon}, nav_history, popup, short_line, shortcuts_config::Action, style, tile_frame,
};
use crate::palette::{ACCENT, HAIRLINE, HIGHLIGHT, INK, MUTED, rgb, tint};
use crate::text_input::{self, Edit};
use easl_desktop::{
    BoardObject, Camera, CodeHost, CodeLocation, EditAction, Frame, Kind, NoteKind, OpenBoard, Scene, ServerConfig, TransportError,
    note_lines,
};
use file_index::{FileIndex, Hit, Lines, Query};
use gpui::{
    AnyElement, Context, Div, HighlightStyle, MouseButton, MouseDownEvent, ScrollStrategy, SharedString, StyledText, Task, Window,
    div, prelude::*, px, uniform_list,
};
use smol::channel::Sender;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ops::Range,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const WIDTH: f32 = 600.;
const FIELD: f32 = 40.;
const ROW: f32 = 28.;
/// How many rows show at once.
pub(super) const PAGE: usize = 10;
/// How far down the window the field is.
const TOP: f32 = 56.;
/// The most files and symbols listed for what is typed.
const FILES: usize = 50;
/// The most files listed when none has what is typed in one piece, so that symbols show below them.
const LOOSE: usize = 5;
/// The most entries of one folder.
const ENTRIES: usize = 2000;
const RECENT: usize = 5;
/// The most commands listed among other things. `>` lists them all.
const COMMANDS: usize = 4;
/// How long a frame waits for the files that match, so that they come with the letter just typed.
const SOON: Duration = Duration::from_millis(8);
/// How long the host has to list the files, and one folder.
const LISTING: Duration = Duration::from_secs(60);
const FOLDER: Duration = Duration::from_secs(15);
/// A list of files this new is not asked for again.
const FRESH: Duration = Duration::from_secs(2);
/// How long the typing rests before the project is searched for a symbol.
const REST: Duration = Duration::from_millis(250);
/// How many files say what the project is written in.
const SAMPLE: usize = 20_000;

/// Writes out the files of the folder `$1`, each ended by a NUL: those that git has, a `/`, then those it
/// neither has nor ignores. Outside a repository, all but hidden ones and what packages bring along.
const LIST: &str = r#"cd -- "$1" || exit 3
export GIT_OPTIONAL_LOCKS=0 GIT_TERMINAL_PROMPT=0 GIT_NO_LAZY_FETCH=1
if git rev-parse --git-dir >/dev/null 2>&1; then
  git -c core.fsmonitor=false ls-files -z
  printf '/\0'
  exec git -c core.fsmonitor=false ls-files -z --others --exclude-standard
fi
exec find . -name '.?*' -prune -o -name node_modules -prune -o -type f -print0"#;

/// Writes out the path of the folder `$2`, as it is spelled from the folder `$1`, and what is in it, each
/// ended by a NUL, folders after a `/`.
const READ: &str = r#"cd -- "$1" || exit 3
case $2 in '~') to=$HOME ;; '~/'*) to=$HOME/${2#'~/'} ;; *) to=$2 ;; esac
cd -- "$to" || exit 3
printf '%s\0' "$PWD"
for name in * .*; do
  if [ -d "$name" ]; then printf '%s/\0' "$name"; elif [ -f "$name" ]; then printf '%s\0' "$name"; fi
done"#;

/// Where a row leads.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::viewer) enum Target {
    /// All of the board.
    Fit,
    Tile(String),
    /// A note, from this byte of its Markdown on.
    Heading(String, usize),
    /// What needs the user on another board.
    Needs(BoardKey, String),
    Board(BoardKey),
    /// A board that is open on the host, but not in this window.
    Listed(OpenBoard),
    Command(Action),
    /// A path on the host, from the board's folder if it is in there.
    File(String, Option<Lines>),
    /// A folder as the field spells it, to list next.
    Folder(String),
}

#[derive(Clone)]
pub(super) struct Row {
    target: Target,
    mark: (Icon, u32),
    needs: Option<Reason>,
    title: SharedString,
    detail: SharedString,
    kind: SharedString,
    /// The bytes of the title, and of the detail, that match what is typed.
    lit: [Vec<usize>; 2],
}

impl Row {
    fn new(target: Target, icon: Icon, title: impl Into<SharedString>, kind: impl Into<SharedString>) -> Self {
        Self {
            target,
            mark: (icon, MUTED),
            needs: None,
            title: title.into(),
            detail: SharedString::default(),
            kind: kind.into(),
            lit: Default::default(),
        }
    }

    /// The tile of `object`, which `query` found.
    pub(super) fn tile(object: &BoardObject, mark: (Icon, u32), title: String, detail: String, query: &str) -> Self {
        Self {
            mark,
            lit: [held(&title, query), held(&detail, query)],
            detail: detail.into(),
            ..Self::new(Target::Tile(object.id.clone()), mark.0, title, object.kind.name().to_owned())
        }
    }

    /// A file, by its name and then its folder.
    fn file(path: &str, lit: &[usize], lines: Option<&Lines>, kind: &'static str) -> Self {
        let name = path.rfind('/').map_or(0, |slash| slash + 1);
        let at = match lines {
            Some(lines) if lines.start() == lines.end() => format!(":{}", lines.start()),
            Some(lines) => format!(":{}-{}", lines.start(), lines.end()),
            None => String::new(),
        };
        let icon = match file_open::media(path) {
            Some(file_open::Media::Image) => icons::IMAGE,
            Some(file_open::Media::Video) => icons::VIDEO,
            None => icons::CODE,
        };
        let split = lit.partition_point(|&at| at < name);
        let title = if name < path.len() { format!("{}{at}", &path[name..]) } else { path.to_owned() };
        Self {
            detail: path[..name.saturating_sub(1)].to_owned().into(),
            lit: [lit[split..].iter().map(|at| at - name).collect(), lit[..split].to_vec()],
            ..Self::new(Target::File(path.to_owned(), lines.cloned()), icon, title, kind)
        }
    }

    fn draw(&self, current: bool, session: u64, chrome: ChromeTextSize, cx: &Context<Viewer>) -> AnyElement {
        let target = self.target.clone();
        let muted = |size| div().text_size(chrome.px(size)).text_color(rgb(MUTED));
        div()
            .flex()
            .items_center()
            .gap(chrome.px(8.))
            .w_full()
            .h(chrome.px(ROW))
            .px_2()
            .rounded(style::control())
            .cursor_pointer()
            .when(current, |row| row.bg(rgb(HIGHLIGHT)))
            .hover(|row| row.bg(rgb(HIGHLIGHT)))
            .child(self.mark.0.draw(chrome.px(16.), self.mark.1))
            .children(self.needs.map(|reason| {
                div().flex_none().px(chrome.px(6.)).rounded(px(4.)).bg(tint(reason.color(), 0x2e)).text_color(rgb(reason.color()))
                    .text_size(chrome.px(11.)).font_weight(gpui::FontWeight::MEDIUM).child(needs(reason).0)
            }))
            .child(div().min_w_0().truncate().child(marked(&self.title, &self.lit[0])))
            .child(match self.target {
                // The folders next to the file tell files of one name apart.
                Target::File(..) => muted(12.).overflow_hidden().whitespace_nowrap().text_ellipsis_start(),
                _ => muted(12.).truncate(),
            }.flex_1().min_w_0().child(marked(&self.detail, &self.lit[1])))
            .child(muted(11.).flex_none().max_w(chrome.px(160.)).truncate().child(self.kind.clone()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count == 1 {
                        let beside = viewer.find.as_ref().is_some_and(Find::is_go_to) && super::beside(event.modifiers);
                        viewer.choose_destination(session, &target, beside, window, cx);
                        // The second press may now hit the canvas instead of the row.
                        viewer.overlay_click = viewer.find.is_none();
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }
}

/// A row that the board or the app has, whatever is typed.
struct Place {
    row: Row,
    /// What else finds it.
    terms: String,
    /// Listed only once something is typed.
    typed: bool,
}

impl Place {
    fn new(row: Row) -> Self {
        Self { row, terms: String::new(), typed: false }
    }

    /// Its row, and how well it matches `query`: the sooner the better, as Find has it.
    fn matches(&self, query: &str) -> Option<(u8, Row)> {
        if query.is_empty() {
            return (!self.typed).then(|| (0, self.row.clone()));
        }
        let rest = format!("{}\n{}\n{}", self.row.kind, self.row.detail, self.terms);
        let rank = super::rank_query(&self.row.title, &rest, query)?;
        Some((rank, Row { lit: [held(&self.row.title, query), held(&self.row.detail, query)], ..self.row.clone() }))
    }
}

/// The bytes of `text` that hold a word of `query`, in any case.
fn held(text: &str, query: &str) -> Vec<usize> {
    let text = text.to_ascii_lowercase();
    let mut lit: Vec<usize> = query.to_ascii_lowercase().split_whitespace()
        .filter_map(|word| text.find(word).map(|at| at..at + word.len()))
        .flatten()
        .collect();
    lit.sort_unstable();
    lit.dedup();
    lit
}

/// How `query` finds a command: each of its words starts one of the command's. The sooner the better.
fn command_rank(label: &str, query: &str) -> Option<u8> {
    let (label, query) = (label.to_lowercase(), query.to_lowercase());
    let starts = |word: &str| label.split_whitespace().any(|own| own.starts_with(word));
    query.split_whitespace().all(starts).then(|| u8::from(!label.starts_with(&query)))
}

/// A folder on the host.
#[derive(Debug, PartialEq, Eq)]
struct Folder {
    path: String,
    /// A folder's name ends with a slash. Folders first, both by name.
    entries: Vec<String>,
}

impl Folder {
    fn parse(output: &[u8]) -> Option<Self> {
        let mut parts = output.split(|&byte| byte == 0).map(|part| std::str::from_utf8(part).unwrap_or_default());
        let path = parts.next().filter(|path| path.starts_with('/'))?.to_owned();
        let mut entries: Vec<String> = parts.filter(|name| !matches!(*name, "" | "./" | "../")).map(str::to_owned).collect();
        entries.sort_by_cached_key(|name| (!name.ends_with('/'), name.to_lowercase()));
        entries.truncate(ENTRIES);
        Some(Self { path, entries })
    }

    /// The rows of what is in the folder that the field spells `typed` and that `name` finds.
    fn rows(&self, typed: &str, name: &str, lines: Option<&Lines>, root: &str) -> Vec<Row> {
        let typed = if typed.ends_with('/') { typed.to_owned() } else { format!("{typed}/") };
        let mut found: Vec<(i32, Vec<usize>, &String)> = self.entries.iter()
            .filter(|entry| entry.starts_with('.') == name.starts_with('.'))
            .filter_map(|entry| {
                let (score, lit) = if name.is_empty() { (0, Vec::new()) } else { file_index::matches(entry, name)? };
                Some((score, lit, entry))
            })
            .collect();
        // Those equally good stay in order.
        found.sort_by_key(|(score, ..)| std::cmp::Reverse(*score));
        found.into_iter()
            .map(|(_, lit, entry)| {
                if entry.ends_with('/') {
                    let row = Row::new(Target::Folder(format!("{typed}{entry}")), icons::FOLDER, entry.clone(), "Folder");
                    return Row { lit: [lit, Vec::new()], ..row };
                }
                let path = format!("{}/{entry}", self.path.trim_end_matches('/'));
                let path = path.strip_prefix(root).and_then(|path| path.strip_prefix('/')).unwrap_or(&path);
                Row { lit: [lit, Vec::new()], detail: SharedString::default(), ..Row::file(path, &[], lines, "File") }
            })
            .collect()
    }
}

/// The files of the folder of a board that is open in this window.
#[derive(Default)]
struct Files {
    /// Those that git has, and the others.
    parts: Arc<[Arc<FileIndex>]>,
    /// Which list this is.
    version: u64,
    listed: Option<Instant>,
    listing: Option<Task<()>>,
    /// Whether the host did not give the whole list the last time.
    failed: bool,
}

#[derive(Default)]
pub(in crate::viewer) struct BoardFiles(HashMap<BoardKey, Files>);

/// Reads the list of the files of `root`, in its two parts, and whether it is whole.
async fn list_files(host: CodeHost, root: String, parts: Sender<Arc<FileIndex>>) -> bool {
    let (mut index, mut rest) = (FileIndex::default(), Vec::new());
    let ended = host.stream("list files", LIST, &[&root], LISTING, |read| {
        rest.extend_from_slice(read);
        let Some(end) = rest.iter().rposition(|&byte| byte == 0) else { return };
        let whole: Vec<u8> = rest.drain(..=end).collect();
        let mark = if whole.starts_with(b"/\0") { Some(0) } else { whole.windows(3).position(|bytes| bytes == b"\0/\0").map(|at| at + 1) };
        let Some(mark) = mark else { return index.extend(&whole) };
        index.extend(&whole[..mark]);
        let _ = parts.try_send(Arc::new(std::mem::take(&mut index)));
        index.extend(&whole[mark + 2..]);
    }).await;
    if let Err(error) = &ended {
        eprintln!("list files: {error}");
    }
    let _ = parts.try_send(Arc::new(index));
    ended.is_ok()
}

#[derive(Default)]
pub(super) enum CodeOpening {
    #[default]
    Idle,
    Checking { request: u64, check: CodeCheck },
    Creating { epoch: u64, camera: Camera, selection: Selection, viewport: Frame },
    Unavailable(Option<String>),
    UpgradeHost,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CodeCheck {
    Initial,
    Refresh,
    FindWinner,
}

impl CodeOpening {
    /// What became of the file that is opened, if it is not there yet.
    pub(super) fn says(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Checking { .. } | Self::Creating { .. } => Some("Opening…"),
            Self::Unavailable(reason) => Some(reason.as_deref().unwrap_or("Unavailable")),
            Self::UpgradeHost => Some("Unavailable. Upgrade the host."),
        }
    }
}

/// A file that was chosen.
#[derive(Clone)]
struct Wanted {
    path: String,
    lines: Option<Lines>,
    /// In a tile of its own beside the selected one, also if another shows it.
    beside: bool,
}

/// The files that matched last, for which text and list of files, and what is searched for now.
#[derive(Default)]
struct Hits {
    about: (String, u64),
    list: Vec<Hit>,
    pending: Option<((String, u64), Task<()>)>,
}

/// What the host is asked for, and its answer once it is there.
struct Asked<T> {
    about: String,
    answer: Option<T>,
    _task: Task<()>,
}

pub(super) struct GoTo {
    pub(super) prior: Option<SavedInput>,
    files_only: bool,
    /// Whether the host lists files, and a file can be opened on the board.
    opens: bool,
    reaches: bool,
    root: String,
    /// What the shown board has, what needs the user first, then all the board, groups and tiles.
    places: Vec<Place>,
    recent: Vec<Place>,
    /// What needs the user on the other boards, and those boards.
    elsewhere: [Vec<Place>; 2],
    commands: Vec<Place>,
    /// The code tiles by the files that they show, from the board's folder.
    shown: HashMap<String, String>,
    files: Arc<[Arc<FileIndex>]>,
    version: u64,
    listing: bool,
    /// Whether some files may be missing in the list.
    unlisted: bool,
    /// The files that match, for what is typed and a list of files.
    hits: Hits,
    folders: HashMap<String, Option<Folder>>,
    reading: Option<Asked<()>>,
    symbols: Option<Asked<Result<Vec<Named>, ()>>>,
    rows: Vec<Row>,
    /// Nothing has what is typed in one piece: it may be a symbol.
    bare: bool,
    says: Option<SharedString>,
    /// The cursor is where the user moved it, not at the best match.
    pub(super) moved: bool,
    /// Where the board was before a row under the cursor moved it, and the tile that it shows now.
    before: Option<Camera>,
    previewed: Option<String>,
    pub(super) code: CodeOpening,
    wanted: Option<Wanted>,
    _boards: Option<Task<()>>,
}

impl GoTo {
    pub(super) fn new(prior: Option<SavedInput>, files_only: bool) -> Self {
        Self {
            prior,
            files_only,
            opens: false,
            reaches: false,
            root: String::new(),
            places: Vec::new(),
            recent: Vec::new(),
            elsewhere: Default::default(),
            commands: Vec::new(),
            shown: HashMap::new(),
            files: Arc::default(),
            version: 0,
            listing: false,
            unlisted: false,
            hits: Hits::default(),
            folders: HashMap::new(),
            reading: None,
            symbols: None,
            rows: Vec::new(),
            bare: false,
            says: None,
            moved: false,
            before: None,
            previewed: None,
            code: CodeOpening::Idle,
            wanted: None,
            _boards: None,
        }
    }

    pub(super) fn count(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn target(&self, row: usize) -> Option<&Target> {
        self.rows.get(row).map(|row| &row.target)
    }

    /// The tile on this board that `target` leads to.
    fn tile<'a>(&'a self, target: &'a Target) -> Option<&'a str> {
        match target {
            Target::Tile(id) | Target::Heading(id, _) => Some(id),
            Target::File(path, _) => self.shown.get(path).map(String::as_str),
            _ => None,
        }
    }

    /// The text was edited: the cursor goes back to the best match.
    pub(super) fn typed(&mut self) {
        self.moved = false;
        self.code = CodeOpening::Idle;
        self.wanted = None;
    }

    fn parse<'a>(&self, query: &'a str) -> Query<'a> {
        let query = query.trim();
        if self.files_only && query.is_empty() {
            return Query::Folder { folder: "./", name: "", lines: None };
        }
        Query::parse(query, self.files_only)
    }

    /// The text to look for among the files.
    fn wants_files<'a>(&self, query: &'a str) -> Option<&'a str> {
        match self.parse(query) {
            Query::Text { text, .. } if self.opens && self.reaches && !text.is_empty() => Some(text),
            _ => None,
        }
    }

    fn wants_folder<'a>(&self, query: &'a str) -> Option<&'a str> {
        match self.parse(query) {
            Query::Folder { folder, .. } if self.opens && self.reaches && !self.folders.contains_key(folder) => Some(folder),
            _ => None,
        }
    }

    /// The name to look for among the symbols: one that is asked for as such, or that nothing else has.
    fn wants_symbols<'a>(&self, query: &'a str) -> Option<&'a str> {
        let name = match self.parse(query) {
            Query::Symbol(name) => name,
            Query::Text { text, lines: None } if self.bare && text.chars().nth(1).is_some() && self.settled(text) => text,
            _ => return None,
        };
        (self.opens && self.reaches && code_search::is_name(name)).then_some(name)
    }

    /// Whether the files that match `text` are all there.
    fn settled(&self, text: &str) -> bool {
        !self.reaches || !self.listing && self.hits.about.0 == text && self.hits.about.1 == self.version
    }

    /// Whether what `query` finds may still come.
    pub(super) fn waits(&self, query: &str) -> bool {
        self.opens && self.reaches && match self.parse(query) {
            Query::Text { text: "", .. } | Query::Command(_) => false,
            Query::Text { text, .. } => {
                !self.settled(text) || self.wants_symbols(query).is_some_and(|name| self.symbols_of(name).is_none())
            }
            Query::Folder { folder, .. } => !self.folders.contains_key(folder),
            Query::Symbol(name) => self.symbols_of(name).is_none(),
        }
    }

    fn symbols_of(&self, name: &str) -> Option<&Result<Vec<Named>, ()>> {
        self.symbols.as_ref().filter(|asked| asked.about == name)?.answer.as_ref()
    }

    /// Lists what `query` finds.
    pub(super) fn refilter(&mut self, query: &str) {
        let mut rows = Vec::new();
        let parsed = self.parse(query);
        match &parsed {
            Query::Command(words) => rows.extend(self.command_rows(words)),
            Query::Symbol(name) => rows.extend(self.symbol_rows(name)),
            Query::Folder { folder, name, lines } => {
                if self.files_only && query.trim().is_empty() {
                    rows.extend(self.recent.iter().map(|place| place.row.clone()));
                }
                match self.folders.get(*folder) {
                    Some(Some(read)) => rows.extend(read.rows(folder, name, lines.as_ref(), &self.root)),
                    // Without a list, the path is still one to try.
                    _ if !self.reaches && !name.is_empty() => rows.extend(self.spelled(&format!("{folder}{name}"), lines.as_ref())),
                    _ => {}
                }
            }
            Query::Text { text, lines } => {
                if !self.files_only {
                    let mut places = self.place_rows(query.trim());
                    // The file at that line leads to its tile, not to one whose lines only start with the same digits.
                    places.retain(|row| lines.is_none() || row.kind != Kind::Code.name() && !matches!(row.target, Target::File(..)));
                    rows.append(&mut places);
                    if lines.is_none() && text.chars().nth(1).is_some() {
                        // The place "All content" does the same as Zoom to Fit.
                        let commands = self.command_rows(text).filter(|row| row.target != Target::Command(Action::ZoomFit));
                        rows.extend(commands.take(COMMANDS));
                    }
                }
                let mut files = self.file_rows(text, lines.as_ref(), &rows);
                let small = text.to_lowercase();
                self.bare = !self.files_only && lines.is_none() && rows.is_empty() && files.iter()
                    .all(|row| !matches!(&row.target, Target::File(path, _) if path.to_lowercase().contains(&small)));
                if self.bare && code_search::is_name(text) {
                    files.truncate(LOOSE);
                    files.extend(self.symbol_rows(text));
                }
                rows.append(&mut files);
                let path = self.files_only || lines.is_some() || text.contains(['/', '.']);
                let listed = |path: &str, id: &str| path.contains(text) && rows.iter().any(|row| matches!(&row.target, Target::Tile(tile) if tile == id));
                if path && self.settled(text) && !text.is_empty()
                    && rows.iter().all(|row| !matches!(&row.target, Target::File(path, _) if path.contains(text)))
                    && !self.shown.iter().any(|(path, id)| listed(path, id))
                {
                    rows.extend(self.spelled(text, lines.as_ref()));
                }
            }
        }
        self.says = if self.waits(query) {
            Some(if matches!(parsed, Query::Folder { .. }) { "Reading folder…" }
                else if matches!(&parsed, Query::Text { text, .. } if !self.settled(text)) { "Searching files…" }
                else { "Searching symbols…" }.into())
        } else if !rows.is_empty() {
            None
        } else {
            Some(match &parsed {
                Query::Folder { folder, .. } if matches!(self.folders.get(*folder), Some(None)) => "No such folder",
                Query::Folder { name: "", .. } => "Empty folder",
                _ if query.trim().is_empty() => "Board is empty",
                Query::Text { .. } if self.unlisted => "Could not list the files",
                Query::Symbol(name) | Query::Text { text: name, .. } if self.symbols_of(name).is_some_and(|found| found.is_err()) =>
                    "Could not search the files",
                _ => "No matches",
            }.into())
        };
        self.rows = rows;
    }

    fn place_rows(&self, query: &str) -> Vec<Row> {
        let [needs, boards] = &self.elsewhere;
        let first = self.places.iter().take_while(|place| place.row.needs.is_some()).count();
        let all = self.places[..first].iter().chain(needs).chain(&self.recent).chain(&self.places[first..]).chain(boards);
        let mut found: Vec<((bool, u8), Row)> = all
            .filter_map(|place| {
                let (rank, row) = place.matches(query)?;
                Some(((row.needs.is_none(), rank), row))
            })
            .collect();
        found.sort_by_key(|(rank, _)| *rank);
        found.into_iter().map(|(_, row)| row).collect()
    }

    fn command_rows(&self, query: &str) -> impl Iterator<Item = Row> {
        let mut found: Vec<(u8, Row)> = self.commands.iter()
            .filter_map(|place| {
                let rank = command_rank(&place.row.title, query)?;
                Some((rank, Row { lit: [held(&place.row.title, query), Vec::new()], ..place.row.clone() }))
            })
            .collect();
        found.sort_by_key(|(rank, _)| *rank);
        found.into_iter().map(|(_, row)| row)
    }

    /// The files that `text` finds. Until those of the last letter are there, the ones before it that still
    /// match stay.
    fn file_rows(&self, text: &str, lines: Option<&Lines>, above: &[Row]) -> Vec<Row> {
        if text.is_empty() || !self.opens {
            return Vec::new();
        }
        let mut kept: Vec<(i32, Hit)> = Vec::new();
        let hits = match self.hits.list.as_slice() {
            hits if self.hits.about.0 == text => hits,
            before => {
                kept.extend(before.iter().filter_map(|hit| {
                    let (score, lit) = file_index::matches(&hit.path, text)?;
                    Some((score, Hit { path: hit.path.clone(), lit }))
                }));
                kept.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
                &kept.into_iter().map(|(_, hit)| hit).collect::<Vec<_>>()
            }
        };
        let listed: HashSet<&str> = above.iter()
            .filter_map(|row| if let Target::Tile(id) = &row.target { Some(id.as_str()) } else { None })
            .collect();
        hits.iter()
            // Its tile is there already.
            .filter(|hit| lines.is_some() || self.shown.get(&hit.path).is_none_or(|id| !listed.contains(id.as_str())))
            .map(|hit| Row::file(&hit.path, &hit.lit, lines, "File"))
            .collect()
    }

    fn symbol_rows(&self, name: &str) -> Vec<Row> {
        self.symbols_of(name).into_iter().flatten().flatten()
            .map(|symbol| Row {
                detail: format!("{}:{}", symbol.path, symbol.line).into(),
                lit: [held(&symbol.name, name), Vec::new()],
                ..Row::new(
                    Target::File(symbol.path.clone(), Some(symbol.line..=symbol.line)), icons::SYMBOL, symbol.name.clone(),
                    symbol.kind[..1].to_uppercase() + &symbol.kind[1..],
                )
            })
            .collect()
    }

    /// The file that `text` spells itself, which no list has. The host says whether there is one.
    fn spelled(&self, text: &str, lines: Option<&Lines>) -> Option<Row> {
        (self.opens && text.len() <= 4096 && !text.contains("://") && !text.contains(char::is_control))
            .then(|| Row::file(text, &[], lines, "Open file"))
    }
}

/// How what needs the user is named, and what else finds it.
fn needs(reason: Reason) -> (&'static str, &'static str) {
    match reason {
        Reason::Blocked => ("Blocked", "blocked needs you"),
        Reason::Ask => ("Ask", "question ask needs you"),
        Reason::Marked => ("Marked", "marked needs you attention"),
        Reason::Done => ("Done", "done finished needs you"),
    }
}

/// `url` as one reads it, and the site it is on.
fn address(url: &str) -> (&str, &str) {
    let address = url.split_once("://").map_or(url, |(_, rest)| rest).trim_end_matches('/');
    (address, address.split(['/', '?', '#']).next().unwrap_or(address))
}

/// What a row calls `object`, which shows the file `followed` for its terminal.
pub(super) fn named(object: &BoardObject, followed: Option<&str>) -> String {
    match object.kind {
        Kind::Note => object.own_title().map_or_else(|| "Empty note".into(), short_line),
        Kind::Question => short_line(object.preview().unwrap_or("Question")),
        Kind::Group => object.own_title().map_or_else(|| "Untitled group".into(), short_line),
        Kind::Browser => object.own_title().or_else(|| Some(address(&object.page.as_ref()?.url).0)).map_or_else(|| "Browser".into(), short_line),
        Kind::Shape | Kind::Arrow => object.full_text().map(str::trim_start).filter(|text| !text.is_empty())
            .map_or_else(|| object.kind.name().to_owned(), short_line),
        _ => short_line(&tile_frame::name(object, followed)),
    }
}

impl Viewer {
    pub(in crate::viewer) fn open_go_to(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.open_field(false, window, cx)
    }

    pub(in crate::viewer) fn open_code_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if editable(&self.availability, &self.scene).is_none_or(|scene| scene.closed) {
            self.edits.notice = Some("Board editing is unavailable.".into());
            return false;
        }
        self.open_field(true, window, cx)
    }

    fn open_field(&mut self, files_only: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(find) = &mut self.find
            && let Some(go_to) = &mut find.go_to
        {
            go_to.files_only = files_only;
            go_to.typed();
            find.composition.unmark();
            find.choosing = None;
            find.waiting.edit(&mut find.query, Edit::All);
        } else {
            if self.navigation_takes_text()
                || self.space_down
                || self.drag.is_some()
                || self.terminals.pointer_active()
                || self.browsers.dragging()
                || self.zoom_clamp.is_some()
                || !self.availability.records_navigation()
                || self.scene.as_ref().is_none_or(|scene| scene.closed && !matches!(self.availability, Availability::Captured))
            {
                return false;
            }
            // Go to leads to the board, so the work panel beside it gives the keys back.
            if self.drawer {
                self.set_drawer(false);
            }
            let mut go_to = GoTo::new(self.capture_prior(), files_only);
            go_to.recent = self.recent_places();
            go_to.elsewhere = self.other_boards();
            go_to.commands = self.command_places();
            go_to._boards = self.list_boards(window, cx);
            self.install_find(Find::with(go_to), window, cx);
            self.list_files(window, cx);
        }
        self.refresh_go_to();
        cx.notify();
        true
    }

    /// The boards that are open on the host, but not in this window, once it says so.
    fn list_boards(&self, window: &Window, cx: &mut Context<Self>) -> Option<Task<()>> {
        let host = self.host.clone()?;
        let link = self.live.as_ref()?.link().clone();
        Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(boards) = host.list().await else { return };
            let _ = this.update_in(cx, |viewer, window, cx| {
                let boards = boards.into_iter().filter(|board| !viewer.board_tabs.holds(&link, &board.id))
                    .map(|board| Place::new(Row::new(Target::Listed(board.clone()), icons::BOARD, short_line(&board.title), "Board")));
                if let Some(go_to) = viewer.find.as_mut().and_then(|find| find.go_to.as_mut()) {
                    go_to.elsewhere[1].extend(boards);
                }
                viewer.go_to_heard(window, cx);
            });
        }))
    }

    /// The lines of code that the user went to last, the last one first.
    fn recent_places(&self) -> Vec<Place> {
        let (Some(scene), Some(board)) = (&self.scene, self.board_tabs.active_key()) else { return Vec::new() };
        let mut places: Vec<Place> = Vec::new();
        for (id, line) in self.navigation.landings(board) {
            let Some(path) = scene.object(id).and_then(|object| live_code_path(object, &scene.root)) else { continue };
            let path = inside(&path, &scene.root);
            let lines = line.map(|line| line..=line);
            let target = Target::File(path.clone(), lines.clone());
            if places.len() < RECENT && places.iter().all(|place| place.row.target != target) {
                let row = Row::file(&path, &[], lines.as_ref(), "Recent");
                places.push(Place::new(Row { mark: (icons::RECENT, MUTED), ..row }));
            }
        }
        places
    }

    fn other_boards(&self) -> [Vec<Place>; 2] {
        let (mut needed, mut boards) = (Vec::new(), Vec::new());
        for tab in self.board_tabs.work().filter(|tab| !tab.shown) {
            for item in &**tab.items {
                let icon = match item.reason {
                    Reason::Blocked | Reason::Done => icons::TERMINAL,
                    Reason::Ask => icons::QUESTION,
                    Reason::Marked => icons::PAGE,
                };
                let row = Row::new(
                    Target::Needs(tab.key.clone(), item.id().to_owned()), icon, item.row.title.clone(), short_line(tab.title),
                );
                needed.push(Place {
                    terms: needs(item.reason).1.into(),
                    ..Place::new(Row { needs: Some(item.reason), detail: item.row.detail.clone().unwrap_or_default(), ..row })
                });
            }
            let host = match tab.key.link() {
                easl_desktop::Link::Relay(relay) => relay.ssh_endpoint().map(|(target, _)| target.to_owned()),
                #[cfg(unix)]
                easl_desktop::Link::Socket(_) => None,
            };
            let row = Row::new(Target::Board(tab.key.clone()), icons::BOARD, short_line(tab.title), "Board");
            boards.push(Place::new(Row { detail: host.unwrap_or_default().into(), ..row }));
        }
        [needed, boards]
    }

    fn command_places(&self) -> Vec<Place> {
        app_menu::commands()
            .filter(|&(_, action)| action != Action::GoTo && self.offers(action))
            .map(|(menu, action)| {
                let keys = self.shortcuts.display(action).unwrap_or_default();
                let row = Row::new(Target::Command(action), app_menu::icon(action).unwrap_or(icons::RIGHT), action.label(), keys);
                Place::new(Row { detail: menu.into(), ..row })
            })
            .collect()
    }

    /// Lists what the shown board has now.
    pub(in crate::viewer) fn refresh_go_to(&mut self) {
        let opens = editable(&self.availability, &self.scene).is_some_and(|scene| !scene.closed);
        let reaches = self.desk().is_some();
        let (Some(find), Some(scene)) = (&mut self.find, &self.scene) else { return };
        let Some(go_to) = &mut find.go_to else { return };
        (go_to.opens, go_to.reaches) = (opens, opens && reaches);
        if go_to.root != scene.root {
            go_to.root.clone_from(&scene.root);
        }
        go_to.shown = scene.on_board()
            .filter(|object| object.followed_terminal().is_none() && object.drawable_frame().is_some())
            .filter_map(|object| Some((inside(&live_code_path(object, &scene.root)?, &scene.root), object.id.clone())))
            .collect();
        let items = attention::items(scene);
        let mut listed: Vec<&BoardObject> = scene.objects.iter()
            .filter(|object| !matches!(object.kind, Kind::Shape | Kind::Arrow) && !object.archived() && object.drawable_frame().is_some())
            .collect();
        listed.sort_by(|a, b| {
            (a.kind != Kind::Group).cmp(&(b.kind != Kind::Group))
                .then(a.frame.y.total_cmp(&b.frame.y))
                .then(a.frame.x.total_cmp(&b.frame.x))
        });
        let names: Vec<String> = listed.iter().map(|object| named(object, self.file_titles.title(&self.code, object))).collect();
        let mut count: HashMap<&str, usize> = HashMap::new();
        for name in &names {
            *count.entry(name).or_default() += 1;
        }
        let groups: HashMap<&str, &str> = scene.objects.iter()
            .filter_map(|group| Some((group, group.own_title()?)))
            .flat_map(|(group, title)| group.members().iter().map(move |member| (member.as_str(), title)))
            .collect();
        let (mut first, mut places) = (Vec::new(), Vec::new());
        for (&object, name) in listed.iter().zip(&names) {
            let alone = count[name.as_str()] == 1;
            let mut terms: Vec<&str> = Vec::new();
            let detail = match object.kind {
                Kind::Group => None,
                Kind::Terminal => {
                    terms.extend(object.agent_report.as_ref().and_then(|agent| agent.name.as_deref()));
                    terms.push(object.terminal_notice_name());
                    (!alone).then(|| {
                        Some(object.terminal_notice_name()).filter(|own| own != name)
                            .or(object.preview()).or(object.terminal_cwd())
                    }).flatten().map(short_line)
                }
                Kind::Browser => {
                    let url = object.page.as_ref().map_or("", |page| page.url.as_str());
                    terms.push(url);
                    let (whole, site) = address(url);
                    Some(if alone { site } else { whole }.to_owned())
                }
                Kind::Code => object.body().map(|body| body.lines.iter().map(|line| short_line(line)).collect::<Vec<_>>().join(" · ")),
                Kind::Question => scene.asked(object).and_then(|asked| {
                    Some(if asked.open { asked.asker?.to_owned() } else { "Closed".into() })
                }),
                Kind::Image | Kind::Video => {
                    terms.extend(object.media_path.as_deref());
                    object.image_caption.as_deref().map(short_line)
                }
                _ => (!alone).then(|| groups.get(object.id.as_str()).copied()).flatten().map(short_line),
            };
            let mark = tile_frame::mark(object, self.terminals.card(&object.id).as_ref());
            let mut place = Place::new(Row::tile(object, mark, name.clone(), detail.unwrap_or_default(), ""));
            let at = items.iter().position(|item| item.id() == object.id);
            if let Some(item) = at.map(|at| &items[at]) {
                place.row.needs = Some(item.reason);
                if let Some(says) = item.row.detail.as_ref().filter(|says| !says.is_empty()) {
                    place.row.detail = says.clone();
                }
                terms.push(needs(item.reason).1);
            }
            place.terms = terms.join("\n");
            let list = if let Some(at) = at { first.push((at, Vec::new())); &mut first.last_mut().unwrap().1 } else { &mut places };
            list.push(place);
            if object.kind == Kind::Note && let Some(markdown) = self.notes.markdown(object) {
                list.extend(headings(object, markdown, name));
            }
        }
        first.sort_by_key(|(at, _)| *at);
        let all = (!listed.is_empty()).then(|| Place::new(Row::new(Target::Fit, icons::FIT, "All content", "Zoom to Fit")));
        go_to.places = first.into_iter().flat_map(|(_, list)| list).chain(all).chain(places).collect();
        find.refilter_go_to();
    }

    /// Reads the files of the board's folder from its host, unless it just did. The list there is stays until
    /// the new one is whole.
    fn list_files(&mut self, window: &Window, cx: &mut Context<Self>) {
        let tabs = &self.board_tabs;
        self.board_files.0.retain(|board, _| tabs.has_history_board(board));
        let (Some(board), Some(host)) = (tabs.active_key().cloned(), self.code.link.as_ref().and_then(CodeHost::of)) else { return };
        let Some(root) = self.scene.as_ref().map(|scene| scene.root.clone()) else { return };
        let files = self.board_files.0.entry(board.clone()).or_default();
        if files.listing.is_some() || files.listed.is_some_and(|at| at.elapsed() < FRESH) {
            return;
        }
        let (send, parts) = smol::channel::unbounded();
        let read = cx.background_executor().spawn(list_files(host, root, send));
        files.listing = Some(cx.spawn_in(window, async move |this, cx| {
            let (mut read, mut fresh) = (Some(read), Vec::new());
            loop {
                let part = parts.recv().await.ok();
                let done = part.is_none();
                fresh.extend(part.filter(|part| part.len() > 0));
                let failed = match read.take_if(|_| done) {
                    Some(read) => !read.await,
                    None => false,
                };
                let heard = this.update_in(cx, |viewer, window, cx| {
                    let Some(files) = viewer.board_files.0.get_mut(&board) else { return };
                    if done && !failed || files.listed.is_none() {
                        files.parts = fresh.as_slice().into();
                        files.version += 1;
                    }
                    if done {
                        files.listed = Some(Instant::now());
                        files.listing = None;
                        files.failed = failed;
                    }
                    viewer.go_to_heard(window, cx);
                });
                if done || heard.is_err() {
                    return;
                }
            }
        }));
    }

    /// Something that Go to waited for came, or it never will.
    fn go_to_heard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find {
            find.refilter_go_to();
        }
        self.feed_go_to(window, cx);
        self.found_settled(window, cx);
        cx.notify();
    }

    /// Asks the host for what the typed text needs, and shows on the board where the cursor's row leads.
    pub(in crate::viewer) fn feed_go_to(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.as_ref().and_then(|find| find.go_to.as_ref()).is_some_and(|go_to| !go_to.moved) {
            self.end_preview();
        }
        let Some(go_to) = self.find.as_mut().and_then(|find| find.go_to.as_mut()) else { return };
        if !go_to.reaches {
            return;
        }
        let mut changed = false;
        if let Some(files) = self.board_tabs.active_key().and_then(|board| self.board_files.0.get(board))
            && (go_to.version, go_to.listing) != (files.version, files.listing.is_some())
        {
            (go_to.files, go_to.version, go_to.listing) = (files.parts.clone(), files.version, files.listing.is_some());
            go_to.unlisted = files.failed;
            changed = true;
        }
        if changed && let Some(find) = &mut self.find {
            find.refilter_go_to();
        }
        self.search_files(window, cx);
        self.read_folder(window, cx);
        self.search_symbols(window, cx);
    }

    fn search_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let (session, Some(go_to)) = (find.session, &mut find.go_to) else { return };
        let Some(text) = go_to.wants_files(find.query.text()).map(str::to_owned) else { return };
        let about = (text, go_to.version);
        if go_to.hits.about == about || go_to.hits.pending.as_ref().is_some_and(|(pending, _)| *pending == about) {
            return;
        }
        let (files, text) = (go_to.files.clone(), about.0.clone());
        let search = cx.background_executor().spawn(async move { file_index::search(&files, &text, FILES) });
        match cx.foreground_executor().block_with_timeout(SOON, search) {
            Ok(list) => go_to.hits = Hits { about, list, pending: None },
            Err(search) => {
                let asked = about.clone();
                let task = cx.spawn_in(window, async move |this, cx| {
                    let list = search.await;
                    let _ = this.update_in(cx, |viewer, window, cx| {
                        let Some(find) = viewer.find.as_mut().filter(|find| find.session == session) else { return };
                        let Some(go_to) = &mut find.go_to else { return };
                        go_to.hits = Hits { about: asked, list, pending: None };
                        viewer.go_to_heard(window, cx);
                    });
                });
                // Those of the letter before stay until then.
                go_to.hits.pending = Some((about, task));
            }
        }
        find.refilter_go_to();
    }

    fn read_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.code.link.as_ref().and_then(CodeHost::of);
        let Some(find) = &mut self.find else { return };
        let (session, Some(go_to), Some(host)) = (find.session, &mut find.go_to, host) else { return };
        let Some(folder) = go_to.wants_folder(find.query.text()).map(str::to_owned) else { return };
        if go_to.reading.as_ref().is_some_and(|reading| reading.about == folder) {
            return;
        }
        let (root, about) = (go_to.root.clone(), folder.clone());
        let read = cx.background_executor().spawn(async move {
            let output = host.run("read folder", READ, &[&root, &folder], &[], 4 << 20, FOLDER).await;
            (folder, output.ok().as_deref().and_then(Folder::parse))
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let (folder, read) = read.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                let Some(find) = viewer.find.as_mut().filter(|find| find.session == session) else { return };
                let Some(go_to) = &mut find.go_to else { return };
                go_to.folders.insert(folder, read);
                viewer.go_to_heard(window, cx);
            });
        });
        go_to.reading = Some(Asked { about, answer: None, _task: task });
    }

    fn search_symbols(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let desk = self.desk();
        let Some(find) = &mut self.find else { return };
        let (session, Some(go_to), Some(desk)) = (find.session, &mut find.go_to, desk) else { return };
        let Some(name) = go_to.wants_symbols(find.query.text()).map(str::to_owned) else { return };
        if go_to.symbols.as_ref().is_some_and(|asked| asked.about == name) {
            return;
        }
        let (files, shown, about) = (go_to.files.clone(), go_to.shown.keys().cloned().collect::<Vec<_>>(), name.clone());
        let (send, found) = smol::channel::unbounded();
        let rest = cx.background_executor().timer(REST);
        let search = cx.background_executor().spawn(async move {
            rest.await;
            let files = projects(&files, &shown);
            code_nav::symbols(desk, files, name, FILES, send).await;
        });
        let asked = about.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let _search = search;
            let mut none = Some(Ok(Vec::new()));
            loop {
                let symbols = found.recv().await.ok();
                let done = symbols.is_none();
                let answer = match symbols {
                    Some(Ok(symbols)) if !symbols.is_empty() => {
                        none = None;
                        Some(Ok(symbols))
                    }
                    // The other answer may still come.
                    Some(empty) => {
                        none = none.map(|_| empty);
                        None
                    }
                    None => none.take(),
                };
                let heard = this.update_in(cx, |viewer, window, cx| {
                    let Some(find) = viewer.find.as_mut().filter(|find| find.session == session) else { return };
                    let symbols = find.go_to.as_mut().and_then(|go_to| go_to.symbols.as_mut());
                    let Some(symbols) = symbols.filter(|symbols| symbols.about == asked) else { return };
                    if let Some(answer) = answer {
                        symbols.answer = Some(answer);
                        viewer.go_to_heard(window, cx);
                    }
                });
                if done || heard.is_err() {
                    return;
                }
            }
        });
        go_to.symbols = Some(Asked { about, answer: None, _task: task });
        find.refilter_go_to();
    }

    /// Shows the tile that the cursor's row leads to, clear of the list, until the cursor or the text
    /// changes. Nothing else follows: the user is not there yet.
    pub(super) fn preview_go_to(&mut self, window: &Window) {
        let below = self.below_go_to(window);
        let viewport = self.navigation_viewport(window);
        let (Some(find), Some(scene)) = (&mut self.find, &self.scene) else { return };
        let Some(go_to) = &mut find.go_to else { return };
        let from = self.camera;
        let origin = go_to.before.take().unwrap_or(from);
        self.camera = origin;
        let id = go_to.target(find.cursor).and_then(|target| go_to.tile(target)).map(str::to_owned);
        go_to.previewed = id.filter(|id| {
            let Some(object) = scene.object(id) else { return false };
            let Some(mut camera) = nav_history::present(origin, scene, object, viewport, true) else { return false };
            let shown = camera.screen_frame(object.frame);
            if shown.y < below.y || shown.y + shown.h > below.y + below.h {
                let y = if shown.h < below.h { below.y + (below.h - shown.h) / 2. } else { below.y };
                camera.pan([0., y - shown.y]);
            }
            self.camera = camera;
            true
        });
        go_to.before = go_to.previewed.is_some().then_some(origin);
        self.glide = nav_history::Glide::new(from, self.camera, viewport);
    }

    /// Where the board was before Go to showed a tile.
    pub(super) fn before_preview(&self) -> Option<Camera> {
        self.find.as_ref()?.go_to.as_ref()?.before
    }

    pub(super) fn end_preview(&mut self) {
        let Some(go_to) = self.find.as_mut().and_then(|find| find.go_to.as_mut()) else { return };
        go_to.previewed = None;
        if let Some(before) = go_to.before.take() {
            self.camera = before;
        }
    }

    /// The part of the board that the list, however long, leaves free.
    fn below_go_to(&self, window: &Window) -> Frame {
        let view = self.clear_of_chrome(self.viewport(window));
        let list = f64::from(f32::from(self.chrome_text().px(FIELD + ROW * PAGE as f32))) + f64::from(TOP + 2. * style::INSET) + 12.;
        let top = list.max(view.y);
        if view.y + view.h - top < 120. { view } else { Frame { y: top, h: view.y + view.h - top - 12., ..view } }
    }

    /// The tile that Go to shows while its row is under the cursor.
    pub(in crate::viewer) fn previewed(&self) -> Option<&str> {
        self.find.as_ref()?.go_to.as_ref()?.previewed.as_deref()
    }

    /// Goes to where a row leads that is no tile.
    pub(super) fn go(&mut self, target: &Target, beside: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.end_preview();
        let Some(go_to) = self.find.as_mut().and_then(|find| find.go_to.as_mut()) else { return };
        match target {
            Target::Fit => {
                self.find = None;
                self.menu_command(Action::ZoomFit, window, cx);
            }
            Target::Command(action) => {
                let prior = self.find.take().and_then(|mut find| find.go_to.take()?.prior);
                if let Some(prior) = prior.filter(|_| action.acts_from_terminal()) {
                    self.restore_input(prior);
                }
                self.menu_command(*action, window, cx);
            }
            Target::Board(key) => {
                self.find = None;
                self.activate_board(key.link(), Some(key.board()), window, cx);
            }
            Target::Listed(board) => {
                self.find = None;
                self.select_board(board.clone(), cx);
            }
            Target::Needs(board, id) => {
                self.find = None;
                self.land_on_tab(board.clone(), attention::Landing::Visit(id.clone()), window, cx);
            }
            Target::Folder(path) => self.type_go_to(path.clone()),
            Target::File(path, None) if !beside && file_open::media(path).is_some() => {
                self.find = None;
                self.terminals.cancel_scroll_for_go_to(&self.browsers);
                self.open_media(path, None, window, cx);
            }
            Target::File(path, lines) => {
                go_to.wanted = Some(Wanted { path: path.clone(), lines: lines.clone(), beside });
                go_to.code = CodeOpening::Idle;
                self.check_go_to_code(CodeCheck::Initial);
            }
            Target::Tile(_) | Target::Heading(..) => {}
        }
        cx.notify();
    }

    fn type_go_to(&mut self, text: String) {
        if let Some(find) = &mut self.find {
            find.query.set(text);
            if let Some(go_to) = &mut find.go_to {
                go_to.typed();
            }
            find.refilter_go_to();
        }
    }

    /// Tab, while a path is typed: the cursor's row in full.
    pub(super) fn complete_go_to(&mut self) -> bool {
        let Some(find) = &self.find else { return false };
        let Some(go_to) = &find.go_to else { return false };
        let Query::Folder { folder, .. } = go_to.parse(find.query.text()) else { return false };
        let text = match go_to.rows.get(find.cursor) {
            Some(Row { target: Target::Folder(path), .. }) => path.clone(),
            Some(Row { target: Target::File(..), title, .. }) => format!("{}/{title}", folder.trim_end_matches('/')),
            _ => return true,
        };
        self.type_go_to(text);
        true
    }

    fn go_to_code_scene(&self) -> Option<&Scene> {
        if self.drawer || self.composer.focused() || self.dialogs().into_iter().filter(|open| *open).count() != 1 {
            return None;
        }
        editable(&self.availability, &self.scene).filter(|scene| !scene.closed)
    }

    fn check_go_to_code(&mut self, check: CodeCheck) {
        let Some(scene) = self.go_to_code_scene() else { return };
        let Some(find) = &self.find else { return };
        let Some(mode) = &find.go_to else { return };
        if self.edits.busy() || matches!(mode.code, CodeOpening::Checking { .. } | CodeOpening::Creating { .. }) {
            return;
        }
        let Some(Wanted { path, lines, .. }) = &mode.wanted else { return };
        let (epoch, path, lines) = (scene.epoch, resolved(path, &scene.root).into_owned(), lines.clone());
        let request = self.answering.stretch();
        self.find.as_mut().unwrap().go_to.as_mut().unwrap().code =
            if self.host.as_ref().is_some_and(|host| host.validate_code_location(
                epoch, request, path, lines, check == CodeCheck::Refresh,
            ).is_ok()) {
                CodeOpening::Checking { request, check }
            } else {
                CodeOpening::Unavailable(None)
            };
    }

    pub(in crate::viewer) fn checked_go_to_code(
        &mut self, epoch: u64, request: u64, location: Result<CodeLocation, TransportError>,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        if self.scene.as_ref().is_none_or(|scene| scene.epoch != epoch) {
            return;
        }
        let Some(mode) = self.find.as_mut().and_then(|find| find.go_to.as_mut()) else { return };
        let CodeOpening::Checking { request: pending, check } = mode.code else { return };
        if pending != request {
            return;
        }
        mode.code = CodeOpening::Unavailable(None);
        cx.notify();
        let Some(Wanted { path: asked, lines, beside }) = mode.wanted.clone() else { return };
        let CodeLocation { path, matches } = match location {
            Ok(location) => location,
            Err(TransportError::Server { code, .. }) if code == "conflict" && check == CodeCheck::Initial => {
                self.check_go_to_code(CodeCheck::Refresh);
                return;
            }
            Err(TransportError::Server { code, message }) if code == "invalid_params"
                && (message.starts_with("missing line; code.validate_location takes ")
                    || message.starts_with("unknown param endLine; code.validate_location takes ")) =>
            {
                mode.code = CodeOpening::UpgradeHost;
                return;
            }
            Err(TransportError::Server { code, message }) => {
                mode.code = CodeOpening::Unavailable(Some(match code.as_str() {
                    "not_found" => "File not found".into(),
                    "refused" => "Not a file in the board's folder".into(),
                    _ => short_line(&message),
                }));
                self.open_outside(&asked, cx);
                return;
            }
            Err(_) => return,
        };
        let Some(matches) = matches else {
            mode.code = CodeOpening::UpgradeHost;
            return;
        };
        let Some(scene) = self.go_to_code_scene().filter(|_| !self.edits.busy()) else { return };
        let matching = (!matches.is_empty()).then(|| scene.on_board().find_map(|object| {
            if object.kind != Kind::Code || !object.live_code_source || object.archived()
                || matches.get(&object.id) != Some(&object.rev)
            {
                return None;
            }
            Some((object.id.clone(), object.drawable_frame()?))
        })).flatten();
        // A tile that shows other lines of the file goes to these.
        let other = || {
            let go_to = self.find.as_ref()?.go_to.as_ref()?;
            let id = go_to.shown.get(&inside(&path, &scene.root)).filter(|_| matches.is_empty())?;
            Some((id.clone(), scene.object(id)?.drawable_frame()?))
        };
        if let Some((id, frame)) = matching.or_else(other).filter(|_| !beside) {
            self.find = None;
            self.terminals.cancel_scroll_for_go_to(&self.browsers);
            if let Some(line) = lines.as_ref().map(|lines| *lines.start()) {
                let after = (line.saturating_sub(1) as f64, Some(line));
                self.navigation.code = Some(nav_history::CodeJump { id: id.clone(), before: self.code.view(&id), after });
            }
            self.show_link_target(&id, frame, window);
            self.acknowledge_selection(false, cx);
            self.code.refresh_at(&id, lines.map_or(1, |lines| *lines.start()));
            return;
        }
        if !matches.is_empty() && !beside {
            if check == CodeCheck::Initial {
                self.check_go_to_code(CodeCheck::Refresh);
            }
            return;
        }
        if check == CodeCheck::FindWinner {
            return;
        }
        let path = inside(&path, &scene.root);
        let near = self.selection.single().and_then(|id| scene.object(id)?.drawable_frame()).filter(|_| beside);
        let frame = near.map_or_else(|| self.new_tile_frame(CODE, window), |near| self.frame_beside(near, CODE, window));
        if beside {
            self.find = None;
        } else {
            self.find.as_mut().unwrap().go_to.as_mut().unwrap().code = CodeOpening::Creating {
                epoch,
                camera: self.camera,
                selection: self.selection.clone(),
                viewport: self.clear_of_chrome(self.viewport(window)),
            };
        }
        // A host that is to validate it refuses a second tile of the file.
        let edit = self.edits.author(epoch, EditAction::CreateCode {
            frame, path, range: lines, reference: None, require_location: !beside,
        });
        self.send_edit(edit);
    }

    /// The host refuses a file outside the board's folder. On this machine its own program has it.
    fn open_outside(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(scene) = &self.scene else { return };
        let path = resolved(path, &scene.root);
        if inside(&path, &scene.root) == path && self.connection.local() && Path::new(&*path).is_file() {
            cx.open_with_system(Path::new(&*path));
            self.find = None;
        }
    }

    pub(in crate::viewer) fn finish_go_to_code(&mut self, outcome: CodeCreation) {
        let Some(mode) = self.find.as_mut().and_then(|find| find.go_to.as_mut()) else { return };
        if !matches!(mode.code, CodeOpening::Creating { .. }) {
            return;
        }
        let CodeOpening::Creating { epoch, camera, selection, viewport } =
            std::mem::replace(&mut mode.code, CodeOpening::Unavailable(None))
        else { return };
        if self.camera.offset != camera.offset || self.camera.zoom() != camera.zoom() || self.selection != selection {
            return;
        }
        let Some(scene) = self.go_to_code_scene().filter(|scene| scene.epoch == epoch) else { return };
        let id = match outcome {
            CodeCreation::Created(id) => id,
            CodeCreation::Conflict => {
                // The edit stream refreshes the board before reporting the conflict.
                self.check_go_to_code(CodeCheck::FindWinner);
                return;
            }
            CodeCreation::Refused => return,
        };
        let Some(frame) = scene.object(&id).and_then(BoardObject::drawable_frame)
        else { return };
        self.find = None;
        self.clear_walk();
        self.terminals.cancel_scroll_for_go_to(&self.browsers);
        self.link_notice = None;
        let after = nav_history::pan_to(camera, frame, viewport);
        self.navigation.jump(&mut self.camera, &mut self.selection, after, &id, true);
        self.reconcile_group_selection();
        self.reveal_selected();
    }
}

/// The file that a code tile shows.
pub(super) fn file_of(object: &BoardObject, scene: &Scene) -> Option<Target> {
    Some(Target::File(inside(&live_code_path(object, &scene.root)?, &scene.root), None))
}

/// `path` from the folder `root`, or whole if it is not in there.
fn inside(path: &str, root: &str) -> String {
    let ((_, file), (_, folder)) = (normalized(path), normalized(root));
    if file.len() > folder.len() && file.starts_with(&folder) { file[folder.len()..].join("/") } else { path.to_owned() }
}

/// The headings of a note, but the one that names it.
fn headings(note: &BoardObject, markdown: &str, name: &str) -> Vec<Place> {
    note_lines(markdown)
        .filter(|line| matches!(line.kind, NoteKind::Heading(_)) && !line.text.trim().is_empty())
        .filter_map(|line| {
            let title = short_line(line.text.trim());
            let at = line.text.as_ptr() as usize - markdown.as_ptr() as usize;
            (title != name).then(|| {
                let row = Row::new(Target::Heading(note.id.clone(), at), icons::NOTE, title, "Heading");
                Place { typed: true, ..Place::new(Row { detail: name.to_owned().into(), ..row }) }
            })
        })
        .collect()
}

/// A file of each language of the code tiles, or else of the one that most files are in.
fn projects(files: &[Arc<FileIndex>], shown: &[String]) -> Vec<String> {
    let mut found: HashMap<&'static str, (usize, &str)> = HashMap::new();
    let mut count = |path| {
        if let Some(config) = ServerConfig::of(path) {
            found.entry(config.language).or_insert((0, path)).0 += 1;
        }
    };
    if shown.iter().any(|path| ServerConfig::of(path).is_some()) {
        shown.iter().for_each(|path| count(path));
        return found.into_values().map(|(_, path)| path.to_owned()).collect();
    }
    files.iter().flat_map(|part| part.paths()).take(SAMPLE).for_each(count);
    found.into_values().max_by_key(|(count, _)| *count).map(|(_, path)| path.to_owned()).into_iter().collect()
}

/// `text` with the bytes `lit` in the accent.
fn marked(text: &SharedString, lit: &[usize]) -> StyledText {
    let style = HighlightStyle { color: Some(rgb(ACCENT).into()), ..Default::default() };
    let mut runs: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    for &at in lit {
        let end = text.ceil_char_boundary(at + 1);
        if at >= text.len() || !text.is_char_boundary(at) {
            continue;
        }
        match runs.last_mut() {
            Some((run, _)) if run.end == at => run.end = end,
            _ => runs.push((at..end, style)),
        }
    }
    StyledText::new(text.clone()).with_highlights(runs)
}

impl Find {
    /// Lists anew what the text finds. The cursor stays on the row that the user moved it to.
    pub(super) fn refilter_go_to(&mut self) {
        let Some(go_to) = &mut self.go_to else { return };
        let kept = go_to.target(self.cursor).filter(|_| go_to.moved).cloned();
        go_to.refilter(self.query.text());
        let at = kept.and_then(|kept| go_to.rows.iter().position(|row| row.target == kept));
        go_to.moved &= at.is_some();
        self.cursor = at.unwrap_or(0);
        self.scroll.scroll_to_item(self.cursor, ScrollStrategy::Nearest);
    }

    /// The field with `hint` until something is typed and `right` at its end, over its `count` rows and what it `says`.
    pub(super) fn palette(
        &self, hint: &'static str, right: Option<String>, count: usize, says: Option<SharedString>, chrome: ChromeTextSize,
        cx: &Context<Viewer>,
    ) -> Div {
        let field = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(chrome.px(8.))
            .h(chrome.px(FIELD))
            .px(px(style::INSET + 8.))
            .text_size(chrome.px(15.))
            .child(icons::SEARCH.draw(chrome.px(16.), MUTED))
            .child(text_input::render(&self.query, self.composition.composing(), true, hint).flex_1())
            .children(right.map(|right| div().flex_none().text_size(chrome.px(11.)).text_color(rgb(MUTED)).child(right)))
            .child(super::super::input_handler(cx));
        let list = (count > 0).then(|| {
            uniform_list(
                "found",
                count,
                cx.processor(|viewer: &mut Viewer, range: Range<usize>, _, cx| viewer.found_rows(range, cx)),
            )
            .h(chrome.px(ROW * count.min(PAGE) as f32))
            .min_h_0()
            .track_scroll(&self.scroll)
        });
        let says = says.map(|says| div().flex_none().h(chrome.px(ROW)).px_2().flex().items_center().text_color(rgb(MUTED)).child(says));
        let panel = div()
            .max_w(chrome.px(WIDTH))
            .text_size(chrome.px(13.))
            .text_color(rgb(INK))
            .child(field)
            .children((list.is_some() || says.is_some()).then(|| {
                div().flex().flex_col().min_h_0().p(px(style::INSET)).border_t_1().border_color(rgb(HAIRLINE)).children(list).children(says)
            }));
        popup(panel, TOP, cx, Viewer::dismiss_find)
    }

    pub(super) fn render_go_to(&self, go_to: &GoTo, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let hint = if go_to.files_only { "Open file…" } else { "Go to…" };
        let says = go_to.code.says().map(|says| SharedString::from(says.to_owned())).or_else(|| go_to.says.clone());
        self.palette(hint, None, go_to.rows.len(), says, chrome, cx)
    }
}

impl Viewer {
    fn found_rows(&self, range: Range<usize>, cx: &Context<Self>) -> Vec<AnyElement> {
        let (Some(find), Some(scene)) = (&self.find, &self.scene) else { return Vec::new() };
        let chrome = self.chrome_text();
        range.filter_map(|at| {
            let row = match &find.go_to {
                Some(go_to) => Cow::Borrowed(go_to.rows.get(at)?),
                None => Cow::Owned(find.row(self, scene, at)?),
            };
            Some(row.draw(at == find.cursor, find.session, chrome, cx))
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> Target {
        Target::File(path.into(), None)
    }

    fn at(path: &str, line: usize) -> Target {
        Target::File(path.into(), Some(line..=line))
    }

    fn tile(id: &str) -> Target {
        Target::Tile(id.into())
    }

    fn place(id: &str, title: &str, kind: &str) -> Place {
        Place::new(Row::new(tile(id), icons::NOTE, title.to_owned(), kind.to_owned()))
    }

    /// A board with a tile that needs the user after two that do not, and the files of its folder.
    fn go_to(files: &str) -> GoTo {
        let mut go_to = GoTo::new(None, false);
        (go_to.opens, go_to.reaches, go_to.root) = (true, true, "/repo".into());
        let mut asks = place("ask", "Ship the checkout?", "Question");
        asks.row.needs = Some(Reason::Ask);
        asks.terms = needs(Reason::Ask).1.into();
        let heading = Row::new(Target::Heading("note".into(), 40), icons::NOTE, "Rounding", "Heading");
        go_to.places = vec![
            asks,
            Place::new(Row::new(Target::Fit, icons::FIT, "All content", "Zoom to Fit")),
            place("group", "Checkout", "Group"),
            place("code", "src/cart.rs", "Code"),
            place("note", "Empty cart", "Note"),
            Place { typed: true, ..Place::new(heading) },
        ];
        go_to.shown = [("src/cart.rs".to_owned(), "code".to_owned())].into();
        go_to.recent = vec![Place::new(Row::file("src/money.rs", &[], Some(&(7..=7)), "Recent"))];
        go_to.commands = [(Action::ZoomIn, "Zoom In"), (Action::ZoomFit, "Zoom to Fit"), (Action::NewNote, "New Note")]
            .map(|(action, label)| Place::new(Row::new(Target::Command(action), icons::RIGHT, label, ""))).into();
        let mut index = FileIndex::default();
        index.extend(files.replace(' ', "\0").as_bytes());
        go_to.files = [Arc::new(index)].into();
        go_to
    }

    /// What `query` lists once the files that match are there.
    fn found(go_to: &mut GoTo, query: &str) -> Vec<Target> {
        if let Some(text) = go_to.wants_files(query) {
            go_to.hits = Hits { about: (text.into(), 0), list: file_index::search(&go_to.files, text, FILES), pending: None };
        }
        go_to.refilter(query);
        go_to.rows.iter().map(|row| row.target.clone()).collect()
    }

    #[test]
    fn what_needs_the_user_comes_first_and_an_empty_field_lists_no_headings_files_or_commands() {
        let mut go_to = go_to("src/cart.rs src/checkout.rs");
        assert_eq!(found(&mut go_to, ""),
            [tile("ask"), at("src/money.rs", 7), Target::Fit, tile("group"), tile("code"), tile("note")]);
        assert_eq!(found(&mut go_to, "needs"), [tile("ask")]);
        // Then what matches best, then files.
        assert_eq!(found(&mut go_to, "check"), [tile("ask"), tile("group"), file("src/checkout.rs")]);
        assert_eq!(found(&mut go_to, "round"), [Target::Heading("note".into(), 40)]);
    }

    #[test]
    fn a_file_whose_tile_is_listed_is_not_listed_again_but_a_line_in_it_is() {
        let mut go_to = go_to("src/cart.rs web/cart.ts");
        assert_eq!(found(&mut go_to, "cart"), [tile("code"), tile("note"), file("web/cart.ts")]);
        // Letters that only the path has in order find the file alone.
        assert_eq!(found(&mut go_to, "scart"), [file("src/cart.rs")]);
        assert_eq!(found(&mut go_to, "cart.rs:12"), [at("src/cart.rs", 12)]);
        go_to.places.push(place("ranged", "src/cart.rs:12-14", "Code"));
        go_to.places.push(place("site", "127.0.0.1:1234", "Browser"));
        go_to.recent.push(Place::new(Row::file("src/cart.rs", &[], Some(&(19..=19)), "Recent")));
        assert_eq!(found(&mut go_to, "cart.rs:1"), [at("src/cart.rs", 1)]);
        assert_eq!(found(&mut go_to, "0.1:12"), [tile("site"), at("0.1", 12)]);
    }

    #[test]
    fn a_path_that_no_list_has_can_still_be_opened() {
        let mut go_to = go_to("src/cart.rs");
        assert_eq!(found(&mut go_to, "target/out.log"), [file("target/out.log")]);
        assert_eq!(found(&mut go_to, "src/cart.rs"), [tile("code")]);
        assert_eq!(found(&mut go_to, "https://example.test/a.rs"), []);
        assert_eq!(go_to.says.as_deref(), Some("No matches"));
        // Not while the list that may have it is still read.
        go_to.listing = true;
        assert_eq!(found(&mut go_to, "target/out.log"), []);
        assert!(go_to.waits("target/out.log"));
        // Nor on a board that cannot be edited.
        (go_to.listing, go_to.opens, go_to.reaches) = (false, false, false);
        assert_eq!(found(&mut go_to, "target/out.log"), []);
    }

    #[test]
    fn commands_are_found_by_the_starts_of_their_words() {
        let mut go_to = go_to("src/zoom_text.rs");
        let commands = |actions: &[Action]| actions.iter().map(|&action| Target::Command(action)).collect::<Vec<_>>();
        assert_eq!(found(&mut go_to, "zo in"), commands(&[Action::ZoomIn]));
        assert_eq!(found(&mut go_to, "zoom fit"), [Target::Fit]);
        assert_eq!(found(&mut go_to, ">zoom"), commands(&[Action::ZoomIn, Action::ZoomFit]));
        assert_eq!(found(&mut go_to, ">"), commands(&[Action::ZoomIn, Action::ZoomFit, Action::NewNote]));
        assert_eq!(found(&mut go_to, "oom_"), [file("src/zoom_text.rs")]);
    }

    #[test]
    fn files_of_the_letters_before_stay_only_while_they_match() {
        let mut go_to = go_to("src/main.rs web/cart.ts web/chart.ts");
        assert_eq!(found(&mut go_to, "web"), [file("web/cart.ts"), file("web/chart.ts")]);
        go_to.refilter("web ch");
        assert_eq!(go_to.rows.iter().map(|row| &row.target).collect::<Vec<_>>(), [&file("web/chart.ts")]);
        assert_eq!(go_to.says.as_deref(), Some("Searching files…"));
    }

    #[test]
    fn symbols_are_searched_by_name_or_when_nothing_else_has_it() {
        let mut go_to = go_to("src/main.rs");
        found(&mut go_to, "@Money");
        assert_eq!(go_to.wants_symbols("@Money"), Some("Money"));
        found(&mut go_to, "total_price");
        assert_eq!(go_to.wants_symbols("total_price"), Some("total_price"));
        found(&mut go_to, "main");
        assert_eq!(go_to.wants_symbols("main"), None);
        // One that has the letters only here and there may not be what is meant.
        assert_eq!(found(&mut go_to, "sman"), [file("src/main.rs")]);
        assert_eq!(go_to.wants_symbols("sman"), Some("sman"));
        found(&mut go_to, "two words");
        assert_eq!(go_to.wants_symbols("two words"), None);
    }

    #[test]
    fn a_folder_lists_what_is_in_it_as_its_path_is_typed() {
        let read = Folder::parse(b"/home/me/repo\0src/\0.git/\0Zed.md\0.env\0./\0../\0a b.rs\0").unwrap();
        assert_eq!(read, Folder {
            path: "/home/me/repo".into(), entries: [".git/", "src/", ".env", "a b.rs", "Zed.md"].map(str::to_owned).into(),
        });
        let rows = |typed, name, root| read.rows(typed, name, None, root).into_iter().map(|row| row.target).collect::<Vec<_>>();
        assert_eq!(rows("~/repo/", "", "/x"),
            [Target::Folder("~/repo/src/".into()), file("/home/me/repo/a b.rs"), file("/home/me/repo/Zed.md")]);
        assert_eq!(rows("~", ".", "/x"), [file("/home/me/repo/.env"), Target::Folder("~/.git/".into())]);
        assert_eq!(rows("./", "ze", "/home/me/repo"), [file("Zed.md")]);
        assert_eq!(Folder::parse(b""), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_host_lists_what_git_has_then_what_it_does_not_ignore() {
        use std::{fs, process::Command};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for name in ["src/a b.rs", "src/new.rs", "target/built.rs", "node_modules/x/y.js", ".hidden/z.rs"] {
            fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            fs::write(root.join(name), "").unwrap();
        }
        fs::write(root.join(".gitignore"), "target\nnode_modules\n.hidden\n").unwrap();
        let host = CodeHost::of(&easl_desktop::Link::Socket("/fixture/easl.sock".into())).unwrap();
        let listed = || {
            let (send, parts) = smol::channel::unbounded();
            smol::block_on(list_files(host.clone(), root.to_str().unwrap().into(), send));
            std::iter::from_fn(|| parts.try_recv().ok())
                .map(|part| { let mut paths: Vec<_> = part.paths().map(str::to_owned).collect(); paths.sort(); paths })
                .collect::<Vec<_>>()
        };
        assert_eq!(listed(), [["src/a b.rs", "src/new.rs", "target/built.rs"]]);
        let git = |args: &[&str]| assert!(Command::new("git").arg("-C").arg(&root).args(args).status().unwrap().success());
        git(&["init", "-q"]);
        git(&["add", "src/a b.rs"]);
        assert_eq!(listed(), [vec!["src/a b.rs"], vec![".gitignore", "src/new.rs"]]);

        let read = |folder: &str| {
            let root = root.to_str().unwrap();
            Folder::parse(&smol::block_on(host.run("read", READ, &[root, folder], &[], 9999, FOLDER)).unwrap())
        };
        let src = read("./src/../src").unwrap();
        assert_eq!((src.path.as_str(), src.entries), (root.join("src").to_str().unwrap(), vec!["a b.rs".into(), "new.rs".into()]));
        assert_eq!(read("./gone/"), None);
    }
}
