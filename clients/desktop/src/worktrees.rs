//! A repository has one board for all its worktrees: tiles name files of several of them, and a mention goes to
//! the agent that works where the mentioned thing is.

use super::Viewer;
use super::code_tiles::CodeTiles;
use super::content_links::resolved;
use super::mentions::Mention;
use easl_desktop::{BoardObject, Kind, Link, Scene};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The top folder of the Git checkout that `path` is in, also when the file itself is gone.
fn top(path: &str) -> Option<&Path> {
    Path::new(path).ancestors().find(|dir| dir.join(".git").exists())
}

fn checkout(path: &str) -> Option<PathBuf> {
    fs::canonicalize(top(path)?).ok()
}

/// What a tile calls the file at the whole `path`: its path in the board's folder `root`, or in its checkout with
/// that one's name before it.
fn file_title<'a>(path: &'a str, root: &str, local: bool) -> &'a str {
    let whole = Path::new(path);
    whole.strip_prefix(root).ok()
        .or_else(|| whole.strip_prefix(top(path).filter(|_| local)?.parent()?).ok())
        .and_then(Path::to_str).filter(|name| !name.is_empty()).unwrap_or(path)
}

/// The titles of the files that tiles of the board have by their whole paths.
#[derive(Default)]
pub(super) struct FileTitles {
    root: String,
    of: HashMap<String, String>,
}

impl FileTitles {
    /// `local`: the files are on this computer.
    pub(super) fn install(&mut self, scene: &Scene, local: bool) {
        if self.root != scene.root {
            *self = Self { root: scene.root.clone(), of: HashMap::new() };
        }
        for tile in scene.on_board().filter(|tile| matches!(tile.kind, Kind::Code | Kind::Image | Kind::Video)) {
            let path = tile.title();
            if path.starts_with('/') && !self.of.contains_key(path) {
                self.of.insert(path.to_owned(), file_title(path, &scene.root, local).to_owned());
            }
        }
    }

    /// What the tile of `object` calls the file that it shows, unless that is just its title.
    pub(super) fn title<'a>(&'a self, code: &'a CodeTiles, object: &'a BoardObject) -> Option<&'a str> {
        let followed = code.follow_title(object);
        self.of.get(followed.unwrap_or(object.title())).map(String::as_str).or(followed)
    }
}

/// The file that `mention` is about, or the folder whose files its tile shows.
fn place(scene: &Scene, mention: &Mention) -> Option<String> {
    let tile = scene.object(mention.tile())?;
    let root = resolved(tile.file_root.as_deref().unwrap_or_default(), &scene.root);
    Some(match (&tile.kind, mention.target["path"].as_str()) {
        (Kind::Changes | Kind::Note, _) => root.into_owned(),
        (_, Some(path)) => resolved(path, &scene.root).into_owned(),
        (Kind::Code, None) => resolved(tile.own_title()?, &root).into_owned(),
        (Kind::Image | Kind::Video, None) => resolved(tile.media_path.as_deref()?, &scene.root).into_owned(),
        _ => return None,
    })
}

/// The only agent that works in the checkout of what `mention` is about, unless `target` works there too.
/// `at` is where a terminal's shell is now, if that is known.
fn agent_there<'a>(scene: &'a Scene, mention: &Mention, target: Option<&str>, at: impl Fn(&str) -> Option<String>) -> Option<&'a str> {
    let there = checkout(&place(scene, mention)?)?;
    let works_there = |terminal: &BoardObject| terminal.terminal_host.is_none() && {
        let now = at(&terminal.id);
        let folder = now.as_deref().or(terminal.terminal_cwd()).unwrap_or_default();
        checkout(&resolved(folder, &scene.root)).as_ref() == Some(&there)
    };
    if target.and_then(|id| scene.terminal(id)).is_some_and(works_there) {
        return None;
    }
    let mut agents = scene.drawn_terminals().filter(|terminal| terminal.runs_agent() && works_there(terminal));
    let agent = agents.next()?;
    agents.next().is_none().then_some(agent.id.as_str())
}

