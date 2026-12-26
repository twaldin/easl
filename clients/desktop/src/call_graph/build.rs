//! Builds a call graph from what a language server knows: the root function, and what calls it or what it
//! calls, `depth` levels out and one more behind each node that is expanded. Only functions in the files of
//! the root's checkout are nodes. Each is found by its symbol again at every build, so that it stays the same
//! node wherever its code moves.

use super::{Aim, Direction, Edge, Excerpt, Graph, Lines, Node, Spec};
use crate::transport::{Callable, Calls, CodeAnswer, Declared, Question};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::Arc,
    time::Duration,
};

/// How many functions a graph shows. It only counts the others.
const MAX_NODES: usize = 60;
const MAX_EXCERPT: usize = 3;
/// How many files that look to declare a name are read for it.
const MAX_DECLARING: usize = 8;
/// How long a server that knows nothing yet is asked again, and how often.
const LOADING: Duration = Duration::from_secs(45);
const AGAIN: Duration = Duration::from_millis(1500);
const CALLABLE: [&str; 3] = ["method", "constructor", "function"];

/// The files that a graph is of, all by their real paths on the board's host, and who knows them there.
/// An error is one line for the tile.
pub trait Code: Sync {
    /// The board's root, and the folder whose functions are nodes: the root, or its place in another worktree.
    fn root(&self) -> &str;
    fn scope(&self) -> &str;
    /// The text of each file, or none for one that is gone.
    fn texts(&self, paths: &[String]) -> impl Future<Output = Result<Vec<Option<Arc<str>>>, String>> + Send;
    /// What the language server of the project around `home` says of the file `path`.
    fn ask(&self, home: &str, path: &str, text: Arc<str>, question: Question) -> impl Future<Output = Result<CodeAnswer, String>> + Send;
    /// The files with a line that looks to declare `name`.
    fn declaring(&self, name: &str) -> impl Future<Output = Result<Vec<String>, String>> + Send;
    /// One file of each project that has the word `name`.
    fn projects(&self, name: &str) -> impl Future<Output = Result<Vec<String>, String>> + Send;
    fn pause(&self, time: Duration) -> impl Future<Output = ()> + Send;
}

/// The graph that `spec` asks for. `path` is the real path of its file, if it names one or if `previous`, the
/// graph that the tile had, does. It never fails: the graph says in its `error` what went wrong.
pub async fn build(spec: &Spec, previous: Option<Graph>, path: Option<String>, code: &impl Code) -> Graph {
    let previous = previous.filter(|graph| graph.aim == spec.aim);
    let mut session = Session { code, home: String::new(), files: HashMap::new(), shifts: HashMap::new() };
    match session.graph(spec, previous.as_ref(), path).await {
        Ok((mut graph, vanished)) => {
            if let Some(previous) = previous {
                graph.keep(previous, &vanished);
            }
            graph
        }
        Err(Failure::RootGone(reason)) if previous.is_some() => Graph::stalled(previous.unwrap(), reason),
        Err(Failure::RootGone(reason) | Failure::Unresolved(reason)) => Graph::failed(&spec.aim, previous, reason),
    }
}

enum Failure {
    /// The root is no longer declared where it was.
    RootGone(String),
    Unresolved(String),
}

impl From<String> for Failure {
    fn from(reason: String) -> Self {
        Self::Unresolved(reason)
    }
}

fn unresolved<T>(reason: impl Into<String>) -> Result<T, Failure> {
    Err(Failure::Unresolved(reason.into()))
}

/// `Container.name(labels:)` at its last dot outside of brackets.
fn split(qualified: &str) -> (Option<&str>, &str) {
    let (mut depth, mut last) = (0, None);
    for (at, char) in qualified.char_indices() {
        match char {
            '(' | '<' | '[' => depth += 1,
            ')' | '>' | ']' => depth -= 1,
            '.' if depth == 0 && at > 0 => last = Some(at),
            _ => {}
        }
    }
    last.map_or((None, qualified), |at| (Some(&qualified[..at]), &qualified[at + 1..]))
}

/// `A.B.C` in its parts.
fn parts(mut path: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    loop {
        let (container, name) = split(path);
        parts.insert(0, name);
        let Some(container) = container else { return parts };
        path = container;
    }
}

/// `read` for `read(from:limit:)`, and `file` for `getter:file`.
fn base(name: &str) -> &str {
    let name = ["getter:", "setter:", "_modify:", "modify:", "didSet:", "willSet:"].iter()
        .find_map(|prefix| name.strip_prefix(prefix)).unwrap_or(name);
    name.split(['(', '<']).next().unwrap_or(name)
}

/// Whether someone who writes `wanted` means the symbol `name`.
fn names(wanted: &str, name: &str) -> bool {
    wanted == name || !wanted.contains('(') && base(wanted) == base(name)
}

