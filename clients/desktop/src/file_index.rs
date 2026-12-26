//! The files of a board's folder, which of them a few typed letters mean, and what else a line typed
//! into Go to can ask for.

use regex::Regex;
use std::{ops::RangeInclusive, sync::{Arc, LazyLock}};

/// Files past this are left out.
const MAX_FILES: usize = 400_000;
/// The longest word that is matched letter by letter.
const MAX_WORD: usize = 256;

struct File {
    start: u32,
    end: u32,
    /// Where its name starts.
    name: u32,
    /// Which characters its path has, by `letter`.
    letters: u64,
}

/// The paths of the files in a folder, from there.
#[derive(Default)]
pub(super) struct FileIndex {
    paths: String,
    /// `paths` in lower case, byte for byte.
    lower: Vec<u8>,
    files: Vec<File>,
}

/// A file that matches, and the bytes of its path that do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Hit {
    pub(super) path: String,
    pub(super) lit: Vec<usize>,
}

/// The bit of the byte `byte` in a set of 64.
fn letter(byte: u8) -> u64 {
    1 << match byte {
        b'a'..=b'z' => byte - b'a',
        b'0'..=b'9' => 26 + byte - b'0',
        b'/' => 36,
        b'.' => 37,
        b'_' => 38,
        b'-' => 39,
        _ => 40 + byte % 24,
    }
}

fn letters(text: &[u8]) -> u64 {
    text.iter().fold(0, |set, &byte| set | letter(byte))
}

/// Appends `text` in lower case, but for the letters that take another number of bytes there.
fn lower_into(lower: &mut Vec<u8>, text: &str) {
    if text.is_ascii() {
        lower.extend(text.bytes().map(|byte| byte.to_ascii_lowercase()));
        return;
    }
    let mut buffer = [0; 4];
    for c in text.chars() {
        let mut small = c.to_lowercase();
        let small = match (small.next(), small.next()) {
            (Some(small), None) if small.len_utf8() == c.len_utf8() => small,
            _ => c,
        };
        lower.extend_from_slice(small.encode_utf8(&mut buffer).as_bytes());
    }
}

/// The words of `query`, as `FileIndex` holds its paths.
fn words(query: &str) -> Vec<Vec<u8>> {
    query.split_whitespace()
        .map(|word| {
            let mut lower = Vec::with_capacity(word.len());
            lower_into(&mut lower, word);
            lower.truncate(MAX_WORD);
            lower
        })
        .collect()
}

/// Finds the best way that a word's letters come one after the other in a path, not all at once.
#[derive(Default)]
struct Matcher {
    /// For each letter of the word, the best that it and those before it come to when it is at each
    /// byte of the path.
    cells: Vec<i32>,
    /// The first byte that each letter can be at.
    first: Vec<usize>,
}

const NOWHERE: i32 = i32::MIN / 2;
/// What a letter right after the one before it adds, more than the start of a word nearby.
const RUN: i32 = 9;
/// Letters further apart than this are not worse.
const FAR: usize = 8;

impl Matcher {
    /// How well `word` matches `path`, whose name starts at `name`: letters of the name before those of
    /// folders, runs before scattered letters, and starts of words. None if it does not.
    fn score(&mut self, word: &[u8], path: &[u8], written: &[u8], name: usize) -> Option<i32> {
        self.first.clear();
        let mut at = 0;
        for &letter in word {
            at += path[at..].iter().position(|&byte| byte == letter)?;
            self.first.push(at);
            at += 1;
        }
        let width = path.len();
        self.cells.clear();
        self.cells.resize(word.len() * width, NOWHERE);
        let starts = |at: usize| {
            at == 0 || matches!(path[at - 1], b'/' | b'_' | b'-' | b'.' | b' ')
                || written[at].is_ascii_uppercase() && written[at - 1].is_ascii_lowercase()
        };
        for (row, &letter) in word.iter().enumerate() {
            let (above, cells) = self.cells.split_at_mut(row * width);
            let above = &above[row.saturating_sub(1) * width..];
            let mut far = NOWHERE;
            for at in self.first[row]..width {
                if row > 0 && at > FAR {
                    far = far.max(above[at - FAR - 1]);
                }
                if path[at] != letter {
                    continue;
                }
                let own = i32::from(at >= name) * 4 + i32::from(starts(at)) * 8;
                cells[at] = own + if row == 0 {
                    0
                } else {
                    let near = (1..=FAR.min(at)).map(|gap| above[at - gap] + if gap == 1 { RUN } else { 1 - gap as i32 });
                    near.fold(far - FAR as i32, i32::max)
                };
            }
        }
        let best = *self.cells[(word.len() - 1) * width..].iter().max()?;
        let own = &path[name..];
        let whole = if own == word {
            40
        } else if own.starts_with(word) {
            20 + if own[word.len()] == b'.' { 15 } else { 0 }
        } else {
            0
        };
        Some(best + whole)
    }

