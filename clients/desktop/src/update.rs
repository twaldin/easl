//! New versions of the app: one quiet look a day, and on a click the download, its check against
//! the release's checksums, and the installation beside the version that runs.
//!
//! Only an app that `install-linux.sh` installed can replace itself. Any other opens the
//! release's page.

use super::{HIGHLIGHT, MouseDownEvent, Viewer, atomic_private_write};
use crate::palette::{ERROR, INK, rgb};
use crate::settings;
use gpui::{Context, MouseButton, SharedString, Stateful, Div, Task, Window, div, prelude::*, px};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smol::process::{Command, Stdio};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const RELEASES: &str = "https://api.github.com/repos/twaldin/easl/releases?per_page=100";
/// Another list of releases, over https or from this machine.
const RELEASES_VAR: &str = "EASL_DESKTOP_RELEASES_URL";
const TAG: &str = "desktop-v";
const SUMS: &str = "SHA256SUMS.txt";
/// This platform's archive.
const ARCHIVE: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("easl-desktop-linux-x64.tar.gz")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("easl-desktop-macos-arm64.zip")
} else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
    Some("easl-desktop-windows-x64.zip")
} else {
    None
};
const INSTALLER: &str = "install-linux.sh";

const FILE: &str = "update.json";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Until a check that could not reach the server is tried again.
const OFFLINE: Duration = Duration::from_secs(60 * 60);
/// The board opens first.
const START: Duration = Duration::from_secs(10);

const LIST_BYTES: u64 = 16 << 20;
const SUMS_BYTES: u64 = 64 << 10;
const ARCHIVE_BYTES: u64 = 512 << 20;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Release {
    version: Version,
    page: String,
    archive: String,
    sums: String,
}

/// What the last check found, in the config directory.
#[derive(Default, Serialize, Deserialize)]
struct Checked {
    at: u64,
    release: Option<Release>,
}

