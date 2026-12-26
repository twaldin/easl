//! Code navigation without a language server: the name at a place in a line, the declarations that a line
//! looks to make, a file's outline from them, and whole-word matches from `git grep`.

use easl_desktop::{Symbol, expand_tabs};
use regex::Regex;
use std::ops::{Range, RangeInclusive};
use std::sync::LazyLock;

/// The most matches a search for references lists, and takes from any one file.
pub(super) const MAX_MATCHES: usize = 200;
const MAX_PER_FILE: usize = 60;
const MAX_SYMBOLS: usize = 2000;

/// The words that introduce a named declaration, and what each declares.
const KINDS: &[(&str, &str)] = &[
    ("function", "function"), ("def", "function"), ("func", "function"), ("fun", "function"), ("fn", "function"),
    ("class", "class"), ("record", "record"), ("object", "object"), ("interface", "interface"), ("protocol", "protocol"),
    ("trait", "trait"), ("type", "type"), ("typealias", "type"), ("enum", "enum"), ("struct", "struct"), ("union", "union"),
    ("actor", "actor"), ("module", "module"), ("namespace", "module"), ("mod", "module"), ("extension", "extension"),
    ("macro", "macro"), ("macro_rules", "macro"), ("const", "constant"), ("let", "variable"), ("var", "variable"),
    ("val", "variable"),
];
/// Those as common as names: a line that starts with one may be about it.
const COMMON: &[&str] = &["object", "record", "module", "namespace", "macro", "actor", "union"];
/// Modifiers and words that come before a name without being the one meant.
const MODIFIERS: &[&str] = &[
    "async", "await", "pub", "public", "private", "fileprivate", "internal", "open", "static", "final", "override", "mutating",
    "nonisolated", "export", "default", "import", "from", "return", "abstract", "readonly", "declare", "unsafe", "extern",
    "virtual", "inline", "void", "self", "impl", "package", "local",
];
/// Words that the pattern of a method would take for its name.
const NOT_NAMES: &[&str] = &[
    "if", "for", "while", "switch", "catch", "return", "function", "with", "elif", "else", "match", "guard", "when", "foreach",
    "until", "do", "try", "await", "typeof", "super", "this", "constructor",
];
/// What holds members that an outline lists.
const CONTAINERS: &[&str] =
    &["class", "interface", "protocol", "enum", "struct", "trait", "impl", "module", "extension", "actor", "object", "record"];

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("the pattern is valid")
}

/// `func (s *Server) Serve(`.
static GO_METHOD: LazyLock<Regex> = LazyLock::new(|| pattern(r"\bfunc\s*\([^)]*\)\s*([A-Za-z_]\w*)"));
/// `foo = async (a) =>`, `foo: function (`, `foo = x =>`.
static ASSIGNED: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?:^|[\s,{(])([A-Za-z_$][\w$]*)\s*[:=]\s*(?:async\s+)?",
        r"(?:function\b|(?:\([^()]*\)|[A-Za-z_$][\w$]*)\s*(?::\s*[^=]+?)?=>)",
    ))
});
/// `async resolve(ctx: Context): Promise<void> {`.
static METHOD: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"^\s*(?:(?:public|private|protected|internal|static|async|readonly|override|abstract|get|set|pub|export|default|final|open)\s+)*",
        r"([A-Za-z_$][\w$]*)\s*(?:<[^<>()]*>)?\s*\([^()]*\)\s*(?:(?::|->)\s*[^={;]+)?\{\s*$",
    ))
});
static PYTHON_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^([A-Za-z_]\w*)\s*(?::[^=]+)?=(?:[^=]|$)"));
static RUST_STATIC: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^\s*(?:pub(?:\([^)]*\))?\s+)?static\s+(?:mut\s+)?([A-Za-z_]\w*)\s*:"));

fn in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The name at byte `at` of `line`.
pub(super) fn word_at(line: &str, at: usize) -> Option<Range<usize>> {
    line.get(at..)?.chars().next().filter(|&c| in_word(c))?;
    let start = line[..at].char_indices().rev().take_while(|&(_, c)| in_word(c)).last().map_or(at, |(start, _)| start);
    let end = line[at..].find(|c| !in_word(c)).map_or(line.len(), |end| at + end);
    Some(start..end)
}

