use crate::call_graph::Spec;
use crate::graph_model::{CallTile, KnowledgeGraph};
use serde::{
    Deserialize, Deserializer,
    de::{
        self, DeserializeOwned, IgnoredAny, MapAccess, SeqAccess, Visitor,
        value::MapAccessDeserializer,
    },
};
use serde_json::{Map, Value, value::RawValue};
use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
    marker::PhantomData,
    sync::{Arc, OnceLock},
};

mod avoid;
#[cfg(feature = "viewer")]
mod note_block;
#[cfg(feature = "viewer")]
pub use note_block::{NoteBlock, NoteLines, NotePlace};

#[derive(Debug, Deserialize)]
pub struct BoardSnapshot {
    pub board: String,
    pub root: String,
    pub revision: u64,
    #[serde(default)]
    pub closed: bool,
    /// The host's name for this opening of the board, if it reports one (easld does): an answer
    /// that names it is refused once the board has closed since, rather than written to the board
    /// as it opened again.
    #[serde(default)]
    pub opening: Option<String>,
    #[serde(default, rename = "terminalHome", deserialize_with = "terminal_home")]
    pub terminal_home: Option<String>,
    #[serde(default)]
    pub merged: Vec<String>,
    pub objects: Vec<BoardObject>,
    #[serde(default, deserialize_with = "attention_markers")]
    pub attention: Vec<AttentionMarker>,
    #[serde(default, rename = "composerReceipts", deserialize_with = "optional_vec")]
    pub composer_receipts: Vec<crate::transport::ComposerReceipt>,
}

fn optional_vec<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    let raw = Option::<&RawValue>::deserialize(deserializer)?;
    Ok(raw
        .and_then(|value| serde_json::from_str(value.get()).ok())
        .unwrap_or_default())
}

fn attention_markers<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<AttentionMarker>, D::Error> {
    #[derive(Deserialize)]
    struct Entry(#[serde(deserialize_with = "marker")] Option<AttentionMarker>);

    fn marker<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<AttentionMarker>, D::Error> {
        let raw = <&RawValue>::deserialize(deserializer)?;
        Ok(parse::<AttentionMarker>(Some(raw))
            .filter(|marker| !marker.id.is_empty() && !marker.raised_at.is_empty()))
    }

    Ok(optional_vec::<_, Entry>(deserializer)?
        .into_iter()
        .filter_map(|Entry(marker)| marker)
        .collect())
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionMarker {
    pub id: String,
    pub message: Option<String>,
    pub raised_by: Option<String>,
    /// The host's exact stamp, echoed when acknowledging this raise.
    pub raised_at: String,
}

impl BoardSnapshot {
    pub(crate) fn has_distinct_ids(&self) -> bool {
        let mut ids = std::collections::HashSet::with_capacity(self.objects.len());
        !self.board.is_empty()
            && self
                .objects
                .iter()
                .all(|object| !object.id.is_empty() && ids.insert(&object.id))
    }
}

fn terminal_home<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let raw = Option::<&RawValue>::deserialize(deserializer)?;
    // Malformed optional metadata can disable attachment, not the rest of the board.
    Ok(raw.map(|raw| serde_json::from_str(raw.get()).unwrap_or_default()))
}

/// What a changes tile compares, as its props name it.
#[cfg(feature = "viewer")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Comparison {
    pub root: String,
    pub base: String,
    pub git_ref: String,
    pub paths: Vec<String>,
    /// The commit to compare in place of the working tree.
    pub head: String,
    /// Files marked as viewed, each with what its diff was then.
    pub viewed: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct BoardObject {
    pub id: String,
    pub kind: Kind,
    pub frame: Frame,
    pub z: f64,
    pub rev: u64,
    pub parent: Option<String>,
    title: Option<String>,
    preview: Option<String>,
    archived: bool,
    ink: bool,
    #[cfg(feature = "viewer")]
    author_tile: Option<Box<str>>,
    #[cfg(feature = "viewer")]
    author_label: Option<Box<str>>,
    /// A question's asker, options and expiry: an open one's until `Scene` takes them for its ask.
    ask: Option<Waiting>,
    agent: Option<Box<TerminalAgent>>,
    /// Present even if malformed, so a hosted terminal never falls back to the board host.
    pub terminal_host: Option<String>,
    #[cfg(feature = "viewer")]
    pub drawing_machine: Option<String>,
    /// What a browser tile shows, and where.
    #[cfg(feature = "viewer")]
    pub page: Option<Box<WebPage>>,
    #[cfg(feature = "viewer")]
    pub key: Option<String>,
    #[cfg(feature = "viewer")]
    /// The file an image or a video shows, as its props have it.
    pub media_path: Option<String>,
    /// The one line under an image.
    #[cfg(feature = "viewer")]
    pub image_caption: Option<String>,
    /// What it lacks of what its kind shows, which its tile names in its place.
    #[cfg(feature = "viewer")]
    problem: Option<Problem>,
    /// What a code or changes tile shows the source or the diff of.
    #[cfg(feature = "viewer")]
    pub code_source: Option<u64>,
    #[cfg(feature = "viewer")]
    pub file_root: Option<String>,
    #[cfg(feature = "viewer")]
    pub review_base: Option<Box<str>>,
    #[cfg(feature = "viewer")]
    pub comparison: Option<Box<Comparison>>,
    #[cfg(feature = "viewer")]
    pub note_ref: Option<crate::CodeRef>,
    #[cfg(feature = "viewer")]
    pub live_code_source: bool,
    /// The commit or the ref that a code tile shows its file at, if not the working tree.
    #[cfg(feature = "viewer")]
    pub code_commit: Option<String>,
    /// The agent that reports in this terminal.
    #[cfg(feature = "viewer")]
    pub agent_report: Option<Box<AgentReport>>,
    #[cfg(feature = "viewer")]
    owner_viewer: bool,
    /// When a terminal or a question last changed: seconds since 1970.
    #[cfg(feature = "viewer")]
    pub updated: Option<i64>,
    #[cfg(feature = "viewer")]
    terminal_cwd: Option<String>,
    #[cfg(feature = "viewer")]
    pub terminal_follows: bool,
    #[cfg(feature = "viewer")]
    terminal_lifecycle: Option<String>,
    #[cfg(feature = "viewer")]
    terminal_lifecycle_message: Option<Box<str>>,
    #[cfg(feature = "viewer")]
    terminal_notice_name: Option<Box<str>>,
    terminal_needs_seen: bool,
    /// How large a tile draws its content under a title bar that keeps its size.
    #[cfg(feature = "viewer")]
    pub content_zoom: f64,
    /// Its level and frame on the board, while it shows another level than that.
    #[cfg(feature = "viewer")]
    board_level: Option<(f64, Frame)>,
    /// What a tile shows under its header, cut to `BODY_LINES` lines of `BODY_COLUMNS` characters.
    /// `full_text` has all of it.
    body: Option<Box<Body>>,
    /// For a kind other than a note or a question, whose `preview` keeps its text whole: a
    /// shape's text, an arrow's caption, a link's URL, or an image's caption as its props have
    /// it, else each line of its body whole, one a line.
    whole: Option<Box<str>>,
    arrow: Option<Box<Arrow>>,
    shape: Option<Box<Shape>>,
    /// Where a code tile shows its lines, for an arrow bound to one.
    rows: Option<Box<CodeRows>>,
    /// A group's members and flow, for the routes of `avoid` arrows.
    group: Option<Box<Group>>,
    knowledge: Option<Result<Arc<KnowledgeGraph>, String>>,
    calls: Option<Arc<CallTile>>,
}

/// A browser tile's page, as its props have it.
#[cfg(feature = "viewer")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebPage {
    pub url: String,
    pub user_created: bool,
    /// The cookies and sign-ins that it has. None: the default ones.
    pub profile: Option<String>,
    /// It is loaded again when the files behind it change.
    pub reloads: bool,
    pub intent: Option<PageIntent>,
    /// The name of the machine that draws it.
    pub drawer: Option<String>,
}

/// Where the board wants a page to go, apart from where the page says that it is.
#[cfg(feature = "viewer")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageIntent {
    pub url: String,
    pub rev: u64,
    /// The agent's terminal. None: the user.
    pub tile: Option<String>,
}

/// What a terminal's agent says of itself.
#[cfg(feature = "viewer")]
#[derive(Clone, Debug)]
pub struct AgentReport {
    pub kind: Box<str>,
    /// The name that other agents address it by.
    pub name: Option<Box<str>>,
    /// Why its last turn failed.
    pub error: Option<Box<str>>,
    /// Only its terminal's notifications tell what it does: nothing of easl runs in it.
    pub notifies: bool,
    pub terminal_input: bool,
}

#[derive(Clone, Debug)]
struct TerminalAgent {
    model: Option<String>,
    session_id: Option<String>,
    session_path: Option<String>,
}

/// A group's members and the way its diagram reads, as a heading: right, down, left, or up.
#[derive(Clone, Debug)]
struct Group {
    members: Box<[String]>,
    flow: Option<usize>,
}

/// Who asks a question, what it offers, and until when, as its props have them; for an open
/// question, what Needs you shows of it beyond its text.
#[derive(Clone, Debug)]
struct Waiting {
    /// Whether it still waits on the user.
    open: bool,
    tile: Option<String>,
    /// `name@host` or `name`.
    name: Option<String>,
    options: Vec<AskOption>,
    /// Only an open question's, which Needs you shows.
    context: Vec<AskContext>,
    ask_confidence: bool,
    expires_at: Option<String>,
    /// How it closed, unless it is open or archived.
    outcome: Option<Box<Outcome>>,
}

#[cfg(feature = "viewer")]
impl BoardObject {
    /// Whether nobody has sent the page of this tile elsewhere since `was`, or to another machine.
    pub fn same_page(&self, was: &Self) -> bool {
        let intent = |object: &Self| object.page.as_ref().and_then(|page| page.intent.clone());
        self.drawing_machine == was.drawing_machine && intent(self) == intent(was)
    }
}

impl BoardObject {
    #[cfg(feature = "viewer")]
    pub fn author_name<'a>(&self, scene: &'a Scene) -> Option<&'a str> {
        let terminal = scene.terminal(self.author_tile.as_deref()?)?;
        Some(terminal.author_label.as_deref().unwrap_or("Terminal"))
    }

    /// Gives an `avoid` arrow the line the host draws it in.
    pub(crate) fn set_route(&mut self, path: Box<[[f64; 2]]>) {
        if let Some(arrow) = &mut self.arrow
            && arrow.route == RouteStyle::Avoid
            && path.len() > 1
        {
            arrow.path = path;
        }
    }

    #[cfg(feature = "viewer")]
    pub fn terminal_cwd(&self) -> Option<&str> {
        self.terminal_cwd.as_deref()
    }

    #[cfg(feature = "viewer")]
    pub fn terminal_lifecycle(&self) -> Option<&str> {
        self.terminal_lifecycle.as_deref()
    }

    #[cfg(feature = "viewer")]
    pub fn terminal_lifecycle_message(&self) -> Option<&str> {
        self.terminal_lifecycle_message.as_deref()
    }

    /// An agent reports from this terminal, until it exits.
    #[cfg(feature = "viewer")]
    pub fn runs_agent(&self) -> bool {
        self.terminal_lifecycle.is_some() && self.agent_report.is_some()
    }

    /// The supervisor's viewer is still managed between owner launches.
    #[cfg(feature = "viewer")]
    pub fn managed_attach(&self) -> bool {
        self.owner_viewer || self.agent_report.as_ref().is_some_and(|report| report.kind.as_ref() == "omp-managed")
    }

    /// Its agent takes mentions beside a prompt, through what easl runs in it.
    #[cfg(feature = "viewer")]
    pub fn takes_mentions(&self) -> bool {
        self.runs_agent() && self.agent_report.as_ref().is_some_and(|report| !report.notifies && report.terminal_input)
    }

    /// The name of the folder that this terminal starts in.
    #[cfg(feature = "viewer")]
    pub fn terminal_folder(&self) -> Option<&str> {
        folder_name(self.terminal_cwd()?)
    }

    #[cfg(feature = "viewer")]
    pub fn terminal_notice_name(&self) -> &str {
        self.terminal_notice_name.as_deref().or(self.title.as_deref()).or_else(|| self.terminal_folder()).unwrap_or("Terminal")
    }

    #[cfg(feature = "viewer")]
    pub fn open_ask(&self) -> bool {
        self.ask.as_ref().is_some_and(|ask| ask.open)
    }

    /// Who asks this question, as a snapshot has it: a `Scene` keeps that in its ask.
    #[cfg(feature = "viewer")]
    pub fn asker(&self) -> Option<&str> {
        self.ask.as_ref()?.name.as_deref()
    }

    pub fn terminal_needs_seen(&self) -> bool {
        self.terminal_needs_seen
    }

    pub fn title(&self) -> &str {
        #[cfg(feature = "viewer")]
        if self.title.is_none() && let Some(folder) = self.terminal_folder() {
            return folder;
        }
        self.title.as_deref().unwrap_or_else(|| self.kind.name())
    }

    /// The title its props give it, or the first line of a note without one, but not the kind that
    /// `title` falls back to.
    pub fn own_title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Whether the host listed only the start of this note: it cuts a long note's Markdown to its
    /// first 400 characters, and adds an ellipsis.
    pub fn listed_start(&self) -> bool {
        self.kind == Kind::Note
            && self.preview().is_some_and(|markdown| {
                markdown.len() <= 401 * 4
                    && markdown.ends_with('…')
                    && markdown.chars().count() == 401
            })
    }

    pub fn preview(&self) -> Option<&str> {
        self.preview.as_deref()
    }

    /// A group with `text` as its title, a shape with it as its text, or an arrow with it as its
    /// caption, as it shows before the host has it.
    #[cfg(feature = "viewer")]
    pub fn showing(&self, text: &str) -> Self {
        let mut object = self.clone();
        if let Some(shape) = &mut object.shape {
            shape.text = text_lines(text, false, BODY_LINES, BODY_COLUMNS).into();
        } else if let Some(arrow) = &mut object.arrow {
            arrow.caption = text_lines(text, false, 1, BODY_COLUMNS).pop().filter(|line| !line.trim().is_empty());
        } else {
            object.title = Some(text.to_owned());
        }
        object
    }

    /// Whether the host hides it: an archived question, which is still on the board.
    pub fn archived(&self) -> bool {
        self.archived
    }

    pub fn is_ink(&self) -> bool {
        self.ink
    }

    pub fn drawable_frame(&self) -> Option<Frame> {
        if self.frame.w > 0.0 && self.frame.h > 0.0 {
            return Some(self.frame);
        }
        if self.kind != Kind::Arrow && !self.ink {
            return None;
        }
        // A line can have zero area on the wire. Give its outline room to paint.
        let mut frame = self.frame;
        if frame.w == 0.0 {
            frame.w = 1.0;
        }
        if frame.h == 0.0 {
            frame.h = 1.0;
        }
        Some(frame)
    }

    /// The lines a tile shows under its header, if its props give any.
    pub fn body(&self) -> Option<&Body> {
        self.body.as_deref()
    }

    /// All of the text that its tile, its shape, or its arrow cuts, as its props have it: a note's
    /// Markdown, a question's text, a shape's text, an arrow's caption, a link's URL, or an
    /// image's caption. Else, for a body made of several props, each line of it whole, one a line.
    pub fn full_text(&self) -> Option<&str> {
        match self.kind {
            Kind::Note | Kind::Question => self.preview.as_deref(),
            _ => self.whole.as_deref(),
        }
    }

    /// The lines of the start of `full_text` as far as `bytes` of it reach, as its tile shows them
    /// but uncut: a note's Markdown as plain text, and a question's text without its blank lines.
    /// The start ends on a whole line, or on the last character that fits if its first line is
    /// longer, and nothing past it is read. What the lines hold, a line feed between each two, is
    /// at most `bytes` too, though plain text can be longer than the Markdown it comes from, as
    /// when the spaces of a tab replace it: the line that would pass them ends on its last
    /// character that fits, and none after it shows. Also how many bytes of `full_text` the lines
    /// show, all of those read unless one ends early.
    pub fn full_body(&self, bytes: usize) -> Option<(Body, usize)> {
        let text = start(self.full_text()?, bytes);
        let (lines, shown) = match self.kind {
            Kind::Note => fitted(text, shown_lines(text, true), bytes),
            Kind::Question => fitted(text, shown_lines(text, false), bytes),
            _ => fitted(text, lines(text).map(|line| (0, line)), bytes),
        };
        let body = self.body.as_deref();
        let body = Body {
            font: body.map_or(BodyFont::Prose, |body| body.font),
            lines: lines.into(),
            hint: body.and_then(|body| body.hint.clone()),
        };
        Some((body, shown))
    }

    /// A terminal agent's model.
    pub fn model(&self) -> Option<&str> {
        self.agent.as_ref()?.model.as_deref()
    }

    pub(crate) fn matches_terminal_session(&self, session: &str) -> bool {
        self.agent.as_ref().is_some_and(|agent| {
            agent.session_id.as_deref() == Some(session) || agent.session_path.as_deref() == Some(session)
        })
    }

    /// Authored graphs keep their own input and can report invalid knowledge without losing the
    /// tile or falling back to the computed calls cache.
    pub fn knowledge(&self) -> Option<Result<&Arc<KnowledgeGraph>, &str>> {
        self.knowledge.as_ref().map(|graph| graph.as_ref().map_err(String::as_str))
    }

    /// The call graph of a diagram that has none of its author's.
    pub fn calls(&self) -> Option<&CallTile> {
        self.calls.as_deref()
    }

    /// The graph that a diagram draws.
    pub fn graph(&self) -> Option<&Arc<KnowledgeGraph>> {
        self.calls.as_ref().and_then(|calls| calls.graph.as_ref()).or_else(|| self.knowledge()?.ok())
    }

    /// The box of a diagram's node `id` on the board, with the tile at `frame`.
    fn node(&self, frame: Frame, id: &str) -> Option<Frame> {
        let graph = self.graph()?;
        let node = graph.nodes.iter().find(|node| *node.id == *id)?.frame;
        let body = Frame { x: frame.x + 1., y: frame.y + CodeRows::TITLE + 1., w: frame.w - 2., h: frame.h - CodeRows::TITLE - 2. };
        #[cfg(feature = "viewer")]
        let zoom = self.content_zoom;
        #[cfg(not(feature = "viewer"))]
        let zoom = 1.;
        let (scale, bounds) = graph.placed(body, zoom);
        (scale > 0.).then_some(Frame { x: bounds.x + node.x * scale, y: bounds.y + node.y * scale, w: node.w * scale, h: node.h * scale })
    }

    /// A group's members, by ID, as its props list them.
    pub fn members(&self) -> &[String] {
        self.group
            .as_deref()
            .map_or(&[], |group| &group.members[..])
    }

    /// An arrow's route, ends, and caption.
    pub fn arrow(&self) -> Option<&Arrow> {
        self.arrow.as_deref()
    }

    /// What it lacks of what its kind shows, as its props have it: its tile says so instead.
    #[cfg(feature = "viewer")]
    pub fn problem(&self) -> Option<Problem> {
        self.problem
    }

    #[cfg(feature = "viewer")]
    pub fn followed_terminal(&self) -> Option<&str> {
        self.rows.as_ref()?.follow_of.as_deref()
    }

    #[cfg(feature = "viewer")]
    pub fn follow_history_present(&self) -> bool {
        self.rows.as_ref().is_some_and(|rows| rows.history)
    }

    #[cfg(feature = "viewer")]
    pub fn follow_edits(&self) -> Option<&[[usize; 2]]> {
        self.rows.as_ref()?.edits.as_deref()
    }

    /// A shape's kind, fill, and text.
    pub fn shape(&self) -> Option<&Shape> {
        self.shape.as_deref()
    }

    /// How large it shows what it holds: a tile's content zoom, or the size of a text shape's text.
    /// None for an object that has only one size.
    #[cfg(feature = "viewer")]
    pub fn level(&self) -> Option<f64> {
        match self.kind {
            Kind::Terminal | Kind::Browser | Kind::Code | Kind::Changes | Kind::Note | Kind::Html
            | Kind::Question | Kind::Diagram => Some(self.content_zoom),
            Kind::Shape => self.shape().filter(|shape| shape.kind == ShapeKind::Text).map(|shape| shape.text_size),
            _ => None,
        }
    }

    /// Its level on the board, whatever [`Self::show_level`] has it show.
    #[cfg(feature = "viewer")]
    pub fn board_level(&self) -> Option<f64> {
        self.board_level.map(|(level, _)| level).or_else(|| self.level())
    }

    /// Its frame on the board, and the one that it has at `level`: a tile's stays, and a text
    /// shape's grows with its text from its left top.
    #[cfg(feature = "viewer")]
    pub fn frames_at(&self, level: f64) -> [Frame; 2] {
        let frame = self.board_level.map_or(self.frame, |(_, frame)| frame);
        let grown = if self.kind == Kind::Shape { self.board_level().map_or(1., |now| level / now) } else { 1. };
        [frame, Frame { w: frame.w * grown, h: frame.h * grown, ..frame }]
    }

    /// Shows it at `level`, ahead of the board. None shows it as the board has it.
    #[cfg(feature = "viewer")]
    pub fn show_level(&mut self, level: Option<f64>) {
        let Some(on_board) = self.board_level() else { return };
        let shown = level.unwrap_or(on_board);
        let [frame, grown] = self.frames_at(shown);
        self.board_level = level.map(|_| (on_board, frame));
        self.frame = grown;
        match &mut self.shape {
            Some(shape) => shape.text_size = shown,
            None => self.content_zoom = shown,
        }
    }

    /// Whether a scene draws this object: not hidden, with a frame to draw in, and, for an arrow,
    /// with a route.
    fn drawn(&self) -> bool {
        !self.archived
            && self.drawable_frame().is_some()
            && self
                .arrow
                .as_deref()
                .is_none_or(|arrow| !arrow.path.is_empty())
    }

    /// Whether a new tile keeps clear of it, as on the host: a tile, text, a filled shape, or a
    /// group's area, but not an arrow, ink, or an outline around other things.
    #[cfg(feature = "viewer")]
    pub fn takes_room(&self) -> bool {
        self.blocks_routes()
            || self.kind == Kind::Group && !self.archived && self.frame.w > 0. && self.frame.h > 0.
    }

    /// Whether `avoid` routes go around this object, as on the host: a tile, text, or a filled
    /// shape, unless it is hidden.
    fn blocks_routes(&self) -> bool {
        !self.archived
            && match self.kind {
                Kind::Arrow | Kind::Group => false,
                Kind::Shape => self.shape.as_deref().is_some_and(|shape| shape.blocks),
                _ => true,
            }
    }

    /// What an arrow end bound to this object attaches to: on a code tile, the row of the end's
    /// `line` if it names one; the box of a diagram's `node`; an ellipse's curve; else the frame.
    /// `None` for an archived question, which the host hides.
    fn target(&self, line: Option<f64>, node: Option<&str>) -> Option<Target> {
        self.target_in(self.frame, line, node)
    }

    /// `target`, with this object at `rect`.
    fn target_in(&self, rect: Frame, line: Option<f64>, node: Option<&str>) -> Option<Target> {
        if self.archived {
            return None;
        }
        if let Some(rect) = node.and_then(|node| self.node(rect, node)) {
            return Some(Target::Outline { rect, ellipse: false });
        }
        Some(match (line, self.rows.as_deref()) {
            (Some(line), Some(rows)) => Target::Row {
                rect,
                y: rows.line_y(line, rect),
            },
            _ => Target::Outline {
                rect,
                ellipse: self
                    .shape
                    .as_deref()
                    .is_some_and(|shape| shape.kind == ShapeKind::Ellipse),
            },
        })
    }
}

