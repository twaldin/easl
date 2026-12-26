//! A diff as a person reads it: its files, their hunks, and each line with its numbers, the colors of
//! its code and the words that changed in it. All of it is worked out once, off the main thread.

use super::{Block, Change, Model, Section, Status, first, line_bytes};
use crate::palette::{ACCENT, ADDED_MARK, KEYWORD, MUTED, NUMBER, REMOVED_MARK, STALE, STRING};
use crate::viewer::code_syntax::Language;
use easl_desktop::{Comparison, expand_tabs};
use gpui::SharedString;
use std::{collections::HashSet, fmt::Write, ops::Range};

/// The characters of a line that show, and those of the longest whose words are compared.
const SHOWN: usize = 2000;
const COMPARED: usize = 1000;
/// How many pairs of words are looked at to find what two lines share.
const PAIRS: usize = 1 << 16;
/// The empty file, in repositories of either hash.
const EMPTY: [&str; 2] = ["e69de29bb2d1d6434b8b29ae775ad8c2e48c5391", "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813"];

pub(in crate::viewer) struct Line {
    pub mark: u8,
    /// Its numbers, 0 on the side that has no such line.
    pub old: usize,
    pub new: usize,
    pub text: SharedString,
    /// How many cells of a fixed-width font it takes.
    pub columns: usize,
    pub colors: Vec<(Range<usize>, u32)>,
    pub words: Vec<Range<usize>>,
    /// The file ends here, without a line break.
    pub bare: bool,
}

pub(in crate::viewer) struct Hunk {
    /// Its lines of the working tree in words, or of the base if it only removes some.
    pub label: String,
    /// What git found its lines to be in, such as the head of a function.
    pub place: SharedString,
    pub lines: Vec<Line>,
    /// How much of it is staged or committed, and the color of that.
    pub state: Option<(&'static str, u32)>,
}

pub(in crate::viewer) struct File {
    /// From the board's folder, or absolute outside of it.
    pub path: String,
    /// The same of what it was before it was renamed.
    pub old_path: Option<String>,
    pub name: SharedString,
    pub letter: (&'static str, u32),
    pub added: usize,
    pub removed: usize,
    pub hunks: Vec<Hunk>,
    /// Why it has none.
    pub notice: Option<&'static str>,
    pub deleted: bool,
    /// What `props.viewed` has for the file while it is as it was then: the Mac app's hash of its diff.
    pub print: String,
}

pub(in crate::viewer) struct Diff {
    /// What is compared with what.
    pub title: String,
    /// The working tree with its own last commit.
    pub uncommitted: bool,
    pub files: Vec<File>,
    pub added: usize,
    pub removed: usize,
    /// How many the longest line number has.
    pub digits: usize,
}

impl Model {
    /// How much of `hunk` is staged or committed, in words, if git told.
    pub(in crate::viewer) fn state(&self, hunk: &Hunk) -> Option<&'static str> {
        match hunk.state {
            Some((name, _)) => Some(name),
            None if self.commits.is_some() => Some("committed"),
            None => (!self.place.is_empty()).then_some("unstaged"),
        }
    }
}

impl Diff {
    /// `root` is the board's folder.
    pub(in crate::viewer) fn new(model: &Model, comparison: &Comparison, root: &str) -> Self {
        let elsewhere = !comparison.root.is_empty() || !comparison.git_ref.is_empty();
        let own = !elsewhere && !model.place.is_empty();
        let real = format!("{}/{}", model.top, model.folder);
        let board = format!("{}/", if own { &real } else { root }.trim_end_matches('/'));
        let files: Vec<_> = model.files.iter().map(|file| File::new(model, &file.section, &file.status, &board, elsewhere)).collect();
        let highest = files.iter().flat_map(|file| file.hunks.iter().filter_map(|hunk| hunk.lines.last()))
            .map(|line| line.old.max(line.new)).max().unwrap_or(0);
        Self {
            title: title(model, comparison),
            uncommitted: model.is_uncommitted(comparison),
            added: files.iter().map(|file| file.added).sum(),
            removed: files.iter().map(|file| file.removed).sum(),
            digits: (highest.max(1).ilog10() as usize + 1).max(3),
            files,
        }
    }
}

fn title(model: &Model, comparison: &Comparison) -> String {
    let short = |name: &str| if name.len() == 40 && name.bytes().all(|byte| byte.is_ascii_hexdigit()) { name[..7].to_owned() } else { name.to_owned() };
    let folder = (!comparison.root.is_empty()).then(|| model.top.rsplit('/').next().unwrap_or_default());
    if model.is_uncommitted(comparison) {
        // Whose they are, unless the board's own.
        let branch = (folder.is_some() || !comparison.git_ref.is_empty()).then(|| short(&model.named)).filter(|name| !name.is_empty());
        let whose: String = folder.map(str::to_owned).into_iter().chain(branch).map(|name| name + " · ").collect();
        return whose + "Uncommitted changes";
    }
    let named = if model.named.is_empty() { "HEAD".to_owned() } else { short(&model.named) };
    let mut title = format!("{}{named} vs {}", folder.map(|folder| format!("{folder} · ")).unwrap_or_default(), short(&model.against));
    if let Some([base, head]) = &model.commits {
        let _ = write!(title, " · {base}..{head}");
    }
    title
}

/// Swift's `StableHash`, FNV-1a.
struct Print(u64);

impl Print {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn add(&mut self, text: &str) {
        for byte in text.bytes() {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
    }

