//! CLI parsing, validation, and zmx-compatible output formatting for `easl-session`.

use crate::protocol::{ExpectedOwner, SessionStatus};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
};

pub const VERSION: &str = "0.1.0";
/// Matches `clients/desktop/src/terminal_pty.rs::REFUSAL_EXIT`.
pub const REFUSAL_EXIT: i32 = 78;
/// Matches `clients/desktop/src/terminal_pty.rs::OWNED`.
pub const OWNED_MARKER: &str = "\r\nEASL-OWNED\r\n";

/// Built-in fields in `easld/internal/session/session.go`'s `Parse`.
/// Labels are forbidden from using these keys so user/caller labels cannot spoof TSV fields.
pub const BUILTIN_FIELDS: &[&str] = &[
    "name",
    "pid",
    "clients",
    "created",
    "cwd",
    "cmd",
    "ended",
    "exit_code",
    "err",
    "status",
    "start_dir",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Create(CreateArgs),
    Attach(AttachArgs),
    List {
        dir_override: Option<PathBuf>,
    },
    Get {
        dir_override: Option<PathBuf>,
        name: String,
    },
    Kill {
        dir_override: Option<PathBuf>,
        name: String,
        force: bool,
    },
    Version {
        dir_override: Option<PathBuf>,
    },
    Daemon(DaemonArgs),
    RunWrapped {
        program: OsString,
        args: Vec<OsString>,
        after_shell: Option<OsString>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateArgs {
    pub dir_override: Option<PathBuf>,
    pub labels: BTreeMap<String, String>,
    pub rows: Option<u16>,
    pub cols: Option<u16>,
    pub shell: Option<OsString>,
    pub after_shell: bool,
    pub name: String,
    pub command: Vec<OsString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachArgs {
    pub dir_override: Option<PathBuf>,
    pub labels: BTreeMap<String, String>,
    pub rows: Option<u16>,
    pub cols: Option<u16>,
    pub shell: Option<OsString>,
    pub after_shell: bool,
    pub guard: Option<ExpectedOwner>,
    pub name: String,
    pub command: Vec<OsString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonArgs {
    pub dir: PathBuf,
    pub name: String,
    pub pipe_name: String,
    pub ready_pipe: String,
    pub rows: u16,
    pub cols: u16,
    pub shell: Option<OsString>,
    pub after_shell: bool,
    pub labels: BTreeMap<String, String>,
    pub command: Vec<OsString>,
}

pub fn validate_session_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 128 {
        return Err(format!(
            "invalid session name {name:?}: must be 1..=128 ASCII [A-Za-z0-9._-] characters"
        ));
    }
    if name == "." || name == ".." {
        return Err(format!("invalid session name {name:?}"));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "invalid session name {name:?}: allowed characters are [A-Za-z0-9._-]"
        ));
    }
    Ok(())
}

pub fn validate_label_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn parse_labels_arg(arg: &str, out: &mut BTreeMap<String, String>) -> Result<(), String> {
    for pair in arg.split_ascii_whitespace() {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!("invalid label {pair:?}: expected key=value"));
        };
        if !validate_label_token(key) || !validate_label_token(value) {
            return Err(format!(
                "invalid label {pair:?}: keys and values must match [A-Za-z0-9._-]+"
            ));
        }
        if BUILTIN_FIELDS.contains(&key) {
            return Err(format!(
                "invalid label key {key:?}: conflicts with built-in list field"
            ));
        }
        out.insert(key.to_owned(), value.to_owned());
    }
    Ok(())
}

pub fn parse_args<I>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = OsString>,
{
    let mut iter = args.into_iter().peekable();
    let Some(sub) = iter.next() else {
        return Err(usage());
    };
    let sub_str = os_to_str(&sub, "subcommand")?;
    match sub_str {
        "create" => parse_create(iter),
        "attach" => parse_attach(iter),
        "list" => parse_list(iter),
        "get" => parse_get(iter),
        "kill" => parse_kill(iter),
        "version" | "--version" | "-V" => parse_version(iter),
        "__daemon" => parse_daemon(iter),
        "__run-wrapped" => parse_run_wrapped(iter),
        other => Err(format!("unknown subcommand {other:?}\n{}", usage())),
    }
}

fn usage() -> String {
    "usage: easl-session <create|attach|list|get|kill|version> [options] [NAME [command...]]"
        .to_owned()
}

fn os_to_str<'a>(val: &'a OsString, what: &str) -> Result<&'a str, String> {
    val.to_str()
        .ok_or_else(|| format!("{what} must be valid UTF-8"))
}

