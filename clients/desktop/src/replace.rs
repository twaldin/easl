//! What an update does to the files of an app that runs, where a crash or a power cut may come at
//! any moment. The Windows launcher is built from this file too, so it needs nothing but `std`.

use std::{fs, io, path::{Path, PathBuf}};

/// In the app's folder while an update is made, and for as long as the app it replaced runs.
pub const WORK: &str = ".easl-update";
/// In [`WORK`]: a whole new version, which only has to be moved into place.
#[cfg(any(windows, test))]
pub const READY: &str = "ready";

/// [`WORK`] in `dir`, whether it is there or not. A link by that name is not from an update, and
/// what it leads to is somebody's.
pub fn work(dir: &Path) -> io::Result<PathBuf> {
    let work = dir.join(WORK);
    match fs::symlink_metadata(&work) {
        Ok(found) if !found.is_dir() => Err(io::Error::other(format!("{} is not a folder", work.display()))),
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(work),
    }
}

/// Keeps every other app and launcher from updating the app in `dir`, until it is dropped or the
/// process ends. None while another one does.
#[cfg(unix)]
pub fn lock(dir: &Path) -> io::Result<Option<fs::File>> {
    let lock = fs::File::open(dir)?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Windows has no locks on folders. This file is there only while it is open.
#[cfg(windows)]
pub fn lock(dir: &Path) -> io::Result<Option<fs::File>> {
    use std::os::windows::fs::OpenOptionsExt;

    const GENERIC_WRITE: u32 = 0x4000_0000;
    const DELETE: u32 = 0x0001_0000;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let lock = fs::OpenOptions::new().write(true).create(true).truncate(false).access_mode(GENERIC_WRITE | DELETE)
        .share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE).open(dir.join(".easl-update.lock"));
    match lock {
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Ok(None),
        lock => lock.map(Some),
    }
}

/// Waits until all below `dir` is on the disk, so that a power cut leaves no names without contents.
#[cfg(any(windows, target_os = "macos"))]
pub fn flush(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let (path, kind) = entry.and_then(|entry| Ok((entry.path(), entry.file_type()?)))?;
        if kind.is_dir() {
            flush(&path)?;
        } else if kind.is_file() {
            fs::OpenOptions::new().read(true).write(cfg!(windows)).open(path)?.sync_all()?;
        }
    }
    Ok(())
}

