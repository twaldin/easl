//! What an HTML tile's page may ask of the viewer, over its one channel. Pages are untrusted, so
//! each message is parsed against a strict schema, as Swift's `HtmlMessage` does.

use regex::Regex;
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

const MESSAGE_BYTES: usize = 64 * 1024;
/// The most that comes over the channel at once: a message, and the number of its promise.
pub(super) const PAYLOAD_BYTES: usize = MESSAGE_BYTES + 32;
const VALUE_BYTES: usize = 16 * 1024;
pub(super) const STATE_BYTES: usize = 256 * 1024;
const MAX_LINE: usize = 10_000_000;
const EXCERPT_LINES: usize = 400;
/// The largest file an excerpt reads.
pub(super) const EXCERPT_BYTES: u64 = 4 * 1024 * 1024;
const PERMIT: Duration = Duration::from_millis(1500);

pub(super) type Reply<T = Value> = Result<T, String>;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Place {
    pub(super) path: String,
    pub(super) lines: Option<(usize, usize)>,
    pub(super) symbol: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Target {
    Id(String),
    Key(String),
}

#[derive(Debug, PartialEq)]
pub(super) enum Message {
    Excerpt(Place),
    Open(Place),
    State(Option<String>),
    Set(String, Value),
    Submit(Vec<String>),
    Rendered(Option<f64>),
    Send,
    GoTo(Target),
}

fn size_of(value: &Value) -> usize {
    serde_json::to_string(value).map_or(usize::MAX, |text| text.len())
}

fn too_large(size: usize, limit: usize) -> String {
    format!("message too large ({size} bytes, limit {limit})")
}

/// The refusal of a payload past [`PAYLOAD_BYTES`], as the bridge in the page words it too.
pub(super) fn refused(payload: usize) -> String {
    too_large(payload, MESSAGE_BYTES)
}

fn invalid(field: &str, why: &str) -> String {
    format!("invalid {field}: {why}")
}

impl Message {
    pub(super) fn parse(value: &Value) -> Reply<Self> {
        let size = size_of(value);
        if size > MESSAGE_BYTES {
            return Err(too_large(size, MESSAGE_BYTES));
        }
        let object = value.as_object().ok_or("malformed message: message must be an object")?;
        let kind = object.get("type").and_then(Value::as_str).ok_or("malformed message: missing type")?;
        let fields: &[&str] = match kind {
            "code.excerpt" | "code.open" => &["path", "lines", "symbol"],
            "state.get" => &["key"],
            "state.set" => &["key", "value"],
            "state.submit" => &["keys"],
            "view.rendered" => &["scrollY"],
            "send" => &["payload"],
            "object.goTo" => &["id", "key"],
            _ => return Err(format!("unknown message type {kind}")),
        };
        if let Some(extra) = object.keys().filter(|key| *key != "type" && !fields.contains(&key.as_str())).min() {
            return Err(format!("unexpected field {extra}"));
        }
        Ok(match kind {
            "code.excerpt" => Self::Excerpt(Place::parse(object)?),
            "code.open" => Self::Open(Place::parse(object)?),
            "state.get" => Self::State(object.get("key").map(|key| state_key(Some(key))).transpose()?),
            "state.set" => {
                let key = state_key(object.get("key"))?;
                if key == "submitted" {
                    return Err(invalid("key", "submitted is reserved for Submit"));
                }
                let value = object.get("value").ok_or_else(|| invalid("value", "required"))?;
                let size = size_of(value);
                if size > VALUE_BYTES {
                    return Err(too_large(size, VALUE_BYTES));
                }
                Self::Set(key, value.clone())
            }
            "state.submit" => Self::Submit(submit_keys(object.get("keys"))?),
            "view.rendered" => Self::Rendered(match object.get("scrollY") {
                None => None,
                Some(y) => Some(y.as_f64().filter(|y| (0. ..=10_000_000.).contains(y))
                    .ok_or_else(|| invalid("scrollY", "must be a number between 0 and 10000000"))?),
            }),
            "send" => {
                object.get("payload").ok_or_else(|| invalid("payload", "required"))?;
                Self::Send
            }
            _ => Self::GoTo(Target::parse(object)?),
        })
    }
}

fn state_key(value: Option<&Value>) -> Reply<String> {
    value.and_then(Value::as_str)
        .filter(|key| (1..=128).contains(&key.len())
            && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte)))
        .map(str::to_owned)
        .ok_or_else(|| invalid("key", "must be 1-128 characters of [A-Za-z0-9_.:-]"))
}