    /// The bytes that the last word scored, of `length` letters, matched in a path of `width` bytes.
    fn places(&self, length: usize, width: usize, lit: &mut Vec<usize>) {
        let cell = |row: usize, at: usize| self.cells[row * width + at];
        // The last of equals: closer to the name's end, and to the letter after it.
        let mut end = width;
        for row in (0..length).rev() {
            let worth = |at: usize| cell(row, at) + if row + 1 == length {
                0
            } else {
                match end - at {
                    1 => RUN,
                    gap => 1 - gap.min(FAR + 1) as i32,
                }
            };
            let Some(at) = (row..end).max_by_key(|&at| worth(at)) else { return };
            lit.push(at);
            end = at;
        }
    }
}

impl FileIndex {
    /// Adds the paths of `listing`, each ended by a NUL, as `git ls-files -z` and `find -print0` write
    /// them. A name that is not text cannot be asked for, and is left out.
    pub(super) fn extend(&mut self, listing: &[u8]) {
        for path in listing.split(|&byte| byte == 0) {
            let path = path.strip_prefix(b"./").unwrap_or(path);
            let Ok(path) = std::str::from_utf8(path) else { continue };
            // Git lists a file in conflict once for each side.
            if path.is_empty() || self.files.len() == MAX_FILES || self.paths().next_back() == Some(path) {
                continue;
            }
            let Some(end) = u32::try_from(self.paths.len() + path.len()).ok() else { return };
            let start = self.paths.len() as u32;
            let name = start + path.rfind('/').map_or(0, |slash| slash + 1) as u32;
            self.paths.push_str(path);
            lower_into(&mut self.lower, path);
            let letters = letters(&self.lower[start as usize..]);
            self.files.push(File { start, end, name, letters });
        }
    }

    pub(super) fn len(&self) -> usize {
        self.files.len()
    }

    pub(super) fn paths(&self) -> impl DoubleEndedIterator<Item = &str> {
        self.files.iter().map(|file| self.path(file))
    }

    fn path(&self, file: &File) -> &str {
        &self.paths[file.start as usize..file.end as usize]
    }
}

/// The best `limit` files of `parts` that have every word of `query`, letter by letter in that order, best
/// first; of equals, the shorter path. An empty query matches none.
pub(super) fn search(parts: &[Arc<FileIndex>], query: &str, limit: usize) -> Vec<Hit> {
    let words = words(query);
    if words.is_empty() || limit == 0 {
        return Vec::new();
    }
    let wanted = words.iter().fold(0, |set, word| set | letters(word));
    let mut matcher = Matcher::default();
    let mut found: Vec<(i32, &str)> = Vec::new();
    for part in parts {
        // A path that lacks one of the letters need not be read.
        for file in part.files.iter().filter(|file| file.letters & wanted == wanted) {
            let written = part.path(file);
            let (lower, name) = (&part.lower[file.start as usize..file.end as usize], (file.name - file.start) as usize);
            let score = words.iter()
                .try_fold(0, |sum, word| Some(sum + matcher.score(word, lower, written.as_bytes(), name)?));
            found.extend(score.map(|score| (score, written)));
        }
    }
    let order = |&(a_score, a): &(i32, &str), &(b_score, b): &(i32, &str)| {
        b_score.cmp(&a_score).then(a.len().cmp(&b.len())).then_with(|| a.cmp(b))
    };
    if found.len() > limit {
        found.select_nth_unstable_by(limit, order);
        found.truncate(limit);
    }
    found.sort_unstable_by(order);
    found.into_iter().map(|(_, path)| Hit { path: path.to_owned(), lit: lit(path, &words) }).collect()
}

