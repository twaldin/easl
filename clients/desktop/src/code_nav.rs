//! Go to Definition, Find References and Outline in code tiles, answered by the language server on the
//! board's host, or else by a search of the text there.

use super::board_tabs::BoardKey;
use super::code_search::{self, Match};
use super::content_links::{existing_code, link_at, live_code_path, resolved, web};
use super::file_open::CODE;
use super::nav_history::{CodeJump, reveal};
use super::shortcuts_config::Action;
use super::switcher::List;
use super::walkthrough::union;
use super::{ChromeTextSize, Viewer, chrome_heading, field, list_row, modal, no_rows, short_line};
use crate::settings;
use crate::palette::{MUTED, rgb};
use crate::text_input::{Composition, TextInput};
use easl_desktop::{CodeAnswer, CodeHost, EditAction, Frame, Kind, LanguageServer, Place, Position, Question, ServerConfig};
use gpui::{
    AnyElement, AnyWindowHandle, Context, Div, MouseButton, MouseDownEvent, ScrollStrategy, SharedString, Task,
    UniformListScrollHandle, Window, div, prelude::*, uniform_list,
};
use smol::channel::{self, Receiver, Sender};
use std::{
    collections::HashMap,
    future::Future,
    ops::Range,
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    time::Duration,
};

pub(super) const MAX_FILE: usize = 4 * 1024 * 1024;
pub(super) const MAX_SEARCH: usize = 32 * 1024 * 1024;
const MAX_LINES: usize = 2 * 1024 * 1024;
/// How long the host has for one command.
pub(super) const COMMAND: Duration = Duration::from_secs(10);
/// How long it has to search all files for a symbol, below what is listed by then.
pub(super) const SYMBOLS: Duration = Duration::from_secs(30);
/// How long a language server has before the text search answers.
const SERVER: Duration = Duration::from_secs(10);
const MAX_SERVERS: usize = 4;
const BY_TEXT: &str = "Found by text search.";
const ROW: f32 = 30.;
const ROW_GAP: f32 = 4.;
const LIST_HEIGHT: f32 = 408.;

