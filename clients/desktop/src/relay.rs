//! A relay: a process whose stdin and stdout carry the host's API. `--ssh` builds the one the Mac
//! app uses for remote boards (`RemoteHost.relayArguments`): the host's socket relayed by
//! `ssh <target> nc -U [-N] <socket>`.

use super::{TransportError, io_error};
use smol::{
    Timer, future,
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
};
use std::{
    future::Future,
    io,
    net::Ipv6Addr,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

#[cfg(unix)]
#[path = "relay/unix.rs"]
mod unix;
#[cfg(unix)]
use unix::Scope;
#[cfg(all(target_os = "linux", feature = "viewer"))]
pub use unix::{Scope as LinuxProcessGroup, spawn_group_leader};
#[cfg(windows)]
#[path = "relay/windows.rs"]
mod windows;
#[cfg(windows)]
use windows::Scope;

/// The host's socket unless `--host-socket` names another, in the remote `$HOME`.
const HOST_SOCKET: &str = "~/.local/state/easl/easl.sock";
// Match RemoteHost.ncHasShutdown: Apple's -N takes a probe count, not an EOF shutdown.
// Probe in the same SSH session, without consuming any of the board protocol on stdin.
const NC_SHUTDOWN: &str =
    r#"$(nc -h </dev/null 2>&1 | grep -q "^[[:space:]]*-N[[:space:]].*EOF" && echo -N)"#;
/// Never prompt (there's no terminal to answer in), give up on an unreachable host in 10 s, and
/// notice a dead link in 30 s instead of waiting for TCP.
const SSH_OPTIONS: [&str; 8] = [
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=10",
    "-o",
    "ServerAliveInterval=10",
    "-o",
    "ServerAliveCountMax=3",
];
/// Finds the regular file `$2`, resolved against the root `$1` that it must be inside, as `$file`.
#[cfg(feature = "viewer")]
const CONFINED_FILE: &str = r#"root=$(cd -P -- "$1" && pwd -P) || exit 3
case $2 in /*) file=$2 ;; *) file=$root/$2 ;; esac
[ ! -L "$file" ] || file=$(readlink -f -- "$file") || exit 3
folder=$(cd -P -- "$(dirname -- "$file")" && pwd -P) || exit 3
file=${folder%/}/$(basename -- "$file")
case $file in "${root%/}"/*) ;; *) exit 3 ;; esac
[ -f "$file" ] && [ ! -L "$file" ] || exit 3
"#;
/// Puts the real directory `$2` in `$1` in place of `$1`, and `$3` in place of `$2`. It must be in
/// the board's own directory `$1` or in a worktree of its repository. A linked worktree counts only
/// where the repository lists it, as `web_files::repository` has it.
#[cfg(feature = "viewer")]
const BOARD_ROOT: &str = r#"board=$(cd -P -- "$1" && pwd -P) || exit 3
root=$(cd -P -- "$2" && pwd -P) || exit 3
repository() {
  dir=${1%/}
  while [ ! -e "$dir/.git" ] && [ ! -L "$dir/.git" ]; do
    [ -n "$dir" ] || return 1
    dir=${dir%/*}
  done
  [ ! -L "$dir/.git" ] || return 1
  if [ -d "$dir/.git" ]; then printf '%s\n' "$dir/.git"; return; fi
  [ -f "$dir/.git" ] || return 1
  git=$(head -c 4096 < "$dir/.git" | sed -n 's/^gitdir: *//p')
  git=$(cd -P -- "$dir/" && cd -P -- "$git" && pwd -P) && [ -f "$git/gitdir" ] || return 1
  listed=$(head -c 4096 < "$git/gitdir")
  listed=$(cd -P -- "$git" && cd -P -- "${listed%/*}" && pwd -P)/${listed##*/}
  worktrees=${git%/*}
  [ "$listed" = "$dir/.git" ] && [ "${worktrees##*/}" = worktrees ] && printf '%s\n' "${worktrees%/*}"
}
case $root/ in
  "${board%/}/"*) ;;
  *) shared=$(repository "$root") && [ "$shared" = "$(repository "$board")" ] || exit 3 ;;
esac
set -- "$root" "$3"
"#;
/// Opens `$file` once, and goes on only if what is open is in the root `$1`: by its path where
/// there is a `/proc`, else because a directory in there has that very file. The script enters that
/// directory, as a path could turn into another between two looks, and asks where it is with
/// `/bin/pwd`, as a shell's own may repeat what it was told.
/// Then a line with its size and a stamp of that very version, and its bytes.
#[cfg(feature = "viewer")]
const OPENED_FILE: &str = r#"[ "$root" = "$1" ] || exit 3
exec 5< "$file" || exit 3
if [ -e /proc/self/fd ]; then
  place=$(readlink /proc/self/fd/0 <&5) || exit 3
else
  cd -P -- "${file%/*}/" && place=$(/bin/pwd -P)/ || exit 3
  open=$(stat -f '%d:%i' <&5) && [ "$(stat -f '%d:%i' "./${file##*/}")" = "$open" ] || exit 3
fi
case $place in "${root%/}"/*) ;; *) exit 3 ;; esac
{ stat -L -c '%s %y %z %i' /proc/self/fd/0 || stat -f '%z %Fm %Fc %i'; } <&5 2>/dev/null || exit 3
"#;
/// Says in a line which machine it runs on, and in which of the networks there: a container has its own ports.
#[cfg(feature = "viewer")]
pub(super) const MACHINE: &str = r#"echo $({ cat /proc/sys/kernel/random/boot_id && readlink /proc/self/ns/net || sysctl -n kern.bootsessionuuid; } 2>/dev/null)"#;
/// How long a relay that ended the link has to exit by itself, and then for its stderr to end.
const GRACE: Duration = Duration::from_millis(500);
#[cfg(not(target_os = "macos"))]
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(not(target_os = "macos"))]
const DRAIN_POLL: Duration = Duration::from_millis(10);
/// The end of a relay's stderr kept for a diagnostic: room for ssh's last words, never a flood.
const STDERR_TAIL: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Relay {
    program: String,
    args: Vec<String>,
    ssh_endpoint: Option<(String, String)>,
}

impl Relay {
    /// `program` (normally `ssh`, found on `PATH`) relaying `target`'s socket over its stdio.
    /// Without `host_socket`, the socket is the host's `~/.local/state/easl/easl.sock`; a `~/`
    /// prefix is the remote `$HOME`.
    pub fn ssh(program: &str, target: &str, host_socket: Option<&str>) -> Result<Self, String> {
        check_target(target, false)?;
        let host_socket = host_socket.unwrap_or(HOST_SOCKET);
        let socket = remote_path(host_socket)?;
        let mut args = vec!["-T".to_owned()];
        args.extend(SSH_OPTIONS.map(str::to_owned));
        args.extend(["--", target, "nc", "-U", NC_SHUTDOWN, &socket].map(str::to_owned));
        Ok(Self {
            program: program.to_owned(),
            args,
            ssh_endpoint: Some((target.to_owned(), host_socket.to_owned())),
        })
    }

    /// Only an explicit `--ssh` link carries a trusted board endpoint. An arbitrary relay's
    /// command line cannot tell the desktop where to look for that board's terminals.
    pub fn ssh_endpoint(&self) -> Option<(&str, &str)> {
        self.ssh_endpoint
            .as_ref()
            .map(|(target, socket)| (target.as_str(), socket.as_str()))
    }

    /// The same SSH link running a script that writes out the image `path` under the board's
    /// `root`, instead of one that relays the socket.
    #[cfg(feature = "viewer")]
    pub(super) fn image_file(&self, root: &str, path: &str) -> Option<Self> {
        self.running(read_image_command(root, path))
    }

    /// The same SSH link running `command` on the host. None over a custom relay.
    #[cfg(feature = "viewer")]
    pub(super) fn running(&self, command: String) -> Option<Self> {
        self.ssh_endpoint()?;
        let target = self.args.iter().position(|arg| arg == "--")? + 1;
        let mut args = self.args[..=target].to_vec();
        args.push(command);
        Some(Self { program: self.program.clone(), args, ssh_endpoint: None })
    }

    /// The same SSH link leading `port` of this machine's loopback to the host's. Its command says on which
    /// [`MACHINE`] it runs once the port is there, and ends with its stdin, and so with this app however that
    /// ends, which `ssh -N` would outlive.
    #[cfg(feature = "viewer")]
    pub(super) fn forwarding(&self, port: u16) -> Option<Self> {
        let mut forwarding = self.running(Self::remote_command(&format!("{MACHINE}; exec cat"), &[]))?;
        let options = [
            // A connection that others share would keep the port.
            "ControlPath=none", "ForwardAgent=no", "ForwardX11=no",
            // There may be no `::1`.
            "ExitOnForwardFailure=no",
            // Says why a connection got no further.
            "LogLevel=INFO",
        ];
        let options = options.iter().flat_map(|option| ["-o".to_owned(), (*option).to_owned()]);
        let ways = ["127.0.0.1", "[::1]"].iter().flat_map(|here| ["-L".to_owned(), format!("{here}:{port}:localhost:{port}")]);
        forwarding.args.splice(..0, options.chain(ways));
        Some(forwarding)
    }

    /// The same SSH link, which compresses what it carries.
    #[cfg(feature = "viewer")]
    pub(super) fn compressed(mut self) -> Self {
        self.args.insert(0, "-C".into());
        self
    }

    /// `script` with `args` in a shell on this machine.
    #[cfg(all(unix, feature = "viewer"))]
    pub(super) fn local_script(script: &str, args: &[&str]) -> Self {
        let args = ["-c", script, "easl"].iter().chain(args).map(|arg| (*arg).to_owned()).collect();
        Self { program: "/bin/sh".into(), args, ssh_endpoint: None }
    }

    /// `word` as one word of a POSIX shell command.
    pub fn quoted(word: &str) -> String {
        quote(word)
    }

    /// Arguments for a private SSH command used by a terminal attach or its home probe.
    pub fn terminal_ssh_args(target: &str, tty: bool) -> Result<Vec<String>, String> {
        check_target(target, true)?;
        let mut ssh = vec![if tty { "-tt" } else { "-T" }.to_owned()];
        ssh.extend(SSH_OPTIONS.map(str::to_owned));
        ssh.extend(
            [
                "-o", "StrictHostKeyChecking=yes", "-o", "ClearAllForwardings=yes",
                "-o", "NoHostAuthenticationForLocalhost=no",
                "-o", "ForwardAgent=no", "-o", "ForwardX11=no", "-o", "ForwardX11Trusted=no",
                "-o", "ControlPath=none", "-o", "EscapeChar=none", "-o", "RemoteCommand=none",
                "--", target,
            ]
            .map(str::to_owned),
        );
        Ok(ssh)
    }

    /// OpenSSH percent-expands ProxyCommand before passing it to the local shell.
    #[cfg(unix)]
    pub fn ssh_proxy_command(program: &str, args: &[String]) -> String {
        std::iter::once(program)
            .chain(args.iter().map(String::as_str))
            .map(|word| quote(&word.replace('%', "%%")))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The remote shell splits SSH's command line again, so each argument needs its own quoting.
    pub fn remote_command(script: &str, args: &[&str]) -> String {
        ["/bin/sh", "-c", script, "easl"]
            .into_iter()
            .chain(args.iter().copied())
            .map(quote)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// A command line, split into words without a shell: whitespace separates words, `'…'` is
    /// literal, and inside `"…"` only `\"` and `\\` are escapes. A backslash anywhere else is
    /// literal, so Windows paths need no quotes.
    pub fn command(line: &str) -> Result<Self, String> {
        let mut words = split(line)?.into_iter();
        let program = words.next().ok_or("relay command is empty")?;
        if program.is_empty() {
            return Err("relay command names no program: its first word is empty".into());
        }
        Ok(Self {
            program,
            args: words.collect(),
            ssh_endpoint: None,
        })
    }

    pub fn program(&self) -> &str {
        &self.program
    }

    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// Runs `follow` over a new relay, then kills its process group or job and waits for it to
    /// empty. Dropping the future kills it too. Stderr is drained throughout; a failure names
    /// the relay's exit status, if it exited by itself, and the last line it wrote to stderr.
    pub(super) async fn run<F>(&self, follow: impl FnOnce(Pipe) -> F) -> Result<(), TransportError>
    where
        F: Future<Output = Result<(), TransportError>>,
    {
        self.run_heard(follow, |_| {}).await
    }

    /// The same, and `heard` gets what it writes to stderr as it comes.
    pub(super) async fn run_heard<F>(
        &self,
        follow: impl FnOnce(Pipe) -> F,
        mut heard: impl FnMut(&[u8]),
    ) -> Result<(), TransportError>
    where
        F: Future<Output = Result<(), TransportError>>,
    {
        let mut command = std::process::Command::new(&self.program);
        command.args(&self.args);
        let (child, scope) = Scope::spawn(command).map_err(io_error("start relay"))?;
        let mut running = RunningRelay {
            process: Some((child, scope)),
            terminated: None,
        };
        let child = &mut running.process.as_mut().unwrap().0;
        let pipe = Pipe {
            stdout: child.stdout.take().expect("relay stdout is piped"),
            stdin: child.stdin.take().expect("relay stdin is piped"),
        };
        let mut stderr = child.stderr.take().expect("relay stderr is piped");
        let mut tail = Vec::new();
        let stop = async {
            // Its stdin closes with the pipe when `follow` returns.
            let result = follow(pipe).await;
            // A failed link gives a relay that ended it the time to exit and say why; one the
            // viewer left ends now.
            let exited = if result.is_err() {
                let (child, scope) = running.process.as_mut().unwrap();
                future::or(async { scope.exited(child).await.is_ok() }, async {
                    Timer::after(GRACE).await;
                    false
                })
                .await
            } else {
                false
            };
            let (status, error) = running.stop().await;
            if let Some(error) = error {
                if result.is_ok() {
                    return Err(io_error("stop relay")(error));
                }
                eprintln!("stop relay: {error}");
            }
            Ok((result, status.filter(|_| exited)))
        };
        let stopped = future::or(stop, async {
            drain(&mut stderr, &mut tail, &mut heard).await;
            future::pending().await
        })
        .await;
        let (result, exited) = stopped?;
        let Err(source) = result else {
            return Ok(());
        };
        // A detached process can still hold stderr open even after the owned scope ended.
        future::or(drain(&mut stderr, &mut tail, &mut heard), async {
            Timer::after(GRACE).await;
        })
        .await;
        let exit = exited.filter(|status| !status.success());
        let said = last_line(&tail);
        if exit.is_none() && said.is_none() {
            return Err(source);
        }
        Err(TransportError::RelayEnded {
            source: Box::new(source),
            exit,
            said,
        })
    }
}

fn spawn_piped(command: std::process::Command) -> io::Result<Child> {
    spawn_with_output(command, Stdio::piped())
}

fn spawn_with_output(command: std::process::Command, stdin: Stdio) -> io::Result<Child> {
    Command::from(command)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
}

pub struct RunningRelay {
    process: Option<(Child, Scope)>,
    terminated: Option<io::Result<()>>,
}

impl RunningRelay {
    #[cfg(all(target_os = "linux", feature = "viewer"))]
    pub fn spawn_probe(
        command: std::process::Command,
    ) -> io::Result<(Self, ChildStdout, ChildStderr)> {
        let (mut child, scope) =
            Scope::spawn_with(command, |cmd| spawn_with_output(cmd, Stdio::null()))?;
        let stdout = child.stdout.take().expect("probe stdout is piped");
        let stderr = child.stderr.take().expect("probe stderr is piped");
        Ok((
            Self {
                process: Some((child, scope)),
                terminated: None,
            },
            stdout,
            stderr,
        ))
    }

    #[cfg(all(target_os = "linux", feature = "viewer"))]
    pub async fn wait_for_exit(&self) -> io::Result<()> {
        self.process.as_ref().unwrap().1.wait_for_exit().await
    }

    pub async fn stop(&mut self) -> (Option<ExitStatus>, Option<io::Error>) {
        let (child, scope) = self.process.as_mut().unwrap();
        let stopped = reap(child, scope, &mut self.terminated).await;
        self.process = None;
        stopped
    }
}

impl Drop for RunningRelay {
    fn drop(&mut self) {
        if let Some((mut child, mut scope)) = self.process.take() {
            let mut terminated = self.terminated.take();
            smol::spawn(async move {
                let _ = reap(&mut child, &mut scope, &mut terminated).await;
            })
            .detach();
        }
    }
}

async fn reap(
    child: &mut Child,
    scope: &mut Scope,
    terminated: &mut Option<io::Result<()>>,
) -> (Option<ExitStatus>, Option<io::Error>) {
    if terminated.is_none() {
        #[cfg(any(target_os = "macos", windows))]
        let result = scope.kill_and_drain().await;
        #[cfg(all(unix, not(target_os = "macos")))]
        let result = scope.kill();
        if result.is_err() {
            // Group cleanup failed. Still stop and reap the owned child.
            let _ = child.kill();
        }
        *terminated = Some(result);
    }
    let status = child.status().await;
    #[cfg(all(unix, not(target_os = "macos")))]
    if terminated.as_ref().unwrap().is_ok() {
        #[cfg(target_os = "linux")]
        let drained = scope.drain().await;
        #[cfg(not(target_os = "linux"))]
        let drained = wait_for_drain(std::time::Instant::now() + DRAIN_TIMEOUT, || {
            scope.is_empty()
        })
        .await;
        *terminated = Some(drained);
    }
    let error = terminated.take().unwrap().err();
    match status {
        Ok(status) => (Some(status), error),
        Err(wait) => (None, error.or(Some(wait))),
    }
}

#[cfg(not(target_os = "macos"))]
async fn wait_for_drain(
    deadline: std::time::Instant,
    mut is_empty: impl FnMut() -> io::Result<bool>,
) -> io::Result<()> {
    loop {
        if is_empty()? {
            return Ok(());
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Timer::at((now + DRAIN_POLL).min(deadline)).await;
    }
}

/// The relay's stdout and stdin as one stream.
pub(super) struct Pipe {
    stdout: ChildStdout,
    stdin: ChildStdin,
}

impl AsyncRead for Pipe {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stdout).poll_read(cx, buf)
    }
}

impl AsyncWrite for Pipe {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stdin).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_close(cx)
    }
}

/// Reads `stderr` to its end, keeping only its last `STDERR_TAIL` bytes in `tail`.
async fn drain(stderr: &mut ChildStderr, tail: &mut Vec<u8>, heard: &mut impl FnMut(&[u8])) {
    let mut chunk = [0; 1024];
    while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
        heard(&chunk[..read]);
        tail.extend_from_slice(&chunk[..read]);
        tail.drain(..tail.len().saturating_sub(STDERR_TAIL));
    }
}

fn last_line(tail: &[u8]) -> Option<String> {
    String::from_utf8_lossy(tail)
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// An ssh target must be one word, not an option, with both parts of `user@host` present. Older
/// ssh clients expand host names into shell commands in the user's ssh configuration
/// (`RemoteHost.problem(withHost:)`). OpenSSH also takes an `ssh://` URI and percent-decodes its
/// user after these checks, so nothing URI-like passes: no `/`, and no `:` outside a host that is
/// an IPv6 address.
fn check_target(target: &str, allow_scope: bool) -> Result<(), String> {
    if target.is_empty() {
        return Err(
            "ssh target is empty: pass a tailnet name, an ssh config alias or user@host".into(),
        );
    }
    if target.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "ssh target {target:?} isn't one host: a tailnet name, an ssh config alias or user@host has no spaces"
        ));
    }
    if target.contains([
        '"', '\'', '`', '$', '\\', ';', '&', '<', '>', '|', '(', ')', '{', '}',
    ]) {
        return Err(format!(
            "ssh target {target:?} contains shell metacharacters"
        ));
    }
    if target.starts_with('-') {
        return Err(format!(
            "ssh target {target} starts with -, which ssh would take for an option"
        ));
    }
    let (user, host) = match target.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, target),
    };
    let valid_ipv6 = || {
        if allow_scope && let Some((address, scope)) = host.split_once('%') {
            !scope.is_empty()
                && scope
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                && address.parse::<Ipv6Addr>().is_ok()
        } else {
            host.parse::<Ipv6Addr>().is_ok()
        }
    };
    if target.contains('/')
        || user.is_some_and(|user| user.contains(':'))
        || (host.contains(':') && !valid_ipv6())
    {
        return Err(format!(
            "ssh target {target} looks like a URI or a path: pass a tailnet name, an ssh config alias, user@host or an IPv6 address"
        ));
    }
    if user.is_some_and(str::is_empty) || host.is_empty() {
        return Err(format!("ssh target {target} needs both parts of user@host"));
    }
    if host.starts_with('-') {
        return Err(format!(
            "ssh target {target} has a host part starting with -"
        ));
    }
    Ok(())
}

/// `path` as one word of the remote shell command, which ssh joins with spaces for the host's
/// shell to split again.
fn remote_path(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err("host socket is empty".into());
    }
    if path.chars().any(char::is_control) {
        return Err(format!("host socket {path:?} contains a control character"));
    }
    if path.starts_with('-') {
        return Err(format!(
            "host socket {path} starts with -, which nc would take for an option"
        ));
    }
    Ok(match path.strip_prefix("~/") {
        Some(rest) => format!("\"$HOME\"/{}", quote(rest)),
        None => quote(path),
    })
}

/// A file on the board's host: `path` under `root`, a directory of the board in `board`.
#[cfg(feature = "viewer")]
#[derive(Clone, Copy)]
pub struct HostFile<'a> {
    pub board: &'a str,
    pub root: &'a str,
    pub path: &'a str,
}

#[cfg(feature = "viewer")]
impl HostFile<'_> {
    /// Writes out a line with the file's size and a stamp of its version, and then up to `limit`
    /// of its bytes and one more. Nothing if it may not be read.
    pub fn command(&self, limit: u64) -> String {
        let script = format!("{BOARD_ROOT}{CONFINED_FILE}{OPENED_FILE}exec head -c {} <&5", limit + 1);
        Relay::remote_command(&script, &[self.board, self.root, self.path])
    }
}

#[cfg(feature = "viewer")]
pub(super) fn read_image_command(root: &str, path: &str) -> String {
    // The host's 4 MiB image limit and the byte past it that tells it is larger.
    let script = format!("{CONFINED_FILE}exec head -c 4194305 < \"$file\"");
    Relay::remote_command(&script, &[root, path])
}

/// `RemoteHost.quote`: a safe word as it is, anything else in single quotes.
fn quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@%+=:,./-_".contains(&b))
    {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

fn split(line: &str) -> Result<Vec<String>, String> {
    let unterminated = |quote| format!("relay command has an unterminated {quote}");
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => words.extend(word.take()),
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next().ok_or_else(|| unterminated('\''))? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next().ok_or_else(|| unterminated('"'))? {
                        '"' => break,
                        '\\' => match chars.next().ok_or_else(|| unterminated('"'))? {
                            c @ ('"' | '\\') => word.push(c),
                            c => word.extend(['\\', c]),
                        },
                        c => word.push(c),
                    }
                }
            }
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The folder of a file turns into a link to another one right after it was found to be inside.
    #[cfg(all(unix, feature = "viewer"))]
    #[test]
    fn a_file_that_leaves_the_root_before_it_is_opened_is_not_read() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| fs::canonicalize(dir.path()).unwrap().join(path).to_str().unwrap().to_owned();
        for (folder, text) in [("board/sub", "inside"), ("secret", "secret"), ("bin", "")] {
            fs::create_dir_all(at(folder)).unwrap();
            fs::write(at(folder) + "/a.txt", text).unwrap();
        }
        let read = |path: &str| {
            let command = HostFile { board: &at("board"), root: &at("board"), path: "sub/a.txt" }.command(64);
            let output = std::process::Command::new("/bin/sh").args(["-c", &command]).env("PATH", path).output().unwrap();
            let text = String::from_utf8(output.stdout).unwrap();
            text.split_once('\n').map(|(_, text)| text.to_owned())
        };
        assert_eq!(read("/usr/bin:/bin").as_deref(), Some("inside"));
        // `basename` is the last program that runs before the file is opened.
        let swap = format!("#!/bin/sh\nPATH=/usr/bin:/bin\nbasename \"$@\"\nmv '{}' '{}'\nln -s '{}' '{}'\n",
            at("board/sub"), at("board/was"), at("secret"), at("board/sub"));
        fs::write(at("bin/basename"), swap).unwrap();
        fs::set_permissions(at("bin/basename"), fs::Permissions::from_mode(0o700)).unwrap();
        let path = at("bin") + ":/usr/bin:/bin";
        assert_eq!(read(&path), None);
        assert_eq!(fs::read_link(dir.path().join("board/sub")).unwrap().to_str(), Some(&*at("secret")), "nothing was swapped");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_group_that_stays_populated_times_out_but_an_empty_group_returns() {
        smol::block_on(async {
            let deadline = std::time::Instant::now() + DRAIN_POLL;
            let error = wait_for_drain(deadline, || Ok(false)).await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            wait_for_drain(deadline, || Ok(true)).await.unwrap();
        });
    }

    #[cfg(all(target_os = "linux", feature = "viewer"))]
    #[test]
    fn a_stalled_clipboard_launch_does_not_delay_relay_stop() {
        use std::{
            io::{Read, Write},
            os::unix::{net::UnixStream, process::CommandExt},
            sync::mpsc,
            thread,
        };

        let (child, scope) = Scope::spawn(std::process::Command::new("/bin/cat")).unwrap();
        let mut running = RunningRelay {
            process: Some((child, scope)),
            terminated: None,
        };
        let (mut control, hook) = UnixStream::pair().unwrap();
        control
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let launch = thread::spawn(move || {
            let mut command = std::process::Command::new("/bin/true");
            // SAFETY: socket I/O uses only async-signal-safe send/recv on an inherited fd.
            unsafe {
                command.pre_exec(move || {
                    let mut hook = &hook;
                    hook.write_all(&[1])?;
                    hook.read_exact(&mut [0])
                })
            };
            let (mut child, _scope) = spawn_group_leader(&mut command).unwrap();
            child.wait().unwrap()
        });
        let ready = control.read_exact(&mut [0]);
        let (finished, stopped) = mpsc::sync_channel(1);
        let stop = thread::spawn(move || finished.send(smol::block_on(running.stop())).unwrap());
        let result = stopped.recv_timeout(Duration::from_millis(500));
        let release = control.write_all(&[1]);
        assert!(launch.join().unwrap().success());
        stop.join().unwrap();
        ready.unwrap();
        release.unwrap();

        let (status, error) = result.expect("relay stop waited for the clipboard launch");
        assert!(status.is_some());
        assert!(error.is_none(), "{error:?}");
    }

    #[cfg(target_os = "linux")]
    async fn timed_out_helper() -> (ChildStdin, libc::id_t) {
        use smol::io::{AsyncBufReadExt, BufReader};
        use std::time::Instant;

        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", r#"exec 3<&0; (read -r _ <&3) & echo "$!""#]);
        let (mut child, scope) = Scope::spawn(command).unwrap();
        let release = child.stdin.take().unwrap();
        let mut pid = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut pid)
            .await
            .unwrap();
        let pid = pid.trim().parse::<libc::id_t>().unwrap();
        let mut running = RunningRelay {
            process: Some((child, scope)),
            // Model a helper that can't finish SIGKILL until we close the pipe.
            terminated: Some(Ok(())),
        };
        let started = Instant::now();
        let (status, error) = future::or(running.stop(), async {
            Timer::after(DRAIN_TIMEOUT * 2).await;
            panic!("stop exceeded its drain deadline");
        })
        .await;
        assert!(status.unwrap().success());
        assert_eq!(error.unwrap().kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() >= DRAIN_TIMEOUT);
        assert!(
            !helper_reaped(pid).unwrap(),
            "helper was not adopted by the viewer"
        );
        (release, pid)
    }

    #[cfg(target_os = "linux")]
    fn helper_reaped(pid: libc::id_t) -> io::Result<bool> {
        // SAFETY: info is writable. WNOWAIT observes without reaping the helper.
        let mut info = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            return Ok(false);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ECHILD) => Ok(true),
            Some(libc::EINTR) => Ok(false),
            _ => Err(error),
        }
    }

    #[cfg(target_os = "linux")]
    async fn release_helper((release, pid): (ChildStdin, libc::id_t)) {
        drop(release);
        wait_for_drain(std::time::Instant::now() + DRAIN_TIMEOUT, || {
            helper_reaped(pid)
        })
        .await
        .expect("late helper was not reaped while the viewer was still alive");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_adopted_helper_exiting_after_the_deadline_is_reaped() {
        smol::block_on(async { release_helper(timed_out_helper().await).await });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn one_reaper_drains_later_groups_while_an_earlier_group_is_still_live() {
        smol::block_on(async {
            let first = timed_out_helper().await;
            let (second, third) = future::zip(timed_out_helper(), timed_out_helper()).await;
            let threads = std::fs::read_dir("/proc/self/task")
                .unwrap()
                .filter_map(Result::ok)
                .filter(|task| {
                    std::fs::read_to_string(task.path().join("comm"))
                        .is_ok_and(|name| name == "easl-relay-reap\n")
                })
                .count();
            assert_eq!(threads, 1);
            release_helper(second).await;
            release_helper(third).await;
            assert!(!helper_reaped(first.1).unwrap());
            release_helper(first).await;
        });
    }

    const OPTIONS: [&str; 9] = [
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=10",
        "-o",
        "ServerAliveCountMax=3",
    ];

    fn ssh_args(target: &str, socket: &str) -> Vec<String> {
        OPTIONS
            .iter()
            .chain(&["--", target, "nc", "-U", NC_SHUTDOWN, socket])
            .map(|arg| arg.to_string())
            .collect()
    }

    #[test]
    fn ssh_relays_the_default_socket_in_the_remote_home() {
        let relay = Relay::ssh("ssh", "tim@100.107.83.38", None).unwrap();
        assert_eq!(relay.program(), "ssh");
        assert_eq!(
            relay.args(),
            ssh_args(
                "tim@100.107.83.38",
                r#""$HOME"/.local/state/easl/easl.sock"#
            )
        );
    }

    #[test]
    fn ssh_quotes_a_host_socket_so_the_remote_shell_reads_one_literal_word() {
        for (socket, word) in [
            ("/run/user/1000/easl.sock", "/run/user/1000/easl.sock"),
            ("~/easl/easl.sock", r#""$HOME"/easl/easl.sock"#),
            (
                "~/Application Support/easl.sock",
                r#""$HOME"/'Application Support/easl.sock'"#,
            ),
            ("~/it's.sock", r#""$HOME"/'it'\''s.sock'"#),
            ("relative.sock", "relative.sock"),
            ("~user/easl.sock", "'~user/easl.sock'"),
            ("/tmp/x; rm -rf ~", "'/tmp/x; rm -rf ~'"),
            ("/tmp/$(id)`id`", "'/tmp/$(id)`id`'"),
            ("/tmp/'; id; '", r#"'/tmp/'\''; id; '\'''"#),
            ("/tmp/a\"b|c&d>e", "'/tmp/a\"b|c&d>e'"),
            ("~/", r#""$HOME"/''"#),
        ] {
            let relay = Relay::ssh("ssh", "host", Some(socket)).unwrap();
            assert_eq!(relay.args(), ssh_args("host", word), "{socket}");
        }
    }

    #[test]
    fn ssh_refuses_a_host_socket_it_cannot_pass_as_one_word() {
        for (socket, problem) in [
            ("", "empty"),
            ("/tmp/a\nid", "control character"),
            ("/tmp/a\0b", "control character"),
            ("/tmp/a\rb", "control character"),
            ("-e/tmp/easl.sock", "starts with -"),
        ] {
            let error = Relay::ssh("ssh", "host", Some(socket)).unwrap_err();
            assert!(error.contains(problem), "{socket:?}: {error}");
        }
    }

    #[test]
    fn ssh_takes_one_host_and_never_an_option() {
        for target in [
            "deckbox",
            "tim@deckbox",
            "a@b@deckbox",
            "deckbox.tail-net.ts.net",
            "tim@100.107.83.38",
            "tim@fd7a:115c:a1e0::1",
            "::1",
            "fd7a:115c:a1e0::273b:5327",
            "tim@::1",
        ] {
            assert!(Relay::ssh("ssh", target, None).is_ok(), "{target}");
        }
        for (target, problem) in [
            ("", "empty"),
            ("-oProxyCommand=id", "starts with -"),
            ("-", "starts with -"),
            ("tim@-oProxyCommand=id", "host part starting with -"),
            ("@deckbox", "both parts"),
            ("tim@", "both parts"),
            ("tim deckbox", "no spaces"),
            ("deckbox\t", "no spaces"),
            ("deck\nbox", "no spaces"),
            ("deck\0box", "no spaces"),
            ("deck\u{7f}box", "no spaces"),
            ("deck\u{a0}box", "no spaces"),
            ("deckbox;id", "metacharacters"),
            ("$(id)", "metacharacters"),
            ("`id`", "metacharacters"),
            ("deck'box", "metacharacters"),
            ("deck|box", "metacharacters"),
            ("ssh://tim@deckbox", "URI"),
            ("ssh://%2DoProxyCommand=id@deckbox", "URI"),
            ("ssh://deckbox:2222", "URI"),
            ("sftp://deckbox", "URI"),
            ("deckbox/easl", "URI"),
            ("urn:example:host", "URI"),
            ("mailto:fixture@example.test", "URI"),
            ("ssh:deckbox", "URI"),
            ("ssh:user@host", "URI"),
            ("deckbox:2222", "URI"),
            ("tim:secret@deckbox", "URI"),
            ("tim@[::1]", "URI"),
            ("tim@fe80::1%eth0", "URI"),
        ] {
            let error = Relay::ssh("ssh", target, None).unwrap_err();
            assert!(error.contains(problem), "{target:?}: {error}");
        }
    }

    #[test]
    fn relay_command_splits_words_without_a_shell() {
        for (line, words) in [
            (
                "wsl.exe -e nc -U -N /home/u/.local/state/easl/easl.sock",
                &[
                    "wsl.exe",
                    "-e",
                    "nc",
                    "-U",
                    "-N",
                    "/home/u/.local/state/easl/easl.sock",
                ][..],
            ),
            (
                r"C:\Windows\System32\wsl.exe   -e  nc",
                &[r"C:\Windows\System32\wsl.exe", "-e", "nc"],
            ),
            (
                r#""C:\Program Files\relay.exe" --socket '/home/u/my state/easl.sock'"#,
                &[
                    r"C:\Program Files\relay.exe",
                    "--socket",
                    "/home/u/my state/easl.sock",
                ],
            ),
            (
                r#"relay "say \"hi\" \\ there" a"b c"d '' "it's""#,
                &["relay", r#"say "hi" \ there"#, "ab cd", "", "it's"],
            ),
            ("relay $HOME;id|cat `x`", &["relay", "$HOME;id|cat", "`x`"]),
            ("nc -U ''", &["nc", "-U", ""]),
            (" \t relay\n", &["relay"]),
        ] {
            let relay = Relay::command(line).unwrap();
            assert_eq!(relay.program(), words[0], "{line}");
            assert_eq!(relay.args(), &words[1..], "{line}");
        }
        for (line, problem) in [
            ("", "empty"),
            ("   ", "empty"),
            ("''", "names no program"),
            (r#""" -U"#, "names no program"),
            ("relay 'open", "unterminated '"),
            (r#"relay "open"#, "unterminated \""),
            (r#"relay "open\"#, "unterminated \""),
        ] {
            let error = Relay::command(line).unwrap_err();
            assert!(error.contains(problem), "{line:?}: {error}");
        }
    }

    #[test]
    fn the_last_line_of_stderr_names_a_failure() {
        assert_eq!(
            last_line(b"Warning: added host\r\nssh: connect to host deckbox port 22: Connection refused\r\n\r\n")
                .as_deref(),
            Some("ssh: connect to host deckbox port 22: Connection refused")
        );
        assert_eq!(last_line(b" \n\n"), None);
    }
}