fn submit_keys(value: Option<&Value>) -> Reply<Vec<String>> {
    let keys = value.and_then(Value::as_array).filter(|keys| keys.iter().all(Value::is_string))
        .ok_or_else(|| invalid("keys", "must be an array of state keys"))?;
    let distinct = keys.iter().enumerate().all(|(i, key)| !keys[..i].contains(key));
    if !(1..=16).contains(&keys.len()) || !distinct {
        return Err(invalid("keys", "must contain 1-16 distinct state keys"));
    }
    let keys = keys.iter().map(|key| state_key(Some(key))).collect::<Reply<Vec<_>>>()?;
    if keys.iter().any(|key| key == "submitted" || key == "applied") {
        return Err(invalid("keys", "submitted and applied cannot be submitted"));
    }
    Ok(keys)
}

impl Target {
    fn parse(object: &Map<String, Value>) -> Reply<Self> {
        let (field, value) = match (object.get("id"), object.get("key")) {
            (Some(id), None) => ("id", id),
            (None, Some(key)) => ("key", key),
            _ => return Err("malformed message: exactly one of id or key is required".into()),
        };
        let value = value.as_str().filter(|value| (1..=1024).contains(&value.len()) && !value.contains('\0'))
            .ok_or_else(|| invalid(field, "required nonempty string of at most 1024 bytes without NUL"))?
            .to_owned();
        Ok(if field == "id" { Self::Id(value) } else { Self::Key(value) })
    }
}

impl Place {
    fn parse(object: &Map<String, Value>) -> Reply<Self> {
        let path = object.get("path").and_then(Value::as_str).filter(|path| !path.is_empty())
            .ok_or_else(|| invalid("path", "required string"))?;
        if path.len() > 1024 {
            return Err(invalid("path", "longer than 1024 bytes"));
        }
        if path.contains('\0') {
            return Err(invalid("path", "contains NUL"));
        }
        let lines = object.get("lines").map(|lines| {
            lines.as_str().and_then(line_range)
                .ok_or_else(|| invalid("lines", "must be \"N\" or \"N-M\" with 1 <= N <= M"))
        }).transpose()?;
        let symbol = object.get("symbol").map(|symbol| {
            symbol.as_str()
                .filter(|symbol| !symbol.is_empty() && symbol.chars().count() <= 200
                    && symbol.chars().all(|c| c.is_alphanumeric() || "_$.:".contains(c)))
                .map(str::to_owned)
                .ok_or_else(|| invalid("symbol", "must be an identifier of at most 200 characters"))
        }).transpose()?;
        Ok(Self { path: path.into(), lines, symbol })
    }

    /// The path under the page's root, which must not leave it.
    pub(super) fn relative(&self) -> Reply<String> {
        let parts: Vec<&str> = self.path.split('/').filter(|part| !part.is_empty() && *part != ".").collect();
        if self.path.starts_with(['/', '~']) || parts.is_empty() || parts.contains(&"..") {
            return Err(format!("{} is outside the board root", self.path));
        }
        Ok(parts.join("/"))
    }
}

fn line_range(text: &str) -> Option<(usize, usize)> {
    let (start, end) = text.split_once('-').unwrap_or((text, text));
    let number = |text: &str| {
        ((1..=8).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse::<usize>().ok()).flatten()
    };
    let (start, end) = (number(start)?, number(end)?);
    (start >= 1 && end >= start && end <= MAX_LINE).then_some((start, end))
}

/// One real click or key lets the page act once for the user within 1.5 seconds, as Swift's
/// `HtmlGesturePermit`. Events that a script makes never arm it.
#[derive(Default)]
pub(super) struct Permit(Option<(Instant, Gesture)>);

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Gesture {
    Click,
    Enter,
    Key,
}