    fn hex(&self) -> String {
        format!("{:016x}", self.0)
    }
}

impl File {
    fn new(model: &Model, section: &Section, status: &[Status], board: &str, elsewhere: bool) -> Self {
        let on_board = |path: &str| {
            let whole = format!("{}/{path}", model.top);
            whole.strip_prefix(board).map_or_else(|| whole.clone(), str::to_owned)
        };
        let path = on_board(&section.path);
        let old_path = section.from.as_deref().map(on_board);
        // Another worktree's files go by their names there, as the header says where that is.
        let name = |path: &str, on_board: &str| if elsewhere || on_board.starts_with('/') { path.to_owned() } else { on_board.to_owned() };
        let mut shown = name(&section.path, &path);
        if let Some((from, old_path)) = section.from.as_deref().zip(old_path.as_deref()) {
            shown = format!("{} → {shown}", name(from, old_path));
        }
        let (letter, status_name) = match section.change {
            Change::Added => (("A", ADDED_MARK), "added"),
            Change::Deleted => (("D", REMOVED_MARK), "deleted"),
            Change::Unclear if section.hunks.is_empty() => (("U", STALE), "modified"),
            _ if section.from.is_some() => (("R", KEYWORD), "renamed"),
            _ => (("M", ACCENT), "modified"),
        };
        let (notice, swift_notice) = notice(section);
        let mut print = Print::new();
        for part in [&path, "\0", status_name, "\0", swift_notice] {
            print.add(part);
        }
        let language = Language::of(&section.path);
        let mut ids = HashSet::new();
        let hunks: Vec<_> = section.hunks.iter().zip(status).map(|(hunk, status)| {
            let (lines, id) = lines(model, hunk, section, language);
            if model.commits.is_none() {
                let mut unique = id.clone();
                let mut count = 1;
                while !ids.insert(unique.clone()) {
                    count += 1;
                    unique = format!("{id}-{count}");
                }
                print.add("\0");
                print.add(&unique);
            }
            Hunk {
                label: label(hunk.old, hunk.new),
                place: String::from_utf8_lossy(&model.raw[hunk.place.clone()]).trim().replace(char::is_control, " ").into(),
                lines,
                state: (model.commits.is_none() && !model.place.is_empty()).then(|| state(*status)).flatten(),
            }
        }).collect();
        if model.commits.is_some() {
            let blob = |side: usize| section.side(side).map_or("-".to_owned(), |side| side.rsplit(' ').next().unwrap().to_owned());
            for part in [old_path.as_deref().unwrap_or_default(), &blob(0), &blob(1)] {
                print.add("\0");
                print.add(part);
            }
        }
        let count = |mark| section.hunks.iter().flat_map(|hunk| &hunk.lines).filter(|(at, _)| *at == mark).count();
        Self {
            path,
            old_path,
            name: shown.replace(char::is_control, "\u{fffd}").into(),
            letter,
            added: count(b'+'),
            removed: count(b'-'),
            hunks,
            notice,
            deleted: section.change == Change::Deleted,
            print: print.hex(),
        }
    }
}

fn state(status: Status) -> Option<(&'static str, u32)> {
    match status {
        Status::Unstaged => None,
        Status::Partial => Some(("partly staged", STALE)),
        Status::Staged => Some(("staged", ADDED_MARK)),
        Status::Committed => Some(("committed", MUTED)),
    }
}

/// Why a file has no lines to show, here and as the Mac app hashes it.
fn notice(section: &Section) -> (Option<&'static str>, &'static str) {
    if !section.hunks.is_empty() {
        return (None, "");
    }
    let submodule = section.modes.iter().any(|mode| mode == "160000");
    let empty = |blob: &String| EMPTY.iter().any(|empty| blob.len() >= 7 && empty.starts_with(blob.as_str()));
    match &section.blobs {
        _ if submodule => (Some("Submodule"), "submodule"),
        _ if section.change == Change::Unclear => (Some("Merge conflict"), ""),
        None if section.from.is_some() => (Some("Renamed without changes"), ""),
        None if section.modes[1] == "100755" => (Some("Now executable"), "mode changed"),
        None => (Some("No longer executable"), "mode changed"),
        Some([old, new]) if section.change == Change::Added && empty(new) || section.change == Change::Deleted && empty(old) => {
            (Some("Empty file"), "")
        }
        Some(_) => (Some("Binary, or over 1 MiB"), "binary file"),
    }
}

fn label(old: (usize, usize), new: (usize, usize)) -> String {
    let span = |(start, count): (usize, usize)| if count == 1 { format!("{start}") } else { format!("{start}–{}", start + count - 1) };
    match (old.1, new.1) {
        (1, 0) => format!("Removed line {}", span(old)),
        (_, 0) => format!("Removed lines {}", span(old)),
        (_, 1) => format!("Line {}", span(new)),
        _ => format!("Lines {}", span(new)),
    }
}

/// The lines of a hunk, and Swift's ID of it.
fn lines(model: &Model, hunk: &super::Hunk, section: &Section, language: Language) -> (Vec<Line>, String) {
    let mut id = Print::new();
    id.add(&section.path);
    // A break that only one side has is all that changed where both lines look the same.
    let broken = |mark: u8, text: &Range<usize>| (mark, line_bytes(&model.raw[text.clone()]).ends_with(b"\r\n"));
    let breaks: HashSet<_> = hunk.lines.iter().filter(|(mark, _)| *mark != b' ').map(|(mark, text)| broken(*mark, text)).collect();
    let mixed = b"+-".iter().any(|&mark| breaks.contains(&(mark, true)))
        && b"+-".iter().any(|&mark| breaks.contains(&(mark, false)));
    let (mut old, mut new) = (first(hunk.old), first(hunk.new));
    let mut lines: Vec<_> = hunk.lines.iter().map(|(mark, range)| {
        let raw = &model.raw[range.clone()];
        let bytes = line_bytes(raw);
        let bare = !bytes.ends_with(b"\n");
        let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        let (bytes, returned) = bytes.strip_suffix(b"\r").map_or((bytes, false), |bytes| (bytes, true));
        let text = String::from_utf8_lossy(bytes);
        id.add(match mark { b'+' => "\n+", b'-' => "\n-", _ => "\n " });
        id.add(&text);
        let mut text = match text.char_indices().nth(SHOWN) {
            Some((end, _)) => format!("{}…", &text[..end]),
            None => text.into_owned(),
        };
        if text.contains('\0') {
            text = text.replace('\0', "\u{fffd}");
        }
        if returned && mixed && *mark != b' ' {
            text.push('\r');
        }
        let text = expand_tabs(text);
        let mut colors = Vec::new();
        language.tokens(&text, |range, color| {
            // Green and red are for what was added and removed.
            colors.push((range, if color == STRING { NUMBER } else { color }));
        });
        let (was, now) = (*mark != b'+', *mark != b'-');
        let line = Line {
            mark: *mark,
            old: if was { old } else { 0 },
            new: if now { new } else { 0 },
            columns: columns(&text),
            text: text.into(),
            colors,
            words: Vec::new(),
            bare: bare && *mark != b' ',
        };
        old += usize::from(was);
        new += usize::from(now);
        line
    }).collect();
    for Block { lines: rows, .. } in hunk.blocks() {
        let added = rows.clone().find(|&at| lines[at].mark == b'+').unwrap_or(rows.end);
        for (was, now) in (rows.start..added).zip(added..rows.end) {
            if let Some([old, new]) = changed_words(&lines[was].text, &lines[now].text) {
                lines[was].words = old;
                lines[now].words = new;
            }
        }
    }
    (lines, format!("h{}", id.hex()))
}

/// Whether a fixed-width font draws `c` over two cells.
fn wide(c: char) -> bool {
    matches!(c, '\u{1100}'..='\u{115f}' | '\u{2e80}'..='\u{303e}' | '\u{3041}'..='\u{a4cf}' | '\u{ac00}'..='\u{d7a3}'
        | '\u{f900}'..='\u{faff}' | '\u{fe30}'..='\u{fe6f}' | '\u{ff00}'..='\u{ff60}' | '\u{ffe0}'..='\u{ffe6}'
        | '\u{1f300}'..='\u{1f64f}' | '\u{1f900}'..='\u{1f9ff}' | '\u{20000}'..='\u{3fffd}')
}

fn columns(text: &str) -> usize {
    if text.is_ascii() { text.len() } else { text.chars().map(|c| 1 + usize::from(wide(c))).sum() }
}

/// Where the rows after the first begin that `text` takes `columns` wide, and how far those are set in:
/// two columns more than the line. A row ends after a space if it can. The spaces after its last word may
/// go past its end, where nothing shows of them: a row begins with none.
pub(in crate::viewer) fn wrap(text: &str, columns: usize) -> (Vec<usize>, usize) {
    let indent = text.len() - text.trim_start_matches(' ').len();
    let indent = (indent + 2).min(columns / 2);
    let mut starts = Vec::new();
    let (mut row, mut room) = (0, columns);
    loop {
        let (mut used, mut begun, mut space, mut next) = (0, false, None, None);
        for (at, c) in text[row..].char_indices() {
            used += 1 + usize::from(wide(c));
            // A row takes a character even if that is wider than the row.
            if used > room && at > 0 {
                next = Some(if begun && c == ' ' {
                    text.len() - text[row + at..].trim_start_matches(' ').len()
                } else {
                    row + space.unwrap_or(at)
                });
                break;
            }
            // The spaces that a row begins with are not between its words.
            begun |= c != ' ';
            if begun && c == ' ' {
                space = Some(at + 1);
            }
        }
        let Some(next) = next.filter(|next| *next < text.len()) else { return (starts, indent) };
        starts.push(next);
        (row, room) = (next, columns - indent);
    }
}

fn words(text: &str) -> Vec<&str> {
    let kind = |c: char| if c.is_alphanumeric() || c == '_' { 1 } else if c == ' ' { 2 } else { 0 };
    let mut words = Vec::new();
    let mut start = 0;
    let mut last = None;
    for (at, c) in text.char_indices() {
        let now = kind(c);
        if last.is_some_and(|last| last != now || now == 0) {
            words.push(&text[start..at]);
            start = at;
        }
        last = Some(now);
    }
    if start < text.len() {
        words.push(&text[start..]);
    }
    words
}

/// The words that differ between two versions of a line. None if they share too little to be that.
fn changed_words(old: &str, new: &str) -> Option<[Vec<Range<usize>>; 2]> {
    if old == new || old.len().max(new.len()) > COMPARED {
        return None;
    }
    let (a, b) = (words(old), words(new));
    let head = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    let tail = a[head..].iter().rev().zip(b[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (middle_a, middle_b) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let mut kept = [vec![true; a.len()], vec![true; b.len()]];
    kept[0][head..a.len() - tail].fill(false);
    kept[1][head..b.len() - tail].fill(false);
    let (n, m) = (middle_a.len(), middle_b.len());
    if n * m <= PAIRS {
        // The longest run of words that both have in order, from each place on.
        let mut longest = vec![0u16; (n + 1) * (m + 1)];
        let at = |i: usize, j: usize| i * (m + 1) + j;
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                longest[at(i, j)] = if middle_a[i] == middle_b[j] {
                    longest[at(i + 1, j + 1)] + 1
                } else {
                    longest[at(i + 1, j)].max(longest[at(i, j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if middle_a[i] == middle_b[j] {
                kept[0][head + i] = true;
                kept[1][head + j] = true;
                (i, j) = (i + 1, j + 1);
            } else if longest[at(i + 1, j)] >= longest[at(i, j + 1)] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    let ink = |word: &str| word.chars().filter(|c| *c != ' ').count();
    let shared: usize = a.iter().zip(&kept[0]).filter(|(_, kept)| **kept).map(|(word, _)| ink(word)).sum();
    if shared * 2 < ink(old).max(ink(new)) {
        return None;
    }
    let marks = |words: &[&str], kept: &[bool]| {
        let mut marks: Vec<Range<usize>> = Vec::new();
        let mut at = 0;
        // What the words since the last mark have besides spaces.
        let mut between = usize::MAX;
        for (word, kept) in words.iter().zip(kept) {
            let end = at + word.len();
            if *kept {
                between = between.saturating_add(ink(word));
            } else {
                match marks.last_mut() {
                    // A lone bracket or space between two changed words reads as a part of both.
                    Some(mark) if between <= 1 => mark.end = end,
                    _ => marks.push(at..end),
                }
                between = 0;
            }
            at = end;
        }
        marks
    };
    Some([marks(&a, &kept[0]), marks(&b, &kept[1])])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked<'a>(text: &'a str, marks: &[Range<usize>]) -> Vec<&'a str> {
        marks.iter().map(|mark| &text[mark.clone()]).collect()
    }

    #[test]
    fn only_the_words_that_changed_are_marked() {
        for (old, new, was, now) in [
            ("let total = lines[0].price();", "let total = lines.iter().price();", &["[0]"][..], &[".iter()"][..]),
            ("fn total(&self) -> Money {", "fn total(&self, tax: Tax) -> Money {", &[], &[", tax: Tax"]),
            ("  a = 1", "    a = 1", &["  "], &["    "]),
            ("retry(3)", "retry(5)", &["3"], &["5"]),
        ] {
            let [a, b] = changed_words(old, new).unwrap_or_else(|| panic!("{old} and {new} are one line"));
            assert_eq!((marked(old, &a), marked(new, &b)), (was.to_vec(), now.to_vec()), "{old} / {new}");
        }
        // Another line in its place has no words to compare.
        assert!(changed_words("    let _ = buyer;", "    buyer % 10 == 0").is_none());
        assert!(changed_words("same", "same").is_none());
    }

    #[test]
    fn a_long_line_goes_on_under_itself_and_loses_nothing() {
        let rows = |text: &str, columns| {
            let (starts, indent) = wrap(text, columns);
            let ends = starts.iter().copied().chain([text.len()]);
            let rows: Vec<_> = [0].into_iter().chain(starts.clone()).zip(ends).map(|(from, to)| text[from..to].to_owned()).collect();
            assert_eq!(rows.concat(), text);
            for (at, row) in rows.iter().enumerate() {
                let shown = super::columns(row.trim_end());
                assert!(shown + if at == 0 { 0 } else { indent } <= columns, "{row:?} is wider than {columns}");
            }
            (rows, indent)
        };
        assert_eq!(rows("    let a = one + two + three;", 16), (vec!["    let a = one ".into(), "+ two + ".into(), "three;".into()], 6));
        assert_eq!(rows("short", 16), (vec!["short".into()], 2));
        assert_eq!(rows("let abcd  = one;", 8), (vec!["let abcd  ".into(), "= one;".into()], 2));
        assert_eq!(rows("let abcd  ", 8).0.len(), 1);
        assert_eq!(rows(&"x".repeat(30), 12).0.len(), 3);
        rows(&"漢字".repeat(20), 9);
        rows("a bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", 12);
        rows(&format!("{}end", " ".repeat(40)), 12);
        assert_eq!(wrap("漢字", 1).0, [3]);
    }
}
