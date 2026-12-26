//! A function's call graph: what a diagram tile of `kind: calls` is of, and the graph that its host keeps in
//! `props.graph`, `DiagramGraph` in docs/contracts.md. An app that shows the board builds it, in [`build`].

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(feature = "viewer")]
mod build;
#[cfg(feature = "viewer")]
pub use build::{Code, build};

/// What a graph is of. Another aim starts over; more or less of the same one does not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Aim {
    kind: AimKind,
    /// The file that declares the root, from the board's root or absolute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The root, as `Type.member` or a bare name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// A 1-based line at or in the root, without a symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub direction: Direction,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum AimKind {
    #[default]
    Calls,
}

/// The side of the root on which the graph grows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    #[default]
    Incoming,
    Outgoing,
    Both,
}

/// What a tile's props ask for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Spec {
    pub aim: Aim,
    /// The levels on each side of the root.
    pub depth: usize,
    /// The nodes that show one level more than that.
    pub expanded: Vec<String>,
}

impl Spec {
    /// From the props that `prop` has. What the host would refuse counts as the default, as it does there.
    pub fn of(prop: impl Fn(&str) -> Option<Value>) -> Self {
        let text = |name| prop(name).and_then(|value| Some(value.as_str()?.to_owned())).filter(|text| !text.is_empty());
        let number = |name| prop(name).and_then(|value| value.as_f64());
        Self {
            aim: Aim {
                kind: AimKind::Calls,
                path: text("path"),
                symbol: text("symbol"),
                line: number("line").filter(|line| *line >= 1.).map(|line| line as usize),
                direction: prop("direction").and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default(),
            },
            depth: number("depth").map_or(2, |depth| depth.clamp(1., 4.) as usize),
            expanded: prop("expanded").and_then(|value| {
                Some(value.as_array()?.iter().filter_map(|id| Some(id.as_str()?.to_owned())).collect())
            }).unwrap_or_default(),
        }
    }

    /// The name of a tile without one of its own.
    pub fn title(&self, graph: Option<&Graph>) -> String {
        let of = match self.aim.direction {
            Direction::Incoming => "Callers of",
            Direction::Outgoing => "Calls from",
            Direction::Both => "Calls around",
        };
        let root = self.aim.symbol.clone()
            .or_else(|| Some(graph?.root()?.qualified()))
            .or_else(|| {
                let path = self.aim.path.as_deref()?;
                Some(format!("{}:{}", path.rsplit('/').next()?, self.aim.line.unwrap_or(1)))
            });
        root.map_or_else(|| "Calls".into(), |root| format!("{of} {root}"))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Graph {
    pub aim: Aim,
    /// The ID of the function that it is of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    /// Why it is empty, or not of now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// How many functions it leaves out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted: Option<usize>,
    pub computed_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    /// `path#Container.name`, with the line for the second of that name in the file.
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    pub kind: String,
    /// From the board's root, or absolute if it is not in there.
    pub path: String,
    /// The 1-based line of its name.
    pub line: usize,
    pub lines: Lines,
    /// Where it calls toward the root, or else its signature.
    pub excerpt: Vec<Excerpt>,
    /// Its column: callers are left of the root, at 0, and callees right of it.
    pub level: i64,
    /// Its symbol is gone from its file: this is what it was.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// What is behind it has not been asked for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expandable: bool,
    /// It shows more than the depth asks for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expanded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lines {
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Excerpt {
    pub line: usize,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    /// The caller.
    pub from: String,
    pub to: String,
    /// The 1-based lines of the calls, in the caller's file.
    pub lines: Vec<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

impl Node {
    pub fn qualified(&self) -> String {
        self.container.as_ref().map_or_else(|| self.name.clone(), |container| format!("{container}.{}", self.name))
    }

    /// Its symbol is gone.
    fn outdated(&mut self) {
        (self.stale, self.expandable) = (true, false);
    }
}

impl Graph {
    fn empty(aim: Aim) -> Self {
        Self { aim, root: None, nodes: Vec::new(), edges: Vec::new(), error: None, omitted: None, computed_at: String::new() }
    }

    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|node| node.id == id)
    }

    pub fn root(&self) -> Option<&Node> {
        self.node(self.root.as_deref()?)
    }

    /// `previous` with the reason why it is not of now, or an empty graph with that.
    #[cfg(feature = "viewer")]
    fn failed(aim: &Aim, previous: Option<Self>, reason: String) -> Self {
        Self { error: Some(reason), ..previous.unwrap_or_else(|| Self::empty(aim.clone())) }
    }

    /// `previous` as it was, but with a root that is gone.
    #[cfg(feature = "viewer")]
    fn stalled(mut previous: Self, reason: String) -> Self {
        if let Some(root) = previous.nodes.iter_mut().find(|node| Some(&node.id) == previous.root.as_ref()) {
            root.outdated();
        }
        Self { error: Some(reason), ..previous }
    }

    /// Keeps the nodes of `previous` whose symbols `vanished`, with their calls to and from what is still there.
    #[cfg(feature = "viewer")]
    fn keep(&mut self, previous: Self, vanished: &std::collections::HashSet<String>) {
        use std::collections::HashSet;

        let present: HashSet<String> = self.nodes.iter().map(|node| node.id.clone()).collect();
        let gone = |id: &String| vanished.contains(id) && !present.contains(id);
        let drawn: HashSet<(String, String)> = self.edges.iter().map(|edge| (edge.from.clone(), edge.to.clone())).collect();
        let kept = |id: &String| gone(id) || present.contains(id);
        self.edges.extend(previous.edges.into_iter()
            .filter(|edge| kept(&edge.from) && kept(&edge.to) && (gone(&edge.from) || gone(&edge.to)))
            .filter(|edge| !drawn.contains(&(edge.from.clone(), edge.to.clone())))
            .map(|edge| Edge { stale: true, ..edge }));
        self.nodes.extend(previous.nodes.into_iter().filter(|node| gone(&node.id)).map(|mut node| {
            node.outdated();
            node
        }));
    }
}
