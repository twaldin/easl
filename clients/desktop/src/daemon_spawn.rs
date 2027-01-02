use crate::{ghostty, settings};
use smol::process::Child;
#[cfg(unix)]
use std::{
    env,
    ffi::OsStr,
    fs, io,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
#[path = "daemon_kept.rs"]
mod kept;
#[cfg(unix)]
use kept::Kept;
#[cfg(windows)]
#[path = "daemon_spawn_windows.rs"]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{Installed, link, ready, session_binary};
#[cfg(windows)]
use windows::{command, terminate};

/// macOS checks a program the first time it runs, and every open board is read first.
const START_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(unix)]
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_millis(150);
#[cfg(windows)]
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(25);
/// Where easl's programs are, below the home directory. A desktop session need not have it on its
/// PATH.
#[cfg(unix)]
const LOCAL_BIN: &str = ".local/bin";

#[derive(Default, Clone)]
pub(crate) struct Daemon(Arc<Owner>);

#[derive(Default)]
struct Owner {
    /// The easld that ends with the app. Serializes launches, but lets quit interrupt the one
    /// waiting for a socket.
    child: Mutex<Option<Child>>,
    stopped: AtomicBool,
    /// Where `keepServing` applies: see [`Daemon::manage`].
    managed: OnceLock<Managed>,
    /// `keepServing` as the app last read it.
    seen: AtomicBool,
    /// Set once this run has seen to a host that stayed: see [`Daemon::retire`].
    #[cfg(unix)]
    looked: AtomicBool,
}

struct Managed {
    config: Option<PathBuf>,
    socket: PathBuf,
}

#[cfg(unix)]
fn executable(
    override_bin: Option<PathBuf>,
    viewer: Option<PathBuf>,
    path: &OsStr,
    home: Option<PathBuf>,
) -> Result<PathBuf, String> {
    if let Some(bin) = override_bin {
        if !bin.is_absolute() {
            return Err("Set EASL_DAEMON_BIN to the absolute path of easld.".into());
        }
        return Ok(bin);
    }
    viewer
        .map(|exe| exe.with_file_name("easld"))
        .into_iter()
        .chain(
            env::split_paths(path)
                .chain(home.map(|home| home.join(LOCAL_BIN)))
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("easld")),
        )
        .find(|bin| fs::metadata(bin).is_ok_and(|f| f.is_file() && f.mode() & 0o111 != 0))
        .ok_or_else(|| "easld is not installed.".into())
}

/// What this machine has for local boards. Boards on another host need neither.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Installed {
    pub(crate) easld: bool,
    /// Runs the terminals. easld looks for it in the same places.
    zmx: bool,
}

#[cfg(unix)]
impl Installed {
    pub(crate) fn here() -> Self {
        let path = env::var_os("PATH").unwrap_or_default();
        let home = env::home_dir().map(|home| home.join(LOCAL_BIN));
        let homebrew = ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from);
        let beside = env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_owned()));
        Self {
            easld: command().is_ok(),
            zmx: env::split_paths(&path).chain(home).chain(homebrew).chain(beside).any(|dir| dir.join("zmx").is_file()),
        }
    }

    pub(crate) fn needs(self) -> Option<&'static str> {
        match (self.easld, self.zmx) {
            (true, true) => None,
            (true, false) => Some("zmx is not installed"),
            (false, true) => Some("easl is not installed"),
            (false, false) => Some("easl and zmx are not installed"),
        }
    }
}

#[cfg(unix)]
fn command() -> Result<Command, String> {
    let path = env::var_os("PATH").unwrap_or_default();
    let bin = executable(
        env::var_os("EASL_DAEMON_BIN").map(PathBuf::from),
        env::current_exe().ok(),
        &path,
        env::home_dir(),
    )?;
    let mut command = Command::new(bin);
    let path = env::join_paths(env::split_paths(&path).filter(|dir| dir.is_absolute()))
        .expect("PATH entries were split on the same separator");
    if path.is_empty() {
        command.env_remove("PATH");
    } else {
        command.env("PATH", path);
    }
    Ok(command)
}

/// What `install-linux.sh` and a login shell do elsewhere: an app from the Finder has neither.
#[cfg(target_os = "macos")]
mod bundle {
    use super::*;
    use objc2_foundation::NSLocale;
    use std::os::unix::fs::symlink;