/// The bytes of `path` that match `words`, in order.
fn lit(path: &str, words: &[Vec<u8>]) -> Vec<usize> {
    let mut lower = Vec::with_capacity(path.len());
    lower_into(&mut lower, path);
    let name = path.rfind('/').map_or(0, |slash| slash + 1);
    let mut matcher = Matcher::default();
    let mut places = Vec::new();
    for word in words {
        if matcher.score(word, &lower, path.as_bytes(), name).is_some() {
            matcher.places(word.len(), path.len(), &mut places);
        }
    }
    places.sort_unstable();
    places.dedup();
    places
}

/// How well `query` matches `path` alone, and the bytes of it that do.
pub(super) fn matches(path: &str, query: &str) -> Option<(i32, Vec<usize>)> {
    let words = words(query);
    let mut lower = Vec::with_capacity(path.len());
    lower_into(&mut lower, path);
    let name = path.rfind('/').map_or(0, |slash| slash + 1);
    let mut matcher = Matcher::default();
    let score = words.iter()
        .try_fold(0, |sum, word| Some(sum + matcher.score(word, &lower, path.as_bytes(), name)?))?;
    Some((score, lit(path, &words)))
}

pub(super) type Lines = RangeInclusive<usize>;

/// What a line typed into Go to asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Query<'a> {
    /// `@name`: a symbol of the project.
    Symbol(&'a str),
    /// `>words`: a command.
    Command(&'a str),
    /// A folder's path as far as its last slash, and the start of a name in it.
    Folder { folder: &'a str, name: &'a str, lines: Option<Lines> },
    /// Anything else, with the lines of a file that it names (`a.rs:12`, `a.rs:10-20`, `a.rs#L10-L20`).
    Text { text: &'a str, lines: Option<Lines> },
}

static LINES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.*?\S)\s*(?::(\d+)(?:-(\d+)|:\d+)?|#L(\d+)(?:-L?(\d+))?):?$").expect("the pattern is valid")
});

/// `text` without the lines that it names, and those.
fn split_lines(text: &str) -> (&str, Option<Lines>) {
    if let Some(found) = LINES.captures(text) {
        let number = |group: usize| found.get(group)?.as_str().parse::<usize>().ok();
        if let Some(first) = number(2).or_else(|| number(4)).filter(|&first| first > 0) {
            let last = number(3).or_else(|| number(5)).unwrap_or(first).max(first);
            return (found.get(1).map_or("", |path| path.as_str()), Some(first..=last));
        }
        return (text, None);
    }
    // One that is half typed.
    let text = text.trim_end_matches(':');
    (text.strip_suffix("#L").or_else(|| text.strip_suffix('#')).unwrap_or(text).trim_end(), None)
}

