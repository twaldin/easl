//! The files that a page or a video tile may read, on this machine or on the board's SSH host.

use super::file_open;
use super::web_engine::{Copied, Lease};
use easl_desktop::{HostFile, Link, PreviewError, TransportError, copy_host_file, media_file};
use gpui::SharedString;
use std::{
    borrow::Cow,
    env, fs,
    io::{self, Read},
    path::{Component, Path, PathBuf, Prefix},
    sync::Arc,
};

/// The largest video copied from an SSH host: to play it, and only to show its first picture.
pub(super) const PLAY_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const STILL_BYTES: u64 = 32 * 1024 * 1024;

/// A file's bytes, wherever they are read from.
#[derive(Clone)]
pub(super) enum File {
    Disk(Arc<fs::File>, u64),
    Memory(Arc<Vec<u8>>),
}

impl File {
    pub(super) fn size(&self) -> u64 {
        match self {
            Self::Disk(_, size) => *size,
            Self::Memory(bytes) => bytes.len() as u64,
        }
    }

    pub(super) fn read(&self, at: u64, length: u64) -> io::Result<Vec<u8>> {
        match self {
            Self::Disk(file, _) => {
                let mut bytes = vec![0; length as usize];
                let mut done = 0;
                while done < bytes.len() {
                    match read_at(file, &mut bytes[done..], at + done as u64) {
                        Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                        Ok(count) => done += count,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(error) => return Err(error),
                    }
                }
                Ok(bytes)
            }
            Self::Memory(all) => Ok(all[at as usize..(at + length) as usize].to_vec()),
        }
    }
}

#[cfg(unix)]
fn read_at(file: &fs::File, buffer: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buffer, at)
}

#[cfg(windows)]
fn read_at(file: &fs::File, buffer: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buffer, at)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Missing {
    /// Outside the directories it must be in.
    Refused,
    NotFound,
    TooLarge,
    /// The board is on another host that no `--ssh` names.
    NoHost,
}

/// Where the open `file` really is.
#[cfg(target_os = "linux")]
fn place(file: &fs::File, _: &Path) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(target_os = "macos")]
fn place(file: &fs::File, _: &Path) -> io::Result<PathBuf> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStringExt};
    let mut path = vec![0; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes a path and its NUL, at most PATH_MAX bytes in all.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    path.truncate(path.iter().position(|&byte| byte == 0).unwrap_or(0));
    Ok(std::ffi::OsString::from_vec(path).into())
}

/// In the form that `fs::canonicalize` gives, which the root that it is compared with has.
#[cfg(windows)]
fn place(file: &fs::File, _: &Path) -> io::Result<PathBuf> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut path = vec![0u16; 512];
    loop {
        // SAFETY: the handle is open, and the buffer has the length that is given.
        let length = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, 0) } as usize;
        match length {
            0 => return Err(io::Error::last_os_error()),
            // A buffer that is too small is answered with the length that it needs.
            _ if length >= path.len() => path.resize(length + 1, 0),
            _ => return Ok(std::ffi::OsString::from_wide(&path[..length]).into()),
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn place(_: &fs::File, path: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(path)
}

/// Opens the regular file `path` and tells where it really is: whoever checks that place reads the
/// very file they checked, whatever becomes of its path meanwhile.
fn opened(path: &Path) -> Result<(fs::File, PathBuf), Missing> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    // Opening a pipe would wait for its writer.
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(literal(path)).map_err(|_| Missing::NotFound)?;
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return Err(Missing::NotFound);
    }
    let place = place(&file, path).map_err(|_| Missing::NotFound)?;
    Ok((file, place))
}

/// Whether `path` may be opened. On Windows only one on a drive: to open `\\server\share` is to
/// sign in to that server, and `\\.\name` is a device. `C:name` is wherever this app is on that drive.
pub(super) fn on_a_drive(path: &Path) -> bool {
    let mut parts = path.components();
    !cfg!(windows) || matches!(parts.next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))) && parts.next() == Some(Component::RootDir)
}

