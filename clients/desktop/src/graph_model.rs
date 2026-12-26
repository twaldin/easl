use crate::call_graph::{Direction, Graph, Spec};
use crate::{BoardObject, Frame, Kind, Scene};
use serde::{Deserialize, Deserializer, de::{self, SeqAccess, Visitor}};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, HashMap, HashSet}, fmt, hash::{DefaultHasher, Hash, Hasher}, sync::Arc,
};

const NODE_LIMIT: usize = 500;
const EDGE_LIMIT: usize = 2_000;
const SOURCE_LIMIT: usize = 8;
const WIDTH: f64 = 300.;
const COLUMN_GAP: f64 = 112.;
const ROW_GAP: f64 = 14.;
const MARGIN: f64 = 36.;
/// A call graph's measures, as the host has them for arrows to its nodes and for a tile's size to fit it.
const CALLS_GAP: f64 = 76.;
const CALLS_HEADER: f64 = 28.;
const PADDING: f64 = 8.;
pub const NAME_HEIGHT: f64 = 18.;
pub const PLACE_HEIGHT: f64 = 16.;
pub const CODE_LINE: f64 = 16.;
const CODE_GAP: f64 = 4.;

#[derive(Debug)]
pub struct KnowledgeGraph {
    pub nodes: Box<[GraphNode]>,
    pub edges: Box<[GraphEdge]>,
    pub size: [f64; 2],
    /// The room over it for a line of what it shows.
    pub header: f64,
}

/// A tile with a function's call graph.
#[derive(Debug)]
pub struct CallTile {
    pub spec: Spec,
    pub graph: Option<Arc<KnowledgeGraph>>,
    /// The graph is of what the tile is of now.
    pub current: bool,
    /// Another for each graph that the host writes.
    pub version: u64,
    /// Why the graph is not there, or is an old one.
    pub error: Option<String>,
    /// How much it shows.
    pub summary: String,
    /// The files that it is of.
    pub files: Box<[String]>,
}

/// What a node of a call graph shows of its function.
#[derive(Debug)]
pub struct NodeCode {
    pub path: String,
    pub line: usize,
    /// The first and last line of the function, and its name after that of the type it is in.
    pub extent: [usize; 2],
    pub symbol: String,
    /// What the function is in, and its file and line.
    pub place: String,
    pub lines: Box<[(String, String)]>,
    pub root: bool,
    /// The function is gone.
    pub stale: bool,
    /// It hides one level behind it, or shows one more than the others.
    pub opens: Option<Opens>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opens {
    More,
    Less,
}

#[derive(Debug)]
pub struct GraphNode {
    pub id: Arc<str>,
    pub name: String,
    pub detail: Option<Arc<str>>,
    pub excerpt: Box<[Box<str>]>,
    pub level: i64,
    pub status: Option<GraphStatus>,
    pub sources: Box<[GraphSource]>,
    pub code: Option<Box<NodeCode>>,
    pub frame: Frame,
}

#[derive(Debug)]
pub struct GraphEdge {
    pub from: usize,
    pub to: usize,
    pub label: Option<String>,
    /// One of its functions is gone.
    pub stale: bool,
    /// Cubic control points from the tail to the tip of the arrow.
    pub curve: [[f64; 2]; 4],
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GraphStatus {
    Taught,
    Practiced,
    Retained,
    Weak,
    Ok,
    Warn,
    Error,
    Pending,
    Unknown,
}

impl GraphStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Taught => "taught",
            Self::Practiced => "practiced",
            Self::Retained => "retained",
            Self::Weak => "weak",
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Pending => "pending",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug)]
pub struct GraphSource {
    pub session: Option<String>,
    pub message: Option<String>,
    pub board: Option<String>,
    pub tile: Option<String>,
}

