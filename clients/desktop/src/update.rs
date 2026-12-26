//! New versions of the app. It looks for one every few hours, downloads and checks it, and puts it
//! in its own place while it runs, for the next start or a click on **Restart**.
//!
//! What is there is a whole app at every moment. The one that runs keeps its own files until it
//! ends: a directory for each version on Linux, and `replace` elsewhere. An app that may not
//! replace itself opens the release's page.

use super::{HIGHLIGHT, MouseDownEvent, Viewer, atomic_private_write};
use crate::palette::{ERROR, INK, rgb};
use crate::{replace, settings};
use gpui::{Context, MouseButton, SharedString, Stateful, Div, Task, Window, div, prelude::*, px};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smol::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Command, Stdio},
};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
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
const PROGRAM: &str = if cfg!(windows) { "easl-desktop.exe" } else { "easl-desktop" };
/// Beside the program on Windows, and only in an app from a release.
#[cfg(any(windows, all(test, target_os = "linux")))]
const LAUNCHER: &str = "easl-desktop-launcher.exe";
/// The same on Linux.
#[cfg(any(target_os = "linux", all(test, windows)))]
const INSTALLER: &str = "install-linux.sh";

const FILE: &str = "update.json";
/// The board opens first.
const START: Duration = Duration::from_secs(10);
/// How often the clock is read, as timers stand still while the machine sleeps, and how soon a
/// check that could not reach the server is tried again.
const TICK: Duration = Duration::from_secs(60 * 60);
/// How long what a check found holds, in seconds.
const EVERY: u64 = 6 * 60 * 60;
/// How long a version that could not be put in place is left alone, in seconds.
const AGAIN: u64 = 24 * 60 * 60;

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
    /// The newest one, whatever version runs: several can at once.
    release: Option<Release>,
    /// The version that could not be put in place last, and when.
    #[serde(default)]
    failed: Option<(Version, u64)>,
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

/// The newest release in GitHub's `list` with this platform's `archive`.
fn newest(list: &[u8], archive: &str) -> Result<Option<Release>, String> {
    let list: Vec<Listed> = serde_json::from_slice(list).map_err(|error| error.to_string())?;
    let releases = list.into_iter().filter(|listed| !listed.draft && !listed.prerelease).filter_map(|listed| {
        let version = Version::parse(listed.tag_name.strip_prefix(TAG)?).ok()?;
        let asset = |name| listed.assets.iter().find(|asset| asset.name == name).map(|asset| asset.browser_download_url.clone());
        let release = Release { archive: asset(archive)?, sums: asset(SUMS)?, page: listed.html_url, version };
        release.version.pre.is_empty().then_some(release)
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

/// A program of the system's, where others of its name may come first on PATH: Git for Windows has
/// a tar that reads no zip.
fn system(program: &str) -> OsString {
    if !cfg!(windows) {
        return program.into();
    }
    let root = env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&root).join("System32").join(program).with_extension("exe").into()
}

/// Runs `program` to its end and returns what it prints, or the last line of its errors.
async fn run(program: impl AsRef<OsStr>, set: impl FnOnce(&mut Command)) -> Result<String, String> {
    let program = program.as_ref();
    let name = Path::new(program).file_name().unwrap_or(program).to_string_lossy();
    let mut command = Command::new(program);
    set(&mut command);
    let output = command.stdin(Stdio::null()).kill_on_drop(true).output().await
        .map_err(|error| format!("{name}: {error}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    Err(reason(&said(&name, output.status, &output.stderr)))
}

/// What `program` wrote about its failure.
fn said(program: &str, status: std::process::ExitStatus, stderr: &[u8]) -> String {
    let said = String::from_utf8_lossy(stderr);
    if said.trim().is_empty() { format!("{program} failed ({status})") } else { said.into_owned() }
}

/// The last line of what a program wrote, except that tar ends with a word on the lines before.
fn reason(said: &str) -> String {
    said.lines().map(str::trim).rfind(|line| !line.is_empty() && !line.ends_with("due to previous errors"))
        .unwrap_or_default().to_owned()
}

/// Runs `program` and saves what it prints as `path`, or returns it. Stops it past `limit` bytes,
/// as no server has to say how much it sends. An error is all that the program wrote about it.
async fn download(
    program: &str, set: impl FnOnce(&mut Command), path: Option<&Path>, limit: u64,
) -> Result<Vec<u8>, String> {
    let mut command = Command::new(system(program));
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
                let length = smol::io::copy(&mut printed, &mut file).await;
                // Says why a write failed, such as a full disk, where the copy knows only that it did.
                file.flush().await?;
                length?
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
    if cfg!(windows) || on_path("curl") { curl(url, path, limit).await } else { wget(url, path, limit).await }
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
        env::split_paths(&dirs).any(|dir| dir.join(program).is_file())
    })
}

async fn check() -> Result<Option<Release>, String> {
    let list = env::var(RELEASES_VAR);
    let list = fetch(list.as_deref().unwrap_or(RELEASES), None, LIST_BYTES).await?;
    newest(&list, ARCHIVE.ok_or("No builds for this platform")?)
}

fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("cargo checked the version")
}

/// Where the app is, if it came from a release.
#[derive(Clone, Debug, PartialEq)]
struct Place {
    /// The folder of `app`, which everyone who replaces it locks. The installer's on Linux has a
    /// directory for each version and a link to the current one.
    dir: PathBuf,
    /// What updates replace: the program, or the bundle on macOS.
    app: PathBuf,
    /// What runs. It is another one than `app` where macOS lets no update replace it, and on Linux
    /// where it was only unpacked: its updates are installed, and it becomes a link to that app.
    runs: PathBuf,
}

/// Read before an update can move the program's file. None for a build from source, and for
/// another's package, which brings its own updates.
static HERE: LazyLock<Option<Place>> = LazyLock::new(|| Place::of(&env::current_exe().ok()?));

impl Place {
    #[cfg(target_os = "macos")]
    fn of(exe: &Path) -> Option<Self> {
        let runs = exe.ancestors().find(|dir| dir.extension().is_some_and(|extension| extension == "app"))?;
        let app = replaceable(runs, &env::home_dir()?);
        Some(Self { dir: app.parent()?.to_owned(), app, runs: runs.to_owned() })
    }

    #[cfg(windows)]
    fn of(exe: &Path) -> Option<Self> {
        let dir = exe.parent().filter(|dir| dir.join(LAUNCHER).is_file())?;
        let app = dir.join(PROGRAM);
        Some(Self { dir: dir.to_owned(), app: app.clone(), runs: app })
    }

    #[cfg(target_os = "linux")]
    fn of(exe: &Path) -> Option<Self> {
        let unpacked = exe.parent().filter(|dir| dir.join(INSTALLER).is_file())?;
        let app = |root: &Path| root.join("current").join(PROGRAM);
        if let Some(root) = unpacked.parent().filter(|root| root.join("current").join(INSTALLER).is_file()) {
            return Some(Self { dir: root.to_owned(), app: app(root), runs: app(root) });
        }
        let data = super::connect::absolute("XDG_DATA_HOME").or_else(|| Some(env::home_dir()?.join(".local/share")))?;
        let root = data.join("easl-desktop");
        Some(Self { app: app(&root), dir: root, runs: unpacked.join(PROGRAM) })
    }

    /// The folder that its updates are made in, on the disk of what they replace.
    fn work(&self) -> &Path {
        match self.runs.parent() {
            Some(unpacked) if cfg!(target_os = "linux") && self.runs != self.app => unpacked,
            _ => &self.dir,
        }
    }
}

/// The version of the program or bundle `app`, by running it, which also shows that it runs here.
async fn version_of(app: &Path) -> Result<Version, String> {
    let program = if cfg!(target_os = "macos") { &app.join("Contents/MacOS").join(PROGRAM) } else { app };
    let said = run(program, |app| {
        app.arg("--version");
    }).await?;
    said.trim().strip_prefix("easl-desktop ").and_then(|version| version.parse().ok())
        .ok_or_else(|| format!("{PROGRAM} does not say its version"))
}

/// Why a release was not put in place.
#[derive(Debug, PartialEq)]
enum Problem {
    /// This app cannot replace itself, with whatever release.
    Blocked,
    Failed(String),
}

impl From<String> for Problem {
    fn from(problem: String) -> Self {
        Self::Failed(problem)
    }
}

/// Of the first step in the app's folder.
impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => Self::Blocked,
            _ => Self::Failed(error.to_string()),
        }
    }
}

