//! An easld that stays when the app goes (`keepServing`), and how a later run knows it again.
//!
//! The socket names the process that serves it. `desktop-host.<pid>` beside the socket says when a
//! process that the app started with that ID began, for which config directory, and from which file.
//! An easld that someone else started has no record, also if it took the ID of one that ended.
use std::{
    fs, io,
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::Command,
};

const RECORD: &str = "desktop-host.";

pub(super) struct Kept {
    pub(super) pid: libc::pid_t,
    born: String,
    /// The config directory of the app that started it.
    pub(super) config: PathBuf,
    /// [`program`] of what it was started from.
    pub(super) program: String,
    record: PathBuf,
}

impl Kept {
    /// The host that answers at `socket`, if the app started it to stay.
    pub(super) fn find(socket: &Path) -> Option<Self> {
        let pid = peer(&UnixStream::connect(socket).ok()?)?;
        let record = socket.with_file_name(format!("{RECORD}{pid}"));
        let text = fs::read_to_string(&record).ok()?;
        let mut lines = text.splitn(3, '\n');
        let (when, config, program) = (lines.next()?, lines.next()?, lines.next()?);
        (born(pid).as_deref() == Some(when))
            .then(|| Self { pid, born: when.into(), config: config.into(), program: program.into(), record })
    }

    /// Ends it, and returns once it has saved its boards and gone.
    pub(super) fn stop(self) {
        super::end(self.pid, || born(self.pid).is_some_and(|born| born == self.born));
        let _ = fs::remove_file(self.record);
    }
}

/// Records the host that was just started, and drops the records of those that have ended.
pub(super) fn record(home: &Path, pid: u32, config: &Path, program: &str) -> io::Result<()> {
    for entry in fs::read_dir(home)?.flatten() {
        let name = entry.file_name();
        let old = name.to_str().and_then(|name| name.strip_prefix(RECORD)?.parse().ok());
        if old.is_some_and(|old| born(old).is_none()) {
            let _ = fs::remove_file(entry.path());
        }
    }
    let born = born(pid as libc::pid_t).ok_or_else(|| io::Error::other("it has already ended"))?;
    fs::write(home.join(format!("{RECORD}{pid}")), format!("{born}\n{}\n{program}", config.display()))
}

/// The file that `command` runs, as it is now. An update or a moved app changes it. easld tells
/// only its schema version over the socket, which does not change with each release.
pub(super) fn program(command: &Command) -> String {
    let path = Path::new(command.get_program());
    let file = fs::metadata(path)
        .map(|file| format!("{} {} {} {}.{}", file.dev(), file.ino(), file.len(), file.mtime(), file.mtime_nsec()))
        .unwrap_or_default();
    format!("{} {file}", path.display())
}

/// The process that listens at the other end of `stream`.
#[cfg(target_os = "macos")]
fn peer(stream: &UnixStream) -> Option<libc::pid_t> {
    let mut pid: libc::pid_t = 0;
    let mut size = size_of_val(&pid) as libc::socklen_t;
    // SAFETY: the option is one pid_t, and `size` says that `pid` holds one.
    let got = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_LOCAL, libc::LOCAL_PEERPID, (&raw mut pid).cast(), &mut size)
    };
    (got == 0 && pid > 0).then_some(pid)
}

#[cfg(target_os = "linux")]
fn peer(stream: &UnixStream) -> Option<libc::pid_t> {
    let mut peer = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut size = size_of_val(&peer) as libc::socklen_t;
    // SAFETY: the option is one ucred, and `size` says that `peer` holds one.
    let got = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut peer).cast(), &mut size)
    };
    (got == 0 && peer.pid > 0).then_some(peer.pid)
}

/// When the process began, which no later process with its ID shares. None once it has ended.
#[cfg(target_os = "macos")]
fn born(pid: libc::pid_t) -> Option<String> {
    // SAFETY: a proc_bsdinfo is numbers and byte arrays, so all zeros is one.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of_val(&info) as libc::c_int;
    // SAFETY: the kernel writes at most `size` bytes into `info`.
    let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (got == size && info.pbi_status != libc::SZOMB).then(|| format!("{} {}", info.pbi_start_tvsec, info.pbi_start_tvusec))
}

#[cfg(target_os = "linux")]
fn born(pid: libc::pid_t) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before the last `)` may hold spaces. The state follows it, and the start time, in
    // ticks since the boot, is 19 fields on.
    let mut fields = stat.rsplit_once(')')?.1.split_ascii_whitespace();
    if fields.next()? == "Z" {
        return None;
    }
    let ticks = fields.nth(18)?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(format!("{} {ticks}", boot.trim()))
}
