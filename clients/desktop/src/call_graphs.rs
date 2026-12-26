//! The call graphs in diagram tiles. The host asks an app that shows the board to build one: this one reads
//! the files on the board's host and asks the language servers there, which code navigation runs too, and the
//! host keeps what it answers. A tile in view asks the host for that when it is new, when it is of something
//! else, and when one of its files changed.

use super::board_tabs::BoardKey;
use super::code_nav::{self, COMMAND, Desk, MAX_FILE, MAX_SEARCH, SEARCH, SYMBOLS};
use super::code_search;
use super::composer::rfc3339;
use super::file_watch;
use super::tile_notice::{Notice, sentence};
use super::{BODY_ZOOM, Viewer, content_links::resolved};
use crate::{palette::{MUTED, STALE}, settings};
use easl_desktop::{
    BoardObject, CallGraph, CallSource, CallSpec, CallTile, CodeAnswer, CodeHost, LanguageServer, NodeCode, Opens, Question, ReviewChange, Scene,
    ServerConfig, TransportError, Trouble, build_call_graph,
    client_link::{Call, Failure, Pusher, Reply},
};
use gpui::{Context, Task, Window};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// How many projects are asked for a symbol without a file, and how many files are looked at for them.
const PROJECTS: usize = 3;
const MENTIONING: usize = 40;

/// How long a new graph may take before its tile says that it is on its way.
const SLOW: Duration = Duration::from_millis(600);