/// The bundle that updates of `app` replace: `app`, or else the one in an Applications folder. macOS
/// runs an app that was opened where it was downloaded from a copy that is read-only, and asks the
/// user before an app may touch the folders for documents and downloads, even its own bundle there.
#[cfg(target_os = "macos")]
fn replaceable(app: &Path, home: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;

    let writable = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes())
        // SAFETY: the string lives through the call.
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0);
    // Moving a folder elsewhere takes the right to write in it, too.
    let ours = |app: &Path| app.parent().is_some_and(writable) && (writable(app) || !app.exists());
    let asks = ["Downloads", "Desktop", "Documents"].iter().any(|folder| app.starts_with(home.join(folder)));
    let translocated = app.components().any(|part| part.as_os_str() == "AppTranslocation");
    let applications = Path::new("/Applications/easl-desktop.app");
    if !asks && !translocated && ours(app) {
        app.to_owned()
    } else if ours(applications) {
        applications.to_owned()
    } else {
        home.join(applications.strip_prefix("/").expect("it is absolute"))
    }
}

/// Starts the app that updates put in an Applications folder, if it is newer than this one, which
/// they could not replace where it is.
#[cfg(target_os = "macos")]
pub(crate) fn hand_over() -> bool {
    let Some(place) = HERE.as_ref().filter(|place| place.app != place.runs && place.app.exists()) else { return false };
    smol::block_on(async {
        let Some(rule) = rule(&place.runs).await else { return false };
        verify_signature(&place.app, &rule).await.is_ok()
            && version_of(&place.app).await.is_ok_and(|version| version > current())
            && run("/usr/bin/open", |open| {
                open.arg("-n").arg(&place.app);
            }).await.is_ok()
    })
}

#[cfg(target_os = "macos")]
const CODESIGN: &str = "/usr/bin/codesign";

/// codesign's option for what may take the place of `app`. That is its own designated requirement,
/// which names the app and the team that signed it, and that Apple has notarized it, which nobody
/// can have for a certificate of their own. None for an ad hoc signature, which only the same app
/// satisfies.
#[cfg(target_os = "macos")]
async fn rule(app: &Path) -> Option<String> {
    let said = run(CODESIGN, |codesign| {
        codesign.args(["--display", "--requirements", "-"]).arg(app);
    }).await.ok()?;
    let own = said.lines().find_map(|line| line.strip_prefix("designated => "))?;
    let notarized = if own.contains("anchor apple") { " and notarized" } else { "" };
    Some(format!("-R=({own}){notarized}"))
}

#[cfg(target_os = "macos")]
async fn verify_signature(app: &Path, rule: &str) -> Result<(), String> {
    run(CODESIGN, |codesign| {
        codesign.args(["--verify", "--deep", "--strict", rule]).arg(app);
    }).await.map(drop)
}

/// Finishes an update of the app in `dir` that was cut off, and deletes what others left.
fn tidy(dir: &Path) -> io::Result<()> {
    #[cfg(windows)]
    replace::finish(dir)?;
    replace::clean(dir);
    Ok(())
}

