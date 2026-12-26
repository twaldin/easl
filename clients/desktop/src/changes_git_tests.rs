use super::*;
use crate::viewer::mentions::Mention;
use easl_desktop::{Link, Scene};
use serde_json::json;
use std::{
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    process::{Command, Stdio},
};

pub(in crate::viewer) struct Repo {
    dir: tempfile::TempDir,
    scope: Scope,
}

pub(in crate::viewer) fn numbered(edits: &[(usize, &str)]) -> String {
    (1..=60).map(|n| {
        let line = edits.iter().find(|(at, _)| *at == n).map_or_else(|| format!("line {n}"), |(_, text)| (*text).to_owned());
        line + "\n"
    }).collect()
}

impl Repo {
    pub fn new(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let comparison = Comparison { base: "HEAD".into(), ..Comparison::default() };
        let repo = Self { scope: Scope::new(dir.path().to_str().unwrap(), &comparison), dir };
        repo.git(&["init", "-q", "-b", "main"]);
        for (path, text) in files {
            repo.write(path, text);
        }
        repo.commit("base");
        repo
    }

    pub fn path(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    pub fn write(&self, path: &str, text: &str) {
        fs::create_dir_all(self.path(path).parent().unwrap()).unwrap();
        fs::write(self.path(path), text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap()
    }

    pub fn git(&self, args: &[&str]) -> String {
        let done = Command::new("git").current_dir(self.dir.path())
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "core.quotePath=false"])
            .args(args).output().unwrap();
        assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
        String::from_utf8(done.stdout).unwrap()
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
    }

    pub fn status(&self) -> String {
        self.git(&["status", "--porcelain", "-uall"])
    }

    fn read_model(&self) -> Option<Model> {
        smol::block_on(read(&CodeHost::of(&Link::Socket("/unused".into())).unwrap(), &self.scope))
    }

    fn model(&self) -> Model {
        self.read_model().expect("git reads the diff")
    }

    fn run(&self, request: Request) -> Result<Swap, Refused> {
        let done = smol::block_on(act(&CodeHost::of(&Link::Socket("/unused".into())).unwrap(), &self.scope, request));
        assert!(!self.path(".git/index.lock").exists() || matches!(done, Err(Refused::Locked)), "the lock is let go");
        done
    }

    fn request(&self, model: &Model, path: &str, hunk: Option<usize>, action: Action) -> Option<Request> {
        let file = model.files.iter().position(|file| file.path() == path).unwrap_or_else(|| panic!("no {path}"));
        assert!(model.offers(file, hunk, action), "{action:?} is not offered on {path} {hunk:?}");
        model.request(file, hunk, None, action).ok()
    }

    fn act(&self, model: &Model, path: &str, hunk: Option<usize>, action: Action) -> Result<Swap, Refused> {
        self.run(self.request(model, path, hunk, action).expect("the hunk is all it changes"))
    }

    fn done(&self, path: &str, hunk: Option<usize>, action: Action) -> Swap {
        self.act(&self.model(), path, hunk, action).unwrap()
    }

    fn undo(&self, swap: &Swap) -> Result<Swap, Refused> {
        self.run(swap.request())
    }

    /// The script's verdict where `program` is another one, given as a shell script.
    fn verdict(&self, request: &Request, record: &str, shim: (&str, &str), limit: &str) -> String {
        self.verdict_on(&request.input, request, record, shim, limit)
    }

    /// `input` is what arrives of the request's.
    fn verdict_on(
        &self, input: &[u8], request: &Request, record: &str, (program, text): (&str, &str), limit: &str,
    ) -> String {
        let bin = tempfile::tempdir().unwrap();
        crate::terminal_pty::tests::script(&bin.path().join(program), &format!("#!/bin/sh\n{text}\n"));
        let size = request.input.len().to_string();
        let mut child = Command::new("/bin/sh").args(["-c", SCRIPT, "easl"])
            .args(request.args(&self.scope, record, limit, &size))
            .env("PATH", format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap()))
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        child.stdin.as_mut().unwrap().write_all(input).unwrap();
        let out = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
        out.lines().next().unwrap_or_default().to_owned()
    }

    fn index(&self) -> String {
        self.git(&["ls-files", "-sv"])
    }

    fn mode(&self, path: &str) -> u32 {
        fs::metadata(self.path(path)).unwrap().permissions().mode() & 0o777
    }

    /// The names in the top folder, but for Git's own.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.dir.path()).unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap()).filter(|name| name != ".git").collect();
        names.sort();
        names
    }

    /// How many actions the Git directory has the replaced bytes of.
    fn records(&self) -> usize {
        fs::read_dir(self.path(".git/easl")).map_or(0, |records| records.count())
    }

    fn statuses(&self, path: &str) -> Vec<Status> {
        self.model().files.into_iter().find(|file| file.path() == path).unwrap().status
    }
}

pub(in crate::viewer) const THREE: [(usize, &str); 3] = [(5, "five"), (30, "thirty\nand more"), (55, "fifty-five")];

#[test]
fn one_hunk_of_three_is_staged_unstaged_and_discarded_alone() {
    let repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    repo.write("a.txt", &numbered(&THREE));
    assert_eq!(repo.statuses("a.txt"), [Status::Unstaged; 3]);

    let staged = repo.done("a.txt", Some(1), Action::Stage);
    assert_eq!(repo.git(&["show", ":a.txt"]), numbered(&THREE[1..2]));
    assert_eq!(repo.read("a.txt"), numbered(&THREE));
    assert_eq!(repo.statuses("a.txt"), [Status::Unstaged, Status::Staged, Status::Unstaged]);
    // Later hunks sit at other lines of the index than of the file: the middle one added a line.
    repo.done("a.txt", Some(2), Action::Stage);
    assert_eq!(repo.git(&["show", ":a.txt"]), numbered(&THREE[1..]));

    repo.done("a.txt", Some(1), Action::Unstage);
    assert_eq!(repo.git(&["show", ":a.txt"]), numbered(&THREE[2..]));
    // The index has moved on since the first action, whose own lines are still not there to take back.
    assert_eq!(repo.undo(&staged).unwrap_err(), Refused::Stale);

    let discarded = repo.done("a.txt", Some(0), Action::Discard);
    assert_eq!(repo.read("a.txt"), numbered(&THREE[1..]));
    assert_eq!(repo.git(&["show", ":a.txt"]), numbered(&THREE[2..]), "Discard leaves the index");
    let redo = repo.undo(&discarded).unwrap();
    assert_eq!(repo.read("a.txt"), numbered(&THREE));
    repo.undo(&redo).unwrap();
    assert_eq!(repo.read("a.txt"), numbered(&THREE[1..]));
}

/// All of them on the diff from before the first.
#[test]
fn actions_on_one_file_follow_each_other_on_the_diff_that_the_user_saw() {
    let repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    repo.write("a.txt", &numbered(&THREE));
    let seen = repo.model();
    let host = CodeHost::of(&Link::Socket("/unused".into())).unwrap();
    let act = |hunk, action| smol::block_on(act_on(&host, &repo.scope, &seen, (0, hunk), None, action));
    let index = || repo.git(&["show", ":a.txt"]);
    act(Some(0), Action::Stage).unwrap();
    act(Some(1), Action::Stage).unwrap();
    assert_eq!(index(), numbered(&THREE[..2]));
    assert_eq!(act(Some(1), Action::Stage).unwrap_err(), Refused::Not("Already staged."));
    act(Some(1), Action::Discard).unwrap();
    assert_eq!(repo.read("a.txt"), numbered(&[THREE[0], THREE[2]]));
    act(Some(2), Action::Stage).unwrap();
    assert_eq!(act(Some(1), Action::Discard).unwrap_err(), Refused::Stale, "it is gone");
    // What nobody saw is not staged along with the file, nor with the hunk that it is in now.
    repo.write("a.txt", &numbered(&[THREE[0], (7, "unseen"), THREE[2]]));
    let staged = index();
    assert_eq!(act(None, Action::Stage).unwrap_err(), Refused::Stale);
    assert_eq!(act(Some(0), Action::Stage).unwrap_err(), Refused::Stale);
    assert_eq!(index(), staged);
    repo.write("a.txt", &numbered(&[THREE[0], THREE[2]]));
    act(None, Action::Stage).unwrap();
    assert_eq!(repo.status(), "M  a.txt\n");
}