impl<'de> Deserialize<'de> for BoardObject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Object<'a> {
            id: String,
            #[serde(rename = "type")]
            kind: Kind,
            #[serde(deserialize_with = "deserialize_object")]
            frame: Frame,
            z: f64,
            rev: u64,
            parent: Option<String>,
            #[cfg(feature = "viewer")]
            #[serde(borrow, rename = "createdBy")]
            created_by: Option<&'a RawValue>,
            #[serde(borrow, rename = "updatedAt")]
            updated_at: Option<&'a RawValue>,
            #[serde(borrow)]
            props: &'a RawValue,
        }

        let object: Object<'_> = deserialize_object(deserializer)?;
        #[cfg(feature = "viewer")]
        let created_by = object.created_by;
        let Object {
            id,
            kind,
            frame,
            z,
            rev,
            parent,
            updated_at,
            props,
            ..
        } = object;
        if !frame.valid() {
            return Err(de::Error::custom(format_args!("invalid frame for {id:?}")));
        }
        if !z.is_finite() || rev == 0 {
            return Err(de::Error::custom(format_args!(
                "invalid z or rev for {id:?}"
            )));
        }
        let props: Props<'_> =
            parse_object(props.get().as_bytes()).map_err(<D::Error as de::Error>::custom)?;
        let (title, preview, archived, ink) = props.display(&kind);
        #[cfg(feature = "viewer")]
        let creator = parse::<Creator>(created_by);
        #[cfg(feature = "viewer")]
        let problem = props.problem(&kind, preview.as_deref(), || {
            matches!(creator, Some(Creator::Agent { .. }))
        });
        let (ask, agent) = props.needs_you(&kind, archived, updated_at);
        let knowledge = (kind == Kind::Diagram
            && parse::<String>(props.kind).as_deref() == Some("graph"))
            .then(|| KnowledgeGraph::decode(props.knowledge).map(Arc::new));
        let (calls, called) = (kind == Kind::Diagram && knowledge.is_none())
            .then(|| CallTile::new(props.calls(), props.graph)).unzip();
        let title = title.or_else(|| knowledge.is_some().then(|| "Graph".into())).or(called)
            .or_else(|| preview.as_deref().filter(|_| kind == Kind::Note).and_then(first_words));
        let terminal_host = if kind == Kind::Terminal {
            props.host.map(|raw| text(Some(raw)).unwrap_or_default())
        } else {
            None
        };
        #[cfg(feature = "viewer")]
        let user_created = matches!(creator, Some(Creator::User));
        #[cfg(feature = "viewer")]
        let author_tile = if kind != Kind::Terminal && props.follow_of.is_none() {
            match creator {
                Some(Creator::Agent { tile }) => Some(tile),
                _ => None,
            }
        } else {
            None
        };
        #[cfg(feature = "viewer")]
        let author_label = (kind == Kind::Terminal).then(|| props.terminal_author()).flatten();
        #[cfg(feature = "viewer")]
        let code_source = match kind {
            Kind::Code => props.code_source(),
            Kind::Changes => Some(props.changes_source()),
            _ => None,
        };
        #[cfg(feature = "viewer")]
        let file_root = matches!(kind, Kind::Code | Kind::Changes | Kind::Note)
            .then(|| text(props.root)).flatten();
        #[cfg(feature = "viewer")]
        let review_base = (kind == Kind::Changes).then(|| props.review_base()).flatten();
        #[cfg(feature = "viewer")]
        let comparison = (kind == Kind::Changes).then(|| Box::new(props.comparison()));
        #[cfg(feature = "viewer")]
        let note_ref = (kind == Kind::Note).then(|| {
            text(props.git_ref).filter(|name| !name.is_empty()).map(|name| crate::CodeRef {
                name,
                sha: text(props.ref_sha),
            })
        }).flatten();
        #[cfg(feature = "viewer")]
        let content_zoom = if matches!(kind, Kind::Image | Kind::Video) { 1. } else { props.content_zoom() };
        #[cfg(feature = "viewer")]
        let code_commit = (kind == Kind::Code).then(|| {
            let named = |value| text(value).filter(|value| !value.is_empty());
            named(props.pinned_commit).or_else(|| named(props.git_ref).map(|name| named(props.ref_sha).unwrap_or(name)))
        }).flatten();
        #[cfg(feature = "viewer")]
        let live_code_source = code_source.is_some() && kind == Kind::Code && code_commit.is_none();
        #[derive(Deserialize)]
        struct Lifecycle<'a> {
            #[serde(borrow)]
            state: std::borrow::Cow<'a, str>,
            #[serde(borrow)]
            seen: Option<&'a RawValue>,
            #[cfg(feature = "viewer")]
            #[serde(borrow)]
            message: Option<&'a RawValue>,
            #[cfg(feature = "viewer")]
            #[serde(borrow)]
            error: Option<&'a RawValue>,
            #[cfg(feature = "viewer")]
            #[serde(borrow)]
            via: Option<&'a RawValue>,
        }
        let lifecycle = props
            .lifecycle
            .filter(|_| kind == Kind::Terminal)
            .and_then(|raw| serde_json::from_str::<Lifecycle<'_>>(raw.get()).ok());
        let terminal_needs_seen = lifecycle.as_ref().is_some_and(|report| {
            report.state == "done" && parse::<bool>(report.seen) != Some(true)
        });
        #[cfg(feature = "viewer")]
        let terminal_notice_name = lifecycle.as_ref()
            .filter(|report| report.state == "blocked" || terminal_needs_seen)
            .and_then(|_| text(props.name).or_else(|| {
                if title.is_some() { return None }
                text(props.title).or_else(|| {
                    let agent: Map<String, Value> = parse(props.agent)?;
                    agent.get("kind")?.as_str().map(str::to_owned)
                })
            })).filter(|name| Some(name.as_str()) != title.as_deref()).map(String::into_boxed_str);
        #[cfg(feature = "viewer")]
        let agent_report = props.agent.filter(|_| kind == Kind::Terminal)
            .and_then(|raw| {
                let agent = parse::<Map<String, Value>>(Some(raw))?;
                let kind = agent.get("kind")?.as_str()?;
                let terminal_input = kind != "omp-managed" ||
                    agent.get("terminalInput").and_then(Value::as_bool) == Some(true);
                Some((Box::from(kind), terminal_input))
            })
            .map(|(kind, terminal_input)| Box::new(AgentReport {
                kind,
                terminal_input,
                name: text(props.name).filter(|name| !name.trim().is_empty()).map(String::into_boxed_str),
                error: lifecycle.as_ref().and_then(|report| parse::<Box<str>>(report.error)),
                notifies: lifecycle.as_ref()
                    .is_some_and(|report| parse::<Box<str>>(report.via).as_deref() == Some("notifications")),
            }));
        #[cfg(feature = "viewer")]
        let updated = updated_at
            .and_then(|raw| rfc3339(&parse::<String>(Some(raw))?));
        #[cfg(feature = "viewer")]
        let terminal_cwd = (kind == Kind::Terminal).then(|| text(props.cwd)).flatten();
        #[cfg(feature = "viewer")]
        let media_path = (matches!(kind, Kind::Image | Kind::Video) && problem.is_none())
            .then(|| text(props.path)).flatten();
        #[cfg(feature = "viewer")]
        let image_caption = media_path.as_ref().filter(|_| kind == Kind::Image).and_then(|_| text(props.caption))
            .filter(|caption| !caption.trim().is_empty());
        #[cfg(feature = "viewer")]
        let (drawing_machine, drawer) = (kind == Kind::Browser)
            .then(|| parse::<DrawingMachine>(props.drawing_machine))
            .flatten()
            .map_or((None, None), |machine| (Some(machine.id), machine.host));
        #[cfg(feature = "viewer")]
        let page = (kind == Kind::Browser).then(|| Box::new(WebPage {
            url: text(props.url).unwrap_or_default(),
            user_created,
            profile: text(props.profile).filter(|name| !name.trim().is_empty()),
            reloads: parse(props.reload_on_change).unwrap_or_default(),
            intent: parse::<Intent>(props.url_intent).map(|intent| PageIntent {
                url: intent.url,
                rev: intent.rev,
                tile: intent.actor.and_then(|actor| actor.tile),
            }),
            drawer,
        }));
        let (body, mut whole) = if knowledge.is_some() {
            (None, None)
        } else {
            props.body(&kind, preview.as_deref(), ask.as_ref())
        };
        let arrow = (kind == Kind::Arrow).then(|| {
            let (arrow, caption) = props.arrow();
            whole = caption;
            Box::new(arrow)
        });
        let shape = (kind == Kind::Shape).then(|| {
            let (shape, text) = props.shape();
            whole = text;
            Box::new(shape)
        });
        let rows = (kind == Kind::Code).then(|| Box::new(props.code_rows()));
        let group = (kind == Kind::Group)
            .then(|| props.group().map(Box::new))
            .flatten();
        #[cfg(feature = "viewer")]
        let owner_viewer = kind == Kind::Terminal && parse::<[String; 4]>(props.command)
            .is_some_and(|[program, owner, mode, _]| {
                program.rsplit(['/', '\\']).next() == Some("tstack-v2")
                    && owner == "owner" && matches!(mode.as_str(), "attach" | "terminal")
            });
        Ok(Self {
            id,
            kind,
            frame,
            z,
            rev,
            parent,
            title,
            preview,
            archived,
            ink,
            #[cfg(feature = "viewer")]
            author_tile,
            #[cfg(feature = "viewer")]
            author_label,
            ask,
            agent,
            terminal_host,
            #[cfg(feature = "viewer")]
            drawing_machine,
            #[cfg(feature = "viewer")]
            page,
            #[cfg(feature = "viewer")]
            key: text(props.key).filter(|key| !key.is_empty()),
            #[cfg(feature = "viewer")]
            media_path,
            #[cfg(feature = "viewer")]
            image_caption,
            #[cfg(feature = "viewer")]
            problem,
            body: body.map(Box::new),
            whole,
            #[cfg(feature = "viewer")]
            code_source,
            #[cfg(feature = "viewer")]
            file_root,
            #[cfg(feature = "viewer")]
            review_base,
            #[cfg(feature = "viewer")]
            comparison,
            #[cfg(feature = "viewer")]
            note_ref,
            #[cfg(feature = "viewer")]
            live_code_source,
            #[cfg(feature = "viewer")]
            code_commit,
            #[cfg(feature = "viewer")]
            agent_report,
            #[cfg(feature = "viewer")]
            owner_viewer,
            #[cfg(feature = "viewer")]
            updated,
            #[cfg(feature = "viewer")]
            terminal_cwd,
            #[cfg(feature = "viewer")]
            terminal_follows: parse::<bool>(props.follow) != Some(false),
            #[cfg(feature = "viewer")]
            terminal_lifecycle_message: lifecycle.as_ref().and_then(|lifecycle| parse(lifecycle.message)),
            #[cfg(feature = "viewer")]
            terminal_notice_name,
            #[cfg(feature = "viewer")]
            terminal_lifecycle: lifecycle.map(|lifecycle| lifecycle.state.into_owned()),
            terminal_needs_seen,
            #[cfg(feature = "viewer")]
            content_zoom,
            #[cfg(feature = "viewer")]
            board_level: None,
            arrow,
            shape,
            rows,
            group,
            knowledge,
            calls: calls.map(Arc::new),
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Creator {
    User,
    Agent { tile: Box<str> },
}

#[cfg(feature = "viewer")]
#[derive(Deserialize)]
struct DrawingMachine {
    id: String,
    #[serde(default)]
    host: Option<String>,
}

#[cfg(feature = "viewer")]
#[derive(Deserialize)]
struct Intent {
    url: String,
    rev: u64,
    #[serde(default)]
    actor: Option<IntentActor>,
}

#[cfg(feature = "viewer")]
#[derive(Deserialize)]
struct IntentActor {
    tile: Option<String>,
}

#[derive(Deserialize)]
struct Props<'a> {
    #[serde(borrow)]
    title: Option<&'a RawValue>,
    #[serde(borrow, rename = "pageTitle")]
    page_title: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow)]
    key: Option<&'a RawValue>,
    #[serde(borrow)]
    name: Option<&'a RawValue>,
    #[serde(borrow)]
    path: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow)]
    root: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow)]
    anchor: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow, rename = "pinnedCommit")]
    pinned_commit: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow, rename = "refSha")]
    ref_sha: Option<&'a RawValue>,
    #[serde(borrow)]
    markdown: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow)]
    html: Option<&'a RawValue>,
    #[serde(borrow)]
    question: Option<&'a RawValue>,
    #[serde(borrow)]
    command: Option<&'a RawValue>,
    #[serde(borrow)]
    archived: Option<&'a RawValue>,
    #[serde(borrow)]
    kind: Option<&'a RawValue>,
    #[serde(borrow)]
    knowledge: Option<&'a RawValue>,
    #[serde(borrow)]
    graph: Option<&'a RawValue>,
    #[serde(borrow)]
    line: Option<&'a RawValue>,
    #[serde(borrow)]
    direction: Option<&'a RawValue>,
    #[serde(borrow)]
    depth: Option<&'a RawValue>,
    #[serde(borrow)]
    expanded: Option<&'a RawValue>,
    #[serde(borrow)]
    status: Option<&'a RawValue>,
    #[serde(borrow)]
    asker: Option<&'a RawValue>,
    #[serde(borrow)]
    agent: Option<&'a RawValue>,
    #[serde(borrow)]
    options: Option<&'a RawValue>,
    #[serde(borrow)]
    recommended: Option<&'a RawValue>,
    #[serde(borrow)]
    context: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow, rename = "drawingMachine")]
    drawing_machine: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow)]
    profile: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow, rename = "reloadOnChange")]
    reload_on_change: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow, rename = "urlIntent")]
    url_intent: Option<&'a RawValue>,
    #[serde(borrow, rename = "expiresAt")]
    expires_at: Option<&'a RawValue>,
    #[serde(borrow, rename = "askConfidence")]
    ask_confidence: Option<&'a RawValue>,
    #[serde(borrow)]
    answer: Option<&'a RawValue>,
    #[serde(borrow)]
    correct: Option<&'a RawValue>,
    #[serde(borrow)]
    cwd: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow)]
    follow: Option<&'a RawValue>,
    #[serde(borrow)]
    lifecycle: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "terminal_host_present")]
    host: Option<&'a RawValue>,
    #[serde(borrow)]
    url: Option<&'a RawValue>,
    #[serde(borrow)]
    symbol: Option<&'a RawValue>,
    #[serde(borrow)]
    caption: Option<&'a RawValue>,
    #[serde(borrow)]
    range: Option<&'a RawValue>,
    #[serde(borrow)]
    base: Option<&'a RawValue>,
    #[serde(borrow)]
    head: Option<&'a RawValue>,
    #[serde(borrow, rename = "ref")]
    git_ref: Option<&'a RawValue>,
    #[serde(borrow)]
    paths: Option<&'a RawValue>,
    #[serde(borrow)]
    text: Option<&'a RawValue>,
    #[serde(borrow)]
    color: Option<&'a RawValue>,
    #[serde(borrow)]
    fill: Option<&'a RawValue>,
    #[serde(borrow)]
    points: Option<&'a RawValue>,
    #[serde(borrow, rename = "textSize")]
    text_size: Option<&'a RawValue>,
    #[serde(borrow)]
    from: Option<&'a RawValue>,
    #[serde(borrow)]
    to: Option<&'a RawValue>,
    #[serde(borrow)]
    route: Option<&'a RawValue>,
    #[serde(borrow)]
    label: Option<&'a RawValue>,
    #[serde(borrow)]
    relation: Option<&'a RawValue>,
    #[serde(borrow)]
    zoom: Option<&'a RawValue>,
    #[serde(borrow, rename = "followOf")]
    follow_of: Option<&'a RawValue>,
    #[serde(borrow)]
    history: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow, rename = "lastAction")]
    last_action: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow, rename = "lastChanges")]
    last_changes: Option<&'a RawValue>,
    #[cfg(feature = "viewer")]
    #[serde(borrow)]
    viewed: Option<&'a RawValue>,
    #[serde(borrow)]
    members: Option<&'a RawValue>,
    #[serde(borrow)]
    flow: Option<&'a RawValue>,
}


fn terminal_host_present<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<&'de RawValue>, D::Error> {
    <&RawValue>::deserialize(deserializer).map(Some)
}

impl Props<'_> {
    /// What a diagram's call graph is of.
    fn calls(&self) -> Spec {
        Spec::of(|name| {
            parse(match name {
                "path" => self.path,
                "symbol" => self.symbol,
                "line" => self.line,
                "direction" => self.direction,
                "depth" => self.depth,
                _ => self.expanded,
            })
        })
    }

    #[cfg(feature = "viewer")]
    fn terminal_author(&self) -> Option<Box<str>> {
        #[derive(Deserialize)]
        struct Agent {
            kind: String,
        }

        fn nonblank(value: String) -> Option<Box<str>> {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.into())
        }

        text(self.name).and_then(nonblank)
            .or_else(|| terminal_program(parse::<Vec<String>>(self.command)?))
            .or_else(|| text(self.title).and_then(nonblank))
            .or_else(|| nonblank(parse::<Agent>(self.agent)?.kind))
    }

    #[cfg(feature = "viewer")]
    fn comparison(&self) -> Comparison {
        use std::collections::BTreeMap;

        let git_ref = text(self.git_ref).unwrap_or_default();
        let head = text(self.head).unwrap_or_default();
        let paths = parse::<Vec<serde_json::Value>>(self.paths).unwrap_or_default();
        let viewed = parse::<BTreeMap<String, serde_json::Value>>(self.viewed).unwrap_or_default();
        Comparison {
            root: text(self.root).unwrap_or_default(),
            base: text(self.base).filter(|base| !base.is_empty())
                .unwrap_or_else(|| if git_ref.is_empty() && head.is_empty() { "HEAD" } else { "merge-base" }.into()),
            git_ref,
            head,
            paths: paths.iter().filter_map(|path| path.as_str()).map(str::to_owned).collect(),
            viewed: viewed.into_iter().filter_map(|(path, print)| Some((path, print.as_str()?.to_owned()))).collect(),
        }
    }

    #[cfg(feature = "viewer")]
    fn review_base(&self) -> Option<Box<str>> {
        let specified = |raw| text(raw).is_some_and(|value| !value.is_empty());
        if specified(self.head)
            || specified(self.git_ref)
            || parse::<Vec<serde_json::Value>>(self.paths)
                .is_some_and(|paths| paths.iter().any(|path| path.as_str().is_some_and(|path| !path.is_empty())))
        {
            return None;
        }
        let base = text(self.base);
        Some(match base.as_deref() {
            None | Some("" | "head") => "HEAD".into(),
            _ => base.unwrap().into_boxed_str(),
        })
    }

    #[cfg(feature = "viewer")]
    fn code_source(&self) -> Option<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};

        let path = self.path?.get();
        if !path.starts_with('"') || path.len() <= 2 {
            return None;
        }
        let mut key = DefaultHasher::new();
        [
            self.path, self.root, self.git_ref, self.ref_sha, self.pinned_commit,
            self.range, self.anchor, self.follow_of,
        ]
        .map(|value| value.map(RawValue::get))
        .hash(&mut key);
        Some(key.finish())
    }

    #[cfg(feature = "viewer")]
    fn changes_source(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};

        let mut key = DefaultHasher::new();
        [self.root, self.git_ref, self.base, self.head, self.paths]
            .map(|value| value.map(RawValue::get))
            .hash(&mut key);
        key.finish()
    }

    /// What the tile lacks of what its kind shows. `preview` is a note's Markdown as `display` read
    /// it, which leaves out an empty one as it does a missing one. Empty Markdown is a problem only
    /// in a note an agent made, as the viewer saves a note with just a title.
    #[cfg(feature = "viewer")]
    fn problem(&self, kind: &Kind, preview: Option<&str>, by_agent: impl FnOnce() -> bool) -> Option<Problem> {
        match kind {
            Kind::Note => match preview {
                Some(markdown) if !markdown.trim().is_empty() => None,
                None if parse::<String>(self.markdown).is_none() => Some(Problem::NoMarkdown),
                _ => by_agent().then_some(Problem::EmptyMarkdown),
            },
            Kind::Image => (!filled(self.path)).then_some(Problem::NoImagePath),
            Kind::Video => (!filled(self.path)).then_some(Problem::NoVideoPath),
            Kind::Html => (!filled(self.html)).then_some(Problem::NoHtml),
            Kind::Code => (!filled(self.path) && !filled(self.follow_of)).then_some(Problem::NoCodePath),
            _ => None,
        }
    }

    /// The title, the preview, whether it is archived, and whether it is ink. A malformed value is left out:
    /// one tile of an agent never keeps the board from opening.
    fn display(&self, kind: &Kind) -> (Option<String>, Option<String>, bool, bool) {
        let title = match kind {
            Kind::Terminal => text(self.title.or(self.name)),
            Kind::Image | Kind::Video => text(self.title.or(self.path)),
            Kind::Code => text(self.path),
            Kind::Browser => text(self.title).filter(|title| !title.is_empty()).or_else(|| text(self.page_title)),
            Kind::Note | Kind::Html | Kind::Changes | Kind::Diagram | Kind::Group => text(self.title),
            _ => None,
        };
        // A page from a file goes by the file until it names itself, which a PDF never does.
        #[cfg(feature = "viewer")]
        let title = title.or_else(|| {
            let url = text(self.url.filter(|_| *kind == Kind::Browser))?;
            let file = crate::transport::media_file(url.starts_with("file://").then(|| url.split(['?', '#']).next())??)?;
            Some(std::path::Path::new(&*file).file_name()?.to_str()?.into())
        });
        let preview = match kind {
            Kind::Note => text(self.markdown),
            Kind::Question => text(self.question),
            Kind::Terminal => parse::<Vec<String>>(self.command).map(|args| args.join(" ")).or_else(|| text(self.command)),
            _ => None,
        };
        let archived = *kind == Kind::Question && parse(self.archived).unwrap_or(false);
        let ink = *kind == Kind::Shape && text(self.kind).as_deref() == Some("ink");
        (title.filter(|s| !s.is_empty()), preview.filter(|s| !s.is_empty()), archived, ink)
    }

    /// A question's asker, options and expiry, open or not, or a terminal's agent identity.
    /// A malformed value is left out and never fails the snapshot.
    fn needs_you(
        &self, kind: &Kind, archived: bool, updated_at: Option<&RawValue>,
    ) -> (Option<Waiting>, Option<Box<TerminalAgent>>) {
        fn text(object: &Map<String, Value>, key: &str) -> Option<String> {
            object.get(key)?.as_str().map(str::to_owned)
        }

        match kind {
            Kind::Question => {
                let status: Option<String> = parse(self.status);
                // As in easld, a status it does not know leaves a question open.
                let open = !archived
                    && !matches!(
                        status.as_deref(),
                        Some("answered" | "cancelled" | "expired")
                    );
                let asker: Map<String, Value> = parse(self.asker).unwrap_or_default();
                let name = text(&asker, "name").map(|name| match text(&asker, "host") {
                    Some(host) => format!("{name}@{host}"),
                    None => name,
                });
                let recommended: Option<String> = parse(self.recommended);
                // As in easld, an option without a string id and label is skipped, not its siblings.
                let options = parse::<Vec<Value>>(self.options)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|option| {
                        let option = option.as_object()?;
                        let id = option.get("id")?.as_str()?;
                        Some(AskOption {
                            id: id.to_owned(),
                            label: text(option, "label")?,
                            why: text(option, "why"),
                            recommended: recommended.as_deref() == Some(id),
                        })
                    })
                    .collect();
                let waiting = Waiting {
                    open,
                    tile: text(&asker, "tile"),
                    name,
                    options,
                    context: if open {
                        parse::<Vec<Value>>(self.context)
                            .unwrap_or_default()
                            .into_iter()
                            .filter_map(AskContext::from_value)
                            .collect()
                    } else {
                        Vec::new()
                    },
                    ask_confidence: parse(self.ask_confidence).unwrap_or(false),
                    expires_at: parse::<String>(self.expires_at)
                        .filter(|text| rfc3339(text).is_some()),
                    outcome: (!open && !archived)
                        .then(|| Box::new(self.outcome(status.as_deref(), updated_at))),
                };
                (Some(waiting), None)
            }
            Kind::Terminal => {
                let agent: Map<String, Value> = parse(self.agent).unwrap_or_default();
                let model = text(&agent, "model");
                let session_id = text(&agent, "sessionId");
                let session_path = text(&agent, "sessionPath");
                let agent = (model.is_some() || session_id.is_some() || session_path.is_some())
                    .then(|| Box::new(TerminalAgent { model, session_id, session_path }));
                (None, agent)
            }
            _ => (None, None),
        }
    }

    /// How a question that `status` closed did. What is malformed is left out.
    fn outcome(&self, status: Option<&str>, updated_at: Option<&RawValue>) -> Outcome {
        #[derive(Default, Deserialize)]
        struct Answer<'a> {
            #[serde(borrow)]
            option: Option<&'a RawValue>,
            #[serde(borrow)]
            note: Option<&'a RawValue>,
            #[serde(borrow)]
            confidence: Option<&'a RawValue>,
            #[serde(borrow)]
            correct: Option<&'a RawValue>,
            #[serde(borrow)]
            at: Option<&'a RawValue>,
            #[serde(borrow)]
            by: Option<&'a RawValue>,
        }

        let ending = match status {
            Some("answered") => Ending::Answered,
            Some("cancelled") => Ending::Cancelled,
            _ => Ending::Expired,
        };
        let answer: Answer<'_> = self.answer.filter(|_| ending == Ending::Answered)
            .and_then(|raw| serde_json::from_str(raw.get()).ok())
            .unwrap_or_default();
        let time = |raw| parse::<String>(raw).as_deref().and_then(rfc3339);
        let at = match ending {
            Ending::Answered => time(answer.at),
            Ending::Expired => time(self.expires_at),
            Ending::Cancelled => None,
        };
        Outcome {
            ending,
            option: text(answer.option),
            note: text(answer.note).filter(|note| !note.trim().is_empty()),
            confidence: parse::<f64>(answer.confidence)
                .filter(|sure| (0. ..=1.).contains(sure))
                .map(|sure| (sure * 100.).round() as u8),
            correct: parse(answer.correct),
            right: text(self.correct),
            by: match parse(answer.by) {
                Some(Creator::Agent { tile }) => Some(tile.into()),
                _ => None,
            },
            // A Mac's or easld's own timestamps count seconds from 2001.
            at: at.or_else(|| time(updated_at))
                .or_else(|| parse::<f64>(updated_at).map(|at| at as i64 + 978_307_200)),
        }
    }
}

#[cfg(feature = "viewer")]
fn terminal_program(argv: Vec<String>) -> Option<Box<str>> {
    fn basename(word: &str) -> &str {
        word.rsplit('/').find(|part| !part.is_empty()).unwrap_or(word)
    }

    let mut words = argv.iter().map(String::as_str).peekable();
    let mut name = basename(words.next()?.trim());
    if name.is_empty() { return None; }
    if matches!(
        name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.').to_ascii_lowercase().as_str(),
        "node" | "bun" | "deno" | "python" | "ruby" | "perl" | "php" | "sh" | "bash" | "zsh" | "dash" | "fish"
    ) {
        while words.next_if(|word| word.starts_with('-')).is_some() {}
        if let Some(script) = words.next_if(|word| word.contains(['/', '.'])) {
            name = basename(script);
        }
    }
    let mut label = name.to_owned();
    for word in words.take_while(|word| !word.starts_with('-') && !word.is_empty()).take(2) {
        label.push(' ');
        label.push_str(basename(word));
    }
    Some(label.into_boxed_str())
}

/// The most lines of a tile's body that a snapshot keeps, and the most characters of each, so
/// that no tile grows the time to paint it. A note's or a question's body is cut from its text,
/// which the tile's `preview` keeps whole: the host sends a live note's Markdown cut to 400
/// characters, and a reply is at most 32 MiB. Other kinds keep their lines whole in `whole`.
pub const BODY_LINES: usize = 24;
pub const BODY_COLUMNS: usize = 160;
/// The most points of an ink stroke that a snapshot keeps.
pub const INK_POINTS: usize = 512;
/// How many times a stroke is drawn with fewer points as the zoom halves: see `Stroke::drawn`.
const STROKE_ZOOMS: usize = 8;
/// The most lines of its text that a question keeps.
const QUESTION_LINES: usize = 6;

/// A prop's value if it decodes as `T`. A malformed one is left out and never fails the snapshot.
fn parse<T: DeserializeOwned>(value: Option<&RawValue>) -> Option<T> {
    serde_json::from_str(value?.get()).ok()
}

fn text(value: Option<&RawValue>) -> Option<String> {
    parse(value)
}

/// Whether a prop is a string of more than white space, read where it lies, as a page can be long.
#[cfg(feature = "viewer")]
fn filled(value: Option<&RawValue>) -> bool {
    struct Filled;

    impl Visitor<'_> for Filled {
        type Value = bool;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a string")
        }

        fn visit_str<E: de::Error>(self, text: &str) -> Result<bool, E> {
            Ok(!text.trim().is_empty())
        }
    }

    value.is_some_and(|raw| {
        serde_json::Deserializer::from_str(raw.get())
            .deserialize_str(Filled)
            .unwrap_or(false)
    })
}

fn clip(line: &str) -> Box<str> {
    line.chars().take(BODY_COLUMNS).collect::<String>().into()
}

/// The first `BODY_LINES` of `lines`, each cut to `BODY_COLUMNS` characters, as a tile shows them.
fn cut(lines: &[Box<str>]) -> Vec<Box<str>> {
    lines
        .iter()
        .take(BODY_LINES)
        .map(|line| clip(line))
        .collect()
}

/// `lines` one after another, a line each, if there are any.
fn joined(lines: &[Box<str>]) -> Option<Box<str>> {
    (!lines.is_empty()).then(|| lines.join("\n").into())
}

/// `text` on its whole lines as far as `bytes` of it reach, or as far as the last character that
/// fits if its first line is longer.
fn start(text: &str, bytes: usize) -> &str {
    if text.len() <= bytes {
        return text;
    }
    let text = &text[..text.floor_char_boundary(bytes)];
    text.rfind(['\n', '\r']).map_or(text, |end| &text[..end])
}

/// Up to `keep` lines of `text` that show something, each clipped to `columns` characters. With
/// `markdown`, a line is read as plain text, and a blank line inside fenced code is kept as written:
/// see `plain`.
fn text_lines(text: &str, markdown: bool, keep: usize, columns: usize) -> Vec<Box<str>> {
    shown_lines(text, markdown)
        .take(keep)
        .map(|(indent, line)| {
            std::iter::repeat_n(' ', indent)
                .chain(line.chars())
                .take(columns)
                .collect::<String>()
                .into()
        })
        .collect()
}

/// The lines of `text` that show something, each as how many columns of spaces it starts with and
/// the rest of it, a slice of `text`: as `text_lines` reads them, but uncut.
fn shown_lines(text: &str, markdown: bool) -> impl Iterator<Item = (usize, &str)> {
    let mut blocks = Blocks::default();
    lines(text).filter_map(move |line| {
        if markdown {
            let line = plain(line, &mut blocks)?;
            let text = line.legacy?;
            (line.kind == NoteKind::Code || !text.is_empty()).then_some((line.spaces, text))
        } else {
            let line = line.trim();
            (!line.is_empty()).then_some((0, line))
        }
    })
}

/// The words of the first line of `markdown` that has some, as they show there. Where code is from is no title.
fn first_words(markdown: &str) -> Option<String> {
    note_lines(markdown).filter(|line| !matches!(line.fence, Some(FenceLine::Open(_)))).filter_map(|line| line.legacy)
        .map(words).find(|words| !words.is_empty())
}

/// As much of a line of Markdown as a title shows, without the marks of its list, its styles and its links.
fn words(line: &str) -> String {
    let line = line.trim_start_matches(['-', '*', '+', '>', '#', ' ']);
    let mut rest = ["[ ] ", "[x] ", "[X] "].iter().find_map(|task| line.strip_prefix(task)).unwrap_or(line);
    let mut words = String::new();
    let mut before = ' ';
    while let Some(c) = rest.chars().next().filter(|_| words.len() < 160) {
        let after = &rest[c.len_utf8()..];
        let next = after.chars().next().unwrap_or(' ');
        // An image shows its label too.
        if c == '!' && next == '[' {
            rest = after;
            continue;
        }
        if c == '[' && let Some((label, target)) = after.split_once("](") && !label.contains(']')
            && let Some((_, after)) = target.split_once(')')
        {
            words.push_str(&label.replace(['*', '`'], ""));
            (rest, before) = (after, ' ');
            continue;
        }
        let mark = match c {
            '`' => true,
            '~' => before == '~' || next == '~',
            '*' => before != ' ' || next != ' ',
            // Not within a name.
            '_' => (before == ' ') != (next == ' ') || !before.is_alphanumeric() && !next.is_alphanumeric() && before != next,
            _ => false,
        };
        if !mark {
            words.push(c);
        }
        (rest, before) = (after, c);
    }
    words.trim().to_owned()
}

/// The block role of a line of Markdown, before wrapping it for a note tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteKind {
    Prose,
    Heading(u8),
    Underline(u8),
    Rule,
    Code,
    Blank,
}

/// A line of a fence that shows something else than its text: a Mermaid diagram, or code of a file.
#[derive(Clone, Copy)]
pub enum FenceLine<'a> {
    /// Its info string.
    Open(&'a str),
    Source,
    Close,
}

pub const MERMAID: &str = "mermaid";

/// What the info string of a fence names whose code it shows, with `file=`, `path=` or `symbol=`, each of which
/// can be in quotes.
pub fn quoted_file(info: &str) -> Option<&str> {
    let (mut quote, mut escaped) = (None, false);
    info.split(|c: char| {
        match quote {
            _ if escaped => escaped = false,
            Some(_) if c == '\\' => escaped = true,
            Some(open) if c == open => quote = None,
            None if matches!(c, '"' | '\'') => quote = Some(c),
            None => return c.is_whitespace(),
            Some(_) => {}
        }
        false
    }).find_map(|token| {
        let value = ["file=", "path=", "symbol="].iter().find_map(|key| token.strip_prefix(key))?;
        Some(value.trim_matches(['"', '\''])).filter(|value| !value.is_empty())
    })
}

#[cfg_attr(not(feature = "viewer"), allow(dead_code))]
pub struct NoteLine<'a> {
    pub kind: NoteKind,
    pub text: &'a str,
    pub spaces: usize,
    pub quotes: usize,
    pub list_columns: usize,
    pub marker: Option<&'a str>,
    pub fence: Option<FenceLine<'a>>,
    legacy: Option<&'a str>,
}

pub fn note_lines(text: &str) -> impl Iterator<Item = NoteLine<'_>> {
    let mut blocks = Blocks::default();
    lines(text).filter_map(move |line| plain(line, &mut blocks))
}

/// `parts` of `text`, each a line of as many spaces as it says and then its slice of `text`, as far
/// as `bytes` of them reach with a line feed between each two: the line that would pass them ends
/// on its last character that fits, and none after it shows. Also how many bytes of `text` the
/// lines show: up to where the slice of that line ends early, or all of them.
fn fitted<'a>(
    text: &'a str,
    parts: impl Iterator<Item = (usize, &'a str)>,
    bytes: usize,
) -> (Vec<Box<str>>, usize) {
    let (mut lines, mut room) = (Vec::new(), bytes);
    for (indent, part) in parts {
        // Every part is a slice of `text`: where it starts there.
        let at = part.as_ptr() as usize - text.as_ptr() as usize;
        let gap = usize::from(!lines.is_empty());
        if gap + indent + part.len() <= room {
            room -= gap + indent + part.len();
            lines.push(format!("{:indent$}{part}", "").into());
            continue;
        }
        let Some(room) = room.checked_sub(gap).filter(|&room| room > 0) else {
            return (lines, at);
        };
        let spaces = indent.min(room);
        let end = part.floor_char_boundary(room - spaces);
        lines.push(format!("{:spaces$}{}", "", &part[..end]).into());
        return (lines, at + end);
    }
    (lines, text.len())
}

/// The lines of `text`, each ended by a line feed, a carriage return, or both, as CommonMark ends
/// them.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(text).filter(|text| !text.is_empty());
    std::iter::from_fn(move || {
        let text = rest?;
        let Some(end) = text.find(['\n', '\r']) else {
            rest = None;
            return Some(text);
        };
        let next = end
            + if text[end..].starts_with("\r\n") {
                2
            } else {
                1
            };
        rest = Some(&text[next..]).filter(|rest| !rest.is_empty());
        Some(&text[..end])
    })
}

/// How many of `mark` `text` starts with.
fn run(text: &str, mark: u8) -> usize {
    text.bytes().take_while(|&byte| byte == mark).count()
}

/// The only whitespace CommonMark reads around a line's marks: a no-break space is text.
const BLANK: [char; 2] = [' ', '\t'];

/// A place in a line of Markdown: its byte, and its column, as far as a tab reaches the next
/// multiple of four. Where a container's mark or indentation takes the first columns of a tab,
/// the place stays on the tab, at the column the rest of it starts at.
#[derive(Clone, Copy)]
struct Place {
    at: usize,
    column: usize,
}

/// The column a tab, or what is left of one, at `column` reaches.
fn tab_stop(column: usize) -> usize {
    column + 4 - column % 4
}

#[cfg(test)]
thread_local! {
    /// How many spaces and tabs `blank` and `indented` have stepped over, and how many containers
    /// `plain` has checked a line against, on this thread: a count of the work of reading Markdown
    /// that a test can check, where how long it takes depends on the machine.
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `place` past the spaces and tabs at it.
fn blank(bytes: &[u8], mut place: Place) -> Place {
    while let Some(&byte @ (b' ' | b'\t')) = bytes.get(place.at) {
        #[cfg(test)]
        STEPS.set(STEPS.get() + 1);
        place.column = if byte == b'\t' {
            tab_stop(place.column)
        } else {
            place.column + 1
        };
        place.at += 1;
    }
    place
}

/// `place` `columns` on into the spaces and tabs at it, which reach at least that far: inside a
/// tab where they end part of the way through one.
fn indented(bytes: &[u8], mut place: Place, columns: usize) -> Place {
    let column = place.column + columns;
    while place.column < column {
        #[cfg(test)]
        STEPS.set(STEPS.get() + 1);
        let next = if bytes[place.at] == b'\t' {
            tab_stop(place.column)
        } else {
            place.column + 1
        };
        if next > column {
            place.column = column;
            break;
        }
        place = Place {
            at: place.at + 1,
            column: next,
        };
    }
    place
}

/// Past the quote mark at `place`, and the column after it, a space or the first column of a tab.
fn quote_mark(bytes: &[u8], place: Place) -> Place {
    let after = Place {
        at: place.at + 1,
        column: place.column + 1,
    };
    match bytes.get(after.at) {
        Some(b' ' | b'\t') => indented(bytes, after, 1),
        _ => after,
    }
}

/// A container a line of Markdown can be in: a quote, or a list item whose text starts this many
/// columns past where the containers round it leave its first line.
#[derive(Clone, Copy)]
enum Container {
    Quote,
    Item(usize),
}

/// A code fence that is open: its mark, its length, and how many columns past its containers it
/// is indented.
#[derive(Clone, Copy)]
struct Fence<'a> {
    mark: u8,
    length: usize,
    indent: usize,
    marker: Option<&'a str>,
    /// It shows something else than its text.
    drawn: bool,
}

