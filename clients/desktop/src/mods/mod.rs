//! Mods: JavaScript files in `mods/` of the app's config directory that add native panels to it.
//!
//! A mod only describes. Its code runs in an [`engine`] that reaches nothing, and gives back data: its
//! panels and what each of their buttons does. Nothing of that happens before the user presses the
//! button, and then only what the mod declared and the user allowed.
//!
//! A file that is broken, or that asks for more than was allowed, changes nothing: its last good
//! version stays, also over a restart.

mod contract;
mod engine;
#[cfg(test)]
mod tests;

pub use contract::{API, Act, CALLS, Generation, Item, Method, Mod, Panel, Part, Permission, Place, Press, Tone};

use contract::Described;
use engine::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use smol::channel::{Receiver, Sender};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

/// The folder in the config directory.
pub const FOLDER: &str = "mods";
/// What the user allowed and turned off, and the last good version of each file.
const KEPT: &str = ".kept.json";
const KEPT_BYTES: u64 = 32 << 20;
const MODS: usize = 16;
const TOO_MANY: &str = "easl runs the first 16 mods";
const SAVE_GAP: Duration = Duration::from_secs(2);
/// The most bytes of a mod's file, and of its state.
const FILE: u64 = 64 << 10;
const STATE: usize = 1 << 20;

/// The app's commands: the name of each in `shortcuts.json`, and its label.
pub type Commands = Vec<(&'static str, &'static str)>;

/// What the user does with mods, and what happened to their files.
#[derive(Debug)]
pub enum Ask {
    /// A file may have changed.
    Read,
    /// The user allows the exact pending permissions shown in this generation.
    Allow { name: Arc<str>, generation: Generation, permissions: Vec<Permission> },
    /// An act to dispatch only if the button is still current. The reply closes on refusal.
    Activate { name: Arc<str>, generation: Generation, press: Press, reply: Sender<(Generation, Act)> },
    /// The user takes back all that the mod may do.
    Revoke { name: Arc<str> },
    Turn { name: Arc<str>, on: bool },
    /// Keeps every known mod off until turned on. Replies after saving, without touching the drafts.
    Reset { reply: Sender<Result<(), Arc<str>>> },
    /// A button's [`Act::Set`] from the current panels.
    Change { name: Arc<str>, generation: Generation, changes: Map<String, Value> },
    /// A result from the active version, even if its panels changed while the action ran.
    Complete { name: Arc<str>, version: Generation, key: String, value: Value },
}

/// Runs the mods in `dir` off the UI thread and sends how they are after each of `asks`, if that
/// changed. Between them it waits, and it ends when either channel closes, with all that the mods had.
pub async fn follow(dir: PathBuf, commands: Commands, asks: Receiver<Ask>, shown: Sender<Arc<[Mod]>>) {
    let mut mods = smol::unblock(move || {
        let mut mods = Mods::open(dir, commands);
        mods.take(Ask::Read);
        mods
    }).await;
    let mut last: Arc<[Mod]> = Arc::default();
    loop {
        let now = mods.shown();
        if now != last {
            last = now;
            if shown.send(last.clone()).await.is_err() {
                return;
            }
        }
        let Ok(ask) = asks.recv().await else { return };
        mods = smol::unblock(move || {
            mods.take(ask);
            mods
        }).await;
    }
}

/// Resets the stored mods without starting a live mod session.
pub async fn reset(dir: PathBuf, commands: Commands) -> Result<(), Arc<str>> {
    smol::unblock(move || {
        let (reply, receipt) = smol::channel::bounded(1);
        Mods::open(dir, commands).take(Ask::Reset { reply });
        receipt.try_recv().expect("reset replies after saving")
    }).await
}

/// What outlives a restart, for each mod.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// Lets another viewer notice even an off/on or revoke/regrant between reads.
    epoch: u64,
    allowed: Arc<[Permission]>,
    /// The version of the file that shows: all that it declares is allowed.
    good: Option<String>,
    /// The draft as it was when turned off, or empty if only an explicit Turn on can restore it.
    off: Option<String>,
}

#[derive(PartialEq)]
struct Source {
    text: String,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64),
}

