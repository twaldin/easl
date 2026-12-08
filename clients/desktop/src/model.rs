use serde::{
    Deserialize, Deserializer,
    de::{self, DeserializeOwned, MapAccess, Visitor, value::MapAccessDeserializer},
};
use serde_json::{Map, Value, value::RawValue};
use std::{cmp::Ordering, fmt, marker::PhantomData};

#[derive(Debug, Deserialize)]
pub struct BoardSnapshot {
    pub board: String,
    pub root: String,
    pub revision: u64,
    #[serde(default)]
    pub closed: bool,
    pub objects: Vec<BoardObject>,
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

#[derive(Debug)]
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
    /// Set only while a question waits on the user.
    ask: Option<Waiting>,
    /// A terminal agent's model.
    model: Option<String>,
}

/// What Needs you shows of an open question beyond its text.
#[derive(Debug)]
struct Waiting {
    tile: Option<String>,
    /// `name@host` or `name`.
    name: Option<String>,
    options: Vec<AskOption>,
    expires_at: Option<String>,
}

impl BoardObject {
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or_else(|| self.kind.as_str())
    }

    pub fn preview(&self) -> Option<&str> {
        self.preview.as_deref()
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
            #[serde(borrow)]
            props: &'a RawValue,
        }

        let Object {
            id,
            kind,
            frame,
            z,
            rev,
            parent,
            props,
        } = deserialize_object(deserializer)?;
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
        let (title, preview, archived, ink) = props
            .display(&kind)
            .map_err(<D::Error as de::Error>::custom)?;
        let (ask, model) = props.needs_you(&kind, archived);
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
            ask,
            model,
        })
    }
}

#[derive(Deserialize)]
struct Props<'a> {
    #[serde(borrow)]
    title: Option<&'a RawValue>,
    #[serde(borrow)]
    name: Option<&'a RawValue>,
    #[serde(borrow)]
    path: Option<&'a RawValue>,
    #[serde(borrow)]
    markdown: Option<&'a RawValue>,
    #[serde(borrow)]
    question: Option<&'a RawValue>,
    #[serde(borrow)]
    command: Option<&'a RawValue>,
    #[serde(borrow)]
    archived: Option<&'a RawValue>,
    #[serde(borrow)]
    kind: Option<&'a RawValue>,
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
    #[serde(borrow, rename = "expiresAt")]
    expires_at: Option<&'a RawValue>,
}

impl Props<'_> {
    fn display(
        &self,
        kind: &Kind,
    ) -> serde_json::Result<(Option<String>, Option<String>, bool, bool)> {
        fn read<T: DeserializeOwned>(value: Option<&RawValue>) -> serde_json::Result<Option<T>> {
            value
                .map(|value| serde_json::from_str(value.get()))
                .transpose()
        }

        let title: Option<String> = match kind {
            Kind::Terminal => read(self.title.or(self.name))?,
            Kind::Image | Kind::Video => read(self.title.or(self.path))?,
            Kind::Code => read(self.path)?,
            Kind::Browser
            | Kind::Note
            | Kind::Html
            | Kind::Changes
            | Kind::Diagram
            | Kind::Group => read(self.title)?,
            _ => None,
        };
        let preview: Option<String> = match kind {
            Kind::Note => read(self.markdown)?,
            Kind::Question => read(self.question)?,
            Kind::Terminal => read::<Vec<String>>(self.command)?.map(|args| args.join(" ")),
            _ => None,
        };
        let archived = *kind == Kind::Question && read(self.archived)?.unwrap_or(false);
        let ink = *kind == Kind::Shape && read::<String>(self.kind)?.as_deref() == Some("ink");
        Ok((
            title.filter(|s| !s.is_empty()),
            preview.filter(|s| !s.is_empty()),
            archived,
            ink,
        ))
    }

    /// A waiting question's asker, options and expiry or a terminal agent's model, for Needs you.
    /// A malformed value is left out and never fails the snapshot.
    fn needs_you(&self, kind: &Kind, archived: bool) -> (Option<Waiting>, Option<String>) {
        fn parse<T: DeserializeOwned>(value: Option<&RawValue>) -> Option<T> {
            serde_json::from_str(value?.get()).ok()
        }
        fn text(object: &Map<String, Value>, key: &str) -> Option<String> {
            object.get(key)?.as_str().map(str::to_owned)
        }

        let status: Option<String> = parse(self.status);
        match kind {
            // As in easld, a status it does not know leaves a question open.
            Kind::Question
                if !archived
                    && !matches!(
                        status.as_deref(),
                        Some("answered" | "cancelled" | "expired")
                    ) =>
            {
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
                            label: text(option, "label")?,
                            why: text(option, "why"),
                            recommended: recommended.as_deref() == Some(id),
                        })
                    })
                    .collect();
                let waiting = Waiting {
                    tile: text(&asker, "tile"),
                    name,
                    options,
                    expires_at: parse(self.expires_at),
                };
                (Some(waiting), None)
            }
            Kind::Terminal => {
                let agent: Map<String, Value> = parse(self.agent).unwrap_or_default();
                (None, text(&agent, "model"))
            }
            _ => (None, None),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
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
}