    pub(super) fn prepare(command: &mut Command) {
        if ["LC_ALL", "LC_CTYPE", "LANG"].iter().all(|name| env::var_os(name).is_none_or(|value| value.is_empty())) {
            command.env("LANG", language());
        }
        if let Err(error) = link_files() {
            eprintln!("Terminals have no easl command: can't link ~/{FILES}: {error}");
        }
    }

    /// The user's language as programs in a terminal take it. Without one they take text for ASCII.
    fn language() -> String {
        // Such as en_US, zh-Hans_CN or en_US@rg=dezzzz.
        let locale = NSLocale::currentLocale().localeIdentifier().to_string();
        locale.split('@').next().and_then(|name| name.rsplit_once('_'))
            .map(|(language, region)| format!("{}_{region}.UTF-8", language.split('-').next().unwrap_or(language)))
            .filter(|name| Path::new("/usr/share/locale").join(name).is_dir())
            .unwrap_or_else(|| "en_US.UTF-8".into())
    }

    /// Where easld finds the `easl` command and the files that agents use, on every machine.
    const FILES: &str = ".local/share/easl";
    const BUNDLED: &str = "Contents/Resources/easl";

    /// Points `FILES` at this app, unless the user has their own there. Terminals outlive the app and
    /// its place on the disk, and keep the path.
    fn link_files() -> io::Result<()> {
        let exe = env::current_exe()?;
        let Some(files) = exe.ancestors().nth(3).map(|app| app.join(BUNDLED)).filter(|files| files.is_dir()) else {
            return Ok(());
        };
        let link = env::home_dir().ok_or(io::ErrorKind::NotFound)?.join(FILES);
        match fs::read_link(&link) {
            Ok(old) if old != files && old.ends_with(BUNDLED) => fs::remove_file(&link)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(link.parent().expect("it is below the home directory"))?;
            }
            _ => return Ok(()),
        }
        symlink(files, link)
    }
}

#[cfg(unix)]
pub(crate) fn ready(socket: &Path, timeout: Duration) -> bool {
    smol::block_on(easl_desktop::probe_local_socket(socket, timeout))
}

impl Daemon {
    pub(crate) fn start(&self, socket: &Path) -> Result<(), String> {
        self.launch(socket, command(), START_TIMEOUT)
    }

    /// Lets the host at `socket` outlive the app while `keepServing` in `config` says so. Without
    /// this the app stops what it started.
    pub(crate) fn manage(&self, config: Option<PathBuf>, socket: PathBuf) {
        let _ = self.0.managed.set(Managed { config, socket });
    }

    /// Takes `keepServing` as the app has just read it from the file. True if it has just been
    /// turned on, so [`Self::tend`] has something to do.
    pub(crate) fn saw(&self, on: bool) -> bool {
        !self.0.seen.swap(on, Ordering::AcqRel) && on
    }

    /// `keepServing` as the file now says, read anew as a launch can come before the app has read
    /// its settings. None where that is not known: then a host that stayed is left as it is, and
    /// none starts to stay.
    fn keeps(&self) -> Option<bool> {
        if cfg!(windows) {
            return None;
        }
        let dir = self.0.managed.get()?.config.as_deref()?;
        let settings = settings::load(dir, &ghostty::Places::here()).ok()?;
        // With `recovery` the file is broken, and these are older settings or the defaults.
        settings.recovery.is_none().then_some(settings.keep_serving)
    }

    /// The host at `socket` that stayed, if an app with this config directory started it. Only
    /// such an app ends it.
    #[cfg(unix)]
    fn kept(&self, socket: &Path) -> Option<Kept> {
        let config = self.0.managed.get()?.config.as_deref()?;
        Kept::find(socket).filter(|kept| kept.config == config)
    }

    /// Ends a host that stayed, if the setting is off or this app would start another program. Only
    /// as the app starts: whichever of [`Self::tend`] and a launch comes first looks, once. Later
    /// the app leaves it until it quits, also when the setting or easld's file has changed since.
    #[cfg(unix)]
    fn retire(&self, socket: &Path, keep: Option<bool>, command: &Result<Command, String>) -> bool {
        if self.0.looked.swap(true, Ordering::AcqRel) {
            return false;
        }
        let (Some(keep), Some(kept)) = (keep, self.kept(socket)) else { return false };
        if keep && command.as_ref().map_or(true, |command| kept::program(command) == kept.program) {
            return false;
        }
        kept.stop();
        true
    }

    #[cfg(windows)]
    fn retire(&self, _: &Path, _: Option<bool>, _: &Result<Command, String>) -> bool {
        false
    }