/// The byte in `raw` of byte `at` of `shown`, the same line as a tile shows it: with spaces for
/// its tabs, and cut short. None once the line says something else.
pub(super) fn source_column(raw: &str, shown: &str, at: usize) -> Option<usize> {
    if !expand_tabs(raw.to_owned()).starts_with(shown) {
        return None;
    }
    raw.char_indices()
        .find(|&(start, c)| expand_tabs(raw[..start + c.len_utf8()].to_owned()).len() > at)
        .map(|(start, _)| start)
}

/// Each run of letters, digits, `_` and `$` in `line`.
fn words(line: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let part = |c: char| in_word(c) || c == '$';
    let mut end = 0;
    std::iter::from_fn(move || {
        let start = end + line[end..].find(part)?;
        end = line[start..].find(|c| !part(c)).map_or(line.len(), |len| start + len);
        Some(start..end)
    })
}

fn keyword(word: &str) -> Option<&'static str> {
    KINDS.iter().find(|(known, _)| *known == word).map(|(_, kind)| *kind)
}

fn names(word: &str) -> bool {
    !word.starts_with(|c: char| c.is_ascii_digit())
}

/// What the first declaration keyword on `line` declares.
pub(super) fn declared_kind(line: &str) -> Option<&'static str> {
    words(line)
        .filter(|word| !line[..word.start].ends_with('.'))
        .find_map(|word| if &line[word.clone()] == "impl" { Some("impl") } else { keyword(&line[word]) })
}

/// The first name on `line` that is not a keyword: what a command means that no pointer aims.
pub(super) fn first_name(line: &str) -> Option<usize> {
    let code = ["#", "//"].iter().filter_map(|mark| line.find(mark)).min().unwrap_or(line.len());
    words(&line[..code])
        .find(|word| {
            let text = &line[word.clone()];
            names(text)
                && !line[..word.start].ends_with('@')
                && !MODIFIERS.contains(&text)
                && (keyword(text).is_none() || COMMON.contains(&text))
        })
        .map(|word| word.start)
}

/// The names that `line`, of a file with this extension, looks to declare, and what each is.
/// Comments, imports and attributes declare none.
fn declarations<'a>(line: &'a str, extension: &str) -> Vec<(&'a str, &'static str)> {
    let mut found = Vec::new();
    if ["//", "#", "/*", "*", "--", "import ", "from ", "use ", "using ", "@import"]
        .iter()
        .any(|start| line.trim_start().starts_with(start))
    {
        return found;
    }
    let mut add = |name: &'a str, kind| {
        if !NOT_NAMES.contains(&name) && keyword(name).is_none() && found.iter().all(|(known, _)| *known != name) {
            found.push((name, kind));
        }
    };
    let mut all = words(line).peekable();
    while let Some(word) = all.next() {
        let text = &line[word.clone()];
        let Some(kind) = keyword(text).filter(|_| !line[..word.start].ends_with('.')) else { continue };
        let Some(next) = all.peek().cloned().filter(|next| names(&line[next.clone()])) else { break };
        let between = &line[word.end..next.start];
        let between = match text {
            "function" => between.strip_prefix('*').unwrap_or(between),
            "macro_rules" => between.strip_prefix('!').unwrap_or("!"),
            _ => between,
        };
        if !between.is_empty() && between.trim_start().is_empty() {
            add(&line[next], kind);
        }
    }
    let captured = |pattern: &Regex| pattern.captures(line).and_then(|found| found.get(1)).map(|name| name.as_str());
    if let Some(name) = captured(&GO_METHOD) {
        add(name, "method");
    }
    for assigned in ASSIGNED.captures_iter(line).filter_map(|found| found.get(1)) {
        add(assigned.as_str(), "function");
    }
    if extension == "rs" && let Some(name) = captured(&RUST_STATIC) {
        add(name, "static");
    }
    if found.is_empty() {
        let other = captured(&METHOD).map(|name| (name, "method")).or_else(|| {
            (family(extension) == "python").then(|| captured(&PYTHON_ASSIGNMENT).map(|name| (name, "variable")))?
        });
        found.extend(other.filter(|(name, _)| !NOT_NAMES.contains(name) && keyword(name).is_none()));
    }
    found
}

pub(super) fn extension(path: &str) -> &str {
    path.rsplit('/').next().and_then(|name| name.rsplit_once('.')).map_or("", |(_, extension)| extension)
}

