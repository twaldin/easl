use super::icons;
use super::style::{self, control};
use super::{ChromeTextSize, LIST_ROW, Viewer, chrome_heading, input_handler, list_row, modal, short_line};
use crate::answering::Pasted;
use crate::clipboard;
use crate::daemon_spawn::{self, Daemon, Installed, PROBE_TIMEOUT};
use crate::palette::{BOARD, DONE, ERROR, FOCUS_RING, HAIRLINE, HIGHLIGHT, INK, MUTED, PANEL, RAISED, rgb, tint};
use crate::settings::Settings;
use super::board_tabs::Last;
use crate::text_input::{self, Commit, Composition, Key, LINE, LINE_BYTES, TextInput, Waiting};
#[cfg(unix)]
use crate::{Launch, Source};
use easl_desktop::{BoardTarget, Link, Relay};
use gpui::{
    BoxShadow, Context, Div, Keystroke, MouseButton, MouseDownEvent, ScrollHandle, SharedString, Task, Window, div, point, prelude::*, px,
};
use serde::{Deserialize, Serialize};
use smol::channel::{Receiver, Sender};
use std::{
    env, fs,
    io::{self, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
};

const RECENT_LIMIT: usize = 12;
const RECENT_BYTES: u64 = 64 * 1024;
const DEFAULT_SSH_SOCKET: &str = "~/.local/state/easl/easl.sock";
#[cfg(target_os = "macos")]
const MAC_APP_HOME: &str = "Library/Application Support/Easl";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum HostKey {
    Local {
        socket: PathBuf,
    },
    Ssh {
        target: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        socket: Option<String>,
    },
    SshSubsystem {
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subsystem: Option<String>,
    },
    // Arbitrary command arguments can be credentials. Re-enter the command to reuse this row.
    Relay,
}

impl HostKey {
    fn of(link: &Link) -> Option<Self> {
        match link {
            #[cfg(unix)]
            Link::Socket(socket) => Some(Self::Local { socket: socket.clone() }),
            Link::Relay(relay) => {
                #[cfg(windows)]
                if let Some(socket) = relay.local_socket() {
                    return Some(Self::Local { socket: socket.to_owned() });
                }
                relay.ssh_endpoint()
                    .map(|(target, socket)| Self::ssh(target, socket))
                    .or_else(|| {
                        relay.ssh_subsystem_endpoint()
                            .map(|(target, subsystem)| Self::ssh_subsystem(target, subsystem))
                    })
            }
        }
    }

    fn ssh(target: &str, socket: &str) -> Self {
        Self::Ssh {
            target: target.into(),
            socket: (!socket.is_empty() && socket != DEFAULT_SSH_SOCKET).then(|| socket.into()),
        }
    }

    fn ssh_subsystem(target: &str, subsystem: &str) -> Self {
        Self::SshSubsystem {
            target: target.into(),
            subsystem: (!subsystem.is_empty() && subsystem != Relay::SSH_SUBSYSTEM)
                .then(|| subsystem.into()),
        }
    }

    /// What to call this machine, if nothing better is known: neither who signs in there nor its port.
    fn title(&self) -> &str {
        match self {
            Self::Local { .. } => Method::Local.label(),
            Self::Ssh { target, .. } | Self::SshSubsystem { target, .. } => machine(target),
            Self::Relay => "Custom Connection",
        }
    }

    /// Where it is, if that is more than its name says.
    pub(super) fn address(&self) -> Option<&str> {
        match self {
            Self::Ssh { target, .. } | Self::SshSubsystem { target, .. } => Some(target),
            _ => None,
        }
    }

    /// The way to this host. A custom relay takes its `command`, which nothing keeps.
    pub(super) fn build(&self, command: &str) -> Result<Link, String> {
        match self {
            #[cfg(unix)]
            Self::Local { socket } => Ok(Link::Socket(socket.clone())),
            #[cfg(windows)]
            Self::Local { socket } => daemon_spawn::link(socket),
            Self::Ssh { target, socket } => {
                Relay::ssh("ssh", target, socket.as_deref()).map(Link::Relay)
            }
            Self::SshSubsystem { target, subsystem } => {
                Relay::ssh_subsystem("ssh", target, subsystem.as_deref()).map(Link::Relay)
            }
            Self::Relay => Relay::command(command).map(Link::Relay),
        }
    }
}

/// The machine of an SSH `target`: `ssh://user@machine:22` or `user@machine`.
fn machine(target: &str) -> &str {
    let whole = target.strip_prefix("ssh://").unwrap_or(target);
    let place = whole.rsplit_once('@').map_or(whole, |(_, place)| place);
    if let Some((address, _)) = place.strip_prefix('[').and_then(|place| place.split_once(']')) {
        return address;
    }
    match place.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') && port.bytes().all(|byte| byte.is_ascii_digit()) => name,
        _ => place,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Recent {
    #[serde(flatten)]
    pub(super) host: HostKey,
    /// What a machine that is reached by a bare address calls itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    board: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    roots: Vec<String>,
}

impl Recent {
    pub(super) fn title(&self) -> &str {
        self.name.as_deref().unwrap_or(self.host.title())
    }
}

pub(super) fn absolute(var: &str) -> Option<PathBuf> {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

pub(crate) fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("EASL_DESKTOP_CONFIG_DIR") {
        let dir = PathBuf::from(dir);
        return dir.is_absolute().then_some(dir);
    }
    #[cfg(target_os = "windows")]
    let dir = absolute("APPDATA")?.join("EaslDesktop");
    #[cfg(target_os = "macos")]
    let dir = absolute("HOME")?.join("Library/Application Support/EaslDesktop");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let dir = absolute("XDG_CONFIG_HOME")
        .or_else(|| absolute("HOME").map(|p| p.join(".config")))?
        .join("easl-desktop");
    Some(dir)
}

// Keep the original default shortcut path; a custom config directory owns every preference.
pub(super) fn shortcuts_path(dir: &Path) -> PathBuf {
    if env::var_os("EASL_DESKTOP_CONFIG_DIR").is_some() {
        dir.join("shortcuts.json")
    } else {
        dir.with_file_name("easl").join("shortcuts.json")
    }
}

pub(super) fn read_preference(dir: &Path, name: &str) -> Option<u16> {
    let mut value = [0; 4];
    let n = fs::File::open(dir.join(name)).ok()?.read(&mut value).ok()?;
    if n == value.len() || !value[..n].iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(&value[..n]).ok()?.parse().ok()
}

pub(super) fn write_preference(dir: &Path, name: &str, value: u16) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    atomic_private_write(&dir.join(name), dir, value.to_string().as_bytes())
}

fn load_recents(path: &Path) -> io::Result<Vec<Recent>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        #[cfg(target_os = "macos")]
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(absolute("HOME").map(|home| mac_app_hosts(&home.join(MAC_APP_HOME))).unwrap_or_default());
        }
        #[cfg(not(target_os = "macos"))]
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(RECENT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > RECENT_BYTES {
        return Ok(Vec::new());
    }
    let mut entries: Vec<Recent> = serde_json::from_slice(&bytes).unwrap_or_default();
    entries.truncate(RECENT_LIMIT);
    Ok(entries)
}

/// The machines that the Mac app connected to, as it keeps them in `home`, newest first.
#[cfg(any(target_os = "macos", test))]
fn mac_app_hosts(home: &Path) -> Vec<Recent> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Host {
        name: String,
        ssh_target: String,
        socket_path: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Board {
        ssh_target: String,
        board: String,
    }
    fn read<T: serde::de::DeserializeOwned>(path: PathBuf) -> Vec<T> {
        fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }
    let boards: Vec<Board> = read(home.join("remote-boards.json"));
    read(home.join("remote-hosts.json")).into_iter().map(|Host { name, ssh_target, socket_path }| Recent {
        host: HostKey::ssh(&ssh_target, &socket_path),
        name: Some(name),
        board: boards.iter().find(|board| board.ssh_target == ssh_target).map(|board| board.board.clone()),
        roots: Vec::new(),
    }).collect()
}

