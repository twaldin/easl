use super::*;
use easl_desktop::Link;
use std::{fs, os::unix::fs::{PermissionsExt, symlink}, path::PathBuf, process::Command};

struct Repo {
    dir: tempfile::TempDir,
    scope: Scope,
}

fn numbered(edits: &[(usize, &str)]) -> String {
    (1..=60).map(|n| {
        let line = edits.iter().find(|(at, _)| *at == n).map_or_else(|| format!("line {n}"), |(_, text)| (*text).to_owned());
        line + "\n"
    }).collect()
}

impl Repo {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let comparison = Comparison { base: "HEAD".into(), ..Comparison::default() };
        let repo = Self { scope: Scope::new(dir.path().to_str().unwrap(), &comparison, ""), dir };
        repo.git(&["init", "-q", "-b", "main"]);
        for (path, text) in files {
            repo.write(path, text);
        }
        repo.commit("base");
        repo
    }

    fn path(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    fn write(&self, path: &str, text: &str) {
        fs::create_dir_all(self.path(path).parent().unwrap()).unwrap();
        fs::write(self.path(path), text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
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

    fn status(&self) -> String {
        self.git(&["status", "--porcelain", "-uall"])
    }

    fn run(&self, request: Option<Request>) -> Reply {
        let host = CodeHost::of(&Link::Socket("/unused".into())).unwrap();
        smol::block_on(run(&host, &self.scope, request))
    }

    fn model(&self) -> Model {
        self.run(None).model.expect("git reads the diff")
    }

    fn act(&self, model: &Model, path: &str, hunk: Option<usize>, action: Action) -> Result<Swap, Refused> {
        let file = model.files.iter().position(|file| file.path() == path).unwrap_or_else(|| panic!("no {path}"));
        assert!(model.offers(file, hunk, action, usize::MAX), "{action:?} is not offered on {path} {hunk:?}");
        self.run(Some(model.request(file, hunk, action).expect("the hunk is one patch"))).done
            .map(|swap| swap.expect("what it replaced"))
    }

    fn done(&self, path: &str, hunk: Option<usize>, action: Action) -> Swap {
        self.act(&self.model(), path, hunk, action).unwrap()
    }

    fn undo(&self, swap: &Swap) -> Result<Swap, Refused> {
        self.run(Some(swap.request())).done.map(|swap| swap.expect("what it replaced"))
    }

    fn statuses(&self, path: &str) -> Vec<Status> {
        self.model().files.into_iter().find(|file| file.path() == path).unwrap().status
    }
}

const THREE: [(usize, &str); 3] = [(5, "five"), (30, "thirty\nand more"), (55, "fifty-five")];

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

#[test]
fn a_hunk_staged_and_edited_again_is_partly_staged() {
    let repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    repo.write("a.txt", &numbered(&[(30, "thirty")]));
    repo.done("a.txt", Some(0), Action::Stage);
    repo.write("a.txt", &numbered(&[(30, "thirty"), (32, "thirty-two")]));
    let model = repo.model();
    assert_eq!(model.files[0].status, [Status::Partial]);
    assert!(model.offers(0, Some(0), Action::Unstage, usize::MAX));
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

    let untracked = repo.done("new/folder/file.txt", Some(0), Action::Discard);
    assert!(!repo.path("new").exists(), "the folders it leaves empty go too");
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
fn line_endings_that_git_converts_still_match_what_the_tile_shows() {
    let repo = Repo::new(&[(".gitattributes", "*.txt text eol=crlf\n"), ("a.txt", "one\r\ntwo\r\nthree\r\n")]);
    repo.write("a.txt", "one\r\nTWO\r\nthree\r\n");
    repo.write("new.txt", "new\r\n");
    let discarded = repo.done("a.txt", Some(0), Action::Discard);
    assert_eq!(repo.read("a.txt"), "one\r\ntwo\r\nthree\r\n");
    repo.undo(&discarded).unwrap();
    assert_eq!(repo.read("a.txt"), "one\r\nTWO\r\nthree\r\n");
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
    let names = ["it's $(touch pwned) \"x\" & y.txt", "-rf", "tab\there.txt", "naïve ü.txt", "*.txt", "back\\slash"];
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
fn an_undo_takes_back_its_own_lines_after_another_edit_and_never_forces() {
    let repo = Repo::new(&[("a.txt", &numbered(&[]))]);
    repo.write("a.txt", &numbered(&THREE));
    let discarded = repo.done("a.txt", Some(0), Action::Discard);
    repo.write("a.txt", &numbered(&[THREE[1], THREE[2], (45, "an agent's")]));
    repo.undo(&discarded).unwrap();
    assert_eq!(repo.read("a.txt"), numbered(&[THREE[0], THREE[1], THREE[2], (45, "an agent's")]));

    let discarded = repo.done("a.txt", Some(0), Action::Discard);
    let conflict = numbered(&[(5, "another five")]);
    repo.write("a.txt", &conflict);
    assert_eq!(repo.undo(&discarded).unwrap_err(), Refused::Stale);
    assert_eq!(repo.read("a.txt"), conflict);

    repo.write("new.txt", "mine\n");
    let removed = repo.done("new.txt", None, Action::Discard);
    repo.write("new.txt", "somebody's\n");
    assert_eq!(repo.undo(&removed).unwrap_err(), Refused::Stale);
    assert_eq!(repo.read("new.txt"), "somebody's\n");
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

    // An undo over a link to a folder replaces the link: nothing lands in the folder.
    let blob = repo.git(&["rev-parse", "HEAD:kept.txt"]);
    fs::remove_file(repo.path("kept.txt")).unwrap();
    symlink(outside.path(), repo.path("kept.txt")).unwrap();
    let model = repo.model();
    for (at, file) in model.files.iter().enumerate().filter(|(_, file)| file.path() == "kept.txt") {
        assert!(file.sides.is_none() && !model.offers(at, None, Action::Discard, usize::MAX), "git shows it as two files");
    }
    repo.git(&["add", "kept.txt"]);
    let there = repo.git(&["rev-parse", ":kept.txt"]);
    let there = there.trim();
    let undo = Request {
        op: "tree", how: "file", path: "kept.txt".into(), old: String::new(),
        states: [format!("120000 {there}"), format!("100644 {}", blob.trim()), "-".into(), "-".into()], patch: Vec::new(),
    };
    repo.run(Some(undo)).done.unwrap();
    assert_eq!(repo.read("kept.txt"), "kept\n");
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

    let request = Request {
        op: "tree", how: "file", path: "../escape".into(), old: String::new(),
        states: ["-", "-", "-", "-"].map(str::to_owned), patch: Vec::new(),
    };
    assert_eq!(repo.run(Some(request)).done.unwrap_err(), Refused::Outside);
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
        assert!(!model.offers(0, Some(0), action, usize::MAX));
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
    assert_eq!(repo.act(&model, "b.filtered", Some(0), Action::Stage).unwrap_err(), Refused::Filtered);

    repo.write("a.txt", "edited\n");
    let model = repo.model();
    fs::write(repo.path(".git/index.lock"), "").unwrap();
    assert_eq!(repo.act(&model, "a.txt", Some(0), Action::Stage).unwrap_err(), Refused::Locked);
    fs::remove_file(repo.path(".git/index.lock")).unwrap();

    repo.commit("ours");
    repo.git(&["checkout", "-q", "-b", "other", "HEAD~1"]);
    repo.write("a.txt", "theirs\n");
    repo.commit("theirs");
    let merged = Command::new("git").current_dir(repo.dir.path()).args(["merge", "-q", "main"]).output().unwrap();
    assert!(!merged.status.success(), "the merge conflicts");
    let model = repo.model();
    let conflict = model.files.iter().position(|file| file.path() == "a.txt").unwrap();
    for action in [Action::Stage, Action::Unstage, Action::Discard] {
        assert!(!model.offers(conflict, None, action, usize::MAX));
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
        assert!(!model.offers(file, None, Action::Discard, usize::MAX));
        assert!(model.offers(file, None, action, usize::MAX));
        let swap = repo.run(model.request(file, None, action)).done.unwrap().unwrap();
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

#[test]
fn the_host_shortens_hashes_and_long_rows_that_still_match() {
    let blob = "1c99002b20b3c0e11a95c8423601a38fff9b3675";
    let whole = format!("index {blob}..{blob} 100644");
    assert!(same_row(whole.as_bytes(), "index 1c99002..1c99002 100644"));
    assert!(!same_row(whole.as_bytes(), "index 1c99002..2c99002 100644"));
    assert!(!same_row(whole.as_bytes(), "index 1c99002..1c99002 100755"));
    assert!(same_row(b"+\tx\r", "+    x"));
    assert!(!same_row(b"+\tx", "+    y"));
    assert!(!same_row(b"-x", "+x"));
    let long = format!("+{}", "é".repeat(2000));
    assert!(same_row(long.as_bytes(), &format!("+{}", "é".repeat(COLUMNS - 1))));
    assert!(!same_row(long.as_bytes(), "+é"));
}
