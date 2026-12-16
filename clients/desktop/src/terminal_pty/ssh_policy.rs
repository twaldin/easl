//! Audit the proxy directives that OpenSSH masks in a proxied config dump.
use super::{AttachFailure, Ssh, checked_config, config_value, diagnostic, ssh_output};
use smol::channel::Receiver;
use std::ffi::OsStr;
use std::io::Read;
use std::iter::{FilterMap, Peekable};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
};
use std::path::Path;
use std::str::Lines;
use std::time::SystemTime;

const PLACEHOLDER: &str = "/bin/false";
const MAX_SOURCE_BYTES: usize = 1024 * 1024;

pub(super) async fn inspect(
    hop: &Ssh,
    stop: &Receiver<()>,
) -> Result<(String, bool), AttachFailure> {
    let started = SystemTime::now();
    // Match exec writes to stderr, not to the bounded OpenSSH log on stdout.
    let mut command = std::process::Command::new(&hop.program);
    command
        .args([
            "-G",
            "-vvv",
            "-E",
            "/dev/stdout",
            "-o",
            "ProxyCommand=/bin/false",
            "-o",
            "ProxyUseFdpass=no",
        ])
        .args(&hop.args);
    let purpose = "SSH proxy policy check";
    let (exit, out, err) = ssh_output(command, purpose, 65536, stop).await?;
    if !exit.success() {
        let reason = diagnostic(&err)
            .or_else(|| diagnostic(&out))
            .unwrap_or_else(|| exit.to_string());
        return Err(AttachFailure::Transient(format!("{purpose}: {reason}")));
    }
    let audit = smol::unblock(move || {
        let mut output = String::from_utf8(out).ok()?;
        let end = output.find("\nhost ")? + 1;
        let (trace, dump) = output.split_at(end);
        if config_value(dump, "proxycommand") != Some(PLACEHOLDER) {
            return None;
        }
        let canonical = matches!(
            config_value(dump, "canonicalizehostname"),
            Some("yes" | "true" | "always")
        );
        let selected = select(trace, started, canonical)?;
        Some((output.split_off(end), selected))
    });
    let (config, selected) = smol::future::or(
        async {
            let _ = stop.recv().await;
            Err("Terminal attach stopped".into())
        },
        async {
            audit.await.ok_or_else(|| AttachFailure::Permanent(
                "Terminal SSH could not verify the proxy directives on a jump host; use a plain ProxyJump chain or a direct SSH alias".into(),
            ))
        },
    )
    .await?;
    let config = checked_config(config)?;

    // Replay both kinds in order; ProxyJump none can still leave ProxyCommand available.
    let has_proxy = if !selected.is_empty() {
        let mut args = vec!["-F", "/dev/null"];
        for line in &selected {
            args.extend(["-o", line.as_str()]);
        }
        let policy = hop.config(&args, stop).await?;
        config_value(&policy, "proxycommand").is_some()
            || config_value(&policy, "proxyjump").is_some()
    } else {
        false
    };
    Ok((config, has_proxy))
}

#[derive(PartialEq)]
enum Event<'a> {
    Read(&'a str),
    Host(&'a str, usize, bool),
    Match,
    MatchResult(bool),
    Include(&'a str, usize, Option<(&'a str, usize, bool)>),
    Reparse,
    Invalid,
}

fn location(prefix: &str) -> Option<(&str, usize)> {
    let (path, n) = prefix.rsplit_once(" line ")?;
    Some((path, n.parse().ok()?))
}