/// What the lines of Markdown before a line leave open.
#[derive(Default)]
struct Blocks<'a> {
    /// The containers, outermost first.
    containers: Vec<Container>,
    /// The line that each began on, if `number` says which one is read.
    starts: Vec<usize>,
    number: usize,
    /// Where among them each quote is, outermost first.
    quotes: Vec<usize>,
    list_columns: usize,
    /// Whether the innermost of them is a list item that holds nothing yet, which a blank line
    /// ends.
    empty: bool,
    /// The fence open in the innermost of them.
    fence: Option<Fence<'a>>,
    /// Whether a paragraph is open in the innermost of them, which a line can go on, or
    /// underline into a heading.
    paragraph: bool,
}

impl Blocks<'_> {
    fn open(&mut self, container: Container) {
        match container {
            Container::Quote => self.quotes.push(self.containers.len()),
            Container::Item(width) => self.list_columns += width,
        }
        self.containers.push(container);
        self.starts.push(self.number);
    }

    /// Ends all but the first `keep` containers.
    fn close(&mut self, keep: usize) {
        self.starts.truncate(keep);
        for container in self.containers.drain(keep..) {
            if let Container::Item(width) = container {
                self.list_columns -= width;
            }
        }
        while self.quotes.last().is_some_and(|&quote| quote >= keep) {
            self.quotes.pop();
        }
    }

    /// How many containers a line reaches that is blank past the first `reached` of them: as in
    /// CommonMark, it goes on in each list item up to the next quote, but one that holds
    /// nothing yet.
    fn blank_reach(&self, reached: usize) -> usize {
        let quotes = &self.quotes[self.quotes.partition_point(|&quote| quote < reached)..];
        match quotes.first() {
            Some(&quote) => quote,
            None => self.containers.len() - usize::from(self.empty),
        }
    }

    fn line<'a>(
        &self,
        kind: NoteKind,
        text: &'a str,
        spaces: usize,
        marker: Option<&'a str>,
        legacy: Option<&'a str>,
    ) -> NoteLine<'a> {
        NoteLine {
            kind,
            text,
            spaces,
            quotes: self.quotes.len(),
            list_columns: self.list_columns,
            marker,
            legacy,
            fence: None,
        }
    }
}

/// Where in a line of Markdown the rest of it is a thematic break: three or more of one of `-`,
/// `_` and `*`, with spaces and tabs between them. One scan from the line's end finds them all,
/// so that a line that opens many containers is not read again for each.
fn rules(bytes: &[u8]) -> std::ops::Range<usize> {
    let mut marks = bytes
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, byte)| !matches!(byte, b' ' | b'\t'));
    let Some((last, &mark @ (b'-' | b'_' | b'*'))) = marks.next() else {
        return 0..0;
    };
    // The first of the run of marks it ends, and the third from its end.
    let (mut first, mut third, mut count) = (last, last, 1);
    for (at, &byte) in marks {
        if byte != mark {
            break;
        }
        (first, count) = (at, count + 1);
        if count == 3 {
            third = at;
        }
    }
    if count < 3 { 0..0 } else { first..third + 1 }
}

/// `line` from `place`, as written but for what is left of a tab whose first columns a
/// container's mark or indentation takes: that many columns of spaces.
fn written(line: &str, place: Place) -> (usize, &str) {
    let bytes = line.as_bytes();
    if bytes.get(place.at) == Some(&b'\t') {
        // Marks and indentation are ASCII: a column a byte, but for a tab.
        let tab = bytes[..place.at].iter().fold(0, |column, &byte| {
            if byte == b'\t' {
                tab_stop(column)
            } else {
                column + 1
            }
        });
        if tab < place.column {
            return (tab_stop(tab) - place.column, &line[place.at + 1..]);
        }
    }
    (0, &line[place.at..])
}

/// Whether `text` could underline a paragraph's line into a heading: all `=` or all `-`.
fn underline(text: &str) -> bool {
    !text.is_empty()
        && (text.bytes().all(|byte| byte == b'=') || text.bytes().all(|byte| byte == b'-'))
}

/// If the text at `place`, in a line its containers leave at column `from`, starts a list item:
/// where the item's text starts, how many columns past `from` that is, whether it has any text,
/// and whether it could start under a paragraph's line, as a bullet or `1.` can, rather than go on
/// the paragraph.
fn list_item(bytes: &[u8], place: Place, from: usize) -> Option<(Place, usize, usize, bool, bool)> {
    let text = &bytes[place.at..];
    let (marker, first) = match text.first()? {
        b'-' | b'+' | b'*' => (1, true),
        _ => {
            let digits = text.iter().take_while(|byte| byte.is_ascii_digit()).count();
            if !(1..=9).contains(&digits) || !matches!(text.get(digits), Some(b'.' | b')')) {
                return None;
            }
            let number = text[..digits].iter().skip_while(|&&digit| digit == b'0');
            (digits + 1, number.eq(b"1"))
        }
    };
    let after = Place {
        at: place.at + marker,
        column: place.column + marker,
    };
    let words = blank(bytes, after);
    if words.at == after.at && words.at < bytes.len() {
        return None;
    }
    let text = words.at < bytes.len();
    // One to four columns of spaces after the marker are its own; more leave it one, and so does
    // an item without text.
    let (start, column) = if !text {
        (words, after.column + 1)
    } else if words.column - after.column > 4 {
        (indented(bytes, after, 1), after.column + 1)
    } else {
        (words, words.column)
    };
    Some((start, column - from, marker, text, first))
}

/// Reads a Markdown line by continuing its containers, outermost first, before opening new
/// containers and classifying the remaining text. Legacy previews keep list marks, omit rules,
/// and keep fenced lines verbatim apart from the container and fence indentation.
fn plain<'a>(line: &'a str, blocks: &mut Blocks<'a>) -> Option<NoteLine<'a>> {
    let bytes = line.as_bytes();
    let mut place = Place { at: 0, column: 0 };
    // Where the spaces and tabs at `place` end, which the containers' checks share.
    let mut gap = blank(bytes, place);
    let mut reached = 0;
    while let Some(&container) = blocks.containers.get(reached) {
        #[cfg(test)]
        STEPS.set(STEPS.get() + 1);
        if place.at > gap.at {
            gap = blank(bytes, place);
        }
        let room = gap.column - place.column;
        match container {
            Container::Quote if room < 4 && bytes.get(gap.at) == Some(&b'>') => {
                place = quote_mark(bytes, gap);
            }
            Container::Item(_) if gap.at == bytes.len() => {
                (place, reached) = (gap, blocks.blank_reach(reached));
                break;
            }
            Container::Item(width) if room >= width => place = indented(bytes, place, width),
            _ => break,
        }
        reached += 1;
    }
    let all = reached == blocks.containers.len();
    if let Some(open) = &mut blocks.fence {
        if all {
            let start = blank(bytes, place);
            let indent = start.column - place.column;
            let text = &line[start.at..];
            // Only a run of the opening mark, as long or longer and followed by nothing but
            // spaces and tabs, closes it.
            let closing = run(text, open.mark);
            if indent < 4
                && closing >= open.length
                && text[closing..].trim_start_matches(BLANK).is_empty()
            {
                let drawn = open.drawn;
                blocks.fence = None;
                return drawn.then(|| {
                    let mut line = blocks.line(NoteKind::Code, "", 0, None, None);
                    line.fence = Some(FenceLine::Close);
                    line
                });
            }
            let (marker, drawn) = (open.marker.take(), open.drawn);
            let (spaces, text) = written(line, indented(bytes, place, indent.min(open.indent)));
            let mut line = blocks.line(NoteKind::Code, text, spaces, marker, Some(text));
            line.fence = drawn.then_some(FenceLine::Source);
            return Some(line);
        }
        blocks.fence = None;
    }
    blocks.empty = false;
    // The containers the line opens, and where the list items it opens last start. A line that
    // could go on a paragraph that the containers it reaches hold does not underline it with a
    // list item, nor start one that a paragraph's line cannot.
    let (mut opened, mut items, mut marker) = (false, None, None);
    let (end, rule) = (line.trim_end_matches(BLANK).len(), rules(bytes));
    loop {
        let start = blank(bytes, place);
        if start.column - place.column >= 4 {
            break;
        }
        let text = &line[start.at..end.max(start.at)];
        let goes_on = blocks.paragraph && all && !opened;
        let (container, empty) = if bytes.get(start.at) == Some(&b'>') {
            items = None;
            place = quote_mark(bytes, start);
            (Container::Quote, false)
        } else {
            if goes_on && underline(text) || rule.contains(&start.at) {
                break;
            }
            let Some((inner, width, length, words, first)) = list_item(bytes, start, place.column)
            else {
                break;
            };
            if goes_on && !(words && first) {
                break;
            }
            items = items.or(Some(start.at));
            marker = Some(&line[start.at..start.at + length]);
            place = inner;
            (Container::Item(width), !words)
        };
        if !opened {
            blocks.close(reached);
            blocks.paragraph = false;
            opened = true;
        }
        blocks.open(container);
        blocks.empty = empty;
    }
    let start = blank(bytes, place);
    let indent = start.column - place.column;
    let text = &line[start.at..end.max(start.at)];
    let rule = rule.contains(&start.at);
    // A line can underline the paragraph, or go on it, which keeps the containers it does not
    // reach.
    if blocks.paragraph && !text.is_empty() {
        if indent < 4 && all && underline(text) {
            blocks.paragraph = false;
            let level = if text.starts_with('=') { 1 } else { 2 };
            return Some(blocks.line(NoteKind::Underline(level), "", 0, None, None));
        }
        if indent >= 4 || !(rule || fence(text).is_some() || heading(text).is_some()) {
            return Some(blocks.line(NoteKind::Prose, text, 0, None, Some(text)));
        }
    }
    if !opened {
        blocks.close(reached);
    }
    blocks.paragraph = false;
    // An item without text shows its marker.
    let items = items.map_or(text, |at| &line[at..end.max(at)]);
    if text.is_empty() {
        let kind = if marker.is_some() { NoteKind::Prose } else { NoteKind::Blank };
        return Some(blocks.line(kind, text, 0, marker, Some(items)));
    }
    if indent >= 4 {
        return Some(blocks.line(NoteKind::Code, text, 0, marker, Some(text)));
    }
    if rule {
        return Some(blocks.line(NoteKind::Rule, "", 0, marker, None));
    }
    if let Some((mark, length)) = fence(text) {
        let info = text[length..].trim_matches(BLANK);
        let drawn = info == MERMAID || quoted_file(info).is_some();
        blocks.fence = Some(Fence {
            mark,
            length,
            indent,
            marker: if drawn { None } else { marker },
            drawn,
        });
        return drawn.then(|| {
            // As plain text, code of a file starts with where it is from.
            let mut line = blocks.line(NoteKind::Code, "", 0, marker, (info != MERMAID).then_some(info));
            line.fence = Some(FenceLine::Open(info));
            line
        });
    }
    if let Some((level, heading)) = heading(text) {
        return Some(blocks.line(NoteKind::Heading(level), heading, 0, marker, Some(heading)));
    }
    blocks.paragraph = true;
    Some(blocks.line(NoteKind::Prose, text, 0, marker, Some(items)))
}

/// The mark and length of the fence that `text` opens, if it opens one: a run of three or more
/// backticks or tildes, and for backticks, an info string without one.
fn fence(text: &str) -> Option<(u8, usize)> {
    b"`~".iter().copied().find_map(|mark| {
        let length = run(text, mark);
        (length >= 3 && (mark == b'~' || !text[length..].contains('`'))).then_some((mark, length))
    })
}

/// The text of the heading that `text` is, if it is one, without its marks: `#` to `######`
/// before a space, a tab, or the end of the line, and a closing run of `#` after a space or a tab.
fn heading(text: &str) -> Option<(u8, &str)> {
    let level = run(text, b'#');
    if !(1..=6).contains(&level) || !(text.len() == level || text[level..].starts_with(BLANK)) {
        return None;
    }
    let text = text[level..].trim_matches(BLANK);
    let open = text.trim_end_matches('#');
    let content = if open.is_empty() || open.ends_with(BLANK) {
        open.trim_end_matches(BLANK)
    } else {
        text
    };
    Some((level as u8, content))
}

/// The parts that say something, each trimmed, a line each.
fn lines_of<S: AsRef<str>>(parts: impl IntoIterator<Item = Option<S>>) -> Vec<Box<str>> {
    parts
        .into_iter()
        .flatten()
        .filter_map(|part| {
            let line = part.as_ref().trim();
            (!line.is_empty()).then(|| line.into())
        })
        .collect()
}

/// A body of `lines`, unless none of them shows anything: a note's fenced code keeps its blank
/// lines, but a body of blank lines shows nothing.
fn shows(font: BodyFont, lines: Vec<Box<str>>, hint: Option<Box<str>>) -> Option<Body> {
    lines.iter().any(|line| !line.is_empty()).then(|| Body {
        font,
        lines: lines.into(),
        hint,
    })
}

/// How a tile's body lines are set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyFont {
    /// Text that wraps, as a note's or a question's.
    Prose,
    /// Names and code, one line each: a path, a symbol, a command.
    Mono,
}

/// What a tile shows under its header: lines from its props and, for a question, a hint after them.
#[derive(Clone, Debug, PartialEq)]
pub struct Body {
    pub font: BodyFont,
    pub lines: Box<[Box<str>]>,
    /// A question's state: how many options it offers, or how it closed.
    pub hint: Option<Box<str>>,
}

/// What a tile lacks of what its kind shows, as its props have it, so that it would show nothing:
/// its body names what is missing instead.
#[cfg(feature = "viewer")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// A note without `markdown`, as a legacy note that kept its text in another prop is.
    NoMarkdown,
    /// A note an agent made whose `markdown` is empty or only white space.
    EmptyMarkdown,
    /// An image without a `path` that names its file.
    NoImagePath,
    /// A video without a `path` that names its file.
    NoVideoPath,
    /// A code tile that follows nobody, without a `path` that names its file.
    NoCodePath,
    /// An HTML tile without the `html` of its page.
    NoHtml,
}

#[cfg(feature = "viewer")]
impl Problem {
    pub fn label(self) -> &'static str {
        match self {
            Self::NoMarkdown => "Missing markdown",
            Self::EmptyMarkdown => "Empty markdown",
            Self::NoImagePath => "Missing image path",
            Self::NoVideoPath => "Missing video path",
            Self::NoCodePath => "Missing code path",
            Self::NoHtml => "Missing html",
        }
    }
}

/// The first and last line of a code tile's range, as the wire has them.
#[derive(Deserialize)]
struct LineSpan {
    start: u64,
    end: u64,
}

impl LineSpan {
    fn label(self) -> Option<String> {
        match (self.start, self.end) {
            (0, _) => None,
            (start, end) if end == start => Some(format!("line {start}")),
            (start, end) if end > start => Some(format!("lines {start}-{end}")),
            _ => None,
        }
    }
}

impl Waiting {
    fn hint(&self) -> Box<str> {
        let mut hint = match self.options.len() {
            0 => "Open · answer with a note".to_owned(),
            1 => "Open · 1 option".to_owned(),
            count => format!("Open · {count} options"),
        };
        if let Some(option) = self.options.iter().find(|option| option.recommended) {
            hint.push_str(" · recommends ");
            hint.push_str(&option.label);
        }
        clip(&hint)
    }
}

impl Props<'_> {
    /// The lines a tile shows under its header, from what its props give, and for a kind other
    /// than a note or a question, its full text: the one prop's as written if one prop gives the
    /// lines, else each of those lines whole, one a line.
    fn body(
        &self,
        kind: &Kind,
        preview: Option<&str>,
        ask: Option<&Waiting>,
    ) -> (Option<Body>, Option<Box<str>>) {
        // The prop that gives all of the lines, as written, if one does.
        let mut written = None;
        let (font, lines) = match kind {
            Kind::Note => {
                let lines = preview.map_or_else(Vec::new, |text| {
                    text_lines(text, true, BODY_LINES, BODY_COLUMNS)
                });
                return (shows(BodyFont::Prose, lines, None), None);
            }
            Kind::Question => {
                let hint = match ask {
                    Some(waiting) if waiting.open => Some(waiting.hint()),
                    _ => text(self.status)
                        .and_then(|status| match status.as_str() {
                            "answered" => Some("Answered"),
                            "cancelled" => Some("Cancelled"),
                            "expired" => Some("Expired"),
                            _ => None,
                        })
                        .map(Box::from),
                };
                let lines = preview.map_or_else(Vec::new, |text| {
                    text_lines(text, false, QUESTION_LINES, BODY_COLUMNS)
                });
                return (shows(BodyFont::Prose, lines, hint), None);
            }
            Kind::Terminal => (
                BodyFont::Mono,
                lines_of([
                    preview.map(|command| format!("$ {command}")),
                    text(self.cwd),
                ]),
            ),
            Kind::Code => {
                let range = parse::<LineSpan>(self.range).and_then(LineSpan::label);
                let git_ref = text(self.git_ref).map(|name| format!("@ {name}"));
                (
                    BodyFont::Mono,
                    lines_of([text(self.symbol), range, text(self.caption), git_ref]),
                )
            }
            Kind::Changes => {
                // `head` compares two commits, `git diff base...head`. `ref` reviews the worktree
                // that has the branch checked out, uncommitted work and all, if one does, so it is
                // only named against its base. With either, the base defaults to the merge-base.
                let base = text(self.base);
                let against = match (text(self.head), text(self.git_ref)) {
                    (Some(head), _) => {
                        format!("{}...{head}", base.as_deref().unwrap_or("merge-base"))
                    }
                    (None, Some(name)) => {
                        format!("{name} vs {}", base.as_deref().unwrap_or("merge-base"))
                    }
                    (None, None) => format!("vs {}", base.as_deref().unwrap_or("HEAD")),
                };
                let paths = parse::<Vec<String>>(self.paths).unwrap_or_default();
                (
                    BodyFont::Mono,
                    lines_of(std::iter::once(Some(against)).chain(paths.into_iter().map(Some))),
                )
            }
            Kind::Browser => {
                written = text(self.url);
                (BodyFont::Mono, lines_of([written.as_deref()]))
            }
            Kind::Image => {
                written = text(self.caption);
                let path = self.title.and(self.path).and_then(|raw| text(Some(raw)));
                (BodyFont::Prose, lines_of([written.as_deref(), path.as_deref()]))
            }
            Kind::Diagram => (
                BodyFont::Mono,
                lines_of([text(self.symbol), text(self.path)]),
            ),
            _ => return (None, None),
        };
        let whole = match written {
            Some(written) if !written.is_empty() => Some(written.into()),
            _ if *kind == Kind::Image => None,
            _ => joined(&lines),
        };
        (shows(font, cut(&lines), None), whole)
    }

    /// The arrow, and its caption as written, unless it is empty: one of nothing but spaces and
    /// line ends shows none, but Copy takes it.
    fn arrow(&self) -> (Arrow, Option<Box<str>>) {
        let end = |value| parse::<EndWire>(value).and_then(EndWire::end);
        let style = match text(self.route).as_deref() {
            Some("orthogonal") => RouteStyle::Orthogonal,
            Some("avoid") => RouteStyle::Avoid,
            _ => RouteStyle::Straight,
        };
        // As on the host, the label is the caption, and an empty one shows none. Without a label,
        // the relation is. The arrow shows the caption's first line that says something.
        let relation = self.relation.and_then(|raw| {
            serde_json::from_str::<&str>(raw.get())
                .map(std::borrow::Cow::Borrowed)
                .ok()
                .or_else(|| text(self.relation).map(std::borrow::Cow::Owned))
        });
        let next_step = relation.as_deref() == Some("next_step");
        let caption = text(self.label).or_else(|| relation.map(std::borrow::Cow::into_owned));
        let shown = caption.as_deref().and_then(|caption| {
            text_lines(caption, false, 1, BODY_COLUMNS)
                .into_iter()
                .next()
        });
        let caption = caption.filter(|caption| !caption.is_empty()).map(Box::from);
        let arrow = Arrow {
            from: end(self.from),
            to: end(self.to),
            route: style,
            color: DrawingColor::from_prop(self.color),
            next_step,
            caption: shown,
            path: Box::default(),
            offset: 0.,
        };
        (arrow, caption)
    }

    /// The shape, and its text as written, unless it is empty: text of nothing but spaces and line
    /// ends shows none, but Copy takes it.
    fn shape(&self) -> (Shape, Option<Box<str>>) {
        let named = text(self.kind);
        let kind = match named.as_deref() {
            Some("rect") => ShapeKind::Rect,
            Some("ellipse") => ShapeKind::Ellipse,
            Some("text") => ShapeKind::Text,
            Some("ink") => ShapeKind::Ink,
            _ => ShapeKind::Unknown,
        };
        let fill = parse(self.fill).unwrap_or_default();
        // As on the host, text and a filled rectangle or ellipse are in an `avoid` route's way,
        // and a shape of a kind the host does not know is not.
        let blocks = match named.as_deref() {
            Some("text") => true,
            Some("rect" | "ellipse") => fill != Fill::None,
            _ => false,
        };
        let words = text(self.text);
        let lines = words.as_deref().map_or_else(Vec::new, |words| {
            text_lines(words, false, BODY_LINES, BODY_COLUMNS)
        });
        let ink = match kind {
            ShapeKind::Ink => parse::<Ink>(self.points).map_or_else(Vec::new, |ink| ink.0),
            _ => Vec::new(),
        };
        let text_size = parse::<f64>(self.text_size)
            .filter(|size| size.is_finite())
            .map_or(1., |size| size.clamp(0.25, 8.));
        let shape = Shape {
            kind,
            color: DrawingColor::from_prop(self.color),
            fill,
            text: lines.into(),
            ink: Stroke::new(ink),
            text_size,
            blocks,
        };
        let words = words.filter(|words| !words.is_empty()).map(Box::from);
        (shape, words)
    }

    /// A group's members and flow, if it has a list of members, as the host requires of a group.
    fn group(&self) -> Option<Group> {
        let members = parse::<Vec<Value>>(self.members)?
            .into_iter()
            .filter_map(|member| match member {
                Value::String(id) => Some(id),
                _ => None,
            })
            .collect();
        let flow = match text(self.flow).as_deref() {
            Some("right") => Some(0),
            Some("down") => Some(1),
            Some("left") => Some(2),
            Some("up") => Some(3),
            _ => None,
        };
        Some(Group { members, flow })
    }

    fn content_zoom(&self) -> f64 {
        parse::<f64>(self.zoom)
            .filter(|zoom| zoom.is_finite() && *zoom > 0.)
            .map_or(1., |zoom| zoom.clamp(0.25, 8.))
    }

    fn code_rows(&self) -> CodeRows {
        let zoom = self.content_zoom();
        let caption = text(self.caption).is_some_and(|caption| !caption.is_empty());
        // A tile that follows another shows its history in a bar when it has any. `board.get` has
        // the host's count of it, such as `(3 locations, use object.get)`, in place of the list.
        let follow_of = text(self.follow_of);
        let history = follow_of.is_some()
            && (parse::<Vec<IgnoredAny>>(self.history).is_some_and(|items| !items.is_empty())
                || text(self.history).is_some_and(|count| !count.starts_with("(0 ")));
        let range = parse::<Span>(self.range).and_then(|span| {
            let start = integer(span.start.as_ref())?;
            let end = integer(span.end.as_ref()).unwrap_or(start).max(start);
            let first = (start - 1.).max(0.);
            Some([first, end - first])
        });
        CodeRows {
            zoom,
            top: CodeRows::TITLE
                + CodeRows::HEADER
                + if caption { CodeRows::CAPTION } else { 0. }
                + if history { CodeRows::HISTORY } else { 0. },
            range,
            #[cfg(feature = "viewer")]
            follow_of,
            #[cfg(feature = "viewer")]
            history,
            #[cfg(feature = "viewer")]
            edits: if history && matches!(text(self.last_action).as_deref(), Some("edit" | "write")) {
                let spans = self.last_changes.and_then(|raw| serde_json::from_str::<Vec<&RawValue>>(raw.get()).ok());
                let mut spans: Vec<_> = spans.unwrap_or_default().into_iter().filter_map(|span| follow_span(Some(span))).collect();
                spans.sort_unstable();
                spans.dedup_by(|next, before| {
                    let joins = next[0] <= before[1] + 1;
                    if joins { before[1] = before[1].max(next[1]); }
                    joins
                });
                Some(spans.into_boxed_slice())
            } else {
                None
            },
        }
    }
}

/// A line range as the wire may have it: its `start` and `end`, which the host reads only when
/// each is an integer.
#[derive(Deserialize)]
struct Span {
    start: Option<Value>,
    end: Option<Value>,
}

#[cfg(feature = "viewer")]
pub(crate) fn follow_span(raw: Option<&RawValue>) -> Option<[usize; 2]> {
    let span: Span = parse(raw)?;
    let line = |value: Option<&Value>| integer(value)
        .filter(|&line| line >= 1. && line <= (4 * 1024 * 1024) as f64)
        .map(|line| line as usize);
    let start = line(span.start.as_ref())?;
    let end = line(span.end.as_ref()).unwrap_or(start).max(start);
    Some([start, end])
}

/// A JSON number with no fraction, as the host reads an integer.
fn integer(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|value| value.fract() == 0.)
}

/// Where a code tile shows each line, for an arrow end bound to it: as the host places a line's
/// row when it has not read the file, one row per line (`CodeLineY` in `easld/internal/route`).
#[derive(Clone, Debug, PartialEq)]
struct CodeRows {
    /// The tile's content zoom, under its title bar's own size.
    zoom: f64,
    /// The height of the tile's chrome above its rows, before its zoom.
    top: f64,
    /// The row the tile's range starts at, and how many rows the range takes.
    range: Option<[f64; 2]>,
    #[cfg(feature = "viewer")]
    follow_of: Option<String>,
    #[cfg(feature = "viewer")]
    history: bool,
    #[cfg(feature = "viewer")]
    edits: Option<Box<[[usize; 2]]>>,
}

impl CodeRows {
    const TITLE: f64 = 26.;
    const HEADER: f64 = 26.;
    const CAPTION: f64 = 20.;
    const HISTORY: f64 = 22.;
    const ROW: f64 = 16.;
    const PADDING: f64 = 4.;
    /// The rows shown above a range, where they fit.
    const CONTEXT: f64 = 3.;

    /// The board `y` of the middle of `line`'s row on a tile whose frame is `frame`, scrolled to
    /// show its range near its top, and kept inside the rows that the tile shows.
    fn line_y(&self, line: f64, frame: Frame) -> f64 {
        let height = Self::TITLE + (frame.h - Self::TITLE).max(0.) / self.zoom;
        let shown = (height - self.top).max(0.);
        let scroll = self.range.map_or(0., |[row, count]| {
            let visible = ((shown - Self::PADDING) / Self::ROW).floor();
            let context = Self::CONTEXT.min(visible - count).max(0.);
            (row - context).max(0.) * Self::ROW
        });
        let y =
            self.top + Self::PADDING + (line - 1.).max(0.) * Self::ROW - scroll + Self::ROW / 2.;
        let y = y.max(self.top).min(self.top.max(height));
        frame.y + Self::TITLE + self.zoom * (y - Self::TITLE)
    }
}

/// How the host routes an arrow between its ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteStyle {
    /// One segment.
    Straight,
    /// Horizontal and vertical segments with one jog.
    Orthogonal,
    /// Orthogonal segments around whatever is in the way. The wire carries the route's bounds, not
    /// its points, so the viewer searches the route around the tiles in its way as the host does,
    /// for the arrow alone: see `avoid`.
    Avoid,
}

/// One end of an arrow, as `ArrowProps` binds it.
#[derive(Clone, Debug, PartialEq)]
enum End {
    Point([f64; 2]),
    /// An object, and on a code tile, the line whose row the end attaches to, or on a diagram its node.
    Object {
        id: String,
        line: Option<f64>,
        node: Option<String>,
    },
}

#[derive(Deserialize)]
struct EndWire {
    object: Option<String>,
    point: Option<[f64; 2]>,
    lines: Option<Value>,
    node: Option<Value>,
}

impl EndWire {
    fn end(self) -> Option<End> {
        match self {
            Self {
                object: Some(id),
                lines,
                node,
                ..
            } if !id.is_empty() => {
                // As on the host, a range without an integer start and end binds the whole tile.
                let line = lines
                    .and_then(|lines| serde_json::from_value::<Span>(lines).ok())
                    .and_then(|span| {
                        integer(span.end.as_ref())?;
                        integer(span.start.as_ref())
                    });
                Some(End::Object { id, line, node: node.and_then(|node| Some(node.as_str()?.to_owned())) })
            }
            Self {
                point: Some(point), ..
            } if point.iter().all(|value| (*value as f32).is_finite()) => Some(End::Point(point)),
            _ => None,
        }
    }
}

/// An arrow's route and caption. The wire gives an arrow its ends, its route style, and the bounds
/// of the route the host drew, and from a host that lists them the points of an `avoid` arrow's.
/// The viewer routes the rest between their ends, as `route` and `avoid` do, once the scene has the
/// objects an arrow binds.
#[derive(Clone, Debug, PartialEq)]
pub struct Arrow {
    from: Option<End>,
    to: Option<End>,
    route: RouteStyle,
    pub color: DrawingColor,
    caption: Option<Box<str>>,
    next_step: bool,
    path: Box<[[f64; 2]]>,
    /// How far to the left of its way it draws beside others between the same two objects.
    offset: f64,
}

/// Where an object shows that a gesture moves, before the host has it there.
#[cfg(feature = "viewer")]
#[derive(Clone, Copy)]
pub struct Shown<'a> {
    pub object: &'a BoardObject,
    pub frame: Frame,
}

/// An arrow whose objects a gesture moves: its ends where they are now.
#[cfg(feature = "viewer")]
pub struct Reroute<'a> {
    pub object: &'a BoardObject,
    arrow: &'a Arrow,
    ends: [Target; 2],
}

/// The most `avoid` arrows that are searched a way around the tiles for in each frame of a gesture,
/// and the most tiles they go around: more go straight to the other side of a jog until they land.
#[cfg(feature = "viewer")]
const LIVE_AVOIDS: usize = 4;
#[cfg(feature = "viewer")]
const LIVE_OBSTACLES: usize = 48;
/// How far past an arrow's ends its live route looks for tiles in its way.
#[cfg(feature = "viewer")]
const LIVE_REACH: f64 = 300.;