/// Extensions of one language: a `.tsx` file uses what a `.ts` file declares.
fn family(extension: &str) -> &str {
    match extension {
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => "script",
        "py" | "pyi" => "python",
        "c" | "h" | "cc" | "cpp" | "hpp" | "m" | "mm" => "c",
        other => other,
    }
}

/// The declarations of a file at its top level and in its types, by its lines and their indents.
pub(super) fn outline(text: &str, extension: &str) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    // The declarations around the line, by their indents, and whether each holds members.
    let mut around: Vec<(usize, bool)> = Vec::new();
    let mut quoted: Option<&str> = None;
    for (index, line) in text.lines().enumerate() {
        if let Some(end) = quoted {
            if line.contains(end) { quoted = None; }
            continue;
        }
        let quotes = (family(extension) == "python").then_some(["\"\"\"", "'''"]).into_iter().flatten()
            .find(|quote| line.matches(quote).count() % 2 == 1);
        quoted = quotes.or_else(|| line.trim_start().starts_with("/*").then_some("*/").filter(|end| !line.contains(end)));
        let code = line.trim_start();
        let indent = line.len() - code.len();
        let mut add = |name: &str, kind: &'static str| {
            around.retain(|(outer, _)| *outer < indent);
            if around.iter().all(|(_, holds)| *holds) && (indent == 0 || !around.is_empty()) {
                symbols.push(Symbol { name: name.to_owned(), kind, line: index + 1, depth: around.len() });
            }
            around.push((indent, CONTAINERS.contains(&kind)));
        };
        if extension == "rs" && (code.starts_with("impl ") || code.starts_with("impl<")) {
            add(code.trim_end_matches(['{', '}', ' ']), "impl");
        } else if let Some((name, kind)) = declarations(line, extension).first() {
            add(name, kind);
        }
        if symbols.len() == MAX_SYMBOLS {
            break;
        }
    }
    symbols
}

/// The innermost declaration of a file with this extension that `lines` are in, after the types that hold
/// it, as `Outer.inner`: by what lines look to declare, and by their indents. `text` gives a line, counted
/// from 1, if it is known.
pub(super) fn enclosing<'a>(lines: RangeInclusive<usize>, extension: &str, text: impl Fn(usize) -> Option<&'a str>) -> Option<String> {
    let blank = |line: &str| line.trim().is_empty();
    let indent = |line: &str| line.len() - line.trim_start().len();
    // What ends a block, or the head of one, is of the declaration above it at the same indent.
    let level = |line: &str| {
        let code = line.trim_start();
        indent(line) + usize::from(code.starts_with(['}', ')', ']', '{']) || code.starts_with("where") || code.trim_end() == "end")
    };
    let (start, mut end) = lines.into_inner();
    if start == end && blank(text(start)?) {
        end = (start..).take_while(|line| text(*line).is_some_and(blank)).last()? + 1;
    }
    let mut within = (start + 1..=end).filter_map(&text).filter(|line| !blank(line)).map(level).min().unwrap_or(usize::MAX);
    // The names around the lines, innermost first, and whether each holds members.
    let mut around: Vec<(&str, bool)> = Vec::new();
    for number in (1..=start).rev() {
        let Some(line) = text(number).filter(|_| within > 0) else { break };
        if blank(line) || indent(line) >= within {
            continue;
        }
        let code = line.trim_start();
        if extension == "rs" && (code.starts_with("impl ") || code.starts_with("impl<")) {
            let named = code.split_once(" for ").map_or_else(|| {
                code.strip_prefix("impl<").and_then(|rest| rest.split_once("> ")).map_or(&code[4..], |(_, rest)| rest)
            }, |(_, rest)| rest);
            around.extend(words(named).next().map(|name| (&named[name], true)));
        } else if let Some((name, kind)) = declarations(line, extension).first() {
            let holds = CONTAINERS.contains(kind);
            if holds || number == start || !matches!(*kind, "constant" | "variable" | "static") {
                around.push((name, holds));
            }
        }
        within = within.min(level(line));
    }
    let inner = around.iter().rposition(|(_, holds)| !holds).unwrap_or(0);
    let names: Vec<_> = around.get(inner..)?.iter().rev().map(|(name, _)| *name).collect();
    (!names.is_empty()).then(|| names.join("."))
}

