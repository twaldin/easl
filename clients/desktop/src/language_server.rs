//! Commands on a board's host for code navigation, and the language servers they start there: one process
//! per language and project, spoken to over its stdin and stdout until it is idle, dropped, or gone.

use super::live::before_deadline;
use super::{Link, Relay, TransportError, io_error, media_file};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use smol::{
    Timer,
    channel::{self, Receiver, Sender},
    future,
    io::{self, AsyncReadExt, AsyncWriteExt},
};
use std::{
    borrow::Cow,
    collections::HashSet,
    future::Future,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// How long a server has to start and to load its project before it counts as hung.
const START: Duration = Duration::from_secs(60);
const IDLE: Duration = Duration::from_secs(5 * 60);
/// How long a server keeps quiet about its progress once its project is loaded. An empty answer
/// before that may only mean that it has not read the project yet.
const SETTLED: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_millis(250);
const FAREWELL: Duration = Duration::from_millis(500);
/// How long a server has for one question of a call graph, and how much longer while it says that it
/// is at work: a big project takes minutes to load.
const GRAPH: Duration = Duration::from_secs(60);
const LOADING: Duration = Duration::from_secs(4 * 60);
/// A server that was not on the host's `PATH` is looked for again after this long.
const MISSING: Duration = Duration::from_secs(30);
const MAX_HEADER: usize = 4096;
const MAX_MESSAGE: usize = 16 * 1024 * 1024;
const MAX_UNSENT: usize = 32 * 1024 * 1024;
const MAX_PROGRESS: usize = 256;
/// The most places or symbols taken from an answer.
pub const MAX_ANSWERS: usize = 2000;

/// Runs the server `$3` with the rest of the arguments in the project `$2`, found on the login
/// shell's `PATH`. Neither it nor the tools it runs come from the repository `$1` or a relative
/// entry. TypeScript's would load the project's own compiler, so it is told where its own is.
const SERVE: &str = r#"repo=${1%/} project=$2 command=$3
shift 3
mark=$(printf '\036')
path=$("${SHELL:-/bin/sh}" -lc 'printf "\036%s\036" "$PATH"' </dev/null 2>/dev/null)
case $path in *"$mark"*"$mark"*) path=${path#*"$mark"} path=${path%%"$mark"*} ;; *) path=$PATH ;; esac
binary= safe= IFS=:
set -f
for dir in $path; do
  case $dir in /*) ;; *) continue ;; esac
  real=$(cd -P -- "$dir" 2>/dev/null && pwd -P) || continue
  case $real/ in "$repo"/*) continue ;; esac
  safe=$safe:$dir
  if [ -z "$binary" ] && [ -f "$dir/$command" ] && [ -x "$dir/$command" ]; then binary=$dir/$command; fi
done
unset IFS
export PATH="${safe#:}"
[ -n "$binary" ] || exit 127
library=
if [ "$command" = typescript-language-server ]; then
  library=$(readlink -f -- "$binary") || exit 127
  library=${library%/*/*/*}/typescript/lib
  [ -f "$library/tsserver.js" ] || exit 127
fi
cd -- "$project" || exit 127
printf 'easl %s\n' "$library"
exec "$binary" "$@""#;

/// Where a board's files are: this machine, or the far end of its SSH link.
#[derive(Clone)]
pub struct CodeHost(Option<Relay>);

impl CodeHost {
    /// None over a custom relay, which runs no other command.
    pub fn of(link: &Link) -> Option<Self> {
        match link {
            #[cfg(unix)]
            Link::Socket(_) => Some(Self(None)),
            Link::Relay(relay) => relay.ssh_endpoint().map(|_| Self(Some(relay.clone()))),
        }
    }

    /// Whether it is this machine.
    pub fn here(&self) -> bool {
        self.0.is_none()
    }

    pub(super) fn command(&self, script: &str, args: &[&str]) -> Relay {
        match &self.0 {
            Some(relay) => relay.running(Relay::remote_command(script, args)).expect("the link is SSH"),
            #[cfg(unix)]
            None => Relay::local_script(script, args),
            #[cfg(not(unix))]
            None => unreachable!("boards without SSH are on Unix"),
        }
    }

    /// What `script` writes given `input`, cut after `limit` bytes.
    pub async fn run(
        &self, action: &'static str, script: &str, args: &[&str], input: &[u8], limit: usize, within: Duration,
    ) -> Result<Vec<u8>, TransportError> {
        let mut written = Vec::new();
        let output = &mut written;
        self.command(script, args)
            .run(|pipe| before_deadline(Instant::now() + within, action, async move {
                let (reader, mut writer) = io::split(pipe);
                let feed = async {
                    // A script that needs no more input closes it.
                    let _ = writer.write_all(input).await;
                    future::pending().await
                };
                let read = async { reader.take(limit as u64).read_to_end(output).await };
                future::or(read, feed).await.map(|_| ()).map_err(io_error(action))
            }))
            .await?;
        Ok(written)
    }

    /// Hands `take` what `script` writes as it comes. A link to another machine compresses it.
    pub async fn stream(
        &self, action: &'static str, script: &str, args: &[&str], within: Duration, mut take: impl FnMut(&[u8]),
    ) -> Result<(), TransportError> {
        let command = self.command(script, args);
        let command = if self.here() { command } else { command.compressed() };
        command
            .run(|mut pipe| before_deadline(Instant::now() + within, action, async move {
                let mut part = vec![0; 64 * 1024];
                loop {
                    match pipe.read(&mut part).await.map_err(io_error(action))? {
                        0 => return Ok(()),
                        read => take(&part[..read]),
                    }
                }
            }))
            .await
    }
}

pub struct ServerConfig {
    pub language: &'static str,
    command: &'static str,
    args: &'static [&'static str],
    /// Each file extension and the ID that the protocol gives its language.
    ids: &'static [(&'static str, &'static str)],
    /// Files that mark a project's root.
    pub markers: &'static [&'static str],
    /// It hears that a file changed on disk from its client alone.
    pub told: bool,
}

const SERVERS: [ServerConfig; 5] = [
    ServerConfig {
        language: "swift", command: "sourcekit-lsp", args: &[], ids: &[("swift", "swift")],
        markers: &["Package.swift", "compile_commands.json", "buildServer.json"], told: true,
    },
    ServerConfig {
        language: "python", command: "pyright-langserver", args: &["--stdio"], ids: &[("py", "python"), ("pyi", "python")],
        markers: &["pyrightconfig.json", "pyproject.toml", "setup.py", "setup.cfg", "requirements.txt"], told: false,
    },
    ServerConfig {
        language: "typescript", command: "typescript-language-server", args: &["--stdio"],
        ids: &[
            ("ts", "typescript"), ("mts", "typescript"), ("cts", "typescript"), ("tsx", "typescriptreact"),
            ("js", "javascript"), ("mjs", "javascript"), ("cjs", "javascript"), ("jsx", "javascriptreact"),
        ],
        markers: &["tsconfig.json", "jsconfig.json", "package.json"], told: false,
    },
    ServerConfig {
        language: "go", command: "gopls", args: &[], ids: &[("go", "go")], markers: &["go.work", "go.mod"], told: true,
    },
    ServerConfig {
        language: "rust", command: "rust-analyzer", args: &[], ids: &[("rs", "rust")], markers: &["Cargo.toml"], told: false,
    },
];

impl ServerConfig {
    pub fn of(path: &str) -> Option<&'static Self> {
        SERVERS.iter().find(|server| server.id(path).is_some())
    }

    pub fn command(&self) -> &'static str {
        self.command
    }

    /// The extensions of its files.
    pub fn extensions(&self) -> impl Iterator<Item = &'static str> {
        self.ids.iter().map(|(extension, _)| *extension)
    }

    fn id(&self, path: &str) -> Option<&'static str> {
        let (_, extension) = path.rsplit_once('.')?;
        self.ids.iter().find(|(known, _)| extension.eq_ignore_ascii_case(known)).map(|(_, id)| *id)
    }

    /// `library` is the TypeScript compiler installed next to its server.
    fn options(&self, library: &str) -> Value {
        match self.language {
            // Indexing in the background builds the package.
            "swift" => json!({"backgroundIndexing": false}),
            "typescript" => json!({"tsserver": {"path": library}}),
            // Build scripts, procedural macros and `cargo check` all run the repository's code.
            "rust" => json!({
                "cargo": {"buildScripts": {"enable": false}},
                "procMacro": {"enable": false},
                "checkOnSave": false,
                "workspace": {"symbol": {"search": {"kind": "all_symbols"}}},
            }),
            _ => Value::Null,
        }
    }
}

/// A 0-based line and the UTF-16 column on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub line: usize,
    pub character: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    Definition(Position),
    References(Position),
    Symbols,
    /// The symbols of the whole project that have a name like this.
    Named(String),
    /// Every symbol of the file, with what it is inside.
    Declarations,
    /// What can be called by the name at this place.
    Callables(Position),
    /// What calls this one, and what it calls, by its [`Callable::handle`].
    Callers(Arc<str>),
    Callees(Arc<str>),
}

impl Question {
    /// A server that still reads its project answers these with a part of it.
    fn partial(&self) -> bool {
        matches!(self, Self::References(_) | Self::Callers(_) | Self::Callees(_))
    }

    fn of_calls(&self) -> bool {
        matches!(self, Self::Callables(_) | Self::Callers(_) | Self::Callees(_))
    }
}

/// A 1-based line of a file, by its absolute path on the host.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    pub path: String,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub kind: &'static str,
    /// 1-based.
    pub line: usize,
    pub depth: usize,
}

/// A symbol of a project, by its place there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedSymbol {
    pub name: String,
    pub kind: &'static str,
    pub place: Place,
}

/// A symbol of a file, by the names of what it is inside, the outermost first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    pub name: String,
    pub kind: &'static str,
    pub within: Vec<String>,
    /// Where its name is.
    pub at: Position,
    /// The first and the last line of all of it, 0-based.
    pub lines: [usize; 2],
}

/// A function as a server's call hierarchy knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Callable {
    pub name: String,
    pub kind: &'static str,
    /// Some servers put what it is inside here, others a signature or a module.
    pub detail: Option<String>,
    pub path: String,
    pub at: Position,
    pub lines: [usize; 2],
    /// What the server knows it by: its own words, sent back as they came.
    pub handle: Arc<str>,
}

/// One end of calls: who makes them or takes them, and their 1-based lines in the caller's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Calls {
    pub end: Callable,
    pub lines: Vec<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Places(Vec<Place>),
    Symbols(Vec<Symbol>),
    Named(Vec<NamedSymbol>),
    Declarations(Vec<Declared>),
    Callables(Vec<Callable>),
    Calls(Vec<Calls>),
}

impl Answer {
    fn is_empty(&self) -> bool {
        match self {
            Self::Places(places) => places.is_empty(),
            Self::Symbols(symbols) => symbols.is_empty(),
            Self::Named(symbols) => symbols.is_empty(),
            Self::Declarations(symbols) => symbols.is_empty(),
            Self::Callables(callables) => callables.is_empty(),
            Self::Calls(calls) => calls.is_empty(),
        }
    }
}

/// Why a server gave no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// It is not on the host.
    Missing,
    /// It answers nothing about calls.
    Unable,
    /// It said nothing in time, or ended.
    Silent,
    /// It refused the question, with these words.
    Refused(String),
}

/// Whose question it is. The user's newer question takes the place of the older one, and leaves that
/// of a call graph alone.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lane {
    User,
    Graph,
}

struct Ask {
    lane: Lane,
    question: Question,
    path: String,
    text: Arc<str>,
    deadline: Instant,
    /// How much longer it waits for a server that says that it is at work.
    patience: Duration,
    reply: Sender<Result<Answer, Trouble>>,
}

enum Order {
    Ask(Box<Ask>),
    /// These files changed on disk, or are gone.
    Changed(Vec<String>),
}

/// What a session is asked. It ends with the session, along with what the session did not come to: the channel
/// would keep that, and whoever asked it would wait until it is too late.
struct Orders(Receiver<Order>);

impl Drop for Orders {
    fn drop(&mut self) {
        self.0.close();
        while self.0.try_recv().is_ok() {}
    }
}

pub struct LanguageServer {
    orders: Sender<Order>,
    started: Instant,
    missing: Arc<AtomicBool>,
    /// Closed once it has ended, and the last line that it wrote about that.
    ended: Receiver<()>,
    said: Arc<OnceLock<String>>,
    /// Who asks for a call graph now: the others wait.
    turn: smol::lock::Mutex<()>,
}

impl LanguageServer {
    /// Starts `config`'s server for `project`. It runs until this is dropped, it is idle or it
    /// fails, and holds `alive` until its processes are gone.
    pub fn start(host: CodeHost, config: &'static ServerConfig, project: &str, repo: &str, alive: Sender<()>) -> Self {
        let args: Vec<&str> = [repo, project, config.command].into_iter().chain(config.args.iter().copied()).collect();
        Self::spawn(host.command(SERVE, &args), config, project, host.0.is_none(), alive)
    }

    fn spawn(command: Relay, config: &'static ServerConfig, project: &str, local: bool, alive: Sender<()>) -> Self {
        let (orders, queue) = channel::unbounded();
        let missing = Arc::new(AtomicBool::new(false));
        let (running, ended) = channel::bounded(1);
        let said = Arc::new(OnceLock::new());
        let (project, not_found, last) = (project.to_owned(), missing.clone(), said.clone());
        smol::spawn(async move {
            let end = command.run(|pipe| serve(pipe, config, project, local, queue, &not_found)).await;
            if let Err(error) = end {
                eprintln!("{}: {error}", config.command);
                if let TransportError::RelayEnded { said: Some(said), .. } = error {
                    let _ = last.set(said.trim_start_matches("error: ").to_owned());
                }
            }
            drop((running, alive));
        })
        .detach();
        Self { orders, started: Instant::now(), missing, ended, said, turn: smol::lock::Mutex::new(()) }
    }

    /// Whether to start another in its place: this one ended, but not for want of a server.
    pub fn gone(&self) -> bool {
        self.orders.is_closed() && !(self.missing.load(Ordering::Relaxed) && self.started.elapsed() < MISSING)
    }

    /// The answer about the file `path`, whose text is `text`, or None if the server has none
    /// `within` this long, whatever became of it. Dropping it gives up the question.
    pub fn ask(
        &self, question: Question, path: String, text: Arc<str>, within: Duration,
    ) -> impl Future<Output = Option<Answer>> + Send + use<> {
        let answer = self.send(Lane::User, question, path, text, within, Duration::ZERO);
        async move { answer.await.ok() }
    }

    /// As [`Self::ask`], for a call graph: its questions wait for one another, and a server that is
    /// still loading its project gets longer.
    pub async fn ask_for_graph(&self, question: Question, path: String, text: Arc<str>) -> Result<Answer, Trouble> {
        let _turn = self.turn.lock().await;
        let answer = self.send(Lane::Graph, question, path, text, GRAPH, LOADING).await;
        match answer {
            Err(Trouble::Silent) if self.missing.load(Ordering::Relaxed) => Err(Trouble::Missing),
            Err(Trouble::Silent) if self.orders.is_closed() => {
                let _ = self.ended.recv().await;
                Err(self.said.get().map_or(Trouble::Silent, |said| Trouble::Refused(said.clone())))
            }
            answer => answer,
        }
    }

    pub fn age(&self) -> Duration {
        self.started.elapsed()
    }

    /// Tells the server which files changed on disk since it may have read them.
    pub fn changed(&self, paths: Vec<String>) {
        if !paths.is_empty() {
            let _ = self.orders.try_send(Order::Changed(paths));
        }
    }

    fn send(
        &self, lane: Lane, question: Question, path: String, text: Arc<str>, within: Duration, patience: Duration,
    ) -> impl Future<Output = Result<Answer, Trouble>> + Send + use<> {
        let (reply, answer) = channel::bounded(1);
        let deadline = Instant::now() + within;
        let ask = Ask { lane, question, path, text, deadline, patience, reply };
        let sent = self.orders.try_send(Order::Ask(Box::new(ask))).is_ok();
        async move {
            let answered = async { answer.recv().await.unwrap_or(Err(Trouble::Silent)) };
            let late = async {
                // Room for what the server had found by the deadline.
                Timer::at(deadline + patience + RETRY).await;
                Err(Trouble::Silent)
            };
            if sent { future::or(answered, late).await } else { Err(Trouble::Silent) }
        }
    }
}

/// Splits what a server writes into messages.
#[derive(Default)]
struct Framer {
    buffer: Vec<u8>,
    /// The length of the message whose header has been read.
    length: Option<usize>,
}

impl Framer {
    fn line(&mut self) -> Result<Option<String>, &'static str> {
        let Some(end) = self.buffer.iter().take(MAX_HEADER).position(|&b| b == b'\n') else {
            return if self.buffer.len() < MAX_HEADER { Ok(None) } else { Err("invalid server greeting") };
        };
        let line = String::from_utf8_lossy(&self.buffer[..end]).into_owned();
        self.buffer.drain(..=end);
        Ok(Some(line))
    }

    fn next(&mut self) -> Result<Option<Vec<u8>>, &'static str> {
        let length = match self.length {
            Some(length) => length,
            None => {
                let head = &self.buffer[..self.buffer.len().min(MAX_HEADER)];
                let Some(end) = head.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
                    return if head.len() < MAX_HEADER { Ok(None) } else { Err("invalid message header") };
                };
                let length = std::str::from_utf8(&head[..end])
                    .ok()
                    .and_then(|header| {
                        header.split("\r\n").find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.trim().eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().ok())?
                        })
                    })
                    .ok_or("invalid message header")?;
                if length > MAX_MESSAGE {
                    return Err("message is too large");
                }
                self.buffer.drain(..end + 4);
                *self.length.insert(length)
            }
        };
        if self.buffer.len() < length {
            return Ok(None);
        }
        self.length = None;
        let rest = self.buffer.split_off(length);
        Ok(Some(std::mem::replace(&mut self.buffer, rest)))
    }
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow, default)]
    id: Option<&'a RawValue>,
    #[serde(borrow, default)]
    method: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    params: Option<&'a RawValue>,
    #[serde(borrow, default)]
    result: Option<&'a RawValue>,
    #[serde(default)]
    error: Option<Failure>,
}

#[derive(Deserialize)]
struct Failure {
    code: i64,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct Progress<'a> {
    #[serde(borrow)]
    token: &'a RawValue,
    value: ProgressValue,
}

#[derive(Deserialize)]
struct ProgressValue {
    #[serde(default)]
    kind: String,
}

#[derive(Clone, Copy, Deserialize)]
struct WirePosition {
    line: usize,
    #[serde(default)]
    character: usize,
}

#[derive(Clone, Copy, Deserialize)]
struct WireRange {
    start: WirePosition,
    end: Option<WirePosition>,
}

impl WireRange {
    fn at(self) -> Position {
        Position { line: self.start.line, character: self.start.character }
    }

    /// Its first and its last line. One that ends before a line starts has none of that.
    fn lines(self) -> [usize; 2] {
        let start = self.start.line;
        let last = self.end.map_or(start, |end| if end.character == 0 { end.line.saturating_sub(1) } else { end.line });
        [start, last.max(start)]
    }
}

/// A `Location` or a `LocationLink`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePlace {
    #[serde(alias = "targetUri")]
    uri: String,
    target_selection_range: Option<WireRange>,
    range: Option<WireRange>,
}

/// A `DocumentSymbol`, or a flat `SymbolInformation`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSymbol {
    name: String,
    kind: usize,
    range: Option<WireRange>,
    selection_range: Option<WireRange>,
    location: Option<WireLocation>,
    #[serde(default)]
    children: Option<Vec<WireSymbol>>,
}

#[derive(Deserialize)]
struct WireLocation {
    range: WireRange,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCallable {
    name: String,
    kind: usize,
    detail: Option<String>,
    uri: String,
    range: WireRange,
    selection_range: WireRange,
}

/// Who calls has `from`, and what is called has `to`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCalls<'a> {
    #[serde(borrow, alias = "to")]
    from: &'a RawValue,
    #[serde(default)]
    from_ranges: Vec<WireRange>,
}

/// A `SymbolInformation`, or a `WorkspaceSymbol` whose place has its range.
#[derive(Deserialize)]
struct WireNamed {
    name: String,
    kind: usize,
    location: WirePlace,
}

impl WirePlace {
    fn place(self) -> Option<Place> {
        let range = self.target_selection_range.or(self.range)?;
        Some(Place { path: file(&self.uri)?, line: range.start.line.saturating_add(1) })
    }
}

/// The absolute path of a file by its URI.
fn file(uri: &str) -> Option<String> {
    let path = media_file(uri.starts_with("file://").then_some(uri)?)?.into_owned();
    (path.starts_with('/') && !path.contains(['\n', '\0'])).then_some(path)
}

fn callable(raw: &RawValue) -> Option<Callable> {
    let wire: WireCallable = serde_json::from_str(raw.get()).ok()?;
    Some(Callable {
        name: wire.name,
        kind: kind(wire.kind),
        detail: wire.detail.filter(|detail| !detail.is_empty()),
        path: file(&wire.uri)?,
        at: wire.selection_range.at(),
        lines: wire.range.lines(),
        handle: raw.get().into(),
    })
}

fn kind(number: usize) -> &'static str {
    number.checked_sub(1).and_then(|kind| KINDS.get(kind)).copied().unwrap_or("symbol")
}

fn places(result: Option<&RawValue>) -> Option<Vec<Place>> {
    let Some(raw) = result.map(RawValue::get) else { return Some(Vec::new()) };
    let wire: Vec<WirePlace> = if raw.starts_with('[') {
        serde_json::from_str(raw).ok()?
    } else {
        vec![serde_json::from_str(raw).ok()?]
    };
    let mut places: Vec<_> = wire.into_iter().filter_map(WirePlace::place).collect();
    // Servers list a line twice for the two names of a re-export.
    places.sort_unstable();
    places.dedup();
    places.truncate(MAX_ANSWERS);
    Some(places)
}

const KINDS: [&str; 26] = [
    "file", "module", "namespace", "package", "class", "method", "property", "field", "constructor", "enum", "interface",
    "function", "variable", "constant", "string", "number", "boolean", "array", "object", "key", "null", "enum member",
    "struct", "event", "operator", "type parameter",
];

/// Every top-level symbol and the members of types and modules, but nothing inside a function.
fn outline(mut symbols: Vec<WireSymbol>, depth: usize, list: &mut Vec<Symbol>) {
    let line = |symbol: &WireSymbol| {
        symbol.selection_range.as_ref().or(symbol.location.as_ref().map(|at| &at.range)).map(|range| range.start.line)
    };
    symbols.sort_by_key(line);
    for symbol in symbols {
        let Some(line) = line(&symbol).filter(|_| list.len() < MAX_ANSWERS) else { continue };
        let kind = kind(symbol.kind);
        list.push(Symbol { name: symbol.name, kind, line: line.saturating_add(1), depth });
        if let Some(children) = symbol.children
            && matches!(kind, "module" | "namespace" | "package" | "class" | "enum" | "interface" | "object" | "struct")
        {
            outline(children, depth + 1, list);
        }
    }
}

fn declarations(symbols: Vec<WireSymbol>, within: &[String], list: &mut Vec<Declared>) {
    for symbol in symbols {
        let Some(range) = symbol.range.or(symbol.location.map(|at| at.range)) else { continue };
        if let Some(children) = symbol.children.filter(|children| !children.is_empty()) {
            // A symbol comes before what it holds.
            let at = list.len();
            declarations(children, &[within, std::slice::from_ref(&symbol.name)].concat(), list);
            list.insert(at, declared(symbol.name, symbol.kind, within, range, symbol.selection_range));
        } else {
            list.push(declared(symbol.name, symbol.kind, within, range, symbol.selection_range));
        }
    }
}

fn declared(name: String, number: usize, within: &[String], range: WireRange, named: Option<WireRange>) -> Declared {
    Declared { name, kind: kind(number), within: within.to_vec(), at: named.unwrap_or(range).at(), lines: range.lines() }
}

/// What a server's `result` says to `question`; None if it cannot be read.
pub(crate) fn answer(question: &Question, result: Option<&RawValue>) -> Option<Answer> {
    fn list<'a, T: Deserialize<'a>>(result: Option<&'a RawValue>) -> Option<Vec<T>> {
        result.map_or(Some(Vec::new()), |raw| serde_json::from_str(raw.get()).ok())
    }

    match question {
        Question::Declarations => {
            let mut found = Vec::new();
            declarations(list(result)?, &[], &mut found);
            Some(Answer::Declarations(found))
        }
        Question::Callables(_) => {
            Some(Answer::Callables(list::<&RawValue>(result)?.into_iter().filter_map(callable).collect()))
        }
        Question::Callers(_) | Question::Callees(_) => {
            let calls = list::<WireCalls<'_>>(result)?.into_iter().take(MAX_ANSWERS).filter_map(|calls| {
                let lines = calls.from_ranges.iter().map(|range| range.start.line.saturating_add(1)).collect();
                Some(Calls { end: callable(calls.from)?, lines })
            });
            Some(Answer::Calls(calls.collect()))
        }
        Question::Definition(_) | Question::References(_) => places(result).map(Answer::Places),
        Question::Symbols => {
            let mut list = Vec::new();
            if let Some(result) = result {
                outline(serde_json::from_str(result.get()).ok()?, 0, &mut list);
            }
            Some(Answer::Symbols(list))
        }
        Question::Named(_) => {
            let wire: Vec<WireNamed> = result.map_or(Some(Vec::new()), |raw| serde_json::from_str(raw.get()).ok())?;
            let symbols = wire.into_iter().take(MAX_ANSWERS)
                .filter_map(|symbol| {
                    Some(NamedSymbol { name: symbol.name, kind: kind(symbol.kind), place: symbol.location.place()? })
                });
            Some(Answer::Named(symbols.collect()))
        }
    }
}

/// The `file:` URL of `path`.
pub fn file_url(path: &str) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte.into());
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

struct Pending {
    ask: Ask,
    /// The request on its way.
    id: Option<u64>,
    /// When to ask again.
    retry: Option<Instant>,
    /// What a server that still loads its project has found so far.
    found: Option<Answer>,
}

struct Open {
    uri: String,
    text: u64,
    version: u64,
}

struct Session {
    config: &'static ServerConfig,
    project: String,
    local: bool,
    greeted: bool,
    ready: bool,
    /// It says that it knows what calls what.
    knows_calls: bool,
    last_id: u64,
    /// The question of each [`Lane`].
    pending: [Option<Pending>; 2],
    open: Option<Open>,
    /// The work that the server says it is doing.
    progress: HashSet<String>,
    quiet_since: Instant,
    last_used: Instant,
    unsent: Vec<u8>,
    sent: usize,
}

enum Event {
    Read(usize),
    Wrote(usize),
    Order(Order),
    Dropped,
    Wake,
}

impl Session {
    fn send(&mut self, message: &Value) {
        let body = message.to_string();
        if self.sent == self.unsent.len() {
            self.unsent.clear();
            self.sent = 0;
        }
        self.unsent.extend_from_slice(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes());
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.last_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": self.last_id, "method": method, "params": params}));
        self.last_id
    }

    fn initialize(&mut self, library: &str) {
        let root = file_url(&self.project);
        let name = self.project.rsplit('/').next().unwrap_or_default();
        let params = json!({
            "processId": self.local.then(std::process::id),
            "clientInfo": {"name": "easl"},
            "rootUri": root,
            "rootPath": self.project,
            "workspaceFolders": [{"uri": root, "name": name}],
            "initializationOptions": self.config.options(library),
            "capabilities": {
                "general": {"positionEncodings": ["utf-16"]},
                "window": {"workDoneProgress": true},
                "workspace": {"workspaceFolders": true},
                "textDocument": {
                    "synchronization": {"dynamicRegistration": false, "didSave": false},
                    "definition": {"linkSupport": true},
                    "references": {},
                    "callHierarchy": {"dynamicRegistration": false},
                    "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                },
            },
        });
        self.request("initialize", params);
    }

    /// Gives the server the text that the question is about: what is on disk may have changed.
    fn sync(&mut self, path: &str, text: &str) -> String {
        let uri = file_url(path);
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let hash = hasher.finish();
        match &mut self.open {
            Some(open) if open.uri == uri => {
                if open.text != hash {
                    open.text = hash;
                    open.version += 1;
                    let version = open.version;
                    self.notify("textDocument/didChange", json!({
                        "textDocument": {"uri": uri, "version": version}, "contentChanges": [{"text": text}],
                    }));
                }
            }
            open => {
                let before = open.replace(Open { uri: uri.clone(), text: hash, version: 1 });
                self.notify("textDocument/didOpen", json!({
                    "textDocument": {"uri": uri, "languageId": self.config.id(path), "version": 1, "text": text},
                }));
                if let Some(before) = before {
                    self.notify("textDocument/didClose", json!({"textDocument": {"uri": before.uri}}));
                }
            }
        }
        uri
    }

    fn put(&mut self, ask: Ask) {
        let lane = ask.lane;
        self.give_up(lane);
        self.last_used = Instant::now();
        self.pending[lane as usize] = Some(Pending { ask, id: None, retry: None, found: None });
        if self.ready {
            self.ask(lane);
        }
    }

    fn changed(&mut self, paths: &[String]) {
        // One that has not started reads them as they are.
        if self.ready {
            let changes: Vec<_> = paths.iter().map(|path| json!({"uri": file_url(path), "type": 2})).collect();
            self.notify("workspace/didChangeWatchedFiles", json!({"changes": changes}));
        }
    }

    fn ask(&mut self, lane: Lane) {
        let Some(mut pending) = self.pending[lane as usize].take() else { return };
        if pending.ask.question.of_calls() && !self.knows_calls {
            let _ = pending.ask.reply.try_send(Err(Trouble::Unable));
            return;
        }
        pending.retry = None;
        // The other lane may have opened another file since.
        let uri = self.sync(&pending.ask.path, &pending.ask.text);
        let mut params = json!({"textDocument": {"uri": uri}});
        let mut at = |position: Position| {
            params["position"] = json!({"line": position.line, "character": position.character});
        };
        let method = match &pending.ask.question {
            Question::Definition(position) => {
                at(*position);
                "textDocument/definition"
            }
            Question::References(position) => {
                at(*position);
                params["context"] = json!({"includeDeclaration": true});
                "textDocument/references"
            }
            Question::Symbols | Question::Declarations => "textDocument/documentSymbol",
            Question::Named(name) => {
                params = json!({"query": name});
                "workspace/symbol"
            }
            Question::Callables(position) => {
                at(*position);
                "textDocument/prepareCallHierarchy"
            }
            Question::Callers(handle) | Question::Callees(handle) => {
                params = json!({"item": serde_json::from_str::<Value>(handle).unwrap_or_default()});
                if matches!(pending.ask.question, Question::Callers(_)) { "callHierarchy/incomingCalls" } else { "callHierarchy/outgoingCalls" }
            }
        };
        pending.id = Some(self.request(method, params));
        self.pending[lane as usize] = Some(pending);
    }

    fn give_up(&mut self, lane: Lane) {
        if let Some(id) = self.pending[lane as usize].take().and_then(|pending| pending.id) {
            self.notify("$/cancelRequest", json!({"id": id}));
        }
    }

    fn settled(&self) -> bool {
        self.progress.is_empty() && self.quiet_since.elapsed() >= SETTLED
    }

    fn receive(&mut self, body: &[u8]) -> Result<(), &'static str> {
        // The framing still holds, so one that is not JSON costs only itself.
        let Ok(message) = serde_json::from_slice::<Message<'_>>(body) else { return Ok(()) };
        match (message.id, message.method) {
            (Some(id), Some(method)) => self.reply(id, &method),
            (None, Some(method)) if method == "$/progress" => {
                if let Some(progress) = message.params.and_then(|raw| serde_json::from_str::<Progress<'_>>(raw.get()).ok()) {
                    self.quiet_since = Instant::now();
                    let token = progress.token.get();
                    if progress.value.kind == "end" {
                        self.progress.remove(token);
                    } else if progress.value.kind == "begin" && self.progress.len() < MAX_PROGRESS {
                        self.progress.insert(token.to_owned());
                    }
                }
            }
            (Some(id), None) if !self.ready => {
                if id.get() == self.last_id.to_string() {
                    if message.error.is_some() {
                        return Err("the server refused to start");
                    }
                    #[derive(Deserialize)]
                    struct Started<'a> {
                        #[serde(borrow)]
                        capabilities: Capabilities<'a>,
                    }

                    #[derive(Deserialize)]
                    #[serde(rename_all = "camelCase")]
                    struct Capabilities<'a> {
                        #[serde(borrow)]
                        call_hierarchy_provider: Option<&'a RawValue>,
                    }

                    self.knows_calls = message.result
                        .and_then(|raw| serde_json::from_str::<Started<'_>>(raw.get()).ok())
                        .and_then(|started| started.capabilities.call_hierarchy_provider)
                        .is_some_and(|provider| provider.get() != "false");
                    self.ready = true;
                    self.quiet_since = Instant::now();
                    self.notify("initialized", json!({}));
                    self.ask(Lane::User);
                    self.ask(Lane::Graph);
                }
            }
            (Some(id), None) => self.answered(id.get(), message.result, message.error),
            (None, _) => {}
        }
        Ok(())
    }

    /// A server waits for these answers. This client has no settings and applies no edits.
    fn reply(&mut self, id: &RawValue, method: &str) {
        let result = match method {
            "workspace/applyEdit" => json!({"applied": false}),
            "window/workDoneProgress/create" | "window/showMessageRequest" | "client/registerCapability"
            | "client/unregisterCapability" | "workspace/workspaceFolders" => Value::Null,
            _ if method.ends_with("/refresh") => Value::Null,
            _ => {
                let error = json!({"code": -32601, "message": "unsupported"});
                return self.send(&json!({"jsonrpc": "2.0", "id": id, "error": error}));
            }
        };
        self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn answered(&mut self, id: &str, result: Option<&RawValue>, error: Option<Failure>) {
        let settled = self.settled();
        let Some(slot) = self.pending.iter_mut()
            .find(|slot| slot.as_ref().and_then(|pending| pending.id).is_some_and(|sent| sent.to_string() == id))
        else {
            return;
        };
        let Some(pending) = slot else { return };
        pending.id = None;
        let found = match error {
            // Cancelled by the server, or its content changed: it says to ask again.
            Some(Failure { code: -32802 | -32801, .. }) => None,
            Some(Failure { message, .. }) => {
                let _ = pending.ask.reply.try_send(Err(Trouble::Refused(message)));
                *slot = None;
                return;
            }
            None => match answer(&pending.ask.question, result) {
                Some(found) if settled => Some((found, true)),
                Some(found) => {
                    let whole = !found.is_empty() && !pending.ask.question.partial();
                    Some((found, whole))
                }
                None => {
                    *slot = None;
                    return;
                }
            },
        };
        match found {
            Some((found, true)) => {
                let _ = pending.ask.reply.try_send(Ok(found));
                *slot = None;
            }
            found => {
                if let Some((found, _)) = found.filter(|(found, _)| !found.is_empty()) {
                    pending.found = Some(found);
                }
                pending.retry = Some(Instant::now() + RETRY);
            }
        }
    }

    /// When it gives up on the question.
    fn deadline(&self, ask: &Ask) -> Instant {
        ask.deadline + if self.progress.is_empty() { Duration::ZERO } else { ask.patience }
    }

    /// When to act next if nothing happens before.
    fn wake(&self, started: Instant) -> Instant {
        let next = self.pending.iter().flatten().map(|pending| {
            let deadline = self.deadline(&pending.ask);
            pending.retry.map_or(deadline, |retry| retry.min(deadline))
        }).min();
        match next {
            Some(next) => next,
            None if self.ready => self.last_used + IDLE,
            None => started + START,
        }
    }

    /// Asks again or gives up; false once the server should end.
    fn wakened(&mut self, started: Instant) -> bool {
        let now = Instant::now();
        if !self.ready && now >= started + START {
            return false;
        }
        if self.pending.iter().all(Option::is_none) {
            return !self.ready || now < self.last_used + IDLE;
        }
        for lane in [Lane::User, Lane::Graph] {
            let Some(pending) = &self.pending[lane as usize] else { continue };
            let deadline = self.deadline(&pending.ask);
            let Some(pending) = &mut self.pending[lane as usize] else { continue };
            if pending.ask.reply.is_closed() {
                self.give_up(lane);
            } else if now >= deadline {
                let found = pending.found.take();
                let hung = self.ready && found.is_none() && pending.id.is_some() && self.progress.is_empty();
                if let Some(found) = found {
                    let _ = pending.ask.reply.try_send(Ok(found));
                }
                self.give_up(lane);
                if hung {
                    return false;
                }
            } else if pending.retry.is_some_and(|retry| now >= retry) {
                self.ask(lane);
            }
        }
        true
    }
}

async fn serve(
    pipe: impl io::AsyncRead + io::AsyncWrite + Unpin, config: &'static ServerConfig, project: String, local: bool,
    orders: Receiver<Order>, missing: &AtomicBool,
) -> Result<(), TransportError> {
    let failed = |reason: &'static str| io_error("language server")(io::Error::new(io::ErrorKind::InvalidData, reason));
    let started = Instant::now();
    let mut session = Session {
        config, project, local, greeted: false, ready: false, knows_calls: false, last_id: 0, pending: [None, None], open: None,
        progress: HashSet::new(), quiet_since: started, last_used: started, unsent: Vec::new(), sent: 0,
    };
    // Closed before the session drops its question, so that whoever asked sees that the server is gone.
    let orders = Orders(orders);
    let (mut reader, mut writer) = io::split(pipe);
    let mut framer = Framer::default();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let event = {
            let unsent = &session.unsent[session.sent..];
            let read = async { reader.read(&mut chunk).await.map(Event::Read) };
            let write = async {
                if unsent.is_empty() { future::pending::<()>().await }
                writer.write(unsent).await.map(Event::Wrote)
            };
            let order = async { Ok(orders.0.recv().await.map_or(Event::Dropped, Event::Order)) };
            let wake = async {
                Timer::at(session.wake(started)).await;
                Ok(Event::Wake)
            };
            future::race(future::race(read, write), future::race(order, wake)).await.map_err(io_error("language server"))?
        };
        match event {
            Event::Read(0) => {
                missing.store(!session.greeted, Ordering::Relaxed);
                // It may have said why.
                return if session.greeted { Err(failed("the server ended")) } else { Ok(()) };
            }
            Event::Read(read) => {
                framer.buffer.extend_from_slice(&chunk[..read]);
                if !session.greeted {
                    let Some(line) = framer.line().map_err(failed)? else { continue };
                    let library = line.strip_prefix("easl ").ok_or("invalid server greeting").map_err(failed)?;
                    session.greeted = true;
                    session.initialize(library);
                }
                while let Some(body) = framer.next().map_err(failed)? {
                    session.receive(&body).map_err(failed)?;
                }
                if session.unsent.len() - session.sent > MAX_UNSENT {
                    return Err(failed("the server stopped reading"));
                }
            }
            Event::Wrote(wrote) => session.sent += wrote,
            Event::Order(Order::Ask(ask)) => session.put(*ask),
            Event::Order(Order::Changed(paths)) => session.changed(&paths),
            Event::Dropped => break,
            Event::Wake if session.wakened(started) => {}
            Event::Wake => break,
        }
    }
    if session.ready {
        session.request("shutdown", Value::Null);
        session.send(&json!({"jsonrpc": "2.0", "method": "exit"}));
        let farewell = async {
            if writer.write_all(&session.unsent[session.sent..]).await.is_ok() {
                while matches!(reader.read(&mut chunk).await, Ok(1..)) {}
            }
        };
        future::or(farewell, async { Timer::after(FAREWELL).await; }).await;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use smol::net::unix::UnixStream;

    const GO: &ServerConfig = &SERVERS[3];

    fn frame(body: &str) -> Vec<u8> {
        format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
    }

    fn at(path: &str, line: usize) -> Value {
        json!({"uri": path, "range": {"start": {"line": line, "character": 0}, "end": {"line": line, "character": 1}}})
    }

    /// The server's end of a session.
    struct Fake {
        stream: UnixStream,
        framer: Framer,
    }

    impl Fake {
        fn start() -> (LanguageServer, Self, Receiver<()>) {
            let (client, stream) = UnixStream::pair().unwrap();
            let (orders, queue) = channel::unbounded();
            let (alive, gone) = channel::bounded(1);
            let missing = Arc::new(AtomicBool::new(false));
            let not_found = missing.clone();
            smol::spawn(async move {
                let _ = serve(client, GO, "/src/app dir".into(), true, queue, &not_found).await;
                drop(alive);
            })
            .detach();
            let server = LanguageServer {
                orders, started: Instant::now(), missing, ended: gone.clone(), said: Arc::default(), turn: smol::lock::Mutex::new(()),
            };
            (server, Self { stream, framer: Framer::default() }, gone)
        }

        async fn next(&mut self) -> Value {
            loop {
                if let Some(body) = self.framer.next().unwrap() {
                    return serde_json::from_slice(&body).unwrap();
                }
                let mut chunk = [0; 512];
                let read = self.stream.read(&mut chunk).await.unwrap();
                assert!(read > 0, "the client hung up");
                self.framer.buffer.extend_from_slice(&chunk[..read]);
            }
        }

        /// The next message of this method, past any other.
        async fn until(&mut self, method: &str) -> Value {
            loop {
                let message = self.next().await;
                if message["method"] == method {
                    return message;
                }
            }
        }

        async fn say(&mut self, message: Value) {
            // Each message arrives in pieces that split its header and its text.
            for part in frame(&message.to_string()).chunks(19) {
                self.stream.write_all(part).await.unwrap();
                future::yield_now().await;
            }
        }

        /// Whether the client asks nothing more for a while.
        async fn quiet(&mut self) -> bool {
            let mut chunk = [0; 4096];
            let read = async { Some(self.stream.read(&mut chunk).await.unwrap()) };
            let read = future::or(read, async { Timer::after(RETRY * 2).await; None }).await;
            self.framer.buffer.extend_from_slice(&chunk[..read.unwrap_or(0)]);
            read.is_none()
        }

        async fn answer(&mut self, to: &Value, result: Value) {
            self.say(json!({"jsonrpc": "2.0", "id": to["id"], "result": result})).await;
        }
    }

    #[test]
    fn messages_survive_any_split_and_unusable_headers_are_refused() {
        let bodies = ["{\"a\":\"é🦀\"}", "", "{}"];
        let stream = bodies.map(frame).concat();
        for size in [1, 2, 7, stream.len()] {
            let mut framer = Framer::default();
            let mut found = Vec::new();
            for part in stream.chunks(size) {
                framer.buffer.extend_from_slice(part);
                while let Some(body) = framer.next().unwrap() {
                    found.push(String::from_utf8(body).unwrap());
                }
            }
            assert_eq!(found, bodies, "in parts of {size}");
        }
        let long = format!("X: {}", "a".repeat(MAX_HEADER));
        let huge = format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE + 1);
        for bad in ["X: 1\r\n\r\n{}", "Content-Length: -2\r\n\r\n{}", "Content-Length: two\r\n\r\n", &long, &huge] {
            let mut framer = Framer { buffer: bad.into(), length: None };
            assert!(framer.next().is_err(), "{bad:.40}");
        }
    }

    #[test]
    fn a_loading_server_is_asked_again_and_reads_the_text_of_each_question() {
        smol::block_on(async {
            let (server, mut fake, gone) = Fake::start();
            let position = Position { line: 2, character: 9 };
            let within = Duration::from_secs(10);
            let first = server.ask(Question::References(position), "/src/app dir/été.go".into(), "one".into(), within);
            let serve = async {
                fake.stream.write_all(b"easl \n").await.unwrap();
                let start = fake.next().await;
                assert_eq!(start["params"]["rootUri"], "file:///src/app%20dir");
                fake.answer(&start, json!({"capabilities": {}})).await;
                let open = fake.until("textDocument/didOpen").await;
                assert_eq!(open["params"]["textDocument"],
                    json!({"uri": "file:///src/app%20dir/%C3%A9t%C3%A9.go", "languageId": "go", "version": 1, "text": "one"}));
                let ask = fake.until("textDocument/references").await;
                assert_eq!(ask["params"]["position"], json!({"line": 2, "character": 9}));
                fake.say(json!({"jsonrpc": "2.0", "id": "x", "method": "workspace/applyEdit", "params": {}})).await;
                fake.say(json!({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": 1, "value": {"kind": "begin"}}})).await;
                fake.stream.write_all(&frame("not json")).await.unwrap();
                fake.answer(&ask, json!([at("file:///src/a.go", 1)])).await;
                assert_eq!(fake.next().await, json!({"jsonrpc": "2.0", "id": "x", "result": {"applied": false}}));
                fake.say(json!({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": 1, "value": {"kind": "end"}}})).await;
                loop {
                    let ask = fake.until("textDocument/references").await;
                    let more = [at("file:///src/b%20c.go", 4), at("file:///src/a.go", 1), at("file:///src/a.go", 1), at("jar:x", 1)];
                    fake.answer(&ask, json!(more)).await;
                    if fake.quiet().await { break; }
                }
            };
            let (first, ()) = future::zip(first, serve).await;
            let place = |path: &str, line| Place { path: path.into(), line };
            assert_eq!(first, Some(Answer::Places(vec![place("/src/a.go", 2), place("/src/b c.go", 5)])));

            // The file changed meanwhile, and the link form of a definition names its target.
            let second = server.ask(Question::Definition(position), "/src/app dir/été.go".into(), "two".into(), within);
            let serve = async {
                let change = fake.until("textDocument/didChange").await;
                assert_eq!(change["params"]["contentChanges"], json!([{"text": "two"}]));
                assert_eq!(change["params"]["textDocument"]["version"], 2);
                let ask = fake.until("textDocument/definition").await;
                let start = |line| json!({"start": {"line": line, "character": 0}, "end": {"line": 99, "character": 0}});
                fake.answer(&ask, json!([{
                    "targetUri": "file:///src/a.go", "targetRange": start(6), "targetSelectionRange": start(7),
                }])).await;
            };
            let (second, ()) = future::zip(second, serve).await;
            assert_eq!(second, Some(Answer::Places(vec![place("/src/a.go", 8)])));

            drop(server);
            fake.until("shutdown").await;
            fake.until("exit").await;
            drop(fake);
            assert!(gone.recv().await.is_err());
        });
    }

    #[test]
    fn the_user_and_a_graph_ask_at_the_same_time_and_each_gets_its_answer() {
        smol::block_on(async {
            let (server, mut fake, _gone) = Fake::start();
            let range = |line: usize| json!({"start": {"line": line, "character": 0}, "end": {"line": line, "character": 4}});
            let item = |name: &str, line| {
                json!({"name": name, "kind": 12, "uri": "file:///src/a.go", "range": range(line), "selectionRange": range(line), "data": 7})
            };
            let graph = server.ask_for_graph(Question::Callers(item("total", 8).to_string().into()), "/src/a.go".into(), "a".into());
            let position = Position { line: 0, character: 0 };
            let user = server.ask(Question::Definition(position), "/src/b.go".into(), "b".into(), Duration::from_secs(10));
            let serve = async {
                fake.stream.write_all(b"easl \n").await.unwrap();
                let start = fake.next().await;
                fake.answer(&start, json!({"capabilities": {"callHierarchyProvider": true}})).await;
                loop {
                    let ask = fake.next().await;
                    let answer = match ask["method"].as_str() {
                        Some("callHierarchy/incomingCalls") => {
                            assert_eq!(ask["params"]["item"], item("total", 8));
                            json!([{"from": item("pay", 1), "fromRanges": [range(3), range(5)]}])
                        }
                        Some("textDocument/definition") => json!([at("file:///src/a.go", 8)]),
                        _ => continue,
                    };
                    fake.answer(&ask, answer).await;
                }
            };
            let (graph, user) = future::or(future::zip(graph, user), serve).await;
            assert_eq!(user, Some(Answer::Places(vec![Place { path: "/src/a.go".into(), line: 9 }])));
            let Ok(Answer::Calls(calls)) = graph else { panic!("no calls") };
            let [Calls { end, lines }] = &calls[..] else { panic!("{} callers", calls.len()) };
            assert_eq!((end.name.as_str(), end.path.as_str(), end.at.line, &lines[..]), ("pay", "/src/a.go", 1, &[4, 6][..]));
            // What the server is asked next about it is all that it said itself.
            assert_eq!(serde_json::from_str::<Value>(&end.handle).unwrap(), item("pay", 1));

            let (server, mut fake, _gone) = Fake::start();
            let graph = server.ask_for_graph(Question::Callables(position), "/src/a.go".into(), "a".into());
            let serve = async {
                fake.stream.write_all(b"easl \n").await.unwrap();
                let start = fake.next().await;
                fake.answer(&start, json!({"capabilities": {}})).await;
                future::pending().await
            };
            assert!(matches!(future::or(graph, serve).await, Err(Trouble::Unable)));
        });
    }

    #[test]
    fn symbols_come_in_source_order_without_what_functions_hold() {
        let range = |line: usize| json!({"start": {"line": line, "character": 0}, "end": {"line": line, "character": 1}});
        let raw = serde_json::value::to_raw_value(&json!([
            {"name": "main", "kind": 12, "range": range(9), "selectionRange": range(9),
             "children": [{"name": "local", "kind": 13, "range": range(10), "selectionRange": range(10)}]},
            {"name": "Shape", "kind": 23, "range": range(0), "selectionRange": range(1),
             "children": [{"name": "side", "kind": 8, "range": range(2), "selectionRange": range(2), "children": null}]},
            {"name": "FLAT", "kind": 99, "location": {"uri": "file:///a", "range": range(4)}},
        ]))
        .unwrap();
        let Some(Answer::Symbols(list)) = answer(&Question::Symbols, Some(&raw)) else { panic!("no symbols") };
        let list: Vec<_> = list.iter().map(|s| (s.name.as_str(), s.kind, s.line, s.depth)).collect();
        assert_eq!(list, [("Shape", "struct", 2, 0), ("side", "field", 3, 1), ("FLAT", "symbol", 5, 0), ("main", "function", 10, 0)]);
    }

    #[test]
    fn a_projects_symbols_are_those_with_a_place() {
        let raw = serde_json::value::to_raw_value(&json!([
            {"name": "Shape", "kind": 23, "location": at("file:///src/a%20b.rs", 3), "containerName": "shapes"},
            {"name": "unplaced", "kind": 12, "location": {"uri": "file:///src/a.rs"}},
            {"name": "elsewhere", "kind": 12, "location": at("untitled:1", 1)},
        ]))
        .unwrap();
        let place = Place { path: "/src/a b.rs".into(), line: 4 };
        assert_eq!(answer(&Question::Named("shape".into()), Some(&raw)),
            Some(Answer::Named(vec![NamedSymbol { name: "Shape".into(), kind: "struct", place }])));
    }

    #[test]
    fn a_missing_dead_or_silent_server_gives_no_answer_in_time_and_leaves_no_process() {
        smol::block_on(async {
            for (script, gone_after) in [
                ("exit 127", false),
                ("printf 'easl \\n'; exit 1", true),
                ("printf 'easl \\n'; printf 'Content-Length: 99999999\\r\\n\\r\\n'; exec sleep 600", true),
                ("printf 'easl \\n'; exec sleep 600", false),
            ] {
                let (alive, gone) = channel::bounded(1);
                let started = Instant::now();
                let server = LanguageServer::spawn(Relay::local_script(script, &[]), GO, "/", true, alive);
                let within = Duration::from_millis(400);
                assert_eq!(server.ask(Question::Symbols, "/a.go".into(), "".into(), within).await, None, "{script}");
                assert!(started.elapsed() < Duration::from_secs(5), "{script}");
                assert_eq!(server.gone(), gone_after, "{script}");
                drop(server);
                let ended = async { gone.recv().await.is_err() };
                assert!(future::or(ended, async { Timer::after(Duration::from_secs(5)).await; false }).await, "{script}");
            }
        });
    }

    #[test]
    fn a_question_that_a_server_ends_before_is_given_up_at_once() {
        smol::block_on(async {
            let (server, fake, _gone) = Fake::start();
            // The session finds the end and the question at the same time, and may take the end first.
            drop(fake);
            let answer = server.ask(Question::Symbols, "/a.go".into(), "".into(), Duration::from_secs(60));
            let late = async { Timer::after(Duration::from_secs(20)).await; panic!("it waits for a server that ended") };
            assert_eq!(future::or(answer, late).await, None);
        });
    }

    #[test]
    fn a_graph_hears_what_a_server_said_as_it_ended() {
        smol::block_on(async {
            for (script, trouble) in [
                ("exit 127", Trouble::Missing),
                ("printf 'easl \\n'; echo 'error: no such toolchain' >&2; exit 1", Trouble::Refused("no such toolchain".into())),
                ("printf 'easl \\n'; exit 0", Trouble::Silent),
            ] {
                let started = Instant::now();
                let server = LanguageServer::spawn(Relay::local_script(script, &[]), GO, "/", true, channel::bounded(1).0);
                assert_eq!(server.ask_for_graph(Question::Declarations, "/a.go".into(), "".into()).await, Err(trouble), "{script}");
                assert!(started.elapsed() < Duration::from_secs(30), "{script}");
            }
        });
    }

    #[test]
    fn a_server_comes_from_the_path_but_never_from_the_repository() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for (folder, says) in [("repo/bin", "repository"), ("tools", "tools")] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            let program = root.join(folder).join("gopls");
            std::fs::write(&program, format!("#!/bin/sh\necho {says} \"$PWD\" \"$PATH\"\n")).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let root = root.to_str().unwrap();
        let repo = format!("{root}/repo");
        let run = |path: &str| {
            let done = std::process::Command::new("/bin/sh")
                .args(["-c", SERVE, "easl", &repo, &repo, "gopls"])
                .env("SHELL", "/bin/false")
                .env("PATH", path)
                .current_dir(&repo)
                .output()
                .unwrap();
            (done.status.code(), String::from_utf8(done.stdout).unwrap())
        };
        let path = format!("{root}/repo/bin:bin:{root}/tools:/usr/bin:/bin");
        assert_eq!(run(&path), (Some(0), format!("easl \ntools {repo} {root}/tools:/usr/bin:/bin\n")));
        assert_eq!(run(&format!("{root}/repo/bin:bin:/usr/bin:/bin")), (Some(127), String::new()));
    }
}