fn take_value(
    flag: &str,
    inline: Option<&str>,
    iter: &mut std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<OsString, String> {
    if let Some(val) = inline {
        return Ok(OsString::from(val));
    }
    iter.next()
        .ok_or_else(|| format!("flag {flag} requires a value"))
}

fn split_flag(raw: &str) -> (&str, Option<&str>) {
    if let Some((flag, val)) = raw.split_once('=') {
        (flag, Some(val))
    } else {
        (raw, None)
    }
}

fn parse_u16_dim(flag: &str, val: &str) -> Result<u16, String> {
    let n: u16 = val
        .parse()
        .map_err(|_| format!("invalid {flag} value {val:?}: expected integer 1..=1000"))?;
    if n == 0 || n > 1000 {
        return Err(format!("invalid {flag} value {n}: expected 1..=1000"));
    }
    Ok(n)
}

fn parse_create(
    mut iter: std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<Command, String> {
    let mut dir_override = None;
    let mut labels = BTreeMap::new();
    let mut rows = None;
    let mut cols = None;
    let mut shell = None;
    let mut after_shell = false;

    while let Some(arg) = iter.peek() {
        let Some(s) = arg.to_str() else { break };
        if s == "--" {
            iter.next();
            break;
        }
        if !s.starts_with('-') {
            break;
        }
        let owned = iter.next().unwrap();
        let raw = owned.to_str().unwrap();
        let (flag, inline) = split_flag(raw);
        match flag {
            "--labels" | "--label" | "-l" => {
                let val = take_value(flag, inline, &mut iter)?;
                parse_labels_arg(os_to_str(&val, flag)?, &mut labels)?;
            }
            "--dir" => {
                let val = take_value(flag, inline, &mut iter)?;
                dir_override = Some(PathBuf::from(val));
            }
            "--rows" => {
                let val = take_value(flag, inline, &mut iter)?;
                rows = Some(parse_u16_dim(flag, os_to_str(&val, flag)?)?);
            }
            "--cols" => {
                let val = take_value(flag, inline, &mut iter)?;
                cols = Some(parse_u16_dim(flag, os_to_str(&val, flag)?)?);
            }
            "--shell" => {
                let val = take_value(flag, inline, &mut iter)?;
                if val.is_empty() {
                    return Err("--shell must not be empty".to_owned());
                }
                shell = Some(val);
            }
            "--after-shell" => {
                if inline.is_some() {
                    return Err("--after-shell does not take a value".to_owned());
                }
                after_shell = true;
            }
            other => return Err(format!("unknown flag for create: {other}")),
        }
    }

    let name_os = iter
        .next()
        .ok_or_else(|| "create requires a session NAME".to_owned())?;
    let name = os_to_str(&name_os, "session NAME")?.to_owned();
    validate_session_name(&name)?;
    let command: Vec<OsString> = iter.collect();
    Ok(Command::Create(CreateArgs {
        dir_override,
        labels,
        rows,
        cols,
        shell,
        after_shell,
        name,
        command,
    }))
}

fn parse_attach(
    mut iter: std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<Command, String> {
    let mut dir_override = None;
    let mut labels = BTreeMap::new();
    let mut rows = None;
    let mut cols = None;
    let mut shell = None;
    let mut after_shell = false;
    let mut guard_flag = false;
    let mut expect_home: Option<String> = None;
    let mut expect_tile: Option<String> = None;
    let mut expect_boards: Vec<String> = Vec::new();

    while let Some(arg) = iter.peek() {
        let Some(s) = arg.to_str() else { break };
        if s == "--" {
            iter.next();
            break;
        }
        if !s.starts_with('-') {
            break;
        }
        let owned = iter.next().unwrap();
        let raw = owned.to_str().unwrap();
        let (flag, inline) = split_flag(raw);
        match flag {
            "--labels" | "--label" | "-l" => {
                let val = take_value(flag, inline, &mut iter)?;
                parse_labels_arg(os_to_str(&val, flag)?, &mut labels)?;
            }
            "--dir" => {
                let val = take_value(flag, inline, &mut iter)?;
                dir_override = Some(PathBuf::from(val));
            }
            "--rows" => {
                let val = take_value(flag, inline, &mut iter)?;
                rows = Some(parse_u16_dim(flag, os_to_str(&val, flag)?)?);
            }
            "--cols" => {
                let val = take_value(flag, inline, &mut iter)?;
                cols = Some(parse_u16_dim(flag, os_to_str(&val, flag)?)?);
            }
            "--shell" => {
                let val = take_value(flag, inline, &mut iter)?;
                if val.is_empty() {
                    return Err("--shell must not be empty".to_owned());
                }
                shell = Some(val);
            }
            "--after-shell" => {
                if inline.is_some() {
                    return Err("--after-shell does not take a value".to_owned());
                }
                after_shell = true;
            }
            "--guard" => {
                if inline.is_some() {
                    return Err("--guard does not take a value".to_owned());
                }
                guard_flag = true;
            }
            "--expect-home" => {
                let val = take_value(flag, inline, &mut iter)?;
                let s = os_to_str(&val, flag)?;
                if !validate_label_token(s) {
                    return Err(format!("invalid --expect-home {s:?}"));
                }
                expect_home = Some(s.to_owned());
            }
            "--expect-tile" => {
                let val = take_value(flag, inline, &mut iter)?;
                let s = os_to_str(&val, flag)?;
                if !validate_label_token(s) {
                    return Err(format!("invalid --expect-tile {s:?}"));
                }
                expect_tile = Some(s.to_owned());
            }
            "--expect-board" => {
                let val = take_value(flag, inline, &mut iter)?;
                let s = os_to_str(&val, flag)?;
                if !validate_label_token(s) {
                    return Err(format!("invalid --expect-board {s:?}"));
                }
                expect_boards.push(s.to_owned());
            }
            other => return Err(format!("unknown flag for attach: {other}")),
        }
    }

    let name_os = iter
        .next()
        .ok_or_else(|| "attach requires a session NAME".to_owned())?;
    let name = os_to_str(&name_os, "session NAME")?.to_owned();
    validate_session_name(&name)?;
    let command: Vec<OsString> = iter.collect();

    let any_guard =
        guard_flag || expect_home.is_some() || expect_tile.is_some() || !expect_boards.is_empty();
    let guard = if any_guard {
        let home = expect_home.ok_or_else(|| {
            "guarded attach requires --expect-home, --expect-tile, and at least one --expect-board"
                .to_owned()
        })?;
        let tile = expect_tile.ok_or_else(|| {
            "guarded attach requires --expect-home, --expect-tile, and at least one --expect-board"
                .to_owned()
        })?;
        if expect_boards.is_empty() {
            return Err(
                "guarded attach requires --expect-home, --expect-tile, and at least one --expect-board"
                    .to_owned(),
            );
        }
        if !labels.is_empty() || !command.is_empty() || shell.is_some() || after_shell {
            return Err(
                "guarded attach never creates a session; do not pass --labels, --shell, --after-shell, or a command"
                    .to_owned(),
            );
        }
        Some(ExpectedOwner {
            home,
            tile,
            boards: expect_boards,
        })
    } else {
        None
    };

    Ok(Command::Attach(AttachArgs {
        dir_override,
        labels,
        rows,
        cols,
        shell,
        after_shell,
        guard,
        name,
        command,
    }))
}

fn parse_list(
    mut iter: std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<Command, String> {
    let mut dir_override = None;
    while let Some(arg) = iter.next() {
        let raw = os_to_str(&arg, "list argument")?;
        let (flag, inline) = split_flag(raw);
        match flag {
            "--dir" => {
                let val = take_value(flag, inline, &mut iter)?;
                dir_override = Some(PathBuf::from(val));
            }
            other => return Err(format!("unknown argument for list: {other}")),
        }
    }
    Ok(Command::List { dir_override })
}

fn parse_get(
    mut iter: std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<Command, String> {
    let mut dir_override = None;
    let mut name = None;
    while let Some(arg) = iter.next() {
        let raw = os_to_str(&arg, "get argument")?;
        if raw == "--" {
            if let Some(next) = iter.next() {
                if name.is_some() {
                    return Err("get takes exactly one session NAME".to_owned());
                }
                name = Some(os_to_str(&next, "session NAME")?.to_owned());
            }
            break;
        }
        if raw.starts_with('-') {
            let (flag, inline) = split_flag(raw);
            match flag {
                "--dir" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    dir_override = Some(PathBuf::from(val));
                }
                other => return Err(format!("unknown flag for get: {other}")),
            }
        } else if name.is_none() {
            name = Some(raw.to_owned());
        } else {
            return Err("get takes exactly one session NAME".to_owned());
        }
    }
    if iter.next().is_some() {
        return Err("get takes exactly one session NAME".to_owned());
    }
    let name = name.ok_or_else(|| "get requires a session NAME".to_owned())?;
    validate_session_name(&name)?;
    Ok(Command::Get { dir_override, name })
}

fn parse_kill(
    mut iter: std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<Command, String> {
    let mut dir_override = None;
    let mut name = None;
    let mut force = false;
    while let Some(arg) = iter.next() {
        let raw = os_to_str(&arg, "kill argument")?;
        if raw == "--" {
            if let Some(next) = iter.next() {
                if name.is_some() {
                    return Err("kill takes exactly one session NAME".to_owned());
                }
                name = Some(os_to_str(&next, "session NAME")?.to_owned());
            }
            break;
        }
        if raw.starts_with('-') {
            let (flag, inline) = split_flag(raw);
            match flag {
                "--force" | "-f" => {
                    if inline.is_some() {
                        return Err("--force does not take a value".to_owned());
                    }
                    force = true;
                }
                "--dir" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    dir_override = Some(PathBuf::from(val));
                }
                other => return Err(format!("unknown flag for kill: {other}")),
            }
        } else if name.is_none() {
            name = Some(raw.to_owned());
        } else {
            return Err("kill takes exactly one session NAME".to_owned());
        }
    }
    if iter.next().is_some() {
        return Err("kill takes exactly one session NAME".to_owned());
    }
    let name = name.ok_or_else(|| "kill requires a session NAME".to_owned())?;
    validate_session_name(&name)?;
    Ok(Command::Kill {
        dir_override,
        name,
        force,
    })
}

fn parse_version(
    mut iter: std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<Command, String> {
    let mut dir_override = None;
    while let Some(arg) = iter.next() {
        let raw = os_to_str(&arg, "version argument")?;
        let (flag, inline) = split_flag(raw);
        match flag {
            "--dir" => {
                let val = take_value(flag, inline, &mut iter)?;
                dir_override = Some(PathBuf::from(val));
            }
            other => return Err(format!("unknown argument for version: {other}")),
        }
    }
    Ok(Command::Version { dir_override })
}

fn parse_daemon(
    mut iter: std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<Command, String> {
    let mut dir = None;
    let mut name = None;
    let mut pipe_name = None;
    let mut ready_pipe = None;
    let mut rows = 24u16;
    let mut cols = 80u16;
    let mut shell = None;
    let mut after_shell = false;
    let mut labels = BTreeMap::new();

    while let Some(arg) = iter.next() {
        let raw = os_to_str(&arg, "__daemon flag")?;
        if raw == "--" {
            break;
        }
        let (flag, inline) = split_flag(raw);
        match flag {
            "--dir" => dir = Some(PathBuf::from(take_value(flag, inline, &mut iter)?)),
            "--name" => {
                let val = take_value(flag, inline, &mut iter)?;
                let s = os_to_str(&val, flag)?.to_owned();
                validate_session_name(&s)?;
                name = Some(s);
            }
            "--pipe" => {
                let val = take_value(flag, inline, &mut iter)?;
                pipe_name = Some(os_to_str(&val, flag)?.to_owned());
            }
            "--ready-pipe" => {
                let val = take_value(flag, inline, &mut iter)?;
                ready_pipe = Some(os_to_str(&val, flag)?.to_owned());
            }
            "--rows" => {
                let val = take_value(flag, inline, &mut iter)?;
                rows = parse_u16_dim(flag, os_to_str(&val, flag)?)?;
            }
            "--cols" => {
                let val = take_value(flag, inline, &mut iter)?;
                cols = parse_u16_dim(flag, os_to_str(&val, flag)?)?;
            }
            "--shell" => {
                let val = take_value(flag, inline, &mut iter)?;
                if !val.is_empty() {
                    shell = Some(val);
                }
            }
            "--after-shell" => {
                after_shell = true;
            }
            "--labels" => {
                let val = take_value(flag, inline, &mut iter)?;
                parse_labels_arg(os_to_str(&val, flag)?, &mut labels)?;
            }
            other => return Err(format!("unknown __daemon flag: {other}")),
        }
    }
    let command: Vec<OsString> = iter.collect();
    Ok(Command::Daemon(DaemonArgs {
        dir: dir.ok_or_else(|| "__daemon requires --dir".to_owned())?,
        name: name.ok_or_else(|| "__daemon requires --name".to_owned())?,
        pipe_name: pipe_name.ok_or_else(|| "__daemon requires --pipe".to_owned())?,
        ready_pipe: ready_pipe.ok_or_else(|| "__daemon requires --ready-pipe".to_owned())?,
        rows,
        cols,
        shell,
        after_shell,
        labels,
        command,
    }))
}

fn parse_run_wrapped(
    mut iter: std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<Command, String> {
    let mut after_shell = None;
    while let Some(arg) = iter.peek() {
        let Some(s) = arg.to_str() else { break };
        if s == "--" {
            iter.next();
            break;
        }
        if !s.starts_with('-') {
            break;
        }
        let owned = iter.next().unwrap();
        let raw = owned.to_str().unwrap();
        let (flag, inline) = split_flag(raw);
        match flag {
            "--after-shell" => {
                after_shell = Some(take_value(flag, inline, &mut iter)?);
            }
            other => return Err(format!("unknown __run-wrapped flag: {other}")),
        }
    }
    let program = iter
        .next()
        .ok_or_else(|| "__run-wrapped requires a program path".to_owned())?;
    let args: Vec<OsString> = iter.collect();
    Ok(Command::RunWrapped {
        program,
        args,
        after_shell,
    })
}

/// Resolve the namespace directory (`ZMX_DIR` override or environment variable).
pub fn resolve_namespace_dir(override_dir: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = override_dir {
        if dir.as_os_str().is_empty() {
            return Err("namespace directory (--dir) must not be empty".to_owned());
        }
        return Ok(dir.to_path_buf());
    }
    if let Some(val) = std::env::var_os("ZMX_DIR")
        && !val.is_empty()
    {
        return Ok(PathBuf::from(val));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        && !local.is_empty()
    {
        return Ok(PathBuf::from(local).join("easl").join("sessions"));
    }
    Err("ZMX_DIR is not set and LOCALAPPDATA is unavailable".to_owned())
}

/// Formats `easl-session version` output with `\t` and `\n`, matching `easld`'s `logDir()`.
pub fn format_version(zmx_dir: &Path) -> String {
    let logs = zmx_dir.join("logs");
    format!(
        "easl-session\t{VERSION}\nsocket_dir\t{}\nlog_dir\t{}\n",
        zmx_dir.display(),
        logs.display()
    )
}

/// Formats `easl-session get NAME` output: labels ONLY, space-separated sorted `k=v` pairs.
pub fn format_labels(labels: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    for (idx, (k, v)) in labels.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(k);
        out.push('=');
        out.push_str(v);
    }
    out.push('\n');
    out
}

/// Sanitizes an arbitrary string (such as `cwd` or `cmd`) for inclusion in a TSV `list` field.
pub fn sanitize_tsv_value(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c == '\t' || c == '\r' || c == '\n' || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Formats a live session row for `easl-session list`, matching `easld/internal/session/session.go::Parse`.
/// Uses Unix `\n` line endings so `strings.Split(output, "\n")` never sees trailing `\r` on labels.
pub fn format_list_line(status: &SessionStatus) -> String {
    let cwd = sanitize_tsv_value(&status.cwd);
    let cmd = sanitize_tsv_value(&status.cmd);
    let mut line = format!(
        "  name={}\tpid={}\tclients={}\tcreated={}\tcwd={}\tcmd={}",
        status.name, status.pid, status.clients, status.created, cwd, cmd
    );
    for (k, v) in &status.labels {
        if !BUILTIN_FIELDS.contains(&k.as_str())
            && validate_label_token(k)
            && validate_label_token(v)
        {
            line.push('\t');
            line.push_str(k);
            line.push('=');
            line.push_str(v);
        }
    }
    line.push('\n');
    line
}

pub fn format_list_unreachable(name: &str) -> String {
    format!("  name={name}\terr=Timeout\tstatus=unreachable\n")
}

pub fn format_list_cleaning_up(name: &str) -> String {
    format!("  name={name}\terr=ConnectionRefused\tstatus=cleaning up\n")
}

pub fn format_list_empty(dir: &Path) -> String {
    format!("no sessions found in {}\n", dir.display())
}

/// Sanitizes error text in guarded attach mode so diagnostics can never forge `EASL-OWNED` or `EASL!`.
pub fn sanitize_diagnostic(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c == '\n' || !c.is_control())
        .collect();
    cleaned
        .replace("EASL-OWNED", "EASL OWNED")
        .replace("EASL!", "EASL ")
}

/// Formats a guard refusal line matching `clients/desktop/src/terminal_pty.rs::guard_frames`.
pub fn format_refusal(code: &str) -> String {
    format!("\r\nEASL!{code}\r\n")
}
