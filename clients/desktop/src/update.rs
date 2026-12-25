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
use smol::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Command, Stdio},
};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const RELEASES: &str = "https://api.github.com/repos/twaldin/easl/releases?per_page=100";
/// Another list of releases, over https or from this machine.
const RELEASES_VAR: &str = "EASL_DESKTOP_RELEASES_URL";
/// The one place to read from without TLS.
const LOCAL: &str = "http://127.0.0.1:";
const REDIRECTS: usize = 5;
const AGENT: &str = concat!("easl-desktop/", env!("CARGO_PKG_VERSION"));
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
/// Of what a program says went wrong.
const ERROR_BYTES: u64 = 64 << 10;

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

/// Runs `program` to its end, or returns the last line of its errors.
async fn run(program: &str, set: impl FnOnce(&mut Command)) -> Result<(), String> {
    let mut command = Command::new(program);
    set(&mut command);
    let output = command.stdin(Stdio::null()).kill_on_drop(true).output().await
        .map_err(|error| format!("{program}: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(reason(&said(program, output.status, &output.stderr)))
}

/// What `program` wrote about its failure.
fn said(program: &str, status: std::process::ExitStatus, stderr: &[u8]) -> String {
    let said = String::from_utf8_lossy(stderr);
    if said.trim().is_empty() { format!("{program} failed ({status})") } else { said.into_owned() }
}

fn reason(said: &str) -> String {
    said.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or_default().to_owned()
}

/// Runs `program` and saves what it prints as `path`, or returns it. Stops it past `limit` bytes,
/// as no server has to say how much it sends. An error is all that the program wrote about it.
async fn download(
    program: &str, set: impl FnOnce(&mut Command), path: Option<&Path>, limit: u64,
) -> Result<Vec<u8>, String> {
    let mut command = Command::new(program);
    set(&mut command);
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true)
        .spawn().map_err(|error| format!("{program}: {error}"))?;
    let mut printed = child.stdout.take().expect("piped above").take(limit + 1);
    let stderr = child.stderr.take().expect("piped above");
    let save = async move {
        let mut bytes = Vec::new();
        let length = match path {
            None => printed.read_to_end(&mut bytes).await? as u64,
            Some(path) => {
                let mut file = smol::fs::File::create(path).await?;
                let length = smol::io::copy(&mut printed, &mut file).await?;
                file.flush().await?;
                length
            }
        };
        if length > limit { Err(io::Error::other("The download is too large")) } else { Ok(bytes) }
    };
    let errors = async move {
        let mut bytes = Vec::new();
        stderr.take(ERROR_BYTES).read_to_end(&mut bytes).await?;
        Ok(bytes)
    };
    let (bytes, errors) = smol::future::try_zip(save, errors).await.map_err(|error| error.to_string())?;
    let status = child.status().await.map_err(|error| error.to_string())?;
    if status.success() { Ok(bytes) } else { Err(said(program, status, &errors)) }
}

/// Reads `url`, or saves it as `path`, with the system's curl or wget, which know its proxies and
/// certificates.
async fn fetch(url: &str, path: Option<&Path>, limit: u64) -> Result<Vec<u8>, String> {
    // An Ubuntu desktop comes with wget alone.
    if on_path("curl") { curl(url, path, limit).await } else { wget(url, path, limit).await }
}

/// Refuses a `url` without TLS, unless what was asked for is on this machine.
fn permit(url: &str, asked: &str) -> Result<(), String> {
    let start = if asked.starts_with(LOCAL) { LOCAL } else { "https://" };
    if url.starts_with(start) { Ok(()) } else { Err(format!("{url} is not https")) }
}

async fn curl(url: &str, path: Option<&Path>, limit: u64) -> Result<Vec<u8>, String> {
    permit(url, url)?;
    let protocol = if url.starts_with(LOCAL) { "=http" } else { "=https" };
    download("curl", |curl| {
        curl.args(["-q", "--fail", "--silent", "--show-error", "--location", "--proto", protocol])
            .args(["--proto-redir", protocol, "--connect-timeout", "15", "--speed-limit", "1024"])
            .args(["--speed-time", "30", "--user-agent", AGENT, "--url", url]);
    }, path, limit).await.map_err(|said| reason(&said))
}

/// wget follows a redirect to any protocol, so it follows none, and each is checked here.
async fn wget(asked: &str, path: Option<&Path>, limit: u64) -> Result<Vec<u8>, String> {
    let mut url = asked.to_owned();
    for _ in 0..=REDIRECTS {
        permit(&url, asked)?;
        let result = download("wget", |wget| {
            wget.args(["--no-config", "--no-verbose", "--server-response", "--max-redirect=0", "--timeout=30"])
                .args(["--tries=1", "--user-agent", AGENT, "--output-document=-", "--", &url]);
        }, path, limit).await;
        match result {
            Ok(bytes) => return Ok(bytes),
            Err(said) => url = redirect(&said).ok_or_else(|| reason(&said))?.to_owned(),
        }
    }
    Err("Too many redirects".into())
}

/// Where the response headers in `said` lead.
fn redirect(said: &str) -> Option<&str> {
    said.lines().filter_map(|line| line.trim().split_once(':'))
        .find_map(|(name, value)| name.eq_ignore_ascii_case("location").then_some(value.trim()))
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
            let replies = [format!("{sum}  {NAME}\n").into_bytes(), archive.clone()].map(|body| {
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                [head.as_bytes(), &body].concat()
            });
            let served = serve(server, replies.into());
            let release = Release {
                version: Version::new(9, 0, 0), page: String::new(),
                archive: format!("http://{address}/{NAME}"), sums: format!("http://{address}/{SUMS}"),
            };
            let result = smol::block_on(install(root.clone(), release));
            served.join().unwrap();
            assert_eq!((result.is_ok(), ran.exists()), (installs, installs), "{result:?}");
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0, "the download was left behind");
        }
    }

    /// Answers one request per entry of `replies` with it, and returns how many bytes each took.
    #[cfg(target_os = "linux")]
    fn serve(server: std::net::TcpListener, replies: Vec<Vec<u8>>) -> std::thread::JoinHandle<Vec<usize>> {
        use std::io::{BufRead, BufReader, Write};

        std::thread::spawn(move || replies.into_iter().map(|reply| {
            let (stream, _) = server.accept().unwrap();
            let mut request = BufReader::new(stream);
            let mut line = String::new();
            while request.read_line(&mut line).unwrap() > 2 { line.clear() }
            reply.chunks(64 << 10).take_while(|part| request.get_mut().write_all(part).is_ok()).map(<[u8]>::len).sum()
        }).collect())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_download_stops_at_its_limit_with_curl_and_with_wget() {
        const LIMIT: u64 = 100_000;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive");
        // No Content-Length: the size shows only while reading.
        let head = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
        let reply = |body: usize| [&head[..], &vec![b'x'; body]].concat();
        for wget in [false, true] {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("{LOCAL}{}/", server.local_addr().unwrap().port());
            let endless = reply(64 << 20);
            let sent = endless.len();
            let served = serve(server, vec![reply(LIMIT as usize), endless]);
            let get = || smol::block_on(async {
                if wget { super::wget(&url, Some(&path), LIMIT).await } else { curl(&url, Some(&path), LIMIT).await }
            });
            get().unwrap();
            assert_eq!(fs::metadata(&path).unwrap().len(), LIMIT);
            assert_eq!(get().unwrap_err(), "The download is too large");
            assert!(served.join().unwrap()[1] < sent, "it read all of it");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wget_follows_a_redirect_only_where_curl_would() {
        let bind = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let redirect = |to: &str| format!("HTTP/1.1 302 Found\r\nlocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes();
        let (first, last) = (bind(), bind());
        let url = |server: &std::net::TcpListener| format!("{LOCAL}{}/", server.local_addr().unwrap().port());
        let (from, to) = (url(&first), url(&last));
        // The same server by a name that is not the one allowed.
        let elsewhere = to.replace("127.0.0.1", "localhost");
        let served = serve(first, vec![redirect(&to), redirect(&elsewhere)]);
        let ended = serve(last.try_clone().unwrap(), vec![b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nhere".to_vec()]);
        assert_eq!(smol::block_on(wget(&from, None, 100)).unwrap(), b"here");
        ended.join().unwrap();
        last.set_nonblocking(true).unwrap();
        assert_eq!(smol::block_on(wget(&from, None, 100)).unwrap_err(), format!("{elsewhere} is not https"));
        served.join().unwrap();
        assert!(last.accept().is_err(), "it asked there");
        assert!(permit("http://example.com/", "https://example.com/").is_err());
        assert!(permit(LOCAL, "https://example.com/").is_err());
    }

    /// Runs `install-linux.sh` in `dir` from an archive with a stand-in for the app.
    #[cfg(target_os = "linux")]
    struct Installer {
        dir: tempfile::TempDir,
        root: PathBuf,
    }

    #[cfg(target_os = "linux")]
    impl Installer {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;

            let dir = tempfile::tempdir().unwrap();
            let archive = dir.path().join("archive");
            let tools = dir.path().join("tools");
            fs::create_dir_all(archive.join("icons")).unwrap();
            for made in [&archive.join("licenses"), &archive.join("resources"), &tools] {
                fs::create_dir(made).unwrap();
            }
            let packaging = Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging");
            for name in [INSTALLER, "easl-desktop.desktop"] {
                fs::copy(packaging.join(name), archive.join(name)).unwrap();
            }
            for name in [
                "easl", "easld", "zmx", "LICENSE", "README.md", "THIRD_PARTY_LICENSES.txt", "THIRD_PARTY_NOTICES.md",
                "icons/easl-desktop-16.png", "icons/easl-desktop.svg",
            ] {
                fs::write(archive.join(name), name).unwrap();
            }
            // An `mv` that kills the installer after as many moves as KILL_AFTER says.
            let mv = "PATH=${PATH#*:}\nmv \"$@\" || exit\necho >>\"$MOVES\"\n\
                      [ \"$(wc -l <\"$MOVES\")\" -ne \"$KILL_AFTER\" ] || kill -KILL $PPID\n";
            for (path, script) in [(archive.join("easl-desktop"), "echo easl-desktop 1.0.0\n"), (tools.join("mv"), mv)] {
                fs::write(&path, format!("#!/bin/sh\n{script}")).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let root = dir.path().join("home/.local/share/easl-desktop");
            Self { dir, root }
        }

        fn run(&self, kill_after: usize) -> bool {
            let dir = self.dir.path();
            let _ = fs::remove_file(dir.join("moves"));
            let mut path = dir.join("tools:").into_os_string();
            path.push(env::var_os("PATH").unwrap());
            std::process::Command::new("bash").arg(dir.join("archive").join(INSTALLER)).arg("--quiet")
                .env("HOME", dir.join("home")).env_remove("XDG_DATA_HOME").env("PATH", path)
                .env("MOVES", dir.join("moves")).env("KILL_AFTER", kill_after.to_string())
                .status().unwrap().success()
        }

        fn app_starts(&self) -> bool {
            std::process::Command::new(self.root.join("current/easl-desktop")).output().is_ok_and(|output| output.status.success())
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_installer_killed_after_any_step_leaves_an_app_that_starts() {
        let installer = Installer::new();
        assert!(installer.run(0));
        let mut killed = 0;
        while !installer.run(killed + 1) {
            killed += 1;
            assert!(installer.app_starts(), "nothing to start after {killed} moves");
        }
        assert!(killed > 2 && installer.app_starts());
        let left: Vec<_> = fs::read_dir(&installer.root).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(left.len(), 3, "more than the app, the one before and the link: {left:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn installing_the_open_version_again_keeps_the_files_it_runs_from() {
        use std::os::unix::fs::MetadataExt;

        let installer = Installer::new();
        assert!(installer.run(0));
        let open = fs::File::open(installer.root.join("current/easl-desktop")).unwrap();
        assert!(installer.run(0));
        assert_eq!(open.metadata().unwrap().nlink(), 1, "the app's directory is gone");
        assert!(installer.app_starts());
    }
}