impl GraphSource {
    fn decode(value: &RawValue) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct SourceWire<'a> {
            #[serde(borrow)]
            session: Option<&'a RawValue>,
            #[serde(borrow)]
            message: Option<&'a RawValue>,
            #[serde(borrow)]
            board: Option<&'a RawValue>,
            #[serde(borrow)]
            tile: Option<&'a RawValue>,
        }
        let SourceWire { session, message, board, tile } = read(value, "source")?;
        if [session, message, board, tile].iter().all(Option::is_none) {
            return Err("A graph source needs a board, tile, session, or message".into());
        }
        let field = |raw: Option<&RawValue>| -> Result<Option<String>, String> {
            raw.map(|raw| {
                let text = read_text(raw, 256, "source field")?;
                if text.is_empty() { Err("Graph source fields cannot be empty".into()) } else { Ok(text) }
            }).transpose()
        };
        Ok(Self { session: field(session)?, message: field(message)?, board: field(board)?, tile: field(tile)? })
    }

    /// An explicit tile takes precedence over a session. Message IDs are provenance only.
    pub fn target<'a>(&self, scene: &'a Scene) -> Option<&'a BoardObject> {
        if self.board.as_deref().is_some_and(|board| board != scene.board) {
            return None;
        }
        let terminals = scene.objects.iter().filter(|object| object.kind == Kind::Terminal);
        if let Some(tile) = &self.tile {
            terminals.into_iter().find(|object| object.id == *tile)
        } else {
            let session = self.session.as_deref()?;
            terminals.into_iter().find(|object| object.matches_terminal_session(session))
        }
    }
}

// Bound each collection before decoding any of its entries. Unknown storage fields (including
// aim metadata) are never materialized.
struct Entries<'a, const LIMIT: usize>(Vec<&'a RawValue>);

impl<'de, const LIMIT: usize> Deserialize<'de> for Entries<'de, LIMIT> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Bounded<const LIMIT: usize>;
        impl<'de, const LIMIT: usize> Visitor<'de> for Bounded<LIMIT> {
            type Value = Entries<'de, LIMIT>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "an array with at most {LIMIT} entries")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                for _ in 0..LIMIT {
                    let Some(entry) = seq.next_element()? else { return Ok(Entries(entries)) };
                    entries.push(entry);
                }
                if seq.next_element::<de::IgnoredAny>()?.is_some() {
                    return Err(de::Error::invalid_length(LIMIT + 1, &self));
                }
                Ok(Entries(entries))
            }
        }
        deserializer.deserialize_seq(Bounded::<LIMIT>)
    }
}

#[derive(Deserialize)]
struct GraphWire<'a> {
    #[serde(borrow)]
    nodes: &'a RawValue,
    #[serde(borrow)]
    edges: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct NodeWire<'a> {
    #[serde(borrow)]
    id: &'a RawValue,
    #[serde(borrow)]
    label: Option<&'a RawValue>,
    #[serde(borrow)]
    name: Option<&'a RawValue>,
    #[serde(borrow)]
    detail: Option<&'a RawValue>,
    level: Option<serde_json::Number>,
    #[serde(borrow)]
    sources: Option<&'a RawValue>,
    #[serde(borrow)]
    status: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct EdgeWire<'a> {
    #[serde(borrow)]
    from: &'a RawValue,
    #[serde(borrow)]
    to: &'a RawValue,
    #[serde(borrow)]
    label: Option<&'a RawValue>,
}

fn level(value: &serde_json::Number) -> Option<i64> {
    // Shared host schema reads JSON numbers as doubles before checking the signed integer range.
    let value = value.as_f64()?;
    (value >= 0. && value < -(i64::MIN as f64) && value.fract() == 0.).then_some(value as i64)
}