struct Live {
    /// The file as it was last read, or why it was not.
    file: Result<Source, String>,
    generation: Generation,
    /// Unlike the view generation, this survives updates to state.
    version: Generation,
    panels: Arc<[Panel]>,
    state: Map<String, Value>,
    asks: Vec<Permission>,
    error: Option<Arc<str>>,
}

impl Live {
    fn new(file: Result<Source, String>) -> Self {
        Self {
            file, generation: Generation::next(), version: Generation::next(), panels: Arc::default(),
            state: Map::new(), asks: Vec::new(), error: None,
        }
    }

    fn changed_file(&mut self) {
        self.generation = Generation::next();
        self.version = Generation::next();
    }

    fn clear(&mut self) {
        self.changed_file();
        (self.panels, self.state, self.asks, self.error) = Default::default();
    }

    fn source(&self) -> Option<&str> {
        self.file.as_ref().ok().map(|source| source.text.as_str())
    }
}

struct Mods {
    dir: PathBuf,
    commands: Commands,
    kept: Arc<BTreeMap<String, Kept>>,
    /// The disk version before any local changes that have not been saved yet.
    unsaved: Option<Arc<BTreeMap<String, Kept>>>,
    disk_unreadable: bool,
    disk_error: Option<Arc<str>>,
    live: BTreeMap<String, Live>,
    missing_since: BTreeMap<String, Instant>,
    primed: bool,
    /// None while there is no mod to run.
    engine: Option<Engine>,
}

impl Mods {
    /// The mods in `dir`, none read yet, with this version's guide and types for who writes them.
    fn open(dir: PathBuf, commands: Commands) -> Self {
        // Without a guide the mods still run.
        let _ = write_guide(&dir, &commands);
        Self {
            dir, commands, kept: Arc::default(), unsaved: None, disk_unreadable: false, disk_error: None,
            live: BTreeMap::new(), missing_since: BTreeMap::new(), primed: false, engine: None,
        }
    }

    fn take(&mut self, ask: Ask) {
        let locked = if matches!(&ask, Ask::Reset { .. }) {
            fs::create_dir_all(&self.dir).and_then(|()| open_lock(&self.dir))
        } else {
            open_lock(&self.dir)
        };
        let disk = locked.as_ref().map_err(io::Error::to_string)
            .and_then(|_| read_kept(&self.dir).map_err(|error| error.to_string()));
        let fresh = disk.is_ok();
        let mut read_error = None;
        let mut reload = match disk {
            Ok(disk) => self.sync_kept(disk),
            Err(error) => {
                read_error = Some(error);
                BTreeSet::new()
            }
        };
        if self.disk_unreadable != !fresh {
            self.disk_unreadable = !fresh;
            reload.extend(self.live.keys().cloned());
        }
        let resetting = matches!(ask, Ask::Reset { .. });
        let scan = resetting || matches!(ask, Ask::Read) || !reload.is_empty();
        if scan {
            self.read(reload, resetting, fresh);
        }
        let mut action = None;
        let mut reset = None;
        match ask {
            Ask::Read => {}
            Ask::Allow { name, generation, permissions } if fresh => {
                if !scan { self.refresh(&name, true); }
                if self.current(&name, generation).is_some_and(|live| !live.asks.is_empty() && exact_permissions(&live.asks, &permissions)) {
                    self.load(&name, Some(&permissions));
                }
            }
            Ask::Activate { name, generation, press, reply } if fresh => {
                if !scan { self.refresh(&name, true); }
                if let Some(ready) = self.current(&name, generation)
                    .and_then(|live| press.activate(&live.panels).map(|act| (live.version, act)))
                {
                    action = Some((reply, ready));
                }
            }
            Ask::Change { name, generation, changes } if fresh => {
                if !scan { self.refresh(&name, true); }
                if self.current(&name, generation).is_some_and(|live| !live.panels.is_empty()) {
                    self.change(&name, changes);
                }
            }
            Ask::Complete { name, version, key, value } if fresh => {
                if !scan { self.refresh(&name, true); }
                if !self.is_off(&name)
                    && self.live.get(&*name).is_some_and(|live| live.version == version && !live.panels.is_empty())
                {
                    self.change(&name, Map::from_iter([(key, value)]));
                }
            }
            Ask::Revoke { name } if self.live.contains_key(&*name) || self.kept.contains_key(&*name) => {
                if !scan { self.refresh(&name, false); }
                self.keep(&name, |kept| {
                    kept.epoch = kept.epoch.wrapping_add(1);
                    (kept.allowed, kept.good) = Default::default();
                });
                if let Some(live) = self.live.get_mut(&*name) {
                    live.clear();
                    if fresh { self.load(&name, None); }
                }
            }
            Ask::Turn { name, on: true } if fresh => {
                if !scan { self.refresh(&name, true); }
                if self.is_off(&name) {
                    self.keep(&name, |kept| {
                        kept.epoch = kept.epoch.wrapping_add(1);
                        kept.off = None;
                    });
                    self.load(&name, None);
                }
            }
            Ask::Turn { name, on: false } => {
                if !scan { self.refresh(&name, false); }
                self.turn_off(&name, false);
            }
            Ask::Reset { reply } => {
                let names: Vec<_> = self.live.keys().chain(self.kept.keys().filter(|name| !self.live.contains_key(*name)))
                    .cloned().collect();
                for name in names { self.turn_off(&name, true); }
                reset = Some(reply);
            }
            _ => {}
        }
        if fresh && self.unsaved.is_some() {
            match replace(&self.dir, KEPT, |file| serde_json::to_writer(file, &*self.kept).map_err(io::Error::from)) {
                Ok(()) => self.unsaved = None,
                Err(error) => read_error = Some(error.to_string()),
            }
        }
        self.disk_error = read_error.map(|error| format!("{KEPT}: {error}. Changes are not saved").into());
        if let Some((reply, act)) = action {
            let _ = reply.try_send(act);
        }
        if let Some(reply) = reset {
            let _ = reply.try_send(self.disk_error.clone().map_or(Ok(()), Err));
        }
    }