/// The whole path `path` in the form in which Windows takes every name for a file's. As paths are
/// usually written, `CON`, `COM1` and the like are devices in any folder before Windows 11, and `NUL`
/// still is.
fn literal(path: &Path) -> Cow<'_, Path> {
    let mut parts = path.components();
    let (Some(Component::Prefix(prefix)), Some(Component::RootDir)) = (parts.next(), parts.next()) else { return path.into() };
    let Prefix::Disk(drive) = prefix.kind() else { return path.into() };
    // That form has no `.`, `..` or `/`.
    let mut names = Vec::new();
    for part in parts {
        match part {
            Component::Normal(name) => names.push(name),
            Component::ParentDir => drop(names.pop()),
            _ => {}
        }
    }
    let mut whole = std::ffi::OsString::from(format!(r"\\?\{}:\", char::from(drive)));
    whole.push(names.join(std::ffi::OsStr::new(r"\")));
    PathBuf::from(whole).into()
}

fn small_text(path: &Path) -> Option<String> {
    let mut text = String::new();
    opened(path).ok()?.0.take(4096).read_to_string(&mut text).ok()?;
    Some(text)
}

/// The git directory that all worktrees of a repository share, for the worktree that the real path
/// `dir` is in. A linked worktree counts only if that directory lists it too: its own `.git` file
/// could name any repository.
fn repository(dir: &Path) -> Option<PathBuf> {
    let (link, kind) = dir.ancestors().find_map(|dir| {
        let link = dir.join(".git");
        let kind = link.symlink_metadata().ok()?.file_type();
        Some((link, kind))
    })?;
    if kind.is_dir() {
        return Some(link);
    }
    if !kind.is_file() {
        return None;
    }
    // What these two files name may be anywhere.
    let real = |path: PathBuf| on_a_drive(&path).then(|| fs::canonicalize(literal(&path)).ok())?;
    let git = real(link.parent()?.join(small_text(&link)?.strip_prefix("gitdir:")?.trim()))?;
    let listed = real(git.join(small_text(&git.join("gitdir"))?.trim()))?;
    let worktrees = git.parent()?;
    (listed == link && worktrees.file_name()? == "worktrees").then(|| worktrees.parent().map(Path::to_owned))?
}

/// The real directory of `root`, if it is in the board's own or in a worktree of its repository.
/// The host checks only how a tile spells its root, which may go through a link.
fn real_root(board: &str, root: &str) -> Result<PathBuf, Missing> {
    if !on_a_drive(Path::new(board)) || !on_a_drive(Path::new(root)) {
        return Err(Missing::Refused);
    }
    let board = fs::canonicalize(literal(Path::new(board))).map_err(|_| Missing::NotFound)?;
    let root = fs::canonicalize(literal(Path::new(root))).map_err(|_| Missing::NotFound)?;
    if root.starts_with(&board) || repository(&root).is_some_and(|shared| repository(&board) == Some(shared)) {
        Ok(root)
    } else {
        Err(Missing::Refused)
    }
}

fn confined(root: &Path, path: &Path) -> Result<File, Missing> {
    let path = root.join(path);
    if !on_a_drive(&path) {
        return Err(Missing::Refused);
    }
    let (file, place) = opened(&path)?;
    if !place.starts_with(root) {
        return Err(Missing::Refused);
    }
    let size = file.metadata().map_err(|_| Missing::NotFound)?.len();
    Ok(File::Disk(Arc::new(file), size))
}

/// The file that a page's request path names: one under its root, else, as Swift allows for a
/// chart an agent just drew, an image at that absolute path in a temporary directory.
fn page_file(board: &str, root: &str, path: &str) -> Result<File, Missing> {
    let relative = path.trim_start_matches('/');
    // A file of Windows has no backslash in its name, and `\\server\share` would have this machine
    // sign in to whatever server a page names.
    if relative.is_empty() || path.contains('\0') || relative.starts_with('~') || cfg!(windows) && path.contains('\\') {
        return Err(Missing::Refused);
    }
    let root = real_root(board, root)?;
    let found = confined(&root, Path::new(relative));
    let Some(whole) = whole(path) else { return found };
    let found = found.or_else(|error| confined(&root, whole).map_err(|_| error));
    if found.is_ok() || !image(whole) {
        return found;
    }
    let Ok((file, place)) = opened(whole) else { return found };
    let temporary = [env::temp_dir(), "/tmp".into(), "/var/tmp".into()];
    if !image(&place) || !temporary.iter().any(|dir| fs::canonicalize(dir).is_ok_and(|dir| place.starts_with(dir))) {
        return found;
    }
    let size = file.metadata().map_err(|_| Missing::NotFound)?.len();
    Ok(File::Disk(Arc::new(file), size))
}

/// The request path `path` as a whole path of this machine. On Windows only one on a drive is:
/// `//server/share` is another machine's.
fn whole(path: &str) -> Option<&Path> {
    if !cfg!(windows) {
        return Some(Path::new(path));
    }
    let path = path.strip_prefix('/').unwrap_or(path);
    matches!(path.as_bytes(), [drive, b':', b'/', ..] if drive.is_ascii_alphabetic()).then(|| Path::new(path))
}

fn image(path: &Path) -> bool {
    path.to_str().and_then(file_open::media) == Some(file_open::Media::Image)
}

pub(super) fn note_path(source: &str) -> Option<std::borrow::Cow<'_, str>> {
    let path = if let Some(url) = source.strip_prefix("file://") {
        if !url.starts_with('/') && !url.starts_with("localhost/") {
            return None;
        }
        media_file(source)?
    } else if source.contains('%') {
        let url = format!("file:///{source}");
        if let Some(decoded) = media_file(&url) {
            let mut decoded = decoded.into_owned();
            decoded.remove(0);
            decoded.into()
        } else {
            source.into()
        }
    } else {
        source.into()
    };
    (!path.is_empty() && !path.starts_with(['~', '\\']) && !path.starts_with("//") && !path.contains(':')
        && !path.chars().any(char::is_control) && image(Path::new(path.as_ref()))).then_some(path)
}

pub(super) enum NoteImage {
    Missing,
    Unchanged,
    Bytes(Vec<u8>, String),
}

#[cfg(unix)]
fn local_note_bytes(root: &str, path: &Path, limit: u64, known: Option<&str>) -> Option<NoteImage> {
    let root = fs::canonicalize(root).ok()?;
    let candidate = fs::canonicalize(root.join(path)).ok()?;
    if !image(&candidate) || !candidate.starts_with(&root) && !(path.is_absolute()
        && [env::temp_dir(), "/tmp".into(), "/var/tmp".into()].iter()
            .any(|dir| fs::canonicalize(dir).is_ok_and(|dir| candidate.starts_with(dir))))
    {
        return None;
    }
    let (file, place) = opened(&candidate).ok()?;
    if place != candidate {
        return None;
    }
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata().ok()?;
    let size = metadata.len();
    if size > limit {
        return None;
    }
    let stamp = format!("{size} {}:{} {}:{} {}:{}", metadata.dev(), metadata.ino(),
        metadata.mtime(), metadata.mtime_nsec(), metadata.ctime(), metadata.ctime_nsec());
    if known == Some(stamp.as_str()) {
        return Some(NoteImage::Unchanged);
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(NoteImage::Bytes(bytes, stamp))
}

pub(super) async fn note_image_bytes(
    link: &Link, root: &str, source: &str, limit: u64, known: Option<&str>,
) -> Result<NoteImage, PreviewError> {
    let Some(path) = note_path(source) else { return Ok(NoteImage::Missing) };
    match link {
        #[cfg(unix)]
        Link::Socket(_) => Ok(local_note_bytes(root, Path::new(path.as_ref()), limit, known).unwrap_or(NoteImage::Missing)),
        Link::Relay(relay) if relay.ssh_endpoint().is_some() => {
            let mut bytes = Vec::new();
            let file = HostFile { board: root, root, path: &path };
            match copy_host_file(link, file, limit, &mut bytes, |_, stamp| known != Some(stamp), |_, _| {}).await {
                Ok(Some((_, stamp))) => Ok(NoteImage::Bytes(bytes, stamp)),
                Ok(None) => Ok(NoteImage::Unchanged),
                Err(PreviewError::Transport(TransportError::Server { code, .. }))
                    if matches!(code.as_str(), "not_found" | "too_large" | "refused") => Ok(NoteImage::Missing),
                Err(error) => Err(error),
            }
        }
        Link::Relay(_) => Ok(NoteImage::Missing),
    }
}

fn missing(error: PreviewError) -> Missing {
    match error {
        PreviewError::Transport(TransportError::Server { code, .. }) => match code.as_str() {
            "refused" => Missing::Refused,
            "too_large" => Missing::TooLarge,
            "no_host" => Missing::NoHost,
            _ => Missing::NotFound,
        },
        _ => Missing::NotFound,
    }
}

/// The file `path` under `root`, a directory of the board in `board`. An SSH host's is read whole
/// into memory: up to `limit` bytes, once `admit` has agreed to its size.
pub(super) async fn board_file(
    link: &Link, board: &str, root: &str, path: &str, limit: u64, mut admit: impl FnMut(u64) -> bool,
) -> Result<File, Missing> {
    if !link.on_this_machine() {
        let mut bytes = Vec::new();
        let file = HostFile { board, root, path: path.trim_start_matches('/') };
        let copied = copy_host_file(link, file, limit, &mut bytes, |size, _| admit(size), |_, _| {}).await;
        return match copied {
            Ok(Some(_)) => Ok(File::Memory(Arc::new(bytes))),
            Ok(None) => Err(Missing::TooLarge),
            Err(error) => Err(missing(error)),
        };
    }
    let (board, root, path) = (board.to_owned(), root.to_owned(), path.to_owned());
    smol::unblock(move || page_file(&board, &root, &path)).await
}

fn copying(done: u64, total: u64) -> SharedString {
    format!("Copying {}%", (done * 100).checked_div(total).unwrap_or(100)).into()
}

fn megabytes(bytes: u64) -> SharedString {
    format!("{} MB", bytes.div_ceil(1024 * 1024)).into()
}

/// A new file for a copy of a video, open twice: to serve it and to fill it. It is gone once both
/// are closed, which the end of this app does too.
#[cfg(unix)]
fn scratch(dir: &Path) -> io::Result<(fs::File, fs::File)> {
    let name = dir.join("video");
    let _ = fs::remove_file(&name);
    let file = fs::OpenOptions::new().read(true).write(true).create_new(true).open(&name)?;
    fs::remove_file(&name)?;
    Ok((file.try_clone()?, file))
}

/// Older Windows, and FAT, keep a removed file's name until its last handle closes, and
/// until then neither take another file of that name nor let its folder go. So each copy has its own
/// name, outside the browser's directory, and Windows removes it.
#[cfg(windows)]
fn scratch(_: &Path) -> io::Result<(fs::File, fs::File)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
    let name = env::temp_dir().join(super::composer::submission_id().replace("sub_", "easl-video-"));
    let file = fs::OpenOptions::new().read(true).write(true).create_new(true).custom_flags(FILE_FLAG_DELETE_ON_CLOSE).open(name)?;
    Ok((file.try_clone()?, file))
}

/// The video at `path` of the board in `root`. From an SSH host it is copied first, which `label`
/// follows, unless the last copy is of that very file.
pub(super) async fn video_file(
    link: &Link, board: (&str, Option<&str>), root: &str, path: &str, lease: &Lease, limit: u64,
    label: impl Fn(SharedString),
) -> Result<File, SharedString> {
    let say = |error| match error {
        Missing::Refused => "Not a file in the board's folder",
        Missing::NotFound => "Video not found",
        Missing::TooLarge => "Video too large",
        Missing::NoHost => "Video needs --ssh",
    };
    if link.on_this_machine() {
        let path = media_file(path).ok_or("Not a file in the board's folder")?.into_owned();
        let root = root.to_owned();
        // A `file:` URL of Windows leaves a `/` before the drive.
        return smol::unblock(move || confined(&real_root(&root, &root)?, whole(&path).unwrap_or(Path::new(&path)))).await
            .map_err(|error| say(error).into());
    }
    let from = (link.clone(), board.0.to_owned(), board.1.map(str::to_owned), path.to_owned());
    let last = lease.copied().lock().unwrap().clone().filter(|copied| copied.from == from);
    let dir = lease.dir().to_owned();
    let opened = smol::unblock(move || scratch(&dir)).await;
    let (file, to) = opened.map_err(|_| "No room for video")?;
    let mut to = smol::Unblock::new(to);
    let (mut shown, mut size) = (None, 0);
    let file_there = HostFile { board: root, root, path };
    let changed = |size: u64, stamp: &str| last.as_ref().is_none_or(|last| (last.size, &*last.stamp) != (size, stamp));
    let copied = copy_host_file(link, file_there, limit, &mut to, changed, |done, total| {
        size = total;
        let percent = (done * 100).checked_div(total);
        if total <= limit && percent != shown {
            shown = percent;
            label(copying(done, total));
        }
    }).await;
    match copied {
        Ok(Some((size, stamp))) => {
            let file = Arc::new(file);
            *lease.copied().lock().unwrap() = Some(Copied { from, stamp, file: file.clone(), size });
            Ok(File::Disk(file, size))
        }
        Ok(None) => last.map(|last| File::Disk(last.file, last.size)).ok_or_else(|| "Video not found".into()),
        Err(error) => Err(match missing(error) {
            Missing::TooLarge if limit < PLAY_BYTES && size <= PLAY_BYTES => megabytes(size),
            error => say(error).into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_outside_the_root_are_refused_however_they_are_reached() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("board");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/clip.mp4"), "inside").unwrap();
        fs::write(dir.path().join("secret.mp4"), "outside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("secret.mp4"), root.join("link.mp4")).unwrap();
        let root = root.to_str().unwrap();
        let open = |path: &str| confined(&real_root(root, root).unwrap(), Path::new(path));
        let file = open("sub/../sub/clip.mp4").unwrap_or_else(|_| panic!("a file inside the root"));
        assert_eq!((file.size(), file.read(2, 3).unwrap()), (6, b"sid".to_vec()));
        assert!(open(Path::new(root).join("sub/clip.mp4").to_str().unwrap()).is_ok());
        for path in ["../secret.mp4", dir.path().join("secret.mp4").to_str().unwrap()] {
            assert!(matches!(open(path), Err(Missing::Refused)), "{path}");
        }
        #[cfg(unix)]
        assert!(matches!(open("link.mp4"), Err(Missing::Refused)));
        assert!(matches!(open("sub"), Err(Missing::NotFound)), "a directory");
        // A page may also show an image that an agent drew in a temporary directory, but no other file there.
        fs::write(dir.path().join("chart.png"), "chart").unwrap();
        let page = |path: &str| page_file(root, root, path);
        // As the path of a request names it.
        let request = |name: &str| {
            let path = dir.path().join(name).to_str().unwrap().to_owned();
            if cfg!(windows) { format!("/{}", path.replace('\\', "/")) } else { path }
        };
        assert!(page(&request("chart.png")).is_ok());
        for path in [&request("secret.mp4"), "/etc/passwd", "/../secret.mp4"] {
            assert!(page(path).is_err(), "{path}");
        }
        #[cfg(unix)]
        {
            let disguised = dir.path().join("disguised.png");
            std::os::unix::fs::symlink(dir.path().join("secret.mp4"), &disguised).unwrap();
            assert!(page(disguised.to_str().unwrap()).is_err(), "a link's name passed for an image");
        }
    }

    /// Opening a share would have this machine sign in to whatever server a page names.
    #[cfg(windows)]
    #[test]
    fn a_page_names_no_file_of_another_machine() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        assert_eq!(whole("//server/share/a.png"), None);
        for path in ["//server/share/a.png", "/\\\\server\\share\\a.png", "/sub\\..\\a.png", "/??/UNC/server/share/a.png"] {
            assert!(page_file(root, root, path).is_err(), "{path}");
        }
        assert_eq!(whole("/C:/Temp/a.png"), Some(Path::new("C:/Temp/a.png")));
    }

    /// Windows signs in to the server of a share that it opens, and a tile's path and root are
    /// whatever its author wrote.
    #[cfg(windows)]
    #[test]
    fn a_tile_opens_only_files_on_this_machines_drives() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.mp4"), "video").unwrap();
        let root = dir.path().to_str().unwrap();
        let real = real_root(root, root).unwrap();
        // `.invalid` names no server, so nothing goes over the network.
        let url = media_file("file:////easl.invalid/share/x.mp4").unwrap();
        let shares = [r"\\easl.invalid\share\x.mp4", "//easl.invalid/share/x.mp4", r"\\?\UNC\easl.invalid\share\x.mp4", r"\\.\pipe\x", &url];
        for path in shares {
            assert!(matches!(confined(&real, Path::new(path)), Err(Missing::Refused)), "{path}");
        }
        assert!(matches!(real_root(root, r"\\easl.invalid\share"), Err(Missing::Refused)));
        for path in ["a.mp4", dir.path().join("a.mp4").to_str().unwrap()] {
            assert!(confined(&real, Path::new(path)).is_ok(), "{path}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_video_on_this_machine_may_be_named_by_its_url() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.mp4"), "video").unwrap();
        let root = dir.path().to_str().unwrap();
        let link = easl_desktop::Relay::local(&dir.path().join("easld.exe"), &dir.path().join("easl.sock")).unwrap();
        let (lease, _told) = Lease::fake(dir.path());
        let url = format!("file:///{}", dir.path().join("a.mp4").to_str().unwrap().replace('\\', "/"));
        let file = smol::block_on(video_file(&Link::Relay(link), ("brd", None), root, &url, &lease, 100, |_| ()));
        assert!(file.is_ok(), "{url}");
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_relative_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let real = real_root(root, root).unwrap();
        assert!(matches!(confined(&real, Path::new("C:a.mp4")), Err(Missing::Refused)));
        assert!(matches!(real_root(root, "C:"), Err(Missing::Refused)));
    }

    /// Windows 11 still takes `NUL` in any folder for the device, and Windows 10 all of these.
    #[cfg(windows)]
    #[test]
    fn a_file_named_as_a_device_is_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let real = real_root(root, root).unwrap();
        fs::create_dir_all(real.join("sub").join("NUL")).unwrap();
        for name in ["NUL", "CON", "COM1", "aux.mp4"] {
            // `real` is verbatim, so this makes a file of that name.
            fs::write(real.join(name), "file").unwrap();
            let path = format!("{}/sub/../{name}", root.replace('\\', "/"));
            for file in [confined(&real, Path::new(&path)), page_file(root, root, &format!("/{path}"))] {
                let file = file.unwrap_or_else(|_| panic!("{path}"));
                assert_eq!(file.read(0, file.size()).unwrap(), b"file", "{path}");
            }
        }
        assert!(real_root(root, &format!(r"{root}\sub\NUL")).is_ok(), "a root of that name");
    }

    /// As where a removed file keeps its name until it is closed: see `scratch`.
    #[cfg(windows)]
    #[test]
    fn a_copy_of_a_video_leaves_room_for_the_next_and_lets_the_browsers_directory_go() {
        let dir = tempfile::tempdir().unwrap();
        let browser = dir.path().join("browser");
        fs::create_dir(&browser).unwrap();
        let first = scratch(&browser).unwrap();
        let second = scratch(&browser).expect("a second copy while the first is open");
        let names = [&first, &second].map(|copy| place(&copy.0, Path::new("")).unwrap());
        fs::remove_dir(&browser).expect("the directory goes while the copies are open");
        drop((first, second));
        assert!(names.iter().all(|name| !name.exists()), "{names:?}");
    }

    #[cfg(unix)]
    #[test]
    fn note_images_use_the_board_root_and_reject_relative_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("board");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("chart 1.png"), b"chart").unwrap();
        fs::write(dir.path().join("other.png"), b"other").unwrap();
        std::os::unix::fs::symlink("../other.png", root.join("other.png")).unwrap();
        let ssh = dir.path().join("ssh");
        crate::terminal_pty::tests::script(&ssh, "#!/bin/sh\nfor command; do :; done\nexec /bin/sh -c \"$command\"\n");
        let root = root.to_str().unwrap();
        let local = Link::Socket(dir.path().join("unused.sock"));
        let remote = Link::Relay(easl_desktop::Relay::ssh(ssh.to_str().unwrap(), "fixture", None).unwrap());
        for link in [local, remote] {
            let get = |source: &str| smol::block_on(note_image_bytes(&link, root, source, 5, None)).unwrap();
            let NoteImage::Bytes(bytes, stamp) = get("chart%201.png") else { panic!("missing chart") };
            assert_eq!(bytes, b"chart");
            assert!(matches!(get(&format!("file://{root}/chart%201.png")), NoteImage::Bytes(bytes, _) if bytes == b"chart"));
            assert!(matches!(smol::block_on(note_image_bytes(&link, root, "chart%201.png", 5, Some(&stamp))),
                Ok(NoteImage::Unchanged)));
            fs::write(Path::new(root).join("chart 1.png"), b"later").unwrap();
            assert!(matches!(smol::block_on(note_image_bytes(&link, root, "chart%201.png", 5, Some(&stamp))),
                Ok(NoteImage::Bytes(bytes, _)) if bytes == b"later"));
            fs::write(Path::new(root).join("chart 1.png"), b"chart").unwrap();
            for refused in ["../other.png", "%2e%2e/other.png", "other.png", "missing.png",
                "https://fixture/chart.png", "file://fixture/chart.png"]
            {
                assert!(matches!(get(refused), NoteImage::Missing), "{refused}");
            }
            fs::write(Path::new(root).join("large.png"), b"123456").unwrap();
            assert!(matches!(get("large.png"), NoteImage::Missing));
        }
    }

    /// Each kind of root that a tile can name, and whether its files may be read: by this machine's
    /// check, and by the script that an SSH host runs.
    #[cfg(unix)]
    #[test]
    fn a_tiles_root_counts_only_in_the_board_or_a_worktree_of_its_repository() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(dir.path()).unwrap();
        let at = |path: &str| dir.join(path);
        let git = |cwd: &str, args: &[&str]| {
            let ran = std::process::Command::new("git").current_dir(at(cwd)).args(args)
                .envs([("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_NOSYSTEM", "1")])
                .envs(["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"].map(|name| (name, "t")))
                .output().unwrap();
            assert!(ran.status.success(), "{args:?}: {}", String::from_utf8_lossy(&ran.stderr));
        };
        for folder in ["plain/assets", "secret", "repo", "repo/docs", "forged"] {
            fs::create_dir_all(at(folder)).unwrap();
            fs::write(at(folder).join("a.txt"), folder).unwrap();
        }
        git("repo", &["init", "-q"]);
        git("repo", &["commit", "-q", "--allow-empty", "-m", "x"]);
        git("repo", &["worktree", "add", "-q", "../tree"]);
        fs::write(at("tree/a.txt"), "tree").unwrap();
        git("secret", &["init", "-q"]);
        git("secret", &["commit", "-q", "--allow-empty", "-m", "x"]);
        symlink(at("secret"), at("plain/linked")).unwrap();
        symlink(at("secret"), at("repo/linked")).unwrap();
        // A board that says it is a worktree of another repository, which does not know it.
        fs::create_dir_all(at("forged/fake")).unwrap();
        fs::write(at("forged/.git"), format!("gitdir: {}\n", at("forged/fake").display())).unwrap();
        fs::write(at("forged/fake/gitdir"), format!("{}\n", at("forged/.git").display())).unwrap();
        fs::write(at("forged/fake/commondir"), format!("{}\n", at("secret/.git").display())).unwrap();

        for (board, root, allowed) in [
            ("plain", "plain/assets", true),
            ("plain", "plain/linked", false),
            ("plain", "secret", false),
            ("repo", "repo/linked", false),
            ("repo", "tree", true),
            ("tree", "repo", true),
            ("repo/docs", "repo", true),
            ("forged", "secret", false),
        ] {
            let (board_at, root_at) = (at(board), at(root));
            let (board_at, root_at) = (board_at.to_str().unwrap(), root_at.to_str().unwrap());
            let here = page_file(board_at, root_at, "/a.txt");
            assert_eq!(here.is_ok(), allowed, "{root} for the board {board}");
            let file = HostFile { board: board_at, root: root_at, path: "a.txt" };
            let there = std::process::Command::new("/bin/sh").args(["-c", &file.command(64)]).output().unwrap();
            let read = there.stdout.splitn(2, |&byte| byte == b'\n').nth(1);
            assert_eq!(read, allowed.then(|| fs::read(at(root).join("a.txt")).unwrap()).as_deref(), "{root} for {board} over ssh");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_copied_video_is_only_ever_the_file_that_its_host_has_now() {
        let dir = tempfile::tempdir().unwrap();
        // Stands for ssh, and runs here what it would run there.
        let ssh = dir.path().join("ssh");
        crate::terminal_pty::tests::script(&ssh, "#!/bin/sh\nfor command; do :; done\nexec /bin/sh -c \"$command\"\n");
        let host = |name: &str| Link::Relay(easl_desktop::Relay::ssh(ssh.to_str().unwrap(), name, None).unwrap());
        let root = dir.path().join("board");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.mp4"), "first").unwrap();
        let (lease, _told) = Lease::fake(dir.path());
        let copies = std::cell::Cell::new(0);
        let read = |host: &Link, opening: &str| {
            let label = |label: SharedString| copies.set(copies.get() + usize::from(label == "Copying 0%"));
            let root = root.to_str().unwrap();
            let file = smol::block_on(video_file(host, ("brd", Some(opening)), root, "a.mp4", &lease, 100, label));
            file.map(|file| file.read(0, file.size()).unwrap()).map_err(|error| error.to_string())
        };
        let (one, other) = (host("one"), host("other"));
        assert_eq!(read(&one, "o1").unwrap(), b"first");
        assert_eq!(read(&one, "o1").unwrap(), b"first");
        assert_eq!(copies.get(), 1, "the same file was copied twice");
        // As long as the first, and in its place.
        fs::write(root.join("new"), "newer").unwrap();
        fs::rename(root.join("new"), root.join("a.mp4")).unwrap();
        assert_eq!(read(&one, "o1").unwrap(), b"newer", "a replaced video plays as it was");
        assert_eq!(copies.get(), 2);
        // The same file again, by its size and its time of modification, as `cp -p` leaves it.
        let video = fs::OpenOptions::new().write(true).open(root.join("a.mp4")).unwrap();
        let time = video.metadata().unwrap().modified().unwrap();
        fs::write(root.join("a.mp4"), "third").unwrap();
        video.set_modified(time).unwrap();
        assert_eq!(read(&one, "o1").unwrap(), b"third", "a video that was written over plays as it was");
        assert_eq!(copies.get(), 3);
        for (host, opening) in [(&other, "o1"), (&one, "o1"), (&one, "o2")] {
            read(host, opening).unwrap();
        }
        assert_eq!(copies.get(), 6, "a copy from another host or opening was used");
        fs::write(root.join("a.mp4"), [0; 101]).unwrap();
        assert_eq!(read(&one, "o2").unwrap_err(), "1 MB", "it is too large only to draw");
    }
}