/// A line of a file, by its path from the folder searched, that holds the name searched for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Match {
    pub(super) path: String,
    /// 1-based.
    pub(super) line: usize,
    pub(super) text: String,
}

/// The rows of `git grep -n -z --column`: `path\0line\0column\0text`.
fn rows(output: &[u8]) -> impl Iterator<Item = Match> + '_ {
    output.split(|&byte| byte == b'\n').filter_map(|row| {
        let mut parts = row.splitn(4, |&byte| byte == 0);
        let path = std::str::from_utf8(parts.next()?).ok()?.to_owned();
        let line = std::str::from_utf8(parts.next()?).ok()?.parse().ok()?;
        let text = String::from_utf8_lossy(parts.nth(1)?).into_owned();
        Some(Match { path, line, text })
    })
}

/// The matches to list, and whether there are more.
pub(super) fn matches(output: &[u8]) -> (Vec<Match>, bool) {
    let mut list: Vec<Match> = Vec::new();
    let (mut in_file, mut more) = (0, false);
    for row in rows(output) {
        in_file = if list.last().is_some_and(|last| last.path == row.path) { in_file + 1 } else { 1 };
        if in_file > MAX_PER_FILE || list.len() == MAX_MATCHES {
            more = true;
        } else {
            list.push(row);
        }
    }
    (list, more)
}

/// How near `found`, a `kind`, is to the `name` that is asked for: itself, which in small letters is so in
/// any case, but for its case, one that starts so, and any other. Of these, what a file is called comes last.
pub(super) fn nearness(found: &str, kind: &str, name: &str) -> (usize, bool) {
    let (lower, small) = (found.to_lowercase(), name.to_lowercase());
    let far = if found == name || lower == name { 0 } else if lower == small { 1 } else if lower.starts_with(&small) { 2 } else { 3 };
    (far, kind == "module")
}

/// Whether `grep` can look for a declaration of `name`.
pub(super) fn is_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| in_word(c) || c == '$')
}

/// The lines, as `grep -E` has it, that may declare a name with `name` in it.
pub(super) fn declaration_pattern(name: &str) -> String {
    let words: Vec<&str> = KINDS.iter().map(|(word, _)| *word).collect();
    let (words, name) = (words.join("|"), name.replace('$', "[$]"));
    format!(
        "({words}|static)[[:space:]!*]+(mut[[:space:]]+)?[[:alnum:]_$]*{name}\
         |func[[:space:]]*\\([^)]*\\)[[:space:]]*[[:alnum:]_]*{name}\
         |{name}[[:alnum:]_$]*[[:space:]]*\\([^()]*\\)[^=;]*\\{{[[:space:]]*$\
         |{name}[[:alnum:]_]*[[:space:]]*(:[^=]+)?=[^=]"
    )
}

/// What the lines of `output` look to declare with `name` in its name, the nearest first, and what each
/// is. A variable inside something else is not listed.
pub(super) fn declared_like(name: &str, output: &[u8], limit: usize) -> Vec<(String, &'static str, Match)> {
    let wanted = name.to_lowercase();
    let mut found: Vec<_> = rows(output)
        .flat_map(|row| {
            let inside = row.text.starts_with([' ', '\t']);
            let declared: Vec<_> = declarations(&row.text, extension(&row.path)).into_iter()
                .filter(|(found, kind)| found.to_lowercase().contains(&wanted) && !(inside && *kind == "variable"))
                .map(|(found, kind)| (found.to_owned(), kind))
                .collect();
            declared.into_iter().map(move |(found, kind)| (found, kind, row.clone()))
        })
        .collect();
    found.sort_by_cached_key(|(found, kind, row)| (nearness(found, kind, name), found.len(), row.path.clone(), row.line));
    found.truncate(limit);
    found
}

