use super::{ZoomText, miniature::Pen};
use crate::palette::{INK, MUTED, OUTLINE, PANEL, RAISED, TILE, rgb};
use easl_desktop::Frame;
use gpui::{Div, FontWeight, PathBuilder, SharedString, Styled, canvas, div, point, prelude::*, px};
use std::{
    collections::{HashMap, VecDeque, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    mem::size_of,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(super) const MAX_SOURCE_BYTES: usize = 51_200;
const MAX_WIDTH: u16 = 8192;
const MAX_AREA: f32 = 4_194_304.;
const MAX_NODES: usize = 128;
const MAX_EDGES: usize = 500;
const MAX_GROUPS: usize = 16;
const MAX_ACTORS: usize = 24;
// Bound the work GPUI can do per visible diagram, including subdivided dashed strokes.
const MAX_STROKES: usize = 4096;
const CACHE_ENTRIES: usize = 512;
const CACHE_BYTES: usize = 32 * 1024 * 1024;
const PREPARATION_TIME: Duration = Duration::from_secs(10);
const RENDER_TIME: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Theme {
    Dark,
    #[cfg(test)]
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Invalid,
    Unsupported,
    TooLarge,
    PreparationTimeout,
    RenderTimeout,
}

impl Failure {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Invalid => "Invalid diagram",
            Self::Unsupported => "Unsupported diagram",
            Self::TooLarge => "Diagram too large",
            Self::PreparationTimeout | Self::RenderTimeout => "Diagram timed out",
        }
    }
}

type DiagramResult = Result<Arc<Diagram>, Failure>;

#[derive(Clone, Copy)]
struct Deadline {
    expires: Instant,
    failure: Failure,
}

impl Deadline {
    fn after(time: Duration, failure: Failure) -> Self {
        Self { expires: Instant::now() + time, failure }
    }

    fn check(self) -> Result<(), Failure> {
        if Instant::now() >= self.expires { Err(self.failure) } else { Ok(()) }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    hash: u64,
    width: u16,
    theme: Theme,
}

struct Entry {
    key: Key,
    source: Box<str>,
    result: DiagramResult,
    bytes: usize,
}

#[derive(Default)]
struct Cache {
    entries: VecDeque<Entry>,
    bytes: usize,
}

impl Cache {
    fn get(&mut self, key: Key, source: &str) -> Option<DiagramResult> {
        let index = self.entries.iter().rposition(|entry| entry.key == key && &*entry.source == source)?;
        let entry = self.entries.remove(index)?;
        let result = entry.result.clone();
        self.entries.push_back(entry);
        Some(result)
    }

    fn insert(&mut self, entry: Entry) -> DiagramResult {
        if let Some(hit) = self.get(entry.key, &entry.source) {
            return hit;
        }
        let result = entry.result.clone();
        if entry.bytes <= CACHE_BYTES {
            while self.entries.len() >= CACHE_ENTRIES || self.bytes + entry.bytes > CACHE_BYTES {
                self.bytes -= self.entries.pop_front().expect("cache bytes came from entries").bytes;
            }
            self.bytes += entry.bytes;
            self.entries.push_back(entry);
        }
        result
    }
}

#[derive(Default)]
pub(super) struct Renderer {
    cache: Mutex<Cache>,
}

impl Renderer {
    pub(super) fn render(&self, source: &str, width: u16, theme: Theme) -> DiagramResult {
        if source.len() > MAX_SOURCE_BYTES {
            return Err(Failure::TooLarge);
        }
        let preparation = Deadline::after(PREPARATION_TIME, Failure::PreparationTimeout);
        let mut hasher = DefaultHasher::new();
        source.hash(&mut hasher);
        let key = Key { hash: hasher.finish(), width: width.clamp(1, MAX_WIDTH), theme };
        if let Some(result) = self.cache.lock().unwrap().get(key, source) {
            return result;
        }
        let result = render_uncached(source, key, preparation, || {
            Deadline::after(RENDER_TIME, Failure::RenderTimeout)
        });
        if matches!(result, Err(Failure::PreparationTimeout)) {
            return result;
        }
        let bytes = size_of::<Entry>() + source.len()
            + result.as_ref().map_or(0, |diagram| diagram.bytes());
        let entry = Entry { key, source: source.into(), result, bytes };
        self.cache.lock().unwrap().insert(entry)
    }
}

fn render_uncached(
    source: &str,
    key: Key,
    preparation: Deadline,
    start_render: impl FnOnce() -> Deadline,
) -> DiagramResult {
    preparation.check()?;
    let parsed = parse(source, preparation);
    preparation.check()?;
    let parsed = parsed?;
    let render = start_render();
    render.check()?;
    let drawing = match parsed {
        Parsed::Network(graph, direction) => layout_network(graph, direction, render)?,
        Parsed::Sequence(sequence) => layout_sequence(sequence, render)?,
    };
    let diagram = Diagram::new(drawing, key.width, key.theme);
    render.check()?;
    Ok(Arc::new(diagram))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Box,
    Round,
    Circle,
    Diamond,
    Start,
    End,
}

#[derive(Clone, Copy)]
struct NodeSpec<'a> {
    id: &'a str,
    title: &'a str,
    shape: Shape,
    declared: bool,
}

impl<'a> NodeSpec<'a> {
    fn plain(id: &'a str) -> Self {
        Self { id, title: id, shape: Shape::Box, declared: false }
    }
}

struct Node<'a> {
    spec: NodeSpec<'a>,
    group: Option<usize>,
}

#[derive(Default)]
struct Nodes<'a> {
    nodes: Vec<Node<'a>>,
    indices: HashMap<&'a str, usize>,
}

impl<'a> Nodes<'a> {
    fn intern(&mut self, spec: NodeSpec<'a>, group: Option<usize>, limit: usize) -> Result<usize, Failure> {
        if let Some(&index) = self.indices.get(spec.id) {
            let node = &mut self.nodes[index];
            if let Some(group) = group {
                if node.group.is_some_and(|old| old != group) {
                    return Err(Failure::Unsupported);
                }
                node.group = Some(group);
            }
            if spec.declared {
                node.spec = spec;
            }
            return Ok(index);
        }
        if self.nodes.len() == limit {
            return Err(Failure::TooLarge);
        }
        let index = self.nodes.len();
        self.nodes.push(Node { spec, group });
        self.indices.insert(spec.id, index);
        Ok(index)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    Plain,
    Dashed,
    Heavy,
}

#[derive(Clone, Copy)]
struct Arrow {
    line: Line,
    head: bool,
}

const SOLID: Arrow = Arrow { line: Line::Plain, head: true };
const DASHED: Arrow = Arrow { line: Line::Dashed, head: true };
const BOLD: Arrow = Arrow { line: Line::Heavy, head: true };
const CONNECTOR: Arrow = Arrow { line: Line::Plain, head: false };

struct Edge<'a> {
    from: usize,
    to: usize,
    label: Option<&'a str>,
    arrow: Arrow,
}