impl KnowledgeGraph {
    pub(crate) fn decode(knowledge: Option<&RawValue>) -> Result<Self, String> {
        let Some(raw) = knowledge else { return Err("Graph has no authored knowledge".into()) };
        let data: GraphWire<'_> = read(raw, "knowledge")?;
        let Entries(raw_nodes) = read::<Entries<'_, NODE_LIMIT>>(data.nodes, "nodes")?;
        if raw_nodes.is_empty() {
            return Err("Graph needs at least one node".into());
        }
        let mut nodes = Vec::with_capacity(raw_nodes.len());
        let mut given = Vec::with_capacity(raw_nodes.len());
        let mut ids = HashMap::with_capacity(raw_nodes.len());
        for raw in raw_nodes {
            let NodeWire { id, label, name, detail, level: given_level, sources, status } = read(raw, "node")?;
            let id = Arc::<str>::from(read_text(id, 256, "node ID")?);
            if id.is_empty() {
                return Err("A graph node needs a nonempty ID".into());
            }
            if ids.insert(Arc::clone(&id), nodes.len()).is_some() {
                return Err(format!("Duplicate graph node ID {id:?}"));
            }
            let Some(name) = label.filter(|raw| raw.get().starts_with('"')).or(name) else {
                return Err("A graph node needs a label or name".into());
            };
            let name = read_text(name, 512, "node label")?;
            if name.trim().is_empty() {
                return Err("A graph node needs a nonblank label".into());
            }
            let detail = detail.map(|raw| read_text(raw, 8192, "node detail")).transpose()?
                .filter(|text| !text.is_empty()).map(Arc::<str>::from);
            let excerpt = detail.as_deref().map_or_else(Box::default, |text| {
                text.lines().map(str::trim)
                    .filter(|line| !line.is_empty()).take(2)
                    .map(|line| line.chars().take(160).collect::<String>().into_boxed_str())
                    .collect()
            });
            given.push(match given_level.as_ref() {
                Some(value) => Some(level(value).ok_or("Graph levels must be nonnegative host integers")?),
                None => None,
            });
            let sources = if let Some(raw) = sources {
                let Entries(raw_sources) = read::<Entries<'_, SOURCE_LIMIT>>(raw, "sources")?;
                raw_sources.into_iter().map(GraphSource::decode).collect::<Result<_, _>>()?
            } else {
                Box::default()
            };
            let status = if let Some(raw) = status {
                // No status spelling uses more than nine ASCII characters.
                if raw.get().len() > 9 * 6 + 2 {
                    return Err("Invalid graph status".into());
                }
                Some(read(raw, "status")?)
            } else {
                None
            };
            nodes.push(GraphNode {
                id, name, detail, excerpt, level: 0, status, sources, code: None,
                frame: rect(0., 0., 0., 0.),
            });
        }
        let mut edges = Vec::new();
        let mut pairs = HashSet::new();
        if let Some(raw) = data.edges {
            let Entries(raw_edges) = read::<Entries<'_, EDGE_LIMIT>>(raw, "edges")?;
            pairs.reserve(raw_edges.len());
            edges.reserve_exact(raw_edges.len());
            for raw in raw_edges {
                let EdgeWire { from, to, label } = read(raw, "edge")?;
                let from = read_text(from, 256, "edge origin")?;
                let to = read_text(to, 256, "edge destination")?;
                let (Some(&from), Some(&to)) = (ids.get(from.as_str()), ids.get(to.as_str())) else {
                    return Err(format!("Graph edge {from:?} → {to:?} names a missing node"));
                };
                if !pairs.insert((from, to)) {
                    return Err(format!("Duplicate graph edge {:?} → {:?}", nodes[from].id, nodes[to].id));
                }
                let label = label.map(|raw| read_text(raw, 256, "edge label")).transpose()?;
                edges.push(GraphEdge { from, to, label: label.filter(|text| !text.is_empty()), stale: false, curve: [[0.; 2]; 4] });
            }
        }
        let levels = reasoning_levels(&nodes, &edges, &given)?;
        for (node, level) in nodes.iter_mut().zip(levels) {
            node.level = level;
        }
        let size = layout(&mut nodes, &mut edges, &pairs, COLUMN_GAP);
        Ok(Self { nodes: nodes.into(), edges: edges.into(), size, header: 0. })
    }

    fn of_calls(graph: Graph) -> Self {
        let mut ids = HashMap::with_capacity(graph.nodes.len());
        let root = graph.root;
        let mut nodes = Vec::with_capacity(graph.nodes.len());
        for node in graph.nodes {
            let symbol = node.qualified();
            let id = Arc::<str>::from(node.id);
            if ids.insert(Arc::clone(&id), nodes.len()).is_some() {
                continue;
            }
            let file = node.path.rsplit('/').next().unwrap_or_default();
            let digits = node.excerpt.last().map_or(0, |excerpt| excerpt.line.to_string().len());
            let place = node.container.iter().map(|container| format!("{container} · ")).collect::<String>();
            let code = NodeCode {
                place: format!("{place}{file}:{}", node.line),
                symbol,
                extent: [node.lines.start, node.lines.end],
                lines: node.excerpt.into_iter().map(|excerpt| (format!("{:>digits$}", excerpt.line), excerpt.text)).collect(),
                root: root.as_deref() == Some(&*id),
                stale: node.stale,
                opens: if node.expanded { Some(Opens::Less) } else { node.expandable.then_some(Opens::More) },
                path: node.path,
                line: node.line,
            };
            nodes.push(GraphNode {
                id, name: node.name, detail: None, excerpt: Box::default(), level: node.level, status: None, sources: Box::default(),
                code: Some(Box::new(code)), frame: rect(0., 0., 0., 0.),
            });
        }
        let mut pairs = HashSet::new();
        let mut edges = Vec::with_capacity(graph.edges.len());
        for edge in graph.edges {
            if let (Some(&from), Some(&to)) = (ids.get(edge.from.as_str()), ids.get(edge.to.as_str()))
                && pairs.insert((from, to))
            {
                edges.push(GraphEdge { from, to, label: None, stale: edge.stale, curve: [[0.; 2]; 4] });
            }
        }
        let size = layout(&mut nodes, &mut edges, &pairs, CALLS_GAP);
        Self { nodes: nodes.into(), edges: edges.into(), size, header: CALLS_HEADER }
    }