/// The matches whose lines look to declare `name`: those in `file` first, then those in its
/// language, then the rest.
pub(super) fn declaring(name: &str, output: &[u8], file: &str) -> Vec<Match> {
    let language = family(extension(file));
    let mut found: Vec<_> = rows(output)
        .filter_map(|row| {
            let own = extension(&row.path);
            let rank = if row.path == file { 0 } else if family(own) == language { 1 } else { 2 };
            declarations(&row.text, own).iter().any(|(declared, _)| *declared == name).then_some(rank).map(|rank| (rank, row))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.truncate(MAX_MATCHES);
    found.into_iter().map(|(_, row)| row).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(line: &str, extension: &str) -> Vec<(String, &'static str)> {
        declarations(line, extension).into_iter().map(|(name, kind)| (name.to_owned(), kind)).collect()
    }

    #[test]
    fn declarations_are_told_from_uses_comments_and_control_flow() {
        for (line, extension, name, kind) in [
            ("pub const fn area(self) -> f64 {", "rs", "area", "function"),
            ("pub static mut COUNTER: u32 = 0;", "rs", "COUNTER", "static"),
            ("macro_rules! easy {", "rs", "easy", "macro"),
            ("func (s *Server) Serve(l net.Listener) error {", "go", "Serve", "method"),
            ("export const load = async (id: string) => {", "ts", "load", "constant"),
            ("export default async function* walk() {", "ts", "walk", "function"),
            ("  async resolve(ctx: Context): Promise<void> {", "ts", "resolve", "method"),
            ("DEFAULT_TIMEOUT: int = 30", "py", "DEFAULT_TIMEOUT", "variable"),
            ("    def close(self):", "py", "close", "function"),
        ] {
            assert_eq!(declared(line, extension), [(name.to_owned(), kind)], "{line}");
        }
        for (line, extension) in [
            ("// fn area() is gone", "rs"), ("use shapes::type_of;", "rs"), ("    if (ready) {", "ts"), ("foo.type bar", "rs"),
            ("DEFAULT == 3", "py"), ("macro_rules easy", "rs"), ("    area(self.width)", "rs"),
        ] {
            assert_eq!(declared(line, extension), [], "{line}");
        }
    }

    #[test]
    fn an_outline_lists_members_but_nothing_inside_a_function() {
        let rust = "struct Shape {\n    side: u32,\n}\n\nimpl Shape {\n    fn area(&self) -> u32 {\n        let side = self.side;\n        side * side\n    }\n}\n\nfn main() {\n    fn inner() {}\n}\n/* mod gone {\n fn old() {}\n*/\nmod tests {\n    fn checks() {}\n}\n";
        let list: Vec<_> = outline(rust, "rs").into_iter().map(|s| (s.name, s.kind, s.line, s.depth)).collect();
        assert_eq!(list, [
            ("Shape".into(), "struct", 1, 0), ("impl Shape".into(), "impl", 5, 0), ("area".into(), "function", 6, 1),
            ("main".into(), "function", 12, 0), ("tests".into(), "module", 18, 0), ("checks".into(), "function", 19, 1),
        ]);
        let python = "class Queue:\n    \"\"\"A\n    class of its own\n    \"\"\"\n    def push(self):\n        def later(): pass\nif X:\n    y = 1\nLIMIT = 3\n";
        let list: Vec<_> = outline(python, "py").into_iter().map(|s| (s.name, s.line, s.depth)).collect();
        assert_eq!(list, [("Queue".into(), 1, 0), ("push".into(), 5, 1), ("LIMIT".into(), 9, 0)]);
    }

    #[test]
    fn lines_are_named_by_the_declaration_that_holds_all_of_them() {
        let rust = "const LIMIT: u32 = 3;\n\nimpl<T> Area for Shape<T>\nwhere T: Copy,\n{\n    fn area(\n        &self,\n    ) -> u32 {\n        let side = self.side;\n        if side > LIMIT {\n            return 0;\n        }\n\n        side * side\n    }\n\n    fn next(&self) {}\n}\n";
        let text: Vec<_> = rust.lines().collect();
        let named = |lines| enclosing(lines, "rs", |line| text.get(line - 1).copied());
        for (lines, name) in [
            (1..=1, Some("LIMIT")), (2..=2, None), (3..=3, Some("Shape")), (5..=5, Some("Shape")), (6..=6, Some("Shape.area")),
            (9..=9, Some("Shape.area")), (11..=11, Some("Shape.area")), (13..=13, Some("Shape.area")), (15..=15, Some("Shape.area")),
            (6..=15, Some("Shape.area")), (14..=17, Some("Shape")), (16..=16, Some("Shape")), (1..=3, None),
        ] {
            assert_eq!(named(lines.clone()).as_deref(), name, "{lines:?}");
        }
        let python = "class Cart:\n    def total(self):\n        def price(line):\n            return line\n        return 0\n";
        let text: Vec<_> = python.lines().collect();
        assert_eq!(enclosing(4..=4, "py", |line| text.get(line - 1).copied()).as_deref(), Some("Cart.total"));
    }

    #[test]
    fn a_shown_column_maps_back_through_tabs_and_emoji_or_not_at_all() {
        let raw = "\tlet 🦀 = été(ref_x);\r";
        let shown = "    let 🦀 = été(ref_x);";
        let at = source_column(raw, shown, shown.find("ref_x").unwrap()).unwrap();
        assert_eq!(&raw[at..at + 5], "ref_x");
        assert_eq!(raw[..at].encode_utf16().count(), 14);
        assert_eq!(word_at(raw, at + 2), Some(at..at + 5));
        assert_eq!(word_at(shown, shown.find('é').unwrap()).map(|word| &shown[word]), Some("été"));
        assert_eq!(word_at(shown, shown.find('🦀').unwrap()), None);
        // A line cut short by the preview still maps, but one that changed since does not.
        assert_eq!(source_column(raw, "    let ", 4), Some(1));
        assert_eq!(source_column("let 🦀 = 1;", shown, 4), None);
    }

    #[test]
    fn a_command_means_the_first_name_that_is_not_a_keyword() {
        for (line, name) in [
            ("pub async fn write_usage(self) {", Some("write_usage")), ("    }", None), ("// fn gone()", None),
            ("@MainActor", None), ("object.props = 1", Some("object")), ("def été():", Some("été")),
        ] {
            assert_eq!(first_name(line).map(|at| &line[word_at(line, at).unwrap()]), name, "{line}");
        }
    }

    #[test]
    fn names_like_the_one_typed_come_nearest_first_without_uses_and_locals() {
        let row = |path: &str, line: usize, text: &str| format!("{path}\0{line}\0{}\0{text}\n", 1);
        let output = [
            row("a.rs", 2, "    let cart_total = cart();"), row("a.rs", 9, "pub fn empty_cart() {"),
            row("b.rs", 1, "struct Cart {"), row("b.rs", 7, "fn cart_total(&self) {"), row("c.go", 3, "func (s *Shop) Cart() {"),
            row("d.rs", 4, "    cart.push(1);"), row("e.py", 1, "CART = 3"),
        ].concat();
        let found = declared_like("Cart", output.as_bytes(), 10);
        let found: Vec<_> = found.iter().map(|(name, kind, row)| (name.as_str(), *kind, row.path.as_str(), row.line)).collect();
        assert_eq!(found, [
            ("Cart", "struct", "b.rs", 1), ("Cart", "method", "c.go", 3), ("CART", "variable", "e.py", 1),
            ("cart_total", "function", "b.rs", 7), ("empty_cart", "function", "a.rs", 9),
        ]);
        let output = [row("a/mod.rs", 1, "mod cart;"), row("b.rs", 1, "struct Cart {"), row("a.py", 2, "def carts(): pass")].concat();
        assert_eq!(declared_like("cart", output.as_bytes(), 10).iter().map(|(_, kind, _)| *kind).collect::<Vec<_>>(),
            ["struct", "module", "function"]);
        assert!(is_name("_cart$1") && !is_name("cart rs") && !is_name(""));
    }

    #[test]
    fn matches_parse_group_and_rank_by_file_and_language() {
        let row = |path: &str, line: usize, text: &str| format!("{path}\0{line}\0{}\0{text}\n", 1);
        let output = [
            row("a.py", 3, "def load(): pass"), row("b.ts", 1, "function load() {"), row("b.ts", 9, "load();"),
            row("odd\u{1f980}.tsx", 2, "const load = () => 1"), row("z.ts", 4, "export function load() {"),
            "broken row\n".into(),
        ].concat();
        let found = declaring("load", output.as_bytes(), "z.ts");
        assert_eq!(found.iter().map(|m| (m.path.as_str(), m.line)).collect::<Vec<_>>(),
            [("z.ts", 4), ("b.ts", 1), ("odd\u{1f980}.tsx", 2), ("a.py", 3)]);
        let (list, more) = matches(output.as_bytes());
        assert_eq!((list.len(), more), (5, false));
        let many: String = (1..100).map(|line| row("big.ts", line, "load")).collect();
        let (list, more) = matches(many.as_bytes());
        assert_eq!((list.len(), more), (MAX_PER_FILE, true));
    }
}
