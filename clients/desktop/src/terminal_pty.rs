use easl_desktop::{Link, Relay};
use portable_pty::CommandBuilder;
use smol::{Timer, channel::Receiver, future, io::{AsyncReadExt, AsyncWriteExt}};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

#[cfg(unix)]
mod ssh_policy;

const HOME_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const STAGE_TIMEOUT: Duration = Duration::from_secs(60);
/// Swift's `TerminalPaste.script`: a terminal's image copies, private to the user on its host.
const STAGE_IMAGE: &str = include_str!("terminal_pty/stage_image.sh");
pub(crate) const ATTACH_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const OWNED: &[u8] = b"EASL-OWNED";
pub(crate) const ATTACHED: &[u8] = b"\x1b[2J\x1b[H";
pub(super) const REFUSAL_EXIT: u32 = 78;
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

macro_rules! guard_script {
    ($body:literal) => {
        concat!(r#"
refuse() { printf '\n%s!%s\n' EASL "$1"; exit 78; }
"#, $body)
    };
}

const RESOLVE_HOME: &str = guard_script!(
    r#"
case "$HOME" in
    /*) printf '\000EASL-HOME=%s/%s\000' "${HOME%/}" "$1" ;;
    *) refuse HOME ;;
esac
"#
);

// `zmx list` includes unescaped command and directory text. Only `get` returns exclusively
// the daemon's labels, so a lookalike field in a listing cannot authorize an attach.
//
// zmx gives a session the size of the viewer that typed last, and says nothing of it to the others. So
// `tell` writes that size between the bytes of the attach client, for `terminal_size.rs`. It opens the
// terminal anew, as the client makes the one that both have nonblocking, where a write could stop
// halfway. The loop holds no terminal open, so that nothing waits for it once the client has ended.
// `zmx list` asks every session in its directory, one after the other, which takes a second on a busy
// host with many: so it gets a directory with this one.
//
// zmx drops what is no typing from a viewer that did not type last, and has no call that just makes it that.
// So where the viewer asks for it, by the width of its terminal in pixels (`terminal_size.rs`), `take` is one
// more client of the session for a moment. It types more at once than zmx ever keeps for a program: zmx has
// the session follow it, drops every byte, and has it follow nobody once that client has gone, or the next
// that tells its size, which is this viewer's. The program sees no more of it than the size. A zmx before
// 0.8 may pass the bytes on, and one after it has other messages: neither answers what `take` asks first.
const GUARD: &str = guard_script!(
    r#"
mode=$1 path=$2 session=$3 tile=$4 home=$5
shift 5
tell() {
    size=$(stty size <"$tty") && printf '\033]7717;easl %s\007' "$size" >/dev/tty
} 2>/dev/null
take() {
    asked=$(perl -e '
        use Socket;
        my ($asked, $session) = @ARGV;
        ioctl(STDIN, $^O eq "linux" ? 0x5413 : 0x40087468, my $size = "\0" x 8) or exit 1;
        my $asks = (unpack "S4", $size)[2] & 3;
        print $asks;
        exit 1 if $asks == $asked;
        alarm 2;
        socket(my $zmx, AF_UNIX, SOCK_STREAM, 0) or exit 1;
        connect($zmx, sockaddr_un($session)) or exit 1;
        sub say_to {
            my $message = pack("CVx3", $_[0], length $_[1]) . $_[1];
            syswrite($zmx, $message) == length $message or exit 1;
        }
        sub hear {
            while (1) {
                (read($zmx, my $head, 8) || 0) == 8 or exit 1;
                my ($kind, $length) = unpack "CV", $head;
                !$length || (read($zmx, my $rest, $length) || 0) == $length or exit 1;
                return if $kind == $_[0];
            }
        }
        say_to(19, ""); hear(21);
        say_to(0, "a" x (256 * 1024 + 1)); hear(2);
    ' "$asked" "$ZMX_DIR/$session" </dev/tty) && kill -WINCH $$ && printf '\033]7717;easl 0 2\007' >/dev/tty
}
tell_sizes() {
    set --
    one=$(mktemp -d) && ln -s "$ZMX_DIR/$session" "$one" && set -- $(
        ZMX_DIR=$one "$z" list | awk -v name="name=$session" '
            $1 == name { print substr($2, 5), substr($3, 9); exit }')
    rm -rf "$one"
    viewers=${2:-0}
    # The process is the first of the session's programs. `ps` looks at every process of the host.
    tty=$(readlink "/proc/${1:-0}/fd/0")
    case $tty in /dev/pts/*) ;; *) set -- $(ps -o tty= -p "${1:-0}") && tty=/dev/${1:-null/} ;; esac
    [ -c "$tty" ] || return
    pause=3
    # Without viewers it gets the size of this one.
    [ "$viewers" = 0 ] || { tell; pause=.5; }
    {
        asked=0
        perl -MSocket -e 1 && trap take WINCH && printf '\033]7717;easl 0 1\007' >/dev/tty
        # A signal ends `wait`, but not `sleep`.
        while { sleep $pause & wait $! || kill $! || :; } && kill -0 $$ && tell; do
            case $pause in .5) pause=1 ;; *) pause=3 ;; esac
        done
    } </dev/null >/dev/null &
} 2>/dev/null
export ZMX_DIR TERM=xterm-256color COLORTERM=truecolor
unset ZMX_SESSION ZMX_SESSION_PREFIX
case "$mode" in
    hosted)
        ZMX_DIR=$HOME/.local/state/easl/zmx
        z=$HOME/.local/bin/zmx
        ;;
    board)
        ZMX_DIR=${path%/}/zmx
        # The Mac app, and an easld on its boards, keep the sessions in zmx's own directory.
        [ -S "$ZMX_DIR/$session" ] || ! mac=$(getconf DARWIN_USER_TEMP_DIR 2>/dev/null) || {
            mac=${mac%/}/zmx-$(id -u)
            [ ! -S "$mac/$session" ] && [ -d "$ZMX_DIR" ] || ZMX_DIR=$mac
        }
        # Versions of zmx may not understand each other's sessions: the one that this session answers.
        # The last is the one in the app that the link leads into.
        answers() { "$1" get "$session" >/dev/null 2>&1; }
        z=
        for other in "$(command -v zmx)" /opt/homebrew/bin/zmx /usr/local/bin/zmx \
            "$HOME/.local/bin/zmx" "$HOME/.local/share/easl/../../MacOS/zmx"
        do
            [ -x "$other" ] && [ "$other" != "$z" ] || continue
            [ -n "$z" ] || { z=$other; continue; }
            ! answers "$z" || break
            ! answers "$other" || z=$other
        done
        ;;
esac
[ -d "$ZMX_DIR" ] || refuse DIR
[ -x "$z" ] || refuse ZMX
# A session that has only just started gets its labels in a moment.
for nap in .1 .2 .4 .8 1 1 1 1 0; do
    labels=$(
        {
            message=$("$z" get "$session" 2>&1 >&3) || {
                printf '\n%s\n' "${message:-Terminal session is unavailable}" |
                    LC_ALL=C tr -d '\000-\010\013-\037\177' |
                    LC_ALL=C sed 's/EASL-[O]WNED/EASL OWNED/g; s/EASL[!]/EASL /g; s/^/zmx get: /' >&2
                exit 2
            }
        } 3>&1
    ) || exit 2
    case "$labels" in *canvas.*) break ;; esac
    sleep $nap
done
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
            printf '\n%s%s\n' EASL- OWNED
            tell_sizes
            SHELL=/bin/false ZMX_TRACK_ENV= ZMX_NO_DETACH_KEY=1 exec "$z" attach "$session"
        fi
    done
fi
refuse OWNER
"#
);

#[derive(Clone)]
pub(crate) struct TerminalHost {
    board: BoardHost,
    legacy_home: Option<OsString>,
}

#[derive(Clone)]
enum BoardHost {
    #[cfg(unix)]
    Local,
    #[cfg(windows)]
    WindowsLocal,
    Ssh {
        program: String,
        target: String,
    },
}

#[derive(Clone)]
struct Ssh {
    program: PathBuf,
    args: Vec<String>,
}

impl Ssh {
    fn new(program: &str, target: &str, tty: bool) -> Result<Self, String> {
        Ok(Self {
            program: program.into(),
            args: Relay::terminal_ssh_args(target, tty)?,
        })
    }

    async fn prepare(mut self, remote: String, stop: &Receiver<()>) -> Result<Self, AttachFailure> {
        self.program = resolve_ssh(&self.program)?;
        let options = ssh_capabilities(&self.program, stop).await?;
        self.add_options(&options);
        self.args.push(remote);

        let config = self.config(&[], stop).await?;
        if config_value(&config, "proxycommand").is_some() {
            return Err(proxy_refusal("ProxyCommand"));
        }
        let proxy = match config_value(&config, "proxyjump") {
            None => None,
            #[cfg(unix)]
            Some(jumps) => Some(self.jump_command(jumps, &config, &options, stop).await?),
            #[cfg(windows)]
            Some(_) => return Err(proxy_refusal("ProxyJump on Windows")),
        };
        self.set_proxy(proxy);
        Ok(self)
    }

    fn add_options(&mut self, options: &SshOptions) {
        self.args.splice(..0, options.iter().flatten().flat_map(|&option| ["-o".to_owned(), option.to_owned()]));
    }

    fn set_proxy(&mut self, proxy: Option<String>) {
        // Never let a second config read silently substitute an implicit, unhardened child.
        self.args.splice(..0, [
            "-o".into(), format!("ProxyCommand={}", proxy.as_deref().unwrap_or("none")),
            "-o".into(), "ProxyJump=none".into(),
            "-o".into(), "ProxyUseFdpass=no".into(),
        ]);
    }

    async fn config(&self, context: &[&str], stop: &Receiver<()>) -> Result<String, AttachFailure> {
        let mut command = std::process::Command::new(&self.program);
        command.arg("-G").args(context).args(&self.args);
        let purpose = "SSH configuration check";
        let (exit, out, err) = ssh_output(command, purpose, 65536, stop).await?;
        if !exit.success() {
            let reason = diagnostic(&err).unwrap_or_else(|| exit.to_string());
            let message = format!("{purpose}: {reason}");
            return Err(if String::from_utf8_lossy(&err).lines().any(|line| {
                line.starts_with("jumphost loop via ")
                    || line.strip_prefix("command-line: ")
                        .is_some_and(|detail| detail.contains("Bad configuration option:"))
                    || line.split_once(": terminating, ").is_some_and(|(_, count)| {
                        count.strip_suffix(" bad configuration options")
                            .is_some_and(|n| n.parse::<usize>().is_ok())
                    })
            }) {
                AttachFailure::Permanent(message)
            } else {
                AttachFailure::Transient(message)
            });
        }
        checked_config(String::from_utf8(out).map_err(|_| "Unreadable SSH configuration")?)
    }

    #[cfg(unix)]
    async fn jump_command(
        &self,
        jumps: &str,
        config: &str,
        options: &SshOptions,
        stop: &Receiver<()>,
    ) -> Result<String, AttachFailure> {
        let hop_count = jumps.split(',').count();
        if hop_count > 8 {
            return Err(proxy_refusal("ProxyJump chain is too long"));
        }
        let addresses = jumps
            .split(',')
            .map(|jump| {
                let (target, port) = jump_target(jump).ok_or_else(jump_address_refusal)?;
                let args =
                    Relay::terminal_ssh_args(&target, false).map_err(|_| jump_address_refusal())?;
                Ok((args, port))
            })
            .collect::<Result<Vec<_>, AttachFailure>>()?;
        let mut forward = forward_address(config)?;
        let mut hops = Vec::new();
        for (args, port) in addresses.into_iter().rev() {
            let mut hop = Ssh {
                program: self.program.clone(),
                args,
            };
            hop.args.splice(..0, ["-W".to_owned(), forward]);
            if let Some(port) = port {
                hop.args.splice(..0, ["-p".to_owned(), port.to_string()]);
            }
            hop.add_options(options);
            let config = if hops.len() + 1 == hop_count {
                let config = hop.config(&[], stop).await?;
                reject_hop_proxy(&config)?;
                config
            } else {
                hop.proxied_config(stop).await?
            };
            forward = forward_address(&config)?;
            hops.push(hop);
        }
        let program = self.program.to_str().ok_or_else(|| proxy_refusal("SSH executable path is not UTF-8"))?;
        let mut proxy = None;
        for mut hop in hops.into_iter().rev() {
            hop.set_proxy(proxy);
            let command = Relay::ssh_proxy_command(program, &hop.args);
            if command.len() > 16384 {
                return Err(proxy_refusal("ProxyJump chain is too long"));
            }
            proxy = Some(command);
        }
        Ok(proxy.expect("a ProxyJump has at least one hop"))
    }

    #[cfg(unix)]
    async fn proxied_config(&self, stop: &Receiver<()>) -> Result<String, AttachFailure> {
        // Read the forwarding address in the same proxy context the real hop will use.
        let context = ["-o", "ProxyCommand=/bin/false", "-o", "ProxyUseFdpass=no"];
        let config = self.config(&context, stop).await?;
        let canonical = config_value(&config, "canonicalizehostname");
        let host = config_value(&config, "hostname");
        if !matches!(canonical, Some("yes" | "true")) || !host.is_some_and(|h| h.ends_with('.')) {
            let options: &[&str] = if canonical == Some("always") {
                &[]
            } else {
                // Keep Match canonical but avoid the lookups SSH skips behind a proxy.
                &[
                    "-o",
                    "CanonicalDomains=none",
                    "-o",
                    "CanonicalizePermittedCNAMEs=none",
                    "-o",
                    "CanonicalizeFallbackLocal=yes",
                ]
            };
            match self.config(options, stop).await {
                Ok(policy) if config_value(&policy, "hostname") == host => {
                    reject_hop_proxy(&policy)?;
                    return Ok(config);
                }
                Ok(_) | Err(AttachFailure::Transient(_)) => {}
                Err(error) => return Err(error),
            }
        }
        // Even with CanonicalDomains=none, a direct pass resolves an anchored name.
        // Audit the configured directives in the pinned pass instead.
        let (config, has_proxy) = ssh_policy::inspect(self, stop).await?;
        if has_proxy {
            return Err(proxy_refusal("proxy directives on a jump host"));
        }
        Ok(config)
    }
}

fn checked_config(config: String) -> Result<String, AttachFailure> {
    for (key, value) in config.lines().filter_map(|line| line.split_once(' ')) {
        if matches!(key, "forkafterauthentication" | "gssapidelegatecredentials") && value != "no" {
            return Err(AttachFailure::Permanent(format!(
                "Terminal SSH requires {key}=no; the SSH client reported {value:?}"
            )));
        }
    }
    Ok(config)
}

#[cfg(unix)]
fn reject_hop_proxy(config: &str) -> Result<(), AttachFailure> {
    if config_value(config, "proxycommand").is_some() || config_value(config, "proxyjump").is_some()
    {
        return Err(proxy_refusal("proxy directives on a jump host"));
    }
    Ok(())
}

fn proxy_refusal(route: &str) -> AttachFailure {
    let alternative = if cfg!(unix) { "direct SSH or a plain ProxyJump chain" } else { "a direct SSH alias" };
    AttachFailure::Permanent(format!("Terminal SSH cannot enforce credential delegation off for {route}; use {alternative}"))
}

#[cfg(unix)]
fn jump_address_refusal() -> AttachFailure {
    AttachFailure::Permanent(
        "Unsupported terminal SSH ProxyJump address; configure an SSH Host alias for that hop"
            .into(),
    )
}

fn config_value<'a>(config: &'a str, name: &str) -> Option<&'a str> {
    config.lines().filter_map(|line| line.split_once(' '))
        .find_map(|(key, value)| (key == name && !value.eq_ignore_ascii_case("none")).then_some(value))
}

#[cfg(unix)]
fn forward_address(config: &str) -> Result<String, AttachFailure> {
    let host = config_value(config, "hostname").filter(|host| !host.is_empty())
        .ok_or_else(|| proxy_refusal("missing ProxyJump forwarding hostname"))?;
    let port = config_value(config, "port").and_then(|p| p.parse::<u16>().ok())
        .ok_or_else(|| proxy_refusal("missing ProxyJump forwarding port"))?;
    Ok(format!("[{host}]:{port}"))
}

#[cfg(unix)]
fn jump_target(jump: &str) -> Option<(String, Option<u16>)> {
    let (jump, uri) = jump
        .strip_prefix("ssh://")
        .map_or((jump, false), |jump| (jump, true));
    let (user, host) = jump
        .rsplit_once('@')
        .map_or((None, jump), |(user, host)| (Some(user), host));
    if user.is_some_and(|user| user.contains('@') || (uri && user.contains('%'))) {
        return None;
    }
    let (host, port) = if let Some(bracketed) = host.strip_prefix('[') {
        let (host, suffix) = bracketed.split_once(']')?;
        (host, if suffix.is_empty() { None } else { Some(suffix.strip_prefix(':')?.parse().ok()?) })
    } else if host.matches(':').count() == 1 {
        let (host, port) = host.split_once(':')?;
        (host, Some(port.parse().ok()?))
    } else {
        (host, None)
    };
    Some((
        user.map_or_else(|| host.to_owned(), |user| format!("{user}@{host}")),
        port,
    ))
}

fn resolve_ssh(program: &Path) -> Result<PathBuf, String> {
    let executable = |candidate: &Path| {
        candidate.metadata().is_ok_and(|meta| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                meta.is_file() && meta.permissions().mode() & 0o111 != 0
            }
            #[cfg(windows)]
            meta.is_file()
        })
    };
    let found = if program.components().count() > 1 {
        Some(program.to_owned())
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path).find_map(|dir| {
            let candidate = dir.join(program);
            #[cfg(windows)]
            let candidate = if candidate.extension().is_none() { candidate.with_extension("exe") } else { candidate };
            executable(&candidate).then_some(candidate)
        })
    }.ok_or_else(|| format!("SSH executable {} was not found on PATH", program.display()))?;
    std::path::absolute(found).map_err(|err| format!("Resolve SSH executable: {err}"))
}

type SshOptions = [Option<&'static str>; 2];

#[derive(PartialEq, Eq)]
struct SshFingerprint {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

async fn ssh_capabilities(
    program: &Path,
    stop: &Receiver<()>,
) -> Result<SshOptions, AttachFailure> {
    static OPTIONS: LazyLock<
        Mutex<std::collections::HashMap<PathBuf, (SshFingerprint, SshOptions)>>,
    > = LazyLock::new(Mutex::default);
    let (path, fingerprint) = (|| -> std::io::Result<_> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;

        let path = program.canonicalize()?;
        let meta = path.metadata()?;
        Ok((
            path,
            SshFingerprint {
                len: meta.len(),
                modified: meta.modified()?,
                #[cfg(unix)]
                dev: meta.dev(),
                #[cfg(unix)]
                ino: meta.ino(),
            },
        ))
    })()
    .map_err(|err| format!("Identify SSH executable: {err}"))?;
    if let Some((_, options)) = OPTIONS
        .lock()
        .unwrap()
        .get(&path)
        .filter(|(id, _)| *id == fingerprint)
    {
        return Ok(*options);
    }

    let mut supported = [None; 2];
    for (slot, (option, key)) in supported.iter_mut().zip([
        ("ForkAfterAuthentication=no", "forkafterauthentication"),
        ("GSSAPIDelegateCredentials=no", "gssapidelegatecredentials"),
    ]) {
        let mut command = std::process::Command::new(program);
        let empty = if cfg!(windows) { "NUL" } else { "/dev/null" };
        command.args(["-G", "-F", empty, "-o", option, "easl.invalid"]);
        let purpose = "SSH client capability check";
        let (exit, out, err) = ssh_output(command, purpose, 65536, stop).await?;
        if exit.success() {
            if config_value(&String::from_utf8_lossy(&out), key) == Some("no") {
                *slot = Some(option);
            }
        } else {
            let stderr = String::from_utf8_lossy(&err).to_ascii_lowercase();
            if !stderr.contains(&format!("bad configuration option: {key}"))
                && !stderr.contains(&format!("unsupported option \"{key}\""))
            {
                let reason = diagnostic(&err).unwrap_or_else(|| exit.to_string());
                return Err(format!("{purpose}: {reason}").into());
            }
        }
    }
    OPTIONS
        .lock()
        .unwrap()
        .insert(path, (fingerprint, supported));
    Ok(supported)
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

/// Where the images that a terminal takes go on its host.
pub(crate) struct ImageStage {
    destination: Destination,
    home: Home,
    session: String,
}

enum AttachTarget {
    Posix { destination: Destination, home: Home },
    #[cfg(windows)]
    Windows(String),
}

pub(crate) struct Attach {
    target: AttachTarget,
    tile: String,
    owners: Vec<String>,
}

impl TerminalHost {
    pub(crate) fn from_link(link: &Link) -> Option<Self> {
        let board = match link {
            #[cfg(unix)]
            Link::Socket(_) => BoardHost::Local,
            #[cfg(windows)]
            Link::Relay(relay) if relay.local_socket().is_some() => BoardHost::WindowsLocal,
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
            legacy_home: std::env::var_os(HOME_OVERRIDE).or_else(|| mac_app_home(link)),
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
        check_ids(board, tile)?;
        #[cfg(windows)]
        if matches!(self.board, BoardHost::WindowsLocal) && hosted.is_some() {
            return Err("Hosted terminals are not supported on Windows board hosts.".into());
        }
        let target = match self.board {
            #[cfg(windows)]
            BoardHost::WindowsLocal => {
                let home = terminal_home.ok_or("Terminal namespace: board host did not report terminalHome")?;
                if !Path::new(home).is_absolute() || home.chars().any(char::is_control) {
                    return Err("Terminal namespace: board.get terminalHome is not a valid absolute Windows path".into());
                }
                AttachTarget::Windows(home.to_owned())
            }
            _ => AttachTarget::Posix {
                destination: self.destination(hosted, true)?,
                home: self.home(terminal_home)?,
            },
        };
        Ok(Attach {
            target,
            tile: tile.to_owned(),
            owners: std::iter::once(board.to_owned())
                .chain(merged.iter().filter(|id| is_id(id)).cloned())
                .collect(),
        })
    }

    pub(crate) fn image_stage(
        &self,
        board: &str,
        tile: &str,
        hosted: Option<&str>,
        terminal_home: Option<&str>,
    ) -> Result<ImageStage, String> {
        check_ids(board, tile)?;
        Ok(ImageStage {
            destination: self.destination(hosted, false)?,
            home: self.home(terminal_home)?,
            session: format!("{board}-canvas-{tile}"),
        })
    }

    fn destination(&self, hosted: Option<&str>, tty: bool) -> Result<Destination, String> {
        Ok(match (&self.board, hosted) {
            #[cfg(windows)]
            (BoardHost::WindowsLocal, _) => return Err("Image paste is not supported on Windows board hosts.".into()),
            #[cfg(unix)]
            (BoardHost::Local, None) => Destination::Local,
            #[cfg(unix)]
            (BoardHost::Local, Some(host)) => Destination::Hosted(Ssh::new("ssh", host, tty)?),
            (BoardHost::Ssh { program, target }, None) => {
                Destination::Board(Ssh::new(program, target, tty)?)
            }
            (BoardHost::Ssh { program, .. }, Some(host)) => {
                Destination::Hosted(Ssh::new(program, host, tty)?)
            }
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

/// The Mac app does not report its home, but its socket is always there.
fn mac_app_home(link: &Link) -> Option<OsString> {
    let socket = match link {
        #[cfg(unix)]
        Link::Socket(socket) => socket.to_str()?,
        Link::Relay(relay) => relay.ssh_endpoint()?.1,
    };
    socket.strip_suffix("/easl.sock").filter(|home| home.ends_with("/Library/Application Support/Easl")).map(Into::into)
}

impl ImageStage {
    /// Copies each image, as its name and bytes, to the terminal's host, and gives their paths
    /// there as the words of one shell command.
    pub(crate) async fn copy(self, images: &[(String, Vec<u8>)]) -> Result<String, String> {
        let (_running, stop) = smol::channel::bounded(1);
        let failed = |failure: AttachFailure| match failure {
            AttachFailure::Permanent(reason) | AttachFailure::Transient(reason) => reason,
        };
        let home = match self.home {
            Home::Absolute(path) => path,
            Home::Probe(ssh, relative) => probe_home(ssh, &relative, &stop).await.map_err(failed)?,
        };
        let label = home_label(home.as_bytes());
        let mut paths = Vec::with_capacity(images.len());
        for (name, bytes) in images {
            let size = bytes.len().to_string();
            let args = ["stage", &label, &self.session, name, &size];
            let command = match &self.destination {
                #[cfg(unix)]
                Destination::Local => {
                    let mut command = std::process::Command::new("/bin/sh");
                    command.args(["-c", STAGE_IMAGE, "easl"]).args(args).env("EASL_PASTE_BASE", &home);
                    command
                }
                Destination::Board(ssh) | Destination::Hosted(ssh) => {
                    let base = if matches!(self.destination, Destination::Board(_)) {
                        Relay::quoted(&home)
                    } else {
                        r#""${EASL_PASTE_BASE:-$HOME/.local/state/easl}""#.to_owned()
                    };
                    let script = format!("export EASL_PASTE_BASE={base}\n{STAGE_IMAGE}");
                    let ssh = ssh.clone().prepare(Relay::remote_command(&script, &args), &stop).await.map_err(failed)?;
                    let mut command = std::process::Command::new(ssh.program);
                    command.args(ssh.args);
                    command
                }
            };
            let out = feed(command, bytes).await?;
            let path = std::str::from_utf8(&out).ok()
                .map(|path| path.strip_suffix('\n').unwrap_or(path))
                .filter(|path| {
                    absolute_home(path) && path.contains("/easl-paste-")
                        && path.ends_with(&format!("/{label}/{}/{name}", self.session))
                })
                .ok_or("The terminal's host returned an invalid image path.")?;
            paths.push(Relay::quoted(path));
        }
        Ok(paths.join(" "))
    }
}

/// Runs `command` on `input` and gives what it writes out, if it succeeds.
async fn feed(command: std::process::Command, input: &[u8]) -> Result<Vec<u8>, String> {
    use smol::process::{Command, Stdio};
    let mut command = command;
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let mut child = Command::from(command)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| format!("Couldn't copy the image: {err}"))?;
    #[cfg(unix)]
    let group = child.id() as libc::pid_t;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let copied = future::or(
        async {
            let write = async {
                // A script that refuses the image closes its end, and says why.
                let _ = stdin.write_all(input).await;
                let _ = stdin.close().await;
                drop(stdin);
            };
            Some(future::zip(write, child.output()).await.1)
        },
        async {
            Timer::after(STAGE_TIMEOUT).await;
            None
        },
    ).await;
    let Some(output) = copied else {
        #[cfg(unix)]
        // The copy owns its process group, including any SSH proxy command.
        unsafe { libc::kill(-group, libc::SIGKILL); }
        return Err("Copying the image timed out.".into());
    };
    let output = output.map_err(|err| format!("Couldn't copy the image: {err}"))?;
    if !output.status.success() {
        let reason = diagnostic(&output.stderr).unwrap_or_else(|| output.status.to_string());
        return Err(format!("Couldn't copy the image: {reason}"));
    }
    Ok(output.stdout)
}

impl Attach {
    pub(super) async fn command(self, stop: &Receiver<()>) -> Result<CommandBuilder, AttachFailure> {
        let session = format!("canvas-{}", self.tile);
        let (destination, home) = match self.target {
            AttachTarget::Posix { destination, home } => (destination, home),
            #[cfg(windows)]
            AttachTarget::Windows(home) => {
                let binary = crate::daemon_spawn::session_binary().map_err(AttachFailure::Permanent)?;
                let mut command = CommandBuilder::new(binary);
                command.args(["attach", "--guard", "--dir"]);
                command.arg(Path::new(&home).join("zmx"));
                command.arg("--expect-home");
                command.arg(home_label(home.as_bytes()));
                command.args(["--expect-tile", &self.tile]);
                for owner in &self.owners {
                    command.args(["--expect-board", owner]);
                }
                command.arg(session);
                return Ok(command);
            }
        };
        let home = match home {
            Home::Absolute(path) => path,
            Home::Probe(ssh, relative) => probe_home(ssh, &relative, stop).await?,
        };
        let label = home_label(home.as_bytes());
        let board = ["board", &home, &session, &self.tile, &label];
        let command = match destination {
            #[cfg(unix)]
            Destination::Local => {
                let mut command = CommandBuilder::new("/bin/sh");
                command.args(["-c", GUARD, "easl"]);
                command.args(board);
                command.args(&self.owners);
                command
            }
            Destination::Board(ssh) => ssh_attach(ssh, board, &self.owners, stop).await?,
            Destination::Hosted(ssh) => {
                ssh_attach(ssh, ["hosted", "", &session, &self.tile, &label], &self.owners, stop).await?
            }
        };
        Ok(command)
    }
}

async fn ssh_attach(ssh: Ssh, args: [&str; 5], owners: &[String], stop: &Receiver<()>) -> Result<CommandBuilder, AttachFailure> {
    let args: Vec<_> = args.into_iter().chain(owners.iter().map(String::as_str)).collect();
    let ssh = ssh.prepare(Relay::remote_command(GUARD, &args), stop).await?;
    let mut command = CommandBuilder::new(ssh.program);
    command.args(ssh.args);
    Ok(command)
}

fn absolute_home(path: &str) -> bool {
    path.starts_with('/') && !path.chars().any(char::is_control)
}

fn home_label(path: &[u8]) -> String {
    path.iter().map(|&b| {
        if b.is_ascii_alphanumeric() || b"._-".contains(&b) { b as char } else { '_' }
    }).collect()
}

fn check_ids(board: &str, tile: &str) -> Result<(), String> {
    if !is_id(board) || !is_id(tile) {
        return Err("Terminal board or tile ID is invalid".into());
    }
    Ok(())
}

fn is_id(id: &str) -> bool {
    id.split_once('_').is_some_and(|(prefix, value)| {
        !prefix.is_empty() && prefix.bytes().all(|b| b.is_ascii_lowercase())
            && !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

async fn home_probe_command(ssh: Ssh, relative: &str, stop: &Receiver<()>) -> Result<std::process::Command, AttachFailure> {
    let ssh = ssh.prepare(Relay::remote_command(RESOLVE_HOME, &[relative]), stop).await?;
    let mut command = std::process::Command::new(ssh.program);
    command.args(ssh.args);
    Ok(command)
}

async fn ssh_output(
    command: std::process::Command,
    purpose: &str,
    limit: u64,
    stop: &Receiver<()>,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>), AttachFailure> {
    #[cfg(target_os = "linux")]
    let (mut child, mut stdout, mut stderr) = easl_desktop::LinuxSshProbe::spawn_probe(command)
        .map_err(|err| format!("Start {purpose}: {err}"))?;
    #[cfg(not(target_os = "linux"))]
    let (mut child, mut stdout, mut stderr) = {
        use smol::process;
        let mut command = command;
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
            .map_err(|err| format!("Start {purpose}: {err}"))?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        (child, stdout, stderr)
    };
    let mut out = Vec::new();
    let mut err = Vec::new();
    let result = future::or(
        async {
            let _ = stop.recv().await;
            Err(AttachFailure::from("Terminal attach stopped"))
        },
        future::or(
            async {
                future::try_zip(
                    read_ssh_pipe(&mut stdout, &mut out, purpose, limit),
                    read_ssh_pipe(&mut stderr, &mut err, purpose, limit),
                )
                .await?;
                #[cfg(target_os = "linux")]
                let exit = child.wait_for_exit().await;
                #[cfg(not(target_os = "linux"))]
                let exit = child.status().await;
                exit.map_err(|err| format!("Wait for {purpose}: {err}").into())
            },
            async {
                Timer::after(HOME_PROBE_TIMEOUT).await;
                Err(format!("{purpose} timed out").into())
            },
        ),
    ).await;
    #[cfg(target_os = "linux")]
    let exit = {
        drop((stdout, stderr));
        let (exit, error) = child.stop().await;
        result?;
        if let Some(error) = error {
            return Err(format!("Stop {purpose}: {error}").into());
        }
        exit.expect("a stopped probe has an exit status")
    };
    #[cfg(not(target_os = "linux"))]
    let exit = match result {
        Ok(exit) => exit,
        Err(failure) => {
            #[cfg(unix)]
            // The probe owns a separate process group, including any SSH proxy command.
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL); }
            let _ = child.kill();
            drop((stdout, stderr));
            let _ = child.status().await;
            return Err(failure);
        }
    };
    Ok((exit, out, err))
}

async fn read_ssh_pipe(
    pipe: impl smol::io::AsyncRead + Unpin,
    buffer: &mut Vec<u8>,
    purpose: &str,
    limit: u64,
) -> Result<(), AttachFailure> {
    pipe.take(limit + 1)
        .read_to_end(buffer)
        .await
        .map_err(|err| format!("Read {purpose}: {err}"))?;
    if buffer.len() as u64 > limit {
        return Err(AttachFailure::Permanent(format!(
            "{purpose} produced too much output"
        )));
    }
    Ok(())
}

async fn probe_home(
    ssh: Ssh,
    relative: &str,
    stop: &Receiver<()>,
) -> Result<String, AttachFailure> {
    let command = home_probe_command(ssh, relative, stop).await?;
    let (exit, out, err) = ssh_output(command, "SSH home probe", 8192, stop).await?;
    if !exit.success() {
        if exit.code() == Some(REFUSAL_EXIT as i32) && let Some(reason) = guard_refusal(&out) {
            return Err(AttachFailure::Permanent(reason.to_owned()));
        }
        return Err(diagnostic(&err).unwrap_or_else(|| format!("SSH home probe exited with {exit}")).into());
    }
    out.rsplit(|&b| b == 0)
        .skip(1)
        .find_map(|field| field.strip_prefix(b"EASL-HOME="))
        .and_then(|path| std::str::from_utf8(path).ok())
        .filter(|path| absolute_home(path))
        .map(str::to_owned)
        .ok_or_else(|| AttachFailure::Permanent("Terminal namespace: SSH did not resolve an absolute board home".into()))
}

pub(super) fn guard_refusal(bytes: &[u8]) -> Option<&'static str> {
    guard_frames(bytes).find_map(|(_, line)| refusal_reason(line))
}

pub(super) fn guard_frames(bytes: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    // Require both line boundaries; the first row may be a truncated diagnostic.
    bytes
        .split_inclusive(|&b| b == b'\n')
        .scan(0, |end, line| {
            *end += line.len();
            Some((*end, line))
        })
        .skip(1)
        .filter_map(|(end, line)| {
            let line = line.strip_suffix(b"\n")?;
            Some((end, line.strip_suffix(b"\r").unwrap_or(line)))
        })
}

// The longest code occupies ten columns, including the prefix.
pub(super) fn refusal_reason(line: &[u8]) -> Option<&'static str> {
    Some(match line.strip_prefix(b"EASL!")? {
        b"HOME" => "Terminal namespace: SSH did not provide an absolute $HOME",
        b"DIR" => "Terminal namespace: zmx directory is missing on the terminal host",
        b"ZMX" => "zmx is not installed on the terminal host",
        b"OWNER" => "Terminal session belongs to another Easl board, instance, or tile",
        _ => return None,
    })
}

pub(super) fn diagnostic(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes).lines().rev().find_map(|line| {
        let line = line.trim();
        if line.is_empty() || line.as_bytes() == OWNED || refusal_reason(line.as_bytes()).is_some() || line.contains('\x1b') {
            return None;
        }
        Some(line.chars().filter(|c| !c.is_control()).take(240).collect())
    })
}

#[cfg(all(test, windows))]
#[test]
fn native_attach_guards_the_advertised_home_tile_and_board_owners() {
    let link = Link::Relay(Relay::local(
        Path::new(r"C:\Program Files\Easl\easld.exe"),
        Path::new(r"C:\Sockets\easl.sock"),
    ).unwrap());
    let host = TerminalHost::from_link(&link).unwrap();
    let home = Some(r"C:\Board Home\än");
    let attach = host.attach("brd_live", "obj_tile", None, &["brd_merged".into()], home).unwrap();
    let (_running, stop) = smol::channel::bounded(1);
    let command = smol::block_on(attach.command(&stop)).unwrap();
    let args = command.get_argv();
    assert!(Path::new(&args[0]).ends_with("easl-session.exe"));
    let expected = [
        "attach", "--guard", "--dir", r"C:\Board Home\än\zmx",
        "--expect-home", "C__Board_Home___n", "--expect-tile", "obj_tile",
        "--expect-board", "brd_live", "--expect-board", "brd_merged", "canvas-obj_tile",
    ].map(std::ffi::OsStr::new);
    assert!(args[1..].iter().map(OsString::as_os_str).eq(expected), "{args:?}");
    assert!(host.attach("brd_live", "obj_tile", Some("other"), &[], home).is_err());
    assert!(host.attach("brd_live", "obj_tile", None, &[], Some(r"C:relative")).is_err());
    assert!(host.image_stage("brd_live", "obj_tile", None, home).is_err());
    let subsystem = Link::Relay(Relay::ssh_subsystem("ssh", "winbox", None).unwrap());
    assert!(TerminalHost::from_link(&subsystem).is_none());
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_staged_image_is_private_on_its_host_and_a_refused_one_says_why() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("it's home");
        std::fs::create_dir(&home).unwrap();
        let host = TerminalHost { board: BoardHost::Local, legacy_home: None };
        let stage = |home: &Path| host.image_stage("brd_a", "obj_b", None, home.to_str()).unwrap();
        // Larger than a pipe holds, so that the copy must read while it is written.
        let image = vec![7; 300_000];
        let paths = smol::block_on(stage(&home).copy(&[("1.png".into(), image.clone()), ("2.gif".into(), b"x".to_vec())])).unwrap();
        let words = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("printf '%s\\n' {paths}")]).output().unwrap().stdout;
        let words = String::from_utf8(words).unwrap();
        let [first, second] = words.lines().collect::<Vec<_>>()[..] else { panic!("{words}") };
        assert_eq!(std::fs::read(first).unwrap(), image);
        assert_eq!(std::fs::metadata(first).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(second.contains("/easl-paste-") && second.ends_with("/brd_a-canvas-obj_b/2.gif"), "{second}");
        let refused = smol::block_on(stage(&dir.path().join("gone")).copy(&[("1.png".into(), image)])).unwrap_err();
        assert_eq!(refused, "Couldn't copy the image: easl: staging base is unavailable");
    }
    use crate::terminal::{Snapshot, Status, TerminalSession};
    use portable_pty::PtySize;
    use smol::channel;
    use std::{fs, path::{Path, PathBuf}, sync::atomic::{AtomicUsize, Ordering}, thread, time::Instant};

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
    list) exec cat "$(readlink "$ZMX_DIR"/canvas-*).list" ;;
    attach)
        if [ -f "$HOME/keep-pty-open" ]; then
            sleep 60 &
            printf '%s\n' "$!" > "$HOME/pty-helper"
        fi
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
if [ "$1" = -G ]; then
    if [ "$2" = -F ]; then
        case "$5" in
            ForkAfterAuthentication=no) printf 'forkafterauthentication no\n' ;;
            GSSAPIDelegateCredentials=no) printf 'gssapidelegatecredentials no\n' ;;
        esac
    else
        while [ "$#" -gt 0 ] && [ "$1" != -- ]; do shift; done
        printf 'hostname %s\nport 22\n' "$2"
        case "$2" in
            dns-error)
                printf '%s\n' 'ssh: Could not resolve hostname dns-error.private.invalid: Temporary failure in name resolution' >&2
                exit 255
                ;;
            bad-config)
                printf '%s\n' 'ssh_config: line 1: Bad configuration option: Bork' \
                    'ssh_config: terminating, 1 bad configuration options' >&2
                exit 255
                ;;
            proxy-command) printf 'proxycommand /bin/false\n' ;;
            delegate) printf 'gssapidelegatecredentials yes\n' ;;
            fork) printf 'forkafterauthentication yes\n' ;;
            jump-delegate) printf 'proxyjump delegate\n' ;;
            jump-fork) printf 'proxyjump fork\n' ;;
            jump-scope) printf 'proxyjump admin@[fe80::1%%bad+scope]:2200\n' ;;
            jump-uri) printf 'proxyjump ssh://%%6Fps@jump-one:2200,jump-two\n' ;;
        esac
    fi
    exit 0
fi
while [ "$#" -gt 0 ] && [ "$1" != -- ]; do shift; done
[ $# -eq 3 ] || exit 1
host=$2
root=${0%/*}
if [ "$host" = transport-error ]; then
    printf 'debug1: Sending command: %.900s\n' "$3" >&2
    printf '\nEASL!OWNER\nnc: /tmp/EASL!OWNER.sock: No such file or directory\n' >&2
    exit 255
fi
if [ "$host" = stalled ]; then
    sleep 60 &
    printf '%s\n' "$!" > "$root/probe-helper"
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

        fn openssh_config(&self) -> (PathBuf, PathBuf) {
            let config = self.0.join("ssh_config");
            let wrapper = self.0.join("ssh config fixture");
            script(
                &wrapper,
                r#"#!/bin/sh
ssh=${EASL_TEST_SSH:-ssh}
if [ "$1" = -G ] && [ "$2" = -F ]; then exec "$ssh" "$@"; fi
if [ "$1" = -G ]; then
    shift
else
    expect_forward=
    for arg do
        if [ "$expect_forward" = yes ]; then printf 'forward_fixture %s\n' "$arg"; break; fi
        if [ "$arg" = -W ]; then expect_forward=yes; fi
    done
fi
exec "$ssh" -G -F "${0%/*}/ssh_config" "$@"
"#,
            );
            (config, wrapper)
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

    /// Writes a script from a child process. A file open for writing here leaks into whatever
    /// another test forks meanwhile, and running it then fails as busy (ETXTBSY).
    pub(crate) fn script(path: &Path, contents: &str) {
        let mut writer = std::process::Command::new("/bin/sh")
            .args(["-c", r#"cat > "$0" && chmod 700 "$0""#])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut writer.stdin.take().unwrap(), contents.as_bytes()).unwrap();
        assert!(writer.wait().unwrap().success());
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

    pub(crate) fn transport_failure_session() -> TerminalSession {
        let fixture = Fixture::new();
        let attach = fixture.host("transport-error").attach(BOARD, TILE, None, &[], Some("/board")).unwrap();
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
        assert_reaped(pid);
    }

    fn assert_reaped(pid: libc::pid_t) {
        #[cfg(target_os = "linux")]
        {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat"));
            assert!(
                matches!(&stat, Err(err) if err.kind() == std::io::ErrorKind::NotFound),
                "process {pid} remains in /proc: {stat:?}"
            );
        }
        #[cfg(not(target_os = "linux"))]
        {
            assert_eq!(unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) }, -1);
            assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
        }
    }

    #[cfg(target_os = "linux")]
    fn close_board_relay() {
        use easl_desktop::{BoardTarget, BoardUpdate, Follower, TransportError};
        let relay = Relay::command("/bin/false").unwrap();
        let (updates, _, _, worker) = Follower::new(Link::Relay(relay)).connect(BoardTarget::Discover);
        smol::block_on(worker);
        assert!(matches!(updates.try_recv().unwrap(),
            BoardUpdate::Ended(TransportError::RelayEnded { exit: Some(status), .. })
            if status.code() == Some(1)));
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
    get) # It has just started, and has its labels the next time.
        if [ -e "$ZMX_DIR/asked" ]; then exec cat "$ZMX_DIR/$2.labels"; fi
        : > "$ZMX_DIR/asked" ;;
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
    fn a_terminal_of_the_mac_app_is_found_in_its_directory_with_the_zmx_that_it_answers() {
        let fixture = Fixture::new();
        // As short as a socket's path has to be.
        let temp = tempfile::Builder::new().prefix("easl-mac-").tempdir_in("/tmp").unwrap();
        // SAFETY: getuid has no preconditions.
        let sessions = temp.path().join(format!("zmx-{}", unsafe { libc::getuid() }));
        fs::create_dir(&sessions).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(sessions.join(format!("canvas-{TILE}"))).unwrap();
        let path = fixture.board_home();
        fixture.labels("board", BOARD, &home_label(path.as_os_str().as_encoded_bytes()), TILE);
        let labels = format!("canvas-{TILE}.labels");
        fs::copy(path.join("zmx").join(&labels), sessions.join(&labels)).unwrap();
        fs::remove_file(path.join("zmx").join(labels)).unwrap();
        let programs = fixture.0.join("programs");
        fs::create_dir(&programs).unwrap();
        script(&programs.join("getconf"), &format!("#!/bin/sh\n[ \"$1\" = DARWIN_USER_TEMP_DIR ] && echo {}/\n", temp.path().display()));
        script(&programs.join("zmx"), "#!/bin/sh\necho 'another version' >&2\nexit 1\n");
        let own = fixture.0.join("board/.local/bin/zmx");
        script(&own, r#"#!/bin/sh
case "$1" in
    get) exec cat "$ZMX_DIR/$2.labels" ;;
    attach) printf '%s\n' "$0 $ZMX_DIR" ;;
esac
"#);
        let host = TerminalHost::from_link(&Link::Socket("/tmp/easl.sock".into())).unwrap();
        let (_stop, receive) = channel::bounded(1);
        let command = smol::block_on(host.attach(BOARD, TILE, None, &[], path.to_str()).unwrap().command(&receive)).unwrap();
        let argv = command.get_argv();
        let output = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .env("HOME", fixture.0.join("board"))
            .env("PATH", format!("{}:/bin:/usr/bin", programs.display()))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), format!("\nEASL-OWNED\n{} {}\n", own.display(), sessions.display()));
    }

    #[test]
    fn only_the_mac_apps_socket_tells_the_home_of_a_host_that_does_not() {
        let home = |socket: &str| {
            let link = Link::Relay(Relay::ssh("ssh", "mac", Some(socket)).unwrap());
            mac_app_home(&link)
        };
        let app = "/Users/me/Library/Application Support/Easl";
        assert_eq!(home(&format!("{app}/easl.sock")), Some(app.into()));
        assert_eq!(home(SOCKET), None);
        assert_eq!(mac_app_home(&Link::Socket(format!("{app}/easl.sock").into())), Some(app.into()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn local_terminal_reaps_wayland_clipboard_owner_after_selection_loss() {
        use std::{io::Write as _, process::Command};

        const CHILD: &str = "EASL_TEST_LOCAL_TERMINAL_CLIPBOARD";
        let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) else {
            let fixture = Fixture::new();
            let home = fixture.board_home();
            fixture.labels("board", BOARD, &home_label(home.as_os_str().as_encoded_bytes()), TILE);
            let programs = fixture.0.join("board/.local/bin");
            script(&programs.join("zmx"), r#"#!/bin/sh
case "$1" in
    get) exec cat "$ZMX_DIR/$2.labels" ;;
    attach) echo "$$" > "$HOME/terminal-pid"; printf '\033[2J\033[H'; exec sleep 60 ;;
esac
"#);
            script(&programs.join("wl-copy"), r#"#!/bin/sh
set -e
cat > "$HOME/copied"
(read -r lost < "$HOME/selection-lost") &
echo "$!" > "$HOME/owner-pid"
"#);
            assert!(Command::new("mkfifo").arg(fixture.0.join("board/selection-lost")).status().unwrap().success());
            // A fresh process ensures no board relay or SSH probe has enabled subreaping.
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "terminal_pty::tests::local_terminal_reaps_wayland_clipboard_owner_after_selection_loss"])
                .env(CHILD, &fixture.0)
                .env("HOME", fixture.0.join("board"))
                .env("PATH", format!("{}:/bin:/usr/bin", programs.display()))
                .output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
            return;
        };

        let home = root.join("board").join(RELATIVE_HOME.strip_prefix("~/").unwrap());
        let host = TerminalHost::from_link(&Link::Socket(root.join("easl.sock"))).unwrap();
        let attach = host.attach(BOARD, TILE, None, &[], home.to_str()).unwrap();
        let (session, receive) = start(attach);
        assert_eq!(wait_for(&session, &receive, |s| s.status != Status::Connecting).status, Status::Ready);
        let pid = |name| fs::read_to_string(root.join("board").join(name)).unwrap().trim().parse().unwrap();
        stop_and_reap(session, &receive, pid("terminal-pid"));

        let mut selection = fs::OpenOptions::new().read(true).write(true)
            .open(root.join("board/selection-lost")).unwrap();
        let copied = crate::clipboard::test_wayland_copy("still on the clipboard");
        let owner: libc::pid_t = pid("owner-pid");
        let proc = PathBuf::from(format!("/proc/{owner}"));
        let status = fs::read_to_string(proc.join("status"));
        selection.write_all(b"lost\n").unwrap();
        assert!(copied);
        assert_eq!(fs::read_to_string(root.join("board/copied")).unwrap(), "still on the clipboard");
        let status = status.unwrap();
        let parent = format!("PPid:\t{}", std::process::id());
        assert!(status.lines().any(|line| line == parent), "{status}");
        assert!(!status.contains("State:\tZ"), "{status}");
        let deadline = Instant::now() + Duration::from_secs(3);
        while proc.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_reaped(owner);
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
            b"EASL-OWNED\x1b[2J\x1b[H\nEASL!OWNER\nzmx server said: connection refused\n",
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
    fn ssh_capabilities_refresh_after_atomic_executable_replacement() {
        let fixture = Fixture::new();
        let ssh = fixture.0.join("ssh");
        let modern = fixture.0.join("modern");
        fs::rename(&ssh, &modern).unwrap();
        script(
            &ssh,
            r#"#!/bin/sh
if [ "$2" = -F ]; then
    printf 'command-line: Bad configuration option: %s\n' "${5%=no}" >&2
    exit 255
fi
printf 'hostname board\nport 22\n'
"#,
        );
        let (_stop, receive) = channel::bounded(1);
        let command = || {
            let attach = fixture
                .host("board")
                .attach(BOARD, TILE, None, &[], Some("/board"))
                .unwrap();
            smol::block_on(attach.command(&receive)).unwrap()
        };
        let options = ["ForkAfterAuthentication=no", "GSSAPIDelegateCredentials=no"];
        let old = command();
        assert!(
            options
                .iter()
                .all(|option| !old.get_argv().iter().any(|arg| arg == *option))
        );
        fs::rename(modern, ssh).unwrap();
        let new = command();
        assert!(
            options
                .iter()
                .all(|option| new.get_argv().iter().any(|arg| arg == *option))
        );
    }

    #[test]
    fn ssh_attach_rejects_unsafe_effective_options_on_destination_and_hops() {
        let fixture = Fixture::new();
        let (_stop, receive) = channel::bounded(1);
        for (target, option) in [
            ("delegate", "gssapidelegatecredentials"),
            ("jump-delegate", "gssapidelegatecredentials"),
            ("fork", "forkafterauthentication"),
            ("jump-fork", "forkafterauthentication"),
            ("jump-scope", "configure an SSH Host alias for that hop"),
            ("jump-uri", "configure an SSH Host alias for that hop"),
        ] {
            let attach = fixture
                .host(target)
                .attach(BOARD, TILE, None, &[], Some("/board"))
                .unwrap();
            let failure = smol::block_on(attach.command(&receive)).err();
            assert!(
                matches!(&failure, Some(AttachFailure::Permanent(reason)) if reason.contains(option)),
                "{target}: {failure:?}"
            );
        }
    }

    #[test]
    fn ssh_config_runtime_failure_retries_but_syntax_and_policy_refusals_do_not() {
        let fixture = Fixture::new();
        let (_stop, receive) = channel::bounded(1);
        let failure = |target| {
            let attach = fixture
                .host(target)
                .attach(BOARD, TILE, None, &[], Some("/board"))
                .unwrap();
            smol::block_on(attach.command(&receive)).err().unwrap()
        };
        assert!(
            matches!(failure("dns-error"), AttachFailure::Transient(reason)
            if reason.contains("Temporary failure in name resolution"))
        );
        assert!(
            matches!(failure("bad-config"), AttachFailure::Permanent(reason)
            if reason.contains("bad configuration option"))
        );
        assert!(
            matches!(failure("proxy-command"), AttachFailure::Permanent(reason)
            if reason.contains("ProxyCommand"))
        );
        let (config, wrapper) = fixture.openssh_config();
        fs::write(config, "Host loopback\n    ProxyJump loopback\n").unwrap();
        let ssh = Ssh::new(wrapper.to_str().unwrap(), "loopback", true).unwrap();
        let refusal = smol::block_on(ssh.prepare("true".into(), &receive)).err();
        assert_eq!(
            refusal,
            Some(AttachFailure::Permanent(
                "SSH configuration check: jumphost loop via loopback".into()
            ))
        );
        eprintln!("real OpenSSH self-loop requires manual retry: {refusal:?}");
    }

    #[test]
    fn stalled_ssh_capability_probe_cancels_without_blocking_other_clients() {
        let fixture = Fixture::new();
        let stalled = fixture.0.join("stalled-ssh");
        script(
            &stalled,
            r#"#!/bin/sh
printf '%s\n' "$$" > "${0%/*}/capability-pid"
exec sleep 60
"#,
        );
        let (stop, receive) = channel::bounded(1);
        let (_fast_stop, fast_receive) = channel::bounded(1);
        let fast = fixture.0.join("ssh");
        let phase = std::cell::Cell::new("start the stalled probe");
        let (result, (pid, cancelled)) = smol::block_on(future::or(
            async {
                future::zip(ssh_capabilities(&stalled, &receive), async {
                    let pid = loop {
                        if let Ok(pid) = fs::read_to_string(fixture.0.join("capability-pid"))
                            && let Ok(pid) = pid.trim().parse::<libc::pid_t>()
                        {
                            break pid;
                        }
                        Timer::after(Duration::from_millis(5)).await;
                    };
                    phase.set("finish the fast probe while the stalled probe is live");
                    assert_eq!(
                        ssh_capabilities(&fast, &fast_receive).await.unwrap(),
                        [
                            Some("ForkAfterAuthentication=no"),
                            Some("GSSAPIDelegateCredentials=no")
                        ]
                    );
                    assert_eq!(
                        unsafe { libc::kill(pid, 0) },
                        0,
                        "stalled probe exited before cancellation"
                    );
                    phase.set("cancel and reap the stalled probe");
                    let cancelled = Instant::now();
                    stop.close();
                    (pid, cancelled)
                })
                .await
            },
            async {
                Timer::after(Duration::from_secs(10)).await;
                panic!("timed out waiting to {}", phase.get());
            },
        ));
        assert!(
            cancelled.elapsed() < Duration::from_secs(3),
            "stalled probe did not cancel promptly: {:?}", cancelled.elapsed()
        );
        assert_eq!(
            result,
            Err(AttachFailure::Transient("Terminal attach stopped".into()))
        );
        assert_eq!(
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    #[test]
    fn ssh_attach_and_home_probe_disable_forwarding_and_delegation_in_effective_configuration() {
        let fixture = Fixture::new();
        let (config, wrapper) = fixture.openssh_config();
        let private_hosts = std::env::var_os("EASL_TEST_SSH_PRIVATE_HOSTS").is_some();
        let ssh = std::env::var_os("EASL_TEST_SSH").unwrap_or_else(|| "ssh".into());
        let dump = |file: &Path, args: &[&std::ffi::OsStr]| {
            let output = std::process::Command::new(&ssh).args(["-G", "-F"]).arg(file)
                .args(args).output().expect("OpenSSH is required to verify the terminal SSH configuration");
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        let defaults = dump(Path::new("/dev/null"), &["board".as_ref(), "true".as_ref()]);
        let config_options = ["ForkAfterAuthentication", "GSSAPIAuthentication", "GSSAPIDelegateCredentials"]
            .into_iter().filter(|option| config_value(&defaults, &option.to_ascii_lowercase()).is_some())
            .map(|option| format!("    {option} yes\n")).collect::<String>();
        let config_for = |board_proxy: &str, hosted_proxy: &str, hop_proxy: &str, hop2: &str| {
            format!(
                "\
IgnoreUnknown UseKeychain\n\
UseKeychain yes\n\
Host board\n\
    HostName board.example.invalid\n\
    {board_proxy}\n\
Host hosted\n\
    HostName terminal.example.invalid\n\
    {hosted_proxy}\n\
Host jump-one\n\
    HostName ::1\n\
    {hop_proxy}\n\
Host jump-two\n\
    HostName jump-two.example.invalid\n\
    Port 2222\n\
Host hop1\n\
    HostName ::1\n\
Host hop2\n\
    {hop2}\n\
    CanonicalizeHostname yes\n\
    CanonicalDomains private.invalid\n\
    CanonicalizeFallbackLocal no\n\
Host *\n\
    User easl-user\n\
    ForwardAgent yes\n\
    ForwardX11 yes\n\
    ForwardX11Trusted yes\n\
    StrictHostKeyChecking no\n\
    NoHostAuthenticationForLocalhost yes\n\
    LocalForward 40000 localhost:22\n\
    RemoteForward 40001 localhost:22\n\
    DynamicForward 40002\n\
{config_options}"
            )
        };
        let link = Link::Relay(Relay::ssh(wrapper.to_str().unwrap(), "board", Some(SOCKET)).unwrap());
        let mut host = TerminalHost::from_link(&link).unwrap();
        host.legacy_home = Some(RELATIVE_HOME.into());
        let (_stop, receive) = channel::bounded(1);
        let attach_command = || {
            let attach = host.attach(BOARD, TILE, Some("hosted"), &[], Some("/board/home")).unwrap();
            smol::block_on(attach.command(&receive))
        };
        let probe_command = || {
            let attach = host.attach(BOARD, TILE, None, &[], None).unwrap();
            let AttachTarget::Posix { home: Home::Probe(ssh, relative), .. } = attach.target else { panic!("expected an SSH board home probe") };
            smol::block_on(home_probe_command(ssh, &relative, &receive))
        };
        let hardened = |effective: &str, hostname: &str, user: &str, tty: &str| {
            let get = |key| config_value(effective, key);
            for key in ["forkafterauthentication", "gssapidelegatecredentials"] {
                let expected = config_value(&defaults, key).map(|_| "no");
                assert_eq!(get(key), expected, "{hostname} {key}");
                eprintln!("{hostname} {key} {:?}", get(key));
            }
            let auth = config_value(&defaults, "gssapiauthentication").map(|_| "yes");
            assert_eq!(get("gssapiauthentication"), auth);
            eprintln!("{hostname} gssapiauthentication {:?}", get("gssapiauthentication"));
            for (key, expected) in [
                ("hostname", hostname), ("user", user),
                ("clearallforwardings", "yes"), ("forwardagent", "no"), ("forwardx11", "no"),
                ("forwardx11trusted", "no"),
                ("nohostauthenticationforlocalhost", "no"),
            ] {
                assert_eq!(get(key), Some(expected), "{key}");
            }
            if hostname == "::1" {
                eprintln!("::1 nohostauthenticationforlocalhost=no");
            }
            if tty == "force" {
                assert_eq!(get("requesttty"), Some("force"));
            } else {
                assert!(matches!(get("requesttty"), Some("false" | "no")));
            }
            assert!(matches!(get("stricthostkeychecking"), Some("true" | "yes")));
            for key in ["localforward", "remoteforward", "dynamicforward", "proxyjump"] {
                assert_eq!(get(key), None, "{key}");
            }
        };
        let anchored = "HostName hop2.private.invalid.\n    CanonicalizeMaxDots 4\n    Port 2222";
        let anchored_policy =
            "\nMatch canonical host hop2.private.invalid\n    ProxyCommand /bin/false\n";
        let ignored = fixture.0.join("ignored config");
        let included = fixture.0.join("canonical config");
        let include = format!("\nInclude \"{}\"\n", included.display());
        let warned = format!(
            "{include}\nHost unused\n    KerberosAuthentication no\n    RSAAuthentication no\n"
        );
        // Apple OpenSSH drops a zone that doesn't name a local interface from its hostname dump.
        let scoped_host = if cfg!(target_os = "macos") { "fe80::1%lo0" } else { "fe80::1%lo" };
        let scoped_route = format!("ProxyJump admin@[{scoped_host}]:2200");
        let scoped_hops = [(scoped_host, "admin", "2200")];
        let mut routes = vec![
            ("", &[][..], "", ""),
            (
                "ProxyJump proxy@jump-one:2200",
                &[("::1", "proxy", "2200")][..],
                "",
                "",
            ),
            (
                "ProxyJump proxy@jump-one:2200,jump-two",
                &[
                    ("::1", "proxy", "2200"),
                    ("jump-two.example.invalid", "easl-user", "2222"),
                ][..],
                "",
                "",
            ),
            (
                "ProxyJump user@hop1:2200,hop2",
                &[("::1", "user", "2200"), ("hop2", "easl-user", "2222")][..],
                "Port 2222",
                "",
            ),
            (
                "ProxyJump ssh://ops@jump-one:2200,jump-two",
                &[
                    ("::1", "ops", "2200"),
                    ("jump-two.example.invalid", "easl-user", "2222"),
                ][..],
                "",
                "",
            ),
            (
                scoped_route.as_str(),
                &scoped_hops[..],
                "",
                "",
            ),
        ];
        if private_hosts {
            fs::write(&ignored, "Match all\n    ProxyCommand /bin/false\n").unwrap();
            fs::write(
                &included,
                format!(
                    "Host not-hop2\n    Include \"{}\"\n{anchored_policy}",
                    ignored.display()
                ),
            )
            .unwrap();
            routes.push((
                "ProxyJump user@hop1:2200,hop2",
                &[
                    ("::1", "user", "2200"),
                    ("hop2.private.invalid.", "easl-user", "2222"),
                ],
                anchored,
                include.as_str(),
            ));
            routes.push((
                "ProxyJump user@hop1:2200,hop2",
                &[
                    ("::1", "user", "2200"),
                    ("hop2.private.invalid.", "easl-user", "2222"),
                ],
                anchored,
                warned.as_str(),
            ));
        }
        for (route, hops, hop2, policy) in routes {
            fs::write(&config, config_for(route, route, "", hop2) + policy).unwrap();
            if hop2 == anchored {
                let direct = dump(&config, &["hop2".as_ref(), "true".as_ref()]);
                assert_eq!(
                    config_value(&direct, "hostname"),
                    Some("hop2.private.invalid")
                );
                assert_eq!(config_value(&direct, "proxycommand"), Some("/bin/false"));
            }
            if policy == warned {
                let output = std::process::Command::new(&ssh)
                    .args(["-G", "-F"])
                    .arg(&config)
                    .args(["hop2", "true"])
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("Unsupported option \"rsaauthentication\"")
                );
            }
            for target in ["board", "hosted", "jump-one", "jump-two"] {
                let control = dump(&config, &[target.as_ref(), "true".as_ref()]);
                for key in ["forkafterauthentication", "gssapiauthentication", "gssapidelegatecredentials"] {
                    assert_eq!(config_value(&control, key), config_value(&defaults, key).map(|_| "yes"), "{target} {key}");
                }
                assert_eq!(config_value(&control, "nohostauthenticationforlocalhost"), Some("yes"));
            }
            let command = attach_command().unwrap();
            let probe = probe_command().unwrap();
            for (args, hostname, tty) in [
                (command.get_argv()[1..].iter().map(OsString::as_os_str).collect::<Vec<_>>(), "terminal.example.invalid", "force"),
                (probe.get_args().collect(), "board.example.invalid", "no"),
            ] {
                assert!(!args.iter().any(|arg| arg.to_string_lossy().contains("IgnoreUnknown=")));
                assert!(!args.last().unwrap().to_string_lossy().contains("EASL!"));
                eprintln!("{tty} {hostname} route={route:?}: IgnoreUnknown UseKeychain accepted");
                let effective = dump(&config, &args);
                hardened(&effective, hostname, "easl-user", tty);
                let mut forward = format!("[{hostname}]:22");
                let mut effective = effective;
                for &(host, user, port) in hops.iter().rev() {
                    let proxy = config_value(&effective, "proxycommand").expect("explicit hardened ProxyCommand");
                    // The wrapper only runs ssh -G, including when OpenSSH would run ssh -W.
                    let output = std::process::Command::new("/bin/sh")
                        .args(["-c", &proxy.replace("%%", "%")]).output().unwrap();
                    assert!(output.status.success(), "{output:?}");
                    effective = String::from_utf8(output.stdout).unwrap();
                    assert_eq!(config_value(&effective, "forward_fixture"), Some(forward.as_str()));
                    assert_eq!(config_value(&effective, "port"), Some(port));
                    hardened(&effective, host, user, "no");
                    forward = format!("[{host}]:{port}");
                }
                assert!(config_value(&effective, "proxycommand").is_none());
            }
            if hop2 == anchored {
                eprintln!(
                    "attach and probe preserve anchored hop2.private.invalid. without a proxy refusal"
                );
            }
            if policy == warned {
                eprintln!("attach and probe accept anchored route with unused Host warnings");
            }
        }
        let mut refused = vec![
            ("ProxyCommand /bin/false", "", "", "", "ProxyCommand"),
            (
                "ProxyJump jump-one",
                "ProxyCommand /bin/false",
                "",
                "",
                "proxy directives on a jump host",
            ),
            (
                "ProxyJump user@hop1:2200,hop2",
                "",
                "",
                "\nMatch canonical originalhost hop2\n    ProxyCommand /bin/false\n",
                "proxy directives on a jump host",
            ),
        ];
        let always_policy = "\nMatch canonical host hop2.private.invalid\n    ProxyCommand /bin/false\n    Port 2202\n";
        if private_hosts {
            let route = "ProxyJump user@hop1:2200,hop2";
            let always = "CanonicalizeHostname always";
            fs::write(
                &config,
                config_for(route, route, "", always) + always_policy,
            )
            .unwrap();
            let control = dump(&config, &["hop2".as_ref(), "true".as_ref()]);
            assert_eq!(
                config_value(&control, "hostname"),
                Some("hop2.private.invalid")
            );
            assert_eq!(config_value(&control, "proxycommand"), Some("/bin/false"));
            assert_eq!(config_value(&control, "port"), Some("2202"));
            refused.push((
                route,
                "",
                always,
                always_policy,
                "proxy directives on a jump host",
            ));
            refused.push((
                route,
                "",
                anchored,
                "\nMatch canonical host hop2.private.invalid.\n    ProxyCommand /bin/false\n",
                "proxy directives on a jump host",
            ));
            refused.push((
                route,
                "",
                anchored,
                "\nMatch canonical host hop2.private.invalid.\n    ProxyJump none\n    ProxyCommand /bin/false\n",
                "proxy directives on a jump host",
            ));
        }
        for (route, hop_proxy, hop2, extra, expected) in refused {
            fs::write(&config, config_for(route, route, hop_proxy, hop2) + extra).unwrap();
            for refusal in [attach_command().err(), probe_command().err()] {
                assert!(matches!(&refusal, Some(AttachFailure::Permanent(reason)) if reason.contains(expected)), "{refusal:?}");
            }
            eprintln!("attach and probe refuse {expected}");
            if hop2 == "CanonicalizeHostname always" {
                eprintln!(
                    "attach and probe refuse name-sensitive canonical proxy on hop2.private.invalid"
                );
            }
            if hop2 == anchored {
                eprintln!(
                    "attach and probe refuse a proxy selected by Match canonical on the anchored name"
                );
            }
            if extra.contains("ProxyJump none") {
                eprintln!("attach and probe refuse effective ProxyCommand after ProxyJump none");
            }
        }
        if private_hosts {
            let route = "ProxyJump user@hop1:2200,hop2";
            fs::write(
                &config,
                config_for(route, route, "", anchored)
                    + &"\nMatch originalhost hop2\n    ServerAliveInterval 15\n".repeat(500),
            )
            .unwrap();
            let start = Instant::now();
            for failure in [attach_command().err(), probe_command().err()] {
                assert_eq!(
                    failure,
                    Some(AttachFailure::Permanent(
                        "SSH proxy policy check produced too much output".into()
                    ))
                );
            }
            assert!(start.elapsed() < Duration::from_secs(3));
            eprintln!(
                "attach and probe reject over-cap OpenSSH policy trace in {:?}",
                start.elapsed()
            );
        }
        let direct = "CanonicalizeHostname yes\n    CanonicalDomains none\n    CanonicalizeMaxDots 4\n    CanonicalizeFallbackLocal no";
        fs::write(&config, config_for(direct, direct, "", "")).unwrap();
        for failure in [attach_command().err(), probe_command().err()] {
            assert!(
                matches!(&failure, Some(AttachFailure::Transient(reason)) if reason.contains("Could not resolve host")),
                "{failure:?}"
            );
            eprintln!("real OpenSSH DNS lookup failure remains transient: {failure:?}");
        }
    }

    #[test]
    fn ssh_output_reaps_on_overflow_without_waiting_for_the_other_pipe() {
        #[cfg(target_os = "linux")]
        close_board_relay();
        let fixture = Fixture::new();
        let (_stop, receive) = channel::bounded(1);
        for fd in ["1", "2"] {
            let start = Instant::now();
            let mut command = std::process::Command::new("/bin/sh");
            command
                .args([
                    "-c",
                    r#"
sleep 60 &
printf '%s\n%s\n' "$$" "$!" > "$1"
while :; do printf '%1024s' x >&"$2"; done
"#,
                    "ssh-fixture",
                ])
                .arg(fixture.0.join("overflow"))
                .arg(fd);
            assert_eq!(
                smol::block_on(ssh_output(
                    command,
                    "SSH proxy policy check",
                    65536,
                    &receive
                ))
                .unwrap_err(),
                AttachFailure::Permanent("SSH proxy policy check produced too much output".into())
            );
            let pids = fs::read_to_string(fixture.0.join("overflow")).unwrap();
            let (leader, helper) = pids.trim_end().split_once('\n').unwrap();
            assert_reaped(leader.parse().unwrap());
            assert_reaped(helper.parse().unwrap());
            assert!(start.elapsed() < Duration::from_secs(3));
            eprintln!("fd {fd}: terminated and reaped in {:?}", start.elapsed());
        }
    }

    #[test]
    fn the_guard_script_tells_the_size_of_the_session_before_its_screen_and_whenever_it_changes() {
        #[cfg(target_os = "linux")]
        close_board_relay();
        let fixture = Fixture::new();
        let path = fixture.board_home();
        fixture.labels("board", BOARD, &home_label(path.as_os_str().as_encoded_bytes()), TILE);
        // The session's program, on a terminal that another viewer gave its size.
        let size = |rows, cols| PtySize { rows, cols, ..PtySize::default() };
        let theirs = portable_pty::native_pty_system().openpty(size(30, 100)).unwrap();
        let mut program = CommandBuilder::new("sleep");
        program.arg("60");
        let mut program = theirs.slave.spawn_command(program).unwrap();
        let line = |name: &str, pid, clients| format!("name=canvas-{name}\tpid={pid}\tclients={clients}\tcreated=1\tcmd=x\n");
        let list = [
            line("obj_terminal2", 1, 1), line(TILE, program.process_id().unwrap(), 1), line(TILE, 1, 1),
        ].concat();
        fs::write(path.join(format!("zmx/canvas-{TILE}.list")), list).unwrap();

        let (session, receive) = start(fixture.host("board").attach(BOARD, TILE, None, &[], path.to_str()).unwrap());
        let first = wait_for(&session, &receive, |s| s.screen.contents().contains("initial"));
        assert_eq!((first.screen.size(), first.guest), ((30, 100), true));
        assert!(!session.misdrawn());
        theirs.master.resize(size(40, 90)).unwrap();
        wait_for(&session, &receive, |s| s.screen.size() == (40, 90));
        assert!(session.misdrawn());
        session.write(b"a".to_vec());
        assert!(!wait_for(&session, &receive, |s| s.screen.size() == (24, 80)).guest);

        // Nothing of the script holds the terminal open once the attach client has ended.
        let attach = fixture.pid("board/attached");
        unsafe { libc::kill(attach, libc::SIGKILL); }
        wait_for(&session, &receive, |_| session.is_finished());
        program.kill().unwrap();
        program.wait().unwrap();
    }

    /// What makes this viewer the one that typed last may only go to a zmx that is known to keep it from the
    /// program.
    #[test]
    #[cfg(target_os = "linux")]
    fn the_guard_script_takes_a_session_only_from_a_zmx_that_answers_as_it_should() {
        use std::{io::{Read, Write}, net::Shutdown, os::unix::net::UnixListener, sync::mpsc};
        const MORE_THAN_ZMX_KEEPS: usize = 256 * 1024 + 1;
        let message = |kind: u8, body: &[u8]| [&[kind], &(body.len() as u32).to_le_bytes()[..], &[0; 3], body].concat();
        for answers in [true, false] {
            let fixture = Fixture::new();
            let path = fixture.board_home();
            fixture.labels("board", BOARD, &home_label(path.as_os_str().as_encoded_bytes()), TILE);
            let size = |pixel_width| PtySize { rows: 24, cols: 80, pixel_width, pixel_height: 0 };
            let theirs = portable_pty::native_pty_system().openpty(size(0)).unwrap();
            let mut program = CommandBuilder::new("sleep");
            program.arg("60");
            let mut program = theirs.slave.spawn_command(program).unwrap();
            let socket = path.join(format!("zmx/canvas-{TILE}"));
            fs::write(socket.with_added_extension("list"),
                format!("name=canvas-{TILE}\tpid={}\tclients=1\n", program.process_id().unwrap())).unwrap();
            let listener = UnixListener::bind(&socket).unwrap();
            let zmx = thread::spawn(move || {
                let (mut client, _) = listener.accept().unwrap();
                let mut asks = [0; 8];
                client.read_exact(&mut asks).unwrap();
                assert_eq!(asks, message(19, b"")[..]);
                let mut taken = Vec::new();
                client.write_all(&message(1, b"screen")).unwrap();
                if answers {
                    client.write_all(&message(21, b"A=b")).unwrap();
                    taken.resize(8 + MORE_THAN_ZMX_KEEPS, 0);
                    client.read_exact(&mut taken).unwrap();
                    client.write_all(&message(2, &[24, 0, 80, 0])).unwrap();
                }
                client.shutdown(Shutdown::Write).unwrap();
                client.read_to_end(&mut taken).unwrap();
                taken
            });

            let host = TerminalHost { board: BoardHost::Local, legacy_home: None };
            let (_stop, stop) = channel::bounded(1);
            let mut guard = smol::block_on(host.attach(BOARD, TILE, None, &[], path.to_str()).unwrap().command(&stop)).unwrap();
            guard.env("HOME", fixture.0.join("board"));
            guard.env("PATH", format!("{}:/usr/bin:/bin", fixture.0.join("board/.local/bin").display()));
            let pty = portable_pty::native_pty_system().openpty(size(80)).unwrap();
            let mut guard = pty.slave.spawn_command(guard).unwrap();
            drop(pty.slave);
            let mut output = pty.master.try_clone_reader().unwrap();
            let (send, reads) = mpsc::channel();
            thread::spawn(move || {
                let mut bytes = [0; 4096];
                while let Ok(n @ 1..) = output.read(&mut bytes) {
                    let _ = send.send(bytes[..n].to_vec());
                }
            });
            let mut told = Vec::new();
            let mut tells = |mark: &[u8]| {
                while !told.windows(mark.len()).any(|bytes| bytes == mark) {
                    told.extend(reads.recv_timeout(Duration::from_secs(20)).expect("the script says nothing"));
                }
            };
            tells(b"\x1b]7717;easl 0 1\x07");
            pty.master.resize(size(81)).unwrap();
            if answers {
                tells(b"\x1b]7717;easl 0 2\x07");
            }
            let taken = zmx.join().unwrap();
            assert_eq!(taken, if answers { message(0, &[b'a'; MORE_THAN_ZMX_KEEPS]) } else { Vec::new() });
            for child in [&mut guard, &mut program] {
                child.kill().unwrap();
                child.wait().unwrap();
            }
        }
    }

    #[test]
    fn only_the_owned_remote_session_receives_input_and_cancellation_reaps_it() {
        #[cfg(target_os = "linux")]
        close_board_relay();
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
        fs::write(fixture.0.join("board/keep-pty-open"), []).unwrap();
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
        let (attach, helper) = (fixture.pid("board/attached"), fixture.pid("board/pty-helper"));
        let leader = unsafe { libc::getpgid(attach) };
        assert!(leader > 0);
        assert_eq!(unsafe { libc::getpgid(helper) }, leader);
        stop_and_reap(session, &receive, leader);
        assert_reaped(attach);
        assert_reaped(helper);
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
        #[cfg(target_os = "linux")]
        close_board_relay();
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
        let (leader, helper) = (fixture.pid("probe"), fixture.pid("probe-helper"));
        assert_eq!(unsafe { libc::getpgid(helper) }, leader);
        stop_and_reap(session, &receive, leader);
        assert_reaped(helper);
        assert!(!fixture.0.join("hosted/attached").exists());
    }
}
