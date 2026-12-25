//! One window per desktop: a second launch hands what it was asked to the app that runs, and ends.
//!
//! The first app holds a lock in the config directory while it runs, and listens on a private
//! socket next to it. The kernel frees the lock with the process, so nothing goes stale.

use crate::Launch;
use serde::{Deserialize, Serialize};
use smol::{
    Async,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
};
use std::{
    ffi::OsString,
    fs,
    io::{self, BufRead, Read, Write},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// How long a launch waits for an app that opens its window, or that is quitting, which saves and
/// stops its links first. Then it opens a window of its own.
const BUSY: Duration = Duration::from_secs(15);
/// How long the running app waits for what a launch asks.
const REQUEST: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_millis(50);
const BYTES: u64 = 64 * 1024;
const DONE: &[u8] = b"ok\n";

#[derive(Serialize, Deserialize)]
struct Handed {
    args: Vec<String>,
    /// What lets the running app take the focus on Wayland.
    token: Option<String>,
}

pub(crate) enum Claim {
    /// This is the app that runs from now on. Without an instance nothing can reach it.
    First(Option<Instance>),
    /// The running app took the launch.
    Running,
}

pub(crate) struct Instance {
    listener: Async<UnixListener>,
    socket: PathBuf,
    // Freed last, once the socket is gone.
    _lock: fs::File,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket);
    }
}

/// A launch that the running app was handed.
pub(crate) struct Request {
    pub(crate) launch: Launch,
    pub(crate) token: Option<String>,
    stream: Async<UnixStream>,
}

impl Request {
    /// Lets the other process end. Dropped instead, the request makes it try again.
    pub(crate) async fn taken(mut self) {
        let _ = self.stream.write_all(DONE).await;
    }
}

/// The lock's name: an app on another display is not one that a launch here can bring forward.
pub(crate) fn name() -> String {
    let set = |var| std::env::var(var).ok().filter(|value| !value.is_empty());
    let display = if cfg!(target_os = "linux") {
        set("WAYLAND_DISPLAY").or_else(|| set("DISPLAY"))
    } else {
        None
    };
    let mut name = String::from("instance");
    if let Some(display) = display {
        name.push('-');
        name.extend(display.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }));
    }
    name
}

/// Makes this process the app that runs, or hands `args` to the one that does. Blocks only while
/// another app runs or quits.
pub(crate) fn claim(dir: &Path, name: &str, args: &[OsString], token: Option<String>) -> Claim {
    let Some(args) = args.iter().map(|arg| arg.to_str().map(str::to_owned)).collect() else {
        return Claim::First(None);
    };
    let Ok(mut line) = serde_json::to_vec(&Handed { args, token }) else { return Claim::First(None) };
    line.push(b'\n');
    let socket = dir.join(format!("{name}.sock"));
    let lock = fs::create_dir_all(dir).and_then(|()| {
        fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600)
            .open(dir.join(format!("{name}.lock")))
    });
    let Ok(lock) = lock else { return Claim::First(None) };
    let deadline = Instant::now() + BUSY;
    loop {
        match lock.try_lock() {
            Ok(()) => return Claim::First(listen(socket, lock).ok()),
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(_)) => return Claim::First(None),
        }
        match hand(&socket, &line, deadline) {
            Ok(true) => return Claim::Running,
            // It has the lock but no window: it is starting or quitting.
            Ok(false) => {}
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {}
            Err(_) => return Claim::First(None),
        }
        if Instant::now() >= deadline {
            return Claim::First(None);
        }
        std::thread::sleep(RETRY);
    }
}

