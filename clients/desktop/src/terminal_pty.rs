use easl_desktop::{Link, Relay};
use portable_pty::CommandBuilder;
use smol::{Timer, channel::Receiver, future, io::AsyncReadExt, process};
use std::ffi::OsString;
use std::time::Duration;

const HOME_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const ATTACH_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const OWNED: &[u8] = b"EASL-OWNED";
pub(crate) const ATTACHED: &[u8] = b"\x1b[2J\x1b[H";
pub(super) const REFUSED: &[u8] = b"EASL-REFUSED";
const HOME_OVERRIDE: &str = "EASL_TERMINAL_HOME";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AttachFailure {
    Permanent(String),
    Transient(String),
}

impl From<String> for AttachFailure {
    fn from(reason: String) -> Self {
        Self::Transient(reason)
    }
}

impl From<&str> for AttachFailure {
    fn from(reason: &str) -> Self {
        reason.to_owned().into()
    }
}

const HOME_CONFIG_EXIT: i32 = 78;
const RESOLVE_HOME: &str = r#"
case "$HOME" in
    /*) printf '\000EASL-HOME=%s/%s\000' "${HOME%/}" "$1" ;;
    *) printf '%s\n' 'Terminal namespace: SSH did not provide an absolute $HOME' >&2; exit 78 ;;
esac
"#;

// `zmx list` includes unescaped command and directory text. Only `get` returns exclusively
// the daemon's labels, so a lookalike field in a listing cannot authorize an attach.
const GUARD: &str = r#"
mode=$1 path=$2 session=$3 tile=$4 home=$5
shift 5
case "$mode" in
    hosted)
        ZMX_DIR=$HOME/.local/state/easl/zmx
        z=$HOME/.local/bin/zmx
        ;;
    board)
        ZMX_DIR=${path%/}/zmx
        z=$(command -v zmx) || {
            for z in "$HOME/.local/bin/zmx" /opt/homebrew/bin/zmx /usr/local/bin/zmx; do
                [ ! -x "$z" ] || break
            done
        }
        ;;
esac
refuse() { printf '\nEASL-REFUSED\n%s\n' "$1"; exit 3; }
[ -d "$ZMX_DIR" ] || refuse 'Terminal namespace: zmx directory is missing on the terminal host'
[ -x "$z" ] || refuse 'zmx is not installed on the terminal host'
export ZMX_DIR TERM=xterm-256color COLORTERM=truecolor
unset ZMX_SESSION ZMX_SESSION_PREFIX
labels=$(
    {
        message=$("$z" get "$session" 2>&1 >&3) || {
            printf '\n%s\n' "${message:-Terminal session is unavailable}" |
                LC_ALL=C tr -d '\000-\010\013-\037\177' |
                LC_ALL=C sed 's/EASL-OWNED/EASL OWNED/g; s/EASL-REFUSED/EASL REFUSED/g; s/^/zmx get: /' >&2
            exit 2
        }
    } 3>&1
) || exit 2
set -f
have_home= have_tile= have_board=
for field in $labels; do
    case "$field" in
        canvas.home=*) have_home=${field#*=} ;;
        canvas.tile=*) have_tile=${field#*=} ;;
        canvas.board=*) have_board=${field#*=} ;;
    esac
done
if [ "$have_home" = "$home" ] && [ "$have_tile" = "$tile" ]; then
    for board in "$@"; do
        if [ "$have_board" = "$board" ]; then
            printf '\nEASL-OWNED\n'
            SHELL=/bin/false ZMX_TRACK_ENV= ZMX_NO_DETACH_KEY=1 exec "$z" attach "$session"
        fi
    done
fi
refuse 'Terminal session belongs to another Easl board, instance, or tile'
"#;

#[derive(Clone)]
pub(crate) struct TerminalHost {
    board: BoardHost,
    legacy_home: Option<OsString>,
}

#[derive(Clone)]
enum BoardHost {
    #[cfg(unix)]
    Local,
    Ssh {
        program: String,
        target: String,
    },
}

struct Ssh {
    program: String,
    args: Vec<String>,
}

impl Ssh {
    fn new(program: &str, target: &str, tty: bool) -> Result<Self, String> {
        Ok(Self {
            program: program.to_owned(),
            args: Relay::terminal_ssh_args(target, tty)?,
        })
    }
}

enum Destination {
    #[cfg(unix)]
    Local,
    Board(Ssh),
    Hosted(Ssh),
}

enum Home {
    Absolute(String),
    Probe(Ssh, String),
}

pub(crate) struct Attach {
    destination: Destination,
    home: Home,
    tile: String,
    owners: Vec<String>,
}

impl TerminalHost {
    pub(crate) fn from_link(link: &Link) -> Option<Self> {
        let board = match link {
            #[cfg(unix)]
            Link::Socket(_) => BoardHost::Local,
            Link::Relay(relay) => {
                let (target, _) = relay.ssh_endpoint()?;
                BoardHost::Ssh {
                    program: relay.program().to_owned(),
                    target: target.to_owned(),
                }
            }
        };
        Some(Self {
            board,
            legacy_home: std::env::var_os(HOME_OVERRIDE),
        })
    }

    pub(crate) fn attach(
        &self,
        board: &str,
        tile: &str,
        hosted: Option<&str>,
        merged: &[String],
        terminal_home: Option<&str>,
    ) -> Result<Attach, String> {
        if !is_id(board) || !is_id(tile) {
            return Err("Terminal board or tile ID is invalid".into());
        }
        let destination = match (&self.board, hosted) {
            #[cfg(unix)]
            (BoardHost::Local, None) => Destination::Local,
            #[cfg(unix)]
            (BoardHost::Local, Some(host)) => Destination::Hosted(Ssh::new("ssh", host, true)?),
            (BoardHost::Ssh { program, target }, None) => {
                Destination::Board(Ssh::new(program, target, true)?)
            }
            (BoardHost::Ssh { program, .. }, Some(host)) => {
                Destination::Hosted(Ssh::new(program, host, true)?)
            }
        };
        let home = self.home(terminal_home)?;
        Ok(Attach {
            destination,
            home,
            tile: tile.to_owned(),
            owners: std::iter::once(board.to_owned())
                .chain(merged.iter().filter(|id| is_id(id)).cloned())
                .collect(),
        })
    }

    fn home(&self, terminal_home: Option<&str>) -> Result<Home, String> {
        if let Some(path) = terminal_home {
            return if absolute_home(path) {
                Ok(Home::Absolute(path.to_owned()))
            } else {
                Err("Terminal namespace: board.get terminalHome is not a valid absolute POSIX path".into())
            };
        }
        let Some(path) = &self.legacy_home else {
            return Err(format!("Terminal namespace: board host did not report terminalHome; configure {HOME_OVERRIDE} in the desktop environment"));
        };
        if let Some(path) = path.to_str() {
            if absolute_home(path) {
                return Ok(Home::Absolute(path.to_owned()));
            }
            if let BoardHost::Ssh { program, target } = &self.board
                && let Some(relative) = path.strip_prefix("~/")
                && !relative.is_empty()
                && !relative.chars().any(char::is_control)
            {
                return Ok(Home::Probe(Ssh::new(program, target, false)?, relative.to_owned()));
            }
        }
        Err(format!("Terminal namespace: {HOME_OVERRIDE} must be an absolute POSIX path, or ~/path with an explicit SSH board link"))
    }
}

impl Attach {
    pub(super) async fn command(self, stop: &Receiver<()>) -> Result<CommandBuilder, AttachFailure> {
        let home = match self.home {
            Home::Absolute(path) => path,
            Home::Probe(ssh, relative) => probe_home(ssh, &relative, stop).await?,
        };
        let label = home_label(home.as_bytes());
        let session = format!("canvas-{}", self.tile);
        let board = ["board", &home, &session, &self.tile, &label];
        let command = match self.destination {
            #[cfg(unix)]
            Destination::Local => {
                let mut command = CommandBuilder::new("/bin/sh");
                command.args(["-c", GUARD, "easl"]);
                command.args(board);
                command.args(&self.owners);
                command
            }
            Destination::Board(ssh) => ssh_attach(ssh, board, &self.owners),
            Destination::Hosted(ssh) => {
                ssh_attach(ssh, ["hosted", "", &session, &self.tile, &label], &self.owners)
            }
        };
        Ok(command)
    }
}

fn ssh_attach(ssh: Ssh, args: [&str; 5], owners: &[String]) -> CommandBuilder {
    let mut command = CommandBuilder::new(ssh.program);
    command.args(ssh.args);
    let args: Vec<_> = args.into_iter().chain(owners.iter().map(String::as_str)).collect();
    command.arg(Relay::remote_command(GUARD, &args));
    command
}

fn absolute_home(path: &str) -> bool {
    path.starts_with('/') && !path.chars().any(char::is_control)
}

fn home_label(path: &[u8]) -> String {
    path.iter().map(|&b| {
        if b.is_ascii_alphanumeric() || b"._-".contains(&b) { b as char } else { '_' }
    }).collect()
}

fn is_id(id: &str) -> bool {
    id.split_once('_').is_some_and(|(prefix, value)| {
        !prefix.is_empty() && prefix.bytes().all(|b| b.is_ascii_lowercase())
            && !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn home_probe_command(ssh: Ssh, relative: &str) -> std::process::Command {
    let remote = Relay::remote_command(RESOLVE_HOME, &[relative]);
    let mut command = std::process::Command::new(ssh.program);
    command.args(ssh.args).arg(remote);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

async fn probe_home(ssh: Ssh, relative: &str, stop: &Receiver<()>) -> Result<String, AttachFailure> {
    let command = home_probe_command(ssh, relative);
    let mut child = process::Command::from(command)
        .stdin(process::Stdio::null())
        .stdout(process::Stdio::piped())
        .stderr(process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| format!("Start SSH home probe: {err}"))?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut stdout = child.stdout.take().expect("stdout is piped").take(8192);
    let mut stderr = child.stderr.take().expect("stderr is piped").take(8192);
    let result = future::or(
        async {
            let _ = stop.recv().await;
            Err("Terminal attach stopped".to_owned())
        },
        future::or(
            async {
                let (read_out, read_err) = future::zip(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err)).await;
                read_out.and(read_err).map_err(|err| format!("Read SSH home probe: {err}"))?;
                if out.len() == 8192 || err.len() == 8192 {
                    return Err("SSH home probe produced too much output".into());
                }
                child.status().await.map_err(|err| format!("Wait for SSH home probe: {err}"))
            },
            async {
                Timer::after(HOME_PROBE_TIMEOUT).await;
                Err("SSH home probe timed out".into())
            },
        ),
    ).await;
    let exit = match result {
        Ok(exit) => exit,
        Err(message) => {
            #[cfg(unix)]
            // The probe owns a separate process group, including any SSH proxy command.
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL); }
            let _ = child.kill();
            drop((stdout, stderr));
            let _ = child.status().await;
            return Err(message.into());
        }
    };
    if !exit.success() {
        let reason = diagnostic(&err).unwrap_or_else(|| format!("SSH home probe exited with {exit}"));
        return Err(if exit.code() == Some(HOME_CONFIG_EXIT) {
            AttachFailure::Permanent(reason)
        } else {
            AttachFailure::Transient(reason)
        });
    }
    out.rsplit(|&b| b == 0)
        .skip(1)
        .find_map(|field| field.strip_prefix(b"EASL-HOME="))
        .and_then(|path| std::str::from_utf8(path).ok())
        .filter(|path| absolute_home(path))
        .map(str::to_owned)
        .ok_or_else(|| AttachFailure::Permanent("Terminal namespace: SSH did not resolve an absolute board home".into()))
}

pub(super) fn diagnostic(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes).lines().rev().find_map(|line| {
        let line = line.trim();
        if line.is_empty() || line.as_bytes() == OWNED || line.as_bytes() == REFUSED || line.contains('\x1b') {
            return None;
        }
        Some(line.chars().filter(|c| !c.is_control()).take(240).collect())
    })
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;
    use crate::terminal::{Snapshot, Status, TerminalSession};
    use portable_pty::PtySize;
    use smol::channel;
    use std::{fs, path::{Path, PathBuf}, os::unix::fs::PermissionsExt, sync::atomic::{AtomicUsize, Ordering}, thread, time::Instant};

    const BOARD: &str = "brd_current";
    const MERGED: &str = "brd_old";
    const TILE: &str = "obj_terminal";
    const SOCKET: &str = "~/separate-socket/easl.sock";
    const RELATIVE_HOME: &str = "~/weird ' $HOME; $(touch injected)";

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "easl-terminal-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&root).unwrap();
            let fixture = Self(root);
            for host in ["board", "hosted"] {
                let home = fixture.0.join(host);
                fs::create_dir_all(home.join(".local/bin")).unwrap();
                script(&home.join(".local/bin/zmx"), r#"#!/bin/sh
case "$1" in
    get)
        if [ -f "$ZMX_DIR/error" ]; then
            cat "$ZMX_DIR/error" >&2
            exit 1
        fi
        if [ -f "$ZMX_DIR/warning" ]; then cat "$ZMX_DIR/warning" >&2; fi
        exec cat "$ZMX_DIR/$2.labels"
        ;;
    attach)
        printf '%s\n' "$$" > "$HOME/attached"
        printf '%s\n' "$SHELL:$TERM:$COLORTERM:$ZMX_SESSION:$ZMX_SESSION_PREFIX" > "$HOME/environment"
        stty raw -echo
        printf '\033[2J\033[H'
        if [ -f "$ZMX_DIR/history" ]; then
            i=0
            while [ "$i" -lt 30 ]; do
                printf 'history-%s\r\n' "$i"
                i=$((i + 1))
            done
        fi
        printf 'initial\r\n'
        dd bs=1 count=1 of="$HOME/input" 2>/dev/null
        printf 'blocked'
        exec sleep 60
        ;;
esac
exit 1
"#);
            }
            script(&fixture.0.join("ssh"), r#"#!/bin/sh
while [ "$#" -gt 0 ] && [ "$1" != -- ]; do shift; done
[ $# -eq 3 ] || exit 1
host=$2
root=${0%/*}
if [ "$host" = stalled ]; then
    printf '%s\n' "$$" > "$root/probe"
    exec sleep 60
fi
if [ "$host" = relative-home ]; then
    HOME=relative exec /bin/sh -c "$3"
fi
export HOME=$root/$host PATH=$root/$host/.local/bin:/bin:/usr/bin
export ZMX_SESSION=wrong ZMX_SESSION_PREFIX=wrong
cd "$HOME" || exit 1
exec /bin/sh -c "$3"
"#);
            fixture
        }

        fn board_home(&self) -> PathBuf {
            self.0.join("board").join(RELATIVE_HOME.strip_prefix("~/").unwrap())
        }

        fn host(&self, target: &str) -> TerminalHost {
            let ssh = self.0.join("ssh");
            let link = Link::Relay(Relay::ssh(ssh.to_str().unwrap(), target, Some(SOCKET)).unwrap());
            let mut host = TerminalHost::from_link(&link).unwrap();
            host.legacy_home = None;
            host
        }

        fn labels(&self, target: &str, board: &str, home: &str, tile: &str) {
            let zmx = match target {
                "hosted" => self.0.join("hosted/.local/state/easl/zmx"),
                _ => self.board_home().join("zmx"),
            };
            fs::create_dir_all(&zmx).unwrap();
            fs::write(zmx.join(format!("canvas-{TILE}.labels")),
                format!("canvas.home={home} canvas.board={board} canvas.tile={tile}")).unwrap();
        }

        fn pid(&self, path: &str) -> libc::pid_t {
            fs::read_to_string(self.0.join(path)).unwrap().trim().parse().unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn script(path: &Path, contents: &str) {
        fs::write(path, contents).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn start(attach: Attach) -> (TerminalSession, Receiver<()>) {
        let (wake, receive) = channel::bounded(1);
        (TerminalSession::start(attach, PtySize::default(), wake).unwrap(), receive)
    }

    fn wait_for(session: &TerminalSession, receive: &Receiver<()>, want: impl Fn(&Snapshot) -> bool) -> Snapshot {
        smol::block_on(future::or(async {
            loop {
                let snapshot = session.snapshot();
                if want(&snapshot) {
                    return snapshot;
                }
                receive.recv().await.unwrap();
            }
        }, async {
            Timer::after(Duration::from_secs(3)).await;
            panic!("terminal state did not arrive: {:?}", session.snapshot().status);
        }))
    }

    pub(crate) fn wrong_owner_session() -> TerminalSession {
        let fixture = Fixture::new();
        fixture.labels("board", BOARD, "_wrong_home", TILE);
        let attach = fixture.host("board")
            .attach(BOARD, TILE, None, &[], fixture.board_home().to_str()).unwrap();
        let (session, receive) = start(attach);
        wait_for(&session, &receive, |_| session.is_finished());
        session
    }

    fn stop_and_reap(session: TerminalSession, receive: &Receiver<()>, pid: libc::pid_t) {
        session.stop();
        smol::block_on(future::or(async {
            while !session.is_finished() {
                receive.recv().await.unwrap();
            }
        }, async {
            Timer::after(Duration::from_secs(3)).await;
            panic!("terminal worker did not stop");
        }));
        session.join();
        let mut status = 0;
        // The terminated SSH/attach client was waited, not left as a running or zombie child.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) }, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
    }

    #[test]
    fn ssh_targets_and_board_ids_cannot_turn_into_commands_or_fallbacks() {
        let arbitrary = Relay::command("ssh -T host nc -U -N /tmp/easl.sock").unwrap();
        assert!(TerminalHost::from_link(&Link::Relay(arbitrary)).is_none());
        let mut host = TerminalHost::from_link(&Link::Socket("/tmp/easl.sock".into())).unwrap();
        host.legacy_home = None;
        for bad in ["", "-oProxyCommand=id", "user@-host", "host;id", "ssh://host", "a b"] {
            assert!(host.attach(BOARD, TILE, Some(bad), &[], Some("/board")).is_err(), "{bad:?}");
        }
        assert!(host.attach(BOARD, "obj_x;id", None, &[], Some("/board")).is_err());
    }

    #[test]
    fn local_terminal_uses_board_home_not_the_socket_parent_or_legacy_override() {
        let fixture = Fixture::new();
        let path = fixture.board_home();
        let home = home_label(path.as_os_str().as_encoded_bytes());
        fixture.labels("board", BOARD, &home, TILE);
        let programs = fixture.0.join("board/.local/bin");
        script(&programs.join("zmx"), r#"#!/bin/sh
case "$1" in
    get) exec cat "$ZMX_DIR/$2.labels" ;;
    attach) printf '%s\n' "$ZMX_DIR" ;;
esac
"#);
        let mut host = TerminalHost::from_link(&Link::Socket(fixture.0.join("easl.sock"))).unwrap();
        for (override_path, advertised_home) in [
            ("/wrong/home", path.to_str()),
            (path.to_str().unwrap(), None),
        ] {
            host.legacy_home = Some(override_path.into());
            let (_stop, receive) = channel::bounded(1);
            let attach = host.attach(BOARD, TILE, None, &[], advertised_home).unwrap();
            let command = smol::block_on(attach.command(&receive)).unwrap();
            let argv = command.get_argv();
            let output = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .env("PATH", format!("{}:/bin:/usr/bin", programs.display()))
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("\nEASL-OWNED\n{}/zmx\n", path.display())
            );
        }
    }

    #[test]
    fn terminal_home_requires_authoritative_metadata_or_an_explicit_valid_override() {
        let fixture = Fixture::new();
        let mut remote = fixture.host("board");
        let mut local = TerminalHost::from_link(&Link::Socket(fixture.0.join("easl.sock"))).unwrap();
        local.legacy_home = None;
        for host in [&local, &remote] {
            let error = host.attach(BOARD, TILE, None, &[], None).err().unwrap();
            assert!(error.contains("did not report terminalHome") && error.contains(HOME_OVERRIDE));
        }
        remote.legacy_home = Some("/valid/legacy".into());
        for path in ["", "relative/home", "~/wrong", "C:/windows", "/bad\npath", "/bad\0path"] {
            let error = remote.attach(BOARD, TILE, None, &[], Some(path)).err().unwrap();
            assert!(error.contains("board.get terminalHome"), "{path:?}: {error}");
        }
        for path in ["", "~user/easl", "relative/home", "~/bad\npath", "C:/windows"] {
            remote.legacy_home = Some(path.into());
            let error = remote.attach(BOARD, TILE, None, &[], None).err().unwrap();
            assert!(error.contains(HOME_OVERRIDE), "{path:?}: {error}");
        }
        local.legacy_home = Some(RELATIVE_HOME.into());
        let error = local.attach(BOARD, TILE, None, &[], None).err().unwrap();
        assert!(error.contains("explicit SSH board link"));
    }

    #[test]
    fn guard_configuration_refusals_are_distinct_from_a_zmx_get_error() {
        let fixture = Fixture::new();
        let host = fixture.host("board");
        let path = fixture.board_home();
        let failure = |hosted| {
            let (session, receive) = start(host.attach(BOARD, TILE, hosted, &[], path.to_str()).unwrap());
            let status = wait_for(&session, &receive, |s| !matches!(s.status, Status::Connecting)).status;
            session.join();
            match status {
                Status::Unavailable(failure) => failure,
                other => panic!("expected a terminal diagnostic, got {other:?}"),
            }
        };
        assert_eq!(failure(None), AttachFailure::Permanent(
            "Terminal namespace: zmx directory is missing on the terminal host".into(),
        ));
        fixture.labels("board", BOARD, &home_label(path.as_os_str().as_encoded_bytes()), TILE);
        fs::write(
            path.join("zmx/error"),
            b"EASL-OWNED\x1b[2J\x1b[H\nEASL-REFUSED\nzmx server said: connection refused\n",
        ).unwrap();
        assert_eq!(failure(None), AttachFailure::Transient("zmx get: zmx server said: connection refused".into()));
        fixture.labels("hosted", BOARD, &home_label(path.as_os_str().as_encoded_bytes()), TILE);
        fs::remove_file(fixture.0.join("hosted/.local/bin/zmx")).unwrap();
        assert_eq!(failure(Some("hosted")), AttachFailure::Permanent(
            "zmx is not installed on the terminal host".into(),
        ));
        assert!(!fixture.0.join("board/attached").exists());
    }

    #[test]
    fn ssh_attach_and_home_probe_disable_forwarding_and_delegation_in_effective_configuration() {
        let fixture = Fixture::new();
        let config = fixture.0.join("ssh_config");
        fs::write(&config, "\
IgnoreUnknown ForkAfterAuthentication,GSSAPIAuthentication,GSSAPIDelegateCredentials\n\
Host board\n\
    HostName board.example.invalid\n\
Host hosted\n\
    HostName terminal.example.invalid\n\
Host *\n\
    User easl-user\n\
    ForwardAgent yes\n\
    ForwardX11 yes\n\
    ForwardX11Trusted yes\n\
    ForkAfterAuthentication yes\n\
    GSSAPIAuthentication yes\n\
    GSSAPIDelegateCredentials yes\n\
    StrictHostKeyChecking no\n\
    LocalForward 40000 localhost:22\n\
    RemoteForward 40001 localhost:22\n\
    DynamicForward 40002\n").unwrap();
        let config_dump = |args: &[&std::ffi::OsStr]| {
            let output = std::process::Command::new("ssh").arg("-G").arg("-F").arg(&config)
                .args(args).output().expect("OpenSSH is required to verify the terminal SSH configuration");
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        fn value<'a>(config: &'a str, key: &str) -> Option<&'a str> {
            config.lines().filter_map(|line| line.split_once(' '))
                .find_map(|(name, value)| (name == key).then_some(value))
        }
        let baseline = config_dump(&["board".as_ref(), "true".as_ref()]);
        let (mut host, (_stop, receive)) = (fixture.host("board"), channel::bounded(1));
        let attach = host.attach(BOARD, TILE, Some("hosted"), &[], Some("/board/home")).unwrap();
        let command = smol::block_on(attach.command(&receive)).unwrap();
        host.legacy_home = Some(RELATIVE_HOME.into());
        let attach = host.attach(BOARD, TILE, Some("hosted"), &[], None).unwrap();
        let Home::Probe(ssh, relative) = attach.home else {
            panic!("expected an SSH board home probe");
        };
        let probe = home_probe_command(ssh, &relative);
        for (args, hostname, tty) in [
            (command.get_argv()[1..].iter().map(OsString::as_os_str).collect::<Vec<_>>(),
                "terminal.example.invalid", "force"),
            (probe.get_args().collect(), "board.example.invalid", "no"),
        ] {
            let ignores = args.windows(2).position(|pair| {
                pair[0] == "-o" && pair[1] == "IgnoreUnknown=ForkAfterAuthentication,GSSAPIDelegateCredentials"
            }).expect("terminal SSH must accept clients that lack these options");
            for option in ["ForkAfterAuthentication=no", "GSSAPIDelegateCredentials=no"] {
                let position = args.windows(2).position(|pair| pair[0] == "-o" && pair[1] == option);
                assert!(position.is_some_and(|position| ignores < position), "IgnoreUnknown must precede -o {option}");
            }
            let effective = config_dump(&args);
            let get = |key| value(&effective, key);
            for key in ["forkafterauthentication", "gssapidelegatecredentials"] {
                if let Some(configured) = value(&baseline, key) {
                    assert_eq!(configured, "yes", "{key}");
                    assert_eq!(get(key), Some("no"), "{key}");
                } else {
                    assert_eq!(get(key), None, "{key} is not supported by this ssh");
                }
                eprintln!("{hostname} {key}: configured {:?}, terminal {:?}", value(&baseline, key), get(key));
            }
            assert_eq!(get("gssapiauthentication"), value(&baseline, "gssapiauthentication"));
            eprintln!("{hostname} gssapiauthentication: {:?}", get("gssapiauthentication"));
            for (key, expected) in [
                ("hostname", hostname), ("user", "easl-user"),
                ("clearallforwardings", "yes"), ("forwardagent", "no"), ("forwardx11", "no"),
                ("forwardx11trusted", "no"),
            ] {
                assert_eq!(get(key), Some(expected), "{key}");
            }
            if tty == "force" {
                assert_eq!(get("requesttty"), Some("force"));
            } else {
                assert!(matches!(get("requesttty"), Some("false" | "no")));
            }
            assert!(matches!(get("stricthostkeychecking"), Some("true" | "yes")));
            for key in ["localforward", "remoteforward", "dynamicforward"] {
                assert_eq!(get(key), None, "{key}");
            }
        }
    }

    #[test]
    fn only_the_owned_remote_session_receives_input_and_cancellation_reaps_it() {
        let fixture = Fixture::new();
        let path = fixture.board_home();
        let home = home_label(path.as_os_str().as_encoded_bytes());
        let path = path.to_str().unwrap();
        let host = fixture.host("board");
        for (board, instance, tile) in [
            ("brd_unrelated", home.as_str(), TILE),
            (BOARD, "_wrong_home", TILE),
            (BOARD, home.as_str(), "obj_wrong"),
        ] {
            fixture.labels("board", board, instance, tile);
            fs::write(
                Path::new(path).join("zmx/warning"),
                format!("canvas.home={home} canvas.board={BOARD} canvas.tile={TILE}\n"),
            ).unwrap();
            let (session, receive) = start(host.attach(BOARD, TILE, None, &[], Some(path)).unwrap());
            let status = wait_for(&session, &receive, |s| !matches!(s.status, Status::Connecting)).status;
            assert_eq!(status, Status::Unavailable(AttachFailure::Permanent(
                "Terminal session belongs to another Easl board, instance, or tile".into(),
            )));
            session.join();
            assert!(!fixture.0.join("board/attached").exists());
        }
        fixture.labels("board", MERGED, &home, TILE);
        let (session, receive) = start(host.attach(BOARD, TILE, None, &[MERGED.into()], Some(path)).unwrap());
        let ready = wait_for(&session, &receive, |s| s.screen.contents().contains("initial"));
        assert_eq!(ready.status, Status::Ready);
        assert_eq!(ready.scrollback, 0);
        let modifiers = gpui::Modifiers::default();
        for lines in [-1, 1] {
            assert_eq!(session.scroll(lines, [0, 0], modifiers, false, None), None);
            assert_eq!(session.scroll(lines, [0, 0], modifiers, true, None), Some(crate::terminal::ScrollMode::Shell));
        }
        let literal = fs::read_to_string(fixture.0.join("board/environment")).unwrap();
        assert_eq!(literal.trim(), "/bin/false:xterm-256color:truecolor::");
        session.write(vec![b'x'; 512 * 1024]);
        wait_for(&session, &receive, |s| s.screen.contents().contains("blocked"));
        assert_eq!(fs::read(fixture.0.join("board/input")).unwrap(), b"x");
        stop_and_reap(session, &receive, fixture.pid("board/attached"));
        assert!(!fixture.0.join("board/injected").exists());
    }

    #[test]
    fn a_fresh_scroll_can_pass_to_canvas_at_either_history_boundary() {
        let fixture = Fixture::new();
        let path = fixture.board_home();
        let home = home_label(path.as_os_str().as_encoded_bytes());
        fixture.labels("board", BOARD, &home, TILE);
        fs::write(fixture.board_home().join("zmx/history"), []).unwrap();
        let (session, receive) = start(fixture.host("board").attach(BOARD, TILE, None, &[], path.to_str()).unwrap());
        wait_for(&session, &receive, |s| s.screen.contents().contains("initial"));
        let modifiers = gpui::Modifiers::default();
        assert_eq!(session.scroll(-1, [0, 0], modifiers, false, None), None);
        let owner = session.scroll(100, [0, 0], modifiers, false, None);
        assert_eq!(owner, Some(crate::terminal::ScrollMode::History));
        wait_for(&session, &receive, |s| s.screen.contents().starts_with("history-0\n"));
        assert_eq!(session.scroll(1, [0, 0], modifiers, false, None), None);
        assert_eq!(session.scroll(1, [0, 0], modifiers, false, owner), owner);
        assert_eq!(session.scroll(-100, [0, 0], modifiers, false, owner), owner);
        wait_for(&session, &receive, |s| s.screen.contents().contains("initial"));
        assert_eq!(session.scroll(-1, [0, 0], modifiers, false, None), None);
        stop_and_reap(session, &receive, fixture.pid("board/attached"));
    }

    #[test]
    fn hosted_uses_board_ssh_to_expand_the_override_and_terminal_ssh_to_attach() {
        let fixture = Fixture::new();
        let path = fixture.board_home();
        let home = home_label(path.as_os_str().as_encoded_bytes());
        fixture.labels("hosted", BOARD, &home, TILE);
        for (board, advertised_home) in [("board", None), ("stalled", path.to_str())] {
            let mut host = fixture.host(board);
            host.legacy_home = Some(RELATIVE_HOME.into());
            let (session, receive) = start(host.attach(BOARD, TILE, Some("hosted"), &[], advertised_home).unwrap());
            assert_eq!(wait_for(&session, &receive, |s| !matches!(s.status, Status::Connecting)).status, Status::Ready);
            stop_and_reap(session, &receive, fixture.pid("hosted/attached"));
        }
        assert!(!fixture.0.join("board/attached").exists());
        assert!(!fixture.0.join("probe").exists());
    }

    #[test]
    fn invalid_home_from_ssh_probe_is_permanent() {
        let fixture = Fixture::new();
        let mut host = fixture.host("relative-home");
        host.legacy_home = Some(RELATIVE_HOME.into());
        let (session, receive) = start(host.attach(BOARD, TILE, Some("hosted"), &[], None).unwrap());
        let status = wait_for(&session, &receive, |s| !matches!(s.status, Status::Connecting)).status;
        session.join();
        assert_eq!(status, Status::Unavailable(AttachFailure::Permanent(
            "Terminal namespace: SSH did not provide an absolute $HOME".into(),
        )));
        assert!(!fixture.0.join("hosted/attached").exists());
    }

    #[test]
    fn stopping_during_the_home_probe_ends_and_reaps_ssh() {
        let fixture = Fixture::new();
        let mut host = fixture.host("stalled");
        host.legacy_home = Some(RELATIVE_HOME.into());
        let (session, receive) = start(host.attach(BOARD, TILE, Some("hosted"), &[], None).unwrap());
        let deadline = Instant::now() + Duration::from_secs(3);
        let path = fixture.0.join("probe");
        while !fs::read_to_string(&path).is_ok_and(|pid| pid.trim().parse::<libc::pid_t>().is_ok()) {
            assert!(Instant::now() < deadline, "fixture SSH did not start");
            thread::sleep(Duration::from_millis(2));
        }
        stop_and_reap(session, &receive, fixture.pid("probe"));
        assert!(!fixture.0.join("hosted/attached").exists());
    }
}