/// Whether what `within` ends in is the container `wanted`.
fn inside(wanted: Option<&str>, within: &[String]) -> bool {
    let wanted = wanted.map(parts).unwrap_or_default();
    within.len() >= wanted.len()
        && wanted.iter().rev().zip(within.iter().rev()).all(|(wanted, name)| base(wanted) == base(name))
}

/// The type whose `impl` a Rust symbol is.
fn implemented(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("impl").filter(|rest| rest.starts_with([' ', '<']))?;
    let mut depth = 0;
    let generics = if rest.starts_with('<') {
        rest.char_indices().find_map(|(at, char)| {
            depth += match char { '<' => 1, '>' => -1, _ => 0 };
            (depth == 0).then_some(at + 1)
        })?
    } else {
        0
    };
    let of = rest[generics..].rsplit(" for ").next()?.trim_start_matches(['&', ' ']);
    let of = of.split(['<', ' ']).next()?.rsplit("::").next()?;
    (!of.is_empty()).then_some(of)
}

/// The symbol by its plain name: Rust's methods are inside `impl Trait for Type`, and Go's have their type
/// before them, as `(*Type).Method`.
fn plain(mut symbol: Declared) -> Declared {
    for container in &mut symbol.within {
        if let Some(of) = implemented(container) {
            *container = of.to_owned();
        }
    }
    if let Some((receiver, method)) = symbol.name.strip_prefix('(').and_then(|name| name.split_once(").")) {
        symbol.within.push(receiver.trim_start_matches('*').split('[').next().unwrap_or_default().to_owned());
        symbol.name = method.to_owned();
    }
    symbol
}

/// A file itself calls what runs as it loads.
fn is_file(kind: &str) -> bool {
    matches!(kind, "file" | "module")
}

struct File {
    text: Arc<str>,
    symbols: Option<Arc<[Declared]>>,
}

struct Session<'a, C> {
    code: &'a C,
    /// The root's file: the server of its project answers for every node.
    home: String,
    /// None: it is gone.
    files: HashMap<String, Option<File>>,
    /// How far each node's code has moved down from where the server's index has it, and its calls with it.
    shifts: HashMap<String, isize>,
}

/// A node whose callers or callees are still to be asked for.
struct Behind {
    callable: Callable,
    id: String,
    level: i64,
    incoming: bool,
    depth: usize,
}

/// The path of `file` from the folder `root`, if it is in there.
fn within<'a>(file: &'a str, root: &str) -> Option<&'a str> {
    file.strip_prefix(root.trim_end_matches('/'))?.strip_prefix('/')
}