impl Viewer {
    /// The agent that the prompt goes to for `mention`, if that is not the one it goes to now.
    pub(super) fn agent_for(&self, mention: &Mention) -> Option<String> {
        let scene = self.scene.as_ref()?;
        // The files of a board on another computer are there.
        (!matches!(self.board_tabs.active_key()?.link(), Link::Relay(_))).then_some(())?;
        let at = |id: &str| self.terminals.session(id)?.snapshot().cwd.as_deref().map(str::to_owned);
        agent_there(scene, mention, self.composer.mention_target(scene, None, None), at).map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_tile_names_its_file_from_the_boards_folder_or_from_its_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path).to_str().unwrap().to_owned();
        fs::create_dir_all(at("shop/.git")).unwrap();
        fs::create_dir_all(at("shop-fees/src")).unwrap();
        fs::write(at("shop-fees/.git"), "gitdir: elsewhere").unwrap();
        let root = at("shop");
        assert_eq!(file_title(&at("shop/src/main.rs"), &root, true), "src/main.rs");
        assert_eq!(file_title(&at("shop-fees/src/gone.rs"), &root, true), "shop-fees/src/gone.rs");
        let loose = at("notes.txt");
        assert_eq!(file_title(&loose, &root, true), loose, "in no checkout");
        let there = at("shop-fees/src/main.rs");
        assert_eq!(file_title(&there, &root, false), there, "on another computer");
    }

    /// Windows has no boards of its own, and the paths of others are not on it.
    #[cfg(unix)]
    #[test]
    fn a_mention_goes_to_the_only_agent_in_its_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let [shop, fees] = ["shop", "shop-fees"].map(|name| dir.path().join(name).to_str().unwrap().to_owned());
        fs::create_dir_all(format!("{shop}/.git")).unwrap();
        fs::create_dir_all(format!("{shop}/src")).unwrap();
        fs::create_dir_all(&fees).unwrap();
        fs::write(format!("{fees}/.git"), "gitdir: elsewhere").unwrap();
        let object = |id: &str, kind: &str, props: serde_json::Value| json!({
            "id": id, "type": kind, "rev": 1, "z": 0, "frame": {"x": 0, "y": 0, "w": 9, "h": 9}, "props": props,
        });
        let agent = |id: &str, cwd: Option<&str>| {
            let mut props = json!({"agent": {"kind": "omp"}, "lifecycle": {"state": "idle"}});
            if let Some(cwd) = cwd {
                props["cwd"] = json!(cwd);
            }
            object(id, "terminal", props)
        };
        let scene = |more: Vec<serde_json::Value>| {
            let mut objects = vec![
                agent("obj_api", None), agent("obj_fees", Some(&fees)), object("obj_shell", "terminal", json!({"cwd": fees})),
                object("obj_gone", "code", json!({"path": format!("{fees}/src/gone.rs")})),
                object("obj_code", "code", json!({"path": "cart.rs", "root": fees})),
                object("obj_review", "changes", json!({"root": fees, "base": "HEAD"})),
                object("obj_main", "code", json!({"path": "src/cart.rs"})),
                object("obj_page", "html", json!({"html": "Hi"})),
            ];
            objects.extend(more);
            let snapshot = json!({"board": "brd_a", "root": shop, "revision": 1, "objects": objects});
            Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
        };
        let mention = |id: &str| Mention::object(id, id.into(), String::new());
        let nowhere = |_: &str| None;

        let two = scene(Vec::new());
        for id in ["obj_gone", "obj_code", "obj_review"] {
            assert_eq!(agent_there(&two, &mention(id), Some("obj_api"), nowhere), Some("obj_fees"), "{id}");
        }
        assert_eq!(agent_there(&two, &mention("obj_code"), Some("obj_fees"), nowhere), None, "the target works there");
        assert_eq!(agent_there(&two, &mention("obj_main"), Some("obj_fees"), nowhere), Some("obj_api"));
        assert_eq!(agent_there(&two, &mention("obj_page"), Some("obj_fees"), nowhere), None, "a page is in no checkout");

        // Where the shell went counts, not where it began.
        let moved = |id: &str| (id == "obj_api").then(|| fees.clone());
        assert_eq!(agent_there(&two, &mention("obj_code"), Some("obj_shell"), moved), None, "a target there stays");
        assert_eq!(agent_there(&two, &mention("obj_main"), Some("obj_fees"), moved), None, "no agent is there any more");
        let three = scene(vec![agent("obj_docs", Some(&fees))]);
        assert_eq!(agent_there(&three, &mention("obj_code"), Some("obj_api"), nowhere), None, "either could be meant");
    }
}