impl Permit {
    pub(super) fn arm(&mut self, now: Instant, gesture: Gesture) {
        self.0 = Some((now, gesture));
    }

    pub(super) fn reset(&mut self) {
        self.0 = None;
    }

    pub(super) fn spend(&mut self, now: Instant, navigation: bool) -> bool {
        self.0.take().is_some_and(|(at, gesture)| {
            now.duration_since(at) <= PERMIT && (!navigation || gesture != Gesture::Key)
        })
    }
}

/// `state` with one key set, or removed if `value` is null; an error once it holds too much.
pub(super) fn set_state(state: &Map<String, Value>, key: &str, value: &Value) -> Reply<Map<String, Value>> {
    let mut next = state.clone();
    if value.is_null() {
        next.remove(key);
    } else {
        next.insert(key.to_owned(), value.clone());
    }
    bounded(next)
}

/// The state after submitting `keys` as `id`: their values move to `submitted`. Also the patch
/// that writes it, in which null removes a key.
pub(super) fn submit(
    state: &Map<String, Value>, keys: &[String], id: &str, at: &str,
) -> Reply<(Map<String, Value>, Value)> {
    let mut next = state.clone();
    let fields: Map<String, Value> = keys.iter()
        .map(|key| (key.clone(), next.remove(key).unwrap_or(Value::Null)))
        .collect();
    let payload = size_of(&json!({"submit": id, "fields": fields}));
    if payload > MESSAGE_BYTES {
        return Err(too_large(payload, MESSAGE_BYTES));
    }
    let submitted = json!({"id": id, "at": at, "fields": fields});
    let mut patch: Map<String, Value> = keys.iter().map(|key| (key.clone(), Value::Null)).collect();
    patch.insert("submitted".into(), submitted.clone());
    next.insert("submitted".into(), submitted);
    Ok((bounded(next)?, Value::Object(patch)))
}

fn bounded(state: Map<String, Value>) -> Reply<Map<String, Value>> {
    let state = Value::Object(state);
    let size = size_of(&state);
    match state {
        Value::Object(state) if size <= STATE_BYTES => Ok(state),
        _ => Err(too_large(size, STATE_BYTES)),
    }
}

/// `props.allowNetwork` as hosts: `host`, `host:port` or `*.host`. Anything else is no host.
pub(super) fn allowed_host(entry: &str) -> Option<String> {
    let lower = entry.to_lowercase();
    let (wildcard, rest) = lower.strip_prefix("*.").map_or((false, lower.as_str()), |rest| (true, rest));
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) => {
            let digits = (1..=5).contains(&port.len()) && port.bytes().all(|byte| byte.is_ascii_digit());
            (host, Some(port.parse::<u16>().ok().filter(|port| digits && *port > 0)?))
        }
        None => (rest, None),
    };
    let label = |label: &str| (1..=63).contains(&label.len()) && !label.starts_with('-') && !label.ends_with('-')
        && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if host.len() > 253 || !host.split('.').all(label) {
        return None;
    }
    Some(format!("{}{host}{}", if wildcard { "*." } else { "" }, port.map_or(String::new(), |port| format!(":{port}"))))
}