fn listen(socket: PathBuf, lock: fs::File) -> io::Result<Instance> {
    match fs::remove_file(&socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    Ok(Instance { listener: Async::new(listener)?, socket, _lock: lock })
}

/// Whether the running app took `line` by the `deadline`. It replies once its window is open, and
/// ends the connection without a reply while it quits.
fn hand(socket: &Path, line: &[u8], deadline: Instant) -> io::Result<bool> {
    let mut stream = UnixStream::connect(socket)?;
    // One request that waits, or the app would find every retry once it is open.
    let left = deadline.saturating_duration_since(Instant::now()).max(RETRY);
    stream.set_read_timeout(Some(left))?;
    stream.set_write_timeout(Some(left))?;
    if stream.write_all(line).is_err() {
        return Ok(false);
    }
    let mut reply = Vec::new();
    match io::BufReader::new(stream.take(DONE.len() as u64)).read_until(b'\n', &mut reply) {
        Ok(_) => Ok(reply == DONE),
        Err(error) if matches!(
            error.kind(),
            io::ErrorKind::ConnectionReset | io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ) => Ok(false),
        Err(error) => Err(error),
    }
}

impl Instance {
    /// The next launch handed over.
    pub(crate) async fn next(&self) -> Request {
        loop {
            let Ok((stream, _)) = self.listener.accept().await else {
                // Out of descriptors, for one: a launch meanwhile opens its own window.
                smol::Timer::after(REQUEST).await;
                continue;
            };
            let read = smol::future::or(read(stream), async {
                smol::Timer::after(REQUEST).await;
                None
            });
            if let Some(request) = read.await {
                return request;
            }
        }
    }
}

async fn read(mut stream: Async<UnixStream>) -> Option<Request> {
    // A launch can name a relay command to run, so it has to be this user's.
    // SAFETY: geteuid has no memory preconditions.
    easl_desktop::authenticate_peer(&stream, unsafe { libc::geteuid() }).ok()?;
    let mut line = Vec::new();
    BufReader::new((&mut stream).take(BYTES)).read_until(b'\n', &mut line).await.ok()?;
    let Handed { args, token } = serde_json::from_slice(&line).ok()?;
    let launch = Launch::parse(args.into_iter().map(OsString::from)).ok()?;
    Some(Request { launch, token, stream })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Source;

    #[test]
    fn a_second_launch_reaches_the_first_and_takes_over_only_once_it_has_quit() {
        let dir = tempfile::tempdir().unwrap();
        let claim = |args: &[&str], token: Option<&str>| {
            let args: Vec<_> = args.iter().map(OsString::from).collect();
            super::claim(dir.path(), "instance", &args, token.map(str::to_owned))
        };
        // What a killed app leaves behind.
        drop(UnixListener::bind(dir.path().join("instance.sock")).unwrap());
        let Claim::First(Some(first)) = claim(&[], None) else { panic!("nothing runs yet") };
        std::thread::scope(|scope| {
            let second = scope.spawn(|| claim(&["--connect", "--board", "brd_x"], Some("token")));
            let request = smol::block_on(first.next());
            assert_eq!(request.launch.source, Source::Connect);
            assert_eq!((request.launch.board.as_deref(), request.token.as_deref()), (Some("brd_x"), Some("token")));
            smol::block_on(request.taken());
            assert!(matches!(second.join().unwrap(), Claim::Running));

            // The window closed before it could take this one: the launch waits, then opens its own.
            let third = scope.spawn(|| claim(&[], None));
            drop(smol::block_on(first.next()));
            assert!(!third.is_finished());
            drop(first);
            assert!(matches!(third.join().unwrap(), Claim::First(Some(_))));
        });
    }

    #[test]
    fn a_second_launch_waits_while_the_first_opens_its_window() {
        let dir = tempfile::tempdir().unwrap();
        let claim = || super::claim(dir.path(), "instance", &[], None);
        let Claim::First(Some(first)) = claim() else { panic!("nothing runs yet") };
        std::thread::scope(|scope| {
            let (ended, second) = std::sync::mpsc::channel();
            scope.spawn(move || ended.send(matches!(claim(), Claim::Running)));
            // The socket is there from the start, but nobody accepts before the window is open.
            assert!(second.recv_timeout(REQUEST + Duration::from_millis(200)).is_err(), "it gave up");
            smol::block_on(async { first.next().await.taken().await });
            assert!(second.recv().unwrap(), "it opened a window of its own");
        });
    }
}