#[derive(Debug)]
pub struct Scene {
    pub board: String,
    pub root: String,
    pub revision: u64,
    pub closed: bool,
    pub objects: Vec<BoardObject>,
    /// Open asks in reading order, including ones with nothing to draw.
    pub asks: Vec<Ask>,
}

/// An open question waiting on the user, identified by `(board, id)`.
#[derive(Debug, PartialEq)]
pub struct Ask {
    pub board: String,
    pub id: String,
    pub question: String,
    pub asker: Option<String>,
    pub model: Option<String>,
    /// `None` when the ask has nothing to draw on the canvas.
    pub frame: Option<Frame>,
    /// In the asker's order.
    pub options: Vec<AskOption>,
    /// When the ask stops waiting, as the host wrote it (RFC 3339).
    pub expires_at: Option<String>,
}

/// One answer an ask offers.
#[derive(Debug, PartialEq)]
pub struct AskOption {
    pub label: String,
    /// The asker's case for it.
    pub why: Option<String>,
    pub recommended: bool,
}

impl Scene {
    pub fn from_snapshot(snapshot: BoardSnapshot) -> Self {
        let BoardSnapshot {
            board,
            root,
            revision,
            closed,
            mut objects,
        } = snapshot;
        // The asks take what Needs you shows from the objects, which keep only what they draw.
        let mut waiting: Vec<_> = objects
            .iter_mut()
            .enumerate()
            .filter_map(|(index, object)| Some((index, object.ask.take()?)))
            .collect();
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
                let terminal = waiting.tile.as_deref().and_then(|tile| {
                    objects
                        .iter()
                        .find(|other| other.kind == Kind::Terminal && other.id == tile)
                });
                Ask {
                    board: board.clone(),
                    id: object.id.clone(),
                    question: object.preview().unwrap_or(object.title()).to_owned(),
                    asker: waiting
                        .name
                        .or_else(|| terminal.and_then(|terminal| terminal.title.clone())),
                    model: terminal.and_then(|terminal| terminal.model.clone()),
                    frame: object.drawable_frame(),
                    options: waiting.options,
                    expires_at: waiting.expires_at,
                }
            })
            .collect();
        objects.retain(|object| !object.archived && object.drawable_frame().is_some());
        objects.sort_unstable_by(
            |a, b| match (a.kind == Kind::Group, b.kind == Kind::Group) {
                (true, true) => a.id.cmp(&b.id),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) if a.z == b.z => a.id.cmp(&b.id),
                (false, false) => a.z.total_cmp(&b.z),
            },
        );
        Self {
            board,
            root,
            revision,
            closed,
            objects,
            asks,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Camera {
    pub offset: [f64; 2],
    scale: f64,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            offset: [0.0, 0.0],
            scale: 1.0,
        }
    }
}

impl Camera {
    pub const ZOOM_PRESETS: [f64; 4] = [0.10, 0.25, 0.50, 1.0];

    pub fn zoom(&self) -> f64 {
        self.scale
    }

    pub fn zoom_to(&mut self, scale: f64, anchor: [f64; 2]) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let scale = scale.min(1.0);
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
        let limit = (inner(viewport.w) / bounds.w).min(inner(viewport.h) / bounds.h);
        self.scale = Self::ZOOM_PRESETS
            .into_iter()
            .rev()
            .find(|&scale| scale <= limit)
            .unwrap_or(limit);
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