fn event(line: &str) -> Option<Event<'_>> {
    if let Some(path) = line.strip_prefix("debug1: Reading configuration data ") {
        return Some(Event::Read(path));
    }
    if line.starts_with("debug2: checking match for '") {
        return Some(Event::Match);
    }
    match line {
        "debug1: re-parsing configuration" => return Some(Event::Reparse),
        "debug2: match found" => return Some(Event::MatchResult(true)),
        "debug2: match not found" => return Some(Event::MatchResult(false)),
        _ => {}
    }
    if let Some(line) = line.strip_prefix("debug1: ") {
        for (marker, matched) in [
            (": Applying options for ", true),
            (": Skipping Host block because of ", false),
        ] {
            if let Some((prefix, _)) = line.split_once(marker) {
                return Some(
                    location(prefix)
                        .map_or(Event::Invalid, |(path, n)| Event::Host(path, n, matched)),
                );
            }
        }
        if let Some((prefix, detail)) = line.split_once(": include ")
            && detail.ends_with(" matched no files")
        {
            return Some(
                location(prefix).map_or(Event::Invalid, |(path, n)| Event::Include(path, n, None)),
            );
        }
    }
    let (prefix, detail) = line
        .strip_prefix("debug3: ")?
        .split_once(": Including file ")?;
    let parsed = (|| {
        let (path, n) = location(prefix)?;
        let (included, rest) = detail.rsplit_once(" depth ")?;
        let (depth, parse_only) = rest
            .strip_suffix(" (parse only)")
            .map_or((rest, false), |d| (d, true));
        Some(Event::Include(
            path,
            n,
            Some((included, depth.parse().ok()?, parse_only)),
        ))
    })();
    Some(parsed.unwrap_or(Event::Invalid))
}

type Trace<'a> = FilterMap<Lines<'a>, for<'line> fn(&'line str) -> Option<Event<'line>>>;

struct Audit<'a> {
    events: Peekable<Trace<'a>>,
    started: SystemTime,
    remaining: usize,
    selected: Vec<String>,
}

impl Audit<'_> {
    fn pass(&mut self) -> Option<()> {
        let mut read = false;
        while let Some(Event::Read(path)) =
            self.events.next_if(|event| matches!(event, Event::Read(_)))
        {
            self.file(path, 0, true)?;
            read = true;
        }
        read.then_some(())
    }

    fn file(&mut self, path: &str, depth: usize, enabled: bool) -> Option<()> {
        if depth > 16 {
            return None;
        }
        let decoded = decode_path(path)?;
        let path_on_disk = Path::new(OsStr::from_bytes(&decoded));
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path_on_disk)
            .ok()?;
        let before = file.metadata().ok()?;
        let started = self.started.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        if !before.is_file()
            || (before.ctime(), before.ctime_nsec())
                >= (
                    i64::try_from(started.as_secs()).ok()?,
                    i64::from(started.subsec_nanos()),
                )
        {
            return None;
        }
        let mut source = Vec::new();
        (&mut file)
            .take(self.remaining as u64 + 1)
            .read_to_end(&mut source)
            .ok()?;
        self.remaining = self.remaining.checked_sub(source.len())?;
        let after = std::fs::metadata(path_on_disk).ok()?;
        if (
            before.dev(),
            before.ino(),
            before.ctime(),
            before.ctime_nsec(),
            before.len(),
        ) != (
            after.dev(),
            after.ino(),
            after.ctime(),
            after.ctime_nsec(),
            after.len(),
        ) {
            return None;
        }

        let mut active = enabled;
        for (index, row) in source.split(|&b| b == b'\n').enumerate() {
            let row = row.split(|&b| b == 0).next()?;
            let n = index + 1;
            match keyword(row) {
                Some(Keyword::Host) => {
                    active = false;
                    if let Some(Event::Host(_, _, matched)) = self.events.next_if(|event| {
                        matches!(event, Event::Host(file, line, _) if *file == path && *line == n)
                    }) {
                        if !enabled {
                            return None;
                        }
                        active = matched;
                    }
                }
                Some(Keyword::Match) => {
                    if self.events.next()? != Event::Match {
                        return None;
                    }
                    let Event::MatchResult(matched) = self.events.next()? else {
                        return None;
                    };
                    active = enabled && matched;
                }
                Some(Keyword::Include) => {
                    let mut saw_include = false;
                    while let Some(Event::Include(_, _, entry)) = self.events.next_if(|event| {
                        matches!(event, Event::Include(file, line, _) if *file == path && *line == n)
                    }) {
                        saw_include = true;
                        if let Some((child, parent_depth, parse_only)) = entry {
                            if parent_depth != depth || parse_only == active || self.events.next()? != Event::Read(child) {
                                return None;
                            }
                            self.file(child, depth + 1, active)?;
                        }
                    }
                    if !saw_include {
                        return None;
                    }
                }
                Some(Keyword::Proxy) if active => {
                    self.selected
                        .push(std::str::from_utf8(row).ok()?.to_owned());
                }
                _ => {}
            }
        }
        Some(())
    }
}