    /// Brings the host that the app started in line with `keepServing` and with this version of the
    /// app: when the app starts, and when the setting is turned on.
    pub(crate) fn tend(&self) -> Result<(), String> {
        self.tend_with(command(), START_TIMEOUT)
    }

    fn tend_with(&self, command: Result<Command, String>, timeout: Duration) -> Result<(), String> {
        let Some(managed) = self.0.managed.get() else { return Ok(()) };
        let mut owned = self.0.child.lock().unwrap();
        self.check_running()?;
        let keep = self.keeps();
        let retired = self.retire(&managed.socket, keep, &command);
        // One that ends with the app starts again as one that stays.
        if keep == Some(true) && (retired || owned.is_some()) {
            // Not before there is a program to start in its place.
            let command = command?;
            if let Some(child) = owned.take() {
                terminate(child);
            }
            self.launch_locked(&mut owned, &managed.socket, Ok(command), timeout, true)?;
        }
        Ok(())
    }

    fn launch(
        &self,
        socket: &Path,
        command: Result<Command, String>,
        timeout: Duration,
    ) -> Result<(), String> {
        let mut owned = self.0.child.lock().unwrap();
        self.check_running()?;
        let keep = self.keeps();
        self.retire(socket, keep, &command);
        self.launch_locked(&mut owned, socket, command, timeout, keep == Some(true))
    }

