//! What git has of the diff in a changes tile, and the Stage, Unstage or Discard of a file or a
//! hunk of it, all by one script on the board's host. An action names the exact state it starts from
//! and is refused in any other. It replaces lines by their number and their very bytes.

use easl_desktop::{CodeHost, CodePreview, Comparison, TransportError, expand_tabs};
use std::{
    collections::{HashMap, HashSet},
    hash::{BuildHasher, RandomState},
    ops::Range,
    time::Duration,
};

const SCRIPT: &str = include_str!("changes_git.sh");
/// Four diffs, each of about the 1 MiB that a tile shows.
const MAX_REPLY: usize = 8 << 20;
const READ: Duration = Duration::from_secs(15);
const ACT: Duration = Duration::from_secs(60);
/// An action still not ready to publish by then gives up, well before the viewer gives up on it.
const PREPARE: Duration = Duration::from_secs(40);
const MAX_RECEIPT: usize = 4096;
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
    /// What a filter leaves of the file is what the index has.
    Same,
    /// HEAD's version is written out as the file already is.
    Unchanged,
    Locked,
    /// Line endings or a filter keep a hunk from being the same bytes in the file and in Git.
    Converted,
    Outside,
    Slow,
    Failed,
    Unconfirmed,
}

impl Refused {
    pub(super) fn notice(self, undo: bool) -> &'static str {
        match self {
            Self::Stale if undo => "File changed.",
            Self::Stale => "File changed. Reloaded.",
            Self::Same => "Nothing to stage.",
            Self::Unchanged => "Nothing to discard.",
            Self::Locked => "The Git index is locked.",
            Self::Converted => "Git converts this file. Use the whole file.",
            Self::Outside => "Outside the repository.",
            Self::Slow => "Git took too long.",
            Self::Failed => "Git refused.",
            Self::Unconfirmed => "No answer from Git.",
        }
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

/// What the index has at a path and at the old name of a rename, and the working tree at the path.
/// Each is a mode and a blob, `-` for no file, or in the index `ita` after `git add -N`. A file that an
/// action left or replaced has its permissions too.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct State {
    index: String,
    old: String,
    work: String,
}

#[derive(Debug)]
pub(super) struct Request {
    op: &'static str,
    /// The worktree's own Git directory.
    place: String,
    path: String,
    old: String,
    /// HEAD's version of both names, for an action.
    head: [String; 2],
    /// Nothing happens in any other state.
    from: State,
    rest: Vec<String>,
    input: Vec<u8>,
}

/// What an action replaced, to put back while that is as the action left it.
#[derive(Debug)]
#[cfg_attr(test, derive(Default))]
pub(super) struct Swap {
    place: String,
    path: String,
    old: String,
    /// The folder with the replaced bytes in the Git directory.
    record: String,
    was: State,
    left: State,
}

impl Swap {
    pub(super) fn request(&self) -> Request {
        let State { index, old, work } = self.was.clone();
        Request {
            op: "undo",
            place: self.place.clone(),
            path: self.path.clone(),
            old: self.old.clone(),
            head: Default::default(),
            from: self.left.clone(),
            rest: vec![self.record.clone(), index, old, work],
            input: Vec::new(),
        }
    }
}

fn token() -> String {
    format!("{:016x}{:016x}", RandomState::new().hash_one(0), RandomState::new().hash_one(1))
}

impl Scope {
    fn args<'a>(&'a self, cut: &'a str, op: &'a str) -> Vec<&'a str> {
        vec![cut, op, &self.root, &self.git_ref, &self.tree, &self.base]
    }
}

/// Reads what git has of the diff.
pub(super) async fn read(host: &CodeHost, scope: &Scope) -> Option<Model> {
    let cut = token();
    let mut args = scope.args(&cut, "list");
    args.extend(scope.paths.iter().map(String::as_str));
    let raw = host.run("read git", SCRIPT, &args, &[], MAX_REPLY, READ).await.ok()?;
    Model::new(raw, &cut)
}

/// Does what `request` asks for. The reply is all there is to wait for: a read of the new diff that
/// is slow or fails takes nothing from it.
pub(super) async fn act(host: &CodeHost, scope: &Scope, request: Request) -> Result<Swap, Refused> {
    let record = token();
    let limit = PREPARE.as_secs().to_string();
    let done = {
        let size = request.input.len().to_string();
        let args = request.args(scope, &record, &limit, &size);
        host.run("run git", SCRIPT, &args, &request.input, MAX_RECEIPT, ACT).await
    };
    receipt(done, request, record)
}