impl<'a> Query<'a> {
    /// Among files alone, `@` and `>` start a name as any letter does.
    pub(super) fn parse(typed: &'a str, files_only: bool) -> Self {
        let typed = typed.trim();
        match typed.as_bytes().first() {
            Some(b'@') if !files_only => return Self::Symbol(typed[1..].trim_start()),
            Some(b'>') if !files_only => return Self::Command(typed[1..].trim_start()),
            _ => {}
        }
        let (text, lines) = split_lines(typed);
        let place = ["/", "~/", "./", "../"].iter().any(|start| text.starts_with(start));
        if place && let Some(slash) = text.rfind('/') {
            return Self::Folder { folder: &text[..=slash], name: &text[slash + 1..], lines };
        }
        if matches!(text, "~" | "..") {
            return Self::Folder { folder: text, name: "", lines: None };
        }
        Self::Text { text, lines }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(paths: &[&str]) -> [Arc<FileIndex>; 1] {
        let mut index = FileIndex::default();
        index.extend(paths.join("\0").as_bytes());
        [index.into()]
    }

    fn found(paths: &[&str], query: &str) -> Vec<String> {
        search(&index(paths), query, 50).into_iter().map(|hit| hit.path).collect()
    }

    /// Marks the matched bytes of the best match with brackets.
    fn marked(paths: &[&str], query: &str) -> String {
        let hit = search(&index(paths), query, 1).remove(0);
        hit.path.char_indices()
            .map(|(at, c)| if hit.lit.contains(&at) { format!("[{c}]") } else { c.to_string() })
            .collect::<String>()
            .replace("][", "")
    }

    #[test]
    fn the_file_that_is_meant_comes_first() {
        for (query, paths) in [
            // Its name, before a name that starts so, before one that has it, before a folder's.
            ("cart", &["src/cart", "src/cart.rs", "src/cart_view.rs", "src/shopcart.rs", "cart/mod.rs"][..]),
            ("cart.rs", &["src/cart.rs", "src/cart_rows.rs"]),
            // Of equals the shorter path, then by name.
            ("mod.rs", &["a/mod.rs", "b/mod.rs", "long/mod.rs"]),
            // Starts of words, also in camel case.
            ("fi", &["src/file_index.rs", "src/fresh_ink.rs", "src/afib.rs"]),
            ("ctn", &["src/CodeTileNames.swift", "src/actions.swift"]),
            // A folder tells apart files of one name.
            ("web/index", &["web/index.ts", "web/page/index.ts"]),
        ] {
            let mut listed = paths.to_vec();
            listed.reverse();
            assert_eq!(found(&listed, query), paths, "{query}");
        }
        assert_eq!(found(&["src/cart.rs", "src/money.rs"], "xq"), Vec::<String>::new());
        assert_eq!(found(&["src/cart.rs"], ""), Vec::<String>::new());
    }

    #[test]
    fn words_match_in_any_order_and_case() {
        let paths = ["clients/desktop/src/find.rs", "clients/web/find.ts", "docs/guide.md"];
        assert_eq!(found(&paths, "find desktop"), [paths[0]]);
        assert_eq!(found(&paths, "FIND web"), [paths[1]]);
        assert_eq!(found(&["notes/ÄRGER.txt"], "ärger"), ["notes/ÄRGER.txt"]);
    }

    #[test]
    fn a_match_is_shown_where_its_letters_stand_best() {
        // Neither the first nor the last place of each letter.
        assert_eq!(marked(&["files/find_widget_hidden.rs"], "find"), "files/[find]_widget_hidden.rs");
        assert_eq!(marked(&["web/cart.ts"], "cart"), "web/[cart].ts");
        assert_eq!(marked(&["src/file_index.rs"], "fi"), "src/[fi]le_index.rs");
        assert_eq!(marked(&["src/code_tiles.rs"], "cotil"), "src/[co]de_[til]es.rs");
        assert_eq!(marked(&["web/index.ts"], "index web"), "[web]/[index].ts");
    }

    #[test]
    fn a_listing_keeps_each_file_that_can_be_named_once() {
        let mut index = FileIndex::default();
        index.extend(b"a.rs\0both.rs\0both.rs\0");
        index.extend(b"./dir/new.rs\0bad\xff.rs\0");
        assert_eq!(index.paths().collect::<Vec<_>>(), ["a.rs", "both.rs", "dir/new.rs"]);
    }

    #[test]
    fn a_query_names_a_file_and_its_lines_however_they_are_written() {
        let text = |text, lines| Query::Text { text, lines };
        for (typed, query) in [
            ("  core.py ", text("core.py", None)),
            ("core.py:1428", text("core.py", Some(1428..=1428))),
            ("src/click/core.py:10-20", text("src/click/core.py", Some(10..=20))),
            ("src/my file.rs:42:5", text("src/my file.rs", Some(42..=42))),
            ("core.py#L10-L20", text("core.py", Some(10..=20))),
            ("core.py#L7", text("core.py", Some(7..=7))),
            ("core.py:20-10", text("core.py", Some(20..=20))),
            // Half typed, it is the file alone.
            ("core.py:", text("core.py", None)),
            ("core.py#L", text("core.py", None)),
            ("core.py:0", text("core.py:0", None)),
            ("@ resolve", Query::Symbol("resolve")),
            (">zoom", Query::Command("zoom")),
            ("/etc/ho", Query::Folder { folder: "/etc/", name: "ho", lines: None }),
            ("~/notes/a.md:3", Query::Folder { folder: "~/notes/", name: "a.md", lines: Some(3..=3) }),
            ("../", Query::Folder { folder: "../", name: "", lines: None }),
            ("~", Query::Folder { folder: "~", name: "", lines: None }),
            ("src/lib", text("src/lib", None)),
        ] {
            assert_eq!(Query::parse(typed, false), query, "{typed}");
        }
        assert_eq!(Query::parse("@types/node", true), text("@types/node", None));
    }
}
