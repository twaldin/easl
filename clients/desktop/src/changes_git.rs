//! What git has of the diff in a changes tile, and the Stage, Unstage or Discard of a file or a
//! hunk of it, all by one script on the board's host. A patch is made of git's own bytes.

use easl_desktop::{CodeHost, CodePreview, Comparison, expand_tabs};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    hash::{BuildHasher, RandomState},
    ops::Range,
    time::Duration,
};

const SCRIPT: &str = include_str!("changes_git.sh");
/// Four diffs, each of about the 1 MiB that a tile shows.
const MAX_REPLY: usize = 8 << 20;
const READ: Duration = Duration::from_secs(15);
const ACT: Duration = Duration::from_secs(60);
/// The characters of a diff's row that the host sends.
const COLUMNS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Stage,
    Unstage,
    Discard,
}

/// Which of HEAD, the index and the working tree has a hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Unstaged,
    /// Staged, then edited again.
    Partial,
    Staged,
    Committed,
}

impl Status {
    fn offers(self, action: Action) -> bool {
        match action {
            Action::Stage => matches!(self, Self::Unstaged | Self::Partial),
            Action::Unstage => matches!(self, Self::Staged | Self::Partial),
            Action::Discard => self != Self::Committed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refused {
    Stale,
    Locked,
    Unmerged,
    Filtered,
    Outside,
    Failed,
    Unconfirmed,
}

impl Refused {
    pub(super) fn notice(self) -> &'static str {
        match self {
            Self::Stale => "File changed. Reloaded.",
            Self::Locked => "The Git index is locked.",
            Self::Unmerged => "Resolve the conflict first.",
            Self::Filtered => "A Git filter needs the whole file.",
            Self::Outside => "Outside the repository.",
            Self::Failed => "Git refused.",
            Self::Unconfirmed => "No answer from Git.",
        }
    }

    /// Whether the same request may do better later.
    pub(super) fn again(self) -> bool {
        matches!(self, Self::Locked | Self::Unconfirmed)
    }
}

/// Where the script reads, as the tile's props name it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(Default))]
pub(super) struct Scope {
    root: String,
    git_ref: String,
    tree: String,
    base: String,
    paths: Vec<String>,
}

impl Scope {
    /// `tree` is the worktree that the host read, for the review of a branch checked out there.
    pub(super) fn new(root: &str, comparison: &Comparison, tree: &str) -> Self {
        let place = &comparison.root;
        Self {
            root: if place.starts_with('/') { place.clone() } else { format!("{root}/{place}") },
            git_ref: comparison.git_ref.clone(),
            tree: tree.to_owned(),
            base: comparison.base.clone(),
            paths: comparison.paths.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Request {
    op: &'static str,
    /// `file` for all of it, else how the patch applies: `forward` or `reverse`.
    how: &'static str,
    path: String,
    old: String,
    states: [String; 4],
    patch: Vec<u8>,
}

/// What an action replaced, to put back while it is still what the action left. Once it is not,
/// the hunk's patch applied the other way takes back the same lines.
#[derive(Debug)]
#[cfg_attr(test, derive(Default))]
pub(super) struct Swap {
    op: &'static str,
    path: String,
    old: String,
    /// The path before and after, then the old name of a rename before and after.
    states: [String; 4],
    patch: Vec<u8>,
    back: &'static str,
}

impl Swap {
    pub(super) fn request(&self) -> Request {
        let [was, now, old_was, old_now] = self.states.clone();
        Request {
            op: self.op,
            how: self.back,
            path: self.path.clone(),
            old: self.old.clone(),
            states: [now, was, old_now, old_was],
            patch: self.patch.clone(),
        }
    }
}

pub(super) struct Reply {
    pub done: Result<Option<Swap>, Refused>,
    pub model: Option<Model>,
}

/// Reads what git has, after it did what `request` asks for.
pub(super) async fn run(host: &CodeHost, scope: &Scope, request: Option<Request>) -> Reply {
    let cut = format!("{:016x}{:016x}", RandomState::new().hash_one(0), RandomState::new().hash_one(1));
    let within = if request.is_some() { ACT } else { READ };
    let request = request.unwrap_or_else(|| Request {
        op: "list",
        how: "file",
        path: String::new(),
        old: String::new(),
        states: Default::default(),
        patch: Vec::new(),
    });
    let size = request.patch.len().to_string();
    let mut args = vec![
        cut.as_str(), request.op, request.how, &size, &scope.root, &scope.git_ref, &scope.tree, &scope.base,
        &request.path, &request.old,
    ];
    args.extend(request.states.iter().map(String::as_str));
    args.extend(scope.paths.iter().map(String::as_str));
    match host.run("run git", SCRIPT, &args, &request.patch, MAX_REPLY, within).await {
        Ok(raw) => reply(raw, &cut, request),
        Err(_) => Reply { done: Err(Refused::Unconfirmed), model: None },
    }
}

fn reply(raw: Vec<u8>, cut: &str, request: Request) -> Reply {
    let mut lines = raw.split(|&byte| byte == b'\n');
    let done = match lines.next().unwrap_or_default() {
        b"ok" => Ok(lines.next().and_then(|line| swap(std::str::from_utf8(line).ok()?, request))),
        b"" => Err(Refused::Unconfirmed),
        b"stale" => Err(Refused::Stale),
        b"locked" => Err(Refused::Locked),
        b"unmerged" => Err(Refused::Unmerged),
        b"filtered" => Err(Refused::Filtered),
        b"outside" => Err(Refused::Outside),
        _ => Err(Refused::Failed),
    };
    Reply { done, model: Model::new(raw, cut) }
}

fn swap(line: &str, request: Request) -> Option<Swap> {
    let mut fields = line.split('\t');
    let op = match fields.next()? {
        "index" => "index",
        "tree" => "tree",
        _ => return None,
    };
    let mut field = || fields.next().map(str::to_owned);
    Some(Swap {
        op,
        states: [field()?, field()?, field()?, field()?],
        back: match request.how {
            "forward" => "reverse",
            "reverse" => "forward",
            _ => "file",
        },
        path: request.path,
        old: request.old,
        patch: request.patch,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Change {
    #[default]
    Modified,
    Added,
    Deleted,
    /// A conflict, or a file that became a link, which git shows as two files of one name.
    Unclear,
}

/// One file of a diff. `path` is empty for a name that is not text.
#[derive(Debug, Default)]
struct Section {
    row: usize,
    path: String,
    from: Option<String>,
    change: Change,
    modes: [String; 2],
    blobs: Option<[String; 2]>,
    hunks: Vec<Hunk>,
}

#[derive(Debug)]
struct Hunk {
    row: usize,
    /// Its first line and how many it has, on each side. With none, it is the line before.
    old: (usize, usize),
    new: (usize, usize),
    /// Each line's marker, and its text with its line break and git's note that it has none.
    lines: Vec<(u8, Range<usize>)>,
}

/// Lines that change together: the lines each side has there, and the hunk's rows of them.
struct Block {
    old: Range<usize>,
    new: Range<usize>,
    lines: Range<usize>,
}

fn first((start, count): (usize, usize)) -> usize {
    start + usize::from(count == 0)
}

impl Hunk {
    fn blocks(&self) -> Vec<Block> {
        let mut blocks: Vec<Block> = Vec::new();
        let (mut old, mut new) = (first(self.old), first(self.new));
        for (at, &(mark, _)) in self.lines.iter().enumerate() {
            if mark != b' ' {
                if blocks.last().is_none_or(|block| block.lines.end != at) {
                    blocks.push(Block { old: old..old, new: new..new, lines: at..at });
                }
                let block = blocks.last_mut().unwrap();
                block.lines.end = at + 1;
                if mark == b'-' { block.old.end += 1 } else { block.new.end += 1 }
            }
            old += usize::from(mark != b'+');
            new += usize::from(mark != b'-');
        }
        blocks
    }
}

/// Whether two ranges of lines of one side meet. An empty one, where lines went, meets those beside it.
fn touches(a: &Range<usize>, b: &Range<usize>) -> bool {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => a.start == b.start,
        (true, false) => b.start <= a.start && a.start <= b.end,
        (false, true) => a.start <= b.start && b.start <= a.end,
        (false, false) => a.start < b.end && b.start < a.end,
    }
}

/// The index's lines at `lines` of the working tree, given what changed from the index to there.
fn index_span(lines: &Range<usize>, unstaged: &[Block]) -> Range<usize> {
    let line_in_index = |line: usize, upper: bool| {
        let mut shift = 0isize;
        for block in unstaged {
            let (old, new) = (block.old.len() as isize, block.new.len() as isize);
            if block.new.is_empty() {
                if block.new.start < line || block.new.start == line && upper {
                    shift += old;
                    continue;
                }
                if block.new.start == line {
                    return block.old.start;
                }
                break;
            }
            if block.new.end <= line {
                shift += old - new;
                continue;
            }
            if block.new.start < line {
                return if upper { block.old.end } else { block.old.start };
            }
            break;
        }
        line.saturating_add_signed(shift)
    };
    let start = line_in_index(lines.start, false);
    start..line_in_index(lines.end, true).max(start)
}

/// Text as git quotes a name: `"`, `\`, control characters, and by default all but ASCII.
pub fn unquoted(raw: &[u8]) -> Option<String> {
    let Some(inner) = raw.strip_prefix(b"\"").and_then(|raw| raw.strip_suffix(b"\"")) else {
        return String::from_utf8(raw.to_vec()).ok();
    };
    let mut out = Vec::with_capacity(inner.len());
    let mut at = 0;
    while let Some(&byte) = inner.get(at) {
        at += 1;
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let escape = *inner.get(at)?;
        at += 1;
        out.push(match escape {
            b'a' => 7,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 11,
            b'f' => 12,
            b'r' => b'\r',
            b'0'..=b'7' => {
                let digits = std::str::from_utf8(inner.get(at - 1..at + 2)?).ok()?;
                at += 2;
                u8::from_str_radix(digits, 8).ok()?
            }
            _ => escape,
        });
    }
    String::from_utf8(out).ok()
}

fn quoted(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        match byte {
            b'"' | b'\\' => {
                out.push('\\');
                out.push(byte.into());
            }
            b' '..=b'~' => out.push(byte.into()),
            _ => write!(out, "\\{byte:03o}").unwrap(),
        }
    }
    out
}

/// The name after `--- ` or `+++ `, which ends in a tab if it has a space.
fn side_name(raw: &[u8], prefix: &str) -> Option<String> {
    unquoted(raw.strip_suffix(b"\t").unwrap_or(raw))?.strip_prefix(prefix).map(str::to_owned)
}

/// The name that both halves of `diff --git a/x b/x` have.
fn header_name(raw: &[u8]) -> Option<String> {
    let half = raw.len().checked_sub(1)? / 2;
    side_name(raw.get(half + 1..)?, "b/").filter(|name| side_name(&raw[..half], "a/").as_ref() == Some(name))
}

fn span(raw: &str) -> Option<(usize, usize)> {
    let (start, count) = raw.split_once(',').unwrap_or((raw, "1"));
    Some((start.parse().ok()?, count.parse().ok()?))
}

fn hunk_spans(raw: &[u8]) -> Option<[(usize, usize); 2]> {
    let raw = std::str::from_utf8(raw.strip_prefix(b"@@ -")?.split(|&byte| byte == b'@').next()?).ok()?;
    let (old, new) = raw.trim_end().split_once(" +")?;
    Some([span(old)?, span(new)?])
}

/// The files of the diff at `part` of `raw`, and each of its rows, added to `rows`.
fn sections(raw: &[u8], part: Range<usize>, rows: &mut Vec<Range<usize>>) -> Vec<Section> {
    let mut files: Vec<Section> = Vec::new();
    let mut left = (0usize, 0usize);
    let mut at = part.start;
    while at < part.end {
        let end = raw[at..part.end].iter().position(|&byte| byte == b'\n').map_or(part.end, |n| at + n);
        let next = (end + 1).min(part.end);
        let (line, row) = (&raw[at..end], rows.len());
        rows.push(at..end);
        let text = at + 1..next;
        at = next;
        if left != (0, 0)
            && let Some(&mark @ (b' ' | b'+' | b'-')) = line.first()
        {
            left.0 = left.0.saturating_sub(usize::from(mark != b'+'));
            left.1 = left.1.saturating_sub(usize::from(mark != b'-'));
            files.last_mut().unwrap().hunks.last_mut().unwrap().lines.push((mark, text));
            continue;
        }
        if line.starts_with(b"\\") {
            if let Some((_, last)) = files.last_mut().and_then(|file| file.hunks.last_mut()?.lines.last_mut()) {
                last.end = next;
            }
            continue;
        }
        if let Some(names) = line.strip_prefix(b"diff --git ") {
            files.push(Section { row, path: header_name(names).unwrap_or_default(), ..Section::default() });
            left = (0, 0);
            continue;
        }
        let unmerged = [&b"* Unmerged path "[..], b"diff --cc ", b"diff --combined "];
        if let Some(name) = unmerged.iter().find_map(|&start| line.strip_prefix(start)) {
            let path = unquoted(name).unwrap_or_default();
            files.push(Section { row, path, change: Change::Unclear, ..Section::default() });
            left = (0, 0);
            continue;
        }
        let Some(file) = files.last_mut().filter(|file| file.change != Change::Unclear) else { continue };
        let after = |start: &str| line.strip_prefix(start.as_bytes());
        let word = |raw: &[u8]| String::from_utf8_lossy(raw).into_owned();
        if let Some([old, new]) = hunk_spans(line) {
            left = (old.1, new.1);
            file.hunks.push(Hunk { row, old, new, lines: Vec::new() });
        } else if let Some(name) = after("--- ") {
            if let Some(name) = side_name(name, "a/") {
                file.path = name;
            }
        } else if let Some(name) = after("+++ ") {
            if let Some(name) = side_name(name, "b/") {
                file.path = name;
            }
        } else if let Some(name) = after("rename from ") {
            file.from = unquoted(name);
        } else if let Some(name) = after("rename to ") {
            file.path = unquoted(name).unwrap_or_default();
        } else if let Some(mode) = after("new file mode ") {
            file.change = Change::Added;
            file.modes[1] = word(mode);
        } else if let Some(mode) = after("deleted file mode ") {
            file.change = Change::Deleted;
            file.modes[0] = word(mode);
        } else if let Some(mode) = after("old mode ") {
            file.modes[0] = word(mode);
        } else if let Some(mode) = after("new mode ") {
            file.modes[1] = word(mode);
        } else if let Some(index) = after("index ") {
            let index = word(index);
            let (blobs, mode) = index.split_once(' ').map_or((index.as_str(), None), |(blobs, mode)| (blobs, Some(mode)));
            file.blobs = blobs.split_once("..").map(|(old, new)| [old.to_owned(), new.to_owned()]);
            if let Some(mode) = mode {
                file.modes = [mode.to_owned(), mode.to_owned()];
            }
        }
    }
    for at in 1..files.len() {
        if files[at].path == files[at - 1].path {
            files[at - 1].change = Change::Unclear;
            files[at].change = Change::Unclear;
        }
    }
    files
}

impl Section {
    /// The mode and blob of one side, `-` where it has no file.
    fn side(&self, side: usize) -> Option<String> {
        match (self.change, side) {
            (Change::Added, 0) | (Change::Deleted, 1) => Some("-".into()),
            _ => Some(format!("{} {}", self.modes[side], self.blobs.as_ref()?[side])),
        }
    }
}

/// HEAD's, the index's and the working tree's version of a file, as the script finds them again.
/// `untracked` is what HEAD has of a file that is not in the index. None where git's diffs do not
/// say: a conflict, a submodule, only a mode, or a file that changed between them.
fn sides(
    shown: &Section, untracked: Option<String>, staged: Option<&Section>, unstaged: Option<&Section>,
) -> Option<[String; 3]> {
    let none = || "-".to_owned();
    let mut sections = [Some(shown), staged, unstaged].into_iter().flatten();
    if shown.path.is_empty()
        || sections.any(|file| file.change == Change::Unclear || file.modes.iter().any(|mode| mode == "160000"))
    {
        return None;
    }
    let tree = |side: String| {
        if side.starts_with("100") { side.split_once(' ').unwrap().1.to_owned() } else { side }
    };
    if let Some(head) = untracked {
        return Some([head, none(), tree(shown.side(1)?)]);
    }
    let known = |file: Option<&Section>, side: usize| file.and_then(|file| file.side(side));
    let index = if unstaged.is_some_and(|file| file.change == Change::Added) {
        "ita".to_owned()
    } else if let Some(side) = known(unstaged, 0).or_else(|| known(staged, 1)) {
        side
    } else if staged.is_some_and(|file| file.from.is_some()) && unstaged.is_none() {
        return Some([none(), "=".into(), "=".into()]);
    } else {
        return None;
    };
    let head = match staged {
        Some(file) if file.change == Change::Added || file.from.is_some() => none(),
        Some(file) => match file.side(0) {
            Some(side) => side,
            None => format!("{} {}", file.modes[0], index.split_once(' ')?.1),
        },
        None if index == "ita" => none(),
        None => index.clone(),
    };
    let work = tree(known(unstaged, 1).unwrap_or_else(|| index.clone()));
    let agrees = shown.side(1).is_none_or(|side| tree(side) == work);
    agrees.then_some([head, index, work])
}

pub(super) struct File {
    section: Section,
    end: usize,
    untracked: bool,
    staged: Option<usize>,
    unstaged: Option<usize>,
    uncommitted: Option<usize>,
    /// Its old name is still in the index.
    unmoved: bool,
    /// Taken out of the index but not off the disk, so that git shows it as deleted and untracked.
    kept: bool,
    sides: Option<[String; 3]>,
    pub status: Vec<Status>,
}

impl File {
    pub(super) fn path(&self) -> &str {
        &self.section.path
    }

    pub(super) fn hunks(&self) -> usize {
        self.section.hunks.len()
    }
}

/// The diff that a tile shows, whole, and what the index and HEAD have of it.
pub(super) struct Model {
    raw: Vec<u8>,
    rows: Vec<Range<usize>>,
    pub top: String,
    pub files: Vec<File>,
    staged: Vec<Section>,
    unstaged: Vec<Section>,
    /// HEAD to the working tree. None when that is the diff the tile shows.
    uncommitted: Option<Vec<Section>>,
}

impl Model {
    fn new(raw: Vec<u8>, cut: &str) -> Option<Self> {
        let mut cuts = Vec::with_capacity(7);
        let mut at = 0;
        for line in raw.split_inclusive(|&byte| byte == b'\n') {
            let end = at + line.len();
            if line.strip_suffix(b"\n") == Some(cut.as_bytes()) {
                cuts.push(at..end);
            }
            at = end;
        }
        let [meta, shown, others, staged, unstaged, uncommitted, end] = cuts.try_into().ok()?;
        if raw[end.end..] != *b"end\n" {
            return None;
        }
        let part = |from: &Range<usize>, to: &Range<usize>| from.end..to.start;
        let meta = std::str::from_utf8(&raw[part(&meta, &shown)]).ok()?;
        let [top, head, base] = meta.lines().collect::<Vec<_>>().try_into().ok()?;
        let (top, at_head) = (top.to_owned(), head == base);
        let mut rows = Vec::new();
        let tracked = sections(&raw, part(&shown, &others), &mut rows);
        let untracked_from = tracked.len();
        let mut listed = tracked;
        listed.extend(sections(&raw, part(&others, &staged), &mut rows));
        let removed: HashMap<String, String> = listed[..untracked_from].iter()
            .filter(|file| file.change == Change::Deleted)
            .filter_map(|file| Some((file.path.clone(), file.side(0)?)))
            .collect();
        let loose: HashSet<String> = listed[untracked_from..].iter().map(|file| file.path.clone()).collect();
        let read = |part| sections(&raw, part, &mut Vec::new());
        let uncommitted_sections = (!at_head).then(|| read(part(&uncommitted, &end)));
        let unstaged_sections = read(part(&unstaged, &uncommitted));
        let staged_sections = read(part(&staged, &unstaged));
        fn by_path(files: &[Section]) -> HashMap<&str, usize> {
            files.iter().enumerate().map(|(at, file)| (file.path.as_str(), at)).collect()
        }
        let (in_staged, in_unstaged) = (by_path(&staged_sections), by_path(&unstaged_sections));
        let in_uncommitted = uncommitted_sections.as_deref().map(by_path);
        let ends: Vec<_> = listed.iter().skip(1).map(|file| file.row).chain([rows.len()]).collect();
        let files = listed.into_iter().zip(ends).enumerate().map(|(at, (section, end))| {
            let untracked = at >= untracked_from;
            let [staged, unstaged] = if untracked { [None, None] } else {
                [&in_staged, &in_unstaged].map(|files| files.get(section.path.as_str()).copied())
            };
            let uncommitted = in_uncommitted.as_ref().and_then(|files| files.get(section.path.as_str()).copied());
            let staged_file = staged.map(|at| &staged_sections[at]);
            let unstaged_file = unstaged.map(|at| &unstaged_sections[at]);
            let blocks = |file: Option<&Section>| -> Vec<Block> {
                file.into_iter().flat_map(|file| file.hunks.iter().flat_map(Hunk::blocks)).collect()
            };
            let (in_index, in_tree) = (blocks(staged_file), blocks(unstaged_file));
            let since_head = uncommitted.map(|at| blocks(Some(&uncommitted_sections.as_ref().unwrap()[at])));
            let status = section.hunks.iter().map(|hunk| {
                let shown = hunk.blocks();
                let meets = |others: &[Block]| {
                    shown.iter().any(|block| others.iter().any(|other| touches(&block.new, &other.new)))
                };
                if untracked {
                    Status::Unstaged
                } else if meets(&in_tree) {
                    let index = index_span(&reach(&shown), &in_tree);
                    if in_index.iter().any(|other| touches(&index, &other.new)) { Status::Partial } else { Status::Unstaged }
                } else if at_head || since_head.as_deref().is_some_and(meets) {
                    Status::Staged
                } else {
                    Status::Committed
                }
            }).collect();
            File {
                end,
                untracked,
                staged,
                unstaged,
                uncommitted,
                unmoved: section.from.as_deref().is_some_and(|from| in_unstaged.contains_key(from)),
                kept: loose.contains(&section.path) && removed.contains_key(&section.path),
                sides: sides(
                    &section,
                    untracked.then(|| removed.get(&section.path).cloned().unwrap_or_else(|| "-".into())),
                    staged_file,
                    unstaged_file,
                ),
                status,
                section,
            }
        }).collect();
        Some(Self {
            rows,
            top,
            files,
            staged: staged_sections,
            unstaged: unstaged_sections,
            uncommitted: uncommitted_sections,
            raw,
        })
    }

    fn uncommitted<'a>(&'a self, file: &'a File) -> Option<&'a Section> {
        match &self.uncommitted {
            Some(sections) if !file.untracked => Some(&sections[file.uncommitted?]),
            _ => Some(&file.section),
        }
    }

    /// Whether `window` shows this diff.
    pub(super) fn shows(&self, window: &CodePreview) -> bool {
        (window.total == self.rows.len() || window.truncated && window.total <= self.rows.len())
            && window.lines.iter().enumerate().all(|(at, shown)| {
                self.rows.get(window.start - 1 + at).is_some_and(|row| same_row(&self.raw[row.clone()], shown))
            })
    }

    /// The file and hunk whose header is the diff's row `row`, counted from 0.
    pub(super) fn header(&self, row: usize) -> Option<(usize, Option<usize>)> {
        let at = self.files.partition_point(|file| file.section.row <= row).checked_sub(1)?;
        let file = &self.files[at].section;
        if file.row == row {
            return Some((at, None));
        }
        file.hunks.binary_search_by_key(&row, |hunk| hunk.row).ok().map(|hunk| (at, Some(hunk)))
    }

    /// The rows of a file, or of its hunk. A file's first hunk shows under the file's name.
    pub(super) fn rows(&self, file: usize, hunk: Option<usize>) -> Range<usize> {
        let File { section, end, .. } = &self.files[file];
        match hunk {
            Some(at) => {
                let hunk = &section.hunks[at];
                let next = section.hunks.get(at + 1).map_or(*end, |next| next.row);
                (if at == 0 { section.row } else { hunk.row })..next
            }
            None => section.row..*end,
        }
    }

    pub(super) fn header_row(&self, file: usize, hunk: usize) -> usize {
        self.files[file].section.hunks[hunk].row
    }

    /// The line of the working tree where a hunk's change starts.
    pub(super) fn line(&self, file: usize, hunk: usize) -> Option<usize> {
        let section = &self.files[file].section;
        (section.change != Change::Deleted).then(|| section.hunks[hunk].blocks()[0].new.start.max(1))
    }

    /// Every hunk, in the order they show.
    pub(super) fn hunks(&self) -> impl DoubleEndedIterator<Item = (usize, usize)> {
        self.files.iter().enumerate().flat_map(|(at, file)| (0..file.hunks()).map(move |hunk| (at, hunk)))
    }

    /// Whether `action` has something to do in a file, or its hunk. `total` is how many of the
    /// diff's rows the tile has: what it cuts short, nobody saw whole.
    pub(super) fn offers(&self, file: usize, hunk: Option<usize>, action: Action, total: usize) -> bool {
        let found = &self.files[file];
        found.sides.is_some() && self.rows(file, hunk).end <= total && match (hunk, action) {
            (_, Action::Discard) if found.kept => false,
            (Some(hunk), _) => found.status[hunk].offers(action),
            (None, Action::Stage) => found.untracked || found.unstaged.is_some() || found.unmoved,
            (None, Action::Unstage) => found.staged.is_some(),
            (None, Action::Discard) => self.uncommitted(found)
                .is_some_and(|section| section.from.is_none() || !section.hunks.is_empty()),
        }
    }

    /// None where the action would reach past the hunk that shows.
    pub(super) fn request(&self, file: usize, hunk: Option<usize>, action: Action) -> Option<Request> {
        let found = &self.files[file];
        let [head, index, work] = found.sides.clone()?;
        let section = match action {
            Action::Stage => found.unstaged.map(|at| &self.unstaged[at]),
            Action::Unstage => found.staged.map(|at| &self.staged[at]),
            Action::Discard => self.uncommitted(found),
        };
        let op = match action {
            Action::Stage => "stage",
            Action::Unstage => "unstage",
            Action::Discard => "discard",
        };
        // A file that comes or goes is all one change.
        let edited = section.filter(|section| !found.untracked && section.change == Change::Modified);
        let patch = match (hunk, edited) {
            (Some(at), Some(section)) => {
                let shown = &found.section.hunks[at];
                let changes = shown.blocks();
                let lines = first(shown.new)..first(shown.new) + shown.new.1;
                let mut whole = true;
                let patch = if action == Action::Unstage {
                    let unstaged = found.unstaged.map_or(&[][..], |at| &self.unstaged[at].hunks);
                    let index = index_span(&reach(&changes), &unstaged.iter().flat_map(Hunk::blocks).collect::<Vec<_>>());
                    patch(&self.raw, found.path(), &section.hunks, true, |block| touches(&index, &block.new))
                } else {
                    patch(&self.raw, found.path(), &section.hunks, action == Action::Discard, |block| {
                        let picked = changes.iter().any(|change| touches(&change.new, &block.new));
                        whole &= !picked || lines.start <= block.new.start && block.new.end <= lines.end;
                        picked
                    })
                };
                if !whole || patch.is_empty() {
                    return None;
                }
                patch
            }
            (Some(_), None) if found.hunks() != 1 => return None,
            // A renamed file keeps its new name.
            (None, Some(section)) if action == Action::Discard && section.from.is_some() => {
                patch(&self.raw, found.path(), &section.hunks, true, |_| true)
            }
            _ => Vec::new(),
        };
        let old = if patch.is_empty() && action != Action::Discard {
            let staged = found.staged.and_then(|at| self.staged[at].from.as_ref());
            found.section.from.as_ref().or(staged).cloned().unwrap_or_default()
        } else {
            String::new()
        };
        Some(Request {
            op,
            how: match action {
                _ if patch.is_empty() => "file",
                Action::Stage => "forward",
                _ => "reverse",
            },
            path: found.path().to_owned(),
            old,
            states: [head, index, work, String::new()],
            patch,
        })
    }
}

/// The working tree's lines from a hunk's first change to its last.
fn reach(blocks: &[Block]) -> Range<usize> {
    blocks.first().map_or(0..0, |first| first.new.start..blocks.last().unwrap().new.end)
}

/// Whether the tile's row is `raw` as the host and the tile cut and clean it. The host shortens
/// the hashes on an `index` line, which these are whole.
fn same_row(raw: &[u8], shown: &str) -> bool {
    if let Some((old, new)) = shown.strip_prefix("index ").and_then(|blobs| blobs.split_once("..")) {
        let raw = String::from_utf8_lossy(raw);
        let Some((old_blob, new_blob)) = raw.strip_prefix("index ").and_then(|blobs| blobs.split_once("..")) else {
            return false;
        };
        let (new, mode) = new.split_once(' ').unwrap_or((new, ""));
        let (new_blob, new_mode) = new_blob.split_once(' ').unwrap_or((new_blob, ""));
        return mode == new_mode && old_blob.starts_with(old) && new_blob.starts_with(new);
    }
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let raw = String::from_utf8_lossy(&raw[..raw.len().min(COLUMNS * 4)]);
    let cut = raw.char_indices().nth(COLUMNS).map_or(raw.len(), |(at, _)| at);
    let text = raw[..cut].replace('\0', "\u{fffd}");
    // Tab stops count from the text, after the one-column marker.
    match text.as_bytes().first() {
        Some(b' ' | b'+' | b'-') => {
            shown.as_bytes().first() == text.as_bytes().first() && shown[1..] == expand_tabs(text[1..].to_owned())
        }
        _ => shown == expand_tabs(text),
    }
}

/// The changes of `hunks` that `pick` takes, for git to apply to the side that has none of them,
/// or with `reverse`, to take back from the side that has them all. The other changes stay as that
/// side has them. Empty if there is nothing to pick.
fn patch(raw: &[u8], path: &str, hunks: &[Hunk], reverse: bool, mut pick: impl FnMut(&Block) -> bool) -> Vec<u8> {
    let name = quoted(path);
    let mut out = format!("diff --git \"a/{name}\" \"b/{name}\"\n--- \"a/{name}\"\n+++ \"b/{name}\"\n").into_bytes();
    let head = out.len();
    let mut shift = 0isize;
    for hunk in hunks {
        let picked: Vec<_> = hunk.blocks().into_iter().filter(|block| pick(block)).map(|block| block.lines).collect();
        if picked.is_empty() {
            continue;
        }
        let mut body = Vec::new();
        let (mut old, mut new) = (0, 0);
        for (at, (mark, text)) in hunk.lines.iter().enumerate() {
            let mark = match *mark {
                b' ' => b' ',
                mark if picked.iter().any(|lines| lines.contains(&at)) => mark,
                b'-' if !reverse => b' ',
                b'+' if reverse => b' ',
                _ => continue,
            };
            old += usize::from(mark != b'+');
            new += usize::from(mark != b'-');
            body.push(mark);
            body.extend_from_slice(&raw[text.clone()]);
        }
        // Git finds the place of a hunk from the side that the earlier hunks have already changed.
        let start = |fixed, count, shift| {
            (first(fixed) - usize::from(count == 0)).saturating_add_signed(shift)
        };
        let (old_start, new_start) = if reverse {
            (start(hunk.new, old, -shift), hunk.new.0)
        } else {
            (hunk.old.0, start(hunk.old, new, shift))
        };
        shift += new as isize - old as isize;
        out.extend_from_slice(format!("@@ -{old_start},{old} +{new_start},{new} @@\n").as_bytes());
        out.append(&mut body);
    }
    if out.len() == head {
        out.clear();
    }
    out
}

#[cfg(all(test, unix))]
#[path = "changes_git_tests.rs"]
mod tests;