/// What `<canvas-code>` shows of a file, anchored by lines or a symbol. An anchor that is not
/// there makes it stale and says why, instead of showing other code.
pub(super) fn excerpt(place: &Place, path: &str, file: Reply<Vec<u8>>) -> Value {
    let language = language(path);
    let show = |start: usize, lines: &[&str], stale: Option<String>, truncated: bool| json!({
        "path": path, "start": start, "end": if lines.is_empty() { 0 } else { start + lines.len() - 1 },
        "lines": lines, "symbol": place.symbol, "language": language, "stale": stale.is_some(),
        "reason": stale, "truncated": truncated,
    });
    let failed = |reason: String| show(0, &[], Some(reason), false);
    let bytes = match file {
        Ok(bytes) => bytes,
        Err(reason) => return failed(reason),
    };
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return failed(format!("{path} is a binary file"));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let cut = |start: usize, end: usize, stale: Option<String>| {
        let last = end.min(start + EXCERPT_LINES - 1);
        show(start, &lines[start - 1..last], stale, last < end)
    };
    let mut stale = None;
    if let Some(symbol) = &place.symbol {
        if let Some((start, end)) = symbol_range(symbol, &lines, language) {
            return cut(start, end, None);
        }
        stale = Some(format!("symbol {symbol} not found in {path}"));
    }
    let Some((start, end)) = place.lines else {
        return match stale {
            Some(reason) => failed(reason),
            None if lines.is_empty() => show(0, &[], None, false),
            None => cut(1, lines.len(), None),
        };
    };
    let and = |reason: String| Some(stale.as_ref().map_or(reason.clone(), |first| format!("{first}; {reason}")));
    if start > lines.len() {
        return failed(and(format!("lines {start}-{end} are past the end of {path} ({} lines)", lines.len())).unwrap());
    }
    if end > lines.len() {
        return cut(start, lines.len(), and(format!("{path} has only {} lines", lines.len())));
    }
    cut(start, end, stale.clone())
}

fn language(path: &str) -> Option<&'static str> {
    let extension = path.rsplit('/').next()?.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match extension.as_str() {
        "swift" => "swift",
        "ts" | "tsx" | "mts" | "cts" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "rs" => "rust",
        "go" => "go",
        "rb" => "ruby",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "m" | "mm" => "objc",
        "cs" => "csharp",
        "sh" | "bash" | "zsh" => "shell",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "md" | "markdown" => "markdown",
        "html" | "htm" => "html",
        "css" => "css",
        "sql" => "sql",
        "zig" => "zig",
        "lua" => "lua",
        _ => return None,
    })
}

/// The lines of a declaration, with the comments and attributes right above it. `Outer.inner`
/// or `Outer::inner` finds `inner` inside `Outer`.
pub(super) fn symbol_range(symbol: &str, lines: &[&str], language: Option<&str>) -> Option<(usize, usize)> {
    let path = symbol.replace("::", ".");
    let (mut from, mut to, mut found) = (0, lines.len(), None);
    for (depth, name) in path.split('.').filter(|name| !name.is_empty()).enumerate() {
        let at = declaration(name, lines, from + usize::from(depth > 0), to)?;
        let end = extent(at, lines, language);
        found = Some((at, end));
        (from, to) = (at, end + 1);
    }
    let (mut start, end) = found?;
    while start > 0 && preamble(lines[start - 1]) {
        start -= 1;
    }
    Some((start + 1, end + 1))
}

fn declaration(name: &str, lines: &[&str], from: usize, to: usize) -> Option<usize> {
    const MODIFIERS: &str = r"(?:(?:export|default|public|private|internal|fileprivate|open|static|final|async|override|abstract|protected|mutating|nonisolated|readonly|declare|extern|inline|virtual|unsafe|pub(?:\([^)]*\))?|@[\w.]+(?:\([^)]*\))?)\s+)*";
    const KEYWORDS: &str = r"(?:macro_rules!|typealias|namespace|interface|extension|function\*|function|protocol|package|struct|record|object|module|trait|macro|const|class|union|actor|type|impl|func|enum|val|var|mod|let|fun|def|fn)";
    let name = regex::escape(name);
    [
        format!(r"^\s*{MODIFIERS}{KEYWORDS}\s+{name}(?:[^\w$]|$)"),
        format!(r"^\s*func\s+\([^)]*\)\s*{name}\s*\("),
        format!(r"^\s*(?:(?:public|private|protected|static|async|readonly|override|get|set)\s+)*{name}\s*(?:<[^>]*>)?\s*\([^)]*\)\s*(?::[^{{=]+)?\{{\s*$"),
    ].iter().find_map(|pattern| {
        let pattern = Regex::new(pattern).ok()?;
        (from..to).find(|&at| pattern.is_match(lines[at]))
    })
}

fn preamble(line: &str) -> bool {
    let line = line.trim_start();
    ["//", "/*", "*", "@", "#["].iter().any(|start| line.starts_with(start))
}