#[derive(Deserialize)]
struct Listed {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

/// The newest release in GitHub's `list` with this platform's `archive`, if it is newer than
/// `current`.
fn newest(list: &[u8], archive: &str, current: &Version) -> Result<Option<Release>, String> {
    let list: Vec<Listed> = serde_json::from_slice(list).map_err(|error| error.to_string())?;
    let releases = list.into_iter().filter(|listed| !listed.draft && !listed.prerelease).filter_map(|listed| {
        let version = Version::parse(listed.tag_name.strip_prefix(TAG)?).ok()?;
        let asset = |name| listed.assets.iter().find(|asset| asset.name == name).map(|asset| asset.browser_download_url.clone());
        let release = Release { archive: asset(archive)?, sums: asset(SUMS)?, page: listed.html_url, version };
        (release.version.pre.is_empty() && release.version > *current).then_some(release)
    });
    Ok(releases.max_by(|a, b| a.version.cmp(&b.version)))
}

/// Refuses the file at `path` unless `sums`, the output of `sha256sum`, has its digest for `name`.
fn verify(path: &Path, name: &str, sums: &str) -> Result<(), String> {
    let expected = sums.lines().find_map(|line| {
        let (digest, file) = line.split_once(' ')?;
        (file.trim_start_matches([' ', '*']) == name).then_some(digest)
    });
    let expected = expected.ok_or_else(|| format!("{SUMS} does not list {name}"))?;
    let mut digest = Sha256::new();
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    io::copy(&mut file, &mut digest).map_err(|error| error.to_string())?;
    let digest = digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    if !digest.eq_ignore_ascii_case(expected) {
        return Err(format!("{name} does not match its checksum"));
    }
    Ok(())
}

/// Runs `program` to its end and returns its output, or the last line of its errors.
async fn run(program: &str, set: impl FnOnce(&mut Command)) -> Result<Vec<u8>, String> {
    let mut command = Command::new(program);
    set(&mut command);
    let output = command.stdin(Stdio::null()).kill_on_drop(true).output().await
        .map_err(|error| format!("{program}: {error}"))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(error.lines().rev().find(|line| !line.trim().is_empty()).map_or_else(
        || format!("{program} failed ({})", output.status), str::to_owned,
    ))
}

/// Reads `url`, or saves it as `path`, with the system's curl or wget, which know its proxies and
/// certificates.
async fn fetch(url: &str, path: Option<&Path>, limit: u64) -> Result<Vec<u8>, String> {
    const AGENT: &str = concat!("easl-desktop/", env!("CARGO_PKG_VERSION"));
    // Without TLS only from this machine.
    let protocol = if url.starts_with("http://127.0.0.1:") { "=http" } else { "=https" };
    if protocol == "=https" && !url.starts_with("https://") {
        return Err(format!("{url} is not https"));
    }
    let output = path.unwrap_or(Path::new("-"));
    let bytes = match run("curl", |curl| {
        curl.args(["-q", "--fail", "--silent", "--show-error", "--location", "--proto", protocol])
            .args(["--proto-redir", protocol, "--connect-timeout", "15", "--speed-limit", "1024"])
            .args(["--speed-time", "30", "--user-agent", AGENT, "--max-filesize", &limit.to_string()])
            .arg("--output").arg(output).args(["--url", url]);
    }).await {
        // An Ubuntu desktop comes with wget alone.
        Err(error) if !on_path("curl") => run("wget", |wget| {
            wget.args(["--quiet", "--timeout=30", "--tries=2", "--user-agent", AGENT])
                .arg("--output-document").arg(output).args(["--", url]);
        }).await.map_err(|_| error)?,
        result => result?,
    };
    let length = path.map_or(Ok(bytes.len() as u64), |path| fs::metadata(path).map(|meta| meta.len()));
    if length.map_err(|error| error.to_string())? > limit {
        return Err("The download is too large".into());
    }
    Ok(bytes)
}

fn on_path(program: &str) -> bool {
    env::var_os("PATH").is_some_and(|dirs| {
        env::split_paths(&dirs).any(|dir| dir.join(program).with_extension(env::consts::EXE_EXTENSION).is_file())
    })
}

async fn check() -> Result<Option<Release>, String> {
    let list = env::var(RELEASES_VAR);
    let list = fetch(list.as_deref().unwrap_or(RELEASES), None, LIST_BYTES).await?;
    newest(&list, ARCHIVE.ok_or("No builds for this platform")?, &current())
}

fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("cargo checked the version")
}

/// Where the app runs from.
#[derive(Debug, PartialEq)]
enum Place {
    /// What `install-linux.sh` made: a directory of versions, with a link to the current one.
    Installed(PathBuf),
    /// Unpacked from a release's archive by hand.
    Unpacked,
    /// A build from source, or another's package, which brings its own updates.
    Other,
}

impl Place {
    fn of(exe: &Path) -> Self {
        let beside = |name| exe.with_file_name(name).is_file();
        if cfg!(target_os = "linux") && beside(INSTALLER) {
            return match exe.parent().and_then(Path::parent) {
                Some(root) if root.join("current").is_symlink() => Self::Installed(root.to_owned()),
                _ => Self::Unpacked,
            };
        }
        let bundled = cfg!(target_os = "macos")
            && exe.ancestors().any(|dir| dir.extension().is_some_and(|extension| extension == "app"));
        if bundled || cfg!(windows) && beside("easl-desktop-launcher.exe") { Self::Unpacked } else { Self::Other }
    }

    fn here() -> Self {
        env::current_exe().map_or(Self::Other, |exe| Self::of(&exe))
    }
}