/// The routes of `arrows` around those of `tiles` that are near them. As the host's, but without
/// what it knows of the rest of the board: they are drawn until it says where the arrows go.
#[cfg(feature = "viewer")]
pub fn reroute<'a>(arrows: &[Reroute<'_>], tiles: impl Iterator<Item = Shown<'a>>) -> Vec<Box<[[f64; 2]]>> {
    let avoids: Vec<_> = arrows.iter().filter(|live| live.arrow.route == RouteStyle::Avoid).collect();
    let mut found = Vec::new();
    if !avoids.is_empty() && avoids.len() <= LIVE_AVOIDS {
        let near: Vec<Frame> = avoids.iter().map(|live| {
            let [a, b] = live.ends.map(Target::reach);
            let (x, y) = (a.x.min(b.x) - LIVE_REACH, a.y.min(b.y) - LIVE_REACH);
            Frame { x, y, w: (a.x + a.w).max(b.x + b.w) + LIVE_REACH - x, h: (a.y + a.h).max(b.y + b.h) + LIVE_REACH - y }
        }).collect();
        let obstacles: Vec<_> = tiles
            .filter(|tile| tile.object.blocks_routes() && near.iter().any(|near| near.intersects(tile.frame)))
            .map(|tile| avoid::Obstacle { id: &tile.object.id, rect: tile.frame })
            .take(LIVE_OBSTACLES + 1).collect();
        if obstacles.len() <= LIVE_OBSTACLES {
            let searched: Vec<_> = avoids.iter().map(|live| avoid::Avoid {
                id: &live.object.id,
                ends: live.ends,
                objects: live.arrow.bound(),
                frame: live.object.frame,
                live: true,
            }).collect();
            let links: Vec<_> = searched.iter().map(|live| avoid::Link { objects: live.objects, aims: live.ends.map(Target::aim) }).collect();
            found = avoid::routes(&avoid::Found::default(), &searched, &links, &obstacles, Vec::new);
        }
    }
    let mut found = found.into_iter();
    arrows.iter().map(|live| {
        let [from, to] = live.ends;
        if live.arrow.route != RouteStyle::Avoid {
            let (course, [start, end]) = course(live.arrow.route, from, to, live.arrow.offset);
            return course.between(start, end).into();
        }
        found.next().flatten().unwrap_or_else(|| {
            let (course, [start, end]) = course(RouteStyle::Orthogonal, from, to, 0.);
            course.between(start, end).into()
        })
    }).collect()
}

impl Arrow {
    /// The objects that its ends are bound to.
    fn bound(&self) -> [Option<&str>; 2] {
        ends(self).map(|end| match end? {
            End::Object { id, .. } => Some(id.as_str()),
            End::Point(_) => None,
        })
    }

    /// Whether its `end`, 0 the tail and 1 the head, is bound to the object `id`.
    #[cfg(feature = "viewer")]
    pub fn binds(&self, end: usize, id: &str) -> bool {
        self.bound()[end] == Some(id)
    }

    /// Whether an end is bound to an object that `moves`.
    #[cfg(feature = "viewer")]
    pub fn follows(&self, moves: impl Fn(&str) -> bool) -> bool {
        self.bound().into_iter().flatten().any(moves)
    }

}

/// The last part of the path of a folder.
#[cfg(feature = "viewer")]
pub fn folder_name(path: &str) -> Option<&str> {
    path.trim_end_matches('/').rsplit('/').next().filter(|name| !name.is_empty())
}

#[cfg(feature = "viewer")]
impl BoardObject {
    /// This arrow with its `end`, 0 the tail and 1 the head, on `to`, an object or a point of the board.
    pub fn aimed<'a>(
        &'a self, end: usize, to: Result<&BoardObject, [f64; 2]>, find: impl Fn(&str) -> Option<&'a BoardObject>,
    ) -> Option<Reroute<'a>> {
        let arrow = self.arrow()?;
        let stays = match ends(arrow)[1 - end]? {
            End::Object { id, line, node } => find(id)?.target(*line, node.as_deref())?,
            End::Point(_) => Target::Point(if end == 0 { *arrow.path.last()? } else { *arrow.path.first()? }),
        };
        let aimed = match to {
            Ok(object) => object.target(None, None)?,
            Err(point) => Target::Point(point),
        };
        Some(Reroute { object: self, arrow, ends: if end == 0 { [aimed, stays] } else { [stays, aimed] } })
    }

    /// This arrow with its ends on the objects where they are `shown`, and its free ends moved by
    /// `carried`. `row_y` tells where a code tile shows a line. `Err` has the path of one that moves whole.
    pub fn shown_between<'a>(
        &'a self, carried: [f64; 2], shown: impl Fn(&str) -> Option<Shown<'a>>,
        mut row_y: impl FnMut(Shown<'a>, f64) -> Option<f64>,
    ) -> Option<Result<Reroute<'a>, Box<[[f64; 2]]>>> {
        let moved = |shown: Shown| [shown.frame.x - shown.object.frame.x, shown.frame.y - shown.object.frame.y];
        let arrow = self.arrow()?;
        let placed = [arrow.from.as_ref()?, arrow.to.as_ref()?].map(|end| match end {
            End::Point(_) => Some((carried, None)),
            End::Object { id, .. } => shown(id).map(|shown| (moved(shown), Some(shown))),
        });
        let [(a, from), (b, to)] = [placed[0]?, placed[1]?];
        let resized = [from, to].into_iter().flatten().any(|shown| [shown.frame.w, shown.frame.h] != [shown.object.frame.w, shown.object.frame.h]);
        if !resized && (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6 {
            return Some(Err(arrow.path.iter().map(|[x, y]| [x + a[0], y + a[1]]).collect()));
        }
        let mut target = |end: &End, by: [f64; 2], shown: Option<Shown<'a>>, at: Option<&[f64; 2]>| match (end, shown) {
            (End::Object { line, node, .. }, Some(shown)) => {
                let target = shown.object.target_in(shown.frame, *line, node.as_deref())?;
                Some(match (target, line) {
                    (Target::Row { rect, y }, Some(line)) => Target::Row { rect, y: row_y(shown, *line).unwrap_or(y) },
                    (target, _) => target,
                })
            }
            _ => at.map(|[x, y]| Target::Point([x + by[0], y + by[1]])),
        };
        let start = target(arrow.from.as_ref()?, a, from, arrow.path.first())?;
        let end = target(arrow.to.as_ref()?, b, to, arrow.path.last())?;
        Some(Ok(Reroute { object: self, arrow, ends: [start, end] }))
    }
}

impl Arrow {
    /// The two objects that it joins.
    #[cfg(feature = "viewer")]
    pub fn ends(&self) -> Option<(&str, &str)> {
        match (&self.from, &self.to) {
            (Some(End::Object { id: from, .. }), Some(End::Object { id: to, .. })) => Some((from, to)),
            _ => None,
        }
    }

    #[cfg(feature = "viewer")]
    pub fn step_ends(&self) -> Option<(&str, &str)> {
        self.ends().filter(|(from, to)| self.next_step && from != to)
    }

    /// A straight draft's endpoints, with the same outline attachment as a new host arrow.
    pub fn draft_path(points: [[f64; 2]; 2], objects: [Option<&BoardObject>; 2]) -> [[f64; 2]; 2] {
        let [from, to] = std::array::from_fn(|i| {
            objects[i]
                .and_then(|object| object.target(None, None))
                .unwrap_or(Target::Point(points[i]))
        });
        [
            attach(from, to.aim(), [0., 0.]),
            attach(to, from.aim(), [0., 0.]),
        ]
    }

    pub fn route(&self) -> RouteStyle {
        self.route
    }

    /// The label, else the relation: one line, as the host draws on the arrow's chip.
    pub fn caption(&self) -> Option<&str> {
        self.caption.as_deref()
    }

    /// The route in board coordinates, from its tail to its head: two points or more inside the
    /// arrow's frame, and four at most unless it is `Avoid`. Empty until the arrow is in a `Scene`,
    /// which keeps no arrow without a route.
    pub fn path(&self) -> &[[f64; 2]] {
        &self.path
    }

    /// Keep the routed detour, but move the horizontal approach to a live code row with it.
    #[cfg(feature = "viewer")]
    pub fn with_code_anchors(&self, mut row_y: impl FnMut(&str, f64) -> Option<f64>) -> Option<Vec<[f64; 2]>> {
        let last = self.path.len().checked_sub(1)?;
        let [start, end] = [self.from.as_ref(), self.to.as_ref()].map(|end| match end? {
            End::Object { id, line: Some(line), .. } => row_y(id, *line),
            _ => None,
        });
        if start.is_none() && end.is_none() {
            return None;
        }
        let mut path = self.path.to_vec();
        if last == 1 && self.route != RouteStyle::Straight && path[0][1] == path[1][1] {
            let [[x0, y0], [x1, y1]] = [path[0], path[1]];
            let (y0, y1) = (start.unwrap_or(y0), end.unwrap_or(y1));
            if y0 != y1 {
                let x = (x0 + x1) * 0.5;
                return Some(vec![[x0, y0], [x, y0], [x, y1], [x1, y1]]);
            }
        }
        for (end, adjacent, y) in [(0, 1, start), (last, last.saturating_sub(1), end)] {
            let Some(y) = y else { continue };
            if last >= 2 && self.path[adjacent][1] == self.path[end][1] {
                path[adjacent][1] = y;
            }
            path[end][1] = y;
        }
        Some(path)
    }

    /// Whether both its ends are points, so that a move carries it whole, as the host translates
    /// it. An end bound to an object follows that object instead.
    pub fn free(&self) -> bool {
        matches!(
            (&self.from, &self.to),
            (Some(End::Point(_)), Some(End::Point(_)))
        )
    }
}

/// The space between a bound arrow end and the outline it attaches to, as on the host.
const ARROW_GAP: f64 = 6.;
/// How far apart the host draws arrows between the same two objects, and spreads `avoid` arrows
/// that end on the same side.
const PARALLEL_SPACING: f64 = 20.;

/// What one end of an arrow attaches to, once the scene has the object it binds.
#[derive(Clone, Copy, Debug)]
enum Target {
    /// A free point.
    Point([f64; 2]),
    /// An object's frame, or the ellipse inscribed in it.
    Outline { rect: Frame, ellipse: bool },
    /// The row at `y` on a code tile: the end is on the tile's left or right edge.
    Row { rect: Frame, y: f64 },
}

impl Target {
    /// What the other end aims at: the outline's bounds, the row, or the point.
    fn aim(self) -> Frame {
        match self {
            Self::Point([x, y]) => Frame { x, y, w: 0., h: 0. },
            Self::Outline { rect, .. } => rect,
            Self::Row { rect, y } => Frame { h: 0., y, ..rect },
        }
    }

    /// The bound object's frame, or the point.
    fn reach(self) -> Frame {
        match self {
            Self::Outline { rect, .. } | Self::Row { rect, .. } => rect,
            Self::Point(_) => self.aim(),
        }
    }
}

/// `value` within `low` and `high`, or halfway between them if they cross.
fn clamp(value: f64, low: f64, high: f64) -> f64 {
    if low <= high {
        value.max(low).min(high)
    } else {
        (low + high) / 2.
    }
}

/// The middle of the overlap of `[a0, a1]` and `[b0, b1]`, if they overlap.
fn overlap_middle(a0: f64, a1: f64, b0: f64, b1: f64) -> Option<f64> {
    let (low, high) = (a0.max(b0), a1.min(b1));
    (low <= high).then_some((low + high) / 2.)
}

/// Where a ray from `origin`, inside `rect` or the ellipse inscribed in it, leaves it along the
/// unit vector `direction`.
fn boundary(rect: Frame, ellipse: bool, origin: [f64; 2], [dx, dy]: [f64; 2]) -> [f64; 2] {
    let t = if ellipse {
        let (rx, ry) = ((rect.w / 2.).max(1e-4), (rect.h / 2.).max(1e-4));
        let ox = (origin[0] - (rect.x + rect.w / 2.)) / rx;
        let oy = (origin[1] - (rect.y + rect.h / 2.)) / ry;
        let (ex, ey) = (dx / rx, dy / ry);
        let a = ex * ex + ey * ey;
        let b = 2. * (ox * ex + oy * ey);
        let c = ox * ox + oy * oy - 1.;
        if a > 0. {
            ((-b + (b * b - 4. * a * c).sqrt()) / (2. * a)).max(0.)
        } else {
            0.
        }
    } else {
        let exit = |d: f64, origin: f64, low: f64, high: f64| {
            if d > 0. {
                (high - origin) / d
            } else if d < 0. {
                (low - origin) / d
            } else {
                f64::INFINITY
            }
        };
        exit(dx, origin[0], rect.x, rect.x + rect.w)
            .min(exit(dy, origin[1], rect.y, rect.y + rect.h))
            .max(0.)
    };
    [origin[0] + dx * t, origin[1] + dy * t]
}

/// Where a straight route leaves `end` for an end that aims at `other`, as the host attaches it:
/// a row's end on its tile's right edge unless `other` lies wholly to its left; an outline's
/// through the middle of the overlap of the sides that face `other` when the two sit side by
/// side or stacked, else on the line from its middle to `other`'s. `shift` moves the route
/// sideways, as the host keeps apart arrows between the same two objects.
fn attach(end: Target, other: Frame, [sx, sy]: [f64; 2]) -> [f64; 2] {
    let (rect, ellipse) = match end {
        Target::Point(point) => return point,
        Target::Row { rect, y } => {
            return if other.x + other.w > rect.x {
                [rect.x + rect.w + ARROW_GAP, y]
            } else {
                [rect.x - ARROW_GAP, y]
            };
        }
        Target::Outline { rect, ellipse } => (rect, ellipse),
    };
    let (right, bottom) = (rect.x + rect.w, rect.y + rect.h);
    let (other_right, other_bottom) = (other.x + other.w, other.y + other.h);
    let middle = [rect.x + rect.w / 2., rect.y + rect.h / 2.];
    let (y0, y1) = (rect.y.max(other.y), bottom.min(other_bottom));
    if y0 <= y1 && (other.x >= right || other_right <= rect.x) {
        let dir = if other.x >= right { 1. } else { -1. };
        let y = clamp((y0 + y1) / 2. + sy, y0 + 2., y1 - 2.);
        let edge = boundary(rect, ellipse, [middle[0], y], [dir, 0.]);
        return [edge[0] + dir * ARROW_GAP, y];
    }
    let (x0, x1) = (rect.x.max(other.x), right.min(other_right));
    if x0 <= x1 && (other.y >= bottom || other_bottom <= rect.y) {
        let dir = if other.y >= bottom { 1. } else { -1. };
        let x = clamp((x0 + x1) / 2. + sx, x0 + 2., x1 - 2.);
        let edge = boundary(rect, ellipse, [x, middle[1]], [0., dir]);
        return [x, edge[1] + dir * ARROW_GAP];
    }
    let center = [
        clamp(middle[0] + sx, rect.x + 2., right - 2.),
        clamp(middle[1] + sy, rect.y + 2., bottom - 2.),
    ];
    let (dx, dy) = (
        other.x + other.w / 2. + sx - center[0],
        other.y + other.h / 2. + sy - center[1],
    );
    let length = dx.hypot(dy);
    let direction = if length > 0. {
        [dx / length, dy / length]
    } else {
        [0., -1.]
    };
    let edge = boundary(rect, ellipse, center, direction);
    [
        edge[0] + direction[0] * ARROW_GAP,
        edge[1] + direction[1] * ARROW_GAP,
    ]
}

/// Where an orthogonal route leaves `end` along an axis, toward increasing `x` or `y` if
/// `positive`, as the host places its port: a row's end on its tile's edge; an outline's in the
/// middle of its side, lined up with `other` where their extents overlap, and moved `across` it.
fn port(end: Target, horizontal: bool, positive: bool, across: f64, other: Frame) -> [f64; 2] {
    let (rect, ellipse) = match end {
        Target::Point(point) => return point,
        Target::Row { rect, y } => {
            return if positive {
                [rect.x + rect.w + ARROW_GAP, y]
            } else {
                [rect.x - ARROW_GAP, y]
            };
        }
        Target::Outline { rect, ellipse } => (rect, ellipse),
    };
    let dir = if positive { 1. } else { -1. };
    if horizontal {
        let shared = overlap_middle(rect.y, rect.y + rect.h, other.y, other.y + other.h)
            .unwrap_or(rect.y + rect.h / 2.);
        let y = clamp(shared + across, rect.y + 4., rect.y + rect.h - 4.);
        let edge = boundary(rect, ellipse, [rect.x + rect.w / 2., y], [dir, 0.]);
        [edge[0] + dir * ARROW_GAP, y]
    } else {
        let shared = overlap_middle(rect.x, rect.x + rect.w, other.x, other.x + other.w)
            .unwrap_or(rect.x + rect.w / 2.);
        let x = clamp(shared + across, rect.x + 4., rect.x + rect.w - 4.);
        let edge = boundary(rect, ellipse, [x, rect.y + rect.h / 2.], [0., dir]);
        [x, edge[1] + dir * ARROW_GAP]
    }
}

/// The shape of the host's route between two ends.
#[derive(Clone, Copy, PartialEq)]
enum Course {
    Straight,
    /// Out along an axis, across halfway and `shift` past it, and on along it.
    Jog {
        horizontal: bool,
        shift: f64,
    },
    /// Out of the right of each of two stacked ends and round at `x`, for a row's end, which
    /// leaves its tile only sideways.
    Loop {
        x: f64,
    },
}

impl Course {
    /// The route from `start` to `end`.
    fn between(self, start: [f64; 2], end: [f64; 2]) -> Vec<[f64; 2]> {
        simplified(match self {
            Self::Straight => vec![start, end],
            Self::Jog {
                horizontal: true,
                shift,
            } => {
                let jog = (start[0] + end[0]) / 2. + shift;
                vec![start, [jog, start[1]], [jog, end[1]], end]
            }
            Self::Jog {
                horizontal: false,
                shift,
            } => {
                let jog = (start[1] + end[1]) / 2. + shift;
                vec![start, [start[0], jog], [end[0], jog], end]
            }
            Self::Loop { x } => vec![start, [x, start[1]], [x, end[1]], end],
        })
    }
}

/// `ends` moved to the opposite corners of `frame` nearest them, nearest a free point's first,
/// as the host's straight and orthogonal routes end at opposite corners of their bounds.
fn cornered(frame: Frame, ends: [[f64; 2]; 2], pinned: [bool; 2]) -> [[f64; 2]; 2] {
    let (left, top, right, bottom) = (frame.x, frame.y, frame.x + frame.w, frame.y + frame.h);
    let corners = [[left, top], [right, bottom], [right, top], [left, bottom]];
    // How far a pair of corners is from the free points' ends, then from the others'.
    let cost = |pair: &[[f64; 2]; 2]| {
        let mut cost = [0.; 2];
        for ((end, corner), pinned) in ends.iter().zip(pair).zip(pinned) {
            cost[usize::from(!pinned)] +=
                (end[0] - corner[0]).powi(2) + (end[1] - corner[1]).powi(2);
        }
        cost
    };
    (0..4)
        .map(|index| [corners[index], corners[index ^ 1]])
        .min_by(|a, b| {
            let (a, b) = (cost(a), cost(b));
            a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1]))
        })
        .unwrap_or(ends)
}

/// The shape and the ends of the route that the host draws between `from` and `to`, `offset` to the
/// left of its way.
fn course(style: RouteStyle, from: Target, to: Target, offset: f64) -> (Course, [[f64; 2]; 2]) {
    let (a, b) = (from.reach(), to.reach());
    let gap_x = (b.x - (a.x + a.w)).max(a.x - (b.x + b.w));
    let gap_y = (b.y - (a.y + a.h)).max(a.y - (b.y + b.h));
    let rows = matches!(from, Target::Row { .. }) || matches!(to, Target::Row { .. });
    // Ends that overlap have no facing sides to jog between.
    if style == RouteStyle::Straight || !(gap_x > 0. || gap_y > 0.) {
        let ([ax, ay], [bx, by]) = (from.aim().middle(), to.aim().middle());
        let (dx, dy) = (bx - ax, by - ay);
        let length = dx.hypot(dy);
        let shift = if offset != 0. && length > 0. {
            [dy / length * offset, -dx / length * offset]
        } else {
            [0., 0.]
        };
        (
            Course::Straight,
            [attach(from, to.aim(), shift), attach(to, from.aim(), shift)],
        )
    } else if rows && gap_x <= 0. {
        (
            Course::Loop {
                x: (a.x + a.w).max(b.x + b.w) + ARROW_GAP + 24. + offset,
            },
            [
                port(from, true, true, -offset, to.aim()),
                port(to, true, true, -offset, from.aim()),
            ],
        )
    } else {
        let horizontal = rows || gap_x >= gap_y;
        let forward = if horizontal {
            b.x + b.w / 2. >= a.x + a.w / 2.
        } else {
            b.y + b.h / 2. >= a.y + a.h / 2.
        };
        // An offset is square to the way the route runs: up, along a run that heads right.
        let across = if horizontal == forward {
            -offset
        } else {
            offset
        };
        (
            Course::Jog {
                horizontal,
                shift: -across,
            },
            [
                port(from, horizontal, forward, across, to.aim()),
                port(to, horizontal, !forward, across, from.aim()),
            ],
        )
    }
}

/// The route of an arrow whose bounds are `frame`, from the end at `from` to the one at `to`, and
/// `offset` to the left of its way when it shares its two objects with other arrows.
///
/// Each end is placed as the host places it: a free point where it is, a code line's end on its
/// tile's left or right edge at the line's row, and any other on the side of its object that faces
/// the other end, `ARROW_GAP` off it, moved along its side by the offset. An orthogonal route then
/// jogs halfway between them, moved the same way. Where that route does not fit the bounds, the
/// host knew what the snapshot does not say, such as a line's row in a file the viewer does not
/// read, or a diagram node's box. Then, as the host's straight and orthogonal routes end at
/// opposite corners of their bounds unless an offset moves them, each end moves to the nearer of
/// a pair of them and the route jogs halfway. A free point stays where it is, inside the bounds.
fn route(
    frame: Frame,
    style: RouteStyle,
    from: Target,
    to: Target,
    offset: f64,
) -> Box<[[f64; 2]]> {
    let (left, top) = (frame.x, frame.y);
    let (right, bottom) = (frame.x + frame.w, frame.y + frame.h);
    let (course, ends) = course(style, from, to, offset);
    let host = course.between(ends[0], ends[1]);
    let reach = host.iter().fold(
        [f64::INFINITY, f64::INFINITY, -f64::INFINITY, -f64::INFINITY],
        |[x0, y0, x1, y1], [x, y]| [x0.min(*x), y0.min(*y), x1.max(*x), y1.max(*y)],
    );
    if reach
        .iter()
        .zip([left, top, right, bottom])
        .all(|(reach, bound)| (reach - bound).abs() <= 0.05)
    {
        return host.into();
    }
    let inside = |[x, y]: [f64; 2]| [x.max(left).min(right), y.max(top).min(bottom)];
    let free = [from, to].map(|end| match end {
        Target::Point(point) => Some(point),
        _ => None,
    });
    let (course, [start, end]) = match course {
        // A loop's bounds run from its ends to the loop, between the ends' rows.
        Course::Loop { .. } => {
            let down = ends[0][1] <= ends[1][1];
            (
                Course::Loop { x: right },
                [
                    [ends[0][0], if down { top } else { bottom }],
                    [ends[1][0], if down { bottom } else { top }],
                ],
            )
        }
        Course::Jog { horizontal, .. } => (
            Course::Jog {
                horizontal,
                shift: 0.,
            },
            cornered(frame, ends, free.map(|point| point.is_some())),
        ),
        Course::Straight => (
            course,
            cornered(frame, ends, free.map(|point| point.is_some())),
        ),
    };
    let [start, end] = [free[0].unwrap_or(start), free[1].unwrap_or(end)].map(inside);
    course.between(start, end).into()
}

/// `points` without a repeat of the point before, or a middle point of a straight run.
fn simplified(points: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    let mut kept: Vec<[f64; 2]> = Vec::with_capacity(points.len());
    for point in points {
        if kept.last().is_some_and(|last| {
            (last[0] - point[0]).abs() < 0.01 && (last[1] - point[1]).abs() < 0.01
        }) {
            continue;
        }
        if let [.., a, b] = kept[..] {
            let cross = (b[0] - a[0]) * (point[1] - b[1]) - (b[1] - a[1]) * (point[0] - b[0]);
            if cross.abs() < 0.01 {
                *kept.last_mut().unwrap() = point;
                continue;
            }
        }
        kept.push(point);
    }
    if kept.len() == 1 {
        kept.push(kept[0]);
    }
    kept
}

/// What a shape draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeKind {
    Rect,
    Ellipse,
    /// Text alone, without an outline.
    Text,
    Ink,
    /// An unrecognized wire kind, drawn like a rectangle.
    Unknown,
}

/// The default ink, a Mac palette color, or a custom 24-bit RGB color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DrawingColor {
    #[default]
    Default,
    Grey,
    Blue,
    Green,
    Orange,
    Red,
    Violet,
    Hex(u32),
}

impl DrawingColor {
    pub const fn name(self) -> Option<&'static str> {
        match self {
            Self::Default | Self::Hex(_) => None,
            Self::Grey => Some("grey"),
            Self::Blue => Some("blue"),
            Self::Green => Some("green"),
            Self::Orange => Some("orange"),
            Self::Red => Some("red"),
            Self::Violet => Some("violet"),
        }
    }

    fn from_prop(prop: Option<&RawValue>) -> Self {
        #[derive(Deserialize)]
        struct Name<'a>(#[serde(borrow)] Cow<'a, str>);

        let Some(Name(name)) = prop.and_then(|raw| serde_json::from_str(raw.get()).ok()) else {
            return Self::Default;
        };
        match name.as_ref() {
            "grey" => Self::Grey,
            "blue" => Self::Blue,
            "green" => Self::Green,
            "orange" => Self::Orange,
            "red" => Self::Red,
            "violet" => Self::Violet,
            name => {
                let hex = name.strip_prefix('#').unwrap_or(name);
                if hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && let Ok(rgb) = u32::from_str_radix(hex, 16)
                {
                    return Self::Hex(rgb);
                }
                Self::Default
            }
        }
    }
}

/// How much of a rectangle's or ellipse's interior a shape covers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Fill {
    #[default]
    None,
    Semi,
    Solid,
}

impl Fill {
    pub const fn next(self) -> Self {
        match self {
            Self::None => Self::Semi,
            Self::Semi => Self::Solid,
            Self::Solid => Self::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawingStyle {
    pub color: DrawingColor,
    pub fill: Fill,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub kind: ShapeKind,
    pub color: DrawingColor,
    pub fill: Fill,
    /// The shape's own text, cut to `BODY_LINES` lines of `BODY_COLUMNS` characters.
    pub text: Box<[Box<str>]>,
    /// An ink stroke's points.
    pub ink: Stroke,
    /// A text shape's size, as a multiple of its 20 pt font.
    pub text_size: f64,
    /// Whether an `avoid` route goes around it: text, or a filled rectangle or ellipse.
    blocks: bool,
}

/// An ink stroke: its points in object-local coordinates, thinned to at most `INK_POINTS` (its
/// ends and the points where it bends most stay, see `thin`), and the fewer of them it is drawn
/// with at each zoom.
#[derive(Clone, Debug, Default)]
pub struct Stroke {
    points: Arc<[[f32; 2]]>,
    /// How far its farthest point lies from its first.
    reach: f32,
    /// The least and the most of its points' coordinates: the corners of the box round them.
    bounds: [[f32; 2]; 2],
    /// What `drawn` gives at the zooms from each power of a half down to the next, made the first
    /// time the stroke is drawn there.
    drawn: [OnceLock<Arc<[[f32; 2]]>>; STROKE_ZOOMS],
}

impl PartialEq for Stroke {
    fn eq(&self, other: &Self) -> bool {
        self.points == other.points
    }
}

impl Stroke {
    fn new(points: Vec<[f32; 2]>) -> Self {
        let reach = points.first().map_or(0., |&[x0, y0]| {
            points
                .iter()
                .map(|&[x, y]| (x - x0).hypot(y - y0))
                .fold(0., f32::max)
        });
        let bounds = points.first().map_or([[0.; 2]; 2], |&first| {
            points.iter().fold([first; 2], |[low, high], &[x, y]| {
                [
                    [low[0].min(x), low[1].min(y)],
                    [high[0].max(x), high[1].max(y)],
                ]
            })
        });
        Self {
            points: points.into(),
            reach,
            bounds,
            drawn: Default::default(),
        }
    }

    pub fn points(&self) -> &Arc<[[f32; 2]]> {
        &self.points
    }

    pub fn hits(&self, [x, y]: [f64; 2], radius: f64) -> bool {
        let [[left, top], [right, bottom]] = self.bounds.map(|p| p.map(f64::from));
        if x < left - radius || x > right + radius || y < top - radius || y > bottom + radius {
            return false;
        }
        match &*self.points {
            [] => false,
            [[px, py]] => (x - f64::from(*px)).hypot(y - f64::from(*py)) <= radius,
            points => points.windows(2).any(|segment| {
                off(segment[0], [x as f32, y as f32], segment[1]) <= radius
            }),
        }
    }

    /// The corners of the box round its points, the least first: all at 0 for no points.
    pub fn bounds(&self) -> [[f32; 2]; 2] {
        self.bounds
    }

    /// Where the stroke is a dot at `zoom`, as the host draws a stroke of one point: at its first
    /// point, when every point lies within half a screen pixel of it.
    pub fn dot(&self, zoom: f64) -> Option<[f32; 2]> {
        let &first = self.points.first()?;
        (f64::from(self.reach) * zoom < 0.5).then_some(first)
    }

    /// Picks the points `drawn` gives at `zoom`, unless it has already, and says how many times
    /// it measured how far one of the stroke's points lies from a line through two others: none
    /// where it had picked them before.
    pub fn pick(&self, zoom: f64) -> usize {
        let halvings = halvings(zoom);
        let mut measured = 0;
        self.drawn[halvings].get_or_init(|| {
            let points;
            (points, measured) = pen_line(&self.points, tolerance(halvings));
            points
        });
        measured
    }

    /// The points to draw the stroke through at `zoom`, at most 1: those of its rounded line that keep
    /// it within a quarter of a screen pixel, see `pen_line`. They are made
    /// once for each halving of the zoom, the first time the stroke is drawn there, so that a pan,
    /// or a zoom to another in the same half, draws them again as they are.
    pub fn drawn(&self, zoom: f64) -> Arc<[[f32; 2]]> {
        let halvings = halvings(zoom);
        self.drawn[halvings]
            .get_or_init(|| pen_line(&self.points, tolerance(halvings)).0)
            .clone()
    }
}

/// Which of the zooms a stroke picks its points for `zoom` is in: the number of halvings from
/// 100% to it, up to the last.
fn halvings(zoom: f64) -> usize {
    (-zoom.log2()).floor().clamp(0., (STROKE_ZOOMS - 1) as f64) as usize
}

/// How far a stroke's line may pass from its points at the zooms `halvings` halvings from 100%:
/// a quarter of a screen pixel at the least of them.
fn tolerance(halvings: usize) -> f32 {
    0.25 * f32::powi(2., halvings as i32)
}

/// The line of a pen through `points`, as on the Mac: it turns in curves from the middle between two
/// points to the next, not at the points. Within `tolerance`, and how much `simplify` measured for it.
fn pen_line(points: &[[f32; 2]], tolerance: f32) -> (Arc<[[f32; 2]]>, usize) {
    let [first, .., last] = *points else { return (points.into(), 0) };
    let mut line = Vec::with_capacity(points.len());
    line.push(first);
    let mut from = first;
    for turn in points.windows(3) {
        let (by, next) = (turn[1], turn[2]);
        let to = [(by[0] + next[0]) / 2., (by[1] + next[1]) / 2.];
        let bend = (from[0] - 2. * by[0] + to[0]).hypot(from[1] - 2. * by[1] + to[1]) / 4.;
        let steps = (bend / tolerance).sqrt().ceil().clamp(1., 16.);
        line.extend((1..=steps as usize).map(|step| {
            let t = step as f32 / steps;
            [0, 1].map(|axis| (1. - t).powi(2) * from[axis] + 2. * t * (1. - t) * by[axis] + t * t * to[axis])
        }));
        from = to;
    }
    line.push(last);
    simplify(&line, tolerance)
}

/// How far `p` lies from the segment from `a` to `b`.
fn off(a: [f32; 2], p: [f32; 2], b: [f32; 2]) -> f64 {
    let [a, p, b] = [a, p, b].map(|[x, y]| [f64::from(x), f64::from(y)]);
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let span = dx * dx + dy * dy;
    let t = if span > 0. {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / span).clamp(0., 1.)
    } else {
        0.
    };
    (p[0] - (a[0] + t * dx)).hypot(p[1] - (a[1] + t * dy))
}

/// The points of a stroke that a line through them keeps every other within `tolerance` of, by
/// Ramer–Douglas–Peucker: its first and last, and between two kept points the one farthest from
/// the segment between them, while that is more than `tolerance` off it. And how many times it
/// measured how far a point lies from a segment.
fn simplify(points: &[[f32; 2]], tolerance: f32) -> (Arc<[[f32; 2]]>, usize) {
    let Some(last) = points.len().checked_sub(1) else {
        return (Arc::from([]), 0);
    };
    let mut kept = vec![false; points.len()];
    (kept[0], kept[last]) = (true, true);
    let (mut spans, mut measured) = (vec![(0, last)], 0);
    while let Some((a, b)) = spans.pop() {
        measured += b - a;
        let farthest = (a + 1..b)
            .map(|index| (off(points[a], points[index], points[b]), index))
            .max_by(|x, y| x.0.total_cmp(&y.0));
        if let Some((distance, index)) = farthest
            && distance > f64::from(tolerance)
        {
            kept[index] = true;
            spans.extend([(a, index), (index, b)]);
        }
    }
    let kept = points
        .iter()
        .zip(kept)
        .filter_map(|(&point, kept)| kept.then_some(point))
        .collect();
    (kept, measured)
}

/// An ink stroke's `[x, y, pressure?]` points, thinned as they are read, so that a stroke of any
/// length holds at most twice `INK_POINTS` while it decodes.
struct Ink(Vec<[f32; 2]>);

impl<'de> Deserialize<'de> for Ink {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Point(Option<[f32; 2]>);
        impl<'de> Deserialize<'de> for Point {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Coordinates;
                impl<'de> Visitor<'de> for Coordinates {
                    type Value = Point;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("an [x, y] point")
                    }

                    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Point, A::Error> {
                        let x = seq.next_element::<f64>()?;
                        let y = seq.next_element::<f64>()?;
                        while seq.next_element::<IgnoredAny>()?.is_some() {}
                        Ok(Point(x.zip(y).map(|(x, y)| [x as f32, y as f32]).filter(
                            |point| point.iter().all(|value| value.is_finite()),
                        )))
                    }
                }
                deserializer.deserialize_seq(Coordinates)
            }
        }