    fn current(&self, name: &str, generation: Generation) -> Option<&Live> {
        self.live.get(name).filter(|live| live.generation == generation && !self.is_off(name))
    }

    /// How the mods are now, by name.
    fn shown(&self) -> Arc<[Mod]> {
        self.live.iter().map(|(name, live)| Mod {
            name: name.as_str().into(),
            generation: live.generation,
            on: !self.is_off(name),
            panels: live.panels.clone(),
            permissions: self.kept.get(name).map_or_else(Arc::default, |kept| kept.allowed.clone()),
            asks: live.asks.clone(),
            error: self.disk_error.clone().or_else(|| live.error.clone()),
        }).collect()
    }

    fn read(&mut self, reload: BTreeSet<String>, resetting: bool, fresh: bool) {
        let files = files(&self.dir);
        if fresh && !resetting {
            let now = Instant::now();
            let gone: Vec<_> = self.kept.keys().filter(|name| !files.contains_key(*name)
                && Path::new(name).file_name() == Some(std::ffi::OsStr::new(name))
                && fs::symlink_metadata(self.dir.join(format!("{name}.js"))).is_err_and(|error| error.kind() == io::ErrorKind::NotFound))
                .cloned().collect();
            for name in gone { self.observed_missing(&name, now); }
            self.primed = true;
        }
        self.live.retain(|name, _| files.contains_key(name));
        for (name, file) in files {
            if fresh && self.missing_since.remove(&name).is_some_and(|since| since.elapsed() >= SAVE_GAP) {
                self.forget(&name);
            }
            let changed = reload.contains(&name);
            match self.live.get_mut(&name) {
                Some(live) if !changed && live.file == file => continue,
                Some(live) => {
                    live.file = file;
                    if changed || !fresh {
                        live.clear();
                    } else {
                        live.changed_file();
                    }
                }
                None => drop(self.live.insert(name.clone(), Live::new(file))),
            }
            if fresh && !resetting { self.load(&name, None); }
        }
        if self.live.is_empty() {
            self.engine = None;
        }
    }

    fn refresh(&mut self, name: &str, load: bool) {
        let Some(live) = self.live.get_mut(name) else { return };
        if live.file.as_ref().is_err_and(|error| error == TOO_MANY) { return; }
        let file = source(&self.dir.join(format!("{name}.js")));
        let Some(file) = file else {
            self.live.remove(name);
            self.observed_missing(name, Instant::now());
            if self.live.is_empty() { self.engine = None; }
            return;
        };
        if live.file != file {
            live.file = file;
            live.changed_file();
            if load { self.load(name, None); }
        }
    }

