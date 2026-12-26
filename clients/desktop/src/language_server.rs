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
        Arc,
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
}

const SERVERS: [ServerConfig; 5] = [
    ServerConfig {
        language: "swift", command: "sourcekit-lsp", args: &[], ids: &[("swift", "swift")],
        markers: &["Package.swift", "compile_commands.json", "buildServer.json"],
    },
    ServerConfig {
        language: "python", command: "pyright-langserver", args: &["--stdio"], ids: &[("py", "python"), ("pyi", "python")],
        markers: &["pyrightconfig.json", "pyproject.toml", "setup.py", "setup.cfg", "requirements.txt"],
    },
    ServerConfig {
        language: "typescript", command: "typescript-language-server", args: &["--stdio"],
        ids: &[
            ("ts", "typescript"), ("mts", "typescript"), ("cts", "typescript"), ("tsx", "typescriptreact"),
            ("js", "javascript"), ("mjs", "javascript"), ("cjs", "javascript"), ("jsx", "javascriptreact"),
        ],
        markers: &["tsconfig.json", "jsconfig.json", "package.json"],
    },
    ServerConfig {
        language: "go", command: "gopls", args: &[], ids: &[("go", "go")], markers: &["go.work", "go.mod"],
    },
    ServerConfig {
        language: "rust", command: "rust-analyzer", args: &[], ids: &[("rs", "rust")], markers: &["Cargo.toml"],
    },
];

impl ServerConfig {
    pub fn of(path: &str) -> Option<&'static Self> {
        SERVERS.iter().find(|server| server.id(path).is_some())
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

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Places(Vec<Place>),
    Symbols(Vec<Symbol>),
    Named(Vec<NamedSymbol>),
}

impl Answer {
    fn is_empty(&self) -> bool {
        match self {
            Self::Places(places) => places.is_empty(),
            Self::Symbols(symbols) => symbols.is_empty(),
            Self::Named(symbols) => symbols.is_empty(),
        }
    }
}

struct Ask {
    question: Question,
    path: String,
    text: String,
    deadline: Instant,
    reply: Sender<Answer>,
}

pub struct LanguageServer {
    asks: Sender<Ask>,
    started: Instant,
    missing: Arc<AtomicBool>,
}

impl LanguageServer {
    /// Starts `config`'s server for `project`. It runs until this is dropped, it is idle or it
    /// fails, and holds `alive` until its processes are gone.
    pub fn start(host: CodeHost, config: &'static ServerConfig, project: &str, repo: &str, alive: Sender<()>) -> Self {
        let args: Vec<&str> = [repo, project, config.command].into_iter().chain(config.args.iter().copied()).collect();
        Self::spawn(host.command(SERVE, &args), config, project, host.0.is_none(), alive)
    }

    fn spawn(command: Relay, config: &'static ServerConfig, project: &str, local: bool, alive: Sender<()>) -> Self {
        // A newer question takes the place of one that no one has taken yet.
        let (asks, queue) = channel::bounded(1);
        let missing = Arc::new(AtomicBool::new(false));
        let (project, not_found) = (project.to_owned(), missing.clone());
        smol::spawn(async move {
            let ended = command.run(|pipe| serve(pipe, config, project, local, queue, &not_found)).await;
            if let Err(error) = ended {
                eprintln!("{}: {error}", config.command);
            }
            drop(alive);
        })
        .detach();
        Self { asks, started: Instant::now(), missing }
    }

    /// Whether to start another in its place: this one ended, but not for want of a server.
    pub fn gone(&self) -> bool {
        self.asks.is_closed() && !(self.missing.load(Ordering::Relaxed) && self.started.elapsed() < MISSING)
    }

    /// The answer about the file `path`, whose text is `text`, or None if the server has none
    /// `within` this long, whatever became of it. Dropping it gives up the question.
    pub fn ask(
        &self, question: Question, path: String, text: String, within: Duration,
    ) -> impl Future<Output = Option<Answer>> + Send + use<> {
        let (reply, answer) = channel::bounded(1);
        let deadline = Instant::now() + within;
        let sent = self.asks.force_send(Ask { question, path, text, deadline, reply }).is_ok();
        async move {
            let answered = async { answer.recv().await.ok() };
            let late = async {
                // Room for what the server had found by the deadline.
                Timer::at(deadline + RETRY).await;
                None
            };
            if sent { future::or(answered, late).await } else { None }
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

#[derive(Deserialize)]
struct WirePosition {
    line: usize,
}

#[derive(Deserialize)]
struct WireRange {
    start: WirePosition,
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
    selection_range: Option<WireRange>,
    location: Option<WireLocation>,
    #[serde(default)]
    children: Option<Vec<WireSymbol>>,
}

#[derive(Deserialize)]
struct WireLocation {
    range: WireRange,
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
        let path = media_file(self.uri.starts_with("file://").then_some(self.uri.as_str())?)?.into_owned();
        let range = self.target_selection_range.or(self.range)?;
        (path.starts_with('/') && !path.contains(['\n', '\0']))
            .then(|| Place { path, line: range.start.line.saturating_add(1) })
    }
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

fn answer(question: &Question, result: Option<&RawValue>) -> Option<Answer> {
    match question {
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

fn uri(path: &str) -> String {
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
    last_id: u64,
    pending: Option<Pending>,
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
    Ask(Box<Ask>),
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
        let root = uri(&self.project);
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
                    "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                },
            },
        });
        self.request("initialize", params);
    }

    /// Gives the server the text that the question is about: what is on disk may have changed.
    fn sync(&mut self, path: &str, text: String) -> String {
        let uri = uri(path);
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
        self.give_up();
        self.last_used = Instant::now();
        self.pending = Some(Pending { ask, id: None, retry: None, found: None });
        if self.ready {
            self.ask();
        }
    }

    fn ask(&mut self) {
        let Some(mut pending) = self.pending.take() else { return };
        let uri = if pending.retry.take().is_some() {
            uri(&pending.ask.path)
        } else {
            let text = std::mem::take(&mut pending.ask.text);
            self.sync(&pending.ask.path, text)
        };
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
            Question::Symbols => "textDocument/documentSymbol",
            Question::Named(name) => {
                params = json!({"query": name});
                "workspace/symbol"
            }
        };
        pending.id = Some(self.request(method, params));
        self.pending = Some(pending);
    }