/// Moves what is in [`READY`] to `dir`, and what it replaces out of the way: Windows keeps the file
/// of a program that runs, but lets go of its name. Where a call was cut off, the next one goes on,
/// and in between at most one name is missing, so either the app or its launcher can make that call.
#[cfg(any(windows, test))]
pub fn finish(dir: &Path) -> io::Result<()> {
    let ready = work(dir)?.join(READY);
    // The user may have unpacked a newer release over an update that was cut off.
    if let (Some(new), Some(here)) = (version(&ready), version(dir)) && here > new {
        return fs::remove_dir_all(ready);
    }
    finish_with(dir, |from, to| {
        // A virus scanner can hold a new file for a moment.
        for _ in 0..20 {
            match fs::rename(from, to) {
                Err(_) if cfg!(windows) => {}
                done => return done,
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        fs::rename(from, to)
    })
}

/// The numbers of the version that the app in `dir` says it is.
#[cfg(any(windows, test))]
fn version(dir: &Path) -> Option<Vec<u32>> {
    let mut app = std::process::Command::new(dir.join("easl-desktop.exe"));
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut app, 0x0800_0000); // CREATE_NO_WINDOW
    let said = String::from_utf8(app.arg("--version").output().ok()?.stdout).ok()?;
    said.trim().strip_prefix("easl-desktop ")?.split(['.', '-', '+']).take(3).map(|part| part.parse().ok()).collect()
}

#[cfg(any(windows, test))]
fn finish_with(dir: &Path, mut rename: impl FnMut(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
    let work = work(dir)?;
    let ready = work.join(READY);
    let entries = match fs::read_dir(&ready) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    let mut names = entries.map(|entry| Ok(entry?.file_name())).collect::<io::Result<Vec<_>>>()?;
    // The programs first: a document that is open elsewhere must not hold them up.
    names.sort_by_key(|name| !name.as_encoded_bytes().ends_with(b".exe"));
    let aside = (0..).map(|count| work.join(format!("old-{count}"))).find(|aside| !aside.exists()).expect("a free name");
    fs::create_dir(&aside)?;
    for name in names {
        let (new, at, old) = (ready.join(&name), dir.join(&name), aside.join(&name));
        let replaces = fs::symlink_metadata(&at).is_ok();
        if replaces {
            rename(&at, &old)?;
        }
        if let Err(error) = rename(&new, &at) {
            if replaces {
                let _ = rename(&old, &at);
            }
            return Err(error);
        }
    }
    fs::remove_dir(ready)
}

/// Deletes what updates left in `dir`, but not an app that still runs from there, nor one that is
/// ready to be moved into place.
pub fn clean(dir: &Path) {
    let Ok(work) = work(dir) else { return };
    let Ok(entries) = fs::read_dir(&work) else { return };
    for entry in entries.flatten() {
        #[cfg(any(windows, test))]
        if entry.file_name() == READY {
            continue;
        }
        // On Windows a program that runs stays by itself.
        #[cfg(target_os = "macos")]
        if runs(&entry.path()) {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
    let _ = fs::remove_dir(work);
}

/// Whether a program below `dir` runs: the app that an update replaced, or a zmx of its, which
/// keeps a terminal long after the app has quit.
#[cfg(target_os = "macos")]
fn runs(dir: &Path) -> bool {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let Ok(dir) = dir.canonicalize() else { return false };
    // SAFETY: without a buffer it only says how many there are.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    // Some more may start meanwhile.
    let mut pids = vec![0; usize::try_from(count).unwrap_or(0) + 256];
    // SAFETY: the buffer is as long as it says.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size_of_val(&*pids) as libc::c_int) };
    let Some(pids) = usize::try_from(count).ok().filter(|count| *count > 0).and_then(|count| pids.get(..count)) else {
        return true;
    };
    let mut path = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    pids.iter().any(|pid| {
        // SAFETY: the buffer is as long as it says.
        let length = unsafe { libc::proc_pidpath(*pid, path.as_mut_ptr().cast(), path.len() as u32) };
        // It is where the program is now, also after a rename.
        usize::try_from(length).is_ok_and(|length| length > 0 && Path::new(OsStr::from_bytes(&path[..length])).starts_with(&dir))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; 3] = ["easl-desktop.exe", "easl-desktop-launcher.exe", "README.md"];

    /// A folder with the old app and another file, and the new app ready to be moved there.
    fn folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join(WORK).join(READY);
        for (at, version) in [(dir.path(), "old"), (&*ready, "new")] {
            fs::create_dir_all(at.join("licenses")).unwrap();
            for name in NAMES {
                fs::write(at.join(name), version).unwrap();
            }
            fs::write(at.join("licenses").join(version), version).unwrap();
        }
        fs::write(dir.path().join("mine.txt"), "mine").unwrap();
        dir
    }

    fn read(dir: &Path, name: &str) -> Option<String> {
        fs::read_to_string(dir.join(name)).ok()
    }

    fn is_new(dir: &Path) {
        for name in NAMES {
            assert_eq!(read(dir, name).as_deref(), Some("new"), "{name}");
        }
        assert_eq!(fs::read_dir(dir.join("licenses")).unwrap().count(), 1);
        assert_eq!(read(dir, "licenses/new").as_deref(), Some("new"));
        assert_eq!(read(dir, "mine.txt").as_deref(), Some("mine"));
    }

    #[test]
    fn an_update_cut_off_after_any_step_leaves_a_program_that_finishes_it() {
        let mut steps = 0_usize;
        loop {
            let dir = folder();
            let mut left = steps;
            let cut = finish_with(dir.path(), |from, to| {
                left = left.checked_sub(1).ok_or(io::ErrorKind::Interrupted)?;
                fs::rename(from, to)
            });
            let programs = [NAMES[0], NAMES[1]].map(|name| read(dir.path(), name));
            assert!(programs.iter().any(Option::is_some), "no program to start after {steps} steps");
            assert!(programs.iter().flatten().all(|program| program == "old" || program == "new"));
            // An app that starts cleans up, and must not take what is still to be moved.
            if cut.is_err() {
                clean(dir.path());
            }
            finish(dir.path()).unwrap();
            is_new(dir.path());
            clean(dir.path());
            assert!(!dir.path().join(WORK).exists(), "left files");
            if cut.is_ok() {
                break;
            }
            steps += 1;
        }
        assert_eq!(steps, 8, "two for each name");
    }

    #[test]
    fn a_file_that_cannot_be_replaced_stays_and_so_does_the_rest_of_the_update() {
        let dir = folder();
        let failed = finish_with(dir.path(), |from, to| {
            if from.ends_with(Path::new(READY).join("README.md")) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            fs::rename(from, to)
        });
        assert!(failed.is_err());
        assert_eq!(read(dir.path(), "README.md").as_deref(), Some("old"));
        assert_eq!(read(dir.path(), "easl-desktop.exe").as_deref(), Some("new"), "a document held up the program");
        finish(dir.path()).unwrap();
        is_new(dir.path());
    }

    #[cfg(unix)]
    #[test]
    fn only_a_folder_of_updates_is_emptied_or_moved_into_place() {
        let (dir, mine) = (tempfile::tempdir().unwrap(), folder());
        fs::remove_dir_all(mine.path().join("licenses")).unwrap();
        let elsewhere = mine.path().join(WORK);
        fs::create_dir(elsewhere.join("photos")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.path().join(WORK)).unwrap();
        clean(dir.path());
        assert!(finish(dir.path()).is_err() && work(dir.path()).is_err());
        assert!(elsewhere.join("photos").is_dir() && elsewhere.join(READY).join(NAMES[0]).is_file());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        // Nor what a link in that folder leads to.
        fs::remove_file(dir.path().join(WORK)).unwrap();
        fs::create_dir(dir.path().join(WORK)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.path().join(WORK).join("1")).unwrap();
        clean(dir.path());
        assert!(elsewhere.join("photos").is_dir() && !dir.path().join(WORK).exists());
    }

    #[cfg(unix)]
    #[test]
    fn an_update_that_was_cut_off_gives_way_to_a_newer_app_only() {
        use std::os::unix::fs::PermissionsExt;

        for (here, new, wins) in [("0.10.0", "0.9.1", "0.10.0"), ("0.9.1", "0.10.0", "0.10.0"), ("broken", "0.9.1", "0.9.1")] {
            let dir = folder();
            let ready = dir.path().join(WORK).join(READY);
            for (at, says) in [(dir.path(), here), (&*ready, new)] {
                let app = at.join(NAMES[0]);
                fs::write(&app, format!("#!/bin/sh\necho easl-desktop {says}\n")).unwrap();
                fs::set_permissions(app, fs::Permissions::from_mode(0o755)).unwrap();
                // It is still open for writing in a process that another test started meanwhile.
                while says != "broken" && version(at).is_none() {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            finish(dir.path()).unwrap();
            assert!(read(dir.path(), NAMES[0]).unwrap().ends_with(&format!(" {wins}\n")), "{here} {new}");
            assert_eq!(read(dir.path(), "README.md").as_deref(), Some(if here == wins { "old" } else { "new" }));
            assert!(!ready.exists());
        }
    }

    #[test]
    fn one_update_at_a_time_and_none_locked_out_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let first = lock(dir.path()).unwrap().expect("nobody has it");
        assert!(lock(dir.path()).unwrap().is_none(), "two at once");
        drop(first);
        // A process that another test starts right then has a copy of the lock until its program runs.
        let again = (0..500).find_map(|_| lock(dir.path()).unwrap().or_else(|| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            None
        }));
        assert!(again.is_some());
        drop(again);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "the lock left a file");
    }

    /// The app's own processes go on from where it was moved to, so that has to stay.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_replaced_app_stays_for_as_long_as_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join(WORK).join("1.0.0");
        fs::create_dir_all(&old).unwrap();
        // macOS ends a copy of a program of its own, so this one waits in the test below.
        let app = dir.path().join("app");
        fs::copy(std::env::current_exe().unwrap(), &app).unwrap();
        let mut running = std::process::Command::new(&app).args(["--ignored", "--exact", "replace::tests::waits"])
            .stdin(std::process::Stdio::piped()).spawn().unwrap();
        fs::rename(app, old.join("app")).unwrap();
        clean(dir.path());
        assert!(old.join("app").is_file(), "deleted under a program that runs");
        running.kill().unwrap();
        running.wait().unwrap();
        clean(dir.path());
        assert!(!dir.path().join(WORK).exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "a program for the test above"]
    fn waits() {
        let _ = io::stdin().read_line(&mut String::new());
    }
}