fn read_recents(path: &Path) -> Vec<Recent> {
    // Windows filesystems may not replace an open destination, even with delete sharing.
    #[cfg(windows)]
    let Ok(_lock) = open_recents_lock(path).and_then(|lock| {
        lock.lock_shared()?;
        Ok(lock)
    }) else {
        return Vec::new();
    };
    load_recents(path).unwrap_or_default()
}

pub(super) fn private_write_options() -> fs::OpenOptions {
    let mut options = fs::OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn open_recents_lock(path: &Path) -> io::Result<fs::File> {
    // Keep the lockfile across writes so every process locks the same file.
    private_write_options()
        .read(true)
        .create(true)
        .truncate(false)
        .open(path.with_file_name("recent.lock"))
}

fn record_recent(path: &Path, mut recent: Recent) -> io::Result<()> {
    update_recents(path, |entries| {
        if entries.first().is_some_and(|old| {
            old.host == recent.host
                && old.board == recent.board
                && (recent.name.is_none() || recent.name == old.name)
                && (recent.roots.is_empty() || recent.roots.first() == old.roots.first())
        }) {
            return false;
        }
        if matches!(recent.host, HostKey::Local { .. })
            && let Some(old) = entries.iter_mut().find(|row| row.host == recent.host)
        {
            if let Some(root) = recent.roots.first() {
                old.roots.retain(|path| path != root);
            }
            recent.roots.append(&mut old.roots);
            recent.roots.truncate(RECENT_LIMIT);
        }
        if let Some(old) = entries.iter().position(|row| row.host == recent.host) {
            let old = entries.remove(old);
            recent.name = recent.name.take().or(old.name);
        }
        entries.insert(0, recent);
        entries.truncate(RECENT_LIMIT);
        true
    })
}

fn update_recents(path: &Path, update: impl FnOnce(&mut Vec<Recent>) -> bool) -> io::Result<()> {
    let dir = path.parent().expect("recent.json has a config directory");
    fs::create_dir_all(dir)?;
    let lock = open_recents_lock(path)?;
    lock.lock()?;
    let mut entries = load_recents(path)?;
    if update(&mut entries) {
        store_recents(path, dir, &entries)?;
    }
    Ok(())
}

fn store_recents(path: &Path, dir: &Path, entries: &[Recent]) -> io::Result<()> {
    let bytes = serde_json::to_vec(entries)?;
    if bytes.len() as u64 > RECENT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "recent hosts exceed size limit",
        ));
    }
    atomic_private_write(path, dir, &bytes)
}