fn audited_event(line: &str) -> Option<Event<'_>> {
    if ["debug1: ", "debug2: ", "debug3: "]
        .iter()
        .any(|prefix| line.starts_with(*prefix))
    {
        event(line)
    } else if config_warning(line).is_some() {
        None
    } else {
        Some(Event::Invalid)
    }
}

// -E puts OpenSSH's own warnings in the trace, not in Match exec's stderr.
fn config_warning(line: &str) -> Option<()> {
    let (prefix, detail) = line.rsplit_once(": ")?;
    location(prefix)?;
    let option = detail
        .strip_prefix("Unsupported option \"")
        .or_else(|| detail.strip_prefix("Deprecated option \""))?
        .strip_suffix('"')?;
    (!option.is_empty() && option.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(())
}

fn select(trace: &str, started: SystemTime, canonical: bool) -> Option<Vec<String>> {
    let mut lines = trace.lines();
    if !lines.next()?.starts_with("OpenSSH_") {
        return None;
    }
    let mut audit = Audit {
        events: lines
            .filter_map(audited_event as fn(&str) -> Option<Event<'_>>)
            .peekable(),
        started,
        remaining: MAX_SOURCE_BYTES,
        selected: Vec::new(),
    };
    audit.pass()?;
    if audit.events.next_if_eq(&Event::Reparse).is_some() {
        audit.pass()?;
    } else if canonical {
        return None;
    }
    audit.events.next().is_none().then_some(audit.selected)
}

fn decode_path(path: &str) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            decoded.push(byte);
            continue;
        }
        let digit = bytes.next()?;
        if digit == b'\\' {
            decoded.push(digit);
        } else {
            let octal = |b: u8| (b'0'..=b'7').contains(&b).then(|| u16::from(b - b'0'));
            let byte = 64 * octal(digit)? + 8 * octal(bytes.next()?)? + octal(bytes.next()?)?;
            decoded.push(u8::try_from(byte).ok()?);
        }
    }
    // OpenSSH logs root paths with a 200-byte precision. Never reopen a prefix.
    (!decoded.is_empty() && decoded.len() < 200 && !decoded.contains(&0)).then_some(decoded)
}

#[derive(Clone, Copy)]
enum Keyword {
    Host,
    Match,
    Include,
    Proxy,
}

fn keyword(row: &[u8]) -> Option<Keyword> {
    let whitespace = |b| matches!(b, b' ' | b'\t' | b'\r' | b'\n');
    let trim = |s: &[u8]| s.iter().position(|&b| !whitespace(b));
    let row = &row[trim(row)?..];
    let row = if row[0] == b'=' {
        &row[trim(&row[1..])? + 1..]
    } else {
        row
    };
    let end = row
        .iter()
        .position(|&b| whitespace(b) || matches!(b, b'=' | b'"'))
        .unwrap_or(row.len());
    let (head, rest) = row.split_at(end);
    let quoted = if let Some(rest) = rest.strip_prefix(b"\"") {
        &rest[..rest.iter().position(|&b| b == b'"')?]
    } else {
        &[]
    };
    const KEYWORDS: [(&[u8], Keyword); 5] = [
        (b"Host", Keyword::Host),
        (b"Match", Keyword::Match),
        (b"Include", Keyword::Include),
        (b"ProxyCommand", Keyword::Proxy),
        (b"ProxyJump", Keyword::Proxy),
    ];
    KEYWORDS.into_iter().find_map(|(name, kind)| {
        (head.len() + quoted.len() == name.len()
            && head.eq_ignore_ascii_case(&name[..head.len()])
            && quoted.eq_ignore_ascii_case(&name[head.len()..]))
        .then_some(kind)
    })
}