        struct Stroke;
        impl<'de> Visitor<'de> for Stroke {
            type Value = Ink;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an array of points")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Ink, A::Error> {
                let mut kept: Vec<[f32; 2]> = Vec::new();
                while let Some(Point(point)) = seq.next_element()? {
                    let Some(point) = point else { continue };
                    if kept.len() == 2 * INK_POINTS {
                        thin(&mut kept, INK_POINTS);
                    }
                    kept.push(point);
                }
                thin(&mut kept, INK_POINTS);
                Ok(Ink(kept))
            }
        }
        deserializer.deserialize_seq(Stroke)
    }
}

/// Removes the points of a stroke that bend it least, one at a time, until `keep` remain. A
/// point's bend is how far it lies from the segment between the points kept on either side of it,
/// so a sharp turn or a narrow peak stays wherever it is, and so do the stroke's first and last
/// points.
fn thin(points: &mut Vec<[f32; 2]>, keep: usize) {
    use std::{cmp::Reverse, collections::BinaryHeap};
    let count = points.len();
    if count <= keep.max(2) {
        return;
    }
    // A distance is never negative, so its bits order as it does.
    let bend = |a, p, b| off(a, p, b).to_bits();
    // The points still kept, as a list linked both ways, and each one's current bend.
    let mut before: Vec<usize> = (0..count).map(|index| index.saturating_sub(1)).collect();
    let mut after: Vec<usize> = (1..=count).collect();
    let mut bends = vec![0_u64; count];
    let mut gone = vec![false; count];
    let mut heap = BinaryHeap::with_capacity(count);
    for index in 1..count - 1 {
        bends[index] = bend(points[index - 1], points[index], points[index + 1]);
        heap.push(Reverse((bends[index], index)));
    }
    let mut left = count;
    while left > keep {
        let Some(Reverse((bent, index))) = heap.pop() else {
            break;
        };
        // An entry from before a neighbour went is stale.
        if gone[index] || bent != bends[index] {
            continue;
        }
        gone[index] = true;
        left -= 1;
        let (a, b) = (before[index], after[index]);
        after[a] = b;
        before[b] = a;
        for neighbour in [a, b] {
            if neighbour != 0 && neighbour != count - 1 {
                bends[neighbour] = bend(
                    points[before[neighbour]],
                    points[neighbour],
                    points[after[neighbour]],
                );
                heap.push(Reverse((bends[neighbour], neighbour)));
            }
        }
    }
    let mut index = 0;
    points.retain(|_| {
        index += 1;
        !gone[index - 1]
    });
}

fn ends(arrow: &Arrow) -> [Option<&End>; 2] {
    [arrow.from.as_ref(), arrow.to.as_ref()]
}

/// `ParallelOffsets` as the host's drawing layer takes them (`DrawnRouting`): how far to the left
/// of its way each arrow between the same two objects as another draws, by the index of its
/// object, so that none draws on top of another. Every arrow between the two counts, `avoid` ones
/// too, though those are routed apart by their search instead. Arrows with a free end have none.
fn parallel_offsets(objects: &[BoardObject]) -> HashMap<usize, f64> {
    let mut pairs: HashMap<[&str; 2], Vec<(&str, bool, usize)>> = HashMap::new();
    for (index, object) in objects.iter().enumerate() {
        let Some(arrow) = object.arrow.as_deref() else {
            continue;
        };
        let (Some(End::Object { id: from, .. }), Some(End::Object { id: to, .. })) =
            (&arrow.from, &arrow.to)
        else {
            continue;
        };
        if from == to {
            continue;
        }
        let mut pair = [from.as_str(), to.as_str()];
        pair.sort_unstable();
        pairs
            .entry(pair)
            .or_default()
            .push((&object.id, from < to, index));
    }
    let mut offsets = HashMap::new();
    for mut arrows in pairs.into_values().filter(|arrows| arrows.len() > 1) {
        arrows.sort_unstable_by_key(|&(id, ..)| id);
        let middle = (arrows.len() - 1) as f64 / 2.;
        for (rank, (_, forward, index)) in arrows.into_iter().enumerate() {
            let shift = (rank as f64 - middle) * PARALLEL_SPACING;
            offsets.insert(index, if forward { shift } else { -shift });
        }
    }
    offsets
}

/// The board's groups as the host's router sees them: each with a frame and a list of members,
/// its members with nested groups expanded, less any that are hidden, and its flow.
fn regions(objects: &[BoardObject]) -> Vec<avoid::Region<'_>> {
    let groups: Vec<(&BoardObject, &Group)> = objects
        .iter()
        .filter(|object| object.frame.w > 0. && object.frame.h > 0.)
        .filter_map(|object| Some((object, object.group.as_deref()?)))
        .collect();
    if groups.is_empty() {
        return Vec::new();
    }
    let by_id: HashMap<&str, &BoardObject> = objects
        .iter()
        .map(|object| (object.id.as_str(), object))
        .collect();
    groups
        .into_iter()
        .map(|(object, group)| {
            let mut seen = HashSet::from([object.id.as_str()]);
            let mut members = BTreeSet::new();
            let mut queue = vec![group];
            while let Some(group) = queue.pop() {
                for id in &group.members {
                    let Some(member) = by_id.get(id.as_str()).filter(|_| seen.insert(id)) else {
                        continue;
                    };
                    match member.group.as_deref() {
                        Some(nested) => queue.push(nested),
                        None if member.kind == Kind::Group => {}
                        None if !member.archived => {
                            members.insert(id.as_str());
                        }
                        None => {}
                    }
                }
            }
            avoid::Region {
                id: &object.id,
                frame: object.frame,
                members,
                flow: group.flow,
            }
        })
        .collect()
}

/// Gives each arrow the route the host draws between its ends, now that the scene has every
/// object the arrows bind, but for those the host gave (`BoardObject::set_route`). As on the
/// host, an arrow with an end that is malformed, or bound to an object that is gone or hidden, has
/// no route.
fn route_arrows(objects: &mut [BoardObject]) {
    if objects.iter().all(|object| object.arrow.is_none()) {
        return;
    }
    let bound: HashSet<&str> = objects
        .iter()
        .filter_map(|object| object.arrow.as_deref())
        .flat_map(ends)
        .filter_map(|end| match end? {
            End::Object { id, .. } => Some(id.as_str()),
            End::Point(_) => None,
        })
        .collect();
    let targets: HashMap<&str, &BoardObject> = objects
        .iter()
        .filter(|object| bound.contains(object.id.as_str()))
        .map(|object| (object.id.as_str(), object))
        .collect();
    let target = |end: Option<&End>| match end? {
        End::Point(point) => Some(Target::Point(*point)),
        End::Object { id, line, node } => targets.get(id.as_str())?.target(*line, node.as_deref()),
    };
    let offsets = parallel_offsets(objects);
    let (mut paths, mut unrouted) = (Vec::new(), false);
    // The host routes its `avoid` arrows together, after the rest, and every arrow it can place
    // sets the way the board reads.
    let (mut avoids, mut avoiding, mut links) = (Vec::new(), Vec::new(), Vec::new());
    for (index, object) in objects.iter().enumerate() {
        let Some(arrow) = object.arrow.as_deref() else {
            continue;
        };
        let [from, to] = ends(arrow);
        let (Some(start), Some(end)) = (target(from), target(to)) else {
            paths.push((index, Box::default()));
            continue;
        };
        let binds = arrow.bound();
        links.push(avoid::Link {
            objects: binds,
            aims: [start.aim(), end.aim()],
        });
        if arrow.route == RouteStyle::Avoid {
            unrouted |= arrow.path.is_empty();
            avoiding.push(index);
            avoids.push(avoid::Avoid {
                id: &object.id,
                ends: [start, end],
                objects: binds,
                frame: object.frame,
                live: false,
            });
        } else {
            let offset = offsets.get(&index).copied().unwrap_or(0.);
            paths.push((index, route(object.frame, arrow.route, start, end, offset)));
        }
    }
    if unrouted {
        let obstacles: Vec<avoid::Obstacle> = objects
            .iter()
            .filter(|object| object.blocks_routes())
            .map(|object| avoid::Obstacle {
                id: &object.id,
                rect: object.frame,
            })
            .collect();
        static FOUND: avoid::Found = avoid::Found::new(Vec::new());
        let found = avoid::routes(&FOUND, &avoids, &links, &obstacles, || regions(objects));
        for ((index, arrow), found) in avoiding.into_iter().zip(&avoids).zip(found) {
            if objects[index].arrow().is_some_and(|arrow| !arrow.path.is_empty()) {
                continue;
            }
            let [from, to] = arrow.ends;
            // Where the host's search finds no way, it routes the arrow orthogonally.
            let path =
                found.unwrap_or_else(|| route(arrow.frame, RouteStyle::Orthogonal, from, to, 0.));
            paths.push((index, path));
        }
    }
    for (index, path) in paths {
        if let Some(arrow) = objects[index].arrow.as_deref_mut() {
            arrow.path = path;
        }
    }
    for (index, offset) in offsets {
        if let Some(arrow) = objects[index].arrow.as_deref_mut() {
            arrow.offset = offset;
        }
    }
}

/// The Unix time of an RFC 3339 timestamp, in whole seconds.
pub fn rfc3339(text: &str) -> Option<i64> {
    fn decimal(bytes: &[u8]) -> Option<u32> {
        bytes.iter().try_fold(0, |n, &digit| {
            digit
                .is_ascii_digit()
                .then(|| n * 10 + u32::from(digit - b'0'))
        })
    }

    let (stamp, zone) = text.as_bytes().split_at_checked(19)?;
    if [stamp[4], stamp[7], stamp[10], stamp[13], stamp[16]] != *b"--T::" {
        return None;
    }
    let year = decimal(&stamp[..4])?;
    let leap_year =
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let month = decimal(&stamp[5..7])?;
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap_year => 29,
        2 => 28,
        _ => return None,
    };
    let day = decimal(&stamp[8..10])?;
    let (hour, minute, second) =
        (decimal(&stamp[11..13])?, decimal(&stamp[14..16])?, decimal(&stamp[17..19])?);
    if !(1..=days).contains(&day) || hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let zone = if let Some(fraction) = zone.strip_prefix(b".") {
        let digits = fraction
            .iter()
            .take_while(|digit| digit.is_ascii_digit())
            .count();
        if digits == 0 {
            return None;
        }
        &fraction[digits..]
    } else {
        zone
    };
    let offset = match zone {
        b"Z" => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let (hours, minutes) = (decimal(&zone[1..3])?, decimal(&zone[4..])?);
            if hours >= 24 || minutes >= 60 {
                return None;
            }
            let ahead = i64::from(hours * 3600 + minutes * 60);
            if *sign == b'+' { ahead } else { -ahead }
        }
        _ => return None,
    };
    // Days since 1970-01-01, counting years from March so that a leap day ends one.
    let year = i64::from(year) - i64::from(month <= 2);
    let (era, month) = (year.div_euclid(400), (i64::from(month) + 9) % 12);
    let year = year.rem_euclid(400);
    let days = era * 146_097 + year * 365 + year / 4 - year / 100
        + (153 * month + 2) / 5 + i64::from(day) - 1 - 719_468;
    Some(days * 86_400 + i64::from(hour * 3600 + minute * 60 + second) - offset)
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(from = "String")]
pub enum Kind {
    Terminal,
    Browser,
    Code,
    Note,
    Html,
    Changes,
    Image,
    Video,
    Diagram,
    Question,
    Shape,
    Arrow,
    Group,
    Unknown(String),
}

impl From<String> for Kind {
    fn from(value: String) -> Self {
        match value.as_str() {
            "terminal" => Self::Terminal,
            "browser" => Self::Browser,
            "code" => Self::Code,
            "note" => Self::Note,
            "html" => Self::Html,
            "changes" => Self::Changes,
            "image" => Self::Image,
            "video" => Self::Video,
            "diagram" => Self::Diagram,
            "question" => Self::Question,
            "shape" => Self::Shape,
            "arrow" => Self::Arrow,
            "group" => Self::Group,
            _ => Self::Unknown(value),
        }
    }
}

impl Kind {
    /// What the user reads for a tile of this kind that has no title.
    pub fn name(&self) -> &str {
        match self {
            Self::Terminal => "Terminal",
            Self::Browser => "Browser",
            Self::Code => "Code",
            Self::Note => "Note",
            Self::Html => "Page",
            Self::Changes => "Changes",
            Self::Image => "Image",
            Self::Video => "Video",
            Self::Diagram => "Diagram",
            Self::Question => "Question",
            Self::Shape => "Shape",
            Self::Arrow => "Arrow",
            Self::Group => "Group",
            Self::Unknown(value) => value,
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Terminal => "terminal",
            Self::Browser => "browser",
            Self::Code => "code",
            Self::Note => "note",
            Self::Html => "html",
            Self::Changes => "changes",
            Self::Image => "image",
            Self::Video => "video",
            Self::Diagram => "diagram",
            Self::Question => "question",
            Self::Shape => "shape",
            Self::Arrow => "arrow",
            Self::Group => "group",
            Self::Unknown(value) => value,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, serde::Serialize)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Frame {
    fn valid(self) -> bool {
        self.w >= 0.0
            && self.h >= 0.0
            && [
                self.x,
                self.y,
                self.w,
                self.h,
                self.x + self.w,
                self.y + self.h,
            ]
            .into_iter()
            .all(|value| (value as f32).is_finite())
    }

    pub fn intersects(self, other: Self) -> bool {
        self.w > 0.0
            && self.h > 0.0
            && other.w > 0.0
            && other.h > 0.0
            && self.x < other.x + other.w
            && other.x < self.x + self.w
            && self.y < other.y + other.h
            && other.y < self.y + self.h
    }

    pub fn contains(self, [x, y]: [f64; 2]) -> bool {
        self.x <= x && x < self.x + self.w && self.y <= y && y < self.y + self.h
    }

    pub fn right(self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(self) -> f64 {
        self.y + self.h
    }

    fn middle(self) -> [f64; 2] {
        [self.x + self.w / 2., self.y + self.h / 2.]
    }
}

#[derive(Debug)]
pub struct Scene {
    pub board: String,
    pub root: String,
    pub revision: u64,
    pub merged: Vec<String>,
    pub closed: bool,
    /// The host's opening token, absent on hosts that cannot guard a canvas edit.
    pub opening: Option<String>,
    /// The host takes back the board's latest change, whoever made it. Without it, a window can
    /// take back its own alone.
    pub shared_undo: bool,
    /// The board host's terminal namespace, if it can report it.
    pub terminal_home: Option<String>,
    /// Which opening of the board the snapshot shows, as the live link that read it counts them:
    /// each time the host closes or opens the board starts another. Zero for a snapshot read alone.
    pub epoch: u64,
    /// The objects it draws, groups first, then by z.
    pub objects: Vec<BoardObject>,
    /// The snapshot's other objects, which it does not draw: hidden, without a frame to draw in, or
    /// an arrow without a route. They are still on the board.
    undrawn: Vec<BoardObject>,
    /// Open asks in reading order, including ones with nothing to draw.
    pub asks: Vec<Ask>,
    // Keep the indexes out of the inline BoardUpdate::Sample payload.
    index: Option<Box<SceneIndex>>,
}

#[derive(Debug)]
struct SceneIndex {
    /// Positions in `on_board()` order, fixed when the snapshot is laid out.
    terminal_indices: HashMap<String, usize>,
    /// Positions in `objects`, in draw order.
    drawn_terminals: Box<[usize]>,
    context_targets: HashMap<String, ContextTarget>,
    attention: Vec<AttentionMarker>,
}

#[derive(Debug)]
struct ContextTarget {
    title: Option<String>,
    frame: Option<Frame>,
}

/// An open question waiting on the user, identified by `(board, id)`.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub board: String,
    pub id: String,
    /// The question's revision in this snapshot: an answer to it names the revision it answers.
    pub rev: u64,
    pub question: String,
    pub asker: Option<String>,
    pub model: Option<String>,
    /// `None` when the ask has nothing to draw on the canvas.
    pub frame: Option<Frame>,
    /// In the asker's order.
    pub options: Vec<AskOption>,
    /// In the asker's order.
    pub context: Vec<AskContext>,
    /// Whether the asker wants to know how sure the user is.
    pub ask_confidence: bool,
    /// When the ask stops waiting, as the host wrote it (RFC 3339).
    pub expires_at: Option<String>,
}

impl Ask {
    /// Whether `other` asks the same: it can still have moved on the board, or have another
    /// revision for it.
    pub fn asks_same(&self, other: &Self) -> bool {
        self.id == other.id
            && self.board == other.board
            && self.question == other.question
            && self.asker == other.asker
            && self.options == other.options
            && self.context == other.context
            && self.ask_confidence == other.ask_confidence
            && self.expires_at == other.expires_at
    }
}

/// One answer an ask offers.
#[derive(Clone, Debug, PartialEq)]
pub struct AskOption {
    /// What `answer.option` names.
    pub id: String,
    pub label: String,
    /// The asker's case for it.
    pub why: Option<String>,
    pub recommended: bool,
}

/// Who asks a question, what it offers, and until when: an open one's as its ask has them, a
/// closed one's as its props do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Asked<'a> {
    pub asker: Option<&'a str>,
    pub model: Option<&'a str>,
    pub options: &'a [AskOption],
    pub expires_at: Option<&'a str>,
    /// Whether it still waits on the user, who can answer it.
    pub open: bool,
    /// How it closed, unless it is open or archived.
    pub outcome: Option<&'a Outcome>,
}

/// How a question closed, as its props have it.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub ending: Ending,
    /// The answer's option, by ID.
    pub option: Option<String>,
    pub note: Option<String>,
    /// How sure the user was, in percent, if the asker wanted to know and the user said.
    pub confidence: Option<u8>,
    /// Whether the answer picked the right option, if there is one and it picked any.
    pub correct: Option<bool>,
    /// The right option, by ID.
    pub right: Option<String>,
    /// The terminal whose agent answered, by ID; the user did without one.
    pub by: Option<String>,
    /// When, as a Unix time.
    pub at: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Answered,
    Cancelled,
    Expired,
}

impl<'a> From<&'a Ask> for Asked<'a> {
    fn from(ask: &'a Ask) -> Self {
        Self {
            asker: ask.asker.as_deref(),
            model: ask.model.as_deref(),
            options: &ask.options,
            expires_at: ask.expires_at.as_deref(),
            open: true,
            outcome: None,
        }
    }
}

/// What a question is about.
#[derive(Clone, Debug, PartialEq)]
pub enum AskContext {
    Object(String),
    Url(String),
    /// A file on the board's host, and which lines of it, first to last.
    Path(String, Option<(usize, usize)>),
}

impl AskContext {
    fn from_value(item: Value) -> Option<Self> {
        let Value::Object(mut fields) = item else {
            return None;
        };
        let lines = fields.remove("lines");
        if fields.len() != 1 {
            return None;
        }
        let (kind, Value::String(text)) = fields.into_iter().next()? else {
            return None;
        };
        if text.is_empty() {
            return None;
        }
        match (kind.as_str(), lines) {
            ("object", None) => {
                // The host's ID pattern also matches before a final line terminator.
                let id = text
                    .strip_suffix("\r\n")
                    .or_else(|| {
                        text.strip_suffix([
                            '\n', '\r', '\x0b', '\x0c', '\u{85}', '\u{2028}', '\u{2029}',
                        ])
                    })
                    .unwrap_or(&text);
                let (prefix, suffix) = id.split_once('_')?;
                (!prefix.is_empty()
                    && prefix.bytes().all(|byte| byte.is_ascii_lowercase())
                    && !suffix.is_empty()
                    && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric()))
                .then_some(Self::Object(text))
            }
            ("url", None) => Some(Self::Url(text)),
            ("path", None) => Some(Self::Path(text, None)),
            ("path", Some(Value::Object(lines))) if lines.len() == 2 => {
                let start = lines.get("start")?.as_f64()?;
                let end = lines.get("end")?.as_f64()?;
                if start.fract() != 0.
                    || end.fract() != 0.
                    || start < 1.
                    || end < start
                    || end > (i64::MAX / 2) as f64
                {
                    return None;
                }
                Some(Self::Path(text, Some((start as usize, end as usize))))
            }
            _ => None,
        }
    }
}

impl Scene {
    pub fn ask_context_target(&self, id: &str) -> Option<(&str, Option<Frame>)> {
        let (id, target) = self.index.as_ref()?.context_targets.get_key_value(id)?;
        Some((target.title.as_deref().unwrap_or(id), target.frame))
    }

    /// The object `id` on the board, whether the scene draws it or not.
    pub fn object(&self, id: &str) -> Option<&BoardObject> {
        self.on_board().find(|object| object.id == id)
    }

    pub fn attention(&self) -> &[AttentionMarker] {
        self.index.as_deref().map_or(&[], |index| &index.attention)
    }

    pub fn marker(&self, id: &str) -> Option<&AttentionMarker> {
        let markers = self.attention();
        let index = markers.binary_search_by(|marker| marker.id.as_str().cmp(id)).ok()?;
        Some(&markers[index])
    }

    /// The first terminal named `id`, whether the scene draws it or not.
    pub fn terminal(&self, id: &str) -> Option<&BoardObject> {
        let &index = self.index.as_ref()?.terminal_indices.get(id)?;
        Some(
            self.objects
                .get(index)
                .unwrap_or_else(|| &self.undrawn[index - self.objects.len()]),
        )
    }

    pub fn drawn_terminals(&self) -> impl DoubleEndedIterator<Item = &BoardObject> {
        let indices = self
            .index
            .as_deref()
            .map_or(&[][..], |index| index.drawn_terminals.as_ref());
        indices.iter().map(|&index| &self.objects[index])
    }

    /// Every object on the board: those the scene draws, then the others.
    pub fn on_board(&self) -> impl Iterator<Item = &BoardObject> {
        self.objects.iter().chain(&self.undrawn)
    }

    /// Who asks the question `object`, what it offers, and until when, open or not: an open one's
    /// as its ask has them, and an answered, cancelled, expired or archived one's as its props do.
    pub fn asked<'a>(&'a self, object: &'a BoardObject) -> Option<Asked<'a>> {
        if object.kind != Kind::Question {
            return None;
        }
        let Some(kept) = &object.ask else {
            return self
                .asks
                .iter()
                .find(|ask| ask.id == object.id)
                .map(Asked::from);
        };
        // Only the terminal it names may label it or lend it a model, as for an open one.
        let terminal = kept.tile.as_deref().and_then(|tile| self.terminal(tile));
        Some(Asked {
            asker: kept
                .name
                .as_deref()
                .or_else(|| terminal.and_then(|terminal| terminal.title.as_deref())),
            model: terminal.and_then(|terminal| terminal.model()),
            options: &kept.options,
            expires_at: kept.expires_at.as_deref(),
            open: kept.open,
            outcome: kept.outcome.as_deref(),
        })
    }

    pub fn from_snapshot(snapshot: BoardSnapshot) -> Self {
        let BoardSnapshot {
            board,
            root,
            revision,
            closed,
            opening,
            terminal_home,
            merged,
            mut objects,
            mut attention,
            composer_receipts: _,
        } = snapshot;
        // The asks take what Needs you shows from the open questions, which keep only what they
        // draw. A closed question keeps who asked it and what it offered.
        let mut terminal_indices = HashMap::new();
        let mut waiting = Vec::new();
        for (index, object) in objects.iter_mut().enumerate() {
            if object.kind == Kind::Terminal {
                terminal_indices.entry(object.id.clone()).or_insert(index);
            }
            if let Some(ask) = object.ask.take_if(|ask| ask.open) {
                waiting.push((index, ask));
            }
        }
        waiting.sort_unstable_by(|(a, _), (b, _)| {
            let (a, b) = (&objects[*a], &objects[*b]);
            a.frame
                .y
                .total_cmp(&b.frame.y)
                .then(a.frame.x.total_cmp(&b.frame.x))
                .then_with(|| a.id.cmp(&b.id))
        });
        let asks = waiting
            .into_iter()
            .map(|(index, waiting)| {
                let object = &objects[index];
                // Only the terminal the ask names may label it or lend it a model.
                let terminal = waiting
                    .tile
                    .as_ref()
                    .and_then(|tile| terminal_indices.get(tile))
                    .map(|&index| &objects[index]);
                Ask {
                    board: board.clone(),
                    id: object.id.clone(),
                    rev: object.rev,
                    question: object.preview().unwrap_or(object.title()).to_owned(),
                    asker: waiting
                        .name
                        .or_else(|| terminal.and_then(|terminal| terminal.title.clone())),
                    model: terminal.and_then(|terminal| terminal.model().map(str::to_owned)),
                    frame: object.drawable_frame(),
                    options: waiting.options,
                    context: waiting.context,
                    ask_confidence: waiting.ask_confidence,
                    expires_at: waiting.expires_at,
                }
            })
            .collect::<Vec<_>>();
        route_arrows(&mut objects);
        let context_ids: HashSet<_> = asks
            .iter()
            .flat_map(|ask| &ask.context)
            .filter_map(|item| match item {
                AskContext::Object(id) => Some(id.as_str()),
                AskContext::Url(_) | AskContext::Path(..) => None,
            })
            .collect();
        let context_targets = if context_ids.is_empty() {
            HashMap::new()
        } else {
            objects
                .iter()
                .filter(|object| context_ids.contains(object.id.as_str()))
                .map(|object| {
                    let frame = object.drawable_frame().filter(|_| object.drawn());
                    (
                        object.id.clone(),
                        ContextTarget {
                            title: object.title.clone(),
                            frame,
                        },
                    )
                })
                .collect()
        };
        let undrawn: Vec<_> = objects.extract_if(.., |object| !object.drawn()).collect();
        objects.sort_unstable_by(
            |a, b| match (a.kind == Kind::Group, b.kind == Kind::Group) {
                (true, true) => a.id.cmp(&b.id),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) if a.z == b.z => a.id.cmp(&b.id),
                (false, false) => a.z.total_cmp(&b.z),
            },
        );
        // Rebase onto the final order. Walking backwards keeps the first match in that order.
        let mut drawn_terminals = Vec::new();
        if !terminal_indices.is_empty() {
            let indices = (0..objects.len() + undrawn.len()).rev();
            for (index, object) in indices.zip(objects.iter().chain(&undrawn).rev()) {
                if object.kind == Kind::Terminal {
                    *terminal_indices.get_mut(&object.id).unwrap() = index;
                    if index < objects.len() {
                        drawn_terminals.push(index);
                    }
                }
            }
        }
        drawn_terminals.reverse();
        attention.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        attention.dedup_by(|a, b| a.id == b.id);
        Self {
            board,
            root,
            revision,
            merged,
            opening,
            terminal_home,
            closed,
            shared_undo: false,
            epoch: 0,
            objects,
            undrawn,
            asks,
            index: (!terminal_indices.is_empty() || !context_targets.is_empty() || !attention.is_empty()).then(|| {
                Box::new(SceneIndex {
                    terminal_indices,
                    drawn_terminals: drawn_terminals.into_boxed_slice(),
                    context_targets,
                    attention,
                })
            }),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Camera {
    pub offset: [f64; 2],
    scale: f64,
    expanded_zoom: bool,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            offset: [0.0, 0.0],
            scale: 1.0,
            expanded_zoom: false,
        }
    }
}