impl Request {
    fn args<'a>(&'a self, scope: &'a Scope, record: &'a str, limit: &'a str, size: &'a str) -> Vec<&'a str> {
        let Self { op, place, path, old, head: [head, old_head], from, rest, .. } = self;
        let mut args = scope.args(record, op);
        args.extend([limit, size, place, path, old, head, &from.index, &from.work, old_head, &from.old]);
        args.extend(rest.iter().map(String::as_str));
        args
    }
}

fn receipt(raw: Result<Vec<u8>, TransportError>, request: Request, record: String) -> Result<Swap, Refused> {
    let raw = raw.map_err(|_| Refused::Unconfirmed)?;
    let text = std::str::from_utf8(&raw).map_err(|_| Refused::Unconfirmed)?;
    let (verdict, states) = text.split_once('\n').ok_or(Refused::Unconfirmed)?;
    match verdict {
        "ok" => {}
        "stale" => return Err(Refused::Stale),
        "same" => return Err(Refused::Same),
        "unchanged" => return Err(Refused::Unchanged),
        "locked" => return Err(Refused::Locked),
        "converted" => return Err(Refused::Converted),
        "outside" => return Err(Refused::Outside),
        "slow" => return Err(Refused::Slow),
        _ => return Err(Refused::Failed),
    }
    let state = |line: &str| {
        let [index, old, work] = line.split('\t').map(str::to_owned).collect::<Vec<_>>().try_into().ok()?;
        Some(State { index, old, work })
    };
    let [left, was] = states.strip_suffix("\nend\n").and_then(|states| states.split_once('\n'))
        .and_then(|(left, was)| Some([state(left)?, state(was)?]))
        .ok_or(Refused::Unconfirmed)?;
    let Request { place, path, old, .. } = request;
    Ok(Swap { place, path, old, record, was, left })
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

/// The name after `--- ` or `+++ `, which ends in a tab if it has a space.
fn side_name(raw: &[u8], prefix: &str) -> Option<String> {
    unquoted(raw.strip_suffix(b"\t").unwrap_or(raw))?.strip_prefix(prefix).map(str::to_owned)
}

/// The name that both halves of `a/x b/x` have.
pub fn header_name(raw: &[u8]) -> Option<String> {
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

/// A file as `git diff --raw` has it, which says what each side has even where the diff does not.
struct Raw {
    status: u8,
    sides: [String; 2],
    path: String,
    from: Option<String>,
}

fn raws(raw: &[u8]) -> Vec<Raw> {
    let entry = |line: &[u8]| {
        let mut fields = line.strip_prefix(b":")?.split(|&byte| byte == b'\t');
        let about = std::str::from_utf8(fields.next()?).ok()?;
        let [old_mode, new_mode, old_blob, new_blob, status] =
            about.split(' ').collect::<Vec<_>>().try_into().ok()?;
        let (first, second) = (unquoted(fields.next()?)?, fields.next().map(unquoted));
        let (path, from) = match second {
            Some(path) => (path?, Some(first)),
            None => (first, None),
        };
        let side = |mode: &str, blob: &str| if mode == "000000" { "-".into() } else { format!("{mode} {blob}") };
        Some(Raw { status: *status.as_bytes().first()?, sides: [side(old_mode, old_blob), side(new_mode, new_blob)], path, from })
    };
    raw.split(|&byte| byte == b'\n').take_while(|line| line.starts_with(b":")).filter_map(entry).collect()
}

/// What HEAD and the index have at the names in two diffs, HEAD to the index and from there to the
/// working tree.
struct Tracked<'a> {
    staged: HashMap<&'a str, &'a Raw>,
    /// By the old name of a rename.
    moved: HashMap<&'a str, &'a Raw>,
    unstaged: HashMap<&'a str, &'a Raw>,
}

impl<'a> Tracked<'a> {
    fn new(staged: &'a [Raw], unstaged: &'a [Raw]) -> Self {
        let by_path = |files: &'a [Raw]| files.iter().map(|file| (file.path.as_str(), file)).collect();
        Self {
            staged: by_path(staged),
            moved: staged.iter().filter_map(|file| Some((file.from.as_deref()?, file))).collect(),
            unstaged: by_path(unstaged),
        }
    }

    fn index(&self, path: &str) -> Option<String> {
        if let Some(file) = self.unstaged.get(path) {
            return match file.status {
                b'A' => Some("ita".into()),
                b'M' | b'D' => Some(file.sides[0].clone()),
                _ => None,
            };
        }
        if let Some(file) = self.staged.get(path) {
            return matches!(file.status, b'A' | b'M' | b'D' | b'R').then(|| file.sides[1].clone());
        }
        self.moved.contains_key(path).then(|| "-".into())
    }

    fn head(&self, path: &str) -> Option<String> {
        if let Some(file) = self.staged.get(path) {
            return match file.status {
                b'A' | b'R' => Some("-".into()),
                b'M' | b'D' => Some(file.sides[0].clone()),
                _ => None,
            };
        }
        if let Some(file) = self.moved.get(path) {
            return Some(file.sides[0].clone());
        }
        self.index(path).map(|index| if index == "ita" { "-".into() } else { index })
    }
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
    /// The old name of a rename since HEAD.
    old: String,
    /// What HEAD has at both names, and where the action starts. None where git's diffs do not say: a
    /// conflict, a submodule, only a mode, or a file that changed between them.
    start: Option<([String; 2], State)>,
    pub status: Vec<Status>,
}

impl File {
    pub(super) fn path(&self) -> &str {
        &self.section.path
    }

    /// The file that the actions act on, and the name that the diff has it renamed from.
    pub(super) fn name(&self) -> String {
        match &self.section.from {
            Some(from) => format!("{from} → {}", self.section.path),
            None => self.section.path.clone(),
        }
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
    place: String,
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
        let [top, place, head, base] = meta.lines().collect::<Vec<_>>().try_into().ok()?;
        let (top, place, at_head) = (top.to_owned(), place.to_owned(), head == base);
        let mut rows = Vec::new();
        let mut listed = sections(&raw, part(&shown, &others), &mut rows);
        let untracked_from = listed.len();
        listed.extend(sections(&raw, part(&others, &staged), &mut rows));
        let removed: HashSet<String> = listed[..untracked_from].iter()
            .filter(|file| file.change == Change::Deleted)
            .map(|file| file.path.clone())
            .collect();
        let loose: HashMap<String, Option<String>> = listed[untracked_from..].iter()
            .map(|file| (file.path.clone(), file.side(1)))
            .collect();
        let (staged_raw, unstaged_raw) = (raws(&raw[part(&staged, &unstaged)]), raws(&raw[part(&unstaged, &uncommitted)]));
        let tracked = Tracked::new(&staged_raw, &unstaged_raw);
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
            let old = match (&uncommitted_sections, uncommitted) {
                _ if untracked => None,
                (Some(sections), at) => at.and_then(|at| sections[at].from.as_ref()),
                (None, _) => section.from.as_ref(),
            };
            let old = old.cloned().unwrap_or_default();
            let start = || {
                let path = section.path.as_str();
                let mut sections = [Some(&section), staged_file, unstaged_file].into_iter().flatten();
                if path.is_empty()
                    || sections.any(|file| file.change == Change::Unclear || file.modes.iter().any(|mode| mode == "160000"))
                {
                    return None;
                }
                let index = if untracked { "-".into() } else { tracked.index(path)? };
                let head = if untracked && !tracked.staged.contains_key(path) { "-".into() } else { tracked.head(path)? };
                let work = match loose.get(path) {
                    Some(side) => side.clone()?,
                    None => match section.side(1) {
                        Some(side) => side,
                        // Git prints no blob for a pure rename.
                        None if section.from.is_some() && section.hunks.is_empty() => index.clone(),
                        None => return None,
                    },
                };
                let agrees = match unstaged_file {
                    Some(file) => file.side(1).is_some_and(|side| side == work),
                    None => loose.contains_key(path) || index == work,
                };
                let [old_head, old_index] = if old.is_empty() {
                    ["-".into(), "-".into()]
                } else {
                    [tracked.head(&old)?, tracked.index(&old)?]
                };
                agrees.then_some(([head, old_head], State { index, old: old_index, work }))
            };
            File {
                start: start(),
                end,
                untracked,
                staged,
                unstaged,
                uncommitted,
                unmoved: section.from.as_deref().is_some_and(|from| in_unstaged.contains_key(from)),
                kept: loose.contains_key(&section.path) && removed.contains(&section.path),
                old,
                status,
                section,
            }
        }).collect();
        Some(Self {
            rows,
            top,
            place,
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
        found.start.is_some() && self.rows(file, hunk).end <= total && match (hunk, action) {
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
        let (head, from) = found.start.clone()?;
        let section = match action {
            Action::Stage => found.unstaged.map(|at| &self.unstaged[at]),
            Action::Unstage => found.staged.map(|at| &self.staged[at]),
            Action::Discard => self.uncommitted(found),
        };
        let link = found.section.modes.iter().any(|mode| mode == "120000");
        let (edits, input) = match hunk {
            Some(at) if !found.untracked && !link && section.is_some_and(|section| section.change == Change::Modified) => {
                self.edits(found, &found.section.hunks[at], section?, action)?
            }
            // The one hunk of a file that comes or goes, and that of a link, is the file.
            Some(_) if found.hunks() != 1 || found.section.change == Change::Modified && !link => return None,
            _ => Default::default(),
        };
        // Git shows a change of the executable bit, or that of a file that is gone.
        let executable = match section {
            Some(section) if action == Action::Discard && hunk.is_none_or(|_| edits.is_empty()) => {
                match (section.change, section.modes.each_ref().map(String::as_str)) {
                    (Change::Modified, ["100755", "100644"]) | (Change::Deleted, ["100755", _]) => "+",
                    (Change::Modified, ["100644", "100755"]) => "-",
                    _ => "",
                }
            }
            _ => "",
        };
        Some(Request {
            op: match action {
                Action::Stage => "stage",
                Action::Unstage => "unstage",
                Action::Discard => "discard",
            },
            place: self.place.clone(),
            path: found.path().to_owned(),
            old: found.old.clone(),
            head,
            from,
            rest: vec![executable.into(), edits],
            input,
        })
    }

    /// The lines that `action` replaces for the hunk `shown`, in the file or index that it changes: where
    /// they start, how many there are, and how many bytes they have and get, which follow in turn.
    /// None if a change there reaches past what the hunk shows as changed.
    fn edits(&self, found: &File, shown: &Hunk, section: &Section, action: Action) -> Option<(String, Vec<u8>)> {
        if action == Action::Unstage && section.from.as_deref().unwrap_or_default() != found.old {
            return None;
        }
        let back = action != Action::Stage;
        let since_index: Vec<_> = found.unstaged.filter(|_| action == Action::Unstage).into_iter()
            .flat_map(|at| self.unstaged[at].hunks.iter().flat_map(Hunk::blocks))
            .collect();
        let changes: Vec<_> = shown.blocks().into_iter().map(|block| {
            let lines = if action == Action::Unstage { index_span(&block.new, &since_index) } else { block.new };
            (lines, block.old)
        }).collect();
        let (mut table, mut input) = (Vec::new(), Vec::new());
        for hunk in &section.hunks {
            let mut picked = Vec::new();
            for block in hunk.blocks() {
                let mut met = changes.iter().filter(|(lines, _)| touches(lines, &block.new)).peekable();
                if met.peek().is_none() {
                    continue;
                }
                // Neither a line that the hunk shows as unchanged may go, nor one come back whose
                // absence it does not show. The base's lines are not HEAD's if it is another commit.
                let holds = |a: &Range<usize>, b: &Range<usize>| a.start <= b.start && b.end <= a.end;
                let within = |(lines, old): &(Range<usize>, Range<usize>)| {
                    holds(lines, &block.new) && (!back || match &self.uncommitted {
                        None => holds(old, &block.old),
                        Some(_) => block.old.len() <= block.new.len().max(old.len()),
                    })
                };
                if !met.any(within) {
                    return None;
                }
                picked.push(block);
            }
            let (Some(first), Some(last)) = (picked.first(), picked.last()) else { continue };
            let (mut there, mut then, mut count) = (Vec::new(), Vec::new(), 0);
            for (at, (mark, text)) in hunk.lines.iter().enumerate().take(last.lines.end).skip(first.lines.start) {
                let text = line_bytes(&self.raw[text.clone()]);
                let changed = picked.iter().any(|block| block.lines.contains(&at));
                let has = *mark == b' ' || (*mark == b'+') == back;
                if has {
                    there.extend_from_slice(text);
                    count += 1;
                }
                if *mark == b' ' || has != changed {
                    then.extend_from_slice(text);
                }
            }
            let start = if back { first.new.start } else { first.old.start };
            table.extend([start, count, there.len(), then.len()].map(|number| number.to_string()));
            input.append(&mut there);
            input.append(&mut then);
        }
        (!table.is_empty()).then(|| (table.join(" "), input))
    }
}

/// A line of a diff without git's note, on the next one, that it has no line break.
fn line_bytes(text: &[u8]) -> &[u8] {
    match text.iter().position(|&byte| byte == b'\n') {
        Some(end) if end + 1 < text.len() => &text[..end],
        _ => text,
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

#[cfg(all(test, unix))]
#[path = "changes_git_tests.rs"]
mod tests;