impl<C: Code> Session<'_, C> {
    async fn graph(
        &mut self, spec: &Spec, previous: Option<&Graph>, path: Option<String>,
    ) -> Result<(Graph, HashSet<String>), Failure> {
        let root = self.root(&spec.aim, previous, path).await?;
        let graph = self.walk(root, spec).await?;
        let mut vanished = HashSet::new();
        let missing: Vec<_> = previous.iter().flat_map(|graph| &graph.nodes).filter(|node| graph.node(&node.id).is_none()).collect();
        self.read(missing.iter().map(|node| self.absolute(&node.path)).collect()).await?;
        for node in missing {
            if self.is_gone(node).await? {
                vanished.insert(node.id.clone());
            }
        }
        Ok((graph, vanished))
    }

    /// `path` as the board has it.
    fn board_path<'p>(&self, path: &'p str) -> &'p str {
        within(path, self.code.root()).unwrap_or(path)
    }

    fn absolute(&self, path: &str) -> String {
        if path.starts_with('/') { path.to_owned() } else { format!("{}/{path}", self.code.root().trim_end_matches('/')) }
    }

    /// Whether the file is one of the checkout's. What is installed in it is not.
    fn in_scope(&self, path: &str) -> bool {
        within(path, self.code.scope()).is_some_and(|path| !path.split('/').any(|folder| folder == "node_modules"))
    }

    /// Has the text of these files, all at once.
    async fn read(&mut self, mut paths: Vec<String>) -> Result<(), Failure> {
        paths.sort_unstable();
        paths.dedup();
        paths.retain(|path| !self.files.contains_key(path));
        if paths.is_empty() {
            return Ok(());
        }
        let texts = self.code.texts(&paths).await?;
        self.files.extend(paths.into_iter().zip(texts.into_iter().map(|text| text.map(|text| File { text, symbols: None }))));
        Ok(())
    }

    async fn text(&mut self, path: &str) -> Result<Option<Arc<str>>, Failure> {
        self.read(vec![path.to_owned()]).await?;
        Ok(self.files[path].as_ref().map(|file| file.text.clone()))
    }

    async fn ask(&self, path: &str, text: Arc<str>, question: Question) -> Result<CodeAnswer, Failure> {
        let home = if self.home.is_empty() { path } else { &self.home };
        Ok(self.code.ask(home, path, text, question).await?)
    }

    async fn symbols(&mut self, path: &str) -> Result<Arc<[Declared]>, Failure> {
        let Some(text) = self.text(path).await? else { return Ok(Arc::default()) };
        if let Some(Some(File { symbols: Some(symbols), .. })) = self.files.get(path) {
            return Ok(symbols.clone());
        }
        let CodeAnswer::Declarations(symbols) = self.ask(path, text, Question::Declarations).await? else { return Ok(Arc::default()) };
        let symbols: Arc<[Declared]> = symbols.into_iter().map(plain).collect();
        if let Some(Some(file)) = self.files.get_mut(path) {
            file.symbols = Some(symbols.clone());
        }
        Ok(symbols)
    }

    /// The symbol `qualified` in the file `path`, a function before anything else of that name.
    async fn declaration(&mut self, qualified: &str, path: &str) -> Result<Option<Declared>, Failure> {
        let (container, name) = split(qualified);
        let symbols = self.symbols(path).await?;
        let mut found = symbols.iter().filter(|symbol| names(name, &symbol.name) && inside(container, &symbol.within));
        let first = found.next();
        Ok(first.filter(|symbol| CALLABLE.contains(&symbol.kind))
            .or_else(|| found.find(|symbol| CALLABLE.contains(&symbol.kind))).or(first).cloned())
    }

    /// What `callable` is inside and its name, as the server says.
    fn told(callable: &Callable) -> (Option<&str>, &str) {
        if is_file(callable.kind) {
            return (None, &callable.name);
        }
        let (container, name) = split(&callable.name);
        let detail = callable.detail.as_deref()
            .filter(|detail| detail.chars().all(|char| char.is_alphanumeric() || "_.$".contains(char)));
        (container.or(detail), name)
    }

    /// Where `callable` is in the text now: at its place, or else the nearest of its name.
    async fn declared(&mut self, callable: &Callable) -> Option<Declared> {
        let symbols = self.symbols(&callable.path).await.ok()?;
        if let Some(exact) = symbols.iter().find(|symbol| symbol.at == callable.at) {
            return Some(exact.clone());
        }
        let (container, name) = Self::told(callable);
        symbols.iter().filter(|symbol| names(name, &symbol.name) && inside(container, &symbol.within))
            .min_by_key(|symbol| symbol.at.line.abs_diff(callable.at.line)).cloned()
    }

    async fn is_gone(&mut self, node: &Node) -> Result<bool, Failure> {
        let path = self.absolute(&node.path);
        if self.text(&path).await?.is_none() {
            return Ok(true);
        }
        Ok(!is_file(&node.kind) && self.declaration(&node.qualified(), &path).await?.is_none())
    }

    /// The file that declares `symbol`, which the aim does not name.
    async fn locate(&mut self, symbol: &str) -> Result<String, Failure> {
        let (container, name) = split(symbol);
        let name = base(name);
        if name.is_empty() || !name.chars().all(|char| char.is_alphanumeric() || "_$".contains(char)) {
            return unresolved(format!("no symbol is named {symbol}; give props.path"));
        }
        let mut declaring = self.code.declaring(name).await?;
        declaring.truncate(MAX_DECLARING);
        self.read(declaring.clone()).await?;
        for path in declaring {
            // A server that knows nothing of the file may know the symbol in another.
            let Ok(Some(declared)) = self.declaration(symbol, &path).await else { continue };
            if CALLABLE.contains(&declared.kind) {
                return Ok(path);
            }
            // A constant may hold the function, or only what a function of that name gave.
            let Ok(Some(text)) = self.text(&path).await else { continue };
            if matches!(self.ask(&path, text, Question::Callables(declared.at)).await, Ok(CodeAnswer::Callables(found)) if !found.is_empty()) {
                return Ok(path);
            }
        }
        let projects = self.code.projects(name).await?;
        if projects.is_empty() {
            return unresolved(format!("no file of the board that a language server reads mentions {name}; give props.path"));
        }
        // A server still reading its project answers with a part of it, so an answer counts once the next one
        // is the same.
        let mut found = self.named(symbol, container, name, &projects).await?;
        let mut waited = Duration::ZERO;
        while waited < LOADING {
            self.code.pause(AGAIN).await;
            waited += AGAIN;
            let again = self.named(symbol, container, name, &projects).await?;
            let same = again == found;
            found = again;
            if same && !found.is_empty() {
                break;
            }
        }
        if found.iter().any(|(_, symbol)| CALLABLE.contains(&symbol.kind)) {
            found.retain(|(_, symbol)| CALLABLE.contains(&symbol.kind));
        }
        match &found[..] {
            [] => unresolved(format!("the language server knows no {symbol} in the board's files; give props.path")),
            [(path, _)] => Ok(path.clone()),
            _ => {
                let listed: Vec<_> = found.iter().take(8).map(|(path, declared)| {
                    let name = declared.within.iter().chain([&declared.name]).map(String::as_str).collect::<Vec<_>>().join(".");
                    format!("{}:{} ({name})", self.board_path(path), declared.at.line + 1)
                }).collect();
                unresolved(format!(
                    "{} declarations of {symbol}; give props.path or a Container.member symbol: {}", found.len(), listed.join(", ")
                ))
            }
        }
    }

    /// The declarations of `symbol` that the servers of `projects` know, by their files.
    async fn named(
        &mut self, symbol: &str, container: Option<&str>, name: &str, projects: &[String],
    ) -> Result<Vec<(String, Declared)>, Failure> {
        let wanted = split(symbol).1;
        let mut found: Vec<(String, Declared)> = Vec::new();
        for path in projects {
            let Some(text) = self.text(path).await? else { continue };
            let CodeAnswer::Named(symbols) = self.ask(path, text, Question::Named(name.to_owned())).await? else { continue };
            for answer in symbols {
                if !names(wanted, split(&answer.name).1) || !self.in_scope(&answer.place.path) {
                    continue;
                }
                let line = answer.place.line - 1;
                let declared = self.symbols(&answer.place.path).await.unwrap_or_default();
                let Some(symbol) = declared.iter().find(|symbol| {
                    names(wanted, &symbol.name) && (symbol.at.line == line || symbol.lines[0] == line)
                }) else { continue };
                if inside(container, &symbol.within)
                    && !found.iter().any(|(path, known)| *path == answer.place.path && known.at == symbol.at)
                {
                    found.push((answer.place.path, symbol.clone()));
                }
            }
        }
        Ok(found)
    }

    async fn root(&mut self, aim: &Aim, previous: Option<&Graph>, path: Option<String>) -> Result<Callable, Failure> {
        // As in Rust's own paths.
        let symbol = aim.symbol.as_ref().map(|symbol| symbol.replace("::", "."));
        let known = previous.and_then(Graph::root);
        let named = aim.path.as_deref().or(known.map(|root| root.path.as_str()));
        let path = match (path, named, &symbol) {
            (Some(path), ..) => path,
            (None, Some(path), _) => self.absolute(path),
            (None, None, Some(symbol)) => self.locate(symbol).await?,
            (None, None, None) => return unresolved("a calls diagram needs props.symbol or props.path"),
        };
        let shown = named.unwrap_or(self.board_path(&path)).to_owned();
        let Some(text) = self.text(&path).await? else {
            return if previous.is_some() { Err(Failure::RootGone(format!("the file {shown} is gone"))) } else { unresolved(format!("no file {shown}")) };
        };
        let declared = if let Some(root) = known {
            // Where the function is now, however the code around it moved.
            let Some(declared) = self.declaration(&root.qualified(), &path).await? else {
                return Err(Failure::RootGone(format!("no {} in {} any more", root.qualified(), root.path)));
            };
            declared
        } else if let Some(symbol) = &symbol {
            let Some(declared) = self.declaration(symbol, &path).await? else {
                return unresolved(format!("no {symbol} in {shown}"));
            };
            declared
        } else {
            let line = aim.line.unwrap_or(1) - 1;
            let symbols = self.symbols(&path).await?;
            let around = || symbols.iter()
                .filter(|symbol| CALLABLE.contains(&symbol.kind) && (symbol.lines[0]..=symbol.lines[1]).contains(&line))
                .min_by_key(|symbol| symbol.lines[1] - symbol.lines[0]);
            let Some(declared) = symbols.iter().find(|symbol| symbol.at.line == line).or_else(around) else {
                return unresolved(format!("no function at {shown}:{}", line + 1));
            };
            declared.clone()
        };
        self.home.clone_from(&path);
        let mut waited = Duration::ZERO;
        loop {
            let CodeAnswer::Callables(found) = self.ask(&path, text.clone(), Question::Callables(declared.at)).await? else { break };
            if let Some(callable) = found.into_iter().next() {
                return Ok(callable);
            }
            // The server may not have loaded the project yet.
            if !CALLABLE.contains(&declared.kind) || waited >= LOADING {
                break;
            }
            self.code.pause(AGAIN).await;
            waited += AGAIN;
        }
        unresolved(format!("no function at {}:{}", self.board_path(&path), declared.at.line + 1))
    }

    /// Who calls `of`, or what it calls: each function once, by file and line.
    async fn calls(&mut self, of: &Behind) -> Result<Vec<Calls>, Failure> {
        // Its file is open while the server is asked about it.
        let text = self.text(&of.callable.path).await?.unwrap_or_default();
        let handle = of.callable.handle.clone();
        let question = if of.incoming { Question::Callers(handle) } else { Question::Callees(handle) };
        let CodeAnswer::Calls(calls) = self.ask(&of.callable.path, text, question).await? else { return Ok(Vec::new()) };
        let mut found: Vec<Calls> = Vec::new();
        for call in calls {
            // The compiler makes some functions, and so do test macros.
            let name = Self::told(&call.end).1;
            if !self.in_scope(&call.end.path) || name.starts_with('$') || name.starts_with("__") {
                continue;
            }
            let known = found.iter_mut()
                .find(|known| known.end.path == call.end.path && known.end.at == call.end.at && known.end.name == call.end.name);
            match known {
                Some(known) => known.lines.extend(call.lines),
                None => found.push(call),
            }
        }
        for call in &mut found {
            call.lines.sort_unstable();
            call.lines.dedup();
        }
        found.sort_by(|a, b| (self.board_path(&a.end.path), a.end.at.line).cmp(&(self.board_path(&b.end.path), b.end.at.line)));
        Ok(found)
    }

    async fn walk(&mut self, root: Callable, spec: &Spec) -> Result<Graph, Failure> {
        let mut graph = Graph::empty(spec.aim.clone());
        let mut ids = HashMap::new();
        let mut edges: HashMap<(String, String), usize> = HashMap::new();
        let mut omitted = 0;
        let node = self.node(&root, &mut ids, 0, None).await;
        let id = node.id.clone();
        graph.root = Some(id.clone());
        graph.nodes.push(node);
        let mut queue: Vec<_> = [(true, Direction::Outgoing), (false, Direction::Incoming)].into_iter()
            .filter(|(_, other)| spec.aim.direction != *other)
            .map(|(incoming, _)| Behind { callable: root.clone(), id: id.clone(), level: 0, incoming, depth: spec.depth })
            .collect();
        // The nodes in the order in which they were found, a level at a time, so that its files are read at once.
        while !queue.is_empty() {
            let level = std::mem::take(&mut queue);
            let mut answers = Vec::with_capacity(level.len());
            for behind in &level {
                answers.push(self.calls(behind).await?);
            }
            self.read(answers.iter().flatten().map(|call| call.end.path.clone()).collect()).await?;
            for (Behind { id: near, level, incoming, depth, .. }, found) in level.into_iter().zip(answers) {
                for Calls { end, lines } in found {
                    let level = level + if incoming { -1 } else { 1 };
                    let mut node = self.node(&end, &mut ids, level, incoming.then_some(&lines)).await;
                    let id = node.id.clone();
                    if id == near {
                        continue;
                    }
                    if graph.node(&id).is_none() {
                        if graph.nodes.len() == MAX_NODES {
                            omitted += 1;
                            continue;
                        }
                        node.expanded = depth == 1 && spec.expanded.contains(&id);
                        node.expandable = depth == 1 && !node.expanded;
                        if !node.expandable {
                            queue.push(Behind { callable: end, id: id.clone(), level, incoming, depth: (depth - 1).max(1) });
                        }
                        graph.nodes.push(node);
                    }
                    let (from, to) = if incoming { (id, near.clone()) } else { (near.clone(), id) };
                    let shift = self.shifts.get(&from).copied().unwrap_or(0);
                    let lines = lines.into_iter().map(|line| line.saturating_add_signed(shift));
                    let at = *edges.entry((from, to)).or_insert_with_key(|(from, to)| {
                        graph.edges.push(Edge { from: from.clone(), to: to.clone(), lines: Vec::new(), stale: false });
                        graph.edges.len() - 1
                    });
                    let known = &mut graph.edges[at].lines;
                    known.extend(lines);
                    known.sort_unstable();
                    known.dedup();
                }
            }
        }
        graph.omitted = (omitted > 0).then_some(omitted);
        Ok(graph)
    }

    /// The node of `callable`. It shows the lines of its `calls`, or else its signature.
    async fn node(
        &mut self, callable: &Callable, ids: &mut HashMap<String, String>, level: i64, calls: Option<&Vec<usize>>,
    ) -> Node {
        let declared = self.declared(callable).await;
        let (container, name) = Self::told(callable);
        let around = || declared.as_ref().map(|symbol| symbol.within.join(".")).filter(|within| !within.is_empty() && !is_file(callable.kind));
        let container = container.map(str::to_owned).or_else(around);
        let path = self.board_path(&callable.path).to_owned();
        let whole = format!("{path}#{}{name}", container.as_ref().map(|container| format!("{container}.")).unwrap_or_default());
        // By its place among those of one name, wherever the server has that.
        let exact = format!("{whole}@{}", callable.at.line + 1);
        let taken = ids.values().any(|id| *id == whole);
        let id = ids.entry(exact).or_insert_with_key(|exact| if taken { exact.clone() } else { whole }).clone();

        let at = declared.as_ref().map_or(callable.at, |symbol| symbol.at);
        let [start, end] = declared.as_ref().map_or(callable.lines, |symbol| symbol.lines).map(|line| line + 1);
        let shift = at.line as isize - callable.at.line as isize;
        self.shifts.entry(id.clone()).or_insert(shift);
        let text = self.files.get(&callable.path).and_then(|file| Some(file.as_ref()?.text.clone())).unwrap_or_default();
        let said = |line: usize| text.split('\n').nth(line - 1).map(str::trim);
        let excerpt = match calls {
            Some(calls) => calls.iter().take(MAX_EXCERPT).map(|line| line.saturating_add_signed(shift).max(1))
                .filter_map(|line| Some(Excerpt { line, text: said(line)?.to_owned() })).collect(),
            None => {
                let mut signature = Vec::new();
                for line in at.line + 1..=at.line + MAX_EXCERPT {
                    let Some(text) = said(line) else { break };
                    let shown = text.strip_suffix('{').unwrap_or(text).trim_end();
                    if !shown.is_empty() {
                        signature.push(Excerpt { line, text: shown.to_owned() });
                    }
                    if text.ends_with('{') || text.ends_with(':') || text.ends_with("=>") || line >= end {
                        break;
                    }
                }
                signature
            }
        };
        Node {
            id, name: name.to_owned(), container, kind: callable.kind.to_owned(), path, line: at.line + 1, lines: Lines { start, end },
            excerpt, level, stale: false, expandable: false, expanded: false,
        }
    }
}