/// Writes out the real paths of the board's root `$1`, of the folder that a graph is of, and of its file `$2`,
/// if there is one. The folder is the root, or its place in the other worktree of its repository that holds the
/// file, or without one the folder `$3`.
const PLACE: &str = r#"root=$(cd -P -- "$1" && pwd -P) || exit 3
file= toward=$3
if [ -n "$2" ]; then
  case $2 in /*) file=$2 ;; *) file=$root/$2 ;; esac
  [ ! -L "$file" ] || file=$(readlink -f -- "$file")
  toward=$(cd -P -- "$(dirname -- "$file")" 2>/dev/null && pwd -P)
  if [ -n "$toward" ]; then file=${toward%/}/$(basename -- "$file"); else file=; fi
fi
of() { git -C "$1" rev-parse --path-format=absolute "$2" 2>/dev/null; }
scope=$root
if [ -n "$toward" ] && common=$(of "$root" --git-common-dir) && [ "$(of "$toward" --git-common-dir)" = "$common" ] \
  && [ "$(of "$toward" --absolute-git-dir)" != "$(of "$root" --absolute-git-dir)" ]; then
  prefix=$(git -C "$root" rev-parse --show-prefix)
  other=$(of "$toward" --show-toplevel)/$prefix
  [ ! -d "$other" ] || scope=${other%/}
fi
printf '%s\0%s\0%s' "$root" "$scope" "$file""#;

/// Writes out the length of each file that it is told of (`told`), its text and a NUL, or `-` for one that is
/// not there. One that is too large has none.
const TEXTS: &str = r#"while IFS= read -r file && [ -n "$file" ]; do
  if [ -f "$file" ] && size=$(wc -c < "$file") 2>/dev/null; then
    [ "$size" -le 4194304 ] || size=0
    printf '%d\n' "$size"
    head -c "$size" < "$file"
    printf '\0'
  else
    echo -
  fi
done"#;

/// Writes out the project of each file that it is told of (`told`): the nearest folder around it that has one
/// of the files `$2`…, or else `$1`.
const FIND_PROJECTS: &str = r#"top=$1
shift
while IFS= read -r file && [ -n "$file" ]; do
  at=$(dirname -- "$file") project=$top
  while :; do
    for marker; do
      if [ -e "${at%/}/$marker" ]; then project=$at; break 2; fi
    done
    case $at in "$top"|/|.) break ;; esac
    at=$(dirname -- "$at")
  done
  printf '%s\n' "$project"
done"#;

/// Writes out the files in `$1` with one of the extensions `$3`… that changed in the last `$2` minutes.
const CHANGED: &str = r#"top=$1 minutes=$2
shift 2
for extension; do
  set -- "$@" -o -name "*.$extension"
  shift
done
shift
find "$top" \( -name .git -o -name node_modules -o -name .build -o -name target \) -prune -o \
  -type f -mmin "-$minutes" \( "$@" \) -print 2>/dev/null | head -n 500"#;

/// The files that one graph is of, and who knows them.
struct Files {
    desk: Desk,
    root: String,
    scope: String,
    /// The server of the project around each file that one was asked for. It stays the same for all of a graph.
    servers: Mutex<HashMap<String, (Arc<LanguageServer>, &'static ServerConfig)>>,
    /// What each file was just before it was read.
    stamps: Mutex<HashMap<String, String>>,
}

impl Files {
    async fn run(&self, action: &'static str, script: &str, args: &[&str], input: &[u8], within: Duration) -> Result<Vec<u8>, String> {
        self.desk.host.run(action, script, args, input, MAX_SEARCH, within).await
            .map_err(|_| format!("could not {action} on the board's host"))
    }

    async fn server(&self, home: &str) -> Result<(Arc<LanguageServer>, &'static ServerConfig), String> {
        if let Some(known) = self.servers.lock().unwrap().get(home) {
            return Ok(known.clone());
        }
        let Some(config) = ServerConfig::of(home) else {
            return Err(match code_search::extension(home) {
                "" => format!("no language server reads {}", home.rsplit('/').next().unwrap_or_default()),
                extension => format!("no language server reads .{extension} files"),
            });
        };
        let source = code_nav::read(&self.desk, home).await.map_err(|error| error.trim_end_matches('.').to_lowercase())?;
        let server = code_nav::server(&self.desk, &source).ok_or("no language server knows this library")?;
        if config.told {
            let minutes = (server.age().as_secs() / 60 + 2).to_string();
            let mut args = vec![&*self.scope, &*minutes];
            for extension in config.extensions() {
                args.push(extension);
            }
            let changed = self.run("look for changed files", CHANGED, &args, &[], COMMAND).await.unwrap_or_default();
            server.changed(String::from_utf8_lossy(&changed).lines().map(str::to_owned).collect());
        }
        self.servers.lock().unwrap().insert(home.to_owned(), (server.clone(), config));
        Ok((server, config))
    }

    fn whole(&self, path: &str) -> String {
        format!("{}/{path}", self.scope.trim_end_matches('/'))
    }
}

impl CallSource for Files {
    fn root(&self) -> &str {
        &self.root
    }

    fn scope(&self) -> &str {
        &self.scope
    }

    async fn texts(&self, paths: &[String]) -> Result<Vec<Option<Arc<str>>>, String> {
        let (stamps, _) = file_watch::stamps(&self.desk.host, paths.to_vec()).await.unwrap_or_default();
        self.stamps.lock().unwrap().extend(paths.iter().cloned().zip(stamps));
        let output = self.run("read the files", TEXTS, &[], told(paths).as_bytes(), SYMBOLS).await?;
        parse_texts(&output, paths.len()).ok_or_else(|| "could not read the files on the board's host".into())
    }

    async fn ask(&self, home: &str, path: &str, text: Arc<str>, question: Question) -> Result<CodeAnswer, String> {
        let (server, config) = self.server(home).await?;
        let command = config.command();
        server.ask_for_graph(question, path.to_owned(), text).await.map_err(|trouble| match trouble {
            Trouble::Missing if self.desk.host.here() => format!("no {command} on the PATH of your login shell"),
            Trouble::Missing => format!("no {command} on the PATH of the login shell on the board's host"),
            Trouble::Unable => format!("no call graphs with this {command}"),
            Trouble::Silent => format!("no answer from {command}"),
            Trouble::Refused(reason) => format!("error from {command}: {reason}"),
        })
    }

    async fn declaring(&self, name: &str) -> Result<Vec<String>, String> {
        let args = [&*self.scope, name, &code_search::declaration_pattern(name)];
        let output = self.run("search the files", code_nav::DECLARED, &args, &[], SYMBOLS).await?;
        let mut found: Vec<_> = code_search::declared_like(name, &output, usize::MAX).into_iter()
            // Without a keyword before it, a line that has the name only looks like it.
            .filter(|(found, kind, row)| found == name && *kind != "method" && ServerConfig::of(&row.path).is_some())
            .map(|(_, _, row)| self.whole(&row.path))
            .collect();
        found.sort_unstable();
        found.dedup();
        Ok(found)
    }

    async fn projects(&self, name: &str) -> Result<Vec<String>, String> {
        let mut output = self.run("search the files", SEARCH, &[&self.scope, name], &[], SYMBOLS).await?;
        if output.pop() != Some(0) {
            return Err("could not search the files on the board's host".into());
        }
        let mut seen = HashSet::new();
        let declaring = code_search::declaring(name, &output, "").into_iter();
        let files: Vec<_> = declaring.chain(code_search::matches(&output).0)
            .filter_map(|row| Some((ServerConfig::of(&row.path)?, self.whole(&row.path))))
            .filter(|(_, path)| seen.insert(path.clone()))
            .take(MENTIONING)
            .collect();
        let mut found: Vec<((&str, String), String)> = Vec::new();
        let mut languages: Vec<&ServerConfig> = Vec::new();
        for (config, _) in &files {
            if !languages.iter().any(|known| known.language == config.language) {
                languages.push(config);
            }
        }
        for config in languages {
            let paths: Vec<_> = files.iter().filter(|(other, _)| other.language == config.language).map(|(_, path)| path).collect();
            let args: Vec<_> = [&*self.scope].into_iter().chain(config.markers.iter().copied()).collect();
            let output = self.run("look for projects", FIND_PROJECTS, &args, told(&paths).as_bytes(), COMMAND).await?;
            for (path, project) in paths.into_iter().zip(String::from_utf8_lossy(&output).lines()) {
                if !found.iter().any(|((language, known), _)| *language == config.language && known == project) {
                    found.push(((config.language, project.to_owned()), path.clone()));
                }
            }
        }
        Ok(found.into_iter().take(PROJECTS).map(|(_, path)| path).collect())
    }

    async fn pause(&self, time: Duration) {
        smol::Timer::after(time).await;
    }
}

/// The input of a script that takes files: a line for each, and an empty one, as it never ends by itself.
fn told(paths: &[impl std::fmt::Display]) -> String {
    paths.iter().map(|path| format!("{path}\n")).chain(["\n".into()]).collect()
}

/// What `TEXTS` wrote of `count` files.
fn parse_texts(mut output: &[u8], count: usize) -> Option<Vec<Option<Arc<str>>>> {
    let mut texts = Vec::with_capacity(count);
    while texts.len() < count {
        let end = output.iter().position(|&byte| byte == b'\n')?;
        let size = std::str::from_utf8(&output[..end]).ok()?.trim();
        output = &output[end + 1..];
        if size == "-" {
            texts.push(None);
            continue;
        }
        let size = size.parse::<usize>().ok()?;
        // The file changed as it was read, if its text does not end where it should.
        let (text, rest) = output.split_at_checked(size)?;
        output = rest.strip_prefix(b"\0")?;
        texts.push(Some(String::from_utf8_lossy(text).into()));
    }
    Some(texts)
}

/// The host's copy of a diagram, which it asks for the graph of.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Diagram {
    id: String,
    rev: u64,
    #[serde(default)]
    created_by: Creator,
    props: Map<String, Value>,
}

#[derive(Default, Deserialize)]
struct Creator {
    tile: Option<String>,
}

/// The graph of `diagram`, as `object.reload` answers it, and its files with what they were (`file_watch::stamps`).
/// `desk` has no root yet: only the host knows that of every board.
async fn compute(mut desk: Desk, diagram: Diagram, link: Pusher) -> Result<(Value, Vec<(String, String)>), Failure> {
    let asked = |method, params| {
        let answer = link.request(method, params);
        async move { answer.await.map_err(|error| Failure::unavailable(format!("{method}: {error}"))) }
    };
    let boards = asked("board.list", json!({})).await?;
    desk.root = boards["boards"].as_array().into_iter().flatten()
        .find(|board| board["board"].as_str() == Some(link.board())).and_then(|board| board["root"].as_str())
        .ok_or_else(|| Failure::unavailable("the board has no root"))?.to_owned();
    let spec = CallSpec::of(|name| diagram.props.get(name).cloned());
    let previous = diagram.props.get("graph").and_then(|graph| CallGraph::deserialize(graph).ok());
    let path = spec.aim.path.clone().or_else(|| Some(previous.as_ref().filter(|graph| graph.aim == spec.aim)?.root()?.path.clone()));
    // Without a file, the graph is of the checkout where the agent that made it works.
    let toward = match diagram.created_by.tile.filter(|_| path.is_none()) {
        Some(tile) => {
            let found = asked("object.get", json!({"id": tile})).await.unwrap_or_default();
            let tile = found.get("object").unwrap_or(&found);
            tile["props"]["cwd"].as_str().filter(|_| tile["type"] == "terminal").unwrap_or_default().to_owned()
        }
        None => String::new(),
    };
    let args = [&*desk.root, path.as_deref().unwrap_or_default(), &toward];
    let output = desk.host.run("find the checkout", PLACE, &args, &[], MAX_FILE, COMMAND).await
        .map_err(|error| Failure::unavailable(error.to_string()))?;
    let output = String::from_utf8_lossy(&output);
    let [root, scope, file] = output.splitn(3, '\0').map(str::to_owned).collect::<Vec<_>>().try_into()
        .map_err(|_| Failure::unavailable("could not find the board's folder"))?;
    let files = Files { desk, root, scope, servers: Mutex::default(), stamps: Mutex::default() };
    let mut graph = build_call_graph(&spec, previous, Some(file).filter(|file| !file.is_empty()), &files).await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    graph.computed_at = rfc3339(now.as_secs() as i64).replace('Z', &format!(".{:03}Z", now.subsec_millis()));
    let stamps = files.stamps.into_inner().unwrap();
    let read = graph.nodes.iter().filter_map(|node| {
        let stamp = stamps.get(&*resolved(&node.path, &files.root))?;
        Some((resolved(&node.path, &files.desk.root).into_owned(), stamp.clone()))
    }).collect();
    Ok((json!({"id": diagram.id, "loaded": true, "rev": diagram.rev, "graph": graph}), read))
}

/// What a tile asked its host for last.
struct Asked {
    board: String,
    spec: CallSpec,
    rev: u64,
    /// The graph that was there then, until there is another.
    waits: Option<u64>,
    /// What it is of changed since.
    again: bool,
    /// The graph takes so long that its tile says so.
    slow: bool,
    failure: Option<String>,
    _request: Task<()>,
}

#[derive(Default)]
pub(super) struct CallTiles {
    /// The node that the user picked, and its tile.
    node: Option<(String, Arc<str>)>,
    /// Also those of other boards, so that a tile in view again asks only for what changed.
    asked: HashMap<String, Asked>,
}

impl CallTiles {
    pub(super) fn sync(&mut self, scene: &Scene) {
        self.asked.retain(|id, asked| {
            if asked.board != scene.board {
                return true;
            }
            let Some(calls) = scene.object(id).and_then(BoardObject::calls) else { return false };
            if asked.waits.is_some_and(|version| version != calls.version) {
                asked.waits = None;
            }
            true
        });
        let there = |(tile, node): &(String, Arc<str>)| {
            scene.object(tile).and_then(|tile| tile.calls()?.graph.as_ref()).is_some_and(|graph| graph.nodes.iter().any(|other| other.id == *node))
        };
        if !self.node.as_ref().is_some_and(there) {
            self.node = None;
        }
    }

    /// A new connection to the host of `board`: what was asked over the one before never comes, or came as a
    /// failure of that one.
    fn attached(&mut self, board: &str) {
        for asked in self.asked.values_mut().filter(|asked| asked.board == board) {
            (asked.waits, asked.failure, asked.again) = (None, None, true);
        }
    }

    /// Asks for the graph of `tile` again: one of its files changed, or the user wants it.
    pub(super) fn again(&mut self, tile: &str) {
        if let Some(asked) = self.asked.get_mut(tile) {
            asked.again = true;
        }
    }

    /// Whether the host is to be asked for the graph of `object`, which is on `board`.
    pub(super) fn wants(&self, object: &BoardObject, calls: &CallTile, board: &str) -> bool {
        let aim = &calls.spec.aim;
        (aim.symbol.is_some() || aim.path.is_some()) && self.asked.get(&object.id).is_none_or(|asked| {
            // The host drops a graph whose tile changed as it was built. One that is on its way may miss what
            // changed since it was asked for, so there is another after it.
            asked.board != board || asked.spec != calls.spec || if asked.waits.is_some() { asked.rev != object.rev } else { asked.again }
        })
    }

    pub(super) fn waits(&self, tile: &str) -> bool {
        self.asked.get(tile).is_some_and(|asked| asked.waits.is_some() || asked.again)
    }

    pub(super) fn node(&self, tile: &str) -> Option<&Arc<str>> {
        self.node.as_ref().filter(|(of, _)| of == tile).map(|(_, node)| node)
    }

    /// Why the graph is not there, or is an old one.
    pub(super) fn trouble<'a>(&'a self, tile: &str, calls: &'a CallTile) -> Option<&'a str> {
        self.asked.get(tile).and_then(|asked| asked.failure.as_deref()).or(calls.error.as_deref().filter(|_| calls.current))
    }

    pub(super) fn notice(&self, tile: &str, calls: &CallTile) -> Option<Notice> {
        if calls.graph.is_some() || self.waits(tile) {
            None
        } else if calls.spec.aim.symbol.is_none() && calls.spec.aim.path.is_none() {
            Some(Notice::empty("Empty diagram"))
        } else if let Some(trouble) = self.trouble(tile, calls) {
            let (says, about) = trouble.split_once("; ").map_or((trouble, None), |(says, about)| (says, Some(sentence(about))));
            Some(Notice::broken(sentence(says)).about(about).retry())
        } else if settings::get().serve_agents == Some(false) {
            Some(Notice::empty("No call graph").about(Some("serveAgents is off")))
        } else {
            None
        }
    }

    /// What the tile says over its graph, and in what color.
    pub(super) fn header(&self, tile: &str, calls: &CallTile) -> (String, u32) {
        if self.asked.get(tile).is_some_and(|asked| asked.slow && asked.waits.is_some()) {
            ("Updating…".into(), MUTED)
        } else if let Some(trouble) = self.trouble(tile, calls) {
            (sentence(trouble), STALE)
        } else {
            (calls.summary.clone(), MUTED)
        }
    }

    /// Another for each thing that the tile shows which can change without its revision.
    pub(super) fn version(&self, tile: &str, calls: &CallTile) -> u64 {
        let mut hasher = DefaultHasher::new();
        let asked = self.asked.get(tile).map(|asked| (asked.slow, asked.failure.as_deref()));
        (calls.version, self.node(tile), self.waits(tile), asked).hash(&mut hasher);
        hasher.finish()
    }
}

impl Viewer {
    /// The host asks for the graph of its copy of a diagram.
    pub(super) fn build_graph(&mut self, key: &BoardKey, call: &Call, reply: Reply, cx: &Context<Self>) {
        #[derive(Deserialize)]
        struct Reload {
            #[serde(rename = "_diagram")]
            diagram: Diagram,
        }

        let diagram = match call.parse::<Reload>() {
            Ok(Reload { diagram }) => diagram,
            Err(failure) => return reply.error(failure.code, failure.message),
        };
        let Some(host) = CodeHost::of(key.link()) else {
            return reply.error("unavailable", "call graphs need a connection over SSH");
        };
        let (slot, link) = ((key.clone(), diagram.id.clone()), call.link.clone());
        let desk = self.code_nav.desk(host, key.clone(), String::new());
        let tile = diagram.id.clone();
        let built = cx.background_executor().spawn(compute(desk, diagram, link));
        // An older one of the tile is of what it was.
        self.code_nav.graphs.insert(slot, cx.spawn(async move |viewer, cx| {
            let answer = built.await.map(|(answer, read)| {
                let _ = viewer.update(cx, |viewer, _| viewer.file_watch.read(&tile, read));
                answer
            });
            reply.finish(answer);
        }));
    }

    /// This app is a client of the board's host now, so that the host can ask it for graphs.
    pub(super) fn graphs_attached(&mut self, link: &Pusher, cx: &mut Context<Self>) {
        self.graphs.calls.attached(link.board());
        cx.notify();
    }

    /// Asks the host for the graphs of these tiles, which are not there or not of now.
    pub(super) fn refresh_graphs(&mut self, tiles: Vec<String>, cx: &mut Context<Self>) {
        let Some(link) = self.board_tabs.active_key().and_then(|key| self.agent_calls.link(key)) else { return };
        let Some(scene) = self.scene.as_ref().filter(|scene| !scene.closed && scene.board == link.board()) else { return };
        for id in tiles {
            let Some((object, calls)) = scene.object(&id).and_then(|object| Some((object, object.calls()?))) else { continue };
            let answer = link.request("object.reload", json!({"id": id, "timeoutMs": 0}));
            let tile = id.clone();
            let request = cx.spawn(async move |viewer, cx| {
                let answer = answer.await;
                if answer.is_ok() {
                    cx.background_executor().timer(SLOW).await;
                }
                let _ = viewer.update(cx, |viewer, cx| {
                    if let Some(asked) = viewer.graphs.calls.asked.get_mut(&tile) {
                        let Err(error) = answer else {
                            asked.slow = true;
                            if asked.waits.is_some() {
                                cx.notify();
                            }
                            return;
                        };
                        let failure = if let TransportError::Server { message, .. } = error { message } else { error.to_string() };
                        (asked.waits, asked.failure) = (None, Some(failure));
                        cx.notify();
                    }
                });
            });
            self.graphs.calls.asked.insert(id, Asked {
                board: scene.board.clone(), spec: calls.spec.clone(), rev: object.rev, waits: Some(calls.version), again: false, slow: false, failure: None, _request: request,
            });
        }
    }

    /// The node that the user picked in the tile that is selected.
    fn picked(&self) -> Option<(&BoardObject, &Arc<str>)> {
        let (tile, node) = self.graphs.calls.node.as_ref()?;
        let object = self.scene.as_ref()?.object(tile).filter(|_| self.selection.single() == Some(tile))?;
        Some((object, node))
    }

    pub(super) fn pick_node(&mut self, node: Option<(String, Arc<str>)>) {
        self.graphs.calls.node = node;
    }

    /// Lets go of the node that the user picked, if there is one.
    pub(super) fn drop_node(&mut self) -> bool {
        let picked = self.picked().is_some();
        self.graphs.calls.node = None;
        picked
    }

    /// The code of the node that the user picked: its tile, its file and its line.
    pub(super) fn node_place(&self) -> Option<(String, String, usize)> {
        let (object, code) = self.picked_code()?;
        Some((object.id.clone(), code.path.clone(), code.line))
    }

    pub(super) fn picked_code(&self) -> Option<(&BoardObject, &NodeCode)> {
        let (object, id) = self.picked()?;
        Some((object, object.graph()?.nodes.iter().find(|node| node.id == *id)?.code.as_ref()?))
    }

    /// Whether the node that the user picked opens or closes a level, and whether that has callers.
    pub(super) fn node_opens(&self) -> Option<(Opens, bool)> {
        let (object, id) = self.picked()?;
        let node = object.graph()?.nodes.iter().find(|node| node.id == *id)?;
        Some((node.code.as_ref()?.opens?, node.level < 0))
    }

    pub(super) fn open_node(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((tile, path, line)) = self.node_place() else { return false };
        self.open_code(&tile, &path, line, false, window, cx);
        true
    }

    /// Enter: opens the code of the node that the user picked, or picks the root of the selected graph.
    pub(super) fn enter_node(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.camera.zoom() < BODY_ZOOM {
            return false;
        }
        if self.open_node(window, cx) {
            return true;
        }
        let root = self.scene.as_ref().zip(self.selection.single()).and_then(|(scene, id)| {
            let nodes = &scene.object(id)?.calls()?.graph.as_ref()?.nodes;
            Some((id.to_owned(), nodes.iter().find(|node| node.code.as_ref().is_some_and(|code| code.root))?.id.clone()))
        });
        let found = root.is_some();
        self.pick_node(root);
        found
    }

    /// An arrow key: picks the next node that way.
    pub(super) fn step_node(&mut self, key: &str) -> bool {
        let Some((object, id)) = self.picked() else { return false };
        let Some(graph) = object.graph() else { return false };
        let Some(now) = graph.nodes.iter().position(|node| node.id == *id) else { return false };
        let middle = |at: usize| graph.nodes[at].frame.y + graph.nodes[at].frame.h / 2.;
        let from = graph.nodes[now].frame;
        let linked = |at: usize| graph.edges.iter().any(|edge| [edge.from, edge.to] == [now, at] || [edge.to, edge.from] == [now, at]);
        let next = (0..graph.nodes.len()).filter(|&at| {
            let to = graph.nodes[at].frame;
            match key {
                "left" => to.x < from.x,
                "right" => to.x > from.x,
                "up" => to.x == from.x && to.y < from.y,
                _ => to.x == from.x && to.y > from.y,
            }
        }).min_by(|&a, &b| {
            let away = |at: usize| ((graph.nodes[at].frame.x - from.x).abs(), !linked(at), (middle(at) - middle(now)).abs());
            let (a, b) = (away(a), away(b));
            a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.total_cmp(&b.2))
        });
        if let Some(next) = next {
            let node = (object.id.clone(), graph.nodes[next].id.clone());
            self.pick_node(Some(node));
        }
        true
    }

    /// Shows or hides what is behind the node that the user picked.
    pub(super) fn turn_node(&mut self, cx: &mut Context<Self>) {
        let Some((tile, node)) = self.graphs.calls.node.clone() else { return };
        let Some(calls) = self.scene.as_ref().and_then(|scene| scene.object(&tile)?.calls()) else { return };
        let mut expanded = self.edits.expanded(&tile).unwrap_or(&calls.spec.expanded).clone();
        match expanded.iter().position(|other| **other == *node) {
            Some(at) => drop(expanded.remove(at)),
            None => expanded.push(node.to_string()),
        }
        if self.can_review() {
            self.edits.queue_review(&tile, ReviewChange::Expanded(expanded));
            self.drain_edits();
        }
        cx.notify();
    }
}

/// The files that a call graph is of, on the board's host.
pub(super) fn files<'a>(calls: &'a CallTile, root: &'a str) -> impl Iterator<Item = String> + 'a {
    calls.files.iter().map(move |path| resolved(path, root).into_owned())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{super::tests::{press_viewer_key, with_keyboard_board}, *};
    use easl_desktop::Link;
    use gpui::{Modifiers, MouseButton, MouseDownEvent, point, px};
    use std::{fs, process::Command};

    #[test]
    fn the_scripts_tell_of_each_file_and_end_although_their_input_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().to_str().unwrap().to_owned();
        fs::create_dir_all(format!("{root}/kit/src")).unwrap();
        for (path, text) in [("a b.rs", "one\ntwo"), ("kit/Cargo.toml", ""), ("kit/src/lib.rs", "é\0\n")] {
            fs::write(format!("{root}/{path}"), text).unwrap();
        }
        let host = CodeHost::of(&Link::Socket(root.clone().into())).unwrap();
        let ask = |script, args: &[&str], files: &[&str]| {
            let files: Vec<_> = files.iter().map(|file| format!("{root}/{file}")).collect();
            smol::block_on(host.run("ask", script, args, told(&files).as_bytes(), MAX_FILE, SYMBOLS)).unwrap()
        };
        let output = ask(TEXTS, &[], &["a b.rs", "none.rs", "kit/src/lib.rs", "kit"]);
        assert_eq!(parse_texts(&output, 4), Some(vec![Some("one\ntwo".into()), None, Some("é\0\n".into()), None]));
        assert_eq!(parse_texts(&output[..output.len() - 3], 4), None);
        let output = ask(FIND_PROJECTS, &[&root, "go.mod", "Cargo.toml"], &["kit/src/lib.rs", "a b.rs"]);
        assert_eq!(String::from_utf8(output).unwrap(), format!("{root}/kit\n{root}\n"));
    }

    #[test]
    fn a_graph_is_of_the_worktree_that_its_file_or_its_agent_is_in() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap().to_str().unwrap().to_owned();
        let git = |args: &[&str]| {
            let done = Command::new("git").args(["-C", &format!("{top}/main"), "-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args).output().unwrap();
            assert!(done.status.success(), "{done:?}");
        };
        fs::create_dir_all(format!("{top}/main/app")).unwrap();
        fs::write(format!("{top}/main/app/a.rs"), "fn a() {}").unwrap();
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-qm", "Start"]);
        git(&["worktree", "add", "-q", &format!("{top}/lane")]);
        let host = CodeHost::of(&Link::Socket(top.clone().into())).unwrap();
        let place = |file: &str, toward: &str| {
            let args = [&*format!("{top}/main/app"), file, toward];
            let output = smol::block_on(host.run("ask", PLACE, &args, &[], MAX_FILE, SYMBOLS)).unwrap();
            String::from_utf8(output).unwrap().replace(&top, "").replace('\0', " ")
        };
        assert_eq!(place("a.rs", ""), "/main/app /main/app /main/app/a.rs");
        assert_eq!(place(&format!("{top}/lane/app/a.rs"), ""), "/main/app /lane/app /lane/app/a.rs");
        assert_eq!(place("", &format!("{top}/lane")), "/main/app /lane/app ");
        assert_eq!(place("", ""), "/main/app /main/app ");
        assert_eq!(place("gone/a.rs", ""), "/main/app /main/app ");
    }

    #[test]
    fn a_graph_is_asked_for_again_as_its_code_its_tile_or_the_connection_changes() {
        let object: BoardObject = serde_json::from_str(r#"{
            "id": "obj_calls", "type": "diagram", "rev": 2, "z": 1, "frame": {"x": 0, "y": 0, "w": 500, "h": 300}, "props": {"symbol": "run"}
        }"#).unwrap();
        let calls = object.calls().unwrap();
        let mut tiles = CallTiles::default();
        assert!(tiles.wants(&object, calls, "brd_a"));
        let asked = |rev, waits| Asked {
            board: "brd_a".into(), spec: calls.spec.clone(), rev, waits, again: false, slow: false, failure: None, _request: Task::ready(()),
        };
        tiles.asked.insert(object.id.clone(), asked(1, Some(calls.version)));
        assert!(tiles.wants(&object, calls, "brd_a"), "the host drops the graph of a tile that changed");
        tiles.asked.insert(object.id.clone(), asked(2, Some(calls.version)));
        tiles.again(&object.id);
        assert!(!tiles.wants(&object, calls, "brd_a"), "one is on its way");
        // The host says that the app went before it answered.
        tiles.asked.insert(object.id.clone(), asked(1, None));
        tiles.attached("brd_b");
        assert!(!tiles.wants(&object, calls, "brd_a"));
        tiles.attached("brd_a");
        assert!(tiles.wants(&object, calls, "brd_a"));
        tiles.asked.insert(object.id.clone(), asked(1, None));
        tiles.again(&object.id);
        assert!(tiles.wants(&object, calls, "brd_a"));
    }

    #[test]
    fn the_keys_and_the_pointer_pick_the_functions_of_a_graph() {
        let node = |name: &str, level: i64| json!({
            "id": format!("a.rs#{name}"), "name": name, "kind": "function", "path": "a.rs", "line": 3, "lines": {"start": 3, "end": 5}, "level": level,
            "excerpt": [{"line": 4, "text": "run();"}], "expandable": level == -1,
        });
        let edge = |from: &str, to: &str| json!({"from": format!("a.rs#{from}"), "to": format!("a.rs#{to}"), "lines": [4]});
        with_keyboard_board(json!([{
            "id": "obj_calls", "type": "diagram", "rev": 1, "z": 1, "frame": {"x": 100, "y": 100, "w": 1000, "h": 500},
            "props": {"kind": "calls", "symbol": "run", "graph": {
                "aim": {"kind": "calls", "symbol": "run", "direction": "both"}, "root": "a.rs#run", "computedAt": "2026-01-01T00:00:00Z",
                "nodes": [node("run", 0), node("near", -1), node("other", -1), node("called", 1)],
                "edges": [edge("near", "run"), edge("other", "run"), edge("run", "called")],
            }},
        }]), move |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let picked = |viewer: &Viewer| viewer.graphs.calls.node("obj_calls").map(|id| id.trim_start_matches("a.rs#").to_owned());
                viewer.selection.select("obj_calls");
                let camera = viewer.camera.offset;
                for (key, node) in [
                    ("enter", "run"), ("right", "called"), ("right", "called"), ("left", "run"), ("left", "near"), ("down", "other"),
                ] {
                    press_viewer_key(viewer, window, cx, key);
                    assert_eq!(picked(viewer).as_deref(), Some(node), "{key}");
                }
                assert_eq!(viewer.camera.offset, camera);
                press_viewer_key(viewer, window, cx, "escape");
                assert_eq!((picked(viewer), viewer.selection.single()), (None, Some("obj_calls")));

                // The sign is a target of its own, and the press beside the nodes picks none.
                let at = |viewer: &Viewer, window: &Window, node: &str, sign: bool| (0..100).flat_map(|x| (0..50).map(move |y| (x, y)))
                    .map(|(x, y)| point(px(105. + 10. * x as f32), px(105. + 10. * y as f32)))
                    .find(|&at| viewer.node_at(at, window).is_some_and(|(_, id, opens)| *id == *format!("a.rs#{node}") && opens == sign));
                viewer.selection.clear();
                let press = |position| MouseDownEvent {
                    button: MouseButton::Left, position, modifiers: Modifiers::default(), click_count: 1, first_mouse: false,
                };
                let place = at(viewer, window, "near", false).unwrap();
                assert!(!viewer.node_press(&press(place), window, cx), "the tile did not get the press");
                assert_eq!(picked(viewer).as_deref(), Some("near"));
                assert!(at(viewer, window, "other", true).is_some() && at(viewer, window, "run", true).is_none());
                viewer.selection.select("obj_calls");
                assert_eq!(viewer.node_place(), Some(("obj_calls".into(), "a.rs".into(), 3)));
                assert_eq!(viewer.node_opens(), Some((Opens::More, true)));
                assert!(!viewer.node_press(&press(point(px(105.), px(590.))), window, cx));
                assert_eq!(picked(viewer), None);
            }).unwrap();
        });
    }
}