#[derive(Default)]
struct Network<'a> {
    nodes: Nodes<'a>,
    edges: Vec<Edge<'a>>,
    groups: Vec<&'a str>,
}

impl<'a> Network<'a> {
    fn edge(&mut self, from: usize, to: usize, label: Option<&'a str>, arrow: Arrow) -> Result<(), Failure> {
        if self.edges.len() == MAX_EDGES {
            return Err(Failure::TooLarge);
        }
        self.edges.push(Edge { from, to, label, arrow });
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Down,
    Up,
    Right,
    Left,
}

impl Direction {
    fn parse(word: &str) -> Result<Self, Failure> {
        match word {
            "TD" | "TB" => Ok(Self::Down),
            "BT" => Ok(Self::Up),
            "LR" => Ok(Self::Right),
            "RL" => Ok(Self::Left),
            _ => Err(Failure::Invalid),
        }
    }

    fn horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    fn point(self, [along, across]: [f32; 2]) -> [f32; 2] {
        match self {
            Self::Down => [across, along],
            Self::Up => [across, -along],
            Self::Right => [along, across],
            Self::Left => [-along, across],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Region {
    Alt,
    Opt,
    Loop,
    Par,
}

enum SequenceRow<'a> {
    Message(Edge<'a>),
    Open(Region, &'a str),
    Branch(&'a str),
    Close,
}

#[derive(Default)]
struct Sequence<'a> {
    actors: Nodes<'a>,
    rows: Vec<SequenceRow<'a>>,
}

enum Parsed<'a> {
    Network(Network<'a>, Direction),
    Sequence(Sequence<'a>),
}

fn words(input: &str) -> (&str, &str) {
    input.split_once(char::is_whitespace).map_or((input, ""), |(word, tail)| (word, tail.trim_start()))
}

fn id(input: &str, hyphens: bool) -> Result<(&str, &str), Failure> {
    let valid = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut chars = input.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if !(valid(ch) || hyphens && start != 0 && ch == '-' && chars.peek().is_some_and(|&(_, next)| valid(next))) {
            if start == 0 {
                return Err(Failure::Invalid);
            }
            return Ok(input.split_at(start));
        }
        if start >= 128 {
            return Err(Failure::TooLarge);
        }
    }
    if input.is_empty() { Err(Failure::Invalid) } else { Ok((input, "")) }
}

fn complete_id(input: &str, hyphens: bool) -> Result<&str, Failure> {
    let (name, rest) = id(input.trim(), hyphens)?;
    if rest.is_empty() { Ok(name) } else { Err(Failure::Invalid) }
}

fn label(input: &str) -> Result<&str, Failure> {
    let input = input.trim();
    let input = if let Some(quoted) = input.strip_prefix('"') {
        quoted.strip_suffix('"').ok_or(Failure::Invalid)?
    } else {
        input
    };
    if input.is_empty() || input.contains(['<', '>', '\n', '\r', '\t']) {
        return Err(Failure::Invalid);
    }
    if input.chars().take(129).count() > 128 {
        return Err(Failure::TooLarge);
    }
    Ok(input)
}

fn flow_node(input: &str) -> Result<(NodeSpec<'_>, &str), Failure> {
    let (name, rest) = id(input, true)?;
    let rest = rest.trim_start();
    for (open, close, shape) in [
        ("((", "))", Shape::Circle),
        ("([", "])", Shape::Round),
        ("(", ")", Shape::Round),
        ("[", "]", Shape::Box),
        ("{", "}", Shape::Diamond),
    ] {
        if let Some(body) = rest.strip_prefix(open) {
            if body.starts_with(['[', '{', '(', '/', '\\']) {
                return Err(Failure::Unsupported);
            }
            let delimiters = body.split('"');
            let mut offset = 0;
            for (index, part) in delimiters.enumerate() {
                if index % 2 == 0 && let Some(end) = part.find(close) {
                    let end = offset + end;
                    let title = label(&body[..end])?;
                    return Ok((NodeSpec { id: name, title, shape, declared: true }, &body[end + close.len()..]));
                }
                offset += part.len() + 1;
            }
            return Err(Failure::Invalid);
        }
    }
    Ok((NodeSpec::plain(name), rest))
}

fn flow_arrow(input: &str) -> Result<(Arrow, Option<&str>, &str), Failure> {
    for (token, arrow) in [("-.->", DASHED), ("-->", SOLID), ("==>", BOLD), ("---", CONNECTOR)] {
        if let Some(rest) = input.strip_prefix(token) {
            let rest = rest.trim_start();
            if let Some(body) = rest.strip_prefix('|') {
                let (message, tail) = body.split_once('|').ok_or(Failure::Invalid)?;
                return Ok((arrow, Some(label(message)?), tail.trim_start()));
            }
            return Ok((arrow, None, rest));
        }
    }
    for (start, end, arrow) in [("-.", ".->", DASHED), ("--", "-->", SOLID), ("==", "==>", BOLD)] {
        if let Some(body) = input.strip_prefix(start) {
            let (message, tail) = body.split_once(end).ok_or(Failure::Invalid)?;
            return Ok((arrow, Some(label(message)?), tail.trim_start()));
        }
    }
    Err(Failure::Invalid)
}

fn comment(line: &str) -> Result<bool, Failure> {
    if let Some(body) = line.strip_prefix("%%") {
        if body.trim_start().starts_with('{') {
            return Err(Failure::Unsupported);
        }
        return Ok(true);
    }
    Ok(false)
}

fn flow_line<'a>(line: &'a str, graph: &mut Network<'a>, group: Option<usize>, deadline: Deadline) -> Result<(), Failure> {
    let mut tail = line;
    while !tail.is_empty() && !comment(tail)? {
        deadline.check()?;
        if matches!(words(tail).0, "click" | "style" | "class" | "classDef" | "linkStyle" | "subgraph" | "end" | "direction") {
            return Err(Failure::Unsupported);
        }
        let (node, rest) = flow_node(tail)?;
        let mut from = graph.nodes.intern(node, group, MAX_NODES)?;
        tail = rest.trim_start();
        loop {
            deadline.check()?;
            if tail.is_empty() || comment(tail)? {
                return Ok(());
            }
            if let Some(rest) = tail.strip_prefix(';') {
                tail = rest.trim_start_matches(';').trim_start();
                break;
            }
            let (arrow, message, rest) = flow_arrow(tail)?;
            let (node, rest) = flow_node(rest)?;
            let to = graph.nodes.intern(node, group, MAX_NODES)?;
            graph.edge(from, to, message, arrow)?;
            from = to;
            tail = rest.trim_start();
        }
    }
    Ok(())
}

fn state_node(input: &str, start: bool) -> Result<NodeSpec<'_>, Failure> {
    if input.trim() == "[*]" {
        return Ok(if start {
            NodeSpec { id: "[*]start", title: "", shape: Shape::Start, declared: true }
        } else {
            NodeSpec { id: "[*]end", title: "", shape: Shape::End, declared: true }
        });
    }
    let name = complete_id(input, true)?;
    Ok(NodeSpec { shape: Shape::Round, ..NodeSpec::plain(name) })
}

fn state_line<'a>(line: &'a str, graph: &mut Network<'a>, direction: &mut Direction) -> Result<(), Failure> {
    match words(line) {
        ("direction", rest) => *direction = Direction::parse(rest)?,
        ("state", rest) => {
            let (name, title) = if let Some((title, name)) = rest.rsplit_once(" as ") {
                (complete_id(name, true)?, label(title)?)
            } else {
                let name = complete_id(rest, true)?;
                (name, name)
            };
            graph.nodes.intern(NodeSpec { id: name, title, shape: Shape::Round, declared: true }, None, MAX_NODES)?;
        }
        _ => {
            let (route, message) = line.split_once(':').map_or((line, None), |(route, message)| (route, Some(message)));
            if let Some((from, to)) = route.split_once("-->") {
                let from = graph.nodes.intern(state_node(from, true)?, None, MAX_NODES)?;
                let to = graph.nodes.intern(state_node(to, false)?, None, MAX_NODES)?;
                graph.edge(from, to, message.map(label).transpose()?, SOLID)?;
            } else if let Some(message) = message {
                let name = complete_id(route, true)?;
                graph.nodes.intern(NodeSpec { id: name, title: label(message)?, shape: Shape::Round, declared: true }, None, MAX_NODES)?;
            } else {
                return Err(Failure::Invalid);
            }
        }
    }
    Ok(())
}

fn sequence_line<'a>(line: &'a str, sequence: &mut Sequence<'a>, regions: &mut Vec<Region>) -> Result<(), Failure> {
    if sequence.rows.len() == MAX_EDGES {
        return Err(Failure::TooLarge);
    }
    let (word, rest) = words(line);
    let row = match word {
        "actor" | "participant" => {
            let (name, tail) = words(rest);
            let name = complete_id(name, false)?;
            let title = if tail.is_empty() {
                name
            } else if let ("as", alias) = words(tail) {
                label(alias)?
            } else {
                return Err(Failure::Unsupported);
            };
            let shape = if word == "actor" { Shape::Round } else { Shape::Box };
            sequence.actors.intern(NodeSpec { id: name, title, shape, declared: true }, None, MAX_ACTORS)?;
            return Ok(());
        }
        "alt" | "opt" | "loop" | "par" => {
            if regions.len() == 8 {
                return Err(Failure::TooLarge);
            }
            let region = match word {
                "alt" => Region::Alt,
                "opt" => Region::Opt,
                "loop" => Region::Loop,
                _ => Region::Par,
            };
            regions.push(region);
            SequenceRow::Open(region, label(rest)?)
        }
        "else" if regions.last() == Some(&Region::Alt) => SequenceRow::Branch(label(rest)?),
        "and" if regions.last() == Some(&Region::Par) => SequenceRow::Branch(label(rest)?),
        "end" if rest.is_empty() && regions.pop().is_some() => SequenceRow::Close,
        _ => {
            let (route, message) = line.split_once(':').ok_or(Failure::Unsupported)?;
            let (from, tail) = id(route, false)?;
            let tail = tail.trim_start();
            let (arrow, to) = [
                ("-->>", DASHED),
                ("->>", SOLID),
                ("-->", Arrow { line: Line::Dashed, head: false }),
                ("->", CONNECTOR),
            ].into_iter().find_map(|(token, arrow)| tail.strip_prefix(token).map(|to| (arrow, to)))
                .ok_or(Failure::Unsupported)?;
            let to = complete_id(to, false)?;
            let from = sequence.actors.intern(NodeSpec::plain(from), None, MAX_ACTORS)?;
            let to = sequence.actors.intern(NodeSpec::plain(to), None, MAX_ACTORS)?;
            SequenceRow::Message(Edge { from, to, label: Some(label(message)?), arrow })
        }
    };
    sequence.rows.push(row);
    Ok(())
}

fn parse(source: &str, deadline: Deadline) -> Result<Parsed<'_>, Failure> {
    for (index, ch) in source.chars().enumerate() {
        if index % 256 == 0 {
            deadline.check()?;
        }
        if (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
            || matches!(ch, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            return Err(Failure::Invalid);
        }
    }
    let mut lines = source.lines().map(str::trim).filter(|line| !line.is_empty());
    let header = loop {
        deadline.check()?;
        let line = lines.next().ok_or(Failure::Invalid)?;
        if !comment(line)? {
            break line;
        }
    };
    let (header, inline) = header.split_once(';').map_or((header, None), |(header, body)| (header.trim_end(), Some(body.trim())));
    let lines = inline.into_iter().chain(lines);
    let (kind, rest) = words(header);
    if kind == "sequenceDiagram" && rest.is_empty() {
        let mut sequence = Sequence::default();
        let mut regions = Vec::new();
        for line in lines {
            deadline.check()?;
            if !line.is_empty() && !comment(line)? {
                sequence_line(line, &mut sequence, &mut regions)?;
            }
        }
        if sequence.actors.nodes.is_empty() || !regions.is_empty() {
            return Err(Failure::Invalid);
        }
        return Ok(Parsed::Sequence(sequence));
    }
    let mut graph = Network::default();
    let mut group = None;
    let is_flow = matches!(kind, "flowchart" | "graph");
    let mut direction = if is_flow {
        let (dir, rest) = words(rest);
        if !rest.is_empty() && !comment(rest)? {
            return Err(Failure::Invalid);
        }
        Direction::parse(dir)?
    } else if matches!(kind, "stateDiagram" | "stateDiagram-v2") && rest.is_empty() {
        Direction::Down
    } else {
        return Err(Failure::Unsupported);
    };
    for line in lines {
        deadline.check()?;
        if line.is_empty() || comment(line)? {
            continue;
        }
        if !is_flow {
            state_line(line, &mut graph, &mut direction)?;
            continue;
        }
        match words(line) {
            ("subgraph", title) => {
                if group.is_some() {
                    return Err(Failure::Unsupported);
                }
                if graph.groups.len() == MAX_GROUPS {
                    return Err(Failure::TooLarge);
                }
                let title = if let Some((name, body)) = title.split_once('[') {
                    complete_id(name, true)?;
                    body.strip_suffix(']').ok_or(Failure::Invalid)?
                } else {
                    title
                };
                group = Some(graph.groups.len());
                graph.groups.push(label(title)?);
            }
            ("end", "") if group.is_some() => {
                if !graph.nodes.nodes.iter().any(|node| node.group == group) {
                    return Err(Failure::Invalid);
                }
                group = None;
            }
            ("direction", dir) if group.is_some() => {
                if Direction::parse(dir)? != direction {
                    return Err(Failure::Unsupported);
                }
            }
            _ => flow_line(line, &mut graph, group, deadline)?,
        }
    }
    if graph.nodes.nodes.is_empty() || group.is_some() {
        return Err(Failure::Invalid);
    }
    Ok(Parsed::Network(graph, direction))
}

#[derive(Clone, Copy, Debug)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn around([x, y]: [f32; 2], [w, h]: [f32; 2]) -> Self {
        Self { x: x - w / 2., y: y - h / 2., w, h }
    }

    fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self { x, y, w: (self.x + self.w).max(other.x + other.w) - x, h: (self.y + self.h).max(other.y + other.h) - y }
    }

    fn padded(self, space: f32) -> Self {
        Self { x: self.x - space, y: self.y - space, w: self.w + 2. * space, h: self.h + 2. * space }
    }
}