#[test]
fn selected_lines_of_a_hunk_are_staged_unstaged_and_discarded_alone() {
    let repo = Repo::new(&[("a.txt", "a\nb\nc\nd\n")]);
    repo.write("a.txt", "a\nB\nC\nmore\nd\n");
    let lines = |model: &Model, lines: Range<usize>, action| repo.run(model.request(0, Some(0), Some(lines), action).unwrap()).unwrap();
    let index = || repo.git(&["show", ":a.txt"]);
    // The hunk is " a", "-b", "-c", "+B", "+C", "+more", " d".
    let first = lines(&repo.model(), 5..6, Action::Stage);
    assert_eq!(index(), "a\nb\nc\nmore\nd\n");
    assert_eq!(repo.statuses("a.txt"), [Status::Partial]);
    lines(&repo.model(), 3..4, Action::Stage);
    assert_eq!(index(), "a\nb\nB\nc\nmore\nd\n", "beside the line that it is to take the place of");
    assert_eq!(repo.undo(&first).unwrap_err(), Refused::Stale);
    lines(&repo.model(), 4..7, Action::Unstage);
    assert_eq!(index(), "a\nb\nB\nc\nd\n");
    lines(&repo.model(), 1..5, Action::Stage);
    assert_eq!(index(), "a\nB\nC\nd\n", "those that are staged stay so");
    assert_eq!(repo.read("a.txt"), "a\nB\nC\nmore\nd\n");

    let discarded = lines(&repo.model(), 5..6, Action::Discard);
    assert_eq!(repo.read("a.txt"), "a\nB\nC\nd\n");
    repo.undo(&discarded).unwrap();
    lines(&repo.model(), 1..2, Action::Discard);
    assert_eq!(repo.read("a.txt"), "a\nb\nB\nC\nmore\nd\n");
    assert_eq!(index(), "a\nB\nC\nd\n", "Discard leaves the index");
}

#[test]
fn lines_that_cannot_go_alone_say_so() {
    let refusal = |repo: &Repo, hunk: usize, lines: Range<usize>, action| repo.model().request(0, Some(hunk), Some(lines), action).err();
    let repo = Repo::new(&[("a.txt", "a\n}\n}\nb\n")]);
    repo.write("a.txt", "a\n}\nb\n");
    repo.git(&["add", "-A"]);
    repo.write("a.txt", "a\nb\n");
    // The hunk takes two such lines away, and git's own diff of what is not staged only one.
    assert_eq!(refusal(&repo, 0, 1..2, Action::Stage), Some(WHOLE_HUNK));
    repo.write("a.txt", "a\n}\nb\nc\n");
    assert_eq!(repo.model().request(0, Some(0), Some(1..3), Action::Stage).err(), Some("Already staged."));
    assert_eq!(refusal(&repo, 0, 3..5, Action::Unstage), Some("Not staged."));

    let bare = Repo::new(&[("a.txt", "one\ntwo")]);
    bare.write("a.txt", "ONE\nTWO");
    assert_eq!(refusal(&bare, 0, 2..3, Action::Stage), Some(WHOLE_HUNK), "the old last line has no line break to go before another");
    assert_eq!(refusal(&bare, 0, 0..4, Action::Stage), None);

    let new = Repo::new(&[("b.txt", "b\n")]);
    new.write("a.txt", "one\ntwo\n");
    assert_eq!(refusal(&new, 0, 0..1, Action::Stage), Some(WHOLE_FILE));
}

#[test]
fn a_hunk_staged_and_edited_again_is_partly_staged() {
    let repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    repo.write("a.txt", &numbered(&[(30, "thirty")]));
    repo.done("a.txt", Some(0), Action::Stage);
    repo.write("a.txt", &numbered(&[(30, "thirty"), (32, "thirty-two")]));
    let model = repo.model();
    assert_eq!(model.files[0].status, [Status::Partial]);
    assert!(model.offers(0, Some(0), Action::Unstage));
    repo.done("a.txt", Some(0), Action::Unstage);
    assert_eq!(repo.git(&["diff", "--cached"]), "");
    repo.done("a.txt", Some(0), Action::Stage);
    assert_eq!(repo.git(&["diff"]), "");
}