/// Puts `release` in the place of the app in `place`, which may run, and returns the version that
/// is there then. Waits while another window or launcher does the same.
async fn install(place: &Place, release: &Release) -> Result<Version, Problem> {
    let name = ARCHIVE.ok_or(Problem::Blocked)?;
    #[cfg(target_os = "macos")]
    let rule = rule(&place.runs).await.ok_or(Problem::Blocked)?;
    // What is there under the app's name may be something else.
    #[cfg(target_os = "macos")]
    if place.app.exists() && verify_signature(&place.app, &rule).await.is_err() {
        return Err(Problem::Blocked);
    }
    // A new user has no Applications folder of their own, and nothing installed.
    if place.runs != place.app {
        let dir = place.dir.clone();
        smol::unblock(move || fs::create_dir_all(dir)).await?;
    }
    let _lock = loop {
        let dir = place.dir.clone();
        if let Some(lock) = smol::unblock(move || replace::lock(&dir)).await? {
            break lock;
        }
        smol::Timer::after(Duration::from_secs(1)).await;
    };
    let dir = place.work().to_owned();
    smol::unblock(move || tidy(&dir)).await?;
    if !cfg!(target_os = "macos") && !place.runs.exists() {
        return Err(Problem::Failed("The app was removed".into()));
    }
    // The other one, or the user, may have been faster.
    if let Ok(version) = version_of(&place.app).await && version >= release.version {
        #[cfg(target_os = "linux")]
        {
            let place = place.clone();
            smol::unblock(move || lead_to_installed(&place)).await?;
        }
        return Ok(version);
    }
    let scratch = replace::work(place.work())?.join(now().to_string());
    let made = scratch.clone();
    smol::unblock(move || fs::create_dir_all(made)).await?;
    let result = async {
        let new = download_app(release, name, &scratch).await?;
        #[cfg(target_os = "macos")]
        verify_signature(&new, &rule).await?;
        let version = version_of(&new).await?;
        if version != release.version {
            return Err(format!("{name} is {version}, not {}", release.version));
        }
        put(place, new).await?;
        Ok(version)
    }.await;
    let dir = place.work().to_owned();
    smol::unblock(move || replace::clean(&dir)).await;
    result.map_err(Problem::Failed)
}

/// Unpacks the app of `release` in `scratch`. Nothing in its archive is unpacked, let alone run,
/// before the checksum matches.
async fn download_app(release: &Release, name: &'static str, scratch: &Path) -> Result<PathBuf, String> {
    let sums = fetch(&release.sums, None, SUMS_BYTES).await?;
    let (archive, files) = (scratch.join(name), scratch.join("files"));
    fetch(&release.archive, Some(&archive), ARCHIVE_BYTES).await?;
    let (checked, made) = (archive.clone(), files.clone());
    smol::unblock(move || {
        verify(&checked, name, &String::from_utf8_lossy(&sums))?;
        fs::create_dir(made).map_err(|error| error.to_string())
    }).await?;
    if cfg!(target_os = "macos") {
        run("/usr/bin/ditto", |ditto| {
            ditto.args(["-x", "-k"]).arg(&archive).arg(&files);
        }).await?;
    } else {
        run(system("tar"), |tar| {
            tar.arg("-xf").arg(&archive).arg("-C").arg(&files);
        }).await?;
    }
    Ok(files.join(if cfg!(target_os = "macos") { "easl-desktop.app" } else { PROGRAM }))
}

/// Runs the installer beside `new`, which leaves every version that runs.
#[cfg(target_os = "linux")]
async fn put(place: &Place, new: PathBuf) -> Result<(), String> {
    let data = place.dir.parent().expect("it is in the data directory");
    run("bash", |bash| {
        bash.arg(new.with_file_name(INSTALLER)).arg("--quiet").env("XDG_DATA_HOME", data);
    }).await?;
    let place = place.clone();
    smol::unblock(move || lead_to_installed(&place)).await.map_err(|error| error.to_string())
}

/// Makes an app that was only unpacked a link to the installed one, in one step.
#[cfg(target_os = "linux")]
fn lead_to_installed(place: &Place) -> io::Result<()> {
    if place.runs == place.app {
        return Ok(());
    }
    let work = replace::work(place.work())?;
    fs::create_dir_all(&work)?;
    let link = work.join("link");
    std::os::unix::fs::symlink(&place.app, &link)?;
    fs::rename(link, &place.runs)?;
    replace::clean(place.work());
    Ok(())
}

/// Moves what is beside `new` to the app's folder.
#[cfg(windows)]
async fn put(place: &Place, new: PathBuf) -> Result<(), String> {
    let dir = place.dir.clone();
    smol::unblock(move || {
        let files = new.parent().expect("it was unpacked in a folder");
        replace::flush(files)?;
        fs::rename(files, replace::work(&dir)?.join(replace::READY))?;
        replace::finish(&dir)
    }).await.map_err(|error| error.to_string())
}