/// The last line of the declaration that starts on `start`: where its braces close, its indented
/// block ends, or its statement does.
fn extent(start: usize, lines: &[&str], language: Option<&str>) -> usize {
    let indented = language == Some("python") || lines[start].trim_end().ends_with(':');
    let (mut braces, mut parens, mut opened, mut comment) = (0i32, 0i32, false, false);
    for (at, line) in lines.iter().enumerate().skip(start) {
        let mut chars = line.chars().peekable();
        let mut quote = None;
        while let Some(c) = chars.next() {
            let next = chars.peek().copied();
            if comment {
                if c == '*' && next == Some('/') {
                    comment = false;
                    chars.next();
                }
            } else if let Some(open) = quote {
                if c == '\\' {
                    chars.next();
                } else if c == open {
                    quote = None;
                }
            } else {
                match c {
                    '/' if next == Some('/') => break,
                    '/' if next == Some('*') => {
                        comment = true;
                        chars.next();
                    }
                    '#' if indented => break,
                    '"' | '`' => quote = Some(c),
                    // A Rust lifetime is no quote.
                    '\'' if language != Some("rust") => quote = Some(c),
                    '(' | '[' => parens += 1,
                    ')' | ']' => parens -= 1,
                    '{' if !indented => {
                        braces += 1;
                        opened = true;
                    }
                    '}' if !indented => {
                        braces -= 1;
                        if opened && braces <= 0 {
                            return at;
                        }
                    }
                    _ => {}
                }
            }
        }
        if !opened && parens <= 0 {
            if indented {
                return indented_end(at, indent(lines[start]), lines);
            }
            let line = line.trim();
            let continues = ["(", ",", "=", "->", "=>", ":", "<", "&&", "||", "+"].iter().any(|end| line.ends_with(end))
                || lines.get(at + 1).is_some_and(|next| next.trim_start().starts_with('{'));
            if !continues {
                return at;
            }
        }
    }
    lines.len() - 1
}

fn indented_end(header: usize, depth: usize, lines: &[&str]) -> usize {
    lines.iter().enumerate().skip(header + 1)
        .filter(|(_, line)| !line.trim().is_empty())
        .take_while(|(_, line)| indent(line) > depth)
        .last()
        .map_or(header, |(at, _)| at)
}