#[test]
fn whole_files_come_go_and_are_put_back() {
    let repo = Repo::new(&[("a.txt", &numbered(&[])), ("gone.txt", "was here\n"), ("run.sh", "#!/bin/sh\n")]);
    fs::set_permissions(repo.path("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    repo.commit("executable");
    repo.write("a.txt", &numbered(&THREE));
    fs::remove_file(repo.path("gone.txt")).unwrap();
    fs::remove_file(repo.path("run.sh")).unwrap();
    repo.write("new/folder/file.txt", "new\n");
    let before = repo.status();
    for path in ["a.txt", "gone.txt", "new/folder/file.txt"] {
        let staged = repo.done(path, None, Action::Stage);
        assert_ne!(repo.status(), before);
        assert_eq!(repo.git(&["diff", "--", path]), "");
        repo.undo(&staged).unwrap();
        assert_eq!(repo.status(), before, "undo of Stage on {path}");
        repo.done(path, None, Action::Stage);
        repo.done(path, None, Action::Unstage);
        assert_eq!(repo.status(), before, "Unstage of {path}");
    }

    let edited = repo.done("a.txt", None, Action::Discard);
    assert_eq!(repo.read("a.txt"), numbered(&[]));
    repo.undo(&edited).unwrap();
    assert_eq!(repo.read("a.txt"), numbered(&THREE));

    // The one hunk of a deleted or untracked file is the file.
    let deleted = repo.done("gone.txt", Some(0), Action::Discard);
    assert_eq!(repo.read("gone.txt"), "was here\n");
    repo.undo(&deleted).unwrap();
    assert!(!repo.path("gone.txt").exists());
    repo.done("run.sh", None, Action::Discard);
    assert_eq!(fs::metadata(repo.path("run.sh")).unwrap().permissions().mode() & 0o111, 0o111);

    fs::set_permissions(repo.path("new/folder"), fs::Permissions::from_mode(0o700)).unwrap();
    let untracked = repo.done("new/folder/file.txt", Some(0), Action::Discard);
    assert!(!repo.path("new/folder/file.txt").exists());
    assert_eq!(repo.mode("new/folder"), 0o700, "only the file goes");
    repo.undo(&untracked).unwrap();
    assert_eq!(repo.read("new/folder/file.txt"), "new\n");
}

#[test]
fn bytes_come_back_exactly_from_a_discard() {
    let repo = Repo::new(&[("crlf.txt", "one\r\ntwo\r\nthree\r\n"), ("open.txt", "one\ntwo"), ("raw.bin", "a\0b")]);
    let edits: [(&str, &[u8]); 3] = [
        ("crlf.txt", b"one\r\nTWO\nthree\r\n"),
        ("open.txt", b"one\ntwo\nthree"),
        ("raw.bin", b"a\0\xff\xfe"),
    ];
    for (path, bytes) in edits {
        fs::write(repo.path(path), bytes).unwrap();
    }
    fs::write(repo.path("latin.txt"), b"caf\xe9\r\n\n\n").unwrap();
    for (path, bytes) in edits.into_iter().chain([("latin.txt", &b"caf\xe9\r\n\n\n"[..])]) {
        let hunk = (path != "raw.bin").then_some(0);
        let discarded = repo.done(path, hunk, Action::Discard);
        assert_ne!(fs::read(repo.path(path)).ok().as_deref(), Some(bytes));
        repo.undo(&discarded).unwrap();
        assert_eq!(fs::read(repo.path(path)).unwrap(), bytes, "{path}");
        repo.done(path, hunk, Action::Stage);
        assert_eq!(repo.git(&["diff", "--", path]), "", "{path} is staged to the byte");
    }
}

#[test]
fn converted_line_endings_are_changed_only_by_the_whole_file() {
    let repo = Repo::new(&[(".gitattributes", "*.txt text eol=crlf\n")]);
    let crlf = |text: &str| text.replace('\n', "\r\n");
    repo.write("a.txt", &crlf(&numbered(&[])));
    repo.commit("text");
    // One distant line has kept a bare line feed, which the diff does not show.
    let mixed = crlf(&numbered(&[(5, "five")])).replace("line 50\r\n", "line 50\n");
    repo.write("a.txt", &mixed);
    repo.write("new.txt", "new\r\n");
    let model = repo.model();
    assert_eq!(repo.act(&model, "a.txt", Some(0), Action::Discard).unwrap_err(), Refused::Converted);
    assert_eq!(repo.read("a.txt"), mixed);
    let discarded = repo.act(&model, "a.txt", None, Action::Discard).unwrap();
    assert_eq!(repo.read("a.txt"), crlf(&numbered(&[])));

    // The bytes come back as they were, whatever Git would now make of them.
    repo.write(".gitattributes", "*.txt filter=upper\n");
    repo.git(&["config", "filter.upper.smudge", "touch ran; tr a-z A-Z"]);
    let edited = repo.read("a.txt") + "an agent's\r\n";
    let left = repo.read("a.txt");
    repo.write("a.txt", &edited);
    assert_eq!(repo.undo(&discarded).unwrap_err(), Refused::Stale);
    assert_eq!(repo.read("a.txt"), edited);
    repo.write("a.txt", &left);
    repo.undo(&discarded).unwrap();
    assert_eq!(repo.read("a.txt"), mixed);
    assert!(!repo.path("ran").exists());

    repo.git(&["checkout", "-q", ".gitattributes"]);
    repo.done("a.txt", Some(0), Action::Stage);
    repo.done("new.txt", None, Action::Stage);
    assert_eq!(repo.status(), "M  a.txt\nA  new.txt\n");
}

#[test]
fn a_rename_is_staged_whole_and_keeps_its_name_when_discarded() {
    let repo = Repo::new(&[("old name.txt", &numbered(&[]))]);
    repo.git(&["mv", "old name.txt", "new name.txt"]);
    let moved = repo.status();
    let unstaged = repo.done("new name.txt", None, Action::Unstage);
    assert_eq!(repo.status(), " D \"old name.txt\"\n?? \"new name.txt\"\n");
    repo.undo(&unstaged).unwrap();
    assert_eq!(repo.status(), moved);

    repo.write("new name.txt", &numbered(&THREE));
    repo.done("new name.txt", Some(2), Action::Stage);
    assert_eq!(repo.git(&["show", ":new name.txt"]), numbered(&THREE[2..]));
    repo.done("new name.txt", Some(2), Action::Unstage);
    assert_eq!(repo.status(), "RM \"old name.txt\" -> \"new name.txt\"\n");
    let discarded = repo.done("new name.txt", None, Action::Discard);
    assert_eq!(repo.status(), moved);
    repo.undo(&discarded).unwrap();
    assert_eq!(repo.read("new name.txt"), numbered(&THREE));
}

#[test]
fn odd_names_reach_git_as_they_are() {
    let names = [
        "it's $(touch pwned) \"x\" & y.txt", "-rf", "tab\there.txt", "naïve ü.txt", "*.txt", "back\\slash", "line\nbreak",
        "ends in one\n",
    ];
    let repo = Repo::new(&names.map(|name| (name, "one\n")));
    for name in names {
        repo.write(name, "two\n");
    }
    for name in names {
        repo.done(name, Some(0), Action::Stage);
        repo.done(name, Some(0), Action::Unstage);
        let discarded = repo.done(name, Some(0), Action::Discard);
        assert_eq!(repo.read(name), "one\n");
        repo.undo(&discarded).unwrap();
        assert_eq!(repo.read(name), "two\n");
    }
    assert!(!repo.path("pwned").exists());
    assert_eq!(repo.model().files.len(), names.len(), "each touched only its own file");
}

#[test]
fn a_file_that_changed_since_is_refused_untouched() {
    let repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    repo.write("a.txt", &numbered(&THREE));
    repo.write("new.txt", "new\n");
    let model = repo.model();
    let later = numbered(&[THREE[0], THREE[1], THREE[2], (12, "someone else's")]);
    repo.write("a.txt", &later);
    repo.write("new.txt", "newer\n");
    let status = repo.status();
    for action in [Action::Stage, Action::Discard] {
        for (path, hunk) in [("a.txt", Some(0)), ("a.txt", None), ("new.txt", None)] {
            assert_eq!(repo.act(&model, path, hunk, action).unwrap_err(), Refused::Stale, "{action:?} {path} {hunk:?}");
        }
    }
    assert_eq!((repo.read("a.txt"), repo.read("new.txt")), (later, "newer\n".into()));
    assert_eq!((repo.status(), repo.git(&["diff", "--cached"])), (status, String::new()));

    // The index alone changed.
    let model = repo.model();
    repo.git(&["add", "a.txt"]);
    assert_eq!(repo.act(&model, "a.txt", Some(0), Action::Stage).unwrap_err(), Refused::Stale);
}

#[test]
fn an_undo_never_finds_another_place_for_its_lines() {
    let paragraph = |line: &str| format!("start\none\ntwo\nthree\n{line}\nfour\nfive\nsix\nend\n");
    let text = |first: &str| paragraph(first) + &paragraph("same");
    let repo = Repo::new(&[("a.txt", &text("same"))]);
    repo.write("a.txt", &text("mine"));
    let discarded = repo.done("a.txt", Some(0), Action::Discard);
    repo.write("a.txt", &text("another"));
    assert_eq!(repo.undo(&discarded).unwrap_err(), Refused::Stale);
    assert_eq!(repo.read("a.txt"), text("another"));
}

#[test]
fn staging_is_undone_and_redone_whatever_the_file_has_become() {
    let repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    repo.write("a.txt", &numbered(&THREE));
    let staged = repo.done("a.txt", Some(1), Action::Stage);
    let later = numbered(&[(5, "another five"), (30, "thirty again")]);
    repo.write("a.txt", &later);
    let redo = repo.undo(&staged).unwrap();
    assert_eq!((repo.git(&["diff", "--cached"]), repo.read("a.txt")), (String::new(), later));
    fs::remove_file(repo.path("a.txt")).unwrap();
    let undo = repo.undo(&redo).unwrap();
    assert_eq!(repo.git(&["show", ":a.txt"]), numbered(&THREE[1..2]));
    assert!(!repo.path("a.txt").exists());
    // The index still has to be as it was left.
    repo.write("a.txt", "one\n");
    repo.git(&["add", "a.txt"]);
    let index = repo.index();
    assert_eq!(repo.undo(&undo).unwrap_err(), Refused::Stale);
    assert_eq!(repo.index(), index);
}

#[test]
fn a_discard_is_undone_after_an_older_stage_in_the_same_file() {
    let repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    repo.write("a.txt", &numbered(&THREE));
    let staged = repo.done("a.txt", Some(1), Action::Stage);
    let discarded = repo.done("a.txt", Some(0), Action::Discard);
    let left = repo.read("a.txt");
    repo.write("a.txt", &(left.clone() + "edited on\n"));
    assert_eq!(repo.undo(&discarded).unwrap_err(), Refused::Stale);
    assert_eq!(repo.undo(&discarded).unwrap_err(), Refused::Stale);
    repo.undo(&staged).unwrap();
    repo.write("a.txt", &left);
    // The index is not as the Discard left it, which never touched it.
    let index = repo.index();
    let redo = repo.undo(&discarded).unwrap();
    assert_eq!((repo.read("a.txt"), repo.index()), (numbered(&THREE), index));
    repo.git(&["add", "a.txt"]);
    let undo = repo.undo(&redo).unwrap();
    assert_eq!((repo.read("a.txt"), repo.git(&["show", ":a.txt"])), (left, numbered(&THREE)));

    // The file's permissions are part of how the action left it.
    fs::set_permissions(repo.path("a.txt"), fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(repo.undo(&undo).unwrap_err(), Refused::Stale);
    assert_eq!((repo.mode("a.txt"), repo.read("a.txt")), (0o600, numbered(&THREE[1..])));
}

#[test]
fn a_discard_that_would_change_nothing_says_so() {
    let repo = Repo::new(&[("a.txt", "one\r\ntwo\r\n")]);
    // Git now calls every line of it changed, and yet writes it out just as it is.
    repo.write(".gitattributes", "*.txt text\n");
    // Git reads a file again only if it looks touched since it was added.
    repo.write("a.txt", "one\r\ntwo\r\n");
    let model = repo.model();
    assert_eq!(repo.act(&model, "a.txt", None, Action::Discard).unwrap_err(), Refused::Unchanged);
    assert_eq!((repo.read("a.txt"), repo.records()), ("one\r\ntwo\r\n".into(), 0));
}

#[test]
fn a_refused_undo_works_once_the_file_is_as_it_was_left() {
    let repo = Repo::new(&[("a.txt", "one\n")]);
    repo.write("new.txt", "mine\n");
    let removed = repo.done("new.txt", None, Action::Discard);
    repo.write("new.txt", "somebody's\n");
    assert_eq!(repo.undo(&removed).unwrap_err(), Refused::Stale);
    assert_eq!(repo.read("new.txt"), "somebody's\n");
    fs::rename(repo.path("new.txt"), repo.path("theirs.txt")).unwrap();
    repo.undo(&removed).unwrap();
    assert_eq!((repo.read("new.txt"), repo.read("theirs.txt")), ("mine\n".into(), "somebody's\n".into()));
}

#[test]
fn a_save_during_a_discard_is_never_lost() {
    let repo = Repo::new(&[(".gitattributes", "slow.txt filter=slow\n"), ("slow.txt", "one\n"), ("a.txt", "one\n")]);
    // While a filter makes the file that is to take its place.
    repo.git(&["config", "filter.slow.smudge", "printf 'saved\\n' >slow.txt; cat"]);
    repo.write("slow.txt", "two\n");
    let model = repo.model();
    assert_eq!(repo.act(&model, "slow.txt", None, Action::Discard).unwrap_err(), Refused::Stale);
    assert_eq!(repo.read("slow.txt"), "saved\n");

    let save = "printf 'saved\\n' >a.txt";
    let first = "case \"$*\" in '-f -- ./a.txt '*)";
    for (when, mv) in [
        ("right before the file is moved aside", format!("{first} {save} ;; esac; exec /bin/mv \"$@\"")),
        ("right after it", format!("/bin/mv \"$@\" || exit; {first} {save} ;; esac")),
    ] {
        repo.write("a.txt", "two\n");
        let model = repo.model();
        for (record, hunk) in [("whole", None), ("hunk", Some(0))] {
            repo.write("a.txt", "two\n");
            let request = repo.request(&model, "a.txt", hunk, Action::Discard).unwrap();
            assert_eq!(repo.verdict(&request, record, ("mv", &mv), "9"), "stale", "{when}");
            assert_eq!(repo.read("a.txt"), "saved\n", "{when}");
        }
    }
    assert_eq!(repo.names(), [".gitattributes", "a.txt", "slow.txt"], "nothing is left beside them");
    assert_eq!(repo.records(), 2);
    for record in ["whole", "hunk"] {
        assert_eq!(repo.read(&format!(".git/easl/{record}/work")), "two\n", "the file that the last save took the name of");
    }

    // An editor that writes to the file it still has open: that too comes back.
    repo.write("a.txt", "two\n");
    let mut open = fs::File::options().append(true).open(repo.path("a.txt")).unwrap();
    let discarded = repo.done("a.txt", None, Action::Discard);
    open.write_all(b"three\n").unwrap();
    repo.undo(&discarded).unwrap();
    assert_eq!(repo.read("a.txt"), "two\nthree\n");
}

#[test]
fn an_action_cut_short_on_its_way_does_nothing() {
    let repo = Repo::new(&[("a.txt", "one\ntwo\nthree\n")]);
    repo.write("a.txt", "one\nTWO\nthree\n");
    let model = repo.model();
    for action in [Action::Discard, Action::Stage] {
        let (index, request) = (repo.index(), repo.request(&model, "a.txt", Some(0), action).unwrap());
        for arrived in 0..request.input.len() {
            let sent = &request.input[..arrived];
            assert_eq!(repo.verdict_on(sent, &request, "cut", ("unused", ""), "9"), "failed", "{action:?} {arrived}");
        }
        assert_eq!((repo.read("a.txt"), repo.index(), repo.records()), ("one\nTWO\nthree\n".into(), index, 0));
    }
}

#[test]
fn a_discard_killed_halfway_leaves_the_bytes_in_its_record() {
    for (at, program, text) in [
        ("before the file moves", "mv", "kill -9 $PPID"),
        ("once it is aside", "mv", "/bin/mv \"$@\"; kill -9 $PPID"),
        ("once the new one is in place", "ln", "/bin/ln \"$@\"; kill -9 $PPID"),
        ("told to end once it is aside", "mv", "/bin/mv \"$@\"; kill $PPID"),
        ("told to end once the new one is in place", "ln", "/bin/ln \"$@\"; kill $PPID"),
    ] {
        let repo = Repo::new(&[("a.txt", "one\n")]);
        repo.write("a.txt", "two\n");
        let request = repo.request(&repo.model(), "a.txt", None, Action::Discard).unwrap();
        assert_eq!(repo.verdict(&request, "killed", (program, text), "9"), "", "{at}");
        let there = |path: &str| fs::read_to_string(repo.path(path)).ok().as_deref() == Some("two\n");
        assert!(there(".git/easl/killed/work") || at.starts_with("told") && there("a.txt"), "{at}");
        assert!(!at.starts_with("told") || repo.names() == ["a.txt"], "{at}: {:?}", repo.names());
        if at == "told to end once it is aside" {
            assert!(there("a.txt") && repo.records() == 0, "it goes back");
        }
    }
}

#[test]
fn a_record_that_an_undo_asks_for_is_not_cleaned_up() {
    let repo = Repo::new(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    repo.write("new.txt", "mine\n");
    let removed = repo.done("new.txt", None, Action::Discard);
    repo.write("b.txt", "two\n");
    let forgotten = repo.done("b.txt", None, Action::Discard);
    let record = |swap: &Swap| repo.path(".git/easl").join(&swap.record);
    let age = |swap: &Swap| {
        let then = std::time::SystemTime::now() - Duration::from_secs(40 * 24 * 60 * 60);
        fs::File::open(record(swap)).unwrap().set_modified(then).unwrap();
    };
    age(&removed);
    age(&forgotten);
    // Refused, it is still there after an older step that the same press goes on to.
    repo.write("new.txt", "somebody's\n");
    assert_eq!(repo.undo(&removed).unwrap_err(), Refused::Stale);
    repo.write("a.txt", "two\n");
    repo.done("a.txt", None, Action::Stage);
    assert_eq!([&removed, &forgotten].map(|swap| record(swap).exists()), [true, false]);
    fs::remove_file(repo.path("new.txt")).unwrap();
    age(&removed);
    repo.undo(&removed).unwrap();
    assert_eq!(repo.read("new.txt"), "mine\n");
}

#[test]
fn an_action_that_nobody_waits_for_any_more_does_nothing() {
    let repo = Repo::new(&[("a.txt", "one\n")]);
    repo.write("a.txt", "two\n");
    let (model, status) = (repo.model(), repo.status());
    for action in [Action::Discard, Action::Stage] {
        let request = repo.request(&model, "a.txt", Some(0), action).unwrap();
        assert_eq!(repo.verdict(&request, "late", ("unused", ""), "0"), "slow");
    }
    assert_eq!((repo.status(), repo.read("a.txt"), repo.records()), (status, "two\n".into(), 0));
}

#[test]
fn permissions_change_only_as_the_diff_shows() {
    let repo = Repo::new(&[("secret.txt", &numbered(&[])), ("tool.sh", "one\n")]);
    let set = |path: &str, mode| fs::set_permissions(repo.path(path), fs::Permissions::from_mode(mode)).unwrap();
    for mode in [0o600, 0o400] {
        for hunk in [None, Some(0)] {
            set("secret.txt", 0o600);
            repo.write("secret.txt", &numbered(&THREE[..1]));
            set("secret.txt", mode);
            let discarded = repo.done("secret.txt", hunk, Action::Discard);
            assert_eq!((repo.read("secret.txt"), repo.mode("secret.txt")), (numbered(&[]), mode));
            repo.undo(&discarded).unwrap();
            assert_eq!((repo.read("secret.txt"), repo.mode("secret.txt")), (numbered(&THREE[..1]), mode));
        }
    }
    set("secret.txt", 0o600);
    repo.write("private.txt", "new\n");
    set("private.txt", 0o600);
    let removed = repo.done("private.txt", None, Action::Discard);
    repo.undo(&removed).unwrap();
    assert_eq!(repo.mode("private.txt"), 0o600);

    // Shown, the executable bit goes with the whole file and not with a hunk.
    repo.write("tool.sh", "two\n");
    set("tool.sh", 0o755);
    let discarded = repo.done("tool.sh", Some(0), Action::Discard);
    assert_eq!((repo.read("tool.sh"), repo.mode("tool.sh")), ("one\n".into(), 0o755));
    repo.undo(&discarded).unwrap();
    let discarded = repo.done("tool.sh", None, Action::Discard);
    assert_eq!((repo.read("tool.sh"), repo.mode("tool.sh")), ("one\n".into(), 0o644));
    repo.undo(&discarded).unwrap();
    assert_eq!((repo.read("tool.sh"), repo.mode("tool.sh")), ("two\n".into(), 0o755));

    // Only those who may read it may run it again.
    let private = Repo::new(&[("tool.sh", "one\n")]);
    let set_private = |mode| fs::set_permissions(private.path("tool.sh"), fs::Permissions::from_mode(mode)).unwrap();
    set_private(0o700);
    private.commit("executable");
    for (mode, back) in [(0o600, 0o700), (0o640, 0o750), (0o644, 0o755), (0o604, 0o705)] {
        private.write("tool.sh", "two\n");
        set_private(mode);
        let discarded = private.done("tool.sh", None, Action::Discard);
        assert_eq!(private.mode("tool.sh"), back);
        private.undo(&discarded).unwrap();
        assert_eq!(private.mode("tool.sh"), mode);
    }

    repo.git(&["config", "core.fileMode", "false"]);
    let discarded = repo.done("tool.sh", None, Action::Discard);
    assert_eq!((repo.read("tool.sh"), repo.mode("tool.sh")), ("one\n".into(), 0o755), "Git did not show the bit");
    repo.undo(&discarded).unwrap();
    assert_eq!((repo.read("tool.sh"), repo.mode("tool.sh")), ("two\n".into(), 0o755));
}

#[test]
fn a_line_shown_as_unchanged_is_not_discarded_with_the_one_beside_it() {
    let mut repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    repo.git(&["checkout", "-q", "-b", "topic"]);
    repo.write("a.txt", &numbered(&[(15, "committed")]));
    repo.commit("topic");
    repo.scope.base = "merge-base".into();
    // Line 15 is as in the merge base again, so only line 16 shows.
    repo.write("a.txt", &numbered(&[(16, "sixteen")]));
    let model = repo.model();
    assert_eq!(model.files[0].hunks(), 1);
    assert!(repo.request(&model, "a.txt", Some(0), Action::Discard).is_none());
    // Nor does a committed line come back that the hunk does not show as gone.
    repo.write("a.txt", &numbered(&[(15, "line 15\ncommitted")]));
    repo.commit("a line more");
    repo.write("a.txt", &numbered(&[(16, "sixteen")]));
    let model = repo.model();
    assert_eq!(model.files[0].hunks(), 1);
    assert!(repo.request(&model, "a.txt", Some(0), Action::Discard).is_none());
    repo.act(&model, "a.txt", None, Action::Discard).unwrap();
    assert_eq!(repo.read("a.txt"), numbered(&[(15, "line 15\ncommitted")]));
}

#[test]
fn unstaging_a_hunk_leaves_the_others_staged() {
    let repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    let edits: Vec<_> = (5..=35).map(|line| (line, "staged")).collect();
    repo.write("a.txt", &numbered(&edits));
    repo.git(&["add", "a.txt"]);
    let shown: Vec<_> = edits.iter().copied().filter(|(line, _)| !(10..=30).contains(line)).collect();
    repo.write("a.txt", &numbered(&shown));
    let model = repo.model();
    assert_eq!(model.files[0].hunks(), 2);
    for hunk in 0..2 {
        assert!(repo.request(&model, "a.txt", Some(hunk), Action::Unstage).is_none(), "the index has both as one change");
    }
    repo.act(&model, "a.txt", None, Action::Unstage).unwrap();
    assert_eq!(repo.git(&["diff", "--cached"]), "");
}

#[test]
fn a_rename_is_not_unstaged_over_newer_work_under_its_old_name() {
    let repo = Repo::new(&[("old.txt", &numbered(&[]))]);
    repo.git(&["mv", "old.txt", "new.txt"]);
    let model = repo.model();
    repo.write("old.txt", "newer\n");
    repo.git(&["add", "old.txt"]);
    fs::remove_file(repo.path("old.txt")).unwrap();
    let index = repo.index();
    assert_eq!(repo.act(&model, "new.txt", None, Action::Unstage).unwrap_err(), Refused::Stale);
    assert_eq!((repo.index(), repo.git(&["show", ":old.txt"])), (index, "newer\n".into()));
}

#[test]
fn a_filter_that_leaves_nothing_to_stage_says_so() {
    let repo = Repo::new(&[(".gitattributes", "*.txt filter=local\n"), ("a.txt", "one\n")]);
    repo.git(&["config", "filter.local.clean", "sed /LOCAL/d"]);
    repo.write("a.txt", "one\nLOCAL\n");
    let index = repo.index();
    let model = repo.model();
    assert_eq!(repo.act(&model, "a.txt", None, Action::Stage).unwrap_err(), Refused::Same);
    assert_eq!((repo.index(), repo.records()), (index, 0));
    repo.write("a.txt", "one\ntwo\nLOCAL\n");
    let staged = repo.done("a.txt", None, Action::Stage);
    assert_eq!(repo.git(&["show", ":a.txt"]), "one\ntwo\n");
    repo.undo(&staged).unwrap();
    assert_eq!(repo.git(&["show", ":a.txt"]), "one\n");
}

#[test]
fn an_action_counts_even_if_the_diff_cannot_be_read_after_it() {
    let mut repo = Repo::new(&[("a.txt", "one\n")]);
    repo.git(&["branch", "side"]);
    repo.scope.base = "side".into();
    repo.write("a.txt", "two\n");
    let model = repo.model();
    repo.git(&["branch", "-D", "side"]);
    let discarded = repo.act(&model, "a.txt", None, Action::Discard).unwrap();
    assert!(repo.read_model().is_none());
    assert_eq!(repo.read("a.txt"), "one\n");
    repo.undo(&discarded).unwrap();
    assert_eq!(repo.read("a.txt"), "two\n");

    let receipt = |text: &str| receipt(Ok(text.into()), discarded.request(), "record".into()).map(|_| ());
    assert_eq!(receipt("ok\n-\t-\t-\n100644 1\t-\t100644 1\nend\n"), Ok(()));
    assert_eq!(receipt("ok\n-\t-\t-\n100644 1\t-\t1006"), Err(Refused::Unconfirmed), "cut short");
}

#[test]
fn a_file_and_a_folder_of_one_name_do_not_push_each_other_out() {
    let repo = Repo::new(&[("dir/file", "one\n")]);
    repo.write("x", "text\n");
    repo.git(&["add", "x"]);
    let model = repo.model();
    fs::remove_file(repo.path("x")).unwrap();
    repo.write("x/first", "text\n");
    repo.write("x/second", "unique\n");
    repo.git(&["add", "-A", "x"]);
    fs::remove_dir_all(repo.path("x")).unwrap();
    repo.write("x", "text\n");
    let index = repo.index();
    assert_eq!(repo.act(&model, "x", None, Action::Unstage).unwrap_err(), Refused::Stale);
    assert_eq!(repo.index(), index);

    // HEAD has a folder where the file is now.
    let repo = Repo::new(&[("dir/file", "one\n")]);
    fs::remove_dir_all(repo.path("dir")).unwrap();
    let staged = repo.done("dir/file", None, Action::Stage);
    repo.write("dir", "a file now\n");
    let folder = repo.done("dir", None, Action::Stage);
    repo.undo(&folder).unwrap();
    fs::remove_file(repo.path("dir")).unwrap();
    repo.write("dir", "a file now\n");
    repo.git(&["add", "dir"]);
    fs::remove_file(repo.path("dir")).unwrap();
    let index = repo.index();
    assert_eq!(repo.undo(&staged).unwrap_err(), Refused::Stale);
    assert_eq!(repo.index(), index);
}

#[test]
fn an_undo_that_fails_in_part_changes_no_part_of_the_index() {
    let repo = Repo::new(&[("old.txt", &numbered(&[]))]);
    repo.write("later.txt", "later\n");
    repo.git(&["add", "-N", "later.txt"]);
    let staged = repo.done("later.txt", None, Action::Stage);
    fs::remove_file(repo.path("later.txt")).unwrap();
    let index = repo.index();
    assert_eq!(repo.undo(&staged).unwrap_err(), Refused::Failed, "Git needs the file to intend to add it");
    assert_eq!((repo.index(), repo.git(&["show", ":later.txt"])), (index, "later\n".into()));

    // Both names of a rename, of which the text of one is gone.
    repo.git(&["mv", "old.txt", "new.txt"]);
    let unstaged = repo.done("new.txt", None, Action::Unstage);
    let index = repo.index();
    let record = repo.path(".git/easl").join(&unstaged.record);
    fs::write(record.join("index"), "damaged").unwrap();
    assert_eq!(repo.undo(&unstaged).unwrap_err(), Refused::Stale);
    assert_eq!(repo.index(), index);
}

#[test]
fn an_undo_has_its_bytes_after_git_cleans_up() {
    let repo = Repo::new(&[("a.txt", "one\n")]);
    repo.write("new.txt", "mine\n");
    let removed = repo.done("new.txt", None, Action::Discard);
    repo.write("a.txt", "only ever staged\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "two\n");
    let unstaged = repo.done("a.txt", None, Action::Unstage);
    repo.git(&["gc", "-q", "--prune=now"]);
    repo.undo(&unstaged).unwrap();
    assert_eq!(repo.git(&["show", ":a.txt"]), "only ever staged\n");
    repo.undo(&removed).unwrap();
    assert_eq!(repo.read("new.txt"), "mine\n");
}

#[test]
fn an_undo_does_not_follow_another_worktree_to_the_same_place() {
    let main = Repo::new(&[("a.txt", "base\n")]);
    let trees = tempfile::tempdir().unwrap();
    let at = |name: &str| trees.path().join(name);
    for name in ["one", "two"] {
        main.git(&["worktree", "add", "-q", "-b", name, at(name).to_str().unwrap()]);
    }
    let scope = Scope { root: at("one").to_str().unwrap().into(), ..main.scope.clone() };
    let one = Repo { dir: main.dir, scope };
    fs::write(at("one").join("a.txt"), "private\n").unwrap();
    let discarded = one.done("a.txt", None, Action::Discard);
    fs::rename(at("one"), at("parked")).unwrap();
    fs::rename(at("two"), at("one")).unwrap();
    assert_eq!(one.undo(&discarded).unwrap_err(), Refused::Stale);
    assert_eq!(fs::read_to_string(at("one").join("a.txt")).unwrap(), "base\n");
    fs::rename(at("one"), at("two")).unwrap();
    fs::rename(at("parked"), at("one")).unwrap();
    one.undo(&discarded).unwrap();
    assert_eq!(fs::read_to_string(at("one").join("a.txt")).unwrap(), "private\n");
}

#[test]
fn names_that_end_in_a_line_break_are_not_cut() {
    let repo = Repo::new(&[("a.txt", "one\n")]);
    symlink("name", repo.path("link")).unwrap();
    let model = repo.model();
    fs::remove_file(repo.path("link")).unwrap();
    symlink("name\n", repo.path("link")).unwrap();
    assert_eq!(repo.act(&model, "link", None, Action::Discard).unwrap_err(), Refused::Stale);
    let discarded = repo.done("link", None, Action::Discard);
    repo.undo(&discarded).unwrap();
    assert_eq!(fs::read_link(repo.path("link")).unwrap(), PathBuf::from("name\n"));

    let both = tempfile::tempdir().unwrap();
    for name in ["r", "r\n"] {
        let copied = Command::new("cp").arg("-R").arg(repo.dir.path()).arg(both.path().join(name)).status().unwrap();
        assert!(copied.success());
        fs::write(both.path().join(name).join("a.txt"), "two\n").unwrap();
    }
    let scope = |name: &str| Scope { root: both.path().join(name).to_str().unwrap().into(), ..repo.scope.clone() };
    let request = Repo { dir: tempfile::tempdir().unwrap(), scope: scope("r") }.model().request(0, None, None, Action::Discard);
    let odd = Repo { dir: tempfile::tempdir().unwrap(), scope: scope("r\n") };
    assert!(odd.read_model().is_none(), "no actions there");
    assert_eq!(odd.run(request.unwrap()).unwrap_err(), Refused::Failed);
    assert_eq!(fs::read_to_string(both.path().join("r/a.txt")).unwrap(), "two\n");
}

#[test]
fn an_undo_leaves_an_entry_that_the_checkout_now_skips() {
    let repo = Repo::new(&[("a.txt", "one\n")]);
    repo.write("a.txt", "two\n");
    let staged = repo.done("a.txt", None, Action::Stage);
    repo.git(&["update-index", "--skip-worktree", "a.txt"]);
    let index = repo.index();
    assert!(index.starts_with("S "));
    assert_eq!(repo.undo(&staged).unwrap_err(), Refused::Stale);
    assert_eq!(repo.index(), index);
}

#[test]
fn an_edit_as_old_as_the_index_still_shows_after_another_file_is_staged() {
    let repo = Repo::new(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    repo.git(&["config", "core.trustctime", "false"]);
    let time = fs::metadata(repo.path("b.txt")).unwrap().modified().unwrap();
    repo.write("a.txt", "a longer line\n");
    repo.write("b.txt", "two\n");
    for path in ["b.txt", ".git/index"] {
        fs::File::options().append(true).open(repo.path(path)).unwrap().set_modified(time).unwrap();
    }
    repo.done("a.txt", None, Action::Stage);
    assert_eq!(repo.status(), "M  a.txt\n M b.txt\n");
}

#[test]
fn links_are_changed_themselves_and_never_followed() {
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("target.txt");
    fs::write(&target, "outside\n").unwrap();
    let repo = Repo::new(&[("dir/a.txt", "one\n"), ("kept.txt", "kept\n")]);
    symlink(&target, repo.path("link.txt")).unwrap();
    let gone = repo.done("link.txt", None, Action::Discard);
    assert!(fs::symlink_metadata(repo.path("link.txt")).is_err());
    repo.undo(&gone).unwrap();
    assert_eq!(fs::read_link(repo.path("link.txt")).unwrap(), target);

    // A link to a folder where a file was: git shows it as two files, and an undo does not go through it.
    repo.write("kept.txt", "edited\n");
    let edited = repo.done("kept.txt", None, Action::Discard);
    fs::remove_file(repo.path("kept.txt")).unwrap();
    symlink(outside.path(), repo.path("kept.txt")).unwrap();
    let model = repo.model();
    for (at, _) in model.files.iter().enumerate().filter(|(_, file)| file.path() == "kept.txt") {
        assert!(!model.offers(at, None, Action::Discard));
    }
    assert_eq!(repo.undo(&edited).unwrap_err(), Refused::Stale);
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);

    // A tracked file's folder became a link out of the repository since the tile read it.
    repo.write("dir/a.txt", "two\n");
    let model = repo.model();
    fs::write(outside.path().join("a.txt"), "two\n").unwrap();
    fs::remove_dir_all(repo.path("dir")).unwrap();
    symlink(outside.path(), repo.path("dir")).unwrap();
    for action in [Action::Stage, Action::Discard] {
        assert_eq!(repo.act(&model, "dir/a.txt", Some(0), action).unwrap_err(), Refused::Outside);
    }
    assert_eq!(fs::read_to_string(outside.path().join("a.txt")).unwrap(), "two\n");
    assert_eq!(fs::read_to_string(&target).unwrap(), "outside\n");

    let escape = Swap { path: "../escape".into(), ..repo.done("link.txt", None, Action::Discard) };
    assert_eq!(repo.undo(&escape).unwrap_err(), Refused::Outside);
}

#[test]
fn commits_offer_nothing_and_a_discard_against_them_stops_at_head() {
    let mut repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    repo.git(&["checkout", "-q", "-b", "topic"]);
    repo.write("a.txt", &numbered(&[(5, "committed"), (30, "committed too")]));
    repo.commit("topic");
    repo.write("a.txt", &numbered(&[(5, "committed"), (30, "edited"), (55, "new")]));
    repo.scope.base = "merge-base".into();
    let model = repo.model();
    assert_eq!(model.files[0].status, [Status::Committed, Status::Unstaged, Status::Unstaged]);
    for action in [Action::Stage, Action::Unstage, Action::Discard] {
        assert!(!model.offers(0, Some(0), action));
    }
    repo.done("a.txt", Some(2), Action::Stage);
    assert_eq!(repo.statuses("a.txt"), [Status::Committed, Status::Unstaged, Status::Staged]);
    repo.done("a.txt", Some(1), Action::Discard);
    assert_eq!(repo.read("a.txt"), numbered(&[(5, "committed"), (30, "committed too"), (55, "new")]));
    assert_eq!(repo.statuses("a.txt"), [Status::Committed, Status::Committed, Status::Staged]);
}

#[test]
fn a_conflict_a_filter_and_a_locked_index_are_refused() {
    let repo = Repo::new(&[(".gitattributes", "*.filtered filter=upper\n"), ("a.txt", "base\n"), ("b.filtered", "x\n")]);
    repo.git(&["config", "filter.upper.clean", "touch ran; tr a-z A-Z"]);
    repo.write("b.filtered", "y\n");
    let model = repo.model();
    assert!(!repo.path("ran").exists(), "reading a diff runs no filter");
    assert_eq!(repo.act(&model, "b.filtered", Some(0), Action::Stage).unwrap_err(), Refused::Converted);
    // With it, Git may find the file changed again right after a checkout, and refuse the merge.
    repo.git(&["config", "--unset", "filter.upper.clean"]);

    repo.write("a.txt", "edited\n");
    let model = repo.model();
    let lock = repo.path(".git/index.lock");
    fs::write(&lock, "").unwrap();
    assert_eq!(repo.act(&model, "a.txt", Some(0), Action::Stage).unwrap_err(), Refused::Locked);
    let reader = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        fs::remove_file(lock).unwrap();
    });
    repo.act(&model, "a.txt", Some(0), Action::Stage).expect("it waits for one that only reads");
    reader.join().unwrap();

    repo.commit("ours");
    repo.git(&["checkout", "-q", "-b", "other", "HEAD~1"]);
    repo.write("a.txt", "theirs\n");
    repo.commit("theirs");
    let merge = ["-c", "user.name=Test", "-c", "user.email=test@example.com", "merge", "-q", "main"];
    Command::new("git").current_dir(repo.dir.path()).args(merge).output().unwrap();
    assert!(repo.status().contains("UU a.txt"), "the merge conflicts");
    let model = repo.model();
    let conflict = model.files.iter().position(|file| file.path() == "a.txt").unwrap();
    for action in [Action::Stage, Action::Unstage, Action::Discard] {
        assert!(!model.offers(conflict, None, action));
    }
}

#[test]
fn a_file_taken_out_of_the_index_but_kept_can_go_back_in() {
    let repo = Repo::new(&[("a.txt", "one\n")]);
    repo.git(&["rm", "-q", "--cached", "a.txt"]);
    repo.write("a.txt", "two\n");
    let model = repo.model();
    assert_eq!(model.files.iter().map(File::path).collect::<Vec<_>>(), ["a.txt", "a.txt"], "deleted, and untracked");
    for (file, action) in [(0, Action::Unstage), (1, Action::Stage)] {
        assert!(!model.offers(file, None, Action::Discard));
        assert!(model.offers(file, None, action));
        let swap = repo.run(model.request(file, None, None, action).unwrap()).unwrap();
        assert_eq!(repo.status(), if file == 0 { " M a.txt\n" } else { "M  a.txt\n" });
        repo.undo(&swap).unwrap();
        assert_eq!(repo.status(), "D  a.txt\n?? a.txt\n");
    }
}

#[test]
fn a_file_git_only_intends_to_add_stages_and_goes_back() {
    let repo = Repo::new(&[("a.txt", "one\n")]);
    repo.write("later.txt", "later\n");
    repo.git(&["add", "-N", "later.txt"]);
    let staged = repo.done("later.txt", Some(0), Action::Stage);
    assert_eq!(repo.status(), "A  later.txt\n");
    repo.undo(&staged).unwrap();
    assert_eq!(repo.status(), " A later.txt\n");
}

/// What the tile shows of `repo`.
fn shown(repo: &Repo, comparison: &Comparison) -> Diff {
    Diff::new(&repo.model(), comparison, repo.dir.path().to_str().unwrap())
}

#[test]
fn a_diff_shows_each_kind_of_file_with_its_lines_and_their_numbers() {
    let old = "fn a() {\n    one();\n}\n";
    let repo = Repo::new(&[("a.rs", old), ("gone.txt", "bye\n"), ("before.txt", &numbered(&[])), ("run.sh", "x\n"), ("logo.png", "a\0b")]);
    repo.write("a.rs", "fn a() {\n    two();\n}\n// end");
    fs::remove_file(repo.path("gone.txt")).unwrap();
    repo.git(&["mv", "before.txt", "dir after.txt"]);
    fs::set_permissions(repo.path("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    repo.write("logo.png", "a\0c");
    repo.write("new\tfile.txt", "");
    let diff = shown(&repo, &Comparison { base: "HEAD".into(), ..Comparison::default() });
    let files: Vec<_> = diff.files.iter().map(|file| (file.name.as_str(), file.letter.0, file.added, file.removed, file.notice)).collect();
    assert_eq!(files, [
        ("a.rs", "M", 2, 1, None),
        ("before.txt → dir after.txt", "R", 0, 0, Some("Renamed without changes")),
        ("gone.txt", "D", 0, 1, None),
        ("logo.png", "M", 0, 0, Some("Binary, or over 1 MiB")),
        ("run.sh", "M", 0, 0, Some("Now executable")),
        ("new\u{fffd}file.txt", "A", 0, 0, Some("Empty file")),
    ]);
    assert_eq!((diff.title.as_str(), diff.added, diff.removed), ("Uncommitted changes", 2, 2));
    let hunk = &diff.files[0].hunks[0];
    let lines: Vec<_> = hunk.lines.iter().map(|line| (char::from(line.mark), line.old, line.new, line.text.as_str(), line.bare)).collect();
    assert_eq!((hunk.label.as_str(), lines), ("Lines 1–4", vec![
        (' ', 1, 1, "fn a() {", false),
        ('-', 2, 0, "    one();", false),
        ('+', 0, 2, "    two();", false),
        (' ', 3, 3, "}", false),
        ('+', 0, 4, "// end", true),
    ]));
    assert_eq!(diff.files[2].hunks[0].label, "Removed line 1");
}

/// The cases of easl.app, whose hunks are cut the same.
#[test]
fn a_mention_names_the_lines_of_a_hunk_on_the_side_they_are_on() {
    let repo = Repo::new(&[("app.txt", &numbered(&[])), ("gone.txt", "line 1\nline 2\nline 3\n"), ("old.txt", &numbered(&[]))]);
    repo.write("app.txt", &numbered(&[(3, "line 3 changed"), (20, "line 20\ninserted after 20")]));
    fs::remove_file(repo.path("gone.txt")).unwrap();
    repo.git(&["mv", "old.txt", "renamed.txt"]);
    repo.write("renamed.txt", &numbered(&[(1, "one")]));
    let head = Comparison { base: "HEAD".into(), ..Comparison::default() };
    let tile = Scene::from_snapshot(serde_json::from_str(&json!({"board": "brd_a", "root": "/r", "revision": 1, "objects": [
        {"id": "obj_a", "type": "changes", "z": 1, "rev": 1, "frame": {"x": 0, "y": 0, "w": 6, "h": 4}, "props": {"base": "HEAD"}},
    ]}).to_string()).unwrap()).objects.remove(0);
    let (model, diff, commit) = (repo.model(), shown(&repo, &head), repo.git(&["rev-parse", "HEAD"]));
    let mention = |file: usize, hunk: usize, lines| Mention::change(&tile, &model, &diff.files[file], &diff.files[file].hunks[hunk], lines);
    // The first hunk of app.txt: lines 1 and 2, line 3 as it was and as it is, and lines 4 to 6.
    for (file, hunk, lines, path, side, [start, end], detail, label) in [
        (0, 0, None, "app.txt", "new", [3, 3], "whole hunk +1 \u{2212}1 · unstaged", "app.txt:3"),
        (0, 0, Some(2..4), "app.txt", "new", [3, 3], "changed lines · unstaged hunk", "app.txt:3"),
        (0, 0, Some(2..3), "app.txt", "old", [3, 3], "removed line · unstaged hunk", "app.txt:3 (old)"),
        (0, 0, Some(3..4), "app.txt", "new", [3, 3], "added line · unstaged hunk", "app.txt:3"),
        (0, 0, Some(0..6), "app.txt", "new", [1, 5], "changed lines · unstaged hunk", "app.txt:1-5"),
        (0, 1, Some(0..1), "app.txt", "new", [18, 18], "context line · unstaged hunk", "app.txt:18"),
        (1, 0, None, "gone.txt", "old", [1, 3], "whole hunk +0 \u{2212}3 · unstaged", "gone.txt:1-3 (old)"),
        (2, 0, Some(0..1), "old.txt", "old", [1, 1], "removed line · unstaged hunk", "old.txt:1 (old)"),
    ] {
        let mention = mention(file, hunk, lines);
        assert_eq!(mention.target, json!({
            "kind": "code", "object": "obj_a", "path": path, "side": side, "commit": commit.trim(), "diff": detail,
            "lines": {"start": start, "end": end},
        }));
        assert_eq!(mention.label, label);
    }
}

#[test]
fn a_viewed_file_is_no_longer_once_its_diff_changes() {
    let repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    let head = Comparison { base: "HEAD".into(), ..Comparison::default() };
    let print = || shown(&repo, &head).files[0].print.clone();
    repo.write("a.txt", &numbered(&[(5, "five")]));
    let first = print();
    repo.git(&["add", "a.txt"]);
    assert_eq!(print(), first, "it shows the same");
    repo.write("a.txt", &numbered(&[(5, "FIVE")]));
    assert_ne!(print(), first);
}

#[test]
fn a_branch_is_read_in_its_own_worktree_or_else_from_its_commits() {
    let mut repo = Repo::new(&[("a.txt", "one\n")]);
    let trees = tempfile::tempdir().unwrap();
    let at = trees.path().join("topic");
    repo.git(&["worktree", "add", "-q", "-b", "topic", at.to_str().unwrap()]);
    fs::write(at.join("a.txt"), "two\n").unwrap();
    let topic = Comparison { base: "merge-base".into(), git_ref: "topic".into(), ..Comparison::default() };
    repo.scope = Scope::new(repo.dir.path().to_str().unwrap(), &topic);
    let model = repo.model();
    assert!(model.offers(0, Some(0), Action::Stage));
    assert_eq!(model.top, at.canonicalize().unwrap().to_str().unwrap());
    assert_eq!(shown(&repo, &topic).title, "topic vs main");
    let commit = Command::new("git").current_dir(&at)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qam", "two"]).status().unwrap();
    assert!(commit.success());
    repo.git(&["worktree", "remove", at.to_str().unwrap()]);
    let model = repo.model();
    assert_eq!(model.files.len(), 1);
    assert!([Action::Stage, Action::Unstage, Action::Discard].iter().all(|&action| !model.offers(0, None, action)));
    let ends = model.commits.clone().unwrap();
    assert_eq!(shown(&repo, &topic).title, format!("topic vs main · {}..{}", ends[0], ends[1]));
}

#[test]
fn a_look_tells_every_change_that_a_tile_shows() {
    let repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    let look = || smol::block_on(look(&CodeHost::of(&Link::Socket("/unused".into())).unwrap(), &repo.scope)).unwrap();
    let mut seen = vec![look()];
    assert_eq!(repo.model().looked, seen[0]);
    let mut changed = |what: &str| {
        let now = look();
        assert!(!seen.contains(&now), "{what}");
        assert_eq!(look(), now, "nothing changed since");
        seen.push(now);
    };
    repo.write("a.txt", &numbered(&[(5, "five")]));
    changed("an edit");
    repo.git(&["add", "a.txt"]);
    changed("a stage");
    repo.write("a.txt", &numbered(&[(5, "FIVE")]));
    changed("another edit of as many bytes");
    repo.write("new.txt", "new\n");
    changed("a new file");
    repo.commit("all");
    changed("a commit");
    fs::remove_file(repo.path("new.txt")).unwrap();
    changed("a file that is gone");
}

#[test]
fn a_title_says_what_is_compared() {
    let mut repo = Repo::new(&[("a.txt", "one\n")]);
    let folder = repo.dir.path().file_name().unwrap().to_str().unwrap().to_owned();
    let title = |repo: &mut Repo, base: &str, git_ref: &str, root: &str| {
        let comparison = Comparison { base: base.into(), git_ref: git_ref.into(), root: root.into(), ..Comparison::default() };
        repo.scope = Scope::new(repo.dir.path().to_str().unwrap(), &comparison);
        shown(repo, &comparison).title
    };
    assert_eq!(title(&mut repo, "HEAD", "", ""), "Uncommitted changes");
    assert_eq!(title(&mut repo, "merge-base", "", ""), "Uncommitted changes", "main adds nothing to itself");
    assert_eq!(title(&mut repo, "HEAD", "", "."), format!("{folder} · main · Uncommitted changes"));
    repo.git(&["checkout", "-q", "-b", "topic"]);
    assert_eq!(title(&mut repo, "merge-base", "", ""), "topic vs main");
    assert_eq!(title(&mut repo, "main", "", "."), format!("{folder} · topic vs main"));
    assert_eq!(title(&mut repo, "HEAD", "topic", ""), "topic · Uncommitted changes");
}