#[derive(Debug)]
struct Caption {
    rect: Rect,
    text: SharedString,
    chip: bool,
}

#[derive(Debug)]
struct Block {
    rect: Rect,
    shape: Shape,
}

#[derive(Debug)]
struct Segment {
    from: [f32; 2],
    to: [f32; 2],
    heavy: bool,
}

#[derive(Debug, Default)]
struct Drawing {
    extent: Option<Rect>,
    panels: Vec<Rect>,
    blocks: Vec<Block>,
    strokes: Vec<Segment>,
    captions: Vec<Caption>,
}

fn caption_width(text: &str) -> f32 {
    8. + text.chars().map(|ch| if ch.is_ascii() { 10 } else { 14 }).sum::<u32>() as f32
}

fn block_size(node: NodeSpec<'_>) -> [f32; 2] {
    let width = (caption_width(node.title) + 12.).max(66.);
    match node.shape {
        Shape::Start | Shape::End => [18., 18.],
        Shape::Diamond => [width * 1.4, 48.],
        Shape::Circle => [width, width],
        _ => [width, 32.],
    }
}

impl Drawing {
    fn extend(&mut self, rect: Rect) {
        self.extent = Some(self.extent.map_or(rect, |old| old.union(rect)));
    }

    fn panel(&mut self, rect: Rect) {
        self.extend(rect);
        self.panels.push(rect);
    }