impl Camera {
    pub const ZOOM_PRESETS: [f64; 4] = [0.10, 0.25, 0.50, 1.0];
    /// Where the zoom keys stop, as on the Mac.
    const ZOOM_LEVELS: [f64; 16] = [0.1, 0.15, 0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2., 3., 4.];

    pub fn zoom(&self) -> f64 {
        self.scale
    }

    /// The next level above the zoom, or below it, if there is one.
    pub fn next_level(&self, larger: bool) -> Option<f64> {
        let mut levels = Self::ZOOM_LEVELS.iter().copied();
        if larger { levels.find(|level| *level > self.scale + 0.005) } else { levels.rfind(|level| *level < self.scale - 0.005) }
    }

    pub fn expanded_zoom(&self) -> bool {
        self.expanded_zoom
    }

    pub fn set_expanded_zoom(&mut self, enabled: bool, anchor: [f64; 2]) {
        self.expanded_zoom = enabled;
        if !enabled && self.scale > 1.0 {
            self.zoom_to(1.0, anchor);
        }
    }


    pub fn zoom_to(&mut self, scale: f64, anchor: [f64; 2]) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let scale = scale.min(if self.expanded_zoom { 4.0 } else { 1.0 });
        if scale == self.scale {
            return;
        }
        let [x, y] = self.world(anchor);
        self.scale = scale;
        self.offset = [anchor[0] - x * scale, anchor[1] - y * scale];
    }

    pub fn fit(&mut self, bounds: Frame, viewport: Frame) {
        if viewport.w <= 0.0 || viewport.h <= 0.0 {
            return;
        }
        let inner = |extent: f64| extent - 48.0_f64.min(extent / 2.0);
        self.scale = (inner(viewport.w) / bounds.w).min(inner(viewport.h) / bounds.h).min(1.);
        self.center_on(bounds, viewport);
    }

    /// Keeps the zoom and moves the middle of `frame` to the middle of `viewport`.
    pub fn center_on(&mut self, frame: Frame, viewport: Frame) {
        self.offset = [
            viewport.x + viewport.w / 2.0 - (frame.x + frame.w / 2.0) * self.scale,
            viewport.y + viewport.h / 2.0 - (frame.y + frame.h / 2.0) * self.scale,
        ];
    }

    pub fn pan(&mut self, [x, y]: [f64; 2]) {
        self.offset[0] += x;
        self.offset[1] += y;
    }

    pub fn world(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        [
            (x - self.offset[0]) / self.scale,
            (y - self.offset[1]) / self.scale,
        ]
    }

    pub fn screen_frame(&self, frame: Frame) -> Frame {
        Frame {
            x: frame.x * self.scale + self.offset[0],
            y: frame.y * self.scale + self.offset[1],
            w: frame.w * self.scale,
            h: frame.h * self.scale,
        }
    }
}

pub(crate) fn parse_object<'de, T: Deserialize<'de>>(input: &'de [u8]) -> serde_json::Result<T> {
    let mut deserializer = serde_json::Deserializer::from_slice(input);
    let object = deserialize_object(&mut deserializer)?;
    deserializer.end()?;
    Ok(object)
}