pub(crate) fn atomic_private_write(path: &Path, dir: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path.file_name().expect("config file has a name").to_string_lossy();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let temp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        stamp.as_nanos()
    ));
    let mut file = private_write_options().create_new(true).open(&temp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn forget_recent(path: &Path, host: &HostKey) -> io::Result<()> {
    update_recents(path, |entries| {
        let count = entries.len();
        entries.retain(|row| row.host != *host);
        entries.len() != count
    })
}

enum RecentOp {
    Record(Recent),
    Forget(HostKey),
    Refresh(Sender<Vec<Recent>>),
}

struct Recents(Sender<RecentOp>);

impl Recents {
    fn new(mut path: PathBuf) -> Self {
        let (send, ops) = smol::channel::unbounded();
        // Accepted saves outlive the sheet and window, but are not part of app shutdown.
        smol::spawn(async move {
            while let Ok(op) = ops.recv().await {
                path = smol::unblock(move || {
                    match op {
                        RecentOp::Record(recent) => {
                            if let Err(error) = record_recent(&path, recent) {
                                eprintln!("Couldn't save recent hosts: {error}");
                            }
                        }
                        RecentOp::Forget(host) => {
                            if let Err(error) = forget_recent(&path, &host) {
                                eprintln!("Couldn't save recent hosts: {error}");
                            }
                        }
                        RecentOp::Refresh(reply) => {
                            let _ = reply.try_send(read_recents(&path));
                        }
                    }
                    path
                })
                .await;
            }
        })
        .detach();
        Self(send)
    }

    fn record(&self, recent: Recent) {
        let _ = self.0.try_send(RecentOp::Record(recent));
    }

    fn refresh(&self) -> Receiver<Vec<Recent>> {
        let (send, reply) = smol::channel::bounded(1);
        let _ = self.0.try_send(RecentOp::Refresh(send));
        reply
    }
}

#[derive(Default)]
struct Local {
    path: Option<PathBuf>,
    ready: bool,
    /// What a local host that does not run yet would need.
    installed: Installed,
}

enum LocalRequest {
    Probe,
    Connect,
    #[cfg(windows)]
    Recent { socket: PathBuf, board: Option<String> },
}

impl Local {
    fn detect() -> Self {
        Self::probe(absolute("EASL_SOCKET"), Self::default_path())
    }

    fn default_path() -> Option<PathBuf> {
        absolute("EASL_HOME")
            .map(|home| home.join("easl.sock"))
            .or_else(|| {
                #[cfg(target_os = "macos")]
                let default = absolute("HOME")
                    .map(|home| home.join(MAC_APP_HOME).join("easl.sock"));
                #[cfg(all(unix, not(target_os = "macos")))]
                let default = absolute("XDG_STATE_HOME")
                    .or_else(|| absolute("HOME").map(|home| home.join(".local/state")))
                    .map(|state| state.join("easl/easl.sock"));
                #[cfg(windows)]
                let default = absolute("LOCALAPPDATA")
                    .or_else(|| {
                        env::home_dir()
                            .filter(|home| home.is_absolute())
                            .map(|home| home.join("AppData").join("Local"))
                    })
                    .map(|state| state.join("easl").join("easl.sock"));
                default
            })
    }

    fn probe(hint: Option<PathBuf>, default: Option<PathBuf>) -> Self {
        for path in hint
            .iter()
            .chain(default.iter().filter(|p| Some(*p) != hint.as_ref()))
        {
            if daemon_spawn::ready(path, PROBE_TIMEOUT) {
                return Self {
                    path: Some(path.clone()),
                    ready: true,
                    ..Self::default()
                };
            }
        }
        Self {
            path: default,
            ready: false,
            installed: Installed::here(),
        }
    }
}

/// What the user can act on in a link's `error`: ssh's own words, if it said any.
fn reason(error: &str) -> &str {
    error.split_once("relay said: ").map_or(error, |(_, said)| said)
}

/// Finds the easld at `socket`, and starts the default one if that is the one it is.
fn reach_local(socket: &Path, daemon: &Daemon) -> Result<(), String> {
    #[cfg(windows)]
    if Local::default_path().as_deref() == Some(socket) {
        return daemon.start(socket);
    }
    #[cfg(unix)]
    let default = Local::default_path().as_deref() == Some(socket);
    if daemon_spawn::ready(socket, PROBE_TIMEOUT) {
        // One that stayed may be of an older version of the app, and this may come before the
        // `tend` of the app's start: `start` sees to it then.
        #[cfg(unix)]
        if default {
            return daemon.start(socket);
        }
        return Ok(());
    }
    #[cfg(unix)]
    if Local::detect().path.as_deref() == Some(socket) {
        return daemon.start(socket);
    }
    Err(format!("Nothing answers at {}.", socket.display()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Local,
    Ssh,
    SshSubsystem,
    Relay,
}

impl Method {
    const ALL: [Self; 4] = [Self::Local, Self::Ssh, Self::SshSubsystem, Self::Relay];

    fn label(self) -> &'static str {
        match self {
            Self::Local => "This Computer",
            Self::Ssh => "Over SSH",
            Self::SshSubsystem => "SSH Subsystem",
            Self::Relay => "Command",
        }
    }

    fn fields(self) -> &'static [FieldName] {
        match self {
            Self::Local => &[],
            Self::Ssh => &[FieldName::Target, FieldName::Socket],
            Self::SshSubsystem => &[FieldName::Target, FieldName::Subsystem],
            Self::Relay => &[FieldName::Command],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldName {
    Target,
    Socket,
    Subsystem,
    Command,
}

impl FieldName {
    fn label(self) -> &'static str {
        match self {
            Self::Target => "Machine",
            Self::Socket => "Socket (optional)",
            Self::Subsystem => "Subsystem (optional)",
            Self::Command => "Command",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Target => "user@host",
            Self::Socket => DEFAULT_SSH_SOCKET,
            Self::Subsystem => Relay::SSH_SUBSYSTEM,
            Self::Command => "wsl.exe -e nc -U -N /path/to/easl.sock",
        }
    }
}

struct Field {
    input: TextInput,
    composition: Composition,
    waiting: Waiting<TextInput>,
}

impl Default for Field {
    fn default() -> Self {
        Self {
            input: TextInput::limited(String::new(), LINE, LINE_BYTES),
            composition: Composition::default(),
            waiting: Waiting::default(),
        }
    }
}

impl Field {
    fn commit(&mut self, result: Commit) -> bool {
        match result {
            Commit::Type(at, text) => {
                self.waiting.type_text(&mut self.input, at, &text);
                true
            }
            Commit::Kept(changed) => changed,
        }
    }

    fn pasted(&mut self, id: u64, text: Option<String>) -> bool {
        let mut keep = self.composition.held();
        let changed = self
            .waiting
            .came(&mut self.input, id, text, keep.as_mut_slice())
            .is_some_and(|heard| heard.changed);
        self.composition.moved(&self.input, keep) || changed
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Method(Method),
    Field(FieldName),
    Submit,
    Recent(usize),
}

#[cfg_attr(windows, allow(dead_code))]
pub(super) struct Connect {
    local: Local,
    recents: Vec<Recent>,
    recent_revision: u64,
    scroll: ScrollHandle,
    method: Method,
    switching: bool,
    focus: Focus,
    fields: [Field; 4],
    session: u64,
    pending: bool,
    /// It stands in for the last host, which did not answer, and nobody has touched it: it goes
    /// once that host does.
    waiting: bool,
    error: Option<String>,
    relay_board: Option<String>,
}

impl Drop for Connect {
    fn drop(&mut self) {
        clipboard::abandon(self.session);
    }
}

impl Connect {
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn fixture_recent_socket(&mut self, socket: &str) {
        self.recents.push(Recent {
            host: HostKey::Local { socket: socket.into() },
            name: None,
            board: Some("brd_keyboard".into()),
            roots: Vec::new(),
        });
    }

    fn new(local: Local, session: u64, switching: bool) -> Self {
        Self {
            local,
            recents: Vec::new(),
            recent_revision: 0,
            session,
            switching,
            scroll: ScrollHandle::new(),
            method: Method::Local,
            focus: Focus::Method(Method::Local),
            fields: Default::default(),
            pending: false,
            waiting: false,
            error: None,
            relay_board: None,
        }
    }

    /// Fills in `host`, so that Enter tries it again.
    fn fill(&mut self, host: &HostKey) {
        match host {
            HostKey::Local { .. } => self.select(Method::Local),
            HostKey::Ssh { target, socket } => {
                self.select(Method::Ssh);
                for (name, text) in [(FieldName::Target, Some(target)), (FieldName::Socket, socket.as_ref())] {
                    self.fields[name as usize].input =
                        TextInput::limited(text.cloned().unwrap_or_default(), LINE, LINE_BYTES);
                }
            }
            HostKey::SshSubsystem { target, subsystem } => {
                self.select(Method::SshSubsystem);
                for (name, text) in [(FieldName::Target, Some(target)), (FieldName::Subsystem, subsystem.as_ref())] {
                    self.fields[name as usize].input =
                        TextInput::limited(text.cloned().unwrap_or_default(), LINE, LINE_BYTES);
                }
            }
            // Its command is the one thing to enter.
            HostKey::Relay => return self.select(Method::Relay),
        }
        self.focus(Focus::Submit);
    }

    fn focused(&self) -> Option<FieldName> {
        match self.focus {
            Focus::Field(name) if !self.pending => Some(name),
            _ => None,
        }
    }

    pub(super) fn input(&self) -> Option<(&TextInput, &Composition)> {
        let field = &self.fields[self.focused()? as usize];
        Some((&field.input, &field.composition))
    }

    pub(super) fn type_text(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        let Some(name) = self.focused() else {
            return false;
        };
        self.waiting = false;
        let field = &mut self.fields[name as usize];
        let result = field.composition.commit(&field.input, range, text);
        field.commit(result)
    }

    pub(super) fn compose(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) -> bool {
        let Some(name) = self.focused() else {
            return false;
        };
        self.waiting = false;
        let field = &mut self.fields[name as usize];
        field.composition.mark(
            &field.input,
            range,
            text,
            selected,
            cfg!(target_os = "macos"),
        )
    }

    pub(super) fn uncompose(&mut self, accept: bool) -> bool {
        let Some(name) = self.focused() else {
            return false;
        };
        let field = &mut self.fields[name as usize];
        if !accept {
            return field.composition.unmark();
        }
        let result = field.composition.accept(&field.input);
        field.commit(result)
    }

    fn focus(&mut self, focus: Focus) {
        self.waiting = false;
        self.uncompose(false);
        self.focus = focus;
        if let Focus::Recent(row) = focus {
            self.scroll.scroll_to_item(row);
        }
    }

    fn select(&mut self, method: Method) {
        self.method = method;
        self.error = None;
        self.relay_board = None;
        self.focus(
            method
                .fields()
                .first()
                .map_or(Focus::Submit, |&name| Focus::Field(name)),
        );
    }

    fn tab(&mut self, back: bool) {
        let rows = self.recents.len();
        let fields = self.method.fields();
        let mut order = Method::ALL
            .into_iter()
            .map(Focus::Method)
            .chain(fields.iter().copied().map(Focus::Field))
            .chain([Focus::Submit])
            .chain((0..rows).map(Focus::Recent));
        let count = Method::ALL.len() + fields.len() + 1 + rows;
        let index = order
            .clone()
            .position(|focus| focus == self.focus)
            .unwrap_or(0);
        self.focus(
            order
                .nth((index + if back { count - 1 } else { 1 }) % count)
                .unwrap(),
        );
    }

    fn step(&mut self, back: bool) {
        let count = self.recents.len();
        if count > 0 {
            let next = match self.focus {
                Focus::Recent(row) => (row + if back { count - 1 } else { 1 }) % count,
                _ if back => count - 1,
                _ => 0,
            };
            self.focus(Focus::Recent(next));
        }
    }

    fn link(&mut self, row: Option<usize>) -> Result<Option<(Recent, Link)>, String> {
        let recent = if let Some(row) = row {
            let recent = self.recents[row].clone();
            if recent.host == HostKey::Relay {
                self.select(Method::Relay);
                self.relay_board = recent.board;
                return Ok(None);
            }
            recent
        } else {
            if self
                .method
                .fields()
                .iter()
                .any(|&name| !self.fields[name as usize].waiting.is_empty())
            {
                return Err("Wait for the clipboard, then connect.".into());
            }
            let text = |name: FieldName| self.fields[name as usize].input.text();
            let host = match self.method {
                Method::Local => return Ok(None),
                Method::Ssh => HostKey::ssh(text(FieldName::Target), text(FieldName::Socket)),
                Method::SshSubsystem => {
                    HostKey::ssh_subsystem(text(FieldName::Target), text(FieldName::Subsystem))
                }
                Method::Relay => HostKey::Relay,
            };
            Recent {
                host,
                name: None,
                board: self.relay_board.clone(),
                roots: Vec::new(),
            }
        };
        let link = recent
            .host
            .build(self.fields[FieldName::Command as usize].input.text())?;
        Ok(Some((recent, link)))
    }

    fn render_field(&self, name: FieldName, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let field = &self.fields[name as usize];
        let focused = self.focused() == Some(name);
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(chrome.px(12.))
                    .text_color(rgb(MUTED))
                    .child(name.label()),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(chrome.px(32.))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded(control())
                    .border_1()
                    .border_color(rgb(if focused { FOCUS_RING } else { HAIRLINE }))
                    .bg(rgb(PANEL))
                    .text_size(chrome.px(13.))
                    .child(text_input::render(
                        &field.input,
                        field.composition.composing(),
                        focused,
                        name.hint(),
                    ))
                    .children(focused.then(|| input_handler(cx)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if let Some(sheet) = &mut viewer.connection.sheet
                                && !sheet.pending
                            {
                                sheet.focus(Focus::Field(name));
                                cx.notify();
                            }
                        }),
                    ),
            )
    }

    pub(super) fn render(&self, chrome: ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let linked = self.switching;
        let title = if linked { "Connect to a Machine" } else { "Choose a Machine" };
        let methods = Method::ALL.into_iter().map(|method| {
            style::choice(self.method == method, chrome)
            .flex_1()
            .px(px(4.))
            .h(chrome.px(26.))
            .border_1()
            .border_color(tint(FOCUS_RING, if self.focus == Focus::Method(method) { 255 } else { 0 }))
            .child(method.label())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if e.click_count == 1
                        && let Some(sheet) = &mut viewer.connection.sheet
                        && !sheet.pending
                    {
                        sheet.select(method);
                        cx.notify();
                    }
                }),
            )
        });
        let local = self.method == Method::Local;
        let (ready, state) = (self.local.ready, if self.local.ready {
            "Ready"
        } else {
            self.local.installed.needs().unwrap_or("Not running")
        });
        let label = if local && !ready { "Start" } else { "Connect" };
        let says = if let Some(error) = &self.error {
            Some(div().text_color(rgb(ERROR)).child(error.clone()))
        } else if self.pending {
            Some(div().child("Connecting…"))
        } else {
            local.then(|| div().flex().items_center().gap_2()
                .child(div().size(px(6.)).rounded_full().bg(rgb(if ready { DONE } else { MUTED })))
                .child(state))
        };
        let connect = button(label, self.focus == Focus::Submit, true)
            .h(chrome.px(32.))
            .text_size(chrome.px(13.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if e.click_count == 1 {
                        viewer.submit_host(None, window, cx);
                    }
                }),
            );
        let recent = (!self.recents.is_empty()).then(|| {
            let (session, revision) = (self.session, self.recent_revision);
            div()
                .flex()
                .flex_col()
                .min_h_0()
                .overflow_hidden()
                .gap_1()
                .child(
                    div()
                        .text_size(chrome.px(12.))
                        .pt_1()
                        .text_color(rgb(MUTED))
                        .child("Recent"),
                )
                .child(
                    div()
                        .id("recent-hosts")
                        .min_h_0()
                        .max_h(px(170.))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .children(self.recents.iter().enumerate().map(|(row, entry)| {
                            let detail = match &entry.host {
                                HostKey::Local { socket } => socket.display().to_string(),
                                HostKey::Ssh { target, socket: None } => target.clone(),
                                HostKey::Ssh { target, socket: Some(socket) } => format!("{target} · {socket}"),
                                HostKey::SshSubsystem { target, subsystem } => format!(
                                    "{target} · subsystem {}",
                                    subsystem.as_deref().unwrap_or(Relay::SSH_SUBSYSTEM)
                                ),
                                HostKey::Relay => "Asks for its command".into(),
                            };
                            let icon = if matches!(entry.host, HostKey::Local { .. }) { icons::HOST } else { icons::LINK };
                            list_row(self.focus == Focus::Recent(row))
                                .child(icon.draw(chrome.px(16.), MUTED))
                                .h(chrome.px(LIST_ROW))
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(chrome.px(13.))
                                                .child(short_line(entry.title())),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(chrome.px(11.))
                                                .text_color(rgb(MUTED))
                                                .child(short_line(&detail)),
                                        ),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |viewer, e: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        if e.click_count == 1
                                            && let Some(sheet) = &viewer.connection.sheet
                                            && sheet.session == session
                                            && sheet.recent_revision == revision
                                        {
                                            viewer.submit_host(Some(row), window, cx);
                                        }
                                    }),
                                )
                        })),
                )
        });
        let panel = div()
            .max_w(chrome.px(480.))
            .min_h_0()
            .child(chrome_heading(title, chrome))
            .child(style::well().flex_none().children(methods))
            .children(
                self.method
                    .fields()
                    .iter()
                    .map(|&name| self.render_field(name, chrome, cx)),
            )
            .child(
                div().flex_none().flex().items_center().gap_3()
                    .child(div().min_w_0().flex_1().text_size(chrome.px(12.)).text_color(rgb(MUTED)).children(says))
                    .child(connect),
            )
            .children(recent);
        modal(panel, 56., cx, |viewer| {
            if viewer
                .connection
                .sheet
                .as_ref()
                .is_some_and(|sheet| sheet.switching)
            {
                viewer.connection.sheet = None;
            }
        })
        .when(!linked, |overlay| overlay.bg(rgb(BOARD)))
    }
}