    fn caption(&mut self, at: [f32; 2], text: &str, chip: bool) {
        let rect = Rect::around(at, [caption_width(text), 18.]);
        self.extend(rect);
        self.captions.push(Caption { rect, text: text.to_owned().into(), chip });
    }

    fn block(&mut self, at: [f32; 2], spec: NodeSpec<'_>) -> Rect {
        let rect = Rect::around(at, block_size(spec));
        self.extend(rect);
        self.blocks.push(Block { rect, shape: spec.shape });
        if !spec.title.is_empty() {
            self.caption(at, spec.title, false);
        }
        rect
    }

    fn wire(&mut self, points: &[[f32; 2]], arrow: Arrow) -> Result<(), Failure> {
        let mut tip = None;
        for &[from, to] in points.array_windows::<2>() {
            let dx = to[0] - from[0];
            let dy = to[1] - from[1];
            let length = dx.hypot(dy);
            if length <= f32::EPSILON {
                continue;
            }
            let segment = |from, to| Segment { from, to, heavy: arrow.line == Line::Heavy };
            self.extend(Rect { x: from[0].min(to[0]), y: from[1].min(to[1]), w: dx.abs(), h: dy.abs() });
            let count = if arrow.line == Line::Dashed {
                ((length / 9.).ceil() as usize).clamp(1, 48)
            } else {
                1
            };
            if self.strokes.len() + count > MAX_STROKES {
                return Err(Failure::TooLarge);
            }
            if arrow.line == Line::Dashed {
                let at = |frac| [from[0] + frac * dx, from[1] + frac * dy];
                for index in 0..count {
                    self.strokes.push(segment(at(index as f32 / count as f32), at((index as f32 + 0.6) / count as f32)));
                }
            } else {
                self.strokes.push(segment(from, to));
            }
            tip = Some((to, dx / length, dy / length));
        }
        if let (true, Some((to, dx, dy))) = (arrow.head, tip) {
            if self.strokes.len() + 2 > MAX_STROKES {
                return Err(Failure::TooLarge);
            }
            let [x, y] = to;
            let back = [x - dx * 7., y - dy * 7.];
            for side in [-4., 4.] {
                let from = [back[0] + side * dy, back[1] - side * dx];
                self.extend(Rect { x: from[0], y: from[1], w: 0., h: 0. });
                self.strokes.push(Segment { from, to, heavy: arrow.line == Line::Heavy });
            }
        }
        Ok(())
    }
}

fn ranks(graph: &Network<'_>, deadline: Deadline) -> Result<Vec<usize>, Failure> {
    let count = graph.nodes.nodes.len();
    let mut outgoing = vec![Vec::new(); count];
    for (index, edge) in graph.edges.iter().enumerate() {
        outgoing[edge.from].push(index);
    }
    let mut visited = vec![false; count];
    let mut active = vec![false; count];
    let mut back = vec![false; graph.edges.len()];
    let mut order = Vec::with_capacity(count);
    let mut stack = Vec::new();
    for start in 0..count {
        deadline.check()?;
        if visited[start] {
            continue;
        }
        stack.push((start, 0));
        visited[start] = true;
        active[start] = true;
        while let Some((node, next)) = stack.last_mut() {
            deadline.check()?;
            if let Some(&index) = outgoing[*node].get(*next) {
                *next += 1;
                let to = graph.edges[index].to;
                if active[to] {
                    back[index] = true;
                } else if !visited[to] {
                    visited[to] = true;
                    active[to] = true;
                    stack.push((to, 0));
                }
            } else {
                active[*node] = false;
                order.push(*node);
                stack.pop();
            }
        }
    }
    let mut ranks = vec![0usize; count];
    for node in order.into_iter().rev() {
        deadline.check()?;
        for &index in &outgoing[node] {
            if !back[index] {
                let to = graph.edges[index].to;
                ranks[to] = ranks[to].max(ranks[node] + 1);
            }
        }
    }
    Ok(ranks)
}