/// Exchanges the two bundles in one step, or moves the new one to where there is none.
#[cfg(target_os = "macos")]
async fn put(place: &Place, new: PathBuf) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;

    let app = place.app.clone();
    smol::unblock(move || {
        // macOS starts an app only with the signature that it noted for its path, and looks at the
        // signature again only when the bundle has another time.
        fs::File::open(&new)?.set_modified(SystemTime::now())?;
        replace::flush(&new)?;
        let how = if app.exists() { libc::RENAME_SWAP } else { libc::RENAME_EXCL };
        let path = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes());
        let (new, app) = (path(&new)?, path(&app)?);
        // SAFETY: both strings live through the call.
        if unsafe { libc::renamex_np(new.as_ptr(), app.as_ptr(), how) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }).await.map_err(|error: io::Error| error.to_string())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl Checked {
    fn read(dir: &Path) -> Self {
        fs::read(dir.join(FILE)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    fn write(&self, dir: &Path) {
        let written = serde_json::to_vec(self).map_err(io::Error::from).and_then(|bytes| {
            fs::create_dir_all(dir)?;
            atomic_private_write(&dir.join(FILE), dir, &bytes)
        });
        if let Err(error) = written {
            eprintln!("Couldn't save {FILE}: {error}");
        }
    }

    fn holds(&self, now: u64) -> bool {
        within(self.at, EVERY, now)
    }

    /// The release that `current` should make way for, unless that just failed.
    fn due(self, current: &Version, now: u64) -> Option<Release> {
        let failed = self.failed.filter(|(_, at)| within(*at, AGAIN, now)).map(|(version, _)| version);
        self.release.filter(|release| release.version > *current && failed.as_ref() != Some(&release.version))
    }
}

/// Whether `now` is less than `seconds` after `at`, and the clock did not go back.
fn within(at: u64, seconds: u64, now: u64) -> bool {
    now.checked_sub(at).is_some_and(|since| since < seconds)
}

/// The release to put in place without being asked, after a look at the server if it is time.
async fn due(dir: PathBuf) -> Option<Release> {
    let from = dir.clone();
    let mut checked = smol::unblock(move || Checked::read(&from)).await;
    if !checked.holds(now()) {
        checked = Checked { at: now(), release: check().await.ok()?, ..checked };
        checked = smol::unblock(move || {
            checked.write(&dir);
            checked
        }).await;
    }
    checked.due(&current(), now())
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Checking,
    Found(Release),
    Installing,
    Installed,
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

/// The user wants the version that took this one's place.
static RESTART: AtomicBool = AtomicBool::new(false);

/// Starts the version that took this one's place, if the user asked for it: on Linux in this
/// process, which has nothing left to do, on macOS once it has ended.
pub(crate) fn restart(args: &[OsString]) -> io::Result<()> {
    let Some(place) = HERE.as_ref().filter(|_| RESTART.load(Ordering::Relaxed)) else { return Ok(()) };
    #[cfg(target_os = "linux")]
    return Err(std::os::unix::process::CommandExt::exec(std::process::Command::new(&place.app).args(args)));
    #[cfg(windows)]
    return std::process::Command::new(place.app.with_file_name(LAUNCHER)).args(args).spawn().map(drop);
    #[cfg(target_os = "macos")]
    return {
        use std::os::unix::process::CommandExt;
        // Another window may run from the same bundle, which is not the one to bring forward.
        let open = "while kill -0 $0 2>/dev/null; do sleep 0.1; done; exec open -n \"$@\"";
        std::process::Command::new("/bin/sh").args(["-c", open, &std::process::id().to_string()]).arg(&place.app)
            .arg("--args").args(args).process_group(0).spawn().map(drop)
    };
}

impl Viewer {
    /// Keeps an app that came from a release up to date, with what it knows in `dir`.
    pub(super) fn follow_updates(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.update.quiet = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let Some(place) = smol::unblock(|| HERE.as_ref()).await else { return };
            executor.timer(START).await;
            smol::unblock(|| {
                // Another one is at it, and cleans up as well.
                let Ok(Some(_lock)) = replace::lock(&place.dir) else { return };
                if let Err(error) = tidy(place.work()) {
                    eprintln!("Couldn't finish an update: {error}");
                }
            }).await;
            loop {
                if settings::get().updates != Some(false) && let Some(release) = due(dir.clone()).await {
                    let result = install(place, &release).await;
                    if let Err(Problem::Failed(error)) = &result {
                        eprintln!("Couldn't update to {}: {error}", release.version);
                        let (dir, version) = (dir.clone(), release.version.clone());
                        smol::unblock(move || {
                            Checked { failed: Some((version, now())), ..Checked::read(&dir) }.write(&dir);
                        }).await;
                    }
                    let shown = this.update(cx, |viewer, cx| {
                        // What the user asked for says so itself.
                        if !matches!(viewer.update.state, State::Checking | State::Installing) {
                            match result {
                                Ok(version) => viewer.update.installed(&version),
                                Err(Problem::Blocked) => viewer.update.found(release),
                                Err(Problem::Failed(_)) => return,
                            }
                            cx.notify();
                        }
                    });
                    if shown.is_err() {
                        return;
                    }
                }
                executor.timer(TICK).await;
            }
        }));
    }

    /// Easl ▸ Check for Updates…
    pub(super) fn check_updates(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update.state, State::Checking | State::Installing | State::Installed) {
            return;
        }
        self.update.state = State::Checking;
        self.update.asked = true;
        self.edits.notice = Some("Checking for updates…".into());
        let dir = self.config_dir.clone();
        self.update.task = Some(cx.spawn(async move |this, cx| {
            let result = check().await;
            if let (Some(dir), Ok(release)) = (dir, &result) {
                let checked = Checked { at: now(), release: release.clone(), failed: None };
                smol::unblock(move || checked.write(&dir)).await;
            }
            let _ = this.update(cx, |viewer, cx| {
                viewer.update.state = State::Idle;
                viewer.edits.notice = match result.map(|release| release.filter(|release| release.version > current())) {
                    Ok(Some(release)) => {
                        if settings::get().updates == Some(false) {
                            viewer.update.found(release);
                        } else {
                            viewer.install_update(release, false, cx);
                        }
                        None
                    }
                    Ok(None) => Some(concat!(env!("CARGO_PKG_VERSION"), " is up to date").into()),
                    Err(error) => Some(format!("Couldn't check for updates: {error}").into()),
                };
                cx.notify();
            });
        }));
    }

    /// Puts `release` in place and says how it went. An app that cannot opens the release's page if
    /// the user `pressed` its item in the footer, and shows that item otherwise.
    fn install_update(&mut self, release: Release, pressed: bool, cx: &mut Context<Self>) {
        self.update.show(State::Installing, format!("Updating to {}…", release.version));
        self.update.task = Some(cx.spawn(async move |this, cx| {
            let result = match smol::unblock(|| HERE.as_ref()).await {
                Some(place) => install(place, &release).await,
                None => Err(Problem::Blocked),
            };
            let _ = this.update(cx, |viewer, cx| {
                match result {
                    Ok(version) => viewer.update.installed(&version),
                    Err(Problem::Blocked) => {
                        if pressed {
                            cx.open_url(&release.page);
                        }
                        viewer.update.found(release);
                    }
                    Err(Problem::Failed(error)) => {
                        viewer.edits.notice = Some(format!("Couldn't update: {error}").into());
                        viewer.update.show(State::Failed(release), "Update failed".into());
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
                self.install_update(release, true, cx);
            }
            State::Installed => {
                RESTART.store(true, Ordering::Relaxed);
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
            State::Found(_) | State::Installing | State::Installed => INK,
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

    fn installed(&mut self, version: &Version) {
        self.show(State::Installed, format!("Restart for {version}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replace::WORK;
    use serde_json::json;
    use std::{io::{BufRead, BufReader, Write}, net::TcpListener, sync::{Arc, Mutex}};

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
        assert_eq!(newest(list.as_bytes(), NAME).unwrap().unwrap().version, Version::new(0, 10, 0));
        assert!(newest(b"[]", NAME).unwrap().is_none());
        assert!(newest(b"{\"message\":\"rate limited\"}", NAME).is_err());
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
    fn a_check_holds_for_six_hours_and_not_when_the_clock_went_back() {
        let checked = Checked { at: 1_000_000, ..Checked::default() };
        assert!(checked.holds(1_000_000) && checked.holds(1_000_000 + 21_599));
        assert!(!checked.holds(1_000_000 + 21_600) && !checked.holds(999_999));
    }

    #[test]
    fn only_a_newer_version_is_due_and_not_soon_again_once_it_failed() {
        let due = |current: &str, failed: Option<(&str, u64)>| {
            let failed = failed.map(|(version, at)| (version.parse().unwrap(), at));
            let release = Some(release(&Version::new(0, 10, 0), "", ""));
            Checked { at: 0, release, failed }.due(&current.parse().unwrap(), 1_000_000).is_some()
        };
        assert!(due("0.9.0", None) && due("0.10.0-rc.2", None));
        assert!(!due("0.10.0", None) && !due("0.11.0", None));
        assert!(!due("0.9.0", Some(("0.10.0", 1_000_000 - 86_399))));
        assert!(due("0.9.0", Some(("0.10.0", 1_000_000 - 86_400))));
        assert!(due("0.9.0", Some(("0.9.1", 1_000_000))));
        // What a version before this one wrote.
        let old = serde_json::from_str::<Checked>(r#"{"at":1,"release":null}"#).unwrap();
        assert!(old.failed.is_none());
    }

    fn release(version: &Version, archive: &str, sums: &str) -> Release {
        Release { version: version.clone(), page: String::new(), archive: archive.into(), sums: sums.into() }
    }

    /// A server with a release on it.
    struct Server {
        release: Release,
        asked: Arc<Mutex<usize>>,
    }

    impl Server {
        fn new(version: &Version, archive: Vec<u8>, sum: Option<String>) -> Self {
            let name = ARCHIVE.unwrap();
            let sum = sum.unwrap_or_else(|| Sha256::digest(&archive).iter().map(|byte| format!("{byte:02x}")).collect());
            let server = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("{LOCAL}{}", server.local_addr().unwrap().port());
            let asked = Arc::new(Mutex::new(0));
            let count = asked.clone();
            std::thread::spawn(move || {
                for stream in server.incoming() {
                    let mut request = BufReader::new(stream.unwrap());
                    let mut first = String::new();
                    request.read_line(&mut first).unwrap();
                    let mut line = String::new();
                    while request.read_line(&mut line).unwrap() > 2 { line.clear() }
                    let body = if first.contains(SUMS) {
                        format!("{sum}  {name}\n").into_bytes()
                    } else {
                        *count.lock().unwrap() += 1;
                        archive.clone()
                    };
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = request.get_mut().write_all(&[head.as_bytes(), &body].concat());
                }
            });
            Self { release: release(version, &format!("{url}/{name}"), &format!("{url}/{SUMS}")), asked }
        }

        fn downloads(&self) -> usize {
            *self.asked.lock().unwrap()
        }
    }

    /// Makes `path` a program that says it is `version` of the app, or waits for the end of its input.
    #[cfg(not(target_os = "macos"))]
    fn stand_in(path: &Path, version: &str) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::write(path, format!("#!/bin/sh\necho easl-desktop {version}\n")).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(windows)]
        {
            // The linker leaves a file of its own beside them.
            let dir = tempfile::tempdir().unwrap();
            let (source, program) = (dir.path().join("app.rs"), dir.path().join("app.exe"));
            fs::write(&source, format!("fn main() {{
                let dir = std::env::current_exe().unwrap();
                match std::env::args().nth(1).as_deref() {{
                    Some(\"--version\") => println!(\"easl-desktop {version}\"),
                    Some(word) => std::fs::write(dir.with_file_name(\"started\"), format!(\"{version} {{word}}\")).unwrap(),
                    None => drop(std::io::stdin().read_line(&mut String::new())),
                }}
            }}")).unwrap();
            let built = std::process::Command::new("rustc").arg(&source).arg("-o").arg(&program).output().unwrap();
            assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
            fs::copy(program, path).unwrap();
        }
    }

    /// A release's archive with a stand-in for the app, which says it is `version`.
    #[cfg(not(target_os = "macos"))]
    fn pack(version: &str) -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        fs::create_dir(&files).unwrap();
        stand_in(&files.join(PROGRAM), version);
        fs::write(files.join("README.md"), version).unwrap();
        // Of the real one's work, what an update here depends on.
        let installer = format!("set -e\nroot=$XDG_DATA_HOME/easl-desktop\n\
                                 cp -R \"$(dirname \"$0\")\" \"$root/{version}\"\nln -sfn {version} \"$root/current\"\n");
        fs::write(files.join(INSTALLER), installer).unwrap();
        #[cfg(windows)]
        fs::copy(files.join(PROGRAM), files.join(LAUNCHER)).unwrap();
        let archive = dir.path().join(ARCHIVE.unwrap());
        let packed = std::process::Command::new(system("tar")).args(["-a", "-cf"]).arg(&archive)
            .arg("-C").arg(&files).arg(".").status().unwrap();
        assert!(packed.success());
        fs::read(archive).unwrap()
    }

    /// The app `version` as its user has it: installed, or unpacked in a folder with a file of theirs.
    #[cfg(not(target_os = "macos"))]
    fn app(dir: &Path, version: &str, installed: bool) -> Place {
        let root = dir.join("easl-desktop");
        let folder = if installed { root.join(version) } else { dir.join(format!("unpacked {version}")) };
        fs::create_dir_all(&folder).unwrap();
        stand_in(&folder.join(PROGRAM), version);
        for name in [LAUNCHER, INSTALLER, "README.md", "mine.txt"] {
            fs::write(folder.join(name), version).unwrap();
        }
        #[cfg(unix)]
        if installed {
            std::os::unix::fs::symlink(version, root.join("current")).unwrap();
        }
        let mut place = Place::of(&folder.join(PROGRAM)).unwrap();
        if cfg!(target_os = "linux") && !installed {
            assert_eq!(place.runs, folder.join(PROGRAM));
            assert!(place.app.ends_with("easl-desktop/current/easl-desktop"), "{place:?}");
            // Not in the home of who runs this test.
            place.app = root.join("current").join(PROGRAM);
            place.dir = root;
        } else {
            assert_eq!((&place.dir, &place.runs), (if installed { &root } else { &folder }, &place.app));
        }
        place
    }

    #[cfg(not(target_os = "macos"))]
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_release_takes_the_place_of_the_app_and_is_downloaded_once_for_all_that_ask() {
        let dir = tempfile::tempdir().unwrap();
        let place = app(dir.path(), "1.0.0", cfg!(target_os = "linux"));
        let server = Server::new(&Version::new(9, 0, 0), pack("9.0.0"), None);
        let both = smol::block_on(smol::future::zip(install(&place, &server.release), install(&place, &server.release)));
        assert_eq!(both, (Ok(Version::new(9, 0, 0)), Ok(Version::new(9, 0, 0))));
        assert_eq!(server.downloads(), 1);
        assert_eq!(smol::block_on(version_of(&place.app)), Ok(Version::new(9, 0, 0)));
        assert!(!place.dir.join(WORK).exists(), "left files");
        // An older release than what is there changes nothing.
        let old = Server::new(&Version::new(8, 0, 0), pack("8.0.0"), None);
        assert_eq!(smol::block_on(install(&place, &old.release)), Ok(Version::new(9, 0, 0)));
        assert_eq!(old.downloads(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_app_that_was_only_unpacked_is_installed_and_its_place_leads_there() {
        let dir = tempfile::tempdir().unwrap();
        let place = app(dir.path(), "1.0.0", false);
        let before = names(place.work());
        let server = Server::new(&Version::new(9, 0, 0), pack("9.0.0"), None);
        assert_eq!(smol::block_on(install(&place, &server.release)), Ok(Version::new(9, 0, 0)));
        assert_eq!(fs::read_link(&place.runs).unwrap(), place.app);
        assert_eq!(smol::block_on(version_of(&place.runs)), Ok(Version::new(9, 0, 0)));
        assert_eq!((names(place.work()), names(&place.dir)), (before, vec!["9.0.0".into(), "current".into()]));
    }

    /// Each knows only its own folder, and an old one what was the newest release long ago.
    #[cfg(target_os = "linux")]
    #[test]
    fn unpacked_apps_wait_for_each_other_and_none_brings_an_older_version_back() {
        let dir = tempfile::tempdir().unwrap();
        let [first, second, late] = ["1.0.0", "1.1.0", "0.9.0"].map(|version| app(dir.path(), version, false));
        let new = Server::new(&Version::new(9, 0, 0), pack("9.0.0"), None);
        fs::create_dir(&first.dir).unwrap();
        let held = replace::lock(&first.dir).unwrap().unwrap();
        let both = smol::block_on(async {
            let both = smol::future::zip(install(&first, &new.release), install(&second, &new.release));
            let release = async {
                smol::Timer::after(Duration::from_millis(300)).await;
                assert_eq!((new.downloads(), names(&first.dir)), (0, Vec::new()), "it did not wait");
                drop(held);
            };
            smol::future::zip(both, release).await.0
        });
        assert_eq!(both, (Ok(Version::new(9, 0, 0)), Ok(Version::new(9, 0, 0))));
        assert_eq!(new.downloads(), 1);
        let old = Server::new(&Version::new(8, 0, 0), pack("8.0.0"), None);
        assert_eq!(smol::block_on(install(&late, &old.release)), Ok(Version::new(9, 0, 0)));
        assert_eq!((old.downloads(), names(&late.dir)), (0, vec!["9.0.0".into(), "current".into()]));
        for place in [first, second, late] {
            assert_eq!(fs::read_link(&place.runs).unwrap(), place.app);
            assert!(!place.work().join(WORK).exists(), "left files");
        }
    }

    /// What is behind the link is somebody's, and so is what an update would put there.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_link_in_the_place_of_the_folder_for_updates_is_not_followed() {
        let server = Server::new(&Version::new(9, 0, 0), Vec::new(), None);
        for installed in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let place = app(dir.path(), "1.0.0", installed);
            let mine = dir.path().join("mine");
            fs::create_dir_all(mine.join("photos")).unwrap();
            std::os::unix::fs::symlink(&mine, place.work().join(WORK)).unwrap();
            assert!(matches!(smol::block_on(install(&place, &server.release)), Err(Problem::Failed(_))));
            assert_eq!((names(&mine), server.downloads()), (vec!["photos".into()], 0));
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_release_that_is_not_right_changes_nothing() {
        let version = Version::new(9, 0, 0);
        let good = pack("9.0.0");
        let half = good[..good.len() / 2].to_vec();
        let mut gone = Server::new(&version, Vec::new(), None);
        gone.release.sums = format!("{LOCAL}1/{SUMS}");
        for (what, server) in [
            ("another checksum", Server::new(&version, good, Some("0".repeat(64)))),
            ("half an archive", Server::new(&version, half, None)),
            ("an older app", Server::new(&version, pack("0.9.0"), None)),
            ("no network", gone),
        ] {
            for installed in if cfg!(windows) { &[false][..] } else { &[false, true] } {
                let dir = tempfile::tempdir().unwrap();
                let place = app(dir.path(), "1.0.0", *installed);
                let before = names(place.work());
                let result = smol::block_on(install(&place, &server.release));
                assert!(matches!(result, Err(Problem::Failed(_))), "{what}: {result:?}");
                assert_eq!(names(place.work()), before, "{what}");
                assert_eq!(smol::block_on(version_of(&place.runs)), Ok(Version::new(1, 0, 0)), "{what}");
                assert!(place.runs == place.app || names(&place.dir).is_empty(), "{what}");
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_app_that_was_uninstalled_while_it_ran_does_not_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let place = app(dir.path(), "1.0.0", true);
        fs::remove_dir_all(place.dir.join("1.0.0")).unwrap();
        fs::remove_file(place.dir.join("current")).unwrap();
        let server = Server::new(&Version::new(9, 0, 0), pack("9.0.0"), None);
        assert!(matches!(smol::block_on(install(&place, &server.release)), Err(Problem::Failed(_))));
        assert_eq!((names(&place.dir), server.downloads()), (Vec::new(), 0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_app_in_a_folder_of_another_cannot_replace_itself() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let place = app(dir.path(), "1.0.0", false);
        let server = Server::new(&Version::new(9, 0, 0), Vec::new(), None);
        fs::set_permissions(place.work(), fs::Permissions::from_mode(0o555)).unwrap();
        let result = smol::block_on(install(&place, &server.release));
        fs::set_permissions(place.work(), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!((result, server.downloads()), (Err(Problem::Blocked), 0));
    }

    /// Windows keeps the file of a program that runs, so its name goes elsewhere.
    #[cfg(windows)]
    #[test]
    fn an_app_that_runs_goes_on_while_two_updates_take_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let place = app(dir.path(), "1.0.0", false);
        let mut running = std::process::Command::new(&place.app).stdin(Stdio::piped()).spawn().unwrap();
        for version in ["2.0.0", "3.0.0"] {
            let server = Server::new(&version.parse().unwrap(), pack(version), None);
            assert_eq!(smol::block_on(install(&place, &server.release)), Ok(version.parse().unwrap()));
        }
        assert!(running.try_wait().unwrap().is_none(), "it ended");
        assert!(place.dir.join(WORK).is_dir());
        drop(running.stdin.take());
        running.wait().unwrap();
        tidy(&place.dir).unwrap();
        assert_eq!(names(&place.dir), [LAUNCHER, PROGRAM, "README.md", INSTALLER, "mine.txt"].map(str::to_owned).into_iter()
            .collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>());
        assert_eq!(fs::read_to_string(place.dir.join("README.md")).unwrap(), "3.0.0");
    }

    #[cfg(windows)]
    #[test]
    fn the_launcher_finishes_an_update_that_was_cut_off_and_passes_on_its_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let place = app(dir.path(), "1.0.0", false);
        let launcher = place.dir.join(LAUNCHER);
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/windows-launcher.rs");
        let built = std::process::Command::new("rustc").arg("--edition=2024").arg(source).arg("-o").arg(&launcher).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        // The power went between the two renames of the program.
        let ready = place.dir.join(WORK).join(replace::READY);
        fs::create_dir_all(&ready).unwrap();
        stand_in(&ready.join(PROGRAM), "2.0.0");
        fs::remove_file(&place.app).unwrap();
        assert!(std::process::Command::new(&launcher).arg("--no-recent").status().unwrap().success());
        let started = (0..100).find_map(|_| {
            std::thread::sleep(Duration::from_millis(100));
            fs::read_to_string(place.dir.join("started")).ok().filter(|started| !started.is_empty())
        });
        assert_eq!(started.as_deref(), Some("2.0.0 --no-recent"));
        assert!(!ready.exists());
        // Cut off again, and then the user unpacked a newer one over it.
        fs::create_dir_all(&ready).unwrap();
        stand_in(&ready.join(PROGRAM), "2.1.0");
        let unpacked = dir.path().join("3.exe");
        stand_in(&unpacked, "3.0.0");
        // The one that was started may still be about to end.
        (0..100).find(|_| {
            std::thread::sleep(Duration::from_millis(100));
            fs::copy(&unpacked, &place.app).is_ok()
        }).expect("it ended");
        assert!(std::process::Command::new(&launcher).arg("--version").status().unwrap().success());
        assert_eq!(smol::block_on(version_of(&place.app)), Ok(Version::new(3, 0, 0)));
        assert!(!ready.exists());
    }

    #[cfg(target_os = "macos")]
    fn succeeds(program: &str, args: &[&OsStr]) {
        assert!(std::process::Command::new(program).args(args).status().unwrap().success(), "{program} {args:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_bundle_is_exchanged_whole_and_only_for_an_app_that_someone_signed() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = |path: PathBuf, version: &str| {
            let contents = path.join("Contents");
            for made in ["MacOS", "Resources"] {
                fs::create_dir_all(contents.join(made)).unwrap();
            }
            fs::copy("/usr/bin/true", contents.join("MacOS").join(PROGRAM)).unwrap();
            fs::write(contents.join("Resources/version"), version).unwrap();
            fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/Info.plist.in"), contents.join("Info.plist")).unwrap();
            path
        };
        // Unpacked twice, it has another name.
        let app = bundle(dir.path().join("easl-desktop 2.app"), "old");
        let place = Place::of(&app.join("Contents/MacOS").join(PROGRAM)).unwrap();
        assert_eq!(place, Place { dir: dir.path().to_owned(), app: app.clone(), runs: app.clone() });
        let new = bundle(dir.path().join(WORK).join("1/files/easl-desktop.app"), "new");
        let time = |app: &Path| fs::metadata(app).unwrap().modified().unwrap();
        // Archived in the same second as the one that runs.
        fs::File::open(&new).unwrap().set_modified(time(&app)).unwrap();
        smol::block_on(put(&place, new.clone())).unwrap();
        assert!(time(&app) > time(&new), "macOS would refuse to start it");
        let version = |app: &Path| fs::read_to_string(app.join("Contents/Resources/version")).unwrap();
        assert_eq!((version(&app), version(&new)), ("new".into(), "old".into()));

        succeeds(CODESIGN, &["--force".as_ref(), "--sign".as_ref(), "-".as_ref(), app.as_ref()]);
        assert_eq!(smol::block_on(rule(&app)), None);
        let server = Server::new(&Version::new(9, 0, 0), Vec::new(), None);
        assert_eq!(smol::block_on(install(&place, &server.release)), Err(Problem::Blocked));
        assert_eq!(server.downloads(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_app_that_cannot_be_replaced_where_it_is_gets_its_updates_in_applications() {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let app = |folder: &str| {
            let app = home.path().join(folder).join("easl-desktop.app");
            fs::create_dir_all(&app).unwrap();
            app
        };
        let elsewhere = |app: &Path| {
            let there = replaceable(app, home.path());
            assert!(there == Path::new("/Applications/easl-desktop.app") || there == home.path().join("Applications/easl-desktop.app"), "{there:?}");
        };
        for stays in [app("Applications"), app("Tools")] {
            assert_eq!(replaceable(&stays, home.path()), stays);
        }
        elsewhere(&app("Downloads"));
        elsewhere(&app("Desktop/easl"));
        elsewhere(&app("T/AppTranslocation/C6DA7FA3-8E03-42C1-B052-C9A8D27B7D22/d"));
        // Another user's, in a folder for all.
        let others = app("Shared");
        fs::set_permissions(&others, fs::Permissions::from_mode(0o555)).unwrap();
        elsewhere(&others);
    }

    /// With the apps that users have. Run it after a change to what may replace one.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "downloads two releases from GitHub"]
    fn only_a_notarized_app_of_the_same_team_replaces_a_released_one() {
        let dir = tempfile::tempdir().unwrap();
        let released = |version: &str| {
            let url = format!("https://github.com/twaldin/easl/releases/download/desktop-v{version}/{}", ARCHIVE.unwrap());
            smol::block_on(fetch(&url, None, ARCHIVE_BYTES)).unwrap()
        };
        let unpack = |archive: &[u8], name: &str| {
            let (zip, folder) = (dir.path().join("archive.zip"), dir.path().join(name));
            fs::write(&zip, archive).unwrap();
            succeeds("ditto", &["-x".as_ref(), "-k".as_ref(), zip.as_ref(), folder.as_ref()]);
            folder.join("easl-desktop.app")
        };
        let pack = |app: &Path| {
            let zip = dir.path().join("changed.zip");
            succeeds("ditto", &["-c".as_ref(), "-k".as_ref(), "--keepParent".as_ref(), app.as_ref(), zip.as_ref()]);
            fs::read(zip).unwrap()
        };
        let (old, new) = (released("0.3.1"), released("0.3.2"));
        let place = Place::of(&unpack(&old, "app").join("Contents/MacOS").join(PROGRAM)).unwrap();
        let another_signature = unpack(&new, "another signature");
        succeeds(CODESIGN, &["--force".as_ref(), "--sign".as_ref(), "-".as_ref(), another_signature.as_ref()]);
        let changed = unpack(&new, "changed");
        fs::write(changed.join("Contents/Resources/THIRD_PARTY_LICENSES.txt"), "").unwrap();
        let version = Version::new(0, 3, 2);
        for (what, archive) in [("another signature", pack(&another_signature)), ("changed", pack(&changed)), ("the old app", old)] {
            let result = smol::block_on(install(&place, &Server::new(&version, archive, None).release));
            assert!(matches!(result, Err(Problem::Failed(_))), "{what}: {result:?}");
            assert_eq!(smol::block_on(version_of(&place.app)), Ok(Version::new(0, 3, 1)), "{what}");
        }
        assert_eq!(smol::block_on(install(&place, &Server::new(&version, new, None).release)), Ok(version.clone()));
        assert_eq!(smol::block_on(version_of(&place.app)), Ok(version));
        assert_eq!(fs::read_dir(&place.dir).unwrap().count(), 1, "left files");
    }

    /// Answers one request per entry of `replies` with it, and returns how many bytes each took.
    #[cfg(target_os = "linux")]
    fn serve(server: TcpListener, replies: Vec<Vec<u8>>) -> std::thread::JoinHandle<Vec<usize>> {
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
            let server = TcpListener::bind("127.0.0.1:0").unwrap();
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
    fn a_full_disk_is_the_reason_given() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("{LOCAL}{}/", server.local_addr().unwrap().port());
        // More than what waits in memory to be written.
        let body = 32 << 20;
        let served = serve(server, vec![[&b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n"[..], &vec![b'x'; body]].concat()]);
        let error = smol::block_on(curl(&url, Some(Path::new("/dev/full")), body as u64)).unwrap_err();
        assert!(error.starts_with("No space left on device"), "{error}");
        served.join().unwrap();
        let tar = "tar: zmx: Cannot write: No space left on device\ntar: Exiting with failure status due to previous errors\n";
        assert_eq!(reason(tar), "tar: zmx: Cannot write: No space left on device");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wget_follows_a_redirect_only_where_curl_would() {
        let bind = || TcpListener::bind("127.0.0.1:0").unwrap();
        let redirect = |to: &str| format!("HTTP/1.1 302 Found\r\nlocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes();
        let (first, last) = (bind(), bind());
        let url = |server: &TcpListener| format!("{LOCAL}{}/", server.local_addr().unwrap().port());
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

    #[cfg(target_os = "linux")]
    #[test]
    fn a_version_that_runs_stays_over_any_number_of_updates() {
        let installer = Installer::new();
        assert!(installer.run(0));
        let versions = || {
            let mut left = names(&installer.root);
            left.retain(|name| name != "current");
            left
        };
        // Its zmx keeps a terminal.
        let zmx = installer.root.join("1.0.0/zmx");
        fs::remove_file(&zmx).unwrap();
        // Not written by this process: one that another test starts meanwhile would keep it open, and so from running.
        assert!(std::process::Command::new("cp").arg("/bin/sh").arg(&zmx).status().unwrap().success());
        let mut running = std::process::Command::new(&zmx).args(["-c", "read line"]).stdin(Stdio::piped()).spawn().unwrap();
        for _ in 0..3 {
            assert!(installer.run(0));
        }
        assert_eq!(versions(), ["1.0.0", "1.0.0.3", "1.0.0.4"], "the one that runs, the one before, and the current one");
        drop(running.stdin.take());
        running.wait().unwrap();
        assert!(installer.run(0));
        assert_eq!(versions().len(), 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_installer_in_a_folder_whose_app_was_updated_installs_that_one_whole() {
        let installer = Installer::new();
        assert!(installer.run(0));
        let (archive, installed) = (installer.dir.path().join("archive"), installer.root.join("1.0.0"));
        fs::write(installed.join("easld"), "newer").unwrap();
        fs::remove_file(archive.join(PROGRAM)).unwrap();
        std::os::unix::fs::symlink(installer.root.join("current").join(PROGRAM), archive.join(PROGRAM)).unwrap();
        assert!(installer.run(0));
        assert_eq!(fs::read_to_string(installer.root.join("current/easld")).unwrap(), "newer");
        assert!(installer.app_starts());
    }
}