    /// If the draft cannot show, retain the last good panels and their state.
    fn load(&mut self, name: &str, approval: Option<&[Permission]>) {
        if self.is_off(name) { return; }
        let live = &self.live[name];
        let file = live.file.as_ref().map(|source| source.text.clone()).map_err(Clone::clone);
        let mut asks = Vec::new();
        let mut error = None;
        match file.and_then(|source| Ok((self.run(&source, &Map::new())?, source))) {
            Ok((described, source)) => {
                for permission in self.missing(name, &described) {
                    if !asks.contains(permission) { asks.push(permission.clone()); }
                }
                if asks.is_empty() || approval.is_some_and(|approved| exact_permissions(&asks, approved)) {
                    if self.kept.get(name).and_then(|kept| kept.good.as_deref()) != Some(source.as_str()) {
                        self.live.get_mut(name).unwrap().changed_file();
                    }
                    self.keep(name, |kept| {
                        if kept.allowed.as_ref() != described.permissions || kept.off.is_some() {
                            kept.epoch = kept.epoch.wrapping_add(1);
                            kept.allowed = Arc::from(described.permissions.as_slice());
                        }
                        (kept.good, kept.off) = (Some(source), None);
                    });
                    self.show(name, described, Map::new());
                    let live = self.live.get_mut(name).unwrap();
                    if !live.asks.is_empty() {
                        live.asks.clear();
                        live.generation = Generation::next();
                    }
                    live.error = None;
                    return;
                }
            }
            Err(fault) => error = Some(fault.into()),
        }
        let live = self.live.get_mut(name).unwrap();
        if live.asks != asks {
            live.generation = Generation::next();
            live.asks = asks;
        }
        live.error = error;
        if live.panels.is_empty()
            && let Some(kept) = self.kept.get(name).filter(|kept| kept.off.is_none())
            && let Some(good) = kept.good.clone()
            && let Ok(described) = self.run(&good, &Map::new())
            && self.missing(name, &described).next().is_none()
        {
            self.show(name, described, Map::new());
        }
    }

    fn change(&mut self, name: &str, changes: Map<String, Value>) {
        let Some(good) = self.kept.get(name).and_then(|kept| kept.good.clone()) else { return };
        let mut state = self.live[name].state.clone();
        state.extend(changes);
        let error = match self.run(&good, &state) {
            Ok(described) if self.missing(name, &described).next().is_none() => {
                self.show(name, described, state);
                let live = self.live.get_mut(name).unwrap();
                if live.source() == Some(&good) { live.error = None; }
                return;
            }
            Ok(_) => "its permissions changed while it ran".into(),
            Err(error) => error.into(),
        };
        self.live.get_mut(name).unwrap().error = Some(error);
    }