    /// How large it is on a tile whose body is `room`, drawn at `zoom`, and where. It never gets larger than it
    /// is for a tile that has more room.
    pub fn placed(&self, room: Frame, zoom: f64) -> (f64, Frame) {
        let header = (self.header * zoom).min(room.h);
        let (room, [width, height]) = (Frame { y: room.y + header, h: room.h - header, ..room }, self.size);
        let scale = (room.w / width).min(room.h / height).min(zoom);
        (scale, Frame {
            x: room.x + (room.w - width * scale) / 2.,
            y: room.y + (room.h - height * scale) / 2.,
            w: width * scale,
            h: height * scale,
        })
    }
}

impl CallTile {
    /// `raw` is the graph as the host keeps it.
    pub(crate) fn new(spec: Spec, raw: Option<&RawValue>) -> (Self, String) {
        let graph = raw.and_then(|raw| serde_json::from_str::<Graph>(raw.get()).ok())
            .filter(|graph| graph.nodes.len() <= NODE_LIMIT && graph.edges.len() <= EDGE_LIMIT);
        let title = spec.title(graph.as_ref());
        let mut version = DefaultHasher::new();
        raw.map(RawValue::get).hash(&mut version);
        let mut files: Vec<_> = graph.iter().flat_map(|graph| &graph.nodes).map(|node| node.path.clone())
            .chain(spec.aim.path.clone()).collect();
        files.sort_unstable();
        files.dedup();
        let mut tile = Self {
            current: graph.as_ref().is_some_and(|graph| graph.aim == spec.aim),
            version: version.finish(), files: files.into(), spec, graph: None, error: None, summary: String::new(),
        };
        if let Some(mut graph) = graph {
            tile.error = graph.error.take();
            if !graph.nodes.is_empty() {
                let count = graph.nodes.len() - 1;
                let what = match graph.aim.direction {
                    Direction::Incoming => "caller",
                    Direction::Outgoing => "call",
                    Direction::Both => "function",
                };
                tile.summary = format!("{count} {what}{} · depth {}", if count == 1 { "" } else { "s" }, tile.spec.depth);
                let stale = graph.nodes.iter().filter(|node| node.stale).count();
                for (count, what) in [(stale, "stale"), (graph.omitted.unwrap_or(0), "more")] {
                    if count > 0 {
                        tile.summary.push_str(&format!(" · {count} {what}"));
                    }
                }
                tile.graph = Some(Arc::new(KnowledgeGraph::of_calls(graph)));
            }
        }
        (tile, title)
    }
}

fn read<'a, T: Deserialize<'a>>(value: &'a RawValue, part: &str) -> Result<T, String> {
    serde_json::from_str(value.get()).map_err(|err| format!("Invalid graph {part}: {err}"))
}

fn read_text(value: &RawValue, limit: usize, field: &str) -> Result<String, String> {
    let too_long = || format!("Graph {field} exceeds {limit} UTF-8 bytes");
    // Even fully escaped ASCII needs at most six JSON bytes per UTF-8 byte, plus quotes.
    if value.get().len() > limit * 6 + 2 {
        return Err(too_long());
    }
    let text: String = read(value, field)?;
    if text.len() > limit { Err(too_long()) } else { Ok(text) }
}