/// Writes out the real path of the board's root `$1`, of the file `$2`, of the folder to search
/// for it, of its project, which holds one of the files `$3`…, and of its repository, if any,
/// and then its text.
const READ: &str = r#"root=$(cd -P -- "$1" && pwd -P) || exit 3
case $2 in /*) file=$2 ;; *) file=$root/$2 ;; esac
[ ! -L "$file" ] || file=$(readlink -f -- "$file") || exit 3
folder=$(cd -P -- "$(dirname -- "$file")" && pwd -P) || exit 3
file=${folder%/}/$(basename -- "$file")
[ -f "$file" ] || exit 3
shift 2
repo= at=$folder
while :; do
  if [ -e "${at%/}/.git" ]; then repo=$at; break; fi
  [ "$at" != / ] || break
  at=$(dirname -- "$at")
done
case $folder/ in "${root%/}"/*) top=$root ;; *) top=${repo:-$folder} ;; esac
project=$top at=$folder
while :; do
  for marker; do
    if [ -e "${at%/}/$marker" ]; then project=$at; break 2; fi
  done
  [ "$at" != "$top" ] || break
  at=$(dirname -- "$at")
done
printf '%s\0%s\0%s\0%s\0%s\0' "$root" "$file" "$top" "$project" "$repo"
exec head -c 4194305 < "$file""#;

/// Writes out the lines that hold the word `$2` in the folder `$1`, as `git grep` lists them,
/// and a NUL once it has listed them all.
pub(super) const SEARCH: &str = r#"cd -P -- "$1" || exit 3
export GIT_OPTIONAL_LOCKS=0 GIT_TERMINAL_PROMPT=0 GIT_NO_LAZY_FETCH=1
scope=--untracked
git rev-parse --git-dir >/dev/null 2>&1 || scope='--no-index --exclude-standard'
git -c core.quotepath=off -c core.fsmonitor=false -c submodule.recurse=false -c grep.fullName=false \
  --no-pager grep --no-color -n -z --column -w -I -F $scope -e "$2"
[ $? -gt 1 ] || printf '\0'"#;

/// Writes out the lines in the folder `$1` that hold `$2` in any case and match the pattern `$3`, as `git
/// grep` lists them.
pub(super) const DECLARED: &str = r#"cd -P -- "$1" || exit 3
export GIT_OPTIONAL_LOCKS=0 GIT_TERMINAL_PROMPT=0 GIT_NO_LAZY_FETCH=1 LC_ALL=C
scope=--untracked
git rev-parse --git-dir >/dev/null 2>&1 || scope='--no-index --exclude-standard'
git -c core.quotepath=off -c core.fsmonitor=false -c submodule.recurse=false -c grep.fullName=false \
  --no-pager grep --no-color -n -z --column -i -I -F $scope -e "$2" | grep -a -i -E -e "$3""#;

/// Writes out one line for each of the `$1` lines of its input, `LINE PATH`.
const LINES: &str = r#"head -n "$1" | LC_ALL=C awk '{
  at = index($0, " "); want = substr($0, 1, at - 1) + 0; path = substr($0, at + 1)
  if (path != last) { if (last != "") close(last); last = path; line = 0 }
  while (line < want && (getline text < path) > 0) line++
  print (line == want ? substr(text, 1, 400) : "")
}'"#;

/// A place in a line of a code tile, as the tile shows it.
pub(super) struct Aim {
    /// 1-based.
    pub(super) line: usize,
    pub(super) at: usize,
    pub(super) text: SharedString,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Goal {
    Definition { new_tile: bool },
    References,
    Outline,
}

impl Goal {
    fn waiting(self) -> &'static str {
        match self {
            Self::Definition { .. } => "Finding definition…",
            Self::References => "Finding references…",
            Self::Outline => "Finding symbols…",
        }
    }

    fn nothing(self) -> &'static str {
        match self {
            Self::Definition { .. } => "No definition found.",
            Self::References => "No references found.",
            Self::Outline => "No symbols found.",
        }
    }
}

struct Running {
    board: BoardKey,
    language: &'static str,
    project: String,
    server: Arc<LanguageServer>,
}

/// The language servers in use, the last one used last.
type Servers = Arc<Mutex<Vec<Running>>>;

pub(super) struct CodeNav {
    servers: Servers,
    /// Each server holds a copy of the sender until its processes are gone.
    alive: (Sender<()>, Receiver<()>),
    action: Option<Task<()>>,
    /// The definition being opened comes from a text search.
    by_text: bool,
    /// The call graphs that are being built, by their boards and tiles.
    pub(super) graphs: HashMap<(BoardKey, String), Task<()>>,
}

impl Default for CodeNav {
    fn default() -> Self {
        Self { servers: Servers::default(), alive: channel::bounded(1), action: None, by_text: false, graphs: HashMap::new() }
    }
}

impl CodeNav {
    /// Ends the servers of the boards that `open` does not name.
    pub(super) fn keep(&mut self, open: impl Fn(&BoardKey) -> bool) {
        self.graphs.retain(|(board, _), _| open(board));
        self.servers.lock().unwrap().retain(|running| open(&running.board));
    }

    /// Ends every server. The future waits until their processes are gone.
    pub(super) fn stop(&mut self) -> impl Future<Output = ()> + use<> {
        let Self { servers, alive: (alive, gone), graphs, .. } = std::mem::take(self);
        drop(graphs);
        servers.lock().unwrap().clear();
        drop(alive);
        async move {
            let _ = gone.recv().await;
        }
    }

    pub(super) fn desk(&self, host: CodeHost, board: BoardKey, root: String) -> Desk {
        Desk { host, board, servers: self.servers.clone(), alive: self.alive.0.clone(), root }
    }
}

/// The host of a board and its language servers there.
pub(super) struct Desk {
    pub(super) host: CodeHost,
    board: BoardKey,
    servers: Servers,
    alive: Sender<()>,
    pub(super) root: String,
}

struct Request {
    desk: Desk,
    path: String,
    goal: Goal,
    aim: Option<Aim>,
}

/// A file on the host, as `READ` found it.
pub(super) struct Source {
    root: String,
    file: String,
    top: String,
    project: String,
    repo: String,
    text: String,
}

impl Source {
    fn parse(output: &[u8]) -> Option<Self> {
        let mut parts = output.splitn(6, |&byte| byte == 0);
        let mut path = || String::from_utf8(parts.next()?.to_vec()).ok();
        let (root, file, top, project, repo) = (path()?, path()?, path()?, path()?, path()?);
        let text = String::from_utf8_lossy(parts.next()?).into_owned();
        Some(Self { root, file, top, project, repo, text })
    }

    /// The name at `aim`, and where it starts.
    fn name(&self, aim: &Aim) -> Result<(String, Position), &'static str> {
        const CHANGED: &str = "The file changed.";
        let line = self.text.split('\n').nth(aim.line - 1).ok_or(CHANGED)?;
        let at = code_search::source_column(line, &aim.text, aim.at).ok_or(CHANGED)?;
        let name = code_search::word_at(line, at).ok_or("Nothing named here.")?;
        let character = line[..name.start].encode_utf16().count();
        Ok((line[name].to_owned(), Position { line: aim.line - 1, character }))
    }
}

/// `path` from the folder `root`, or whole if it is not in there.
fn relative<'a>(path: &'a str, root: &str) -> &'a str {
    path.strip_prefix(root.trim_end_matches('/')).and_then(|path| path.strip_prefix('/')).unwrap_or(path)
}

struct Row {
    /// From the board's root if it is in there.
    path: SharedString,
    line: usize,
    /// The line's text, or a symbol's name.
    text: SharedString,
    kind: &'static str,
    depth: usize,
}

struct Found {
    rows: Vec<Row>,
    name: String,
    by_text: bool,
    more: bool,
}

/// The language server that knows the file. It starts here if it has to.
pub(super) fn server(desk: &Desk, source: &Source) -> Option<Arc<LanguageServer>> {
    let config = ServerConfig::of(&source.file)?;
    let mut servers = desk.servers.lock().unwrap();
    servers.retain(|running| !running.server.gone());
    let ours = |running: &Running| running.board == desk.board && running.language == config.language;
    // Only a server that led to a library's source knows it.
    let library = source.repo.is_empty() && relative(&source.file, &source.root) == source.file;
    let running = servers.iter().position(|running| ours(running) && running.project == source.project)
        .or_else(|| servers.iter().rposition(|running| library && ours(running)));
    let running = match running {
        Some(at) => servers.remove(at),
        None if library => return None,
        None => {
            if servers.len() == MAX_SERVERS {
                servers.remove(0);
            }
            let repo = if source.repo.is_empty() { &source.project } else { &source.repo };
            let server = LanguageServer::start(desk.host.clone(), config, &source.project, repo, desk.alive.clone());
            Running {
                board: desk.board.clone(),
                language: config.language,
                project: source.project.clone(),
                server: Arc::new(server),
            }
        }
    };
    let server = running.server.clone();
    servers.push(running);
    Some(server)
}

/// The language server's answer, or None if it has none in time.
async fn ask(desk: &Desk, source: &Source, question: Question) -> Option<CodeAnswer> {
    let server = server(desk, source)?;
    server.ask(question, source.file.clone(), source.text.as_str().into(), SERVER).await
}

/// What each of `places` says, trimmed; nothing for one that cannot be read.
async fn line_texts(host: &CodeHost, places: &[Place]) -> Vec<String> {
    let input: String = places.iter().map(|place| format!("{} {}\n", place.line, place.path)).collect();
    let output = host.run("read lines", LINES, &[&places.len().to_string()], input.as_bytes(), MAX_LINES, COMMAND).await;
    let output = output.unwrap_or_default();
    let mut lines = output.split(|&byte| byte == b'\n').map(|line| String::from_utf8_lossy(line).trim().to_owned());
    places.iter().map(|_| lines.next().unwrap_or_default()).collect()
}

async fn search(host: &CodeHost, source: &Source, name: &str) -> Option<Vec<u8>> {
    let mut output = host.run("search code", SEARCH, &[&source.top, name], &[], MAX_SEARCH, COMMAND).await.ok()?;
    // Without its end, the search failed or was cut short.
    (output.pop()? == 0).then_some(output)
}

pub(super) async fn read(desk: &Desk, path: &str) -> Result<Source, &'static str> {
    const UNREAD: &str = "Could not read the file.";
    let mut args = vec![desk.root.as_str(), path];
    args.extend(ServerConfig::of(path).iter().flat_map(|config| config.markers));
    let output = desk.host.run("read code", READ, &args, &[], MAX_FILE + 64 * 1024, COMMAND).await;
    let source = Source::parse(&output.map_err(|_| UNREAD)?).ok_or(UNREAD)?;
    if source.text.len() > MAX_FILE { Err("The file is too large.") } else { Ok(source) }
}

/// A symbol of the project, by the path of its file from the board's root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Named {
    pub(super) name: String,
    pub(super) kind: &'static str,
    pub(super) path: String,
    pub(super) line: usize,
}

/// The symbols with a name like `name`: at first those that lines of the text look to declare, then those
/// that the language servers of `files` know, if they know any. An error is a text that could not be searched.
pub(super) async fn symbols(desk: Desk, files: Vec<String>, name: String, limit: usize, found: Sender<Result<Vec<Named>, ()>>) {
    let known = AtomicBool::new(false);
    let text = async {
        let pattern = code_search::declaration_pattern(&name);
        let args = [desk.root.as_str(), &name, &pattern];
        let output = desk.host.run("search symbols", DECLARED, &args, &[], MAX_SEARCH, SYMBOLS).await;
        let list = output.map_err(drop).map(|output| {
            code_search::declared_like(&name, &output, limit).into_iter()
                .map(|(name, kind, Match { path, line, .. })| Named { name, kind, path, line })
                .collect()
        });
        if !known.load(Ordering::Relaxed) {
            let _ = found.send(list).await;
        }
    };
    let served = async {
        let mut list = Vec::new();
        for path in &files {
            let Ok(source) = read(&desk, path).await else { continue };
            let Some(CodeAnswer::Named(symbols)) = ask(&desk, &source, Question::Named(name.clone())).await else { continue };
            // What a library declares is not the project's.
            list.extend(symbols.into_iter().filter_map(|symbol| {
                let path = relative(&symbol.place.path, &source.root);
                (path != symbol.place.path).then(|| Named {
                    name: symbol.name, kind: symbol.kind, path: path.to_owned(), line: symbol.place.line,
                })
            }));
        }
        if !list.is_empty() {
            known.store(true, Ordering::Relaxed);
            list.sort_by_cached_key(|symbol| code_search::nearness(&symbol.name, symbol.kind, &name));
            list.truncate(limit);
            let _ = found.send(Ok(list)).await;
        }
    };
    smol::future::zip(served, text).await;
}

async fn find(request: Request) -> Result<Found, &'static str> {
    let source = read(&request.desk, &request.path).await?;
    let (name, position) = match &request.aim {
        Some(aim) => source.name(aim)?,
        None => (String::new(), Position { line: 0, character: 0 }),
    };
    let question = match request.goal {
        Goal::Definition { .. } => Question::Definition(position),
        Goal::References => Question::References(position),
        Goal::Outline => Question::Symbols,
    };
    let own = relative(&source.file, &source.root).to_owned();
    let symbols = |symbols: Vec<easl_desktop::Symbol>| {
        let path = SharedString::from(own.clone());
        symbols.into_iter()
            .map(|symbol| Row {
                path: path.clone(), line: symbol.line, text: symbol.name.into(), kind: symbol.kind, depth: symbol.depth,
            })
            .collect::<Vec<_>>()
    };
    match ask(&request.desk, &source, question).await {
        Some(CodeAnswer::Symbols(mut found)) => {
            // The protocol has no macros, traits or impl blocks: the line that declares one says so.
            let lines: Vec<&str> = source.text.split('\n').collect();
            for symbol in &mut found {
                let exact = match symbol.kind { "function" => "macro", "interface" => "trait", "object" => "impl", _ => continue };
                if lines.get(symbol.line - 1).and_then(|line| code_search::declared_kind(line)) == Some(exact) {
                    symbol.kind = exact;
                }
            }
            return Ok(Found { rows: symbols(found), name, by_text: false, more: false });
        }
        Some(CodeAnswer::Places(places)) => {
            let texts = if places.len() > 1 || request.goal == Goal::References {
                line_texts(&request.desk.host, &places).await
            } else {
                vec![String::new(); places.len()]
            };
            let rows = places.iter().zip(texts)
                .map(|(place, text)| Row {
                    path: relative(&place.path, &source.root).to_owned().into(),
                    line: place.line,
                    text: text.into(),
                    kind: "",
                    depth: 0,
                })
                .collect();
            return Ok(Found { rows, name, by_text: false, more: false });
        }
        Some(_) | None => {}
    }
    if request.goal == Goal::Outline {
        let found = code_search::outline(&source.text, code_search::extension(&source.file));
        return Ok(Found { rows: symbols(found), name, by_text: true, more: false });
    }
    let output = search(&request.desk.host, &source, &name).await.ok_or("Could not search the files.")?;
    let (found, more) = if request.goal == Goal::References {
        code_search::matches(&output)
    } else {
        (code_search::declaring(&name, &output, relative(&source.file, &source.top)), false)
    };
    let rows = found.into_iter()
        .map(|Match { path, line, text }| Row {
            path: relative(&format!("{}/{path}", source.top.trim_end_matches('/')), &source.root).to_owned().into(),
            line,
            text: short_line(text.trim()).into(),
            kind: "",
            depth: 0,
        })
        .collect();
    Ok(Found { rows, name, by_text: true, more })
}

/// The places or symbols to choose from, in the switcher's list.
pub(super) struct Listing {
    title: String,
    note: Option<&'static str>,
    goal: Goal,
    rows: Vec<Row>,
    /// What the list shows, by its index in `rows`: a file's name over its rows, which has no
    /// position among those that match the filter, or a row, which has one.
    shown: Vec<(Option<usize>, usize)>,
    scroll: UniformListScrollHandle,
    tile: String,
    window: AnyWindowHandle,
}

impl Listing {
    fn new(goal: Goal, found: Found, tile: String, window: AnyWindowHandle) -> Self {
        let count = found.rows.len();
        let s = if count == 1 { "" } else { "s" };
        let first = if found.more { "First " } else { "" };
        let (title, note) = match goal {
            Goal::Outline => ("Outline".into(), "from syntax"),
            Goal::Definition { .. } => (format!("{count} definition{s} of {}", found.name), "text search"),
            Goal::References if found.by_text => (format!("{first}{count} match{} for {}", if count == 1 { "" } else { "es" }, found.name), "text search"),
            Goal::References => (format!("{count} reference{s} to {}", found.name), ""),
        };
        Self {
            title,
            note: found.by_text.then_some(note),
            goal,
            rows: found.rows,
            shown: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            tile,
            window,
        }
    }

    /// The rows that hold `query`, by their indices.
    pub(super) fn filter(&mut self, query: &str) -> Vec<usize> {
        let query = query.trim().to_lowercase();
        let holds = |text: &str| text.to_lowercase().contains(&query);
        let grouped = self.goal != Goal::Outline;
        let found: Vec<usize> = (0..self.rows.len())
            .filter(|&row| {
                let row = &self.rows[row];
                query.is_empty() || holds(&row.text) || (grouped && holds(&row.path))
            })
            .collect();
        self.shown.clear();
        for (position, &row) in found.iter().enumerate() {
            if grouped && (position == 0 || self.rows[found[position - 1]].path != self.rows[row].path) {
                self.shown.push((None, row));
            }
            self.shown.push((Some(position), row));
        }
        found
    }

    /// Scrolls to the row that is `cursor`th among those that match.
    pub(super) fn reveal(&self, cursor: usize) {
        let row = self.shown.iter().position(|(position, _)| *position == Some(cursor)).unwrap_or(0);
        self.scroll.scroll_to_item(if cursor == 0 { 0 } else { row }, ScrollStrategy::Nearest);
    }

    pub(super) fn choose(&self, row: usize, cx: &mut Context<Viewer>) {
        let Row { path, line, .. } = &self.rows[row];
        let (tile, path, line, goal) = (self.tile.clone(), path.clone(), *line, self.goal);
        let (window, viewer) = (self.window, cx.entity());
        // The list still holds the board until the switcher closes.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                viewer.update(cx, |viewer, cx| {
                    viewer.open_code(&tile, &path, line, goal == Goal::Definition { new_tile: true }, window, cx);
                });
            });
        });
    }

    fn items(&self, cursor: usize, range: Range<usize>, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Vec<AnyElement> {
        range.filter_map(|index| self.shown.get(index)).map(|&(position, row)| {
            let row = &self.rows[row];
            let slot = div().w_full().h(chrome.px(ROW + ROW_GAP));
            let muted = || div().flex_none().text_size(chrome.px(11.)).text_color(rgb(MUTED));
            let Some(position) = position else {
                return slot
                    .flex()
                    .items_end()
                    .px_2()
                    .pb(chrome.px(ROW_GAP + 2.))
                    .child(muted().min_w_0().flex_shrink_1().truncate().child(row.path.clone()))
                    .into_any_element();
            };
            let item = list_row(position == cursor).h(chrome.px(ROW));
            let item = if self.goal == Goal::Outline {
                item.child(div().flex_none().w(chrome.px(14. * row.depth.min(12) as f32)).when(row.depth == 0, |indent| indent.hidden()))
                    .child(div().min_w_0().truncate().font_family(settings::mono()).text_size(chrome.px(12.)).child(row.text.clone()))
                    .when(row.text.split(' ').next() != Some(row.kind), |item| item.child(muted().child(row.kind)))
                    .child(div().flex_1())
                    .child(muted().child(row.line.to_string()))
            } else {
                item.child(muted().w(chrome.px(38.)).text_right().child(row.line.to_string()))
                    .child(div().flex_1().min_w_0().truncate().font_family(settings::mono()).text_size(chrome.px(12.)).child(row.text.clone()))
            };
            slot.child(item.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.click_count == 1 {
                        viewer.choose_board(position, cx);
                        // The second press may now hit the canvas instead of the row.
                        viewer.overlay_click = viewer.switcher.is_none();
                    }
                }),
            ))
            .into_any_element()
        })
        .collect()
    }

    pub(super) fn render(
        &self, filter: &TextInput, composition: &Composition, chrome: ChromeTextSize, cx: &Context<Viewer>,
    ) -> Div {
        let rows = if self.shown.is_empty() {
            no_rows("No matches".into()).text_size(chrome.px(13.)).into_any_element()
        } else {
            uniform_list("code-places", self.shown.len(), cx.processor(|viewer: &mut Viewer, range: Range<usize>, _, cx| {
                let chrome = viewer.chrome_text();
                viewer.switcher.as_ref()
                    .and_then(|switcher| Some(switcher.code()?.items(switcher.cursor(), range, chrome, cx)))
                    .unwrap_or_default()
            }))
            .h(chrome.px((self.shown.len() as f32 * (ROW + ROW_GAP)).min(LIST_HEIGHT)))
            .min_h_0()
            .track_scroll(&self.scroll)
            .into_any_element()
        };
        let title = div()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .child(div().min_w_0().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(self.title.clone()))
            .children(self.note.map(|note| div().flex_none().text_size(chrome.px(11.)).text_color(rgb(MUTED)).child(note)));
        let panel = div()
            .max_w(chrome.px(640.))
            .text_size(chrome.px(15.))
            .child(chrome_heading(title, chrome))
            .child(field(filter, composition.composing(), "Filter", chrome, cx))
            .child(rows);
        modal(panel, 56., cx, |viewer| viewer.switcher = None)
    }
}

impl Viewer {
    fn tell(&mut self, notice: &'static str, cx: &mut Context<Self>) {
        self.edits.notice = Some(notice.into());
        cx.notify();
    }

    /// A command of the Code menu, on the selected code tile.
    pub(super) fn code_command(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let goal = match action {
            Action::GoToDefinition => Goal::Definition { new_tile: false },
            Action::OpenDefinitionInNewTile => Goal::Definition { new_tile: true },
            Action::FindReferences => Goal::References,
            _ => Goal::Outline,
        };
        let tile = self.scene.as_ref().zip(self.selection.single())
            .and_then(|(scene, id)| scene.object(id)).filter(|tile| tile.kind == Kind::Code);
        let Some(tile) = tile else { return self.tell("Select a code tile first.", cx) };
        let aim = if goal == Goal::Outline { None } else { self.code_aim(tile) };
        if aim.is_none() && goal != Goal::Outline {
            return self.tell("Nothing named here.", cx);
        }
        self.find_code(tile.id.clone(), goal, aim, window, cx);
    }

    /// Ctrl or Command was held for a click on a code tile's text, and Shift or Option with it for `elsewhere`: a
    /// definition in a tile of its own, a web page in the user's own browser.
    pub(super) fn code_click(&mut self, id: String, aim: Aim, elsewhere: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(link) = link_at(&aim.text, aim.at).filter(|link| web(link)) {
            self.open_content_link(link, None, elsewhere, window, cx);
        } else if code_search::word_at(&aim.text, aim.at).is_some() {
            self.find_code(id, Goal::Definition { new_tile: elsewhere }, Some(aim), window, cx);
        }
    }

    /// None over a connection that runs no commands on the host.
    pub(super) fn desk(&self) -> Option<Desk> {
        let host = CodeHost::of(self.code.link.as_ref()?)?;
        Some(self.code_nav.desk(host, self.board_tabs.active_key()?.clone(), self.scene.as_ref()?.root.clone()))
    }

    fn find_code(&mut self, id: String, goal: Goal, aim: Option<Aim>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.edit_scene().filter(|scene| !scene.closed) else {
            return self.tell("Board editing is unavailable.", cx);
        };
        let Some(object) = scene.object(&id) else { return };
        // Positions in the files on disk say nothing about another version of them.
        let Some(path) = live_code_path(object, &scene.root) else {
            return self.tell("This code is from another commit.", cx);
        };
        let Some(desk) = self.desk() else {
            return self.tell("Unavailable over this connection.", cx);
        };
        let (scope, source, camera) = ((self.link, scene.epoch), object.code_source, self.camera);
        self.tell(goal.waiting(), cx);
        let found = cx.background_executor().spawn(find(Request { desk, path, goal, aim }));
        self.code_nav.action = Some(cx.spawn_in(window, async move |this, cx| {
            let found = found.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                if viewer.edits.notice.as_deref() == Some(goal.waiting()) {
                    viewer.edits.notice = None;
                }
                cx.notify();
                let asked = viewer.edit_scene().filter(|scene| (viewer.link, scene.epoch) == scope)
                    .and_then(|scene| scene.object(&id)).is_some_and(|object| object.code_source == source);
                // The user went on to something else meanwhile.
                if !asked || viewer.selection.single() != Some(id.as_str()) || viewer.drag.is_some()
                    || viewer.composer.focused() || viewer.camera.offset != camera.offset
                    || viewer.camera.zoom() != camera.zoom()
                {
                    return;
                }
                match found {
                    Ok(found) => viewer.show_found(id, goal, found, window, cx),
                    Err(notice) => viewer.tell(notice, cx),
                }
            });
        }));
    }

    fn show_found(&mut self, tile: String, goal: Goal, found: Found, window: &mut Window, cx: &mut Context<Self>) {
        match (goal, found.rows.as_slice()) {
            (_, []) => self.tell(goal.nothing(), cx),
            (Goal::Definition { new_tile }, [row]) => {
                self.code_nav.by_text = found.by_text;
                self.open_code(&tile, &row.path, row.line, new_tile, window, cx);
            }
            _ => {
                self.leave_tile(window, cx);
                let listing = Listing::new(goal, found, tile, window.window_handle());
                self.show_switcher(List::Code(listing), Task::ready(()), cx);
            }
        }
    }

    /// Goes to a line of the file `path`: in the code tile `tile` if that shows it, else in
    /// another that does, else in a new one beside it.
    pub(super) fn open_code(&mut self, tile: &str, path: &str, line: usize, new_tile: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.edit_scene() else { return };
        let destination = resolved(path, &scene.root);
        let shown = if new_tile { None } else { existing_code(scene, &destination, Some(tile)) };
        if let Some((id, frame)) = shown {
            let after = (line.saturating_sub(1) as f64, Some(line));
            self.navigation.code = Some(CodeJump { id: id.clone(), before: self.code.view(&id), after });
            if id == tile {
                let camera = self.camera;
                let record = self.availability.records_navigation();
                self.navigation.jump(&mut self.camera, &mut self.selection, camera, &id, record);
            } else {
                self.show_code(&id, frame, window);
            }
            self.acknowledge_selection(false, cx);
            self.code.jump(&id, line);
            self.keyboard.focus(window, cx);
            if std::mem::take(&mut self.code_nav.by_text) {
                self.edits.notice = Some(BY_TEXT.into());
            }
        } else if self.edits.busy() {
            self.edits.notice = Some("Another edit is still saving.".into());
        } else {
            let from = scene.object(tile).map_or(Frame { x: 0., y: 0., w: 0., h: 0. }, |tile| tile.frame);
            let action = EditAction::CreateCode {
                frame: self.frame_beside(from, CODE, window),
                path: path.to_owned(),
                range: Some(line..=line),
                reference: None,
                require_location: false,
            };
            let edit = self.edits.author(scene.epoch, action);
            self.leave_tile(window, cx);
            self.send_edit(edit);
        }
        cx.notify();
    }

    /// Shows the code tile `id` that a link or a definition made, as a step that Back undoes.
    pub(super) fn code_opened(&mut self, id: &str, window: &Window) {
        if std::mem::take(&mut self.code_nav.by_text) {
            self.edits.notice = Some(BY_TEXT.into());
        }
        self.show_new(id, window);
    }

    /// Moves to the tile `id`, no further than needed to show the tile it came from as well.
    fn show_code(&mut self, id: &str, frame: Frame, window: &Window) {
        let viewport = self.navigation_viewport(window);
        let from = self.scene.as_ref().zip(self.selection.single())
            .and_then(|(scene, from)| scene.object(from)?.drawable_frame());
        let both = from.map(|from| union(from, frame)).filter(|&both| {
            reveal(self.camera, frame, viewport).offset != self.camera.offset
                && reveal(self.camera, both, viewport).zoom() == self.camera.zoom()
        });
        self.show_link_target_in(id, both.unwrap_or(frame), viewport);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use easl_desktop::Link;
    use std::{fs, path::Path, process::Command};

    fn request(root: &Path, path: &str, goal: Goal, aim: Option<Aim>) -> Request {
        let link = Link::Socket("/fixture/easl.sock".into());
        let desk = Desk {
            host: CodeHost::of(&link).unwrap(),
            board: BoardKey::new(link, "brd_a".into()),
            servers: Servers::default(),
            alive: channel::bounded(1).0,
            root: root.to_str().unwrap().into(),
        };
        Request { desk, path: path.into(), goal, aim }
    }

    fn aim(line: usize, text: &str, name: &str) -> Option<Aim> {
        Some(Aim { line, at: text.find(name).unwrap(), text: text.to_owned().into() })
    }

    fn places(found: &Found) -> Vec<(&str, usize, &str)> {
        found.rows.iter().map(|row| (row.path.as_ref(), row.line, row.text.as_ref())).collect()
    }

    /// Lua has no server here, so the text answers.
    #[test]
    fn without_a_server_the_text_of_the_checkout_answers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("real repo");
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::write(root.join("lib/load.lua"), "local M = {}\nfunction load_all(x)\n  return x\nend\n").unwrap();
        fs::write(root.join("main.lua"), "\tprint('🦀', load_all(1))\n-- load_all_more\n").unwrap();
        fs::write(root.join("ignored.lua"), "load_all()\n").unwrap();
        fs::write(root.join(".gitignore"), "ignored.lua\n").unwrap();
        let linked = dir.path().join("board");
        std::os::unix::fs::symlink(&root, &linked).unwrap();
        for repository in [false, true] {
            if repository {
                assert!(Command::new("git").arg("init").arg("-q").arg(&root).status().unwrap().success());
            }
            let shown = "    print('🦀', load_all(1))";
            let found = smol::block_on(find(request(
                &linked, "main.lua", Goal::Definition { new_tile: false }, aim(1, shown, "load_all"),
            ))).ok().unwrap();
            assert_eq!(places(&found), [("lib/load.lua", 2, "function load_all(x)")], "repository: {repository}");
            assert!(found.by_text);
            let found = smol::block_on(find(request(&linked, "main.lua", Goal::References, aim(1, shown, "_all")))).ok().unwrap();
            assert_eq!(places(&found), [("lib/load.lua", 2, "function load_all(x)"), ("main.lua", 1, "print('🦀', load_all(1))")],
                "repository: {repository}");
        }
        let found = smol::block_on(find(request(&linked, "lib/load.lua", Goal::Outline, None))).ok().unwrap();
        assert_eq!(places(&found), [("lib/load.lua", 2, "load_all")]);
        let (found, symbols) = channel::unbounded();
        let desk = request(&linked, "", Goal::Outline, None).desk;
        smol::block_on(super::symbols(desk, vec!["main.lua".into()], "Load".into(), 9, found));
        let loads = Named { name: "load_all".into(), kind: "function", path: "lib/load.lua".into(), line: 2 };
        assert_eq!(symbols.try_recv(), Ok(Ok(vec![loads])));
        // What the tile shows is no longer what is on disk.
        let stale = smol::block_on(find(request(&linked, "main.lua", Goal::References, aim(1, "print(load_all(1))", "load_all"))));
        assert_eq!(stale.err(), Some("The file changed."));
        let gone = smol::block_on(find(request(&linked, "gone.lua", Goal::Outline, None)));
        assert_eq!(gone.err(), Some("Could not read the file."));
    }

    #[test]
    fn a_file_is_read_with_the_project_and_the_repository_around_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["board/app/src", "tree/crate/src", "registry/dep/src"] {
            fs::create_dir_all(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("lib.rs"), "text\0more").unwrap();
        }
        fs::write(root.join("board/app/Cargo.toml"), "").unwrap();
        fs::write(root.join("tree/crate/Cargo.toml"), "").unwrap();
        fs::write(root.join("tree/.git"), "gitdir: elsewhere").unwrap();
        fs::write(root.join("registry/dep/Cargo.toml"), "").unwrap();
        let root = root.to_str().unwrap();
        let read = |path: &str| {
            let host = CodeHost::of(&Link::Socket("/fixture/easl.sock".into())).unwrap();
            let board = format!("{root}/board");
            let output = smol::block_on(host.run("read", READ, &[&board, path, "Cargo.toml"], &[], 9999, COMMAND)).unwrap();
            let found = Source::parse(&output).unwrap();
            assert_eq!(found.text, "text\0more");
            [found.file, found.top, found.project, found.repo].map(|path| relative(&path, root).to_owned())
        };
        assert_eq!(read("app/src/lib.rs"), ["board/app/src/lib.rs", "board", "board/app", ""]);
        // Another worktree is searched whole, but the folder of a library's file alone.
        assert_eq!(read(&format!("{root}/tree/crate/src/lib.rs")), ["tree/crate/src/lib.rs", "tree", "tree/crate", "tree"]);
        assert_eq!(read(&format!("{root}/registry/dep/src/lib.rs")),
            ["registry/dep/src/lib.rs", "registry/dep/src", "registry/dep/src", ""]);
    }

    #[test]
    fn lines_are_read_at_their_places_and_missing_ones_are_empty() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a b.rs"), dir.path().join("b.rs"));
        fs::write(&a, "one\n  two\nthree").unwrap();
        fs::write(&b, "été\n").unwrap();
        let place = |path: &Path, line| Place { path: path.to_str().unwrap().into(), line };
        let places = [place(&a, 2), place(&a, 3), place(&a, 9), place(&dir.path().join("gone"), 1), place(&b, 1)];
        let host = CodeHost::of(&Link::Socket("/fixture/easl.sock".into())).unwrap();
        assert_eq!(smol::block_on(line_texts(&host, &places)), ["two", "three", "", "", "été"]);
    }
}