fn indent(line: &str) -> usize {
    line.chars().take_while(|c| matches!(c, ' ' | '\t')).map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(value: Value) -> String {
        Message::parse(&value).unwrap_err()
    }

    #[test]
    fn messages_keep_their_limits_and_fields() {
        let text = |bytes: usize| "x".repeat(bytes);
        assert!(refused(json!({"type": "send", "payload": text(MESSAGE_BYTES)})).starts_with("message too large ("));
        assert_eq!(Message::parse(&json!({"type": "send", "payload": text(MESSAGE_BYTES - 100)})), Ok(Message::Send));
        assert_eq!(refused(json!({"type": "state.set", "key": "a", "value": text(VALUE_BYTES)})),
            format!("message too large ({} bytes, limit 16384)", VALUE_BYTES + 2));
        assert_eq!(refused(json!({"type": "state.set", "key": "submitted", "value": 1})),
            "invalid key: submitted is reserved for Submit");
        assert_eq!(refused(json!({"type": "state.set", "key": "a b", "value": 1})),
            "invalid key: must be 1-128 characters of [A-Za-z0-9_.:-]");
        assert_eq!(refused(json!({"type": "send", "payload": 1, "from": "obj_user"})), "unexpected field from");
        assert_eq!(refused(json!({"type": "network.url", "url": "x"})), "unknown message type network.url");
        assert_eq!(refused(json!({"type": "object.goTo", "id": "a", "key": "b"})),
            "malformed message: exactly one of id or key is required");
        for keys in [json!([]), json!(["a", "a"]), json!(["applied"]), json!([1]), json!((0..17).map(|n| n.to_string()).collect::<Vec<_>>())] {
            assert!(refused(json!({"type": "state.submit", "keys": keys})).starts_with("invalid keys: "), "{keys}");
        }
    }

    #[test]
    fn excerpt_paths_stay_under_the_root() {
        let at = |path: &str| Place { path: path.into(), lines: None, symbol: None }.relative();
        assert_eq!(at("./src//a.rs").as_deref(), Ok("src/a.rs"));
        for path in ["/etc/passwd", "~/a", "src/../../a", "..", "."] {
            assert!(at(path).is_err(), "{path}");
        }
    }

    #[test]
    fn a_gesture_lets_a_page_act_once_and_only_while_it_is_fresh() {
        let now = Instant::now();
        let mut permit = Permit::default();
        assert!(!permit.spend(now, false));
        permit.arm(now, Gesture::Click);
        assert!(permit.spend(now + PERMIT, true));
        assert!(!permit.spend(now, false), "one click let a page act twice");
        permit.arm(now, Gesture::Key);
        assert!(!permit.spend(now, true), "typing let a page navigate");
        permit.arm(now, Gesture::Click);
        assert!(!permit.spend(now + PERMIT + Duration::from_millis(1), false));
        permit.arm(now, Gesture::Click);
        permit.reset();
        assert!(!permit.spend(now, false), "a new document spent the old one's click");
    }

    #[test]
    fn submit_moves_the_drafts_and_state_stays_bounded() {
        let state = json!({"draft": "yes", "cards": [1]}).as_object().unwrap().clone();
        let (next, patch) = submit(&state, &["draft".into(), "gone".into()], "sub_1", "now").unwrap();
        let submitted = json!({"id": "sub_1", "at": "now", "fields": {"draft": "yes", "gone": null}});
        assert_eq!(Value::Object(next), json!({"cards": [1], "submitted": submitted}));
        assert_eq!(patch, json!({"draft": null, "gone": null, "submitted": submitted}));
        let big = json!({"a": "x".repeat(STATE_BYTES)}).as_object().unwrap().clone();
        assert!(set_state(&big, "b", &json!(1)).is_err());
        assert!(submit(&big, &["a".into()], "sub_1", "now").is_err());
    }

    #[test]
    fn a_malformed_network_entry_opens_nothing() {
        for (entry, host) in [("Example.com", "example.com"), ("*.a.io:8080", "*.a.io:8080"), ("localhost:3000", "localhost:3000")] {
            assert_eq!(allowed_host(entry).as_deref(), Some(host));
        }
        for entry in ["*", "", "http://a.com", "a.com/x", "u@a.com", "a.*.com", "a.com:0", "a.com:99999", "a.com:+80", "a;b", "<-loopback>", "-a.com"] {
            assert_eq!(allowed_host(entry), None, "{entry}");
        }
    }

    #[test]
    fn excerpts_find_symbols_and_say_when_an_anchor_is_gone() {
        let source = "use a;\n\n/// Area.\n#[inline]\npub fn area<'a>(w: f64) -> f64 {\n    if w > 0. { w } else { 0. }\n}\n\nimpl Shape {\n    fn name(&self) {}\n}\n";
        let find = |lines, symbol: Option<&str>| {
            let place = Place { path: "a.rs".into(), lines, symbol: symbol.map(str::to_owned) };
            excerpt(&place, "a.rs", Ok(source.into()))
        };
        let area = find(None, Some("area"));
        assert_eq!((area["start"].as_u64(), area["end"].as_u64(), area["stale"].as_bool()), (Some(3), Some(7), Some(false)));
        assert_eq!(find(None, Some("Shape::name"))["start"], 10);
        let moved = find(Some((1, 1)), Some("gone"));
        assert_eq!((&moved["lines"], &moved["reason"]), (&json!(["use a;"]), &json!("symbol gone not found in a.rs")));
        assert_eq!(find(Some((90, 95)), None)["reason"], "lines 90-95 are past the end of a.rs (11 lines)");
        let place = Place { path: "a.rs".into(), lines: None, symbol: None };
        assert_eq!(excerpt(&place, "a.rs", Ok(vec![0, 1]))["reason"], "a.rs is a binary file");
        let python = ["class A:", "    def f(self):", "        return 1", "", "    def g(self):", "        pass", "x = 1"];
        assert_eq!(symbol_range("A.f", &python, Some("python")), Some((2, 3)));
    }
}
