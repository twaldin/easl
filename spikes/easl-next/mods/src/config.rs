use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const LIMIT: usize = 16 * 1024;
const LAYOUT: &str = include_str!("../contract/layout.json");
const THEME: &str = include_str!("../contract/theme.json");
const KEYS: &str = include_str!("../contract/keys.json");
const STATE: &str = ".active.json";

type Result<T, E = String> = std::result::Result<T, E>;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Color(pub u32);

impl TryFrom<String> for Color {
    type Error = &'static str;

    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        let hex = value
            .strip_prefix('#')
            .filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
        hex.and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .map(Self)
            .ok_or("expected #RRGGBB")
    }
}

impl From<Color> for String {
    fn from(color: Color) -> Self {
        format!("#{:06X}", color.0)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Dock {
    Top,
    Bottom,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Placement {
    Floating,
    Hidden,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    pub composer: Dock,
    palette: Placement,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Theme {
    pub board: Color,
    pub surface: Color,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub composer_radius: u8,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Chord {
    Enter,
    CtrlEnter,
    CtrlShiftEnter,
}

impl Chord {
    pub fn label(self) -> &'static str {
        match self {
            Self::Enter => "Enter",
            Self::CtrlEnter => "Ctrl+Enter",
            Self::CtrlShiftEnter => "Ctrl+Shift+Enter",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Keys {
    composer_send: Chord,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tool {
    Select,
    Pen,
    Highlighter,
}

impl Tool {
    pub fn label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Pen => "Pen",
            Self::Highlighter => "Highlighter",
        }
    }
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
enum Capability {
    #[serde(rename = "board.tool.select")]
    BoardToolSelect,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Action {
    SelectTool { tool: Tool },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Button {
    pub label: String,
    pub action: Action,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Palette {
    pub title: String,
    pub buttons: Vec<Button>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ModDescription {
    capabilities: Vec<Capability>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    palette: Option<Palette>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    layout: Layout,
    pub theme: Theme,
    keys: Keys,
    description: ModDescription,
}

impl Bundle {
    pub fn dock(&self) -> Dock {
        self.layout.composer
    }

    pub fn chord(&self) -> Chord {
        self.keys.composer_send
    }

    pub fn palette(&self) -> Option<&Palette> {
        match self.layout.palette {
            Placement::Floating => self.description.palette.as_ref(),
            Placement::Hidden => None,
        }
    }

    fn from_sources(layout: &[u8], theme: &[u8], keys: &[u8], script: Vec<u8>) -> Result<Self> {
        let bundle = Self {
            layout: parse("layout.json", layout)?,
            theme: parse("theme.json", theme)?,
            keys: parse("keys.json", keys)?,
            description: parse("mod.js result", evaluate(script)?.as_bytes())?,
        };
        bundle.validate()?;
        Ok(bundle)
    }

    fn stock() -> Result<Self> {
        let bundle = Self {
            layout: parse("layout.json", LAYOUT.as_bytes())?,
            theme: parse("theme.json", THEME.as_bytes())?,
            keys: parse("keys.json", KEYS.as_bytes())?,
            description: ModDescription::default(),
        };
        bundle.validate()?;
        Ok(bundle)
    }

    fn validate(&self) -> Result<()> {
        if !(4..=24).contains(&self.theme.composer_radius) {
            return Err("theme.json: composerRadius must be 4 to 24".into());
        }
        if self.description.capabilities.len() > 1 {
            return Err("mod.js: duplicate capability".into());
        }
        if let Some(palette) = &self.description.palette {
            if !(1..=6).contains(&palette.buttons.len()) {
                return Err("mod.js: expected 1 to 6 palette buttons".into());
            }
            if !self
                .description
                .capabilities
                .contains(&Capability::BoardToolSelect)
            {
                return Err("mod.js: select-tool requires board.tool.select".into());
            }
            for text in
                std::iter::once(&palette.title).chain(palette.buttons.iter().map(|b| &b.label))
            {
                if text.trim().is_empty()
                    || text.chars().count() > 32
                    || text.chars().any(char::is_control)
                {
                    return Err("mod.js: expected 1 to 32 non-control characters".into());
                }
            }
        } else if matches!(self.layout.palette, Placement::Floating) {
            return Err("layout.json: floating requires a palette from mod.js".into());
        }
        Ok(())
    }
}

fn evaluate(script: Vec<u8>) -> Result<String> {
    let runtime = rquickjs::Runtime::new().map_err(js_error)?;
    runtime.set_memory_limit(8 * 1024 * 1024);
    runtime.set_max_stack_size(256 * 1024);
    let context = rquickjs::Context::full(&runtime).map_err(js_error)?;
    let deadline = Instant::now() + Duration::from_millis(50);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let result = context.with(|cx| {
        let value: rquickjs::Value = cx.eval(script).map_err(js_error)?;
        cx.json_stringify(value)
            .map_err(js_error)?
            .ok_or("mod.js: expected a description object")?
            .to_string()
            .map_err(js_error)
    });
    if Instant::now() >= deadline {
        return Err("mod.js: execution deadline exceeded".into());
    }
    let result = result?;
    if result.len() > LIMIT {
        return Err("mod.js: description exceeds 16 KiB".into());
    }
    Ok(result)
}

fn js_error(err: rquickjs::Error) -> String {
    format!("mod.js: {err}")
}

fn parse<T: DeserializeOwned>(file: &str, bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|err| format!("{file}: {err}"))
}

fn read_bounded(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular file",
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    Ok(bytes)
}

fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(dir.join(name))?;
    Ok(())
}

fn install(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    for (name, header, body) in [
        (
            "AGENTS.md",
            format!("<!-- easl mods {VERSION} -->"),
            include_str!("../contract/AGENTS.md"),
        ),
        (
            "easl.d.ts",
            format!("// easl mods {VERSION}"),
            include_str!("../contract/easl.d.ts"),
        ),
    ] {
        write_atomic(dir, name, format!("{header}\n\n{body}").as_bytes())?;
    }
    if !dir.join(STATE).exists() {
        let stock_mod =
            serde_json::to_string(&ModDescription::default()).map_err(io::Error::other)?;
        let stock_mod = format!("({stock_mod})\n");
        for (name, source) in [
            ("layout.json", LAYOUT),
            ("theme.json", THEME),
            ("keys.json", KEYS),
            ("mod.js", stock_mod.as_str()),
        ] {
            match File::create_new(dir.join(name)) {
                Ok(mut file) => file.write_all(source.as_bytes())?,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
                Err(err) => return Err(err),
            }
        }
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
struct Snapshot {
    version: String,
    activation: Activation,
    bundle: Bundle,
}

#[derive(Deserialize, Serialize)]
enum Activation {
    Stock { ignored: Option<String> },
    Published { token: String },
}

impl Activation {
    fn marker(&self) -> Option<&str> {
        match self {
            Self::Stock { ignored } => ignored.as_deref(),
            Self::Published { token } => Some(token),
        }
    }
}

pub struct Store {
    dir: PathBuf,
    active: Snapshot,
    attempted: Option<String>,
}

impl Store {
    pub fn open(dir: PathBuf) -> Result<Self> {
        install(&dir).map_err(|err| format!("install contract: {err}"))?;
        let active: Snapshot = match read_bounded(&dir.join(STATE), LIMIT) {
            Ok(bytes) => parse(STATE, &bytes)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let initial = Snapshot {
                    version: VERSION.into(),
                    activation: Activation::Stock { ignored: None },
                    bundle: Bundle::stock()?,
                };
                Self::save(&dir, &initial)?;
                initial
            }
            Err(err) => return Err(format!("{STATE}: {err}")),
        };
        if active.version != VERSION {
            return Err(format!(
                "{STATE}: snapshot belongs to a different contract version"
            ));
        }
        active.bundle.validate()?;
        let attempted = active.activation.marker().map(str::to_owned);
        let store = Self {
            dir,
            active,
            attempted,
        };
        emit(json!({"event": "restored", "active": store.revision(), "contract": VERSION}));
        Ok(store)
    }

    pub fn revision(&self) -> &str {
        match &self.active.activation {
            Activation::Stock { .. } => "stock",
            Activation::Published { token } => token,
        }
    }

    pub fn bundle(&self) -> &Bundle {
        &self.active.bundle
    }

    fn marker(&self) -> Option<String> {
        let bytes = read_bounded(&self.dir.join("publish"), 65).ok()?;
        let marker = std::str::from_utf8(&bytes).ok()?;
        let marker = marker.strip_suffix('\n').unwrap_or(marker);
        (!marker.is_empty()
            && marker.len() <= 64
            && marker
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
        .then(|| marker.to_owned())
    }

    fn candidate(&self) -> Result<Bundle> {
        let read = |name: &str| {
            read_bounded(&self.dir.join(name), LIMIT).map_err(|err| format!("{name}: {err}"))
        };
        Bundle::from_sources(
            &read("layout.json")?,
            &read("theme.json")?,
            &read("keys.json")?,
            read("mod.js")?,
        )
    }

    fn save(dir: &Path, state: &Snapshot) -> Result<()> {
        let bytes = serde_json::to_vec(state).map_err(|err| err.to_string())?;
        write_atomic(dir, STATE, &bytes).map_err(|err| format!("{STATE}: {err}"))
    }

    pub fn poll(&mut self) -> Option<String> {
        let marker = self.marker()?;
        if self.attempted.as_ref() == Some(&marker) {
            return None;
        }
        let candidate = self.candidate();
        if self.marker().as_ref() != Some(&marker) {
            return None;
        }
        self.attempted = Some(marker.clone());
        let loaded = candidate.and_then(|bundle| {
            let next = Snapshot {
                version: VERSION.into(),
                activation: Activation::Published {
                    token: marker.clone(),
                },
                bundle,
            };
            Self::save(&self.dir, &next)?;
            self.active = next;
            Ok(())
        });
        Some(match loaded {
            Ok(()) => {
                emit(json!({"event": "applied", "token": marker}));
                format!("Applied {marker}")
            }
            Err(err) => {
                emit(
                    json!({"event": "rejected", "token": marker, "active": self.revision(), "reason": err}),
                );
                format!("Rejected {marker}. Kept {}. {err}", self.revision())
            }
        })
    }

    pub fn reset(&mut self) -> Result<()> {
        let ignored = self.marker();
        let next = Snapshot {
            version: VERSION.into(),
            activation: Activation::Stock {
                ignored: ignored.clone(),
            },
            bundle: Bundle::stock()?,
        };
        Self::save(&self.dir, &next)?;
        self.attempted = ignored;
        self.active = next;
        emit(
            json!({"event": "reset", "active": "stock", "ignored": self.active.activation.marker()}),
        );
        Ok(())
    }
}

pub fn emit(event: serde_json::Value) {
    println!("{event}");
}
