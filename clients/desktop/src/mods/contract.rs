//! What a mod may say, as `easl.d.ts` tells its author. A mod gives back only this, so what is not
//! here it cannot do: it has no keys of its own, no text field and no way to take the focus.

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::{Map, Value};
use std::sync::{Arc, atomic::{AtomicU64, Ordering}};

/// The contract's version, which a mod names as its `api`.
pub const API: u32 = 1;
const PERMISSIONS: usize = 32;
const PANELS: usize = 8;
/// The most items of a mod, those inside others included.
const ITEMS: usize = 400;
const DEPTH: usize = 6;
const TEXT: usize = 500;

const READ: &str = "Read the board";
const CHANGE: &str = "Change the board";
/// A terminal tile runs the command in its props.
const ANY: &str = "Change the board and run any program";

/// The methods of the board's API that a button may call, whether each takes the id of a `board`, and
/// what its user allows with it. Each answers once, for what a person does.
pub const CALLS: [(&str, bool, &str); 19] = [
    ("board.get", true, READ),
    ("board.list", false, "List boards on the connected host"),
    ("board.history", true, READ),
    ("object.get", true, READ),
    ("object.find", true, READ),
    ("object.create", true, ANY),
    ("object.update", true, ANY),
    ("object.upsert", true, ANY),
    ("object.batch", true, ANY),
    ("object.delete", true, CHANGE),
    ("layout.place", false, CHANGE),
    ("layout.stack", false, CHANGE),
    ("layout.translate", false, CHANGE),
    ("layout.grid", false, CHANGE),
    ("layout.check", true, READ),
    ("view.attention", false, CHANGE),
    ("agent.list", false, "See agents on the connected host"),
    ("agent.prompt", false, "Send a prompt to an agent or run a command in a terminal on the connected host"),
    ("agent.read", false, "Read agent terminals on the connected host"),
];

/// Something a mod does besides showing panels. It declares each, and its user allows them once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Permission {
    /// One of the app's commands, by its name in `shortcuts.json`.
    Command(String),
    /// A method of the board's API, one of [`CALLS`].
    Call(String),
    /// A program with exactly these arguments.
    Run(Vec<String>),
}

impl Permission {
    /// What its user reads before they allow it. `commands` are those of the app.
    pub fn says(&self, commands: &[(&str, &str)]) -> String {
        match self {
            Self::Command(name) => commands.iter().find(|(id, _)| id == name).map_or(name.as_str(), |(_, label)| *label).to_owned(),
            Self::Call(name) => {
                let what = CALLS.iter().find(|(call, ..)| call == name).map_or("Call the board", |(.., what)| what);
                format!("{what} ({name})")
            }
            Self::Run(command) => {
                let plain = |part: &String| part.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@,+".contains(c));
                let parts: Vec<_> = command.iter().map(|part| if plain(part) { part.clone() } else { format!("{part:?}") }).collect();
                format!("Run on the board's computer: {}", parts.join(" "))
            }
        }
    }
}

/// A button action, checked by the authority before it may run.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(transparent)]
pub struct Press(Act);

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Act {
    Command(String),
    Call {
        method: Method,
        #[serde(default)]
        params: Map<String, Value>,
        /// The key of the mod's state that takes the result.
        into: Option<String>,
    },
    Run {
        command: Vec<String>,
        /// The key of the mod's state that takes what the command prints.
        into: Option<String>,
    },
    /// Changes to the mod's own state, which needs no permission.
    Set(Map<String, Value>),
}

/// One of [`CALLS`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Method {
    pub name: &'static str,
    /// The host refuses a `board` where this is false.
    pub takes_board: bool,
}

impl<'de> Deserialize<'de> for Method {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let said = String::deserialize(from)?;
        CALLS.into_iter().find(|(name, ..)| *name == said).map(|(name, takes_board, _)| Self { name, takes_board })
            .ok_or_else(|| D::Error::custom(not_a_call(&said)))
    }
}

fn not_a_call(name: &str) -> String {
    format!("{name:?} is not a method that a mod can call")
}

impl Press {
    pub(super) fn activate(self, panels: &[Panel]) -> Option<Act> {
        fn has(items: &[Item], button: &Press) -> bool {
            items.iter().any(|item| match item {
                Item::Button { press, .. } => press == button,
                Item::Row { items } | Item::Column { items } => has(items, button),
                _ => false,
            })
        }
        panels.iter().any(|panel| has(&panel.items, &self)).then_some(self.0)
    }

    /// The app's command that this is, for its icon and for whether it is on.
    pub fn command(&self) -> Option<&str> {
        match &self.0 {
            Act::Command(name) => Some(name),
            _ => None,
        }
    }

    fn needs(&self) -> Option<Permission> {
        Some(match &self.0 {
            Act::Command(name) => Permission::Command(name.clone()),
            Act::Call { method, .. } => Permission::Call(method.name.to_owned()),
            Act::Run { command, .. } => Permission::Run(command.clone()),
            Act::Set(_) => return None,
        })
    }

    fn fits(&self, permissions: &[Permission]) -> bool {
        match &self.0 {
            Act::Command(name) => permissions.iter().any(|p| matches!(p, Permission::Command(id) if id == name)),
            Act::Call { method, .. } => permissions.iter().any(|p| matches!(p, Permission::Call(id) if id == method.name)),
            Act::Run { command, .. } => permissions.iter().any(|p| matches!(p, Permission::Run(argv) if argv == command)),
            Act::Set(_) => true,
        }
    }
}