/// A dialog's button, `lit` if it is the one to press.
pub(super) fn button(label: impl Into<SharedString>, focused: bool, lit: bool) -> Div {
    div()
        .flex_none()
        .h(px(32.))
        .px_3()
        .flex()
        .items_center()
        .justify_center()
        .rounded(control())
        .border_1()
        .border_color(rgb(if focused { FOCUS_RING } else if lit { INK } else { HAIRLINE }))
        .when(focused, |b| b.shadow(vec![BoxShadow {
            color: rgb(FOCUS_RING).into(), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(1.), inset: false,
        }]))
        .bg(rgb(if lit { INK } else { RAISED }))
        .hover(|b| if lit { b.opacity(0.9) } else { b.bg(rgb(HIGHLIGHT)) })
        .text_color(rgb(if lit { BOARD } else { INK }))
        .when(lit, |b| b.font_weight(gpui::FontWeight::MEDIUM))
        .text_size(px(13.))
        .cursor_pointer()
        .child(label.into())
}

pub(super) struct Connection {
    pub(super) sheet: Option<Connect>,
    pub(super) enabled: bool,
    /// The machines that were used last, as the file had them when the host menu last asked.
    pub(super) machines: Vec<Recent>,
    recents: Option<Recents>,
    requested_board: Option<String>,
    pub(super) host: Option<HostKey>,
    pub(super) daemon: Daemon,
}

impl Connection {
    pub(super) fn new(enabled: bool, recent_dir: Option<&Path>) -> Self {
        Self {
            enabled,
            machines: Vec::new(),
            recents: recent_dir.map(|dir| Recents::new(dir.join("recent.json"))),
            sheet: None,
            requested_board: None,
            host: None,
            daemon: Default::default(),
        }
    }

    pub(super) fn explicit(&mut self, link: &Link) {
        self.host = HostKey::of(link);
    }

    pub(super) fn local(&self) -> bool {
        matches!(self.host, Some(HostKey::Local { .. }))
    }

    /// What to call the machine that the window is on.
    pub(super) fn title(&self) -> &str {
        let Some(host) = &self.host else { return "No Machine" };
        self.machines.iter().find(|row| row.host == *host).map_or(host.title(), Recent::title)
    }

