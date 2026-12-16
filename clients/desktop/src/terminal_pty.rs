use easl_desktop::{Link, Relay};
use portable_pty::CommandBuilder;
use smol::{Timer, channel::Receiver, future, io::AsyncReadExt, process};
#[cfg(unix)]
use std::path::PathBuf;
use std::time::Duration;

const HOME_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const ATTACH_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const OWNED: &[u8] = b"EASL-OWNED";
pub(crate) const ATTACHED: &[u8] = b"\x1b[2J\x1b[H";
const BOARD_HOME: &str = r#"
board_home() {
    case "$1" in
        '~/'*) socket=$HOME/${1#??} ;;
        /*) socket=$1 ;;
        *) socket=$PWD/$1 ;;
    esac
    home=${socket%/*}
    printf '%s' "${home:-/}"
}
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
    board|local)
        if [ "$mode" = board ]; then
            path=$(board_home "$path")
            home=$(printf '%s' "$path" | LC_ALL=C tr -c 'A-Za-z0-9._-' '_')
        fi
        ZMX_DIR=${path%/}/zmx
        z=$(command -v zmx) || {
            for z in "$HOME/.local/bin/zmx" /opt/homebrew/bin/zmx /usr/local/bin/zmx; do
                [ ! -x "$z" ] || break
            done
        }
        ;;
esac
[ -x "$z" ] || { printf '\n%s\n' 'zmx is not installed on the terminal host'; exit 2; }
[ -d "$ZMX_DIR" ] || { printf '\n%s\n' 'Terminal session is unavailable'; exit 2; }
export ZMX_DIR TERM=xterm-256color COLORTERM=truecolor
unset ZMX_SESSION ZMX_SESSION_PREFIX
labels=$("$z" get "$session" 2>/dev/null) || {
    printf '\n%s\n' 'Terminal session is unavailable'; exit 2;
}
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
printf '\n%s\n' 'Terminal session belongs to another Easl board, instance, or tile'
exit 3
"#;

#[derive(Clone)]
pub(crate) struct TerminalHost(BoardHost);

#[derive(Clone)]
enum BoardHost {
    #[cfg(unix)]
    Local(PathBuf),
    Ssh {
        program: String,
        target: String,
        socket: String,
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
    Local(PathBuf),
    Board(Ssh, String),
    Hosted(Ssh, Home),
}

enum Home {
    Label(String),
    Probe(Ssh, String),
}

pub(crate) struct Attach {
    destination: Destination,
    tile: String,
    owners: Vec<String>,
}

impl TerminalHost {
    pub(crate) fn from_link(link: &Link) -> Option<Self> {
        Some(Self(match link {
            #[cfg(unix)]
            Link::Socket(socket) => BoardHost::Local(socket.clone()),
            Link::Relay(relay) => {
                let (target, socket) = relay.ssh_endpoint()?;
                BoardHost::Ssh {
                    program: relay.program().to_owned(),
                    target: target.to_owned(),
                    socket: socket.to_owned(),
                }
            }
        }))
    }

    pub(crate) fn attach(
        &self,
        board: &str,
        tile: &str,
        hosted: Option<&str>,
        merged: &[String],
    ) -> Result<Attach, String> {
        if !is_id(board) || !is_id(tile) {
            return Err("Terminal board or tile ID is invalid".into());
        }
        let destination = match (&self.0, hosted) {
            #[cfg(unix)]
            (BoardHost::Local(socket), None) => Destination::Local(local_home(socket)?),
            #[cfg(unix)]
            (BoardHost::Local(socket), Some(host)) => Destination::Hosted(
                Ssh::new("ssh", host, true)?,
                Home::Label(home_label(local_home(socket)?.as_os_str().as_encoded_bytes())),
            ),
            (BoardHost::Ssh { program, target, socket }, None) => {
                Destination::Board(Ssh::new(program, target, true)?, socket.clone())
            }
            (BoardHost::Ssh { program, target, socket }, Some(host)) => {
                let ssh = Ssh::new(program, host, true)?;
                let home = match socket.rsplit_once('/').filter(|_| socket.starts_with('/')) {
                    Some((path, _)) => Home::Label(home_label(if path.is_empty() { b"/" } else { path.as_bytes() })),
                    None => Home::Probe(Ssh::new(program, target, false)?, socket.clone()),
                };
                Destination::Hosted(ssh, home)
            }
        };
        Ok(Attach {
            destination,
            tile: tile.to_owned(),
            owners: std::iter::once(board.to_owned())
                .chain(merged.iter().filter(|id| is_id(id)).cloned())
                .collect(),
        })
    }
}

impl Attach {
    pub(super) async fn command(self, stop: &Receiver<()>) -> Result<CommandBuilder, String> {
        let session = format!("canvas-{}", self.tile);
        let script = format!("{BOARD_HOME}{GUARD}");
        let command = match self.destination {
            #[cfg(unix)]
            Destination::Local(home) => {
                if !home.join("zmx").is_dir() {
                    return Err("Terminal session is unavailable".into());
                }
                let label = home_label(home.as_os_str().as_encoded_bytes());
                let mut command = CommandBuilder::new("/bin/sh");
                command.args(["-c", &script, "easl", "local"]);
                command.arg(home);
                command.args([&session, &self.tile, &label]);
                command.args(&self.owners);
                command
            }
            Destination::Board(ssh, socket) => {
                ssh_attach(ssh, &script, ["board", &socket, &session, &self.tile, ""], &self.owners)
            }
            Destination::Hosted(ssh, home) => {
                let label = match home {
                    Home::Label(label) => label,
                    Home::Probe(ssh, socket) => probe_home(ssh, &socket, stop).await?,
                };
                ssh_attach(ssh, &script, ["hosted", "", &session, &self.tile, &label], &self.owners)
            }
        };
        Ok(command)
    }
}

fn ssh_attach(ssh: Ssh, script: &str, args: [&str; 5], owners: &[String]) -> CommandBuilder {
    let mut command = CommandBuilder::new(ssh.program);
    command.args(ssh.args);
    let args: Vec<_> = args.into_iter().chain(owners.iter().map(String::as_str)).collect();
    command.arg(Relay::remote_command(script, &args));
    command
}

#[cfg(unix)]
fn local_home(socket: &std::path::Path) -> Result<PathBuf, String> {
    socket.parent().filter(|path| path.is_absolute()).map(std::path::Path::to_path_buf)
        .ok_or_else(|| "An absolute host socket is required to attach a terminal".into())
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

async fn probe_home(ssh: Ssh, socket: &str, stop: &Receiver<()>) -> Result<String, String> {
    let script = format!("{BOARD_HOME}\nprintf '\\nEASL-HOME=%s\\n' \"$(board_home \"$1\")\"");
    let remote = Relay::remote_command(&script, &[socket]);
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
            return Err(message);
        }
    };
    if !exit.success() {
        return Err(diagnostic(&err).unwrap_or_else(|| format!("SSH home probe exited with {exit}")));
    }
    let home = out.split(|&b| b == b'\n')
        .filter_map(|line| line.strip_prefix(b"EASL-HOME="))
        .next_back()
        .filter(|path| path.starts_with(b"/"))
        .ok_or("SSH home probe did not find the board's home")?;
    Ok(home_label(home))
}

pub(super) fn diagnostic(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes).lines().rev().find_map(|line| {
        let line = line.trim();
        if line.is_empty() || line == "EASL-OWNED" || line.contains('\x1b') {
            return None;
        }
        Some(line.chars().filter(|c| !c.is_control()).take(240).collect())
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::terminal::{Snapshot, Status, TerminalSession};
    use portable_pty::PtySize;
    use smol::channel;
    use std::{fs, path::Path, os::unix::fs::PermissionsExt, sync::atomic::{AtomicUsize, Ordering}, thread, time::Instant};

    const BOARD: &str = "brd_current";
    const MERGED: &str = "brd_old";
    const TILE: &str = "obj_terminal";
    const SOCKET: &str = "~/weird ' $HOME; $(touch injected)/easl.sock";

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
    get) exec cat "$ZMX_DIR/$2.labels" ;;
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
export HOME=$root/$host PATH=$root/$host/.local/bin:/bin:/usr/bin
export ZMX_SESSION=wrong ZMX_SESSION_PREFIX=wrong
cd "$HOME" || exit 1
exec /bin/sh -c "$3"
"#);
            fixture
        }

        fn board_home(&self) -> PathBuf {
            self.0.join("board").join(SOCKET.strip_prefix("~/").unwrap()).parent().unwrap().to_owned()
        }

        fn host(&self, target: &str) -> TerminalHost {
            let ssh = self.0.join("ssh");
            let link = Link::Relay(Relay::ssh(ssh.to_str().unwrap(), target, Some(SOCKET)).unwrap());
            TerminalHost::from_link(&link).unwrap()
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
        let host = TerminalHost::from_link(&Link::Socket("/tmp/easl.sock".into())).unwrap();
        for bad in ["", "-oProxyCommand=id", "user@-host", "host;id", "ssh://host", "a b"] {
            assert!(host.attach(BOARD, TILE, Some(bad), &[]).is_err(), "{bad:?}");
        }
        assert!(host.attach(BOARD, "obj_x;id", None, &[]).is_err());
    }

    #[test]
    fn only_the_owned_remote_session_receives_input_and_cancellation_reaps_it() {
        let fixture = Fixture::new();
        let home = home_label(fixture.board_home().as_os_str().as_encoded_bytes());
        let host = fixture.host("board");
        for (board, instance, tile) in [
            ("brd_unrelated", home.as_str(), TILE),
            (BOARD, "_wrong_home", TILE),
            (BOARD, home.as_str(), "obj_wrong"),
        ] {
            fixture.labels("board", board, instance, tile);
            let (session, receive) = start(host.attach(BOARD, TILE, None, &[]).unwrap());
            let status = wait_for(&session, &receive, |s| !matches!(s.status, Status::Connecting)).status;
            assert!(matches!(status, Status::Unavailable(message) if message.contains("another Easl")));
            session.join();
            assert!(!fixture.0.join("board/attached").exists());
        }
        fixture.labels("board", MERGED, &home, TILE);
        let (session, receive) = start(host.attach(BOARD, TILE, None, &[MERGED.into()]).unwrap());
        let ready = wait_for(&session, &receive, |s| s.screen.contents().contains("initial"));
        assert_eq!(ready.status, Status::Ready);
        assert_eq!(ready.scrollback, 0);
        assert!(!session.scroll(1, 0, 0, gpui::Modifiers::default()));
        assert!(!session.scroll(-1, 0, 0, gpui::Modifiers::default()));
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
        let home = home_label(fixture.board_home().as_os_str().as_encoded_bytes());
        fixture.labels("board", BOARD, &home, TILE);
        fs::write(fixture.board_home().join("zmx/history"), []).unwrap();
        let (session, receive) = start(fixture.host("board").attach(BOARD, TILE, None, &[]).unwrap());
        wait_for(&session, &receive, |s| s.screen.contents().contains("initial"));
        let modifiers = gpui::Modifiers::default();
        assert!(!session.scroll(-1, 0, 0, modifiers));
        assert!(session.scroll(100, 0, 0, modifiers));
        wait_for(&session, &receive, |s| s.screen.contents().starts_with("history-0\n"));
        assert!(!session.scroll(1, 0, 0, modifiers));
        assert!(session.scroll(-100, 0, 0, modifiers));
        wait_for(&session, &receive, |s| s.screen.contents().contains("initial"));
        assert!(!session.scroll(-1, 0, 0, modifiers));
        stop_and_reap(session, &receive, fixture.pid("board/attached"));
    }

    #[test]
    fn hosted_uses_board_ssh_for_tilde_and_terminal_ssh_for_the_attach() {
        let fixture = Fixture::new();
        let home = home_label(fixture.board_home().as_os_str().as_encoded_bytes());
        fixture.labels("hosted", BOARD, &home, TILE);
        let host = fixture.host("board");
        let (session, receive) = start(host.attach(BOARD, TILE, Some("hosted"), &[]).unwrap());
        assert_eq!(wait_for(&session, &receive, |s| !matches!(s.status, Status::Connecting)).status, Status::Ready);
        assert!(!fixture.0.join("board/attached").exists());
        stop_and_reap(session, &receive, fixture.pid("hosted/attached"));
    }

    #[test]
    fn stopping_during_the_home_probe_ends_and_reaps_ssh() {
        let fixture = Fixture::new();
        let host = fixture.host("stalled");
        let (session, receive) = start(host.attach(BOARD, TILE, Some("hosted"), &[]).unwrap());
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