fn layout_network(graph: Network<'_>, direction: Direction, deadline: Deadline) -> Result<Drawing, Failure> {
    let ranks = ranks(&graph, deadline)?;
    let span = ranks.iter().copied().max().unwrap_or_default() + 1;
    let lanes = graph.groups.len() + 1;
    let horizontal = direction.horizontal();
    let oriented = |[width, height]: [f32; 2]| if horizontal { [width, height] } else { [height, width] };
    let lane = |node: &Node<'_>| node.group.unwrap_or(lanes - 1);
    let mut extents = vec![0f32; span];
    let mut stacked = vec![vec![0f32; lanes]; span];
    let mut sizes = Vec::with_capacity(ranks.len());
    for (node, &rank) in graph.nodes.nodes.iter().zip(&ranks) {
        deadline.check()?;
        let [along, across] = oriented(block_size(node.spec));
        sizes.push([along, across]);
        extents[rank] = extents[rank].max(along);
        stacked[rank][lane(node)] += across + 24.;
    }
    let mut lane_widths = vec![0f32; lanes];
    let mut lane_start = vec![0f32; lanes];
    let mut outside = 0f32;
    for (index, start) in lane_start.iter_mut().enumerate() {
        deadline.check()?;
        let width = stacked.iter().map(|row| row[index]).fold(0f32, f32::max);
        *start = outside;
        lane_widths[index] = width;
        outside += width + 20.;
    }
    let mut gaps = vec![46f32; span];
    for edge in &graph.edges {
        deadline.check()?;
        if horizontal && ranks[edge.to] == ranks[edge.from] + 1 && let Some(text) = edge.label {
            gaps[ranks[edge.from]] = gaps[ranks[edge.from]].max(caption_width(text) + 18.);
        }
    }
    let mut cursor = 0.;
    let centers: Vec<_> = extents.iter().zip(gaps).map(|(extent, gap)| {
        let center = cursor + extent / 2.;
        cursor += extent + gap;
        center
    }).collect();
    for row in &mut stacked {
        for ((offset, start), width) in row.iter_mut().zip(&lane_start).zip(&lane_widths) {
            *offset = *start + (*width - *offset) / 2.;
        }
    }
    let mut drawing = Drawing::default();
    let mut positions = Vec::with_capacity(ranks.len());
    let mut group_boxes = vec![None::<Rect>; graph.groups.len()];
    for (index, node) in graph.nodes.nodes.iter().enumerate() {
        deadline.check()?;
        let rank = ranks[index];
        let offset = &mut stacked[rank][lane(node)];
        let across = sizes[index][1];
        let at = [centers[rank], *offset + across / 2.];
        *offset += across + 24.;
        positions.push(at);
        let rect = drawing.block(direction.point(at), node.spec);
        if let Some(index) = node.group {
            let area = &mut group_boxes[index];
            *area = Some(area.map_or(rect, |old| old.union(rect)));
        }
    }
    for (area, text) in group_boxes.into_iter().zip(graph.groups) {
        deadline.check()?;
        let mut rect = area.ok_or(Failure::Invalid)?.padded(10.);
        rect.y -= 20.;
        rect.h += 20.;
        rect.w = rect.w.max(caption_width(text) + 12.);
        drawing.panel(rect);
        drawing.caption([rect.x + caption_width(text) / 2. + 6., rect.y + 10.], text, false);
    }
    for edge in graph.edges {
        deadline.check()?;
        let [from, from_cross] = positions[edge.from];
        let [to, to_cross] = positions[edge.to];
        let start = from + sizes[edge.from][0] / 2.;
        let end = to - sizes[edge.to][0] / 2.;
        let start_rank = ranks[edge.from];
        let end_rank = ranks[edge.to];
        let exit = from + extents[start_rank] / 2. + 12.;
        let enter = to - extents[end_rank] / 2. - 12.;
        let at = if end_rank == start_rank + 1 {
            let middle = (exit + enter) / 2.;
            drawing.wire(&[[start, from_cross], [middle, from_cross], [middle, to_cross], [end, to_cross]].map(|pt| direction.point(pt)), edge.arrow)?;
            [middle, (from_cross + to_cross) / 2.]
        } else {
            let track = outside;
            outside += 12.;
            drawing.wire(&[[start, from_cross], [exit, from_cross], [exit, track], [enter, track], [enter, to_cross], [end, to_cross]].map(|pt| direction.point(pt)), edge.arrow)?;
            [(enter + exit) / 2., track]
        };
        if let Some(text) = edge.label {
            let [x, y] = direction.point(at);
            drawing.caption(if horizontal { [x, y - 11.] } else { [x + caption_width(text) / 2. + 5., y] }, text, true);
        }
    }
    Ok(drawing)
}