    /// Whether only the machine itself can say what it is called.
    pub(super) fn nameless(&self) -> bool {
        self.host.as_ref().and_then(HostKey::address).is_some_and(|target| machine(target).parse::<std::net::IpAddr>().is_ok())
            && self.machines.iter().all(|row| Some(&row.host) != self.host.as_ref() || row.name.is_none())
    }

    pub(super) fn call(&mut self, host: &HostKey, name: String) {
        let Some(row) = self.machines.iter_mut().find(|row| row.host == *host) else { return };
        row.name = Some(name);
        if let Some(recents) = &self.recents {
            recents.record(row.clone());
        }
    }

    pub(super) fn forget(&mut self, host: HostKey) {
        self.machines.retain(|row| row.host != host);
        if let Some(recents) = &self.recents {
            let _ = recents.0.try_send(RecentOp::Forget(host));
        }
    }

    /// The machines that were used last, from the file.
    pub(super) fn ask_machines(&self) -> Option<Receiver<Vec<Recent>>> {
        self.recents.as_ref().map(Recents::refresh)
    }

    pub(super) fn connect_pending(&self) -> bool {
        self.sheet.as_ref().is_some_and(|sheet| sheet.pending)
    }

    pub(super) fn recent_roots(&self) -> impl Future<Output = Vec<String>> + use<> {
        let reply = self.recents.as_ref().map(Recents::refresh);
        let host = self.host.clone();
        async move {
            if let (Some(reply), Some(host)) = (reply, host)
                && let Ok(rows) = reply.recv().await
                && let Some(row) = rows.into_iter().find(|row| row.host == host)
            {
                return row.roots;
            }
            Vec::new()
        }
    }

    pub(super) fn ready(&mut self, board: Option<&str>, root: Option<&str>) {
        self.requested_board = None;
        if self.sheet.as_ref().is_some_and(|sheet| sheet.pending || sheet.waiting) {
            self.sheet = None;
        }
        if let (Some(recents), Some(host)) = (&self.recents, &self.host) {
            recents.record(Recent {
                host: host.clone(),
                name: None,
                board: board.map(str::to_owned),
                roots: root
                    .filter(|path| self.local() && Path::new(path).is_absolute())
                    .map(str::to_owned)
                    .into_iter()
                    .collect(),
            });
        }
    }

    fn refresh(&self) -> Option<(u64, Receiver<Vec<Recent>>)> {
        let session = self.sheet.as_ref()?.session;
        Some((session, self.recents.as_ref()?.refresh()))
    }

    fn install_recents(&mut self, session: u64, rows: Vec<Recent>) -> bool {
        let Some(sheet) = self.sheet.as_mut().filter(|sheet| sheet.session == session) else {
            return false;
        };
        // Keep the exact host and board the user is about to connect to.
        if matches!(sheet.focus, Focus::Recent(row) if sheet.recents.get(row) != rows.get(row))
            || sheet.recents == rows
        {
            return false;
        }
        sheet.recents = rows;
        sheet.recent_revision += 1;
        true
    }
}

impl Viewer {
    pub(super) fn open_default_host(
        &mut self,
        force: bool,
        board: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connection.requested_board = board;
        if !force {
            self.find_local(LocalRequest::Connect, window, cx);
            return;
        }
        self.show_connect(Local::default(), window, cx);
        self.find_local(LocalRequest::Probe, window, cx);
    }