    fn run(&mut self, source: &str, state: &Map<String, Value>) -> Result<Described, String> {
        let mut serialized = Vec::new();
        serde_json::to_writer(Limited::new(&mut serialized, STATE as u64), state)
            .map_err(|error| if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) {
                format!("its state is over {STATE} bytes")
            } else {
                error.to_string()
            })?;
        let engine = match &mut self.engine {
            Some(engine) => engine,
            none => none.insert(Engine::new()?),
        };
        let state = std::str::from_utf8(&serialized).expect("JSON is UTF-8");
        Described::read(&engine.describe(source, state)?, &self.commands)
    }

    fn missing<'a>(&'a self, name: &str, described: &'a Described) -> impl Iterator<Item = &'a Permission> {
        let allowed = self.kept.get(name).map_or(&[][..], |kept| kept.allowed.as_ref());
        described.permissions.iter().filter(|permission| !allowed.contains(permission))
    }

    fn show(&mut self, name: &str, described: Described, state: Map<String, Value>) {
        let live = self.live.get_mut(name).unwrap();
        if *live.panels != described.panels || live.state != state {
            live.generation = Generation::next();
            (live.panels, live.state) = (described.panels.into(), state);
        }
    }

    fn is_off(&self, name: &str) -> bool {
        self.live.get(name).is_some_and(|live| {
            self.kept.get(name).and_then(|kept| kept.off.as_deref())
                .is_some_and(|off| off.is_empty() || live.source() == Some(off))
        })
    }

    fn turn_off(&mut self, name: &str, resetting: bool) {
        let live = self.live.get(name);
        let kept = self.kept.get(name);
        if live.is_none() && kept.is_none() { return; }
        if kept.and_then(|kept| kept.off.as_deref()) == Some("") { return; }
        let file = if resetting {
            String::new()
        } else {
            live.and_then(Live::source).unwrap_or_default().to_owned()
        };
        self.keep(name, |kept| {
            kept.epoch = kept.epoch.wrapping_add(1);
            kept.off = Some(file);
        });
        if let Some(live) = self.live.get_mut(name) { live.clear(); }
    }

    fn keep(&mut self, name: &str, change: impl FnOnce(&mut Kept)) {
        let old = self.kept.get(name);
        let mut next = old.cloned().unwrap_or_default();
        change(&mut next);
        if old != Some(&next) {
            self.unsaved.get_or_insert_with(|| self.kept.clone());
            Arc::make_mut(&mut self.kept).insert(name.to_owned(), next);
        }
    }

    fn observed_missing(&mut self, name: &str, now: Instant) {
        if !self.kept.contains_key(name) { return; }
        // Editors can briefly move an old file away before writing its replacement.
        let expired = !self.primed || now.duration_since(*self.missing_since.entry(name.to_owned()).or_insert(now)) >= SAVE_GAP;
        if expired { self.forget(name); }
    }

    fn forget(&mut self, name: &str) {
        self.missing_since.remove(name);
        match self.kept.get(name) {
            // Forget the grant, not the user's request to keep the mod off.
            Some(kept) if kept.off.as_deref() == Some("") => self.keep(name, |kept| {
                if !kept.allowed.is_empty() || kept.good.is_some() {
                    kept.epoch = kept.epoch.wrapping_add(1);
                    (kept.allowed, kept.good) = Default::default();
                }
            }),
            Some(_) => {
                self.unsaved.get_or_insert_with(|| self.kept.clone());
                Arc::make_mut(&mut self.kept).remove(name);
            }
            None => {}
        }
    }

    fn sync_kept(&mut self, disk: BTreeMap<String, Kept>) -> BTreeSet<String> {
        let base = self.unsaved.as_deref().unwrap_or(&self.kept);
        if base == &disk { return BTreeSet::new(); }
        let reload = self.live.keys().filter(|name| base.get(*name) != disk.get(*name)).cloned().collect();
        let disk = Arc::new(disk);
        let mut merged = disk.clone();
        if self.unsaved.is_some() {
            for name in base.keys().filter(|name| !self.kept.contains_key(*name)) {
                Arc::make_mut(&mut merged).remove(name);
            }
            for (name, local) in self.kept.iter() {
                let old = base.get(name);
                if old == Some(local) { continue; }
                if old == merged.get(name) {
                    Arc::make_mut(&mut merged).insert(name.clone(), local.clone());
                } else if old.map_or(0, |old| old.epoch) != local.epoch {
                    // Do not replay a volatile grant over a concurrent permission change.
                    let theirs = Arc::make_mut(&mut merged).entry(name.clone()).or_default();
                    theirs.allowed = theirs.allowed.iter().filter(|permission| local.allowed.contains(permission)).cloned().collect();
                    theirs.good = None;
                    if local.off.is_some() { theirs.off.clone_from(&local.off); }
                    theirs.epoch = theirs.epoch.max(local.epoch).wrapping_add(1);
                }
            }
        }
        self.unsaved = (merged != disk).then_some(disk);
        self.kept = merged;
        reload
    }
}

fn exact_permissions(pending: &[Permission], approved: &[Permission]) -> bool {
    pending.len() == approved.len() && pending.iter().all(|permission| approved.contains(permission))
}