fn layout_sequence(sequence: Sequence<'_>, deadline: Deadline) -> Result<Drawing, Failure> {
    let actors = &sequence.actors.nodes;
    let mut widths = vec![0f32; actors.len()];
    let mut gaps = vec![76f32; actors.len()];
    for (width, actor) in widths.iter_mut().zip(actors) {
        *width = block_size(actor.spec)[0];
    }
    for row in &sequence.rows {
        deadline.check()?;
        if let SequenceRow::Message(edge) = row && edge.from != edge.to {
            let label_width = caption_width(edge.label.unwrap_or_default());
            let left = edge.from.min(edge.to);
            let distance = edge.from.abs_diff(edge.to) as f32;
            gaps[left] = gaps[left].max((label_width + 10.) / distance);
        }
    }
    let mut cursor = 0.;
    let x: Vec<_> = widths.iter().zip(gaps).map(|(width, gap)| {
        let at = cursor + width / 2.;
        cursor += width + gap;
        at
    }).collect();
    let mut drawing = Drawing::default();
    for (actor, &x) in actors.iter().zip(&x) {
        deadline.check()?;
        drawing.block([x, 16.], actor.spec);
    }
    let mut regions = Vec::new();
    let mut y = 48.;
    for row in sequence.rows {
        deadline.check()?;
        let depth = regions.len() as f32;
        let left = x[0] - widths[0] / 2. - (12. - depth) * 2.;
        let right = x[x.len() - 1] + widths[widths.len() - 1] / 2. + (12. - depth) * 2.;
        match row {
            SequenceRow::Message(edge) => {
                let from = x[edge.from];
                let to = x[edge.to];
                let text = edge.label.unwrap_or_default();
                if edge.from == edge.to {
                    let loop_x = from + 30.;
                    drawing.wire(&[[from, y + 10.], [loop_x, y + 10.], [loop_x, y + 29.], [from, y + 29.]], edge.arrow)?;
                    drawing.caption([from + 8. + caption_width(text) / 2., y], text, true);
                    y += 48.;
                } else {
                    drawing.wire(&[[from, y + 12.], [to, y + 12.]], edge.arrow)?;
                    drawing.caption([(from + to) / 2., y], text, true);
                    y += 34.;
                }
            }
            SequenceRow::Open(kind, text) => {
                let title = match kind {
                    Region::Alt => "alt",
                    Region::Loop => "loop",
                    Region::Opt => "opt",
                    Region::Par => "par",
                };
                let title_w = caption_width(title);
                drawing.caption([left + title_w / 2. + 4., y], title, true);
                drawing.caption([left + title_w + caption_width(text) / 2. + 4., y], text, true);
                regions.push([left, y - 9., right]);
                y += 22.;
            }
            SequenceRow::Branch(text) => {
                let &[left, _, right] = regions.last().expect("branch parsed inside region");
                drawing.wire(&[[left, y - 8.], [right, y - 8.]], Arrow { line: Line::Dashed, head: false })?;
                drawing.caption([left + caption_width(text) / 2. + 4., y + 1.], text, true);
                y += 22.;
            }
            SequenceRow::Close => {
                let [left, top, right] = regions.pop().expect("closed region parsed after open");
                drawing.panel(Rect { x: left, y: top, w: right - left, h: y - top - 9. });
                y += 6.;
            }
        }
    }
    for &at in &x {
        deadline.check()?;
        drawing.wire(&[[at, 32.], [at, y]], Arrow { line: Line::Dashed, head: false })?;
    }
    Ok(drawing)
}

#[derive(Debug)]
pub(super) struct Diagram {
    drawing: Drawing,
    offset: [f32; 2],
    scale: f32,
    width: f32,
    height: f32,
    theme: Theme,
}

impl Diagram {
    fn new(drawing: Drawing, width: u16, theme: Theme) -> Self {
        let extent = drawing.extent.expect("parsed diagram has nodes").padded(9.);
        let scale = (f32::from(width) / extent.w).min(f32::from(MAX_WIDTH) / extent.h)
            .min((MAX_AREA / (extent.w * extent.h)).sqrt()).min(1.);
        Self { drawing, offset: [-extent.x, -extent.y], scale, width: (extent.w * scale).ceil().min(f32::from(width)), height: (extent.h * scale).ceil(), theme }
    }

    fn bytes(&self) -> usize {
        let drawing = &self.drawing;
        size_of::<Self>() + 2 * size_of::<usize>()
            + drawing.panels.capacity() * size_of::<Rect>()
            + drawing.blocks.capacity() * size_of::<Block>()
            + drawing.strokes.capacity() * size_of::<Segment>()
            + drawing.captions.capacity() * size_of::<Caption>()
            + drawing.captions.iter().map(|caption| caption.text.len() + 4 * size_of::<usize>()).sum::<usize>()
    }

    pub(super) fn height(&self) -> f32 {
        self.height
    }