fn deserialize_object<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct ObjectVisitor<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a JSON object")
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_map(ObjectVisitor(PhantomData))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn zoom_above_one_hundred_requires_opt_in_and_disabling_preserves_viewport_center() {
        let mut camera = Camera::default();
        assert!(!camera.expanded_zoom());
        let anchor = [352., 88.];
        camera.pan([-40., 12.]);
        let world = camera.world(anchor);
        camera.zoom_to(3., anchor);
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(camera.world(anchor), world);

        camera.set_expanded_zoom(true, anchor);
        camera.zoom_to(3., anchor);
        assert_eq!(camera.zoom(), 3.);
        camera.zoom_to(8., anchor);
        assert_eq!(camera.zoom(), 4.);
        assert_eq!(camera.world(anchor), world);

        camera.set_expanded_zoom(false, anchor);
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(camera.world(anchor), world);
        camera.zoom_to(8., anchor);
        assert_eq!(camera.zoom(), 1.);
    }

    #[test]
    fn terminal_host_keeps_an_invalid_destination_distinct_from_a_local_tile() {
        let without_host = json!({
            "id": "obj_t", "type": "terminal",
            "frame": {"x":0,"y":0,"w":640,"h":480}, "z":0, "rev":1, "props": {}
        });
        let local: BoardObject = serde_json::from_str(&without_host.to_string()).unwrap();
        assert_eq!(local.terminal_host, None);
        for (host, expected) in [(json!("user@host"), "user@host"), (json!(null), ""), (json!(1), "")] {
            let mut wire = without_host.clone();
            wire["props"]["host"] = host;
            let terminal: BoardObject = serde_json::from_str(&wire.to_string()).unwrap();
            assert_eq!(terminal.terminal_host.as_deref(), Some(expected));
        }
    }

    #[test]
    fn expiry_requires_an_rfc3339_calendar_date_clock_and_zone() {
        for valid in [
            "2999-01-01T00:00:00Z",
            "2000-02-29T23:59:59.12345678901+05:30",
            "2026-11-30T12:34:56-03:30",
        ] {
            assert!(rfc3339(valid).is_some(), "{valid}");
        }
        for invalid in [
            "",
            "tomorrow",
            "2026-01-01",
            "2026-01-01 00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2026-04-31T00:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-01-00T00:00:00Z",
            "2026-01-01T24:00:00Z",
            "2026-01-01T00:60:00Z",
            "2026-01-01T00:00:60Z",
            "2026-01-01T00:00:00.Z",
            "2026-01-01T00:00:00",
            "2026-01-01T00:00:00+24:00",
            "2026-01-01T00:00:00-03:60",
            "2026-01-01T00:00:00+0530",
            "2026-01-01T00:00:00Z\n",
            "2026-01-01T00:00:éZ",
        ] {
            assert!(rfc3339(invalid).is_none(), "{invalid:?}");
        }
        for (text, seconds) in [
            ("1970-01-01T00:00:00Z", 0),
            ("2000-02-29T23:59:59Z", 951_868_799),
            ("2000-03-01T00:00:00.9Z", 951_868_800),
            ("2026-01-01T05:30:00+05:30", 1_767_225_600),
            ("2025-12-31T20:00:00-04:00", 1_767_225_600),
            ("1900-03-01T00:00:00Z", -2_203_891_200),
        ] {
            assert_eq!(rfc3339(text), Some(seconds), "{text}");
        }
    }

    fn scene(objects: Vec<Value>) -> Scene {
        let objects: Vec<Value> = objects
            .into_iter()
            .enumerate()
            .map(|(index, mut object)| {
                object["z"] = json!(index);
                object["rev"] = json!(1);
                object
            })
            .collect();
        let reply = json!({"board": "brd_t", "root": "/r", "revision": 1, "objects": objects});
        Scene::from_snapshot(serde_json::from_str(&reply.to_string()).unwrap())
    }

    fn object(id: &str, kind: &str, frame: [f64; 4], props: Value) -> Value {
        let [x, y, w, h] = frame;
        json!({"id": id, "type": kind, "frame": {"x": x, "y": y, "w": w, "h": h}, "props": props})
    }

    #[cfg(feature = "viewer")]
    #[test]
    fn follow_files_defaults_on_and_only_json_false_disables() {
        let frame = [0., 0., 300., 200.];
        let board = scene(vec![
            object("on", "terminal", frame, json!({})),
            object("off", "terminal", frame, json!({"follow": false})),
            object("malformed", "terminal", frame, json!({"follow": "false"})),
        ]);
        assert!(board.terminal("on").unwrap().terminal_follows);
        assert!(!board.terminal("off").unwrap().terminal_follows);
        assert!(board.terminal("malformed").unwrap().terminal_follows);
    }

    #[cfg(feature = "viewer")]
    #[test]
    fn follow_files_keeps_reported_hunks_only_on_an_edit() {
        let frame = [0., 0., 300., 200.];
        let props = json!({
            "followOf":"term", "path":"main.rs", "history":"(3 locations, use object.get)",
            "lastAction":"edit",
            "lastChanges":[{"start":9,"end":11},{"start":1,"end":4},{"start":2,"end":3},{"start":0,"end":4},null],
        });
        let mut read = props.clone();
        read["lastAction"] = json!("read");
        let board = scene(vec![
            object("edit", "code", frame, props),
            object("read", "code", frame, read),
        ]);
        assert_eq!(board.object("edit").unwrap().follow_edits(), Some(&[[1, 4], [9, 11]][..]));
        assert_eq!(board.object("read").unwrap().follow_edits(), None);
    }

    #[cfg(feature = "viewer")]
    #[test]
    fn author_marks_follow_the_terminal_name_but_not_terminal_or_follow_tiles() {
        let frame = [0., 0., 300., 200.];
        let authored = |id, kind, props| {
            let mut tile = object(id, kind, frame, props);
            tile["createdBy"] = json!({"kind": "agent", "tile": "obj_terminal"});
            tile
        };
        let snapshot = |terminal| {
            let mut objects = vec![
                authored("obj_note", "note", json!({})),
                authored("obj_group", "group", json!({"members": ["obj_note"]})),
                authored("obj_follow", "code", json!({"path": "src/lib.rs", "followOf": "obj_terminal"})),
                object("obj_user", "note", frame, json!({})),
            ];
            objects.extend(terminal);
            scene(objects)
        };
        let named = snapshot(Some(authored("obj_terminal", "terminal", json!({
            "name": "  Reviewer ", "command": ["cargo", "test"], "title": "Host title"
        }))));
        for id in ["obj_note", "obj_group"] {
            assert_eq!(named.object(id).unwrap().author_name(&named), Some("Reviewer"));
        }
        for id in ["obj_terminal", "obj_follow", "obj_user"] {
            assert_eq!(named.object(id).unwrap().author_name(&named), None);
        }
        let unnamed = snapshot(Some(authored("obj_terminal", "terminal", json!({
            "name": " ", "command": ["/usr/bin/node", "--no-warnings", "/opt/bin/gemini"], "title": "Host title"
        }))));
        assert_eq!(unnamed.object("obj_note").unwrap().author_name(&unnamed), Some("gemini"));
        let removed = snapshot(None);
        assert_eq!(removed.object("obj_note").unwrap().author_name(&removed), None);
    }

    fn find<'a>(scene: &'a Scene, id: &str) -> &'a BoardObject {
        scene.objects.iter().find(|object| object.id == id).unwrap()
    }

    fn path(scene: &Scene, id: &str) -> Vec<[f64; 2]> {
        find(scene, id).arrow().unwrap().path().to_vec()
    }

    /// Two tiles side by side, 200 apart, and one below the first.
    fn tiles() -> Vec<Value> {
        vec![
            object(
                "obj_a",
                "note",
                [0., 0., 100., 80.],
                json!({"markdown": "a"}),
            ),
            object(
                "obj_b",
                "note",
                [300., 100., 100., 80.],
                json!({"markdown": "b"}),
            ),
            object(
                "obj_c",
                "note",
                [0., 300., 100., 80.],
                json!({"markdown": "c"}),
            ),
        ]
    }

    fn arrow(id: &str, frame: [f64; 4], from: Value, to: Value, extra: Value) -> Value {
        let mut props = json!({"from": from, "to": to});
        for (key, value) in extra.as_object().unwrap() {
            props[key] = value.clone();
        }
        object(id, "arrow", frame, props)
    }

    #[test]
    fn a_straight_arrow_runs_between_opposite_corners_of_its_frame_from_its_tail() {
        let mut objects = tiles();
        // From a to b, down and to the right; from b to a, up and to the left.
        objects.push(arrow(
            "obj_ab",
            [100., 40., 200., 100.],
            json!({"object": "obj_a"}),
            json!({"object": "obj_b"}),
            json!({}),
        ));
        objects.push(arrow(
            "obj_ba",
            [100., 40., 200., 100.],
            json!({"object": "obj_b"}),
            json!({"object": "obj_a"}),
            json!({}),
        ));
        // Free ends: from the bottom left to the top right.
        objects.push(arrow(
            "obj_free",
            [10., 500., 90., 60.],
            json!({"point": [10, 560]}),
            json!({"point": [100, 500]}),
            json!({"route": "straight"}),
        ));
        let scene = scene(objects);
        assert_eq!(path(&scene, "obj_ab"), [[100., 40.], [300., 140.]]);
        assert_eq!(path(&scene, "obj_ba"), [[300., 140.], [100., 40.]]);
        assert_eq!(path(&scene, "obj_free"), [[10., 560.], [100., 500.]]);
        assert_eq!(
            find(&scene, "obj_ab").arrow().unwrap().route(),
            RouteStyle::Straight
        );
    }

    #[test]
    fn an_orthogonal_arrow_jogs_halfway_and_an_avoid_arrow_where_the_hosts_search_turns() {
        let mut objects = tiles();
        // a to b faces horizontally, a gap of 200 against 20.
        objects.push(arrow(
            "obj_o",
            [100., 40., 200., 100.],
            json!({"object": "obj_a"}),
            json!({"object": "obj_b"}),
            json!({"route": "orthogonal"}),
        ));
        // An avoid route's ends are where the host places them, 6 off each tile's facing side.
        // With nothing in its way, it turns where the host's search does: in the middle of the
        // channel between obj_d, below, and obj_b.
        objects.push(arrow(
            "obj_v",
            [106., 40., 188., 100.],
            json!({"object": "obj_a"}),
            json!({"object": "obj_b"}),
            json!({"route": "avoid"}),
        ));
        // a to c faces vertically.
        objects.push(arrow(
            "obj_down",
            [30., 80., 40., 220.],
            json!({"object": "obj_a"}),
            json!({"object": "obj_c"}),
            json!({"route": "orthogonal"}),
        ));
        // a to a tile that overlaps it has no sides to jog between.
        objects.push(object("obj_d", "note", [50., 40., 100., 80.], json!({})));
        objects.push(arrow(
            "obj_near",
            [50., 40., 50., 40.],
            json!({"object": "obj_a"}),
            json!({"object": "obj_d"}),
            json!({"route": "orthogonal"}),
        ));
        // Level ends run straight.
        objects.push(arrow(
            "obj_level",
            [100., 500., 200., 0.],
            json!({"point": [100, 500]}),
            json!({"point": [300, 500]}),
            json!({"route": "orthogonal"}),
        ));
        let scene = scene(objects);
        let jog = [[100., 40.], [200., 40.], [200., 140.], [300., 140.]];
        assert_eq!(path(&scene, "obj_o"), jog);
        assert_eq!(
            path(&scene, "obj_v"),
            [[106., 40.], [225., 40.], [225., 140.], [294., 140.]]
        );
        assert_eq!(
            path(&scene, "obj_down"),
            [[30., 80.], [30., 190.], [70., 190.], [70., 300.]]
        );
        assert_eq!(path(&scene, "obj_near").len(), 2);
        assert_eq!(path(&scene, "obj_level"), [[100., 500.], [300., 500.]]);
    }

    #[test]
    fn an_avoid_arrow_ends_on_the_sides_and_ports_the_hosts_search_picks() {
        let note = |id, frame| object(id, "note", frame, json!({"markdown": id}));
        let avoid = |id, frame, from, to| {
            arrow(
                id,
                frame,
                json!({"object": from}),
                json!({"object": to}),
                json!({"route": "avoid"}),
            )
        };
        // A tile in the way of the facing sides: the host goes over it, into the top of the
        // target, not its left side. Every route here is the one easld draws, as are the bounds.
        let over = scene(vec![
            note("obj_a", [0., 0., 100., 100.]),
            note("obj_b", [300., 0., 100., 100.]),
            note("obj_c", [240., -40., 52., 200.]),
            avoid("obj_v", [106., -58., 244., 108.], "obj_a", "obj_b"),
        ]);
        assert_eq!(
            path(&over, "obj_v"),
            [
                [106., 50.],
                [170., 50.],
                [170., -58.],
                [350., -58.],
                [350., -6.]
            ]
        );
        // Two arrows that leave the same side spread along it, 20 apart around its middle.
        let spread = scene(vec![
            note("obj_a", [0., 0., 100., 100.]),
            note("obj_b", [300., 0., 100., 100.]),
            note("obj_c", [300., 200., 100., 100.]),
            avoid("obj_v1", [106., 40., 188., 10.], "obj_a", "obj_b"),
            avoid("obj_v2", [106., 60., 188., 190.], "obj_a", "obj_c"),
        ]);
        assert_eq!(
            path(&spread, "obj_v1"),
            [[106., 40.], [200., 40.], [200., 50.], [294., 50.]]
        );
        assert_eq!(
            path(&spread, "obj_v2"),
            [[106., 60.], [200., 60.], [200., 250.], [294., 250.]]
        );
        // A diagonal pair leaves by the side the board reads along: right, from the arrows
        // themselves, or down, as their group's flow says.
        let diagonal = |group: Option<Value>, frame| {
            let mut objects = vec![
                note("obj_a", [0., 0., 100., 100.]),
                note("obj_b", [200., 200., 100., 100.]),
                avoid("obj_v", frame, "obj_a", "obj_b"),
            ];
            objects.extend(
                group.map(|props| object("obj_g", "group", [-24., -56., 348., 380.], props)),
            );
            path(&scene(objects), "obj_v")
        };
        assert_eq!(
            diagonal(None, [106., 50., 88., 200.]),
            [[106., 50.], [182., 50.], [182., 250.], [194., 250.]]
        );
        let down = json!({"members": ["obj_a", "obj_b"], "flow": "down", "title": "g"});
        assert_eq!(
            diagonal(Some(down), [50., 106., 200., 88.]),
            [[50., 106.], [50., 182.], [250., 182.], [250., 194.]]
        );
    }

    #[test]
    fn an_avoid_route_never_moves_into_its_bounds_through_a_tile() {
        // A wall between two tiles. The host's first search goes over it, but its search between
        // the ports goes under it, as the wire's bounds say: so does this one.
        let wall = |frame| {
            let note = |id, frame| object(id, "note", frame, json!({"markdown": id}));
            let scene = scene(vec![
                note("obj_a", [0., -20., 40., 40.]),
                note("obj_w", [120., -30., 20., 60.]),
                note("obj_b", [300., -30., 80., 60.]),
                arrow(
                    "obj_v",
                    frame,
                    json!({"object": "obj_a"}),
                    json!({"object": "obj_b"}),
                    json!({"route": "avoid"}),
                ),
            ]);
            path(&scene, "obj_v")
        };
        let under = [
            [46., 0.],
            [80., 0.],
            [80., 48.],
            [220., 48.],
            [220., 0.],
            [294., 0.],
        ];
        assert_eq!(wall([46., 0., 248., 48.]), under);
        // Where the host routed around other arrows and passed over the wall, the route under it,
        // moved inside the bounds, would run straight through it. A search inside them goes over.
        assert_eq!(
            wall([46., -48., 248., 48.]),
            [
                [46., 0.],
                [80., 0.],
                [80., -48.],
                [220., -48.],
                [220., 0.],
                [294., 0.]
            ]
        );
        // Bounds too narrow for any way past the wall: the host's route inside them runs through
        // it, and so does this one, moved inside them.
        assert_eq!(wall([46., -10., 248., 10.]), [[46., 0.], [294., 0.]]);
        // A board whose tiles alone have more grid lines than the host searches is routed
        // orthogonally between facing sides, as the host does, through the wall.
        let mut crowded: Vec<Value> = (0..502)
            .map(|index| {
                let at = 10_000. + f64::from(index) * 40.;
                object(
                    &format!("obj_{index}"),
                    "note",
                    [at, at, 10., 10.],
                    json!({}),
                )
            })
            .collect();
        crowded.extend([
            object("obj_a", "note", [0., -20., 40., 40.], json!({})),
            object("obj_w", "note", [120., -30., 20., 60.], json!({})),
            object("obj_b", "note", [300., -30., 80., 60.], json!({})),
            arrow(
                "obj_v",
                [46., 0., 248., 0.],
                json!({"object": "obj_a"}),
                json!({"object": "obj_b"}),
                json!({"route": "avoid"}),
            ),
        ]);
        assert_eq!(path(&scene(crowded), "obj_v"), [[46., 0.], [294., 0.]]);
    }

    fn note(id: &str, frame: [f64; 4]) -> Value {
        object(id, "note", frame, json!({}))
    }

    fn avoid(id: &str, frame: [f64; 4], from: &str, to: &str) -> Value {
        arrow(
            id,
            frame,
            json!({"object": from}),
            json!({"object": to}),
            json!({"route": "avoid"}),
        )
    }

    #[test]
    fn a_board_is_searched_again_only_for_other_ends_tiles_or_groups() {
        let tile = |x| Frame { x, y: 0., w: 100., h: 100. };
        let known = avoid::Found::default();
        // How many searches the routes of an arrow from `obj_a` to `obj_b`, past `obj_c`, take.
        let route = |c: Frame, members: &[&'static str]| {
            let before = avoid::SEARCHES.get();
            let outline = |x| Target::Outline { rect: tile(x), ellipse: false };
            let objects = [Some("obj_a"), Some("obj_b")];
            let ends = [outline(0.), outline(300.)];
            let found = avoid::routes(
                &known,
                &[avoid::Avoid { id: "obj_v", ends, objects, frame: Frame { x: 106., y: -58., w: 244., h: 108. }, live: false }],
                &[avoid::Link { objects, aims: ends.map(Target::aim) }],
                &[("obj_a", tile(0.)), ("obj_b", tile(300.)), ("obj_c", c)]
                    .map(|(id, rect)| avoid::Obstacle { id, rect }),
                || {
                    vec![avoid::Region {
                        id: "obj_g",
                        frame: Frame { x: -24., y: -156., w: 448., h: 380. },
                        members: members.iter().copied().collect(),
                        flow: Some(1),
                    }]
                },
            );
            (found, avoid::SEARCHES.get() - before)
        };
        let between = Frame { x: 240., y: -40., w: 52., h: 200. };
        let (over, searches) = route(between, &["obj_a", "obj_b"]);
        assert!(searches > 0);
        assert_eq!(route(between, &["obj_b", "obj_a"]), (over.clone(), 0));
        // The tile between them moves away, or one of them leaves the group.
        let (straight, searches) = route(Frame { y: 400., ..between }, &["obj_a", "obj_b"]);
        assert!(searches > 0 && straight != over);
        assert!(route(between, &["obj_a"]).1 > 0);
        // The board seen before still is, until those of as many others as are kept push it out.
        assert_eq!(route(between, &["obj_a", "obj_b"]), (over.clone(), 0));
        for x in 0..8 {
            assert!(route(tile(500. + f64::from(x)), &[]).1 > 0);
        }
        let (again, searches) = route(between, &["obj_a", "obj_b"]);
        assert!(searches > 0 && again == over);
    }

    #[test]
    fn an_avoid_route_takes_the_ports_inside_its_bounds_where_the_hosts_route_has_them() {
        // Around the arrows before it, the host leaves t4 by its right side and enters t0 from
        // above, all inside the bounds it reports. Alone, a search leaves t4 by its bottom and
        // enters t0 from the left, far outside them: a search inside them, between the ports
        // there, finds the host's route.
        let ports = scene(vec![
            note("obj_t0", [36., -20., 80., 72.]),
            note("obj_t2", [144., 60., 60., 72.]),
            note("obj_t3", [240., 10., 50., 63.]),
            note("obj_t4", [72., 0., 100., 81.]),
            avoid("obj_v0", [18., 6., 94., 100.], "obj_t0", "obj_t4"),
            avoid("obj_v1", [94., -38., 96., 64.], "obj_t4", "obj_t0"),
            avoid("obj_v2", [210., 31.5, 24., 54.5], "obj_t2", "obj_t3"),
            avoid("obj_v5", [210., 51.5, 24., 54.5], "obj_t2", "obj_t3"),
        ]);
        assert_eq!(
            path(&ports, "obj_v1"),
            [
                [178., 26.],
                [190., 26.],
                [190., -38.],
                [94., -38.],
                [94., -26.]
            ]
        );
    }

    #[test]
    fn an_avoid_route_passes_no_tile_inside_its_bounds_that_the_hosts_route_passes_by() {
        // t3 holds the middle of t2, so a search for v4 may cross it, and alone it does, at
        // x = 137, inside the bounds. The host moved that segment off it, to x = 118, apart from
        // v1 and v3. A route inside the bounds that passes t3 is drawn instead, between the same
        // ports.
        let (t3, bounds) = ([132., 60., 10., 72.], [66., 88., 96., 61.]);
        let wall = scene(vec![
            note("obj_t1", [48., 160., 60., 90.]),
            note("obj_t2", [84., 70., 100., 36.]),
            note("obj_t3", t3),
            note("obj_t4", [168., 140., 80., 18.]),
            note("obj_t5", [216., 120., 70., 54.]),
            arrow(
                "obj_v0",
                [
                    249.05943257416948,
                    114.01035376095388,
                    0.9405674258305226,
                    15.989646239046124,
                ],
                json!({"point": [250, 130]}),
                json!({"object": "obj_t5"}),
                json!({"route": "avoid"}),
            ),
            avoid("obj_v1", [114., 149., 48., 56.], "obj_t4", "obj_t1"),
            avoid("obj_v3", [148., 96., 14., 53.], "obj_t4", "obj_t3"),
            avoid("obj_v4", bounds, "obj_t4", "obj_t2"),
        ]);
        let route = path(&wall, "obj_v4");
        assert_eq!(
            [route[0], route[route.len() - 1]],
            [[162., 149.], [78., 88.]]
        );
        let [x, y, w, h] = bounds;
        assert!(
            route
                .iter()
                .all(|&[px, py]| px >= x && px <= x + w && py >= y && py <= y + h),
            "{route:?}"
        );
        let [x, y, w, h] = t3;
        assert!(
            route.windows(2).all(|pair| {
                let ([ax, ay], [bx, by]) = (pair[0], pair[1]);
                ax.max(bx) <= x || ax.min(bx) >= x + w || ay.max(by) <= y || ay.min(by) >= y + h
            }),
            "{route:?} runs through t3"
        );
    }

    #[test]
    fn an_avoid_route_turns_before_a_stub_that_lies_in_a_tile_as_the_hosts_can() {
        // t9's middle lies in t1, so v4 may cross t1, and its stub, 18 off t4 at x = 122, lies
        // in t1, whose right edge is x = 123. Moved apart from v5, the host's route turns 10 off
        // its port, at x = 124, and passes over t1 inside the bounds. So does this one, which
        // turns before that stub rather than run through t1.
        let board = scene(vec![
            note("obj_t1", [60., 0., 63., 40.]),
            note("obj_t2", [50., 40., 45., 32.]),
            note("obj_t4", [140., 10., 36., 40.]),
            note("obj_t6", [20., 40., 18., 40.]),
            note("obj_t8", [140., 90., 36., 64.]),
            note("obj_t9", [30., 30., 63., 16.]),
            avoid("obj_v4", [51.5, -6., 82.5, 44.], "obj_t4", "obj_t9"),
            avoid("obj_v5", [71.5, 14., 62.5, 108.], "obj_t8", "obj_t9"),
        ]);
        assert_eq!(
            path(&board, "obj_v4"),
            [
                [134., 38.],
                [124., 38.],
                [124., -6.],
                [51.5, -6.],
                [51.5, 24.]
            ]
        );
        // v5 crosses t1 wherever it runs inside its bounds, as the host's route does.
        let route = path(&board, "obj_v5");
        assert_eq!(
            [route[0], route[route.len() - 1]],
            [[134., 122.], [71.5, 24.]]
        );
    }

    #[test]
    fn an_avoid_route_leaves_no_port_whose_leg_runs_through_a_tile() {
        // Alone, a search for v4 leaves t3 by its bottom and enters t0 from below, outside its
        // bounds. Inside them, t3's left port, (54, 38), lies in t4, though its stub, 12 px out at
        // x = 42, lies clear of it: a route from that port runs through t4 from its first point.
        // It leaves t3 by a port whose leg runs through no tile, and crosses none, as easld's
        // route does.
        let notes = [
            ("obj_t0", [10., 100., 36., 40.]),
            ("obj_t1", [50., 90., 18., 56.]),
            ("obj_t2", [120., 110., 72., 48.]),
            ("obj_t3", [60., 30., 72., 16.]),
            ("obj_t4", [50., 10., 27., 72.]),
        ];
        let bounds = [28., 0., 68., 94.];
        let mut objects: Vec<Value> = notes.iter().map(|&(id, frame)| note(id, frame)).collect();
        objects.extend([
            avoid("obj_v2", [28., -20., 68., 114.], "obj_t3", "obj_t0"),
            avoid("obj_v4", bounds, "obj_t3", "obj_t0"),
            avoid("obj_v5", [74., 128., 40., 0.], "obj_t2", "obj_t1"),
        ]);
        let route = path(&scene(objects), "obj_v4");
        assert_eq!(route[route.len() - 1], [28., 94.], "{route:?}");
        let [x, y, w, h] = bounds;
        assert!(
            route
                .iter()
                .all(|&[px, py]| px >= x && px <= x + w && py >= y && py <= y + h),
            "{route:?}"
        );
        for (id, [x, y, w, h]) in notes {
            assert!(
                route.windows(2).all(|pair| {
                    let ([ax, ay], [bx, by]) = (pair[0], pair[1]);
                    ax.max(bx) <= x || ax.min(bx) >= x + w || ay.max(by) <= y || ay.min(by) >= y + h
                }),
                "{route:?} runs through {id}"
            );
        }
    }

    #[test]
    fn an_avoid_route_that_turns_back_through_a_tile_is_searched_again() {
        // t3's top port, (108.5, 74), lies in t4. Alone, the search for v2 leaves it up past
        // t4's top port and turns back down into it: drawn, that is one segment from port to
        // port, through t4. It runs through t4 whether drawn so or not, so a route inside its
        // bounds is searched for, which leaves t3 by its right side, as easld's route does.
        let board = scene(vec![
            note("obj_t1", [130., 40., 36., 72.]),
            note("obj_t3", [100., 80., 63., 32.]),
            note("obj_t4", [90., 70., 27., 32.]),
            avoid("obj_v2", [108.5, 52., 70.5, 39.], "obj_t3", "obj_t4"),
        ]);
        assert_eq!(
            path(&board, "obj_v2"),
            [
                [169., 91.],
                [179., 91.],
                [179., 52.],
                [108.5, 52.],
                [108.5, 64.]
            ]
        );
    }

    #[test]
    fn an_avoid_route_that_must_cross_the_tile_of_its_port_crosses_no_other_it_can_keep_out_of() {
        let crosses = |route: &[[f64; 2]], [x, y, w, h]: [f64; 4]| {
            route.windows(2).any(|pair| {
                let ([ax, ay], [bx, by]) = (pair[0], pair[1]);
                ax.max(bx) > x && ax.min(bx) < x + w && ay.max(by) > y && ay.min(by) < y + h
            })
        };
        let within = |route: &[[f64; 2]], [x, y, w, h]: [f64; 4]| {
            route
                .iter()
                .all(|&[px, py]| px >= x && px <= x + w && py >= y && py <= y + h)
        };
        // t3 holds the middle of t7, and t0 that of t1, so v3 may cross both. It enters t7 from
        // above, through t3, which holds that port, and its stub, 18 above t7 at y = 102, lies in
        // t0 too. The host's route turns 10 above the port, at y = 104, along t0's bottom edge,
        // and so does this one, rather than run through t0 to the stub.
        let notes = [
            ("obj_t0", [80., 40., 81., 64.]),
            ("obj_t1", [40., 20., 81., 56.]),
            ("obj_t3", [130., 100., 63., 72.]),
            ("obj_t5", [110., 10., 90., 64.]),
            ("obj_t6", [60., 140., 72., 64.]),
            ("obj_t7", [130., 120., 18., 56.]),
        ];
        let mut objects: Vec<Value> = notes.iter().map(|&(id, frame)| note(id, frame)).collect();
        objects.extend([
            avoid("obj_v3", [70.5, 82., 64., 32.], "obj_t1", "obj_t7"),
            avoid("obj_v4", [90.5, 82., 53., 32.], "obj_t7", "obj_t1"),
        ]);
        let route = path(&scene(objects), "obj_v3");
        assert_eq!(
            route,
            [[70.5, 82.], [70.5, 104.], [134.5, 104.], [134.5, 114.]]
        );
        // The same upright: t0 holds v2's head port on t1, and t4 the middle of t1, so v2 may
        // cross both, but it must cross only t0. The host's route runs down at x = 84, right of
        // t4, and this one does too, rather than at x = 72, through t4.
        let notes = [
            ("obj_t0", [10., 0., 90., 40.]),
            ("obj_t1", [30., 10., 18., 48.]),
            ("obj_t3", [140., 130., 63., 56.]),
            ("obj_t4", [0., 30., 81., 32.]),
            ("obj_t5", [90., 140., 72., 32.]),
            ("obj_t6", [140., 30., 54., 48.]),
        ];
        let bounds = [54., 24., 112.25, 100.];
        let mut objects: Vec<Value> = notes.iter().map(|&(id, frame)| note(id, frame)).collect();
        objects.extend([
            avoid("obj_v1", [40.5, 68., 115.25, 56.], "obj_t4", "obj_t3"),
            avoid("obj_v2", bounds, "obj_t3", "obj_t1"),
            avoid("obj_v3", [62., 98., 125.25, 58.], "obj_t3", "obj_t5"),
            avoid("obj_v4", [54., 44., 122.75, 80.], "obj_t3", "obj_t1"),
        ]);
        let route = path(&scene(objects), "obj_v2");
        assert!(within(&route, bounds), "{route:?}");
        let crossed: Vec<&str> = notes
            .iter()
            .filter(|&&(_, frame)| crosses(&route, frame))
            .map(|&(id, _)| id)
            .collect();
        assert_eq!(crossed, ["obj_t0"], "{route:?}");
    }

    #[test]
    fn arrows_between_the_same_two_objects_draw_apart_as_on_the_host() {
        let notes = |b: [f64; 4]| {
            vec![
                object("obj_a", "note", [0., 0., 100., 100.], json!({})),
                object("obj_b", "note", b, json!({})),
            ]
        };
        let between = |id, frame, from, to, route| {
            arrow(
                id,
                frame,
                json!({"object": from}),
                json!({"object": to}),
                json!({"route": route}),
            )
        };
        // Two orthogonal arrows: each port moves 10 along its side and each jog 10 across, so one
        // jog runs past the head, which still ends at its port, 6 left of b.
        let mut objects = notes([119., 108., 100., 100.]);
        objects.push(between(
            "obj_p1",
            [99.5, 60., 13.5, 108.],
            "obj_a",
            "obj_b",
            "orthogonal",
        ));
        objects.push(between(
            "obj_p2",
            [106., 40., 13.5, 108.],
            "obj_a",
            "obj_b",
            "orthogonal",
        ));
        let orthogonal = scene(objects);
        assert_eq!(
            path(&orthogonal, "obj_p1"),
            [[106., 60.], [99.5, 60.], [99.5, 168.], [113., 168.]]
        );
        assert_eq!(
            path(&orthogonal, "obj_p2"),
            [[106., 40.], [119.5, 40.], [119.5, 148.], [113., 148.]]
        );
        // An `avoid` arrow between the same two objects counts too, as on the host's drawing
        // layer: the orthogonal one takes the same offset as beside another orthogonal arrow.
        let mut objects = notes([119., 108., 100., 100.]);
        objects.push(between(
            "obj_m1",
            [99.5, 60., 13.5, 108.],
            "obj_a",
            "obj_b",
            "orthogonal",
        ));
        objects.push(between(
            "obj_m2",
            [106., 50., 63., 52.],
            "obj_a",
            "obj_b",
            "avoid",
        ));
        let mixed = scene(objects);
        assert_eq!(
            path(&mixed, "obj_m1"),
            [[106., 60.], [99.5, 60.], [99.5, 168.], [113., 168.]]
        );
        assert_eq!(
            path(&mixed, "obj_m2"),
            [[106., 50.], [169., 50.], [169., 102.]]
        );
        // Straight ones each way are each 10 left of their own way, so they run apart.
        let mut objects = notes([300., 40., 100., 100.]);
        let (upper, lower) = (60.087720993173654, 79.91227900682634);
        objects.push(between(
            "obj_s1",
            [106., lower, 188., 0.],
            "obj_a",
            "obj_b",
            "straight",
        ));
        objects.push(between(
            "obj_s2",
            [106., upper, 188., 0.],
            "obj_b",
            "obj_a",
            "straight",
        ));
        let straight = scene(objects);
        let near = |a: Vec<[f64; 2]>, b: [[f64; 2]; 2]| {
            a.len() == 2
                && a.iter()
                    .zip(b)
                    .all(|(a, b)| (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9)
        };
        assert!(near(
            path(&straight, "obj_s1"),
            [[106., lower], [294., lower]]
        ));
        assert!(near(
            path(&straight, "obj_s2"),
            [[294., upper], [106., upper]]
        ));
    }

    #[test]
    fn an_arrows_ends_are_where_its_bindings_put_them_not_where_its_bounds_suggest() {
        let objects = vec![
            // A tall code tile whose line 1 is at y = 84: under its title and header, and half a
            // row down. Its line 3 is two rows further.
            object(
                "obj_code",
                "code",
                [200., 20., 300., 400.],
                json!({"path": "a.rs"}),
            ),
            object(
                "obj_box",
                "shape",
                [0., 300., 200., 100.],
                json!({"kind": "rect"}),
            ),
            object(
                "obj_tile",
                "note",
                [0., 100., 100., 60.],
                json!({"markdown": "t"}),
            ),
            object(
                "obj_far",
                "note",
                [600., 300., 100., 60.],
                json!({"markdown": "f"}),
            ),
            // From a free point up to line 1, on the code tile's left edge, though the tile's
            // middle is below the point.
            arrow(
                "obj_line",
                [80., 84., 114., 66.],
                json!({"point": [80, 150]}),
                json!({"object": "obj_code", "lines": {"start": 1, "end": 1}}),
                json!({}),
            ),
            // From line 3 on the right edge across to a tile, jogging halfway.
            arrow(
                "obj_call",
                [506., 116., 88., 214.],
                json!({"object": "obj_code", "lines": {"start": 3, "end": 4}}),
                json!({"object": "obj_far"}),
                json!({"route": "orthogonal"}),
            ),
            // From a free point right of a rectangle's middle out of its right side, and from the
            // rectangle out of its left side to a point left of its middle.
            arrow(
                "obj_out",
                [150., 350., 56., 0.],
                json!({"point": [150, 350]}),
                json!({"object": "obj_box"}),
                json!({}),
            ),
            arrow(
                "obj_in",
                [-6., 350., 56., 0.],
                json!({"object": "obj_box"}),
                json!({"point": [50, 350]}),
                json!({}),
            ),
            // An avoid arrow whose detour takes its bounds well below both of its ends.
            arrow(
                "obj_avoid",
                [106., 130., 124., 83.],
                json!({"object": "obj_tile"}),
                json!({"point": [230, 145]}),
                json!({"route": "avoid"}),
            ),
        ];
        let scene = scene(objects);
        assert_eq!(path(&scene, "obj_line"), [[80., 150.], [194., 84.]]);
        assert_eq!(
            path(&scene, "obj_call"),
            [[506., 116.], [550., 116.], [550., 330.], [594., 330.]]
        );
        #[cfg(feature = "viewer")]
        {
            let arrow = scene.object("obj_call").unwrap().arrow().unwrap();
            let path = arrow.with_code_anchors(|id, line| {
                (id == "obj_code" && line == 3.).then_some(100.)
            });
            assert_eq!(
                path.as_deref(),
                Some([[506., 100.], [550., 100.], [550., 330.], [594., 330.]].as_slice())
            );
        }
        assert_eq!(path(&scene, "obj_out"), [[150., 350.], [206., 350.]]);
        assert_eq!(path(&scene, "obj_in"), [[-6., 350.], [50., 350.]]);
        assert_eq!(path(&scene, "obj_avoid"), [[106., 145.], [230., 145.]]);
    }

    #[test]
    fn an_arrow_bound_to_an_archived_or_gone_object_draws_nothing_as_on_the_host() {
        let objects = vec![
            object(
                "obj_q",
                "question",
                [0., 0., 200., 100.],
                json!({"question": "Ship?", "status": "answered", "archived": true}),
            ),
            object(
                "obj_open",
                "question",
                [0., 200., 200., 100.],
                json!({"question": "Now?",
                    "context": [{"object": "obj_hidden"}, {"object": "obj_shown"}]}),
            ),
            object(
                "obj_n",
                "note",
                [500., 0., 200., 100.],
                json!({"markdown": "n"}),
            ),
            arrow(
                "obj_hidden",
                [206., 50., 288., 0.],
                json!({"object": "obj_q"}),
                json!({"object": "obj_n"}),
                json!({"label": "answers"}),
            ),
            arrow(
                "obj_gone",
                [206., 50., 288., 0.],
                json!({"object": "obj_n"}),
                json!({"object": "obj_missing"}),
                json!({}),
            ),
            arrow(
                "obj_shown",
                [206., 250., 288., 0.],
                json!({"object": "obj_open"}),
                json!({"point": [494, 250]}),
                json!({}),
            ),
        ];
        let scene = scene(objects);
        let ids: Vec<_> = scene
            .objects
            .iter()
            .map(|object| object.id.as_str())
            .collect();
        assert_eq!(ids, ["obj_open", "obj_n", "obj_shown"]);
        // Needs you still names the hidden arrow, but cannot take the camera to it.
        assert_eq!(
            scene.ask_context_target("obj_hidden"),
            Some(("obj_hidden", None))
        );
        assert!(scene.ask_context_target("obj_shown").unwrap().1.is_some());
    }

    #[test]
    fn a_route_stays_inside_its_frame_and_an_arrow_with_an_end_it_cannot_place_is_left_out() {
        let mut objects = tiles();
        let frames = [
            [-50., -20., 0., 0.],
            [10., 10., 0., 40.],
            [10., 10., 40., 0.],
            [1e30, -1e30, 1e6, 1e6],
            [-300., 20., 120., 60.],
        ];
        for (index, frame) in frames.into_iter().enumerate() {
            for (kind, route) in ["straight", "orthogonal", "avoid"].into_iter().enumerate() {
                // Ends that disagree with the frame, then ends bound to nothing or malformed.
                let ends = [
                    (json!({"object": "obj_a"}), json!({"object": "obj_b"})),
                    (json!({"point": [1e9, -1e9]}), json!({"object": "obj_c"})),
                    (json!({"object": "obj_missing"}), json!({"point": [0, 0]})),
                    (json!({}), json!(7)),
                ];
                for (end, (from, to)) in ends.into_iter().enumerate() {
                    objects.push(arrow(
                        &format!("obj_r{index}_{kind}_{end}"),
                        frame,
                        from,
                        to,
                        json!({"route": route}),
                    ));
                }
            }
        }
        let scene = scene(objects);
        let tiles: Vec<Frame> = scene
            .objects
            .iter()
            .filter(|object| object.arrow().is_none())
            .map(|tile| tile.frame)
            .collect();
        // Whether an orthogonal route runs through the inside of a tile.
        let through_a_tile = |points: &[[f64; 2]]| {
            points.windows(2).any(|pair| {
                let ([ax, ay], [bx, by]) = (pair[0], pair[1]);
                tiles.iter().any(|tile| {
                    ax.max(bx) > tile.x
                        && ax.min(bx) < tile.x + tile.w
                        && ay.max(by) > tile.y
                        && ay.min(by) < tile.y + tile.h
                })
            })
        };
        let mut checked = 0;
        for object in &scene.objects {
            let Some(arrow) = object.arrow() else {
                continue;
            };
            assert!(
                object.id.ends_with("_0") || object.id.ends_with("_1"),
                "{} has an end it cannot place",
                object.id
            );
            let [x, y, w, h] = [
                object.frame.x,
                object.frame.y,
                object.frame.w,
                object.frame.h,
            ];
            let points = arrow.path();
            let inside = points
                .iter()
                .all(|[px, py]| (x..=x + w).contains(px) && (y..=y + h).contains(py));
            if arrow.route() == RouteStyle::Avoid && !inside {
                // Moved inside a frame that disagrees with its ends, an `avoid` route would run
                // through a tile. It stays where the search put it, clear of every tile.
                assert!(!through_a_tile(points), "{}: {points:?}", object.id);
            } else {
                assert!((2..=4).contains(&points.len()), "{}: {points:?}", object.id);
                assert!(
                    inside,
                    "{}: {points:?} is outside {:?}",
                    object.id, object.frame
                );
            }
            checked += 1;
        }
        assert_eq!(checked, 5 * 3 * 2);
    }

    #[test]
    fn an_arrows_caption_is_its_label_then_its_relation_and_an_empty_label_shows_none() {
        let from = || json!({"point": [0, 0]});
        let to = || json!({"point": [50, 50]});
        let caption = |extra: Value| -> Option<String> {
            let scene = scene(vec![arrow(
                "obj_x",
                [0., 0., 50., 50.],
                from(),
                to(),
                extra,
            )]);
            find(&scene, "obj_x")
                .arrow()
                .unwrap()
                .caption()
                .map(str::to_owned)
        };
        assert_eq!(caption(json!({"label": "reads"})).as_deref(), Some("reads"));
        assert_eq!(
            caption(json!({"label": "reads", "relation": "calls"})).as_deref(),
            Some("reads")
        );
        assert_eq!(
            caption(json!({"relation": "calls"})).as_deref(),
            Some("calls")
        );
        assert_eq!(caption(json!({"label": "", "relation": "calls"})), None);
        assert_eq!(caption(json!({})), None);
        // One line, cut to a bounded length; a malformed label falls back to the relation.
        let long = format!("first line\nsecond\n{}", "x".repeat(1000));
        assert_eq!(
            caption(json!({"label": long})).as_deref(),
            Some("first line")
        );
        let wide = caption(json!({"label": "y".repeat(1000)})).unwrap();
        assert_eq!(wide.chars().count(), BODY_COLUMNS);
        assert_eq!(
            caption(json!({"label": {"text": "?"}, "relation": "calls"})).as_deref(),
            Some("calls")
        );
    }

    #[test]
    fn shapes_decode_their_kind_fill_and_text_and_accept_unknown_kinds() {
        let shape = |props: Value| {
            let scene = scene(vec![object("obj_s", "shape", [0., 0., 80., 40.], props)]);
            let shape = find(&scene, "obj_s").shape().unwrap();
            (shape.kind, shape.fill, shape.text.len(), shape.text_size)
        };
        use {Fill::*, ShapeKind::*};
        assert_eq!(shape(json!({"kind": "rect"})), (Rect, None, 0, 1.));
        assert_eq!(
            shape(json!({"kind": "ellipse", "fill": "solid", "text": "a\n\nb"})),
            (Ellipse, Solid, 2, 1.)
        );
        assert_eq!(
            shape(json!({"kind": "text", "text": "hi", "textSize": 2.5, "fill": "semi"})),
            (Text, Semi, 1, 2.5)
        );
        // A kind this viewer does not know, a fill it does not know, and a text size out of
        // range or malformed do not fail the snapshot.
        assert_eq!(
            shape(json!({"kind": "diamond", "fill": "dots"})),
            (Unknown, None, 0, 1.)
        );
        assert_eq!(shape(json!({"kind": "text", "textSize": 1000})).3, 8.);
        assert_eq!(shape(json!({"kind": "text", "textSize": 0})).3, 0.25);
        assert_eq!(
            shape(json!({"kind": "text", "textSize": "big", "text": 4})).3,
            1.
        );
        let many = "line\n".repeat(1000);
        assert_eq!(shape(json!({"kind": "rect", "text": many})).2, BODY_LINES);
    }

    #[test]
    fn a_page_from_a_file_goes_by_the_file_until_it_names_itself() {
        let title = |props: Value| {
            let page: BoardObject = serde_json::from_str(&json!({
                "id": "obj_page", "type": "browser", "rev": 1, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 100, "h": 100}, "props": props
            }).to_string()).unwrap();
            page.title().to_owned()
        };
        assert_eq!(title(json!({"url": "file:///work/Q3%20report.pdf#page=2"})), "Q3 report.pdf");
        assert_eq!(title(json!({"url": "file:///work/index.html", "pageTitle": "Home"})), "Home");
        assert_eq!(title(json!({"url": "https://example.test/a.pdf"})), "Browser");
    }

    #[test]
    fn a_note_without_a_title_is_called_by_the_words_of_its_first_line() {
        let title = |markdown: &str| {
            let note: BoardObject = serde_json::from_str(&json!({
                "id": "obj_note", "type": "note", "rev": 1, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 100, "h": 100}, "props": {"markdown": markdown}
            }).to_string()).unwrap();
            note.title().to_owned()
        };
        for (markdown, called) in [
            ("\n\n## Release **0.2**\n\nText", "Release 0.2"),
            ("- [ ] Ask `Mia` about [the sale](https://a.b/c_d)", "Ask Mia about the sale"),
            ("Keep snake_case and 2 * 3, _not_ *this*", "Keep snake_case and 2 * 3, not this"),
            ("---\n\nAfter a rule", "After a rule"),
            ("```rs file=a.rs#L1\n```\n\nThe cart", "The cart"),
            ("", "Note"),
        ] {
            assert_eq!(title(markdown), called);
        }
    }

    #[test]
    fn shape_and_arrow_colors_read_mac_names_hex_and_legacy_default_ink() {
        use DrawingColor::*;
        for (wire, expected) in [
            (Value::Null, Default),
            (json!("black"), Default),
            (json!("not a color"), Default),
            (json!("#123"), Default),
            (json!(123456), Default),
            (json!("grey"), Grey),
            (json!("blue"), Blue),
            (json!("green"), Green),
            (json!("orange"), Orange),
            (json!("red"), Red),
            (json!("violet"), Violet),
            (json!("#Ab10cd"), Hex(0xab10cd)),
            (json!("123456"), Hex(0x123456)),
        ] {
            let board = scene(vec![
                object("obj_s", "shape", [0., 0., 80., 40.], json!({"kind": "rect", "color": wire})),
                object("obj_a", "arrow", [0., 0., 80., 40.], json!({
                    "from": {"point": [0, 0]}, "to": {"point": [80, 40]}, "color": wire
                })),
            ]);
            assert_eq!(find(&board, "obj_s").shape().unwrap().color, expected);
            assert_eq!(find(&board, "obj_a").arrow().unwrap().color, expected);
        }
    }

    #[test]
    fn an_ink_stroke_is_thinned_to_a_bounded_number_of_points_that_keeps_its_ends_and_peaks() {
        let stroke = |points: Value| -> Vec<[f32; 2]> {
            let scene = scene(vec![object(
                "obj_i",
                "shape",
                [0., 0., 100., 100.],
                json!({"kind": "ink", "points": points}),
            )]);
            find(&scene, "obj_i").shape().unwrap().ink.points().to_vec()
        };
        let short = stroke(json!([[0, 0, 0.5], [1, 2], [3, 4, 0.1, "extra"]]));
        assert_eq!(short, [[0., 0.], [1., 2.], [3., 4.]]);
        assert_eq!(stroke(json!([[4, 4]])), [[4., 4.]]);
        for count in [INK_POINTS, INK_POINTS + 1, 1000, 10_000, 12_345] {
            let points: Vec<_> = (0..count).map(|n| json!([n, n * 2])).collect();
            let kept = stroke(Value::Array(points));
            assert_eq!(kept.len(), count.min(INK_POINTS), "{count}");
            assert_eq!(kept[0], [0., 0.]);
            assert_eq!(
                *kept.last().unwrap(),
                [(count - 1) as f32, ((count - 1) * 2) as f32]
            );
            assert!(
                kept.windows(2).all(|pair| pair[0][0] < pair[1][0]),
                "{count}: out of order"
            );
        }
        // A peak one point wide on a flat stroke stays, however long the stroke.
        for (count, at) in [
            (INK_POINTS, 121),
            (INK_POINTS + 1, 121),
            (1000, 3),
            (30_000, 12_345),
            (30_000, 29_998),
        ] {
            let points: Vec<_> = (0..count)
                .map(|n| json!([n, if n == at { 20 } else { 0 }]))
                .collect();
            let kept = stroke(Value::Array(points));
            assert!(kept.len() <= INK_POINTS, "{count}: {}", kept.len());
            assert!(
                kept.contains(&[at as f32, 20.]),
                "{count}: the peak at {at} is gone"
            );
            assert_eq!(
                [kept[0], *kept.last().unwrap()],
                [[0., 0.], [(count - 1) as f32, 0.]]
            );
            assert!(kept.windows(2).all(|pair| pair[0][0] < pair[1][0]));
        }
        // A point that is not a pair of finite numbers is skipped, a malformed stroke is none,
        // and only an ink shape keeps points.
        assert_eq!(stroke(json!([[0, 0], [1], [2, "x"], [3, 3]])).len(), 0);
        assert_eq!(
            stroke(json!([[0, 0], [1e39, 0], [3, 3]])),
            [[0., 0.], [3., 3.]]
        );
        assert!(stroke(json!("scribble")).is_empty());
        let scene = scene(vec![object(
            "obj_r",
            "shape",
            [0., 0., 9., 9.],
            json!({"kind": "rect", "points": [[0, 0], [1, 1]]}),
        )]);
        assert!(
            find(&scene, "obj_r")
                .shape()
                .unwrap()
                .ink
                .points()
                .is_empty()
        );
    }

    #[test]
    fn an_ink_stroke_is_drawn_through_the_points_a_screen_pixel_needs_at_each_zoom() {
        // A 129-point scribble across a 38 x 29 frame, its points under a third of a pixel apart.
        let points: Vec<[f32; 2]> = (0..129)
            .map(|n| {
                let n = n as f32;
                [n * 36. / 128., 14. + 11. * (n * 0.09 + 3.).sin()]
            })
            .collect();
        let stroke = Stroke::new(points.clone());
        for zoom in [1., 0.75, 0.5, 0.3, 0.25, 0.1, 0.004] {
            let drawn = stroke.drawn(zoom);
            let scale = zoom as f32;
            let on_screen = |[x, y]: [f32; 2]| [x * scale, y * scale];
            assert_eq!(
                [drawn[0], drawn[drawn.len() - 1]],
                [points[0], points[128]],
                "{zoom}"
            );
            // Every point of the stroke stays within a quarter of a pixel of the line drawn.
            for &point in &points {
                let off_line = drawn
                    .windows(2)
                    .map(|pair| off(on_screen(pair[0]), on_screen(point), on_screen(pair[1])))
                    .fold(f64::INFINITY, f64::min);
                assert!(
                    off_line <= 0.25 + 1e-6,
                    "{zoom}: {point:?} is {off_line} px off"
                );
            }
            assert!(drawn.len() < 64, "{zoom}: {} points", drawn.len());
            // A pan, or another zoom in the same half, draws the very same points.
            assert!(Arc::ptr_eq(&drawn, &stroke.drawn(zoom)));
        }
        assert!(Arc::ptr_eq(&stroke.drawn(0.6), &stroke.drawn(0.9)));
        assert!(stroke.drawn(1.).len() > stroke.drawn(0.25).len());
        // A stroke is a dot where every point is within half a screen pixel of its first.
        let near = Stroke::new(vec![[1., 1.], [1.2, 1.1]]);
        assert_eq!(near.dot(1.), Some([1., 1.]));
        let apart = Stroke::new(vec![[0., 0.], [1., 0.]]);
        assert_eq!(apart.dot(1.), None);
        assert_eq!(apart.dot(0.4), Some([0., 0.]));
        assert_eq!(Stroke::new(vec![[4., 4.]]).dot(1.), Some([4., 4.]));
        assert_eq!(Stroke::default().dot(1.), None);
        assert!(Stroke::default().drawn(1.).is_empty());
    }

    #[test]
    fn a_tiles_body_keeps_bounded_lines_by_kind() {
        let body = |kind: &str, props: Value| {
            let scene = scene(vec![object("obj_t", kind, [0., 0., 300., 200.], props)]);
            find(&scene, "obj_t").body().map(|body| {
                (
                    body.font,
                    body.lines
                        .iter()
                        .map(|line| line.to_string())
                        .collect::<Vec<_>>(),
                    body.hint.as_deref().map(str::to_owned),
                )
            })
        };
        use BodyFont::*;
        // A note reads as plain text: marks, fences, rules, and blank lines are dropped, but not where code is from.
        let note = "# Title\n\n> quoted\n```ts file=a.ts\nlet x;\n```\n---\n* item\n";
        assert_eq!(
            body("note", json!({"markdown": note})),
            Some((
                Prose,
                ["Title", "quoted", "ts file=a.ts", "let x;", "* item"]
                    .map(String::from)
                    .to_vec(),
                None
            ))
        );
        // Fenced code stays as written, and only real heading and quote marks go: `#42` is not a
        // heading, nor are seven marks, nor a line indented four columns.
        let marked = "```c\n#include <stdio.h>\n  int x; // ---\n```\n#42 is an issue\n\
            ####### seven\n## Heading ##\n# Title#\n> > nested\n# \n~~~\n```inside tildes\n~~~\n\
            \x20   # indented\n````md\n```\nstill fenced\n````\nafter";
        assert_eq!(
            body("note", json!({"markdown": marked})).unwrap().1,
            [
                "#include <stdio.h>",
                "  int x; // ---",
                "#42 is an issue",
                "####### seven",
                "Heading",
                "Title#",
                "nested",
                "```inside tildes",
                "# indented",
                "```",
                "still fenced",
                "after",
            ]
        );
        // Quote marks come off before a fence is read, so a quote's fenced code stays as written,
        // and the quote's end closes it. Fenced code keeps its blank lines, as written.
        let quoted = "> Before\n> ```rust\n> # not a heading\n>\n>     indented\n> ```\n\
            > # Heading\n\n```\nA\n\nB\n```\n\n> ~~~\n> code\n# Out";
        assert_eq!(
            body("note", json!({"markdown": quoted})).unwrap().1,
            [
                "Before",
                "# not a heading",
                "",
                "    indented",
                "Heading",
                "A",
                "",
                "B",
                "code",
                "Out",
            ]
        );
        // A tab after a quote mark reaches column 4, and the mark takes its first column, as it
        // would a space: the fence is indented 2 columns, not 4, so it is a fence, as the same
        // fence after a space is. Its lines lose those 2 columns of indentation, which the other
        // fence does not have. A tab that leaves 4 or more makes indented code, and so do 4
        // spaces before a second mark.
        for (open, close, deeper) in [
            (">\t```rust", ">\t```", "# deeper"),
            ("> ```rust", "> ```", "  # deeper"),
        ] {
            let fenced = format!("{open}\n> # code\n>\n>\t# deeper\n> # second\n{close}\n# Out");
            assert_eq!(
                body("note", json!({"markdown": fenced})).unwrap().1,
                ["# code", "", deeper, "# second", "Out"],
                "{open:?}"
            );
        }
        let indented = ">\t\tfoo\n>     > # literal\n  ```\n  a\n    b\nc\n  ```";
        assert_eq!(
            body("note", json!({"markdown": indented})).unwrap().1,
            ["foo", "> # literal", "a", "  b", "c"]
        );
        // A note a line longer and a character wider than a body is cut to BODY_LINES of
        // BODY_COLUMNS characters, not bytes. Its preview keeps the Markdown whole.
        let long = format!("{}\n", "é".repeat(BODY_COLUMNS + 1)).repeat(BODY_LINES + 1);
        let (_, lines, _) = body("note", json!({"markdown": long})).unwrap();
        assert_eq!(lines.len(), BODY_LINES);
        assert!(
            lines
                .iter()
                .all(|line| line.chars().count() == BODY_COLUMNS)
        );
        let whole = scene(vec![object(
            "obj_long",
            "note",
            [0., 0., 300., 200.],
            json!({"markdown": long}),
        )]);
        assert_eq!(find(&whole, "obj_long").preview(), Some(long.as_str()));
        // A thematic break is three or more of one of `-`, `_` and `*`: `===` and `-_*` are text.
        // A line of only `=` or only `-` under a paragraph's line, in its quotes and list item,
        // makes it a heading, and shows nothing; under a list item's line it cannot reach, it is
        // text.
        let lines = |markdown: &str| body("note", json!({ "markdown": markdown })).unwrap().1;
        assert_eq!(lines("==="), ["==="]);
        assert_eq!(lines("-_*"), ["-_*"]);
        assert_eq!(lines("--- x"), ["--- x"]);
        assert_eq!(lines("a\n\n* * *\n_ _ _\n- - -\n\nb"), ["a", "b"]);
        assert_eq!(lines("Title\n===\nbody"), ["Title", "body"]);
        assert_eq!(lines("Title\n---\nnext"), ["Title", "next"]);
        assert_eq!(lines("=\n="), ["="]);
        assert_eq!(lines("- a\n==="), ["- a", "==="]);
        assert_eq!(lines("- a\n  ---"), ["- a"]);
        assert_eq!(lines("> a\n==="), ["a", "==="]);
        assert_eq!(lines("> a\n> ==="), ["a"]);
        assert_eq!(lines("a\n    ==="), ["a", "==="]);
        // Only spaces and tabs may follow a closing fence: after a no-break space it is code, and
        // so is the line after it. Fenced lines keep their trailing spaces; a no-break space is
        // not a heading's space either.
        assert_eq!(
            lines("```\ncode\n```\u{a0}\n# still code\n```"),
            ["code", "```\u{a0}", "# still code"]
        );
        assert_eq!(lines("```\ncode  \n```  \t\n# head"), ["code  ", "head"]);
        assert_eq!(lines("\u{a0}# x\n#\u{a0}y"), ["\u{a0}# x", "#\u{a0}y"]);
        // Nothing to show, or nothing to say about the kind, leaves the body out.
        assert_eq!(body("note", json!({"markdown": "  \n```\n"})), None);
        assert_eq!(body("note", json!({"markdown": "```\n\n\n```"})), None);
        for kind in ["html", "group", "video", "future"] {
            assert_eq!(
                body(kind, json!({"title": "t", "path": "p.mp4", "members": []})),
                None
            );
        }
        // A terminal shows its command and where it runs, in monospace.
        assert_eq!(
            body(
                "terminal",
                json!({"command": ["cargo", "test"], "cwd": "/w"})
            ),
            Some((Mono, vec!["$ cargo test".into(), "/w".into()], None))
        );
        // A code tile shows what the wire has of it: symbol, range, caption, and ref.
        assert_eq!(
            body(
                "code",
                json!({"path": "a.rs", "symbol": "fn a()", "range": {"start": 3, "end": 9},
                    "caption": "why", "ref": "feat/x"})
            ),
            Some((
                Mono,
                ["fn a()", "lines 3-9", "why", "@ feat/x"]
                    .map(String::from)
                    .to_vec(),
                None
            ))
        );
        assert_eq!(
            body(
                "code",
                json!({"path": "a.rs", "range": {"start": 7, "end": 7}})
            )
            .unwrap()
            .1,
            ["line 7"]
        );
        for range in [
            json!({"start": 0, "end": 4}),
            json!({"start": 9, "end": 3}),
            json!("3-9"),
        ] {
            assert_eq!(body("code", json!({"path": "a.rs", "range": range})), None);
        }
        // A changes tile shows what it compares and its paths, up to a bound.
        let paths: Vec<String> = (0..1000).map(|n| format!("src/file{n}.rs")).collect();
        let (font, lines, _) = body(
            "changes",
            json!({"base": "main", "head": "feat", "paths": paths}),
        )
        .unwrap();
        assert_eq!(font, Mono);
        assert_eq!(lines.len(), BODY_LINES);
        assert_eq!(
            (lines[0].as_str(), lines[1].as_str()),
            ("main...feat", "src/file0.rs")
        );
        assert_eq!(body("changes", json!({})).unwrap().1, ["vs HEAD"]);
        assert_eq!(
            body("changes", json!({"head": "feat"})).unwrap().1,
            ["merge-base...feat"]
        );
        // A branch is the worktree that has it checked out, uncommitted work and all, not only
        // its commits: it is named against its base, without a commit range.
        assert_eq!(
            body("changes", json!({"base": "HEAD", "ref": "topic"}))
                .unwrap()
                .1,
            ["topic vs HEAD"]
        );
        assert_eq!(
            body("changes", json!({"ref": "wip"})).unwrap().1,
            ["wip vs merge-base"]
        );
        assert_eq!(
            body(
                "changes",
                json!({"base": "main", "head": "feat", "ref": "wip"})
            )
            .unwrap()
            .1,
            ["main...feat"]
        );
        assert_eq!(
            body("browser", json!({"url": "https://example.test/"}))
                .unwrap()
                .1,
            ["https://example.test/"]
        );
        assert_eq!(
            body("diagram", json!({"symbol": "run", "path": "a.rs"}))
                .unwrap()
                .1,
            ["run", "a.rs"]
        );
    }

    #[test]
    fn a_fence_in_a_list_item_counts_its_indentation_from_the_items_text() {
        let lines = |markdown: &str| -> Vec<String> {
            let scene = scene(vec![object(
                "obj_t",
                "note",
                [0., 0., 300., 200.],
                json!({ "markdown": markdown }),
            )]);
            find(&scene, "obj_t")
                .body()
                .map(|body| body.lines.iter().map(|line| line.to_string()).collect())
                .unwrap_or_default()
        };
        // A closing fence 2 columns into the item's text closes it, and the heading after it is
        // one, as CommonMark reads them.
        assert_eq!(
            lines("- abc\n  ```\n  code\n    ```\n  # after"),
            ["- abc", "code", "after"]
        );
        // 4 columns into the item's text, the run is code, and the fence stays open.
        assert_eq!(
            lines("- abc\n  ```\n  code\n      ```\n  # still"),
            ["- abc", "code", "    ```", "# still"]
        );
        // A fence opens 0 to 3 columns into the item's text, and its lines lose as many of the
        // columns past it; 4 columns in, the run goes on the item's paragraph.
        for pad in 0..4 {
            let space = " ".repeat(2 + pad);
            assert_eq!(
                lines(&format!(
                    "- abc\n{space}```\n{space}  code\n{space}```\n# out"
                )),
                ["- abc", "  code", "out"],
                "{pad}"
            );
        }
        assert_eq!(lines("- abc\n      ```\n      x"), ["- abc", "```", "x"]);
        // A line short of the item's text ends the item, and the fence in it; a blank one does
        // not.
        assert_eq!(
            lines("- abc\n  ```\n  code\n# out"),
            ["- abc", "code", "out"]
        );
        assert_eq!(
            lines("- abc\n  ```\n  a\n\n  b\n  ```\n# out"),
            ["- abc", "a", "", "b", "out"]
        );
        // In a nested item, and in a quote, the same.
        assert_eq!(
            lines("- a\n  - b\n    ```\n    x\n      ```\n    # y"),
            ["- a", "- b", "x", "y"]
        );
        assert_eq!(
            lines("> - abc\n>   ```\n>   # code\n>     ```\n>   # after"),
            ["- abc", "# code", "after"]
        );
        assert_eq!(
            lines("> - abc\n>   ~~~\n>   x\n> # out"),
            ["- abc", "x", "out"]
        );
    }

    #[test]
    fn containers_come_off_a_line_in_the_order_they_nest_before_it_is_read() {
        let lines = |markdown: &str| -> Vec<String> {
            let scene = scene(vec![object(
                "obj_t",
                "note",
                [0., 0., 300., 200.],
                json!({ "markdown": markdown }),
            )]);
            find(&scene, "obj_t")
                .body()
                .map(|body| body.lines.iter().map(|line| line.to_string()).collect())
                .unwrap_or_default()
        };
        // Whether they open on the same line or not: a list item that opens a fence, a quote in a
        // list item, a list item in a quote, and deeper. Each fence's lines are kept as written,
        // and each closing fence and heading is read inside its own containers, as CommonMark
        // reads them.
        assert_eq!(
            lines("- ```\n  # raw\n  ```\n  # after"),
            ["# raw", "after"]
        );
        assert_eq!(
            lines("- first\n  - second\n    > ```\n    > # raw\n    > ```\n    # after"),
            ["- first", "- second", "# raw", "after"]
        );
        assert_eq!(
            lines("> - > ```\n>   > # raw\n>   > ```\n>   # after"),
            ["# raw", "after"]
        );
        assert_eq!(
            lines("1. > ~~~\n   > # raw\n   > ~~~\n   # after"),
            ["# raw", "after"]
        );
        assert_eq!(
            lines("> 1. ```\n>    # raw\n>    ```\n> # out"),
            ["# raw", "out"]
        );
        assert_eq!(
            lines("> -\tcode\n>    ```\n>    # raw\n>    ```\n>    # after"),
            ["-\tcode", "# raw", "after"]
        );
        assert_eq!(
            lines("- > quoted\n  > # heading\n- # Title"),
            ["quoted", "heading", "Title"]
        );
        // A line short of its containers' marks goes on the paragraph in them, if it can.
        assert_eq!(lines("> - a\nb\n# c"), ["- a", "b", "c"]);
    }

    #[test]
    fn a_container_that_ends_takes_its_paragraph_and_its_empty_item_with_it() {
        let lines = |markdown: &str| -> Vec<String> {
            let scene = scene(vec![object(
                "obj_t",
                "note",
                [0., 0., 300., 200.],
                json!({ "markdown": markdown }),
            )]);
            find(&scene, "obj_t")
                .body()
                .map(|body| body.lines.iter().map(|line| line.to_string()).collect())
                .unwrap_or_default()
        };
        // A line short of a container's marks that opens a list item ends the container and the
        // paragraph in it, so it opens one that could not start under a paragraph too, as
        // CommonMark reads it, and the fence in that item is one.
        assert_eq!(
            lines("> a\n2. ```\n   # raw\n   ```\n   # after"),
            ["a", "# raw", "after"]
        );
        assert_eq!(
            lines("- a\n2. ```\n   # raw\n   ```\n   # after"),
            ["- a", "# raw", "after"]
        );
        assert_eq!(lines("> a\n-\n  # b"), ["a", "-", "b"]);
        // A list item that holds nothing yet ends at a blank line, so a line indented four
        // columns after it is code; one that holds something goes on past it.
        assert_eq!(lines("-\n\n    # raw"), ["-", "# raw"]);
        assert_eq!(lines("- a\n\n    # b"), ["- a", "b"]);
        assert_eq!(lines("-\n  a\n\n    # b"), ["-", "a", "b"]);
        // A line of a deep list is read once, however many items it is in: so is a blank line.
        // The first line steps over the space after each of its 64,000 markers, each blank line
        // is checked against its first item only, and each of the last two steps over its
        // indentation twice, once to find where it ends and once into the items, and is checked
        // against each item once: 768,000 steps, fewer than two for each byte of the note, where
        // reading a line again for each item it is in takes more than 4,000,000,000.
        let deep = format!(
            "{}x\n{}{}```\n{}raw",
            "- ".repeat(64_000),
            "\n".repeat(64_000),
            "  ".repeat(64_000),
            "  ".repeat(64_000)
        );
        let steps = STEPS.get();
        assert_eq!(lines(&deep)[1], "raw");
        let steps = STEPS.get() - steps;
        assert!(steps < 2 * deep.len(), "{steps} steps");
    }

    #[test]
    fn fenced_code_keeps_its_tabs_and_a_carriage_return_ends_a_line() {
        let lines = |markdown: &str| -> Vec<String> {
            let scene = scene(vec![object(
                "obj_t",
                "note",
                [0., 0., 300., 200.],
                json!({ "markdown": markdown }),
            )]);
            find(&scene, "obj_t")
                .body()
                .map(|body| body.lines.iter().map(|line| line.to_string()).collect())
                .unwrap_or_default()
        };
        assert_eq!(lines("~~~\n\tx\n~~~"), ["\tx"]);
        let tabs = "\t".repeat(40) + "X";
        assert_eq!(lines(&format!("~~~\n{tabs}\n~~~")), [tabs]);
        // A fence indented 2 columns takes 2 of a tab's 4 from its lines, which leaves 2 as
        // spaces, and the tab after them as written.
        assert_eq!(lines("  ~~~\n\t\tx\n  ~~~"), ["  \tx"]);
        assert_eq!(lines("> ~~~\n>\t\tx\n> ~~~"), ["  \tx"]);
        // A carriage return ends a line, alone or before a line feed.
        assert_eq!(lines("abc\r# after"), ["abc", "after"]);
        assert_eq!(
            lines("```\r\ncode\r\r\n```\n# done\r"),
            ["code", "", "done"]
        );
    }

    #[test]
    fn a_questions_body_is_its_text_and_how_many_options_it_offers_or_how_it_closed() {
        let ask = |props: Value| {
            let scene = scene(vec![object(
                "obj_q",
                "question",
                [0., 0., 300., 200.],
                props,
            )]);
            let body = find(&scene, "obj_q").body().unwrap();
            (
                body.lines
                    .iter()
                    .map(|line| line.to_string())
                    .collect::<Vec<_>>(),
                body.hint.as_deref().unwrap_or_default().to_owned(),
            )
        };
        let options = |count: usize| -> Vec<Value> {
            (0..count)
                .map(|n| json!({"id": format!("o{n}"), "label": format!("Option {n}")}))
                .collect()
        };
        let open = |count: usize, extra: Value| {
            let mut props = json!({"question": "Ship it?\nNow?", "options": options(count)});
            for (key, value) in extra.as_object().unwrap() {
                props[key] = value.clone();
            }
            ask(props)
        };
        assert_eq!(
            open(3, json!({})),
            (
                vec!["Ship it?".into(), "Now?".into()],
                "Open · 3 options".into()
            )
        );
        assert_eq!(open(1, json!({})).1, "Open · 1 option");
        assert_eq!(open(0, json!({})).1, "Open · answer with a note");
        assert_eq!(
            open(2, json!({"recommended": "o1"})).1,
            "Open · 2 options · recommends Option 1"
        );
        // An unknown status leaves the question open, as the host does.
        assert_eq!(open(2, json!({"status": "pending"})).1, "Open · 2 options");
        for (status, hint) in [
            ("answered", "Answered"),
            ("cancelled", "Cancelled"),
            ("expired", "Expired"),
        ] {
            assert_eq!(open(2, json!({"status": status})).1, hint);
        }
        let long = (0..50)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            ask(json!({"question": long, "options": []})).0.len(),
            QUESTION_LINES
        );
    }

    #[test]
    fn malformed_display_props_leave_the_drawing_out_without_failing_the_snapshot() {
        let scene = scene(vec![
            object(
                "obj_code",
                "code",
                [0., 0., 99., 99.],
                json!({"path": "a.rs", "symbol": 4, "range": "1-2", "caption": {"x": 1}, "ref": null}),
            ),
            object(
                "obj_changes",
                "changes",
                [0., 0., 99., 99.],
                json!({"paths": "all of them", "base": 9}),
            ),
            object(
                "obj_route",
                "arrow",
                [0., 0., 9., 9.],
                json!({"from": {"point": [0, 0]}, "to": {"point": [9, 9]}, "route": 3}),
            ),
            object(
                "obj_arrow",
                "arrow",
                [0., 0., 9., 9.],
                json!({"from": "a", "to": [1]}),
            ),
            object("obj_shell", "terminal", [0., 0., 99., 99.], json!({"command": "make test", "title": 7})),
            object("obj_note", "note", [0., 0., 99., 99.], json!({"markdown": ["a"], "title": {}})),
        ]);
        assert_eq!(find(&scene, "obj_shell").preview(), Some("make test"));
        assert_eq!(find(&scene, "obj_note").own_title(), None);
        assert_eq!(find(&scene, "obj_code").body(), None);
        assert_eq!(
            find(&scene, "obj_changes").body().unwrap().lines.as_ref(),
            ["vs HEAD".into()]
        );
        // An unknown route is straight; an arrow without ends draws nothing, as on the host.
        let arrow = find(&scene, "obj_route").arrow().unwrap();
        assert_eq!(arrow.route(), RouteStyle::Straight);
        assert_eq!(arrow.path(), [[0., 0.], [9., 9.]]);
        assert!(scene.objects.iter().all(|object| object.id != "obj_arrow"));
    }

    #[test]
    fn a_full_body_keeps_every_line_whole_that_the_tile_cuts() {
        let long = "x".repeat(BODY_COLUMNS + 40);
        let markdown = (0..BODY_LINES + 6)
            .map(|line| format!("line {line}"))
            .chain(["```".into(), "\tcode".into(), String::new(), "```".into()])
            .chain([long.clone()])
            .collect::<Vec<_>>()
            .join("\n");
        let question = (0..QUESTION_LINES + 2)
            .map(|line| format!("why {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        // A URL longer than a tile's line, which only its end tells apart from another.
        let url = format!(
            "https://example.test/{}?variant=blue",
            "segment/".repeat(28)
        );
        let paths: Vec<String> = (0..BODY_LINES + 10)
            .map(|n| format!("src/{n}/{long}.rs"))
            .collect();
        let caption = format!("why\n{long}");
        let scene = scene(vec![
            object(
                "obj_note",
                "note",
                [0., 0., 100., 80.],
                json!({"markdown": markdown}),
            ),
            object(
                "obj_ask",
                "question",
                [0., 100., 100., 80.],
                json!({"question": question, "status": "answered"}),
            ),
            object(
                "obj_term",
                "terminal",
                [0., 200., 100., 80.],
                json!({"command": ["run", long], "cwd": format!("/work/{long}")}),
            ),
            object(
                "obj_url",
                "browser",
                [0., 300., 100., 80.],
                json!({"url": url}),
            ),
            object(
                "obj_changes",
                "changes",
                [0., 400., 100., 80.],
                json!({"base": "main", "head": "feat", "paths": paths}),
            ),
            object(
                "obj_code",
                "code",
                [0., 500., 100., 80.],
                json!({"path": "a.rs", "symbol": long, "caption": long}),
            ),
            object(
                "obj_shape",
                "shape",
                [0., 600., 100., 80.],
                json!({"kind": "text", "text": caption}),
            ),
            object(
                "obj_arrow",
                "arrow",
                [0., 0., 9., 9.],
                json!({"from": {"point": [0, 0]}, "to": {"point": [9, 9]}, "label": caption}),
            ),
        ]);
        let note = find(&scene, "obj_note");
        assert_eq!(note.body().unwrap().lines.len(), BODY_LINES);
        assert_eq!(note.full_text(), Some(markdown.as_str()));
        let (full, read) = note.full_body(usize::MAX).unwrap();
        assert_eq!((full.font, read), (BodyFont::Prose, markdown.len()));
        // Every line, fenced code as written, its blank line too, and the long line whole.
        assert_eq!(full.lines.len(), BODY_LINES + 6 + 3);
        assert_eq!(full.lines[BODY_LINES + 5].as_ref(), "line 29");
        assert_eq!(
            full.lines[BODY_LINES + 6..]
                .iter()
                .map(AsRef::as_ref)
                .collect::<Vec<_>>(),
            ["\tcode", "", long.as_str()]
        );
        // Only the start that `bytes` reach is read, on whole lines, or on a character if the
        // first line is longer.
        let (head, read) = note.full_body(10).unwrap();
        assert_eq!((&*head.lines, read), (&[Box::<str>::from("line 0")][..], 6));
        assert_eq!(start("é".repeat(9).as_str(), 5), "éé");
        assert_eq!(start("a\rb\rc", 4), "a\rb");
        let (ask, _) = find(&scene, "obj_ask").full_body(usize::MAX).unwrap();
        assert_eq!(ask.lines.len(), QUESTION_LINES + 2);
        assert_eq!(ask.hint.as_deref(), Some("Answered"));
        let (term, _) = find(&scene, "obj_term").full_body(usize::MAX).unwrap();
        assert_eq!(term.font, BodyFont::Mono);
        assert_eq!(
            term.lines.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
            [format!("$ run {long}"), format!("/work/{long}")]
        );
        // Every other kind's tile cuts its lines, and its full text keeps each whole.
        let link = find(&scene, "obj_url");
        assert_eq!(link.body().unwrap().lines[0].chars().count(), BODY_COLUMNS);
        assert_eq!(link.full_text(), Some(url.as_str()));
        let changes = find(&scene, "obj_changes");
        assert_eq!(changes.body().unwrap().lines.len(), BODY_LINES);
        let compared = ["main...feat".to_owned()].into_iter().chain(paths);
        assert_eq!(
            changes.full_text(),
            Some(compared.collect::<Vec<_>>().join("\n").as_str())
        );
        let code = find(&scene, "obj_code");
        assert_eq!(code.full_text(), Some(format!("{long}\n{long}").as_str()));
        let shape = find(&scene, "obj_shape");
        assert_eq!(shape.shape().unwrap().text[1].chars().count(), BODY_COLUMNS);
        assert_eq!(shape.full_text(), Some(caption.as_str()));
        let (text, _) = shape.full_body(usize::MAX).unwrap();
        assert_eq!(
            &*text.lines,
            [Box::<str>::from("why"), Box::from(long.as_str())]
        );
        let arrow = find(&scene, "obj_arrow");
        assert_eq!(arrow.arrow().unwrap().caption(), Some("why"));
        assert_eq!(arrow.full_text(), Some(caption.as_str()));
    }

    #[test]
    fn a_text_that_one_prop_holds_is_its_full_text_as_written() {
        // Indented, with a blank line, CRLF line ends, and a line end last: a tile, a shape, and
        // an arrow show the lines that say something, trimmed, and the full text is the prop's.
        let written = "  Indented first line\r\n\r\n    deeper second line \r\nthird line\n";
        let scene = scene(vec![
            object(
                "obj_shape",
                "shape",
                [0., 0., 100., 80.],
                json!({"kind": "text", "text": written}),
            ),
            object(
                "obj_label",
                "arrow",
                [0., 0., 9., 9.],
                json!({"from": {"point": [0, 0]}, "to": {"point": [9, 9]}, "label": written}),
            ),
            object(
                "obj_relation",
                "arrow",
                [0., 20., 9., 9.],
                json!({"from": {"point": [0, 20]}, "to": {"point": [9, 29]}, "relation": written}),
            ),
            object(
                "obj_link",
                "browser",
                [0., 100., 100., 80.],
                json!({"url": " https://example.test/a b\n"}),
            ),
            object(
                "obj_image",
                "image",
                [0., 200., 100., 80.],
                json!({"caption": written}),
            ),
            object(
                "obj_blank",
                "shape",
                [0., 300., 100., 80.],
                json!({"kind": "rect", "text": BLANK_TEXT}),
            ),
            object(
                "obj_blank_label",
                "arrow",
                [0., 60., 9., 9.],
                json!({"from": {"point": [0, 60]}, "to": {"point": [9, 69]}, "label": BLANK_TEXT}),
            ),
            object(
                "obj_blank_url",
                "browser",
                [0., 400., 100., 80.],
                json!({"url": BLANK_TEXT}),
            ),
            object(
                "obj_unlabeled",
                "arrow",
                [0., 40., 9., 9.],
                json!({"from": {"point": [0, 40]}, "to": {"point": [9, 49]}, "label": "", "relation": "feeds"}),
            ),
        ]);
        let trimmed: [Box<str>; 3] = [
            "Indented first line".into(),
            "deeper second line".into(),
            "third line".into(),
        ];
        let shape = find(&scene, "obj_shape");
        assert_eq!(*shape.shape().unwrap().text, trimmed);
        assert_eq!(shape.full_text(), Some(written));
        // The inspector shows each of its lines as written, the blank one too.
        let (lines, read) = shape.full_body(usize::MAX).unwrap();
        assert_eq!(
            (&*lines.lines, read),
            (
                &[
                    "  Indented first line",
                    "",
                    "    deeper second line ",
                    "third line"
                ]
                .map(Box::<str>::from)[..],
                written.len()
            )
        );
        for id in ["obj_label", "obj_relation"] {
            let arrow = find(&scene, id);
            assert_eq!(
                arrow.arrow().unwrap().caption(),
                Some("Indented first line")
            );
            assert_eq!(arrow.full_text(), Some(written));
        }
        let image = find(&scene, "obj_image");
        assert_eq!(image.full_text(), Some(written));
        let link = find(&scene, "obj_link");
        assert_eq!(
            link.body().unwrap().lines[0].as_ref(),
            "https://example.test/a b"
        );
        assert_eq!(link.full_text(), Some(" https://example.test/a b\n"));
        // A text that says nothing shows none, as on the tile, but its full text is still the
        // prop's, byte for byte, which Copy takes; an empty label shows none, and hides the
        // relation.
        let blank = find(&scene, "obj_blank");
        assert!(blank.shape().unwrap().text.is_empty());
        assert_eq!(blank.full_text(), Some(BLANK_TEXT));
        let blank = find(&scene, "obj_blank_label");
        assert_eq!(blank.arrow().unwrap().caption(), None);
        assert_eq!(blank.full_text(), Some(BLANK_TEXT));
        let blank = find(&scene, "obj_blank_url");
        assert!(blank.body().is_none());
        assert_eq!(blank.full_text(), Some(BLANK_TEXT));
        let unlabeled = find(&scene, "obj_unlabeled");
        assert_eq!(
            (unlabeled.arrow().unwrap().caption(), unlabeled.full_text()),
            (None, None)
        );
    }

    /// Spaces, CRLF line ends, a blank line, and a tab: 8 bytes that say nothing.
    const BLANK_TEXT: &str = "  \r\n\r\n\t\n";

    #[test]
    fn a_full_body_holds_at_most_the_bytes_it_reads_once_tabs_are_spaces() {
        // As the review found it: a note of 32 KiB, code fenced one column in, whose every line's
        // tab shows as the three columns of spaces left of it, 54,599 bytes of plain text.
        let tabbed = format!(" ```\n{}```", "\tX\n".repeat(10_920));
        assert_eq!(tabbed.len(), 32 * 1024);
        let wide = format!(" ```\n{}", "\téé\n".repeat(6));
        let notes = scene(vec![
            object(
                "obj_tabbed",
                "note",
                [0., 0., 100., 80.],
                json!({"markdown": tabbed}),
            ),
            object(
                "obj_wide",
                "note",
                [0., 100., 100., 80.],
                json!({"markdown": wide}),
            ),
        ]);
        let note = find(&notes, "obj_tabbed");
        let shown = |bytes| {
            let (body, read) = note.full_body(bytes).unwrap();
            (body.lines.join("\n"), read)
        };
        let (whole, read) = shown(usize::MAX);
        assert_eq!((whole.len(), read), (54_599, tabbed.len()));
        // Read in 32 KiB, it shows 32 KiB: the lines that fit, and the start of the next, which
        // ends where the bytes do. They show the Markdown up to that line's `X`.
        let (start, read) = shown(32 * 1024);
        assert_eq!(start, whole[..32 * 1024]);
        assert_eq!(read, " ```\n".len() + 6_553 * "\tX\n".len() + "\t".len());
        // The line that would pass the bytes ends on a character, in the spaces of its tab too.
        let wide = find(&notes, "obj_wide");
        for (bytes, last, read) in [
            (47, "   éé", 41),
            (45, "   é", 38),
            (44, "   ", 36),
            (41, " ", 36),
        ] {
            let (body, shown) = wide.full_body(bytes).unwrap();
            assert!(body.lines.join("\n").len() <= bytes);
            assert_eq!(body.lines.len(), 6);
            assert!(body.lines[..5].iter().all(|line| &**line == "   éé"));
            assert_eq!((&*body.lines[5], shown), (last, read));
        }
    }

    #[test]
    fn a_scene_keeps_what_it_does_not_draw_on_the_board() {
        // As the review found it: an open ask resized to no width is still on the board, though
        // the scene draws only what has a frame to draw in.
        let scene = scene(vec![
            object(
                "obj_n",
                "note",
                [0., 0., 200., 100.],
                json!({"markdown": "n"}),
            ),
            object(
                "obj_ask",
                "question",
                [0., 200., 0., 100.],
                json!({"question": "Ship?", "status": "open"}),
            ),
            object(
                "obj_flat",
                "note",
                [0., 400., 200., 0.],
                json!({"markdown": "flat"}),
            ),
            object(
                "obj_hidden",
                "question",
                [500., 0., 200., 100.],
                json!({"question": "Shipped?", "status": "answered", "archived": true}),
            ),
        ]);
        let drawn: Vec<_> = scene
            .objects
            .iter()
            .map(|object| object.id.as_str())
            .collect();
        assert_eq!(drawn, ["obj_n"]);
        let on_board: Vec<_> = scene.on_board().map(|object| object.id.as_str()).collect();
        assert_eq!(on_board, ["obj_n", "obj_ask", "obj_flat", "obj_hidden"]);
        for id in on_board {
            assert_eq!(scene.object(id).unwrap().id, id);
        }
        assert!(scene.object("obj_gone").is_none());
        // The host hides only the archived question.
        let hidden: Vec<_> = scene
            .on_board()
            .filter(|object| object.archived())
            .map(|object| object.id.as_str())
            .collect();
        assert_eq!(hidden, ["obj_hidden"]);
        assert_eq!((scene.asks.len(), scene.asks[0].frame), (1, None));
    }

    #[test]
    fn scene_drawn_terminals_iterates_only_terminals_in_draw_order() {
        assert!(scene(Vec::new()).drawn_terminals().next().is_none());
        for count in [500, 4_000] {
            let frame = [0., 0., 100., 80.];
            let mut objects = vec![
                object("obj_dupe", "terminal", [0., 0., 0., 80.], json!({})),
                object("obj_bottom", "terminal", frame, json!({})),
                object("obj_dupe", "terminal", frame, json!({"title": "first drawn"})),
                object("obj_archived", "question", frame, json!({"archived": true})),
                object("obj_flat", "terminal", [0., 0., 0., 80.], json!({})),
                object("obj_dupe", "terminal", frame, json!({"title": "second drawn"})),
            ];
            objects.extend((0..count).map(|i| {
                object(&format!("obj_offscreen_{i}"), "note", [10_000., 0., 100., 80.], json!({}))
            }));
            objects.push(object("obj_top", "terminal", frame, json!({})));
            let scene = scene(objects);
            let terminals = scene.drawn_terminals();
            assert_eq!(terminals.size_hint(), (4, Some(4)));
            assert!(terminals.rev().map(|o| o.id.as_str()).eq([
                "obj_top", "obj_dupe", "obj_dupe", "obj_bottom",
            ]));
            assert!(scene.drawn_terminals().zip(
                scene.objects.iter().filter(|o| o.kind == Kind::Terminal)
            ).all(|(indexed, drawn)| std::ptr::eq(indexed, drawn)));
            for id in ["obj_top", "obj_dupe", "obj_bottom", "obj_flat"] {
                assert!(std::ptr::eq(scene.terminal(id).unwrap(), scene.object(id).unwrap()));
            }
            for id in ["obj_missing", "obj_archived", "obj_offscreen_0"] {
                assert!(scene.terminal(id).is_none());
            }
        }
    }

    #[test]
    fn scene_resolves_many_asks_from_terminal_index() {
        for count in [256, 2048] {
            let mut objects = Vec::new();
            let mut expected = Vec::new();
            for i in 0..count {
                let case = i % 9;
                let tile = format!("obj_terminal_{i}");
                let title = (case != 3).then(|| format!("Terminal {i}"));
                let model = (case != 7).then(|| format!("Model {i}"));
                if case == 5 {
                    objects.push(object(
                        &tile,
                        "note",
                        [0., 0., 100., 80.],
                        json!({"title": "Not a terminal"}),
                    ));
                } else if !matches!(case, 4 | 8) {
                    let props = if case == 1 {
                        json!({"name": title, "agent": {"model": model}})
                    } else {
                        json!({"title": title, "agent": {"model": model}})
                    };
                    let width = if case == 1 { 0. } else { 100. };
                    objects.push(object(&tile, "terminal", [0., 0., width, 80.], props));
                }

                let asker = match case {
                    2 | 4 => json!({"tile": tile, "name": "Operator", "host": "desk"}),
                    6 => json!({}),
                    _ => json!({"tile": tile}),
                };
                for status in ["open", "answered"] {
                    objects.push(object(
                        &format!("obj_{status}_{i}"),
                        "question",
                        [i as f64, 100., 100., 80.],
                        json!({"status": status, "question": "Ship?", "asker": asker}),
                    ));
                }
                let name = match case {
                    2 | 4 => Some("Operator@desk".into()),
                    5 | 6 | 8 => None,
                    _ => title,
                };
                let model = if matches!(case, 4..=6 | 8) {
                    None
                } else {
                    model
                };
                expected.push((name, model));
            }

            let scene = scene(objects);
            let mut open = scene.asks.iter();
            let mut answered = scene
                .on_board()
                .filter(|object| object.id.starts_with("obj_answered_"));
            for (i, (name, model)) in expected.iter().enumerate() {
                let expected = (name.as_deref(), model.as_deref());
                let ask = open.next().unwrap();
                assert_eq!(
                    (ask.asker.as_deref(), ask.model.as_deref()),
                    expected,
                    "open {i}"
                );
                let asked = scene.asked(answered.next().unwrap()).unwrap();
                assert_eq!((asked.asker, asked.model), expected, "answered {i}");
                assert!(!asked.open, "answered {i}");
            }
            assert!(open.next().is_none() && answered.next().is_none());
        }
    }
}
