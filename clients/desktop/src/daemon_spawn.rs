use smol::process::Child;
#[cfg(unix)]
use std::{
    env,
    ffi::OsStr,
    fs, io,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        process::CommandExt,
    },
    path::PathBuf,
};
use std::{
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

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
    // Serialize launches, but let quit interrupt the one waiting for a socket.
    child: Mutex<Option<Child>>,
    stopped: AtomicBool,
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
        // Even if the app crashes: easl.app could not open while an easld has the boards.
        command.arg("--with-parent");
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

    fn launch(
        &self,
        socket: &Path,
        command: Result<Command, String>,
        timeout: Duration,
    ) -> Result<(), String> {
        let mut owned = self.0.child.lock().unwrap();
        self.check_running()?;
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
        bundle::prepare(&mut command);
        self.check_running()?;
        let stdin = if cfg!(windows) { Stdio::piped() } else { Stdio::null() };
        let mut child = smol::process::Command::from(command)
            .stdin(stdin)
            .stdout(Stdio::null())
            .kill_on_drop(cfg!(unix))
            .spawn()
            .map_err(|err| format!("Can't start easld: {err}. Check EASL_DAEMON_BIN."))?;
        match self.wait_ready(&mut child, socket, timeout) {
            Ok(()) => {
                *owned = Some(child);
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
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            self.check_running()?;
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
        if let Some(child) = self.0.child.lock().unwrap().take() {
            terminate(child);
        }
    }
}

#[cfg(unix)]
fn terminate(mut child: Child) {
    // easld drains requests for up to two seconds before flushing the boards.
    for (signal, grace) in [
        (libc::SIGTERM, Duration::from_secs(3)),
        (libc::SIGKILL, Duration::from_millis(250)),
    ] {
        if !matches!(child.try_status(), Ok(None)) {
            return;
        }
        // SAFETY: the unreaped child reserves its positive PID. Never signal its group.
        unsafe { libc::kill(child.id() as libc::pid_t, signal) };
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            thread::sleep(POLL);
            if !matches!(child.try_status(), Ok(None)) {
                return;
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        os::unix::{fs::PermissionsExt, net::UnixListener},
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