    /// Draws the diagram in the middle of `area` in the picture of its tile.
    pub(super) fn draw_small(&self, area: Frame, zoom: f64, pen: &mut Pen<'_>) {
        let scale = f64::from(self.scale) * zoom;
        let middle = |room: f64, side: f32| (pen.whole(room) - pen.whole(f64::from(side) * zoom)) / 2.;
        let at = [area.x + middle(area.w, self.width), area.y + middle(area.h, self.height)];
        let [x, y] = self.offset.map(f64::from);
        let place = |[a, b]: [f32; 2]| [at[0] + (f64::from(a) + x) * scale, at[1] + (f64::from(b) + y) * scale];
        let rect = |r: Rect, pen: &Pen<'_>| {
            let [x, y] = place([r.x, r.y]);
            let [w, h] = [r.w, r.h].map(|side| pen.whole(f64::from(side) * scale));
            Frame { x, y, w, h }
        };
        pen.within(at, |pen| {
            for &panel in self.drawing.panels.iter().rev() {
                let frame = rect(panel, pen);
                pen.rounded(frame, 4. * scale, PANEL, Some(OUTLINE));
            }
            for segment in &self.drawing.strokes {
                let ends = [segment.from, segment.to].map(|end| place(end).map(|at| at as f32));
                pen.line(ends.to_vec(), if segment.heavy { 2.4 } else { 1.2 } * scale, OUTLINE);
            }
            for block in &self.drawing.blocks {
                let frame = rect(block.rect, pen);
                let radius = match block.shape {
                    Shape::Box => 4. * scale,
                    Shape::Round => 12. * scale,
                    Shape::Diamond => {
                        let [left, middle, right] = [0., 0.5, 1.].map(|part| frame.x + frame.w * part);
                        let [top, center, bottom] = [0., 0.5, 1.].map(|part| frame.y + frame.h * part);
                        pen.triangle([[left, center], [middle, top], [right, center]], RAISED);
                        pen.triangle([[left, center], [middle, bottom], [right, center]], RAISED);
                        let edge = [[middle, top], [right, center], [middle, bottom], [left, center], [middle, top]];
                        pen.line(edge.iter().map(|at| at.map(|at| at as f32)).collect(), scale, OUTLINE);
                        continue;
                    }
                    _ => f64::from(block.rect.h) * scale / 2.,
                };
                pen.rounded(frame, radius, if block.shape == Shape::Start { INK } else { RAISED }, Some(OUTLINE));
                if block.shape == Shape::End {
                    let dot = Frame { x: frame.x + 4. * scale + pen.point(), y: frame.y + 4. * scale + pen.point(), w: 10. * scale, h: 10. * scale };
                    pen.rounded(dot, 5. * scale, INK, None);
                }
            }
            for caption in &self.drawing.captions {
                let frame = rect(caption.rect, pen);
                if caption.chip {
                    pen.rounded(frame, 3. * scale, TILE, None);
                }
                let style = pen.style(false, FontWeight::NORMAL, [12. * scale, frame.h], if caption.chip { MUTED } else { INK });
                pen.runs(caption.text.clone(), vec![(caption.text.len(), style.font, style.color)], style, [frame.x, frame.y], frame.w, 1, 0.5);
            }
        });
    }

    pub(super) fn paint(self: &Arc<Self>, zoom: f32) -> Div {
        let [surface, panel, node, outline, ink, muted] = match self.theme {
            Theme::Dark => [TILE, PANEL, RAISED, OUTLINE, INK, MUTED],
            #[cfg(test)]
            Theme::Light => [0xffffff, 0xf2f2f2, 0xe7e7e7, 0x6b6b6b, 0x222222, 0x505050],
        };
        let scale = self.scale * zoom;
        let [x, y] = self.offset;
        let rect = |r: Rect| div().absolute().left(px((r.x + x) * scale)).top(px((r.y + y) * scale))
            .w(px(r.w * scale)).h(px(r.h * scale));
        let diagram = Arc::clone(self);
        div().relative().flex_none().overflow_hidden().w(px(self.width * zoom)).h(px(self.height * zoom))
            .children(self.drawing.panels.iter().rev().map(|&area| {
                rect(area).bg(rgb(panel)).border_1().border_color(rgb(outline)).rounded(px(4. * scale))
            }))
            .child(canvas(|_, _, _| (), move |bounds, (), window, _| {
                let at = |[a, b]: [f32; 2]| bounds.origin + point(px((a + x) * scale), px((b + y) * scale));
                let mut normal = PathBuilder::stroke(px(1.2 * scale));
                let mut bold = PathBuilder::stroke(px(2.4 * scale));
                for segment in &diagram.drawing.strokes {
                    let path = if segment.heavy { &mut bold } else { &mut normal };
                    path.move_to(at(segment.from));
                    path.line_to(at(segment.to));
                }
                for path in [normal, bold] {
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(outline));
                    }
                }
                for block in &diagram.drawing.blocks {
                    if block.shape != Shape::Diamond {
                        continue;
                    }
                    let Rect { x, y, w, h } = block.rect;
                    for (mut path, color) in [(PathBuilder::fill(), node), (PathBuilder::stroke(px(scale)), outline)] {
                        path.move_to(at([x + w / 2., y]));
                        path.line_to(at([x + w, y + h / 2.]));
                        path.line_to(at([x + w / 2., y + h]));
                        path.line_to(at([x, y + h / 2.]));
                        path.close();
                        if let Ok(path) = path.build() {
                            window.paint_path(path, rgb(color));
                        }
                    }
                }
            }).absolute().inset_0())
            .children(self.drawing.blocks.iter().filter(|block| block.shape != Shape::Diamond).map(|block| {
                let radius = match block.shape {
                    Shape::Box => 4.,
                    Shape::Round => 12.,
                    _ => block.rect.h / 2.,
                };
                let body = rect(block.rect).rounded(px(radius * scale)).border_1().border_color(rgb(outline))
                    .bg(rgb(if block.shape == Shape::Start { ink } else { node }));
                if block.shape == Shape::End {
                    body.child(div().absolute().left(px(4. * scale)).top(px(4. * scale))
                        .w(px(10. * scale)).h(px(10. * scale)).rounded(px(5. * scale)).bg(rgb(ink)))
                } else {
                    body
                }
            }))
            .children(self.drawing.captions.iter().map(|caption| {
                let text = rect(caption.rect).text_size(px(12. * scale)).line_height(px(caption.rect.h * scale))
                    .text_center().text_color(rgb(if caption.chip { muted } else { ink }))
                    .whitespace_nowrap().overflow_hidden().child(ZoomText::new(caption.text.clone(), scale));
                if caption.chip { text.bg(rgb(surface)).rounded(px(3. * scale)) } else { text }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOW: &str = "flowchart TD\nFirst --> Second";

    fn labels(diagram: &Diagram) -> Vec<&str> {
        diagram.drawing.captions.iter().map(|caption| caption.text.as_ref()).collect()
    }

    #[test]
    fn flowcharts_keep_labels_direction_and_natural_size() {
        let renderer = Renderer::default();
        let down = renderer.render(FLOW, 640, Theme::Dark).unwrap();
        let across = renderer.render("graph LR; First --> Second", 640, Theme::Dark).unwrap();
        assert_eq!(labels(&down), ["First", "Second"]);
        assert!(down.width < down.height());
        assert!(across.width > across.height());
        assert!(down.drawing.blocks[0].rect.y < down.drawing.blocks[1].rect.y);
        assert!(across.drawing.blocks[0].rect.x < across.drawing.blocks[1].rect.x);
        let right_to_left = renderer.render("graph RL\nFirst --> Second", 640, Theme::Dark).unwrap();
        assert!(right_to_left.drawing.blocks[0].rect.x > right_to_left.drawing.blocks[1].rect.x);
        let width = renderer.render(FLOW, 960, Theme::Dark).unwrap();
        assert_eq!([width.width, width.height()], [down.width, down.height()]);
        let narrow = renderer.render(FLOW, 52, Theme::Dark).unwrap();
        assert_eq!(narrow.width, 52.);
        assert!(narrow.height() < down.height());
    }

    #[test]
    fn ranked_dag_places_a_join_after_both_parents() {
        let diagram = Renderer::default().render(
            "flowchart TD\nsubgraph Work\nA[Start] --> B{Check}\nA --> C(Build)\nend\nB -->|yes| D[Ship]\nC -. compiled .-> D",
            620, Theme::Dark,
        ).unwrap();
        let nodes = &diagram.drawing.blocks;
        assert_eq!(nodes[1].shape, Shape::Diamond);
        assert!(nodes[0].rect.y < nodes[1].rect.y);
        assert_eq!(nodes[1].rect.y + nodes[1].rect.h / 2., nodes[2].rect.y + nodes[2].rect.h / 2.);
        assert!(nodes[3].rect.y > nodes[1].rect.y && nodes[3].rect.y > nodes[2].rect.y);
        assert_eq!(labels(&diagram), ["Start", "Check", "Build", "Ship", "Work", "yes", "compiled"]);
    }

    #[test]
    fn sequence_preserves_message_order_and_draws_return_toward_sender() {
        let diagram = Renderer::default().render(
            "sequenceDiagram\nactor Alice as Alice 🐈\nparticipant Bob\nAlice->>Bob: Request\nalt Available\nBob-->>Alice: Reply\nelse Empty\nBob->>Bob: Fetch\nend",
            600, Theme::Dark,
        ).unwrap();
        assert_eq!(labels(&diagram), ["Alice 🐈", "Bob", "Request", "alt", "Available", "Reply", "Empty", "Fetch"]);
        let x = diagram.drawing.blocks[0].rect;
        let actor_center = x.x + x.w / 2.;
        let reply = &diagram.drawing.captions[5].rect;
        assert!(diagram.drawing.strokes.iter().any(|stroke| {
            stroke.to[0] == actor_center && stroke.from[0] > stroke.to[0] && stroke.to[1] > reply.y
        }));
    }

    #[test]
    fn state_graph_draws_terminal_markers_and_a_cycle() {
        let diagram = Renderer::default().render(
            "stateDiagram-v2\ndirection LR\n[*] --> Idle\nstate \"Active job\" as Busy\nIdle --> Busy : begin\nBusy --> Idle : retry\nBusy --> [*] : finish",
            600, Theme::Dark,
        ).unwrap();
        assert_eq!(labels(&diagram), ["Idle", "Active job", "begin", "retry", "finish"]);
        let blocks = &diagram.drawing.blocks;
        assert_eq!(blocks[0].shape, Shape::Start);
        assert_eq!(blocks[3].shape, Shape::End);
        assert!(blocks[0].rect.x < blocks[1].rect.x && blocks[1].rect.x < blocks[2].rect.x && blocks[2].rect.x < blocks[3].rect.x);
        assert!(diagram.drawing.captions[3].rect.y > blocks[2].rect.y + blocks[2].rect.h);
    }

    #[test]
    fn active_syntax_and_malformed_content_fail_closed() {
        let renderer = Renderer::default();
        for (source, failure) in [
            ("%%{init: {\"securityLevel\": \"loose\"}}%%\nflowchart TD\nA-->B", Failure::Unsupported),
            ("flowchart TD\nA-->B\nclick A callback", Failure::Unsupported),
            ("flowchart TD\nA[<img src='https://invalid.test'>]-->B", Failure::Invalid),
            ("flowchart LR\nA[unfinished", Failure::Invalid),
            ("flowchart LR\nA-->B %%{init: {}}%%", Failure::Unsupported),
            ("stateDiagram-v2\nA --> B : \u{202e}spoof", Failure::Invalid),
            ("sequenceDiagram\nAlice->>Bob: Request\nalt Timeout", Failure::Invalid),
            ("gantt\ntitle Schedule", Failure::Unsupported),
        ] {
            assert_eq!(renderer.render(source, 400, Theme::Dark).unwrap_err(), failure, "{source}");
        }
        let oversized = "🧪".repeat(MAX_SOURCE_BYTES / 4 + 1);
        assert_eq!(renderer.render(&oversized, 400, Theme::Dark).unwrap_err(), Failure::TooLarge);
        let crowded = format!("flowchart LR\n{}", "A-->B\n".repeat(MAX_EDGES + 1));
        assert_eq!(renderer.render(&crowded, 400, Theme::Dark).unwrap_err(), Failure::TooLarge);
        let dense = format!("flowchart TD\n{}", "A -.-> A\n".repeat(200));
        assert_eq!(renderer.render(&dense, 400, Theme::Dark).unwrap_err(), Failure::TooLarge);
        assert_eq!(labels(&renderer.render(FLOW, 400, Theme::Dark).unwrap()), ["First", "Second"]);
    }

    #[test]
    fn deadlines_are_separate_and_disallow_late_results() {
        let key = Key { hash: 0, width: 640, theme: Theme::Dark };
        let preparation = || Deadline::after(PREPARATION_TIME, Failure::PreparationTimeout);
        let expired = |failure| Deadline { expires: Instant::now(), failure };
        assert_eq!(render_uncached(FLOW, key, expired(Failure::PreparationTimeout), || {
            panic!("render must not start on a preparation timeout")
        }).unwrap_err(), Failure::PreparationTimeout);
        assert_eq!(render_uncached(FLOW, key, preparation(), || expired(Failure::RenderTimeout)).unwrap_err(), Failure::RenderTimeout);
        assert!(matches!(parse(FLOW, expired(Failure::PreparationTimeout)), Err(Failure::PreparationTimeout)));
        let Ok(Parsed::Network(graph, direction)) = parse(FLOW, preparation()) else {
            panic!("expected a flowchart");
        };
        assert!(matches!(layout_network(graph, direction, expired(Failure::RenderTimeout)), Err(Failure::RenderTimeout)));
        assert_eq!(labels(&render_uncached(FLOW, key, preparation(), || Deadline::after(RENDER_TIME, Failure::RenderTimeout)).unwrap()), ["First", "Second"]);
    }

    #[test]
    fn cache_separates_source_width_and_theme_and_confirms_hash_matches() {
        let renderer = Renderer::default();
        let dark = renderer.render(FLOW, 640, Theme::Dark).unwrap();
        assert!(Arc::ptr_eq(&dark, &renderer.render(FLOW, 640, Theme::Dark).unwrap()));
        assert!(!Arc::ptr_eq(&dark, &renderer.render(FLOW, 52, Theme::Dark).unwrap()));
        let light = renderer.render(FLOW, 640, Theme::Light).unwrap();
        assert_eq!(light.theme, Theme::Light);
        assert!(!Arc::ptr_eq(&dark, &light));

        let key = Key { hash: 7, width: 640, theme: Theme::Dark };
        let mut cache = Cache::default();
        let other = "flowchart LR\nA --> B";
        let across = renderer.render(other, 640, Theme::Dark).unwrap();
        cache.insert(Entry { key, source: FLOW.into(), result: Ok(dark.clone()), bytes: dark.bytes() }).unwrap();
        cache.insert(Entry { key, source: other.into(), result: Ok(across), bytes: 1024 }).unwrap();
        assert_eq!(labels(&cache.get(key, FLOW).unwrap().unwrap()), ["First", "Second"]);
        assert_eq!(labels(&cache.get(key, other).unwrap().unwrap()), ["A", "B"]);
        assert!(cache.get(key, "foreign source").is_none());
    }

    #[test]
    fn cache_evicts_old_entries_and_respects_the_byte_limit() {
        let mut cache = Cache::default();
        let key = Key { hash: 1, width: 640, theme: Theme::Dark };
        let insert = |cache: &mut Cache, source: Box<str>, bytes| {
            let _ = cache.insert(Entry { key, source, result: Err(Failure::Invalid), bytes });
        };
        insert(&mut cache, "old".into(), CACHE_BYTES - 2);
        insert(&mut cache, "current".into(), 3);
        assert!(cache.get(key, "old").is_none());
        assert_eq!(cache.get(key, "current").unwrap().unwrap_err(), Failure::Invalid);
        for index in 0..CACHE_ENTRIES {
            insert(&mut cache, index.to_string().into(), 1);
        }
        assert!(cache.get(key, "current").is_none());
        assert!(cache.get(key, "0").is_some());
    }
}