    fn launch_locked(
        &self,
        owned: &mut Option<Child>,
        socket: &Path,
        command: Result<Command, String>,
        timeout: Duration,
        keep: bool,
    ) -> Result<(), String> {
        if ready(socket, PROBE_TIMEOUT) {
            return Ok(());
        }
        if let Some(child) = owned.as_mut() {
            if child.try_status().map_err(|e| e.to_string())?.is_none() {
                return Err("Local easld is running but its socket isn't responding.".into());
            }
            *owned = None;
        }
        // Only easld, under its instance lock, can decide a private socket is stale.
        #[cfg(unix)]
        match fs::symlink_metadata(socket) {
            Ok(info) => {
                // SAFETY: geteuid has no memory preconditions.
                let uid = unsafe { libc::geteuid() };
                if !info.file_type().is_socket() || info.uid() != uid || info.mode() & 0o077 != 0 {
                    return Err(format!(
                        "{} isn't a private socket you own.",
                        socket.display()
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("Can't inspect {}: {err}", socket.display())),
        }

        let home = socket.parent().expect("the default socket has a home");
        let mut command = command?;
        #[cfg(unix)]
        let program = kept::program(&command);
        command
            .arg("--home")
            .arg(home)
            .arg("--own-terminals")
            .env_remove("EASL_HOME")
            .env_remove("EASL_SOCKET")
            .env_remove("EASL_ENV")
            .env_remove("EASL_TILE_ID")
            .env_remove("EASL_BOARD_ID")
            .env_remove("EASL_BOARD_ROOT")
            .env_remove("EASL_AGENT");
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.arg("--socket").arg(socket);
        #[cfg(target_os = "macos")]
        {
            bundle::prepare(&mut command);
            // Even if the app crashes: easl.app could not open while an easld has the boards.
            if !keep {
                command.arg("--with-parent");
            }
        }
        // A quit cancels the launch of a host that would end with the app, not of one that stays.
        if !keep {
            self.check_running()?;
        }
        let stdin = if cfg!(windows) { Stdio::piped() } else { Stdio::null() };
        let mut command = smol::process::Command::from(command);
        command.stdin(stdin).stdout(Stdio::null()).kill_on_drop(cfg!(unix) && !keep);
        #[cfg(unix)]
        if keep {
            command.stderr(log(home).map_err(|err| format!("Can't use {}: {err}.", home.display()))?);
        }
        let mut child = command
            .spawn()
            .map_err(|err| format!("Can't start easld: {err}. Check EASL_DAEMON_BIN."))?;
        // At once, so that the host is known again also if the app ends before it is ready.
        #[cfg(unix)]
        if keep
            && let Some(config) = self.0.managed.get().and_then(|managed| managed.config.as_deref())
            && let Err(err) = kept::record(home, child.id(), config, &program)
        {
            terminate(child);
            return Err(format!("Can't record the easld that started: {err}."));
        }
        match self.wait_ready(&mut child, socket, timeout, keep) {
            Ok(()) => {
                if !keep {
                    *owned = Some(child);
                }
                Ok(())
            }
            Err(err) => {
                terminate(child);
                Err(err)
            }
        }
    }

    fn check_running(&self) -> Result<(), String> {
        if self.0.stopped.load(Ordering::Acquire) {
            return Err("Local easld startup cancelled.".into());
        }
        Ok(())
    }

    fn wait_ready(
        &self,
        child: &mut Child,
        socket: &Path,
        timeout: Duration,
        keep: bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            if !keep {
                self.check_running()?;
            }
            let status = child.try_status().map_err(|err| err.to_string())?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if ready(socket, remaining.min(PROBE_TIMEOUT)) {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if let Some(status) = status {
                // Another easld may have won the lock but still be restoring its boards.
                if remaining.is_zero() || !socket.with_file_name("instance.lock").exists() {
                    return Err(format!("easld exited before it was ready ({status})."));
                }
            } else if remaining.is_zero() {
                return Err(format!(
                    "Timed out waiting for easld at {}.",
                    socket.display()
                ));
            }
            thread::sleep(remaining.min(POLL));
        }
    }

    pub(crate) fn stop(&self) {
        self.0.stopped.store(true, Ordering::Release);
        let mut owned = self.0.child.lock().unwrap();
        if let Some(child) = owned.take() {
            terminate(child);
        }
        // One from before `keepServing` was turned off.
        #[cfg(unix)]
        if let Some(kept) = self.0.managed.get().and_then(|managed| self.kept(&managed.socket))
            && self.keeps() == Some(false)
        {
            kept.stop();
        }
    }
}

/// Where a host that stays says what goes wrong: the app's own output may close with the app.
#[cfg(unix)]
fn log(home: &Path) -> io::Result<fs::File> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(home)?;
    fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(home.join("desktop-host.log"))
}

#[cfg(unix)]
fn terminate(mut child: Child) {
    let pid = child.id() as libc::pid_t;
    // The unreaped child reserves its positive PID.
    end(pid, || matches!(child.try_status(), Ok(None)));
}

/// Signals the process `pid` while `runs` says that it is still the one meant. Never its group.
#[cfg(unix)]
fn end(pid: libc::pid_t, mut runs: impl FnMut() -> bool) {
    // easld drains requests for up to two seconds before flushing the boards.
    for (signal, grace) in [
        (libc::SIGTERM, Duration::from_secs(3)),
        (libc::SIGKILL, Duration::from_millis(250)),
    ] {
        if !runs() {
            return;
        }
        // SAFETY: `pid` is a process that still runs, and kill takes no memory.
        unsafe { libc::kill(pid, signal) };
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            thread::sleep(POLL);
            if !runs() {
                return;
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        os::unix::{ffi::OsStrExt, fs::PermissionsExt, net::UnixListener},
        sync::atomic::AtomicU32,
    };

    struct Home(PathBuf);

    impl Home {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let home = env::temp_dir().join(format!(
                "easl-d-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&home).unwrap();
            Self(home)
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn explicit_binary_then_executable_sibling_then_absolute_path_then_home() {
        let dir = Home::new();
        let bin = dir.0.join("bin");
        fs::create_dir(&bin).unwrap();
        let viewer = dir.0.join("easl-desktop");
        let sibling = dir.0.join("easld");
        let fallback = bin.join("easld");
        fs::write(&sibling, "").unwrap();
        fs::write(&fallback, "").unwrap();
        fs::set_permissions(&fallback, fs::Permissions::from_mode(0o700)).unwrap();
        let path = env::join_paths([Path::new("."), Path::new(""), &bin]).unwrap();
        let locate = |bin| executable(bin, Some(viewer.clone()), &path, None);
        assert_eq!(locate(None).unwrap(), fallback);
        fs::set_permissions(&sibling, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(locate(None).unwrap(), sibling);
        assert_eq!(locate(Some(fallback.clone())).unwrap(), fallback);
        assert!(locate(Some("./easld".into())).is_err());
        assert!(executable(None, None, OsStr::new(":.:bin"), None).is_err());

        // An installed app runs from a directory of its own, also after an update restarts it.
        let installed = Some(dir.0.join(".local/share/easl-desktop/current/easl-desktop"));
        let home = dir.0.join(".local/bin/easld");
        fs::create_dir_all(home.parent().unwrap()).unwrap();
        fs::copy(&sibling, &home).unwrap();
        let find = |path: &OsStr| executable(None, installed.clone(), path, Some(dir.0.clone())).unwrap();
        assert_eq!(find(OsStr::new("/nowhere")), home);
        assert_eq!(find(&path), fallback);
    }

    fn shell(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(script).arg(env::current_exe().unwrap());
        cmd
    }

    fn listen(path: &Path) -> UnixListener {
        let listener = UnixListener::bind(path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        listener
    }

    #[test]
    fn only_the_launcher_stops_the_host_and_all_clones_stay_stopped() {
        if let Some(home) = env::var_os("EASL_TEST_DAEMON_SPAWN_HOME") {
            static TERM: AtomicBool = AtomicBool::new(false);
            extern "C" fn stop(_: libc::c_int) {
                TERM.store(true, Ordering::Relaxed);
            }
            // SAFETY: only this isolated fixture handles SIGTERM; its handler sets one atomic.
            unsafe { libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t) };
            let home = PathBuf::from(home);
            let _listener = listen(&home.join("easl.sock"));
            let deadline = Instant::now() + Duration::from_secs(15);
            while !TERM.load(Ordering::Relaxed) && Instant::now() < deadline {
                thread::sleep(POLL);
            }
            if TERM.load(Ordering::Relaxed) {
                fs::write(home.join("saved"), "done").unwrap();
            }
            return;
        }

        let home = Home::new();
        let socket = home.0.join("easl.sock");
        let mut cmd = shell(
            r#"[ "$1" = --home ] && [ "$3" = --own-terminals ] && [ -z "$EASL_SOCKET" ] || exit 2
            export EASL_TEST_DAEMON_SPAWN_HOME="$2"
            exec "$0" --exact daemon_spawn::tests::only_the_launcher_stops_the_host_and_all_clones_stay_stopped"#,
        );
        cmd.env("EASL_SOCKET", "inherited");
        let owner = Daemon::default();
        owner.launch(&socket, Ok(cmd), START_TIMEOUT).unwrap();
        let guest = Daemon::default();
        guest
            .launch(&socket, Err("missing".into()), START_TIMEOUT)
            .unwrap();
        guest.stop();
        assert!(ready(&socket, PROBE_TIMEOUT));
        owner.clone().stop();
        assert_eq!(fs::read(home.0.join("saved")).unwrap(), b"done");
        assert!(!ready(&socket, PROBE_TIMEOUT));
        let late = shell(r#"echo started > "$2/late""#);
        assert!(owner.launch(&socket, Ok(late), START_TIMEOUT).is_err());
        assert!(!home.0.join("late").exists());
        owner.stop();
    }

    #[test]
    fn failed_launch_can_retry_but_never_replaces_a_file() {
        let home = Home::new();
        let socket = home.0.join("easl.sock");
        let daemon = Daemon::default();
        fs::write(&socket, "keep").unwrap();
        let launch = || daemon.launch(&socket, Ok(shell("exit 7")), START_TIMEOUT);
        assert!(launch().unwrap_err().contains("private socket"));
        assert_eq!(fs::read(&socket).unwrap(), b"keep");
        fs::remove_file(&socket).unwrap();
        assert!(launch().unwrap_err().contains('7'));
    }

    fn wait_for_file(path: &Path) {
        let deadline = Instant::now() + START_TIMEOUT;
        while !path.exists() {
            assert!(Instant::now() < deadline, "missing {}", path.display());
            thread::sleep(POLL);
        }
    }

    #[test]
    fn losing_the_startup_race_leaves_the_winner_running() {
        let home = Home::new();
        let socket = home.0.join("easl.sock");
        let daemon = Daemon::default();
        thread::scope(|scope| {
            let launch = scope.spawn(|| {
                let cmd = shell(r#"echo busy > "$2/instance.lock"; exit 1"#);
                daemon.launch(&socket, Ok(cmd), START_TIMEOUT)
            });
            wait_for_file(&home.0.join("instance.lock"));
            let _other = listen(&socket);
            launch.join().unwrap().unwrap();
            daemon.stop();
            assert!(ready(&socket, PROBE_TIMEOUT));
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o666)).unwrap();
            let err = Daemon::default()
                .launch(&socket, Ok(shell("exit 7")), START_TIMEOUT)
                .unwrap_err();
            assert!(err.contains("private socket"));
        });
    }

    #[test]
    fn timeout_reaps_the_unready_child() {
        let home = Home::new();
        let socket = home.0.join("easl.sock");
        let cmd = shell(r#"echo $$ > "$2/pid"; exec /bin/sleep 15"#);
        let result = Daemon::default().launch(&socket, Ok(cmd), Duration::from_millis(500));
        assert!(result.unwrap_err().contains("Timed out"));
        assert_reaped(&home);
    }

    #[test]
    fn quit_interrupts_a_pending_launch_and_reaps_the_child() {
        let home = Home::new();
        let socket = home.0.join("easl.sock");
        let daemon = Daemon::default();
        thread::scope(|scope| {
            let launch = scope.spawn(|| {
                let cmd = shell(r#"echo $$ > "$2/pid"; exec /bin/sleep 15"#);
                daemon.launch(&socket, Ok(cmd), START_TIMEOUT)
            });
            wait_for_file(&home.0.join("pid"));
            daemon.stop();
            assert!(launch.join().unwrap().unwrap_err().contains("cancelled"));
            assert_reaped(&home);
        });
    }

    /// Stands in for easld: serves the socket until SIGTERM, then "saves". Does nothing as a test.
    #[test]
    fn host_fixture() {
        static TERM: AtomicBool = AtomicBool::new(false);
        extern "C" fn stop(_: libc::c_int) {
            TERM.store(true, Ordering::Relaxed);
        }
        let Some(home) = env::var_os("EASL_TEST_KEPT_HOME") else { return };
        // SAFETY: only this isolated fixture handles SIGTERM; its handler sets one atomic.
        unsafe { libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t) };
        let home = PathBuf::from(home);
        if home.join("slow").exists() {
            thread::sleep(Duration::from_millis(500));
        }
        let socket = home.join("easl.sock");
        let _listener = listen(&socket);
        let deadline = Instant::now() + Duration::from_secs(15);
        while !TERM.load(Ordering::Relaxed) && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        fs::remove_file(socket).unwrap();
        if TERM.load(Ordering::Relaxed) {
            fs::write(home.join(format!("saved-{}", std::process::id())), "").unwrap();
        }
    }

    const HOST: &str = r#"export EASL_TEST_KEPT_HOME="$2"
        echo "$@" > "$2/args"
        exec "$0" --exact daemon_spawn::tests::host_fixture"#;

    /// The easld of one version of the app, in a directory of its own as the Linux installer has it.
    fn easld(home: &Home, version: &str) -> Command {
        let dir = home.0.join(version);
        let bin = dir.join("easld");
        if !bin.exists() {
            fs::create_dir(&dir).unwrap();
            std::os::unix::fs::symlink("/bin/sh", &bin).unwrap();
        }
        let mut command = Command::new(bin);
        command.arg("-c").arg(HOST).arg(env::current_exe().unwrap());
        command
    }

    /// A run of the app with `keepServing` as given, in its usual config directory.
    fn app(home: &Home, keep: bool) -> Daemon {
        let settings = format!(r#"{{"keepServing":{keep}}}"#);
        run_with(home, Some(config(home, "config", Some(&settings))))
    }

    fn launch(daemon: &Daemon, home: &Home, version: &str) {
        daemon.launch(&home.0.join("easl.sock"), Ok(easld(home, version)), START_TIMEOUT).unwrap();
    }

    /// The kept host that serves the home, if one does.
    fn serving(home: &Home) -> Option<libc::pid_t> {
        Kept::find(&home.0.join("easl.sock")).map(|kept| kept.pid)
    }

    fn saved(home: &Home, pid: libc::pid_t) -> bool {
        home.0.join(format!("saved-{pid}")).exists()
    }

    fn with_parent(home: &Home) -> bool {
        fs::read_to_string(home.0.join("args")).unwrap().contains("--with-parent")
    }

    #[test]
    fn a_kept_host_outlives_the_app_and_serves_the_next_one_until_turned_off() {
        let home = Home::new();
        let socket = home.0.join("easl.sock");
        let first = app(&home, true);
        launch(&first, &home, "v1");
        let host = serving(&home).unwrap();
        assert!(!with_parent(&home));
        first.stop();
        assert!(ready(&socket, PROBE_TIMEOUT));
        assert!(!saved(&home, host));

        let next = app(&home, true);
        next.tend_with(Ok(easld(&home, "v1")), START_TIMEOUT).unwrap();
        launch(&next, &home, "v1");
        assert_eq!(serving(&home), Some(host));
        // Turned off while the app runs: it ends when the app quits, not before.
        app(&home, false);
        assert!(ready(&socket, PROBE_TIMEOUT));
        next.stop();
        assert!(saved(&home, host));
        assert!(!ready(&socket, PROBE_TIMEOUT));
    }

    #[test]
    fn a_newer_app_replaces_the_host_that_an_older_one_left() {
        let home = Home::new();
        let old = app(&home, true);
        launch(&old, &home, "v1");
        let first = serving(&home).unwrap();
        old.stop();

        // Also when its window is on another machine, and so never reaches for the local host.
        let new = app(&home, true);
        new.tend_with(Ok(easld(&home, "v2")), START_TIMEOUT).unwrap();
        assert!(saved(&home, first));
        let second = serving(&home).unwrap();
        assert_ne!(first, second);

        let newer = app(&home, true);
        launch(&newer, &home, "v3");
        assert!(saved(&home, second));
        let third = serving(&home).unwrap();
        assert_ne!(second, third);
        app(&home, false).stop();
        assert!(saved(&home, third));
    }

    #[test]
    fn a_file_replaced_at_the_same_path_is_another_program() {
        let home = Home::new();
        let bin = home.0.join("easld");
        fs::write(&bin, "one").unwrap();
        let before = kept::program(&Command::new(&bin));
        assert_eq!(kept::program(&Command::new(&bin)), before);
        fs::write(home.0.join("new"), "two").unwrap();
        fs::rename(home.0.join("new"), &bin).unwrap();
        assert_ne!(kept::program(&Command::new(&bin)), before);
    }

    #[test]
    fn with_the_setting_off_at_launch_a_kept_host_gives_way_to_one_that_ends_with_the_app() {
        let home = Home::new();
        let socket = home.0.join("easl.sock");
        let kept = app(&home, true);
        launch(&kept, &home, "v1");
        let first = serving(&home).unwrap();
        kept.stop();

        let daemon = app(&home, false);
        daemon.tend_with(Ok(easld(&home, "v1")), START_TIMEOUT).unwrap();
        assert!(saved(&home, first));
        assert!(!ready(&socket, PROBE_TIMEOUT), "a remote window starts no local host");
        launch(&daemon, &home, "v1");
        assert_eq!(with_parent(&home), cfg!(target_os = "macos"));
        assert!(ready(&socket, PROBE_TIMEOUT));
        daemon.stop();
        assert!(!ready(&socket, PROBE_TIMEOUT));
    }

    #[test]
    fn turning_the_setting_on_restarts_the_apps_host_as_one_that_stays() {
        let home = Home::new();
        let socket = home.0.join("easl.sock");
        let daemon = app(&home, false);
        launch(&daemon, &home, "v1");
        app(&home, true);
        daemon.tend_with(Ok(easld(&home, "v1")), START_TIMEOUT).unwrap();
        assert!(!with_parent(&home));
        let host = serving(&home).unwrap();
        daemon.stop();
        assert!(ready(&socket, PROBE_TIMEOUT));
        app(&home, false).stop();
        assert!(saved(&home, host));
    }

    #[test]
    fn quitting_while_a_host_that_stays_starts_leaves_it() {
        let home = Home::new();
        fs::write(home.0.join("slow"), "").unwrap();
        let daemon = app(&home, true);
        thread::scope(|scope| {
            let launch = scope.spawn(|| launch(&daemon, &home, "v1"));
            wait_for_file(&home.0.join("args"));
            daemon.stop();
            launch.join().unwrap();
        });
        assert!(ready(&home.0.join("easl.sock"), PROBE_TIMEOUT));
        app(&home, false).stop();
    }

    #[test]
    fn a_host_that_stayed_is_not_ended_while_the_app_runs() {
        let home = Home::new();
        let daemon = app(&home, true);
        launch(&daemon, &home, "v1");
        let host = serving(&home).unwrap();
        // Turned off, then back to a tab of this computer.
        app(&home, false);
        launch(&daemon, &home, "v1");
        assert_eq!(serving(&home), Some(host));
        // Updated behind the app's back, and turned on again.
        app(&home, true);
        launch(&daemon, &home, "v2");
        daemon.tend_with(Ok(easld(&home, "v2")), START_TIMEOUT).unwrap();
        assert!(!saved(&home, host));
        assert_eq!(serving(&home), Some(host));
        app(&home, false);
        daemon.stop();
        assert!(saved(&home, host));
    }

    #[test]
    fn turning_the_setting_on_without_an_easld_leaves_the_apps_host() {
        let home = Home::new();
        let daemon = app(&home, false);
        launch(&daemon, &home, "v1");
        app(&home, true);
        assert!(daemon.tend_with(Err("missing".into()), START_TIMEOUT).is_err());
        assert!(ready(&home.0.join("easl.sock"), PROBE_TIMEOUT));
        daemon.stop();
    }

    #[test]
    fn a_host_that_ends_before_it_is_recorded_is_not_an_error_of_the_record() {
        let home = Home::new();
        let mut child = shell("exit 0").spawn().unwrap();
        child.wait().unwrap();
        kept::record(&home.0, child.id(), &home.0, "easld").unwrap();
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 0);
    }

    #[test]
    fn a_record_is_private_takes_any_path_and_counts_only_for_a_private_socket() {
        let home = Home::new();
        let socket = home.0.join("easl.sock");
        let _listener = listen(&socket);
        let config = Path::new(OsStr::from_bytes(b"/tmp/new\nline\xff"));
        let pid = std::process::id();
        kept::record(&home.0, pid, config, "easld").unwrap();
        assert_eq!(Kept::find(&socket).unwrap().config, config);
        let mode = fs::metadata(home.0.join(format!("desktop-host.{pid}"))).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(Kept::find(&socket).is_none());
    }

    /// A run of the app whose settings are in `config`, as it is on the real launch path.
    fn run_with(home: &Home, config: Option<PathBuf>) -> Daemon {
        let daemon = Daemon::default();
        daemon.manage(config, home.0.join("easl.sock"));
        daemon
    }

    fn config(home: &Home, name: &str, settings: Option<&str>) -> PathBuf {
        let dir = home.0.join(name);
        fs::create_dir_all(&dir).unwrap();
        if let Some(settings) = settings {
            fs::write(dir.join("settings.json"), settings).unwrap();
        }
        dir
    }

    /// Leaves a kept host behind, then runs `other` through all that could end it.
    fn assert_left_running(other: impl Fn(&Home) -> Daemon) {
        let home = Home::new();
        let first = app(&home, true);
        launch(&first, &home, "v1");
        let host = serving(&home).unwrap();
        first.stop();
        let other = other(&home);
        other.tend_with(Ok(easld(&home, "v2")), START_TIMEOUT).unwrap();
        launch(&other, &home, "v2");
        other.stop();
        assert!(!saved(&home, host), "the kept host was stopped");
        assert_eq!(serving(&home), Some(host));
        app(&home, false).stop();
        assert!(saved(&home, host));
    }

    #[test]
    fn an_app_with_no_config_directory_leaves_a_kept_host() {
        assert_left_running(|home| run_with(home, None));
    }

    #[test]
    fn settings_that_cannot_be_read_leave_a_kept_host() {
        assert_left_running(|home| run_with(home, Some(config(home, "config", Some("{broken")))));
    }

    #[test]
    fn an_app_with_another_config_directory_leaves_a_kept_host() {
        assert_left_running(|home| run_with(home, Some(config(home, "other", None))));
        assert_left_running(|home| run_with(home, Some(config(home, "other", Some(r#"{"keepServing":false}"#)))));
    }

    #[test]
    fn a_host_that_the_app_did_not_start_is_left_alone() {
        let home = Home::new();
        let socket = home.0.join("easl.sock");
        let mut command = easld(&home, "own");
        command.arg("--home").arg(&home.0);
        let mut own = command.spawn().unwrap();
        wait_for_file(&socket);
        // A record that an ended host with the same ID left behind.
        let record = serde_json::json!({"born": "1 2", "config": home.0.join("config").into_os_string(), "program": "old"});
        fs::write(home.0.join(format!("desktop-host.{}", own.id())), record.to_string()).unwrap();
        for keep in [true, false] {
            let daemon = app(&home, keep);
            daemon.tend_with(Ok(easld(&home, "v2")), START_TIMEOUT).unwrap();
            launch(&daemon, &home, "v2");
            daemon.stop();
        }
        assert!(own.try_wait().unwrap().is_none());
        own.kill().unwrap();
        own.wait().unwrap();
    }

    fn assert_reaped(home: &Home) {
        let pid: libc::pid_t = fs::read_to_string(home.0.join("pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: wait only for the fixture child, without requesting a status word.
        let result = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
        let error = io::Error::last_os_error();
        assert_eq!(result, -1);
        assert_eq!(error.raw_os_error(), Some(libc::ECHILD));
    }
}