/// Read only the first mods by name, plus one name for the limit warning.
fn files(dir: &Path) -> BTreeMap<String, Result<Source, String>> {
    let mut named = BTreeMap::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(name) = path.file_stem().and_then(|name| name.to_str()).filter(|name| !name.starts_with('.')) else { continue };
        if path.extension().is_some_and(|ext| ext == "js") {
            named.insert(name.to_owned(), path);
            if named.len() > MODS + 1 { named.pop_last(); }
        }
    }
    named.into_iter().enumerate().filter_map(|(i, (name, path))| {
        let source = if i < MODS { source(&path)? } else { Err(TOO_MANY.into()) };
        Some((name, source))
    }).collect()
}

fn source(path: &Path) -> Option<Result<Source, String>> {
    match read_bytes(path, FILE) {
        Ok((bytes, metadata)) => Some(String::from_utf8(bytes).map(|text| Source {
            text,
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            },
        }).map_err(|error| error.to_string())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => Some(Err(error.to_string())),
    }
}

fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

fn open_lock(dir: &Path) -> io::Result<File> {
    let lock = private_file().read(true).write(true).create(true).truncate(false).open(dir.join(".lock"))?;
    if !lock.metadata()?.is_file() { return Err(io::ErrorKind::InvalidInput.into()); }
    lock.lock()?;
    Ok(lock)
}

fn read_bytes(path: &Path, limit: u64) -> io::Result<(Vec<u8>, fs::Metadata)> {
    let file = private_file().read(true).open(path)?;
    let meta = file.metadata()?;
    let too_large = || io::Error::new(io::ErrorKind::FileTooLarge, format!("not a file of up to {limit} bytes"));
    if !meta.is_file() || meta.len() > limit { return Err(too_large()); }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit { return Err(too_large()); }
    Ok((bytes, meta))
}

/// What is kept in `dir`. A file that says nothing valid allows nothing.
fn read_kept(dir: &Path) -> io::Result<BTreeMap<String, Kept>> {
    match read_bytes(&dir.join(KEPT), KEPT_BYTES) {
        Ok((bytes, _)) => {
            let mut kept = serde_json::from_slice::<BTreeMap<String, Kept>>(&bytes).unwrap_or_default();
            for stored in kept.values_mut() {
                if stored.good.as_ref().is_some_and(|source| source.len() as u64 > FILE) { stored.good = None; }
            }
            Ok(kept)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error),
    }
}

struct Limited<W>(W, u64);

impl<W: Write> Limited<W> {
    fn new(write: W, limit: u64) -> Self { Self(write, limit) }
}

impl<W: Write> Write for Limited<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.1 { return Err(io::ErrorKind::FileTooLarge.into()); }
        let written = self.0.write(bytes)?;
        self.1 -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> { self.0.flush() }
}

fn replace(dir: &Path, name: &str, write: impl FnOnce(Limited<&mut File>) -> io::Result<()>) -> io::Result<()> {
    let new = dir.join(format!("{name}.{}.new", std::process::id()));
    let mut file = private_file().write(true).create_new(true).open(&new)?;
    let result = write(Limited::new(&mut file, KEPT_BYTES)).and_then(|()| file.sync_all());
    drop(file);
    result.and_then(|()| fs::rename(&new, dir.join(name))).inspect_err(|_| drop(fs::remove_file(&new)))
}

/// Writes this version's guide and types into `dir`, if they are not there.
fn write_guide(dir: &Path, commands: &Commands) -> io::Result<()> {
    let union = |names: &mut dyn Iterator<Item = &str>| names.map(|name| format!("\n  | {name:?}")).collect::<String>();
    let types = include_str!("easl.d.ts")
        .replace(" \"COMMANDS\"", &union(&mut commands.iter().map(|(name, _)| *name)))
        .replace(" \"METHODS\"", &union(&mut CALLS.iter().map(|(name, ..)| *name)));
    fs::create_dir_all(dir)?;
    for (name, text) in [("AGENTS.md", include_str!("guide.md")), ("easl.d.ts", &types)] {
        let text = text.replace("EASL_VERSION", env!("CARGO_PKG_VERSION"));
        if !read_bytes(&dir.join(name), text.len() as u64).is_ok_and(|(bytes, _)| bytes == text.as_bytes()) {
            replace(dir, name, |mut file| file.write_all(text.as_bytes()))?;
        }
    }
    Ok(())
}