    /// Goes back to the host and the board tabs that were open last. Without any, or with
    /// `$EASL_SOCKET` naming a host, it opens the local one.
    pub(super) fn reopen_last(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.config_dir.clone().filter(|_| {
            self.connection.recents.is_some() && absolute("EASL_SOCKET").is_none()
        });
        let Some(dir) = dir else {
            return self.open_default_host(false, None, window, cx);
        };
        let daemon = self.connection.daemon.clone();
        let read = smol::unblock(move || {
            let last = Last::read(&dir)?;
            let reached = match last.host() {
                HostKey::Local { socket } => reach_local(socket, &daemon),
                _ => Ok(()),
            };
            Some((last, reached))
        });
        cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                // The user, or another launch, already chose a host.
                if viewer.live.is_some() || viewer.connection.sheet.is_some() {
                    return;
                }
                match read {
                    Some((last, reached)) => viewer.reopen(last, reached, window, cx),
                    None => {
                        // The boards that the Mac app had open keep their tabs.
                        viewer.board_tabs.opens_all = cfg!(target_os = "macos");
                        viewer.open_default_host(false, None, window, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Lets the local easld stay when the app goes, as settings say, and sees to one that stayed.
    pub(super) fn manage_local(&self, cx: &mut Context<Self>) -> Task<()> {
        let Some(socket) = Local::default_path() else { return Task::ready(()) };
        self.connection.daemon.manage(self.config_dir.clone(), socket);
        self.tend_local(cx)
    }

    /// Sees to the local host if `read`, just read from the file, turns `keepServing` on.
    pub(super) fn see_kept(&self, read: &Settings, cx: &mut Context<Self>) {
        if self.connection.daemon.saw(read.recovery.is_none() && read.keep_serving) {
            self.tend_local(cx).detach();
        }
    }

    fn tend_local(&self, cx: &mut Context<Self>) -> Task<()> {
        let daemon = self.connection.daemon.clone();
        let tended = smol::unblock(move || daemon.tend());
        cx.spawn(async move |this, cx| {
            if let Err(error) = tended.await {
                let _ = this.update(cx, |viewer, cx| {
                    viewer.edits.notice = Some(error.into());
                    cx.notify();
                });
            }
        })
    }

    /// Starts the default easld if the host is on it and does not answer: its tab may have come back
    /// behind another host's. The link tries again until it is there.
    pub(super) fn wake_host(&self, cx: &mut Context<Self>) -> Task<()> {
        if let Some(HostKey::Local { socket }) = self.connection.host.clone() {
            let daemon = self.connection.daemon.clone();
            let reached = smol::unblock(move || reach_local(&socket, &daemon));
            return cx.spawn(async move |this, cx| {
                if let Err(error) = reached.await {
                    let _ = this.update(cx, |viewer, cx| {
                        viewer.edits.notice = Some(error.into());
                        cx.notify();
                    });
                }
            });
        }
        Task::ready(())
    }

    pub(super) fn reopen(
        &mut self,
        last: Last,
        reached: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host = last.host().clone();
        self.target = self.board_tabs.reopen(last);
        self.connection.host = Some(host.clone());
        match reached.and_then(|()| host.build("")) {
            Ok(link) => self.connect_link(link, window, cx),
            Err(error) => self.show_unreached(error, window, cx),
        }
        cx.notify();
    }

    /// Offers the launcher in place of a last host that did not answer, filled in with it.
    pub(super) fn show_unreached(&mut self, error: String, window: &mut Window, cx: &mut Context<Self>) {
        self.show_connect(Local::default(), window, cx);
        self.find_local(LocalRequest::Probe, window, cx);
        if let (Some(sheet), Some(host)) = (&mut self.connection.sheet, &self.connection.host) {
            sheet.fill(host);
            sheet.error = (*host != HostKey::Relay).then(|| reason(&error).into());
            sheet.waiting = true;
        }
    }

    /// Does what a second launch asked for, in this window.
    #[cfg(unix)]
    pub(crate) fn open_launch(&mut self, launch: Launch, window: &mut Window, cx: &mut Context<Self>) {
        match launch.source {
            Source::Live(link) => self.open_asked(link, launch.board, window, cx),
            Source::Connect => {
                self.connection.requested_board = launch.board;
                self.open_connect(window, cx);
            }
            Source::Auto if launch.board.is_some() => {
                self.connection.sheet = None;
                self.open_default_host(false, launch.board, window, cx);
            }
            Source::Auto | Source::Reply(_) => {}
        }
        cx.notify();
    }

    #[cfg(unix)]
    fn open_asked(&mut self, link: Link, board: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.activate_board(&link, board.as_deref(), window, cx) {
            return;
        }
        self.connection.sheet = None;
        self.connection.requested_board = None;
        self.start_host(HostKey::of(&link), link, board, window, cx);
    }

    fn find_local(&mut self, request: LocalRequest, window: &mut Window, cx: &mut Context<Self>) {
        let connect = !matches!(request, LocalRequest::Probe);
        let session = self.connection.sheet.as_mut().map(|sheet| {
            if connect {
                sheet.pending = true;
                sheet.error = None;
            }
            sheet.session
        });
        let link = self.link;
        let daemon = self.connection.daemon.clone();
        let probe = smol::unblock(move || {
            #[cfg(windows)]
            if let LocalRequest::Recent { socket, board } = request {
                let reached = reach_local(&socket, &daemon).and_then(|()| {
                    let host = HostKey::Local { socket };
                    let link = host.build("")?;
                    Ok(Some((host, link, board)))
                });
                return (None, reached);
            }
            let local = Local::detect();
            let reached = (|| {
                if !connect {
                    return Ok(None);
                }
                let socket = local.path.as_ref()
                    .ok_or("Set an absolute EASL_HOME to start easld.")?;
                if !local.ready || local.path == Local::default_path() {
                    daemon.start(socket)?;
                }
                let host = HostKey::Local { socket: socket.clone() };
                let link = host.build("")?;
                Ok(Some((host, link, None)))
            })();
            (Some(local), reached)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (local, reached) = probe.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                // Another launch may have named a host meanwhile.
                if viewer.connection.sheet.as_ref().map(|sheet| sheet.session) != session || viewer.link != link {
                    return;
                }
                match reached {
                    Ok(Some((host, link, board))) => viewer.start_host(Some(host), link, board, window, cx),
                    result => {
                        if let Some(local) = local {
                            if let Some(sheet) = &mut viewer.connection.sheet {
                                sheet.local = local;
                            } else {
                                let installed = local.installed.easld;
                                viewer.show_connect(local, window, cx);
                                // Without local easld, start by asking where the boards are.
                                if !installed {
                                    viewer.connection.sheet.as_mut().unwrap().select(Method::Ssh);
                                    return cx.notify();
                                }
                            }
                        }
                        if let Err(error) = result && let Some(sheet) = &mut viewer.connection.sheet {
                            sheet.pending = false;
                            sheet.error = Some(error);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_connect(&mut self, local: Local, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_tile(window, cx);
        self.drag = None;
        self.space_down = false;
        self.connection.sheet = Some(Connect::new(
            local,
            self.answering.stretch(),
            self.live.is_some(),
        ));
        self.refresh_recents(cx);
        cx.notify();
    }

    pub(super) fn host_failed(&mut self, error: &str, cx: &mut Context<Self>) {
        if let Some(sheet) = &mut self.connection.sheet
            && sheet.pending
        {
            sheet.pending = false;
            sheet.error = Some(reason(error).into());
            self.refresh_recents(cx);
        }
    }

    fn refresh_recents(&self, cx: &mut Context<Self>) {
        let Some((session, reply)) = self.connection.refresh() else {
            return;
        };
        let link = self.link;
        cx.spawn(async move |this, cx| {
            let Ok(rows) = reply.recv().await else {
                return;
            };
            let _ = this.update(cx, |viewer, cx| {
                if viewer.link == link && viewer.connection.install_recents(session, rows) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn open_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connection.enabled
            && !self.dialogs().into_iter().any(|open| open)
            && matches!(self.answering.keys(), super::Keys::Browse)
        {
            self.show_connect(Local::default(), window, cx);
            self.find_local(LocalRequest::Probe, window, cx);
        }
    }

    pub(super) fn add_machine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_connect(window, cx);
        if let Some(sheet) = &mut self.connection.sheet {
            sheet.select(Method::Ssh);
        }
    }

    /// Goes to the machine `host`: to its board that has a tab, else over a new link.
    pub(super) fn go_to_machine(&mut self, host: &HostKey, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(link) = host.build("") && self.activate_board(&link, None, window, cx) {
            return cx.notify();
        }
        self.edit_machine(host, window, cx);
        let Some(sheet) = &mut self.connection.sheet else { return };
        sheet.recents.clone_from(&self.connection.machines);
        // One on this computer that does not run yet is started.
        #[cfg(unix)]
        let runs = !matches!(host, HostKey::Local { socket } if !socket.exists());
        #[cfg(windows)]
        let runs = true;
        let row = sheet.recents.iter().position(|row| runs && row.host == *host);
        self.submit_host(row, window, cx);
    }

    /// Opens the connection sheet, filled in with `host`.
    pub(super) fn edit_machine(&mut self, host: &HostKey, window: &mut Window, cx: &mut Context<Self>) {
        self.open_connect(window, cx);
        if let Some(sheet) = &mut self.connection.sheet {
            sheet.fill(host);
        }
    }

    fn submit_host(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self
            .connection
            .sheet
            .as_mut()
            .filter(|sheet| !sheet.pending)
        else {
            return;
        };
        if row.is_none() && sheet.method == Method::Local {
            self.find_local(LocalRequest::Connect, window, cx);
            cx.notify();
            return;
        }
        #[cfg(windows)]
        if let Some(row) = row
            && let Recent { host: HostKey::Local { socket }, board, .. } = &sheet.recents[row]
        {
            let request = LocalRequest::Recent { socket: socket.clone(), board: board.clone() };
            self.find_local(request, window, cx);
            cx.notify();
            return;
        }
        match sheet.link(row) {
            Ok(Some((recent, link))) => {
                sheet.uncompose(false);
                sheet.error = None;
                sheet.pending = true;
                self.start_host(Some(recent.host), link, recent.board, window, cx);
            }
            Ok(None) => {}
            Err(error) => sheet.error = Some(error),
        }
        cx.notify();
    }

    fn start_host(
        &mut self,
        host: Option<HostKey>,
        link: Link,
        board: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reopened = self.board_tabs.reopened_on(&link);
        if !self.park_stroke_queue() {
            self.park_board();
        }
        self.clear_active_tab();
        self.board_tabs.retry_succeeded();
        self.connection.host = host;
        self.board_tabs.reopening = reopened.is_some();
        self.lifecycle = Default::default();
        self.target = self
            .connection
            .requested_board
            .clone()
            .or(board)
            .map(BoardTarget::Explicit)
            .or(reopened)
            .unwrap_or(BoardTarget::Discover);
        self.connect_link(link, window, cx);
    }

    pub(super) fn connect_key(
        &mut self,
        key: &Keystroke,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = &mut self.connection.sheet else {
            return;
        };
        sheet.waiting = false;
        let m = key.modifiers;
        let plain = !m.control && !m.platform && !m.alt && !m.function;
        if plain && !m.shift && key.key == "escape" {
            if !held {
                if !sheet.switching {
                    window.remove_window();
                } else {
                    self.connection.sheet = None;
                }
                cx.notify();
            }
        } else if !sheet.pending {
            match key.key.as_str() {
                "tab" if plain => sheet.tab(m.shift),
                "up" | "down" if plain && !m.shift => sheet.step(key.key == "up"),
                "enter" if plain && !m.shift && !held => match sheet.focus {
                    Focus::Method(method) => sheet.select(method),
                    Focus::Recent(row) => self.submit_host(Some(row), window, cx),
                    _ => self.submit_host(None, window, cx),
                },
                "space" if plain && !m.shift && matches!(sheet.focus, Focus::Method(_)) => {
                    if !held && let Focus::Method(method) = sheet.focus {
                        sheet.select(method);
                    }
                }
                _ => {
                    let Some(name) = sheet.focused() else { return };
                    let field = &mut sheet.fields[name as usize];
                    let Some(action) = field.input.key(key) else {
                        return;
                    };
                    field.composition.unmark();
                    let session = sheet.session;
                    match action {
                        Key::Edit(edit) => {
                            field.waiting.edit(&mut field.input, edit);
                        }
                        Key::Kept => {}
                        Key::Copy => clipboard::write(cx, field.input.selected().into()).detach(),
                        Key::Cut => {
                            let text = field.input.selected().into();
                            let id = field.waiting.cut(&mut field.input);
                            Self::cut(window, cx, text, move |viewer, lost, _, _| {
                                viewer.host_paste(session, name, id, lost)
                            });
                        }
                        Key::Paste => {
                            let id = field.waiting.paste(&mut field.input);
                            let text = clipboard::text(cx, session, id);
                            cx.spawn(async move |this, cx| {
                                let text = text.await.map(Pasted::into_line);
                                let _ = this.update(cx, |viewer, cx| {
                                    if viewer.host_paste(session, name, id, text) {
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                }
            }
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn host_paste(&mut self, session: u64, name: FieldName, id: u64, text: Option<String>) -> bool {
        self.connection
            .sheet
            .as_mut()
            .filter(|sheet| sheet.session == session)
            .is_some_and(|sheet| sheet.fields[name as usize].pasted(id, text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = env::temp_dir().join(format!(
            "easl-connect-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    fn ssh(index: u32) -> Recent {
        Recent {
            host: HostKey::Ssh {
                target: format!("tim@host-{index}"),
                socket: None,
            },
            name: None,
            board: Some(format!("brd_{index}")),
            roots: Vec::new(),
        }
    }

    #[test]
    fn the_machines_of_the_mac_app_come_along() {
        let dir = temp();
        assert!(mac_app_hosts(&dir).is_empty());
        fs::write(dir.join("remote-hosts.json"), r#"[
            {"name":"studio","sshTarget":"studio.example","socketPath":"/Users/me/Library/Application Support/Easl/easl.sock",
             "tmpdir":"/t","easlBin":"easl","zmxBin":"zmx","ncShutdown":false,"server":"app"},
            {"name":"box","sshTarget":"me@box","socketPath":"/home/me/.local/state/easl/easl.sock",
             "tmpdir":"/t","easlBin":"easl","zmxBin":"zmx","zmxDir":"/z","ncShutdown":true,"server":"easld"}]"#).unwrap();
        fs::write(dir.join("remote-boards.json"),
            r#"[{"host":"box","sshTarget":"me@box","home":"/home/me/.local/state/easl","board":"brd_1"}]"#).unwrap();
        let row = |target: &str, socket: &str, name: &str, board: Option<&str>| Recent {
            host: HostKey::Ssh { target: target.into(), socket: Some(socket.into()) },
            name: Some(name.into()),
            board: board.map(str::to_owned),
            roots: Vec::new(),
        };
        assert_eq!(mac_app_hosts(&dir), [
            row("studio.example", "/Users/me/Library/Application Support/Easl/easl.sock", "studio", None),
            row("me@box", "/home/me/.local/state/easl/easl.sock", "box", Some("brd_1")),
        ]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_recents_recover_and_metadata_is_bounded_and_most_recent_first() {
        let dir = temp();
        let path = dir.join("recent.json");
        fs::write(&path, "{unclosed").unwrap();
        assert!(read_recents(&path).is_empty());
        for index in 0..15 {
            record_recent(&path, ssh(index)).unwrap();
        }
        record_recent(&path, ssh(5)).unwrap();
        record_recent(
            &path,
            Recent {
                host: HostKey::Relay,
                name: None,
                board: None,
                roots: Vec::new(),
            },
        )
        .unwrap();
        let saved = fs::read(&path).unwrap();
        let loaded = read_recents(&path);
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(loaded.len(), 12);
        assert_eq!(loaded[1], ssh(5));
        assert_eq!(loaded[2], ssh(14));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&saved).unwrap()[0],
            serde_json::json!({"kind":"relay"})
        );
    }

    #[test]
    fn local_roots_survive_closure_without_crossing_hosts_or_replacing_ssh() {
        let dir = temp();
        let path = dir.join("recent.json");
        let local = |socket: &str, root: Option<&str>| Recent {
            host: HostKey::Local {
                socket: socket.into(),
            },
            name: None,
            board: root.map(|_| "brd_test".into()),
            roots: root.map(str::to_owned).into_iter().collect(),
        };
        for root in ["/one", "/two", "/one"] {
            record_recent(&path, local("/a", Some(root))).unwrap();
        }
        record_recent(&path, ssh(3)).unwrap();
        record_recent(&path, local("/b", Some("/three"))).unwrap();
        record_recent(&path, local("/a", None)).unwrap();
        let rows = read_recents(&path);
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(rows[0].roots, ["/one", "/two"]);
        assert_eq!(rows[0].board, None);
        assert_eq!(rows[1], local("/b", Some("/three")));
        assert_eq!(rows[2], ssh(3));
    }

    #[test]
    fn cli_and_launcher_share_a_recent_host_except_for_distinct_sockets() {
        let mut connection = Connection::new(true, None);
        let target = "tim@host";
        let default = HostKey::ssh(target, "");
        connection.explicit(&Link::Relay(Relay::ssh("ssh", target, None).unwrap()));
        assert_eq!(connection.host.as_ref(), Some(&default));
        let other = HostKey::ssh(target, "~/other.sock");
        connection.explicit(&other.build("").unwrap());
        assert_ne!(other, default);
        assert_eq!(connection.host, Some(other));
    }

    #[test]
    fn reconnecting_a_stale_recent_moves_it_back_to_the_head() {
        let dir = temp();
        let path = dir.join("recent.json");
        record_recent(&path, ssh(1)).unwrap();
        let opened = read_recents(&path);
        record_recent(&path, ssh(2)).unwrap();
        assert_eq!(read_recents(&path), [ssh(2), ssh(1)]);

        // A sheet already open in the first window can still select its previous head.
        record_recent(&path, opened.into_iter().next().unwrap()).unwrap();
        assert_eq!(read_recents(&path), [ssh(1), ssh(2)]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_records_preserve_both_hosts() {
        use std::{
            io::BufRead,
            process::{Command, Stdio},
        };

        const CHILD_PATH: &str = "EASL_TEST_CONCURRENT_RECENTS_PATH";
        const CHILD_READY: &str = "recent writer saw the transaction lock";
        if let Some(path) = env::var_os(CHILD_PATH) {
            let path = PathBuf::from(path);
            assert!(matches!(
                open_recents_lock(&path).unwrap().try_lock(),
                Err(fs::TryLockError::WouldBlock)
            ));
            writeln!(io::stdout(), "{CHILD_READY}").unwrap();
            io::stdout().flush().unwrap();
            record_recent(&path, ssh(2)).unwrap();
            return;
        }

        let dir = temp();
        let path = dir.join("recent.json");
        let mut child = None;
        let mut ready = false;
        update_recents(&path, |entries| {
            let process = child.insert(
                Command::new(env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "viewer::connect::tests::concurrent_records_preserve_both_hosts",
                        "--nocapture",
                    ])
                    .env(CHILD_PATH, &path)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
            // The child probes while this transaction holds its snapshot, then writes its row.
            ready = io::BufReader::new(process.stdout.as_mut().unwrap())
                .lines()
                .any(|line| line.unwrap().ends_with(CHILD_READY));
            entries.push(ssh(1));
            true
        })
        .unwrap();
        let output = child.unwrap().wait_with_output().unwrap();
        assert!(ready && output.status.success(), "{output:?}");
        assert_eq!(read_recents(&path), [ssh(2), ssh(1)]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn contended_recents_queue_in_order_and_outlive_the_connection() {
        use std::{sync::mpsc, time::Duration};

        let dir = temp();
        let path = dir.join("recent.json");
        let lock = open_recents_lock(&path).unwrap();
        lock.lock().unwrap();

        let (queued, foreground) = mpsc::channel();
        let window = {
            let path = path.clone();
            std::thread::spawn(move || {
                let mut connection = Connection {
                    recents: Some(Recents::new(path)),
                    ..Connection::new(true, None)
                };
                let replies = [1, 2].map(|index| {
                    let Recent { host, board, .. } = ssh(index);
                    connection.host = Some(host);
                    connection.ready(board.as_deref(), None);
                    connection.sheet = Some(Connect::new(Local::default(), index.into(), true));
                    connection.refresh().unwrap().1
                });
                drop(connection);
                queued.send(replies).unwrap();
            })
        };
        let replies = foreground.recv_timeout(Duration::from_secs(2));
        drop(lock);
        window.join().unwrap();
        let [first, second] = replies.expect("recents blocked the window while the lock was held");

        let read = |reply: Receiver<Vec<Recent>>| {
            smol::block_on(smol::future::or(
                async { reply.recv().await.unwrap() },
                async {
                    smol::Timer::after(Duration::from_secs(2)).await;
                    panic!("recents did not finish after unlocking");
                },
            ))
        };
        assert_eq!(read(first), [ssh(1)]);
        assert_eq!(read(second), [ssh(2), ssh(1)]);
        assert_eq!(read_recents(&path), [ssh(2), ssh(1)]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refresh_cannot_change_the_focused_recent_or_update_a_reopened_sheet() {
        let mut connection = Connection::new(true, None);
        connection.sheet = Some(Connect::new(Local::default(), 1, true));
        assert!(connection.install_recents(1, vec![ssh(1)]));
        let sheet = connection.sheet.as_mut().unwrap();
        sheet.focus = Focus::Recent(0);
        assert!(!connection.install_recents(1, vec![ssh(2), ssh(1)]));
        let sheet = connection.sheet.as_mut().unwrap();
        let Focus::Recent(row) = sheet.focus else {
            panic!("refresh dropped the focused host");
        };
        assert_eq!(sheet.link(Some(row)).unwrap().unwrap().0, ssh(1));

        connection.sheet = Some(Connect::new(Local::default(), 2, true));
        assert!(!connection.install_recents(1, vec![ssh(1)]));
        assert!(connection.sheet.unwrap().recents.is_empty());
    }

    #[test]
    fn a_host_that_did_not_answer_is_filled_in_to_try_again() {
        for host in [HostKey::ssh("tim@deckbox", "~/other.sock"), HostKey::ssh("deckbox", "")] {
            let mut sheet = Connect::new(Local::default(), 0, true);
            sheet.fill(&host);
            assert!(sheet.focus == Focus::Submit);
            let (recent, link) = sheet.link(None).unwrap().unwrap();
            assert_eq!((recent.host.clone(), link), (host.clone(), host.build("").unwrap()));
        }
        // Nothing keeps a relay's command, so it is what the user has to enter.
        let mut sheet = Connect::new(Local::default(), 0, true);
        sheet.fill(&HostKey::Relay);
        assert!(sheet.focused() == Some(FieldName::Command));
    }

    #[test]
    fn ssh_subsystem_host_round_trips_through_recents_sheet_and_build() {
        let default = HostKey::ssh_subsystem("tim@winbox", "");
        assert_eq!(default, HostKey::ssh_subsystem("tim@winbox", Relay::SSH_SUBSYSTEM));
        assert_eq!(default.title(), "winbox");
        assert_eq!(default.address(), Some("tim@winbox"));
        assert_ne!(default, HostKey::ssh("tim@winbox", ""));
        assert_eq!(
            serde_json::to_value(&default).unwrap(),
            serde_json::json!({"kind": "ssh_subsystem", "target": "tim@winbox"})
        );

        let custom = HostKey::ssh_subsystem("tim@winbox", "easl-dev");
        assert_eq!(
            serde_json::to_value(&custom).unwrap(),
            serde_json::json!({"kind": "ssh_subsystem", "target": "tim@winbox", "subsystem": "easl-dev"})
        );

        for host in [default, custom] {
            let link = host.build("").unwrap();
            assert_eq!(HostKey::of(&link), Some(host.clone()));
            let Link::Relay(relay) = &link else {
                panic!("expected relay link");
            };
            assert_eq!(relay.ssh_endpoint(), None);
            assert!(relay.ssh_subsystem_endpoint().is_some());

            let mut sheet = Connect::new(Local::default(), 0, true);
            sheet.fill(&host);
            assert!(sheet.focus == Focus::Submit);
            let (recent, built) = sheet.link(None).unwrap().unwrap();
            assert_eq!(recent.host, host);
            assert_eq!(built, link);
        }

        let mut sheet = Connect::new(Local::default(), 0, false);
        sheet.select(Method::SshSubsystem);
        assert!(sheet.type_text(None, "tim@winbox"));
        sheet.focus(Focus::Field(FieldName::Subsystem));
        assert!(sheet.type_text(None, "easl;id"));
        assert!(sheet.link(None).unwrap_err().contains("unsupported characters"));
    }

    #[test]
    fn host_forms_validate_input_and_never_serialize_a_relay_command() {
        let mut sheet = Connect::new(Local::default(), 0, false);
        sheet.select(Method::Ssh);
        assert!(sheet.type_text(None, "deckbox;id"));
        assert!(sheet.link(None).unwrap_err().contains("metacharacters"));
        sheet.select(Method::Relay);
        assert!(sheet.type_text(None, "relay --token 'fixture secret'"));
        let (recent, link) = sheet.link(None).unwrap().unwrap();
        assert_eq!(
            link,
            Link::Relay(Relay::command("relay --token 'fixture secret'").unwrap())
        );
        assert_eq!(
            serde_json::to_value(recent).unwrap(),
            serde_json::json!({"kind": "relay"})
        );
    }

    #[cfg(unix)]
    #[test]
    fn probes_live_private_sockets_in_order_but_ignores_unsafe_and_stale_sockets() {
        use std::os::unix::{
            fs::{PermissionsExt, symlink},
            net::UnixListener,
        };
        const STALE_PATH: &str = "EASL_TEST_STALE_SOCKET_PATH";
        if let Some(path) = env::var_os(STALE_PATH) {
            let _listener = UnixListener::bind(&path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
            return;
        }
        // Use a short scratch path: the Unix socket path itself has a small byte limit.
        let dir = temp();
        let (hint, default, alias) = (dir.join("h"), dir.join("d"), dir.join("a"));
        let h = UnixListener::bind(&hint).unwrap();
        h.set_nonblocking(true).unwrap();
        let d = UnixListener::bind(&default).unwrap();
        let mode =
            |path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        mode(&default, 0o600);
        mode(&hint, 0o666);
        assert_eq!(
            Local::probe(Some(hint.clone()), Some(default.clone())).path,
            Some(default.clone())
        );
        assert_eq!(h.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        d.accept().unwrap();
        mode(&hint, 0o600);
        assert_eq!(
            Local::probe(Some(hint.clone()), Some(default.clone())).path,
            Some(hint.clone())
        );
        h.accept().unwrap();
        symlink(&hint, &alias).unwrap();
        assert_eq!(
            Local::probe(Some(alias), Some(default.clone())).path,
            Some(default.clone())
        );
        assert_eq!(h.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(h);
        drop(d);
        // CLOEXEC does not prevent a parallel fork from holding a listener until exec.
        // Bind the stale fixture in a process that cannot have any such children.
        let path = dir.join("s");
        let output = std::process::Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "viewer::connect::tests::probes_live_private_sockets_in_order_but_ignores_unsafe_and_stale_sockets",
            ])
            .env(STALE_PATH, &path)
            .output()
            .unwrap();
        assert!(output.status.success() && path.exists(), "{output:?}");
        let stale = Local::probe(Some(path), None);
        fs::remove_dir_all(dir).unwrap();
        assert!(!stale.ready);
    }
}