    fn give_up(&mut self) {
        if let Some(id) = self.pending.take().and_then(|pending| pending.id) {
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
                    self.ready = true;
                    self.quiet_since = Instant::now();
                    self.notify("initialized", json!({}));
                    self.ask();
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
        let Some(pending) = self.pending.as_mut().filter(|pending| pending.id.is_some_and(|sent| sent.to_string() == id))
        else {
            return;
        };
        pending.id = None;
        let found = match error {
            // Cancelled by the server, or its content changed: it says to ask again.
            Some(Failure { code: -32802 | -32801 }) => None,
            Some(_) => {
                self.pending = None;
                return;
            }
            None => match answer(&pending.ask.question, result) {
                Some(found) if settled => Some((found, true)),
                Some(found) => {
                    // Until the project is loaded, references may miss files.
                    let whole = !found.is_empty() && !matches!(pending.ask.question, Question::References(_));
                    Some((found, whole))
                }
                None => {
                    self.pending = None;
                    return;
                }
            },
        };
        match found {
            Some((found, true)) => {
                let _ = pending.ask.reply.try_send(found);
                self.pending = None;
            }
            found => {
                if let Some((found, _)) = found.filter(|(found, _)| !found.is_empty()) {
                    pending.found = Some(found);
                }
                pending.retry = Some(Instant::now() + RETRY);
            }
        }
    }

    /// When to act next if nothing happens before.
    fn wake(&self, started: Instant) -> Instant {
        match &self.pending {
            Some(pending) => pending.retry.map_or(pending.ask.deadline, |retry| retry.min(pending.ask.deadline)),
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
        let Some(pending) = &mut self.pending else { return !self.ready };
        if pending.ask.reply.is_closed() {
            self.give_up();
        } else if now >= pending.ask.deadline {
            let found = pending.found.take();
            let hung = self.ready && found.is_none() && pending.id.is_some() && self.progress.is_empty();
            if let Some(found) = found {
                let _ = pending.ask.reply.try_send(found);
            }
            self.give_up();
            return !hung;
        } else if pending.retry.is_some_and(|retry| now >= retry) {
            self.ask();
        }
        true
    }
}

async fn serve(
    pipe: impl io::AsyncRead + io::AsyncWrite + Unpin, config: &'static ServerConfig, project: String, local: bool,
    asks: Receiver<Ask>, missing: &AtomicBool,
) -> Result<(), TransportError> {
    let failed = |reason: &'static str| io_error("language server")(io::Error::new(io::ErrorKind::InvalidData, reason));
    let started = Instant::now();
    let mut session = Session {
        config, project, local, greeted: false, ready: false, last_id: 0, pending: None, open: None,
        progress: HashSet::new(), quiet_since: started, last_used: started, unsent: Vec::new(), sent: 0,
    };
    // Closed before the session drops its question, so that whoever asked sees that the server is gone.
    let asks = asks;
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
            let ask = async {
                Ok(asks.recv().await.map_or(Event::Dropped, |ask| Event::Ask(Box::new(ask))))
            };
            let wake = async {
                Timer::at(session.wake(started)).await;
                Ok(Event::Wake)
            };
            future::race(future::race(read, write), future::race(ask, wake)).await.map_err(io_error("language server"))?
        };
        match event {
            Event::Read(0) => {
                missing.store(!session.greeted, Ordering::Relaxed);
                return Ok(());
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
            Event::Ask(ask) => session.put(*ask),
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
            let (asks, queue) = channel::bounded(1);
            let (alive, gone) = channel::bounded(1);
            let missing = Arc::new(AtomicBool::new(false));
            let not_found = missing.clone();
            smol::spawn(async move {
                let _ = serve(client, GO, "/src/app dir".into(), true, queue, &not_found).await;
                drop(alive);
            })
            .detach();
            (LanguageServer { asks, started: Instant::now(), missing }, Self { stream, framer: Framer::default() }, gone)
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
                assert_eq!(server.ask(Question::Symbols, "/a.go".into(), String::new(), within).await, None, "{script}");
                assert!(started.elapsed() < Duration::from_secs(5), "{script}");
                assert_eq!(server.gone(), gone_after, "{script}");
                drop(server);
                let ended = async { gone.recv().await.is_err() };
                assert!(future::or(ended, async { Timer::after(Duration::from_secs(5)).await; false }).await, "{script}");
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