fn reasoning_levels(nodes: &[GraphNode], edges: &[GraphEdge], given: &[Option<i64>]) -> Result<Vec<i64>, String> {
    if let Some(explicit) = given.iter().copied().collect::<Option<Vec<_>>>() {
        return Ok(explicit);
    }
    let mut incoming = vec![0; nodes.len()];
    let mut outgoing = vec![Vec::new(); nodes.len()];
    for edge in edges {
        incoming[edge.to] += 1;
        outgoing[edge.from].push(edge.to);
    }
    let mut queue: Vec<_> = (0..nodes.len()).filter(|&i| incoming[i] == 0).collect();
    let mut levels: Vec<_> = given.iter().map(|level| level.unwrap_or(0)).collect();
    let mut at = 0;
    let mut overflow = false;
    while let Some(&from) = queue.get(at) {
        at += 1;
        for &to in &outgoing[from] {
            if given[to].is_none() {
                if let Some(next) = levels[from].checked_add(1) {
                    levels[to] = levels[to].max(next);
                } else {
                    overflow = true;
                }
            }
            incoming[to] -= 1;
            if incoming[to] == 0 {
                queue.push(to);
            }
        }
    }
    if let Some(mut cycle) = incoming.iter().position(|&count| count != 0) {
        // Residual nodes can be downstream of a cycle. Follow residual predecessors until
        // we're guaranteed to be on the cycle before naming it.
        let mut parent = vec![0; nodes.len()];
        for edge in edges {
            if incoming[edge.from] != 0 && incoming[edge.to] != 0 {
                parent[edge.to] = edge.from;
            }
        }
        for _ in nodes {
            cycle = parent[cycle];
        }
        return Err(format!("Graph has a cycle through node {:?}: give every node a level or break the cycle", nodes[cycle].id));
    }
    if overflow {
        return Err("Graph reasoning depth exceeds the host integer range".into());
    }
    Ok(levels)
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> Frame {
    Frame { x, y, w, h }
}

fn height(node: &GraphNode) -> f64 {
    if let Some(code) = &node.code {
        let lines = code.lines.len() as f64;
        return 2. * PADDING + NAME_HEIGHT + PLACE_HEIGHT + if lines > 0. { CODE_GAP + lines * CODE_LINE } else { 0. };
    }
    if node.detail.is_some() { 70. } else { 50. }
}

/// One column for each level, `gap` apart, each in the order of what it is linked to in the next one toward
/// level 0.
fn layout(nodes: &mut [GraphNode], edges: &mut [GraphEdge], pairs: &HashSet<(usize, usize)>, gap: f64) -> [f64; 2] {
    let mut columns = BTreeMap::<i64, Vec<usize>>::new();
    let mut neighbours = vec![Vec::new(); nodes.len()];
    for (i, node) in nodes.iter().enumerate() {
        columns.entry(node.level).or_default().push(i);
    }
    for edge in edges.iter() {
        neighbours[edge.from].push(edge.to);
        neighbours[edge.to].push(edge.from);
    }
    let width = 2. * MARGIN + columns.len() as f64 * (WIDTH + gap) - gap;
    let column_height = |column: &[usize]| {
        column.iter().map(|&i| height(&nodes[i])).sum::<f64>() + (column.len() - 1) as f64 * ROW_GAP
    };
    let heights: Vec<_> = columns.values().map(|column| column_height(column)).collect();
    let tallest = heights.iter().copied().fold(0., f64::max);
    let mut positions = vec![0usize; nodes.len()];
    let mut rank = vec![f64::INFINITY; nodes.len()];
    let mut columns: Vec<_> = columns.into_iter().zip(heights).enumerate().collect();
    columns.sort_by_key(|(_, ((level, _), _))| level.unsigned_abs());
    for (column_index, ((level, column), height_sum)) in columns {
        for &i in &column {
            let (sum, count) = neighbours[i].iter().filter(|&&n| level != 0 && nodes[n].level == level - level.signum())
                .fold((0, 0), |(sum, count), &n| (sum + positions[n], count + 1));
            if count > 0 {
                rank[i] = sum as f64 / f64::from(count);
            }
        }
        let mut column = column;
        column.sort_by(|&a, &b| rank[a].total_cmp(&rank[b]));
        let x = MARGIN + column_index as f64 * (WIDTH + gap);
        let mut y = MARGIN + (tallest - height_sum) / 2.;
        for (row, i) in column.into_iter().enumerate() {
            let h = height(&nodes[i]);
            nodes[i].frame = rect(x, y, WIDTH, h);
            positions[i] = row;
            y += h + ROW_GAP;
        }
    }
    for edge in edges {
        let from = nodes[edge.from].frame;
        let to = nodes[edge.to].frame;
        let same_node = edge.from == edge.to;
        let reciprocal = !same_node && pairs.contains(&(edge.to, edge.from));
        edge.curve = curve(from, to, same_node, reciprocal);
    }
    [width, 2. * MARGIN + tallest]
}

fn curve(from: Frame, to: Frame, same_node: bool, reciprocal: bool) -> [[f64; 2]; 4] {
    let lane = if !reciprocal { 0. }
        else if from.x < to.x || (from.x == to.x && from.y < to.y) { -12. }
        else { 12. };
    let sy = from.y + lane + from.h * if same_node { 0.32 } else { 0.5 };
    let ey = to.y + lane + to.h * if same_node { 0.68 } else { 0.5 };
    let (start, end, reach_from, reach_to) = if from.x < to.x {
        let (start, end) = (from.x + from.w, to.x - 1.);
        let reach = (end - start) / 2.;
        (start, end, reach, -reach)
    } else if from.x > to.x {
        let (start, end) = (from.x, to.x + to.w + 1.);
        let reach = (start - end) / 2.;
        (start, end, -reach, reach)
    } else {
        (from.x, to.x - 1., 4. - MARGIN, 4. - MARGIN)
    };
    [[start, sy], [start + reach_from, sy], [end + reach_to, ey], [end, ey]]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BoardSnapshot;
    use serde_json::{Value, json};

    fn object(id: &str, kind: &str, props: Value) -> Value {
        json!({
            "id": id, "type": kind, "frame": {"x": 0, "y": 0, "w": 640, "h": 440},
            "rev": 1, "z": 0, "props": props
        })
    }

    fn authored(knowledge: Value) -> BoardObject {
        serde_json::from_str(&object("graph", "diagram", json!({
            "kind": "graph", "knowledge": knowledge,
            "graph": { "error": "stale calls cache", "nodes": [{ "id": "old", "name": "Wrong" }] }
        })).to_string()).unwrap()
    }

    #[test]
    fn authored_nodes_win_and_the_calls_tile_keeps_its_own_preview() {
        let tile = authored(json!({
            "nodes": [
                {"id":"p","name":"Premise","level":4,"status":"taught"},
                {"id":"q","label":"Practice","status":"practiced"},
                {"id":"r","label":"Retain","status":"retained"},
                {"id":"w","label":"Review","status":"weak"}
            ],
            "edges":[
                {"from":"q","to":"w","label":"revisit"},
                {"from":"p","to":"q","label":"apply"},
                {"from":"p","to":"r"},
                {"from":"q","to":"r","label":"remember"}
            ]
        }));
        let graph = tile.knowledge().unwrap().unwrap();
        assert_eq!(tile.title(), "Graph");
        assert_eq!(graph.nodes.iter().map(|n| (n.name.as_str(), n.level, n.status.unwrap().label())).collect::<Vec<_>>(),
            [("Premise", 4, "taught"), ("Practice", 5, "practiced"), ("Retain", 6, "retained"), ("Review", 6, "weak")]);
        assert_eq!(graph.edges.iter().map(|e| (graph.nodes[e.from].id.as_ref(), graph.nodes[e.to].id.as_ref(), e.label.as_deref())).collect::<Vec<_>>(),
            [("q", "w", Some("revisit")), ("p", "q", Some("apply")), ("p", "r", None), ("q", "r", Some("remember"))]);
        assert!(graph.nodes[0].frame.x < graph.nodes[1].frame.x);
        assert_eq!(graph.nodes[2].frame.x, graph.nodes[3].frame.x);
        assert_ne!(graph.nodes[2].frame.y, graph.nodes[3].frame.y);
        assert!(graph.edges[1].curve[0][0] < graph.edges[1].curve[3][0]);

        for knowledge in [Value::Null, json!({"nodes": "malformed"})] {
            assert!(authored(knowledge).knowledge().unwrap().is_err());
        }
        let calls: BoardObject = serde_json::from_str(&object("calls", "diagram", json!({
            "kind": "calls", "symbol": "open", "path": "board.rs",
            "knowledge": {"nodes": [{"id": "ignored", "name": "Ignored"}]}
        })).to_string()).unwrap();
        assert!(calls.knowledge().is_none());
        assert_eq!(calls.full_text(), Some("open\nboard.rs"));
    }

    #[test]
    fn cycles_require_every_level_and_explicit_levels_keep_reverse_edges_and_self_edges() {
        let edges = json!([
            {"from":"a","to":"b"}, {"from":"b","to":"a"}, {"from":"b","to":"b"}, {"from":"b","to":"c"}
        ]);
        let tile = authored(json!({
            "nodes":[{"id":"c","name":"Downstream"},{"id":"a","name":"A","level":0},{"id":"b","name":"B","level":1}],
            "edges":edges
        }));
        let problem = tile.knowledge().unwrap().unwrap_err();
        assert!(problem.contains("cycle") && !problem.contains("node \"c\""));
        let tile = authored(json!({
            "nodes":[{"id":"c","name":"Downstream","level":2},{"id":"a","name":"A","level":0},{"id":"b","name":"B","level":1}],
            "edges":edges
        }));
        let graph = tile.knowledge().unwrap().unwrap();
        assert!(graph.edges[1].curve[0][0] > graph.edges[1].curve[3][0]);
        assert_ne!(graph.edges[0].curve[0][1], graph.edges[1].curve[3][1]);
        assert_ne!(graph.edges[2].curve[0][1], graph.edges[2].curve[3][1]);
    }

    #[test]
    fn invalid_knowledge_does_not_drop_the_diagram_or_accept_partial_topology() {
        let one = json!({"id":"a","name":"One"});
        for knowledge in [
            json!({"nodes": [one, one]}),
            json!({"nodes": [one], "edges":[{"from":"a","to":"missing"}]}),
            json!({"nodes": [one], "edges":[{"from":"a","to":"a"},{"from":"a","to":"a","label":"duplicate"}]}),
            json!({"nodes":[{"id":"a","name":" ","level":1}]}),
            json!({"nodes":[{"id":"a","name":"A","level":-1}]}),
            json!({"nodes":[{"id":"a","name":"A","level":1.5}]}),
            json!({"nodes":[{"id":"a","name":"A","level":9223372036854775808_u64}]}),
            json!({"nodes":[{"id":"a","name":"A","status":"typo"}]}),
            json!({"nodes":[{"id":"a","name":"A","sources":[{}]}]}),
            json!({"nodes":[{"id":"a","name":"A","detail":"é".repeat(4097)}]}),
            json!({"nodes": vec![one; 501]}),
        ] {
            let tile = authored(knowledge);
            assert_eq!(tile.kind, Kind::Diagram);
            assert!(tile.knowledge().unwrap().is_err());
        }
    }

    #[test]
    fn edge_limit_counts_distinct_directed_pairs() {
        let nodes: Vec<_> = (0..65).map(|i| json!({"id": i.to_string(), "name": "Node"})).collect();
        let mut edges: Vec<_> = (0..65)
            .flat_map(|from| (from + 1..65).map(move |to| json!({"from": from.to_string(), "to": to.to_string()})))
            .take(2001).collect();
        assert!(authored(json!({"nodes": nodes, "edges": edges})).knowledge().unwrap().is_err());
        edges.pop();
        let tile = authored(json!({"nodes": nodes, "edges": edges}));
        assert_eq!(tile.knowledge().unwrap().unwrap().edges.len(), 2000);
    }

    #[test]
    fn provenance_targets_only_reachable_terminals_on_the_current_board() {
        let graph = authored(json!({"nodes":[{"id":"p","name":"Premise","sources":[
            {"board":"current","tile":"terminal","message":"observation"},
            {"board":"elsewhere","tile":"terminal"},
            {"session":"session-path"},
            {"session":"session-id"},
            {"tile":"not-a-terminal","session":"session-id"},
            {"message":"terminal"},
            {"tile":"missing"},
            {"board":"current"}
        ]}]}));
        let board: BoardSnapshot = serde_json::from_str(&json!({
            "board": "current", "root": ".", "revision": 1,
            "objects": [
                object("terminal", "terminal", json!({"agent":{"sessionId":"session-id","sessionPath":"session-path"}})),
                object("not-a-terminal", "note", json!({"markdown":"Not a terminal"}))
            ]
        }).to_string()).unwrap();
        let scene = Scene::from_snapshot(board);
        let sources = &graph.knowledge().unwrap().unwrap().nodes[0].sources;
        assert_eq!(sources.iter().map(|source| source.target(&scene).map(|object| object.id.as_str())).collect::<Vec<_>>(),
            [Some("terminal"), None, Some("terminal"), Some("terminal"), None, None, None, None]);
    }
}