/// The answers that servers gave about the projects of the Mac app's own tests, in its fixtures.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::code_answer;
    use serde_json::Value;

    const SPOOL: &str = "\
public enum Spool {
    /// Reads what the spool holds.
    public static func read(from directory: String,
                            limit: Int) -> [String] {
        Array([directory].prefix(limit))
    }
}
";
    const REGISTRY: &str = "\
public struct Registry {
    public init() {}

    public func open(root: String) -> Int {
        replay(on: root)
    }

    func replay(on root: String) -> Int {
        Spool.read(from: root, limit: 1).count
    }
}

func relaunch() -> Int {
    Spool.read(from: \"/tmp\", limit: 1).count + Spool.read(from: \"/var\", limit: 2).count
}

func warm() -> Int {
    Spool.read(from: \"/warm\", limit: 1).count
}
";
    const EDITED: &str = "\
// The registry of open roots.
// It replays what the spool held
// when a root opens.
public struct Registry {
    public init() {}

    public func open(root: String) -> Int {
        replay(on: root)
    }

    func replay(on root: String) -> Int {
        Spool.read(from: root, limit: 1).count
    }
}

func warm() -> Int {
    0
}
";
    const ROOT: &str = "Sources/Lib/Spool.swift#Spool.read(from:limit:)";
    const REPLAY: &str = "Sources/Lib/Registry.swift#Registry.replay(on:)";
    const OPEN: &str = "Sources/Lib/Registry.swift#Registry.open(root:)";
    const RELAUNCH: &str = "Sources/Lib/Registry.swift#relaunch()";
    const WARM: &str = "Sources/Lib/Registry.swift#warm()";

    struct Replay {
        answers: Value,
        files: HashMap<String, Arc<str>>,
    }

    impl Replay {
        fn new(fixture: &str, epoch: &str, files: &[(&str, &str)]) -> Self {
            let mut fixture: Value = serde_json::from_str(fixture).unwrap();
            let files = files.iter().map(|(path, text)| (format!("/board/{path}"), Arc::from(*text))).collect();
            Self { answers: fixture["epochs"][epoch].take(), files }
        }

        fn swift(epoch: &str, spool: &str, registry: &str) -> Self {
            Self::new(include_str!("../../../../Tests/CanvasCoreTests/Fixtures/call-hierarchy-sourcekit.json"), epoch,
                &[("Sources/Lib/Spool.swift", spool), ("Sources/Lib/Registry.swift", registry)])
        }

        fn build(&self, spec: &Spec, previous: Option<&Graph>) -> Graph {
            let path = spec.aim.path.as_ref().map(|path| format!("/board/{path}")).filter(|path| self.files.contains_key(path));
            smol::block_on(build(spec, previous.cloned(), path, self))
        }
    }

    impl Code for Replay {
        fn root(&self) -> &str {
            "/board"
        }

        fn scope(&self) -> &str {
            "/board"
        }

        async fn texts(&self, paths: &[String]) -> Result<Vec<Option<Arc<str>>>, String> {
            Ok(paths.iter().map(|path| self.files.get(path).cloned()).collect())
        }

        async fn ask(&self, _: &str, path: &str, _: Arc<str>, question: Question) -> Result<CodeAnswer, String> {
            let path = path.strip_prefix("/board/").unwrap();
            let named = |handle: &str| serde_json::from_str::<Value>(handle).unwrap()["name"].as_str().unwrap().to_owned();
            let key = match &question {
                Question::Declarations => format!("documentSymbol {path}"),
                Question::Callables(at) => format!("prepare {path}:{}:{}", at.line, at.character),
                Question::Callers(handle) => format!("incoming {}", named(handle)),
                Question::Callees(handle) => format!("outgoing {}", named(handle)),
                Question::Named(name) => format!("workspaceSymbol {name}"),
                other => unreachable!("{other:?}"),
            };
            let result = self.answers.get(&key).filter(|answer| !answer.is_null())
                .map(|answer| serde_json::value::RawValue::from_string(answer.to_string().replace("file://ROOT", "file:///board")).unwrap());
            code_answer(&question, result.as_deref()).ok_or_else(|| "unreadable".into())
        }

        async fn declaring(&self, name: &str) -> Result<Vec<String>, String> {
            let declares = |text: &str| text.contains(&format!("func {name}(")) || text.contains(&format!("function {name}("));
            Ok(self.files.iter().filter(|(_, text)| declares(text)).map(|(path, _)| path.clone()).collect())
        }

        async fn projects(&self, _: &str) -> Result<Vec<String>, String> {
            Ok(self.files.keys().max().cloned().into_iter().collect())
        }

        async fn pause(&self, _: Duration) {}
    }

    fn spec(path: Option<&str>, symbol: &str, direction: Direction) -> Spec {
        let mut spec = Spec::of(|_| None);
        (spec.aim.path, spec.aim.symbol, spec.aim.direction) = (path.map(str::to_owned), Some(symbol.into()), direction);
        spec.depth = 1;
        spec
    }

    fn callers() -> Spec {
        spec(Some("Sources/Lib/Spool.swift"), "Spool.read", Direction::Incoming)
    }

    fn excerpt(lines: &[(usize, &str)]) -> Vec<Excerpt> {
        lines.iter().map(|&(line, text)| Excerpt { line, text: text.into() }).collect()
    }

    fn edge(from: &str, to: &str, lines: &[usize], stale: bool) -> Edge {
        Edge { from: from.into(), to: to.into(), lines: lines.into(), stale }
    }

    fn ids(graph: &Graph, level: i64) -> Vec<&str> {
        graph.nodes.iter().filter(|node| node.level == level).map(|node| node.id.as_str()).collect()
    }

    #[test]
    fn callers_are_nodes_by_their_symbols_with_their_calls_and_each_opens_one_level_more() {
        let code = Replay::swift("a", SPOOL, REGISTRY);
        let graph = code.build(&callers(), None);
        assert_eq!((graph.error.as_deref(), graph.root.as_deref()), (None, Some(ROOT)));
        let root = graph.root().unwrap();
        assert_eq!((root.container.as_deref(), &*root.name, root.line, root.lines), (Some("Spool"), "read(from:limit:)", 3, Lines { start: 3, end: 6 }));
        // A signature over two lines is whole, without its brace.
        assert_eq!(root.excerpt, excerpt(&[(3, "public static func read(from directory: String,"), (4, "limit: Int) -> [String]")]));
        assert_eq!(ids(&graph, -1), [REPLAY, RELAUNCH, WARM]);
        let replay = graph.node(REPLAY).unwrap();
        assert_eq!((replay.line, replay.lines, &replay.excerpt), (8, Lines { start: 8, end: 10 }, &excerpt(&[(9, "Spool.read(from: root, limit: 1).count")])));
        assert!(graph.nodes.iter().filter(|node| node.level == -1).all(|node| node.expandable));
        // It calls twice on one line.
        assert!(graph.edges.contains(&edge(RELAUNCH, ROOT, &[14], false)));
        assert!(graph.edges.iter().all(|edge| edge.to == ROOT));

        let mut more = callers();
        more.expanded.push(REPLAY.into());
        let deeper = code.build(&more, Some(&graph));
        let replay = deeper.node(REPLAY).unwrap();
        assert_eq!((replay.expanded, replay.expandable), (true, false));
        assert!(deeper.node(OPEN).is_some_and(|open| open.level == -2 && open.expandable));
        assert!(deeper.edges.contains(&edge(OPEN, REPLAY, &[5], false)));
        assert!(deeper.node(RELAUNCH).unwrap().expandable);
    }

    #[test]
    fn a_node_whose_symbol_is_gone_stays_stale_and_moved_code_stays_its_node() {
        let mut spec = callers();
        spec.expanded.push(REPLAY.into());
        let first = Replay::swift("a", SPOOL, REGISTRY);
        let before = first.build(&spec, None);
        let edited = Replay::swift("b", SPOOL, EDITED);
        let after = edited.build(&spec, Some(&before));
        assert!(after.node(REPLAY).is_some_and(|node| node.line == 11 && !node.stale));
        assert!(after.node(OPEN).is_some_and(|node| !node.stale));
        let gone = after.node(RELAUNCH).unwrap();
        assert_eq!((gone.stale, gone.line, gone.expandable), (true, 13, false));
        assert!(after.edges.contains(&edge(RELAUNCH, ROOT, &[14], true)));
        // It is still there but calls no more.
        assert!(after.node(WARM).is_none() && after.edges.iter().all(|edge| edge.from != WARM));

        let mut other = spec.clone();
        other.aim.direction = Direction::Both;
        assert!(edited.build(&other, Some(&after)).node(RELAUNCH).is_none(), "a graph of something else keeps nothing");
        let restored = first.build(&spec, Some(&after));
        assert!(restored.node(RELAUNCH).is_some() && restored.nodes.iter().all(|node| !node.stale));
    }

    #[test]
    fn code_that_moved_since_the_servers_index_shows_where_it_is_now() {
        let mut spec = callers();
        spec.expanded.push(REPLAY.into());
        let graph = Replay::swift("d", SPOOL, &format!("// one\n// two\n// three\n{REGISTRY}")).build(&spec, None);
        let replay = graph.node(REPLAY).unwrap();
        assert_eq!((replay.line, replay.lines, &replay.excerpt), (11, Lines { start: 11, end: 13 }, &excerpt(&[(12, "Spool.read(from: root, limit: 1).count")])));
        assert!(graph.edges.contains(&edge(RELAUNCH, ROOT, &[17], false)));
        assert!(graph.edges.contains(&edge(OPEN, REPLAY, &[8], false)));
    }

    #[test]
    fn a_root_that_is_gone_leaves_the_graph_with_the_root_stale() {
        let before = Replay::swift("a", SPOOL, REGISTRY).build(&callers(), None);
        let after = Replay::swift("c", "public enum Spool {}\n", REGISTRY).build(&callers(), Some(&before));
        assert!(after.root().unwrap().stale);
        assert_eq!(ids(&after, -1), ids(&before, -1));
        assert_eq!(after.error.as_deref(), Some("no Spool.read(from:limit:) in Sources/Lib/Spool.swift any more"));
        let nothing = Replay::swift("a", SPOOL, REGISTRY).build(&spec(Some("Sources/Lib/Spool.swift"), "Spool.write", Direction::Incoming), None);
        assert_eq!((nothing.nodes.len(), nothing.error.as_deref()), (0, Some("no Spool.write in Sources/Lib/Spool.swift")));
    }

    #[test]
    fn a_bare_symbol_is_found_by_the_server_and_one_with_two_declarations_lists_them() {
        const EXECUTOR: &str = "\
export class AgentActionExecutor {
  async callAsAgent(action: string): Promise<string> {
    return this.run(action);
  }

  private run(action: string): string {
    return action.toUpperCase();
  }
}

export class Scheduler {
  start(): void {}
}
";
        const TASKS: &str = "\
import { AgentActionExecutor } from \"./executor\";

export async function runTask(executor: AgentActionExecutor): Promise<string> {
  return executor.callAsAgent(\"task\");
}
";
        const MAIN: &str = "\
import { AgentActionExecutor } from \"../../core/src/executor\";
import { runTask } from \"../../core/src/tasks\";

export class Cli {
  start(): void {}
}

export async function main(): Promise<void> {
  const executor = new AgentActionExecutor();
  await executor.callAsAgent(\"cli\");
  await runTask(executor);
}
";
        let code = Replay::new(include_str!("../../../../Tests/CanvasCoreTests/Fixtures/call-hierarchy-typescript.json"), "a", &[
            ("packages/core/src/executor.ts", EXECUTOR), ("packages/core/src/tasks.ts", TASKS), ("packages/cli/src/main.ts", MAIN),
        ]);
        let graph = code.build(&spec(None, "callAsAgent", Direction::Incoming), None);
        assert_eq!(graph.error, None);
        assert_eq!(ids(&graph, -1), ["packages/cli/src/main.ts#main", "packages/core/src/tasks.ts#runTask"]);
        // The server does not say what the function is inside, but the file does.
        assert_eq!(graph.root.as_deref(), Some("packages/core/src/executor.ts#AgentActionExecutor.callAsAgent"));

        let ambiguous = code.build(&spec(None, "start", Direction::Incoming), None);
        assert!(ambiguous.nodes.is_empty());
        assert_eq!(ambiguous.error.as_deref(), Some("2 declarations of start; give props.path or a Container.member symbol: \
            packages/core/src/executor.ts:12 (Scheduler.start), packages/cli/src/main.ts:5 (Cli.start)"));
    }

    #[test]
    fn a_symbol_has_the_type_around_it_in_every_language() {
        let named = |name: &str, kind, within: &[&str]| {
            let symbol = Declared {
                name: name.into(), kind, within: within.iter().map(|name| (*name).to_owned()).collect(),
                at: crate::Position { line: 0, character: 0 }, lines: [0, 0],
            };
            let symbol = plain(symbol);
            symbol.within.into_iter().chain([symbol.name]).collect::<Vec<_>>().join(".")
        };
        for (name, kind, within, plain) in [
            ("open", "method", &["impl Registry"][..], "Registry.open"),
            ("next", "method", &["tests", "impl<'a, T: Iterator<Item = u8>> Iterator for wire::Lines<'a, T>"], "tests.Lines.next"),
            ("implicit", "method", &["implicit"], "implicit.implicit"),
            ("(*Registry).Open", "method", &[], "Registry.Open"),
            ("(List[T]).Len", "method", &[], "List.Len"),
            ("read(from:limit:)", "method", &["Spool"], "Spool.read(from:limit:)"),
        ] {
            assert_eq!(named(name, kind, within), plain);
        }
        assert!(names("read", "read(from:limit:)") && names("read(from:limit:)", "read(from:limit:)"));
        assert!(!names("read(from:)", "read(from:limit:)"));
    }
}