/// A directory that goes with everything in it, however an update ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(root: &Path) -> io::Result<Self> {
        // What an app that was killed left.
        for entry in fs::read_dir(root)?.flatten() {
            if entry.file_name().as_encoded_bytes().starts_with(b".update-") {
                fs::remove_dir_all(entry.path())?;
            }
        }
        let dir = root.join(format!(".update-{}", std::process::id()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Installs `release` beside the version that runs from `root`, and returns its executable.
/// Nothing in the archive is unpacked, let alone run, before its checksum matches.
async fn install(root: PathBuf, release: Release) -> Result<PathBuf, String> {
    let name = ARCHIVE.ok_or("No builds for this platform")?;
    let sums = fetch(&release.sums, None, SUMS_BYTES).await?;
    let from = root.clone();
    let scratch = smol::unblock(move || Scratch::new(&from)).await.map_err(|error| error.to_string())?;
    let archive = scratch.0.join(name);
    fetch(&release.archive, Some(&archive), ARCHIVE_BYTES).await?;
    let files = scratch.0.join("files");
    let (checked, made) = (archive.clone(), files.clone());
    smol::unblock(move || {
        verify(&checked, name, &String::from_utf8_lossy(&sums))?;
        fs::create_dir(made).map_err(|error| error.to_string())
    }).await?;
    run("tar", |tar| {
        tar.arg("-xzf").arg(&archive).arg("-C").arg(&files);
    }).await?;
    run("bash", |bash| {
        bash.arg(files.join(INSTALLER)).arg("--quiet");
        if let Some(data) = root.parent() {
            bash.env("XDG_DATA_HOME", data);
        }
    }).await?;
    smol::unblock(move || drop(scratch)).await;
    Ok(root.join("current/easl-desktop"))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl Checked {
    fn read(dir: &Path) -> Self {
        fs::read(dir.join(FILE)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    fn write(dir: &Path, release: Option<Release>) {
        let checked = Self { at: now(), release };
        let written = serde_json::to_vec(&checked).map_err(io::Error::from).and_then(|bytes| {
            fs::create_dir_all(dir)?;
            atomic_private_write(&dir.join(FILE), dir, &bytes)
        });
        if let Err(error) = written {
            eprintln!("Couldn't save {FILE}: {error}");
        }
    }

    /// How long this check holds, if it still does.
    fn holds(&self, now: u64) -> Option<Duration> {
        DAY.checked_sub(Duration::from_secs(now.checked_sub(self.at)?)).filter(|left| !left.is_zero())
    }
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Checking,
    Found(Release),
    Installing,
    Installed(PathBuf),
    Failed(Release),
}

#[derive(Default)]
pub(super) struct Updates {
    state: State,
    label: SharedString,
    /// The user asked, so that the answer shows also with the quiet check off.
    asked: bool,
    task: Option<Task<()>>,
    quiet: Option<Task<()>>,
}

/// What to run once the app has quit.
static RESTART: Mutex<Option<PathBuf>> = Mutex::new(None);

#[cfg(unix)]
pub(crate) fn restart() -> Option<PathBuf> {
    RESTART.lock().unwrap_or_else(PoisonError::into_inner).take()
}

impl Viewer {
    /// Looks for a new version once a day, for an app that came from a release.
    pub(super) fn follow_updates(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.update.quiet = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let timer = |duration| executor.timer(duration);
            timer(START).await;
            if smol::unblock(Place::here).await == Place::Other {
                return;
            }
            loop {
                if settings::get().updates == Some(false) {
                    timer(DAY).await;
                    continue;
                }
                let from = dir.clone();
                let last = smol::unblock(move || Checked::read(&from)).await;
                let (release, wait) = match last.holds(now()) {
                    Some(left) => (last.release, left),
                    None => match check().await {
                        Ok(release) => {
                            let (to, found) = (dir.clone(), release.clone());
                            smol::unblock(move || Checked::write(&to, found)).await;
                            (release, DAY)
                        }
                        Err(_) => (None, OFFLINE),
                    },
                };
                if let Some(release) = release.filter(|release| release.version > current()) {
                    let shown = this.update(cx, |viewer, cx| {
                        if matches!(viewer.update.state, State::Idle | State::Found(_)) {
                            viewer.update.found(release);
                            cx.notify();
                        }
                    });
                    if shown.is_err() {
                        return;
                    }
                }
                timer(wait).await;
            }
        }));
    }

    /// Easl ▸ Check for Updates…
    pub(super) fn check_updates(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update.state, State::Checking | State::Installing | State::Installed(_)) {
            return;
        }
        self.update.state = State::Checking;
        self.update.asked = true;
        self.edits.notice = Some("Checking for updates…".into());
        let dir = self.config_dir.clone();
        self.update.task = Some(cx.spawn(async move |this, cx| {
            let result = check().await;
            if let (Some(dir), Ok(release)) = (dir, &result) {
                let release = release.clone();
                smol::unblock(move || Checked::write(&dir, release)).await;
            }
            let _ = this.update(cx, |viewer, cx| {
                viewer.update.state = State::Idle;
                viewer.edits.notice = match result {
                    Ok(Some(release)) => {
                        viewer.update.found(release);
                        None
                    }
                    Ok(None) => Some(concat!(env!("CARGO_PKG_VERSION"), " is up to date").into()),
                    Err(error) => Some(format!("Couldn't check for updates: {error}").into()),
                };
                cx.notify();
            });
        }));
    }

    fn install_update(&mut self, release: Release, cx: &mut Context<Self>) {
        self.update.show(State::Installing, format!("Updating to {}…", release.version));
        self.update.task = Some(cx.spawn(async move |this, cx| {
            let result = match smol::unblock(Place::here).await {
                Place::Installed(root) => Some(install(root, release.clone()).await),
                Place::Unpacked | Place::Other => None,
            };
            let _ = this.update(cx, |viewer, cx| {
                match result {
                    Some(Ok(exe)) => {
                        let label = format!("Restart for {}", release.version);
                        viewer.update.show(State::Installed(exe), label);
                    }
                    Some(Err(error)) => {
                        viewer.edits.notice = Some(format!("Couldn't update: {error}").into());
                        viewer.update.show(State::Failed(release), "Update failed".into());
                    }
                    None => {
                        cx.open_url(&release.page);
                        viewer.update.found(release);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn press_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match std::mem::take(&mut self.update.state) {
            State::Found(release) | State::Failed(release) => {
                self.edits.notice = None;
                self.install_update(release, cx);
            }
            State::Installed(exe) => {
                *RESTART.lock().unwrap_or_else(PoisonError::into_inner) = Some(exe);
                window.remove_window();
            }
            state => self.update.state = state,
        }
    }

    /// The footer's one item about updates, while there is something to do.
    pub(super) fn update_item(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let color = match self.update.state {
            State::Idle | State::Checking => return None,
            State::Found(_) if !self.update.asked && settings::get().updates == Some(false) => return None,
            State::Failed(_) => ERROR,
            State::Found(_) | State::Installing | State::Installed(_) => INK,
        };
        Some(
            div().id("update").flex_none().px_1().rounded(px(4.)).text_size(self.chrome_text().px(11.))
                .text_color(rgb(color)).hover(|item| item.bg(rgb(HIGHLIGHT))).cursor_pointer()
                .child(self.update.label.clone())
                .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count == 1 {
                        viewer.press_update(window, cx);
                    }
                })),
        )
    }
}

impl Updates {
    fn show(&mut self, state: State, label: String) {
        self.state = state;
        self.label = label.into();
    }

    fn found(&mut self, release: Release) {
        let label = format!("Update {}", release.version);
        self.show(State::Found(release), label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NAME: &str = "easl-desktop-linux-x64.tar.gz";

    #[test]
    fn the_newest_finished_release_for_this_platform_wins_by_version_not_by_order_or_text() {
        let release = |tag: &str, assets: &[&str], more: serde_json::Value| {
            let mut release = json!({
                "tag_name": tag, "html_url": format!("https://example.test/{tag}"), "body": "notes",
                "assets": assets.iter().map(|name| json!({
                    "name": name, "size": 1, "browser_download_url": format!("https://example.test/{tag}/{name}"),
                })).collect::<Vec<_>>(),
            });
            release.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            release
        };
        let whole = &[NAME, SUMS][..];
        let list = json!([
            release("v9.0.0", whole, json!({})),
            release("desktop-v0.12.0", whole, json!({"draft": true})),
            release("desktop-v0.11.0", whole, json!({"prerelease": true})),
            release("desktop-v0.11.0-rc.1", whole, json!({})),
            release("desktop-v0.10.1", &[SUMS, "easl-desktop-macos-arm64.zip"], json!({})),
            release("desktop-v0.10.2", &[NAME], json!({})),
            release("desktop-v0.9.0", whole, json!({"draft": false, "prerelease": false})),
            release("desktop-v0.10.0", whole, json!({})),
            release("desktop-vnext", whole, json!({})),
        ]).to_string();
        let find = |current: &str| {
            newest(list.as_bytes(), NAME, &current.parse().unwrap()).unwrap().map(|release| release.version.to_string())
        };
        assert_eq!(find("0.9.0").as_deref(), Some("0.10.0"));
        assert_eq!(find("0.10.0-rc.2").as_deref(), Some("0.10.0"));
        assert_eq!(find("0.10.0"), None);
        assert_eq!(find("0.11.0"), None);
        assert!(newest(b"{\"message\":\"rate limited\"}", NAME, &current()).is_err());
    }

    #[test]
    fn a_file_without_its_own_matching_checksum_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NAME);
        fs::write(&path, "abc").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let other = "0".repeat(64);
        verify(&path, NAME, &format!("{other}  other.zip\n{abc}  {NAME}\n")).unwrap();
        verify(&path, NAME, &format!("{} *{NAME}\r\n", abc.to_uppercase())).unwrap();
        for sums in [
            format!("{other}  {NAME}\n"),
            format!("{}  {NAME}\n", &abc[..63]),
            format!("{abc}  other.zip\n{abc}  {NAME}.sig\n"),
            String::new(),
        ] {
            assert!(verify(&path, NAME, &sums).is_err(), "{sums:?}");
        }
    }

    #[test]
    fn a_check_holds_for_a_day_and_not_when_the_clock_went_back() {
        let checked = Checked { at: 1_000_000, release: None };
        assert_eq!(checked.holds(1_000_000), Some(DAY));
        assert_eq!(checked.holds(1_000_000 + 86_399), Some(Duration::from_secs(1)));
        assert_eq!(checked.holds(1_000_000 + 86_400), None);
        assert_eq!(checked.holds(999_999), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_archive_with_another_checksum_is_never_unpacked_or_run() {
        use std::io::{BufRead, BufReader, Write};

        let dir = tempfile::tempdir().unwrap();
        let (root, source) = (dir.path().join("easl-desktop"), dir.path().join("source"));
        fs::create_dir(&root).unwrap();
        fs::create_dir(&source).unwrap();
        let ran = dir.path().join("ran");
        fs::write(source.join(INSTALLER), format!("touch '{}'\n", ran.display())).unwrap();
        let packed = std::process::Command::new("tar").arg("-czf").arg(dir.path().join(NAME))
            .arg("-C").arg(&source).arg(INSTALLER).status().unwrap();
        assert!(packed.success());
        let archive = fs::read(dir.path().join(NAME)).unwrap();
        let digest = Sha256::digest(&archive).iter().map(|byte| format!("{byte:02x}")).collect::<String>();

        for (sum, installs) in [("0".repeat(64), false), (digest, true)] {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = server.local_addr().unwrap();
            let replies = [format!("{sum}  {NAME}\n").into_bytes(), archive.clone()];
            let serve = std::thread::spawn(move || for reply in replies {
                let (stream, _) = server.accept().unwrap();
                let mut request = BufReader::new(stream);
                let mut line = String::new();
                while request.read_line(&mut line).unwrap() > 2 { line.clear() }
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", reply.len());
                request.get_mut().write_all(&[head.as_bytes(), &reply].concat()).unwrap();
            });
            let release = Release {
                version: Version::new(9, 0, 0), page: String::new(),
                archive: format!("http://{address}/{NAME}"), sums: format!("http://{address}/{SUMS}"),
            };
            let result = smol::block_on(install(root.clone(), release));
            serve.join().unwrap();
            assert_eq!((result.is_ok(), ran.exists()), (installs, installs), "{result:?}");
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0, "the download was left behind");
        }
    }
}