/// Identifies the file and panels observed by a button or permission prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Generation(u64);

impl Generation {
    pub(super) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// A mod as the app shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Mod {
    pub name: Arc<str>,
    pub generation: Generation,
    /// Whether its user has it on.
    pub on: bool,
    /// What it shows, from the last version of its file that was fine and allowed.
    pub panels: Arc<[Panel]>,
    /// What that version may do.
    pub permissions: Arc<[Permission]>,
    /// What the file as it is now declares and its user has not allowed: it waits for that.
    pub asks: Vec<Permission>,
    /// What is wrong with the file as it is now.
    pub error: Option<Arc<str>>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Panel {
    pub place: Place,
    pub title: Option<Arc<str>>,
    /// The part of the app that is away while this shows.
    pub instead: Option<Part>,
    pub items: Vec<Item>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Place {
    /// Over the board, where its user drags it.
    Float,
    Left,
    Right,
    Top,
    Bottom,
    /// On top of the prompt box, as part of it.
    Prompt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Part {
    /// The drawing toolbar.
    Tools,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Item {
    Text {
        text: Arc<str>,
        #[serde(default)]
        tone: Tone,
    },
    Button {
        label: Arc<str>,
        /// Shows the icon of its command, if it has one, with the label as its tip.
        #[serde(default)]
        icon: bool,
        #[serde(default)]
        on: bool,
        press: Press,
    },
    Row { items: Vec<Item> },
    Column { items: Vec<Item> },
    Rule,
    Agents {
        #[serde(default)]
        prefix: Option<Arc<str>>,
        #[serde(default = "agent_limit")]
        limit: u8,
    },
}

fn agent_limit() -> u8 { 8 }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    #[default]
    Normal,
    Muted,
    Accent,
}

/// What the code of a mod gives back.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Described {
    #[serde(rename = "api")]
    _api: u32,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    #[serde(rename = "view")]
    pub panels: Vec<Panel>,
}

impl Described {
    /// Reads `json`, which nothing vouches for. `commands` are the names of the app's.
    pub fn read(json: &str, commands: &[(&str, &str)]) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Version {
            api: Option<Value>,
        }
        let version: Version = serde_json::from_str(json).map_err(|error| error.to_string())?;
        if version.api != Some(API.into()) {
            let said = version.api.map_or("none".into(), |api| api.to_string());
            return Err(format!("this easl runs mods of api {API}, and the file says {said}"));
        }
        let described: Self = serde_json::from_str(json).map_err(|error| {
            // Its place in the answer says nothing about the file.
            let text = error.to_string();
            text.rsplit_once(" at line ").map_or(text.clone(), |(what, _)| what.to_owned())
        })?;
        if described.permissions.len() > PERMISSIONS {
            return Err(format!("more than {PERMISSIONS} permissions"));
        }
        for permission in &described.permissions {
            match permission {
                Permission::Command(name) if commands.iter().all(|(id, _)| id != name) => {
                    return Err(format!("this easl has no command {name:?}"));
                }
                Permission::Call(name) if CALLS.iter().all(|(call, ..)| call != name) => return Err(not_a_call(name)),
                // Its user reads all of it before they allow it.
                Permission::Run(command) => command.iter().try_for_each(|part| written(part)).and_then(|()| {
                    command.first().map(|_| ()).ok_or_else(|| "a run permission needs a program".to_owned())
                })?,
                _ => {}
            }
        }
        if described.panels.len() > PANELS {
            return Err(format!("more than {PANELS} panels"));
        }
        let mut count = 0;
        for panel in &described.panels {
            panel.title.iter().try_for_each(|title| written(title))?;
            check(&panel.items, &described.permissions, &mut count, 1)?;
        }
        Ok(described)
    }
}

fn check(items: &[Item], permissions: &[Permission], count: &mut usize, depth: usize) -> Result<(), String> {
    *count += items.len();
    if *count > ITEMS {
        return Err(format!("more than {ITEMS} items"));
    }
    if depth > DEPTH {
        return Err(format!("rows and columns more than {DEPTH} deep"));
    }
    items.iter().try_for_each(|item| match item {
        Item::Text { text, .. } => written(text),
        Item::Button { label, press, .. } => {
            written(label)?;
            if press.fits(permissions) {
                return Ok(());
            }
            let needs = serde_json::to_string(&press.needs()).map_err(|error| error.to_string())?;
            Err(format!("the button {label:?} needs {needs} in permissions"))
        }
        Item::Row { items } | Item::Column { items } => check(items, permissions, count, depth + 1),
        Item::Rule => Ok(()),
        Item::Agents { prefix, limit } => {
            if !(1..=24).contains(limit) {
                return Err("an agents item must show 1 to 24 rows".into());
            }
            prefix.iter().try_for_each(|prefix| written(prefix))
        }
    })
}

fn written(text: &str) -> Result<(), String> {
    let fine = !text.trim().is_empty() && text.chars().count() <= TEXT && text.chars().all(|c| c == '\n' || !c.is_control());
    if fine { Ok(()) } else { Err(format!("{:?} is not a text of 1 to {TEXT} characters", text.chars().take(40).collect::<String>())) }
}
