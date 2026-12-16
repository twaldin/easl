use smol::{Timer, process::Child};
use std::{io, os::unix::process::CommandExt, time::Duration};

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Member {
    started: (u64, u64),
    zombie: bool,
}

pub(super) struct Scope(libc::pid_t);

impl Scope {
    pub(super) fn spawn(mut command: std::process::Command) -> io::Result<(Child, Self)> {
        // Without a subreaper, Linux hands orphaned helpers to init, which may not reap them.
        // We only wait for children in this relay's group; other child waiters stay independent.
        // SAFETY: this prctl takes an unsigned long flag and no pointer arguments.
        #[cfg(target_os = "linux")]
        if unsafe {
            libc::prctl(
                libc::PR_SET_CHILD_SUBREAPER,
                1 as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        command.process_group(0);
        let child = super::spawn_piped(command)?;
        let scope = Self(child.id() as libc::pid_t);
        Ok((child, scope))
    }

    pub(super) async fn exited(&self, _: &mut Child) -> io::Result<()> {
        loop {
            // Don't reap the leader until after signaling its group: its PID reserves the PGID.
            let (rc, ready) = {
                // SAFETY: info is a writable siginfo_t, initially zero for a no-event result.
                let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                let rc = unsafe {
                    libc::waitid(
                        libc::P_PID,
                        self.0 as libc::id_t,
                        &mut info,
                        libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                    )
                };
                (rc, info.si_signo != 0)
            };
            if ready && rc == 0 {
                return Ok(());
            } else if rc != 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
            Timer::after(Duration::from_millis(10)).await;
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn kill(&self) -> io::Result<()> {
        self.signal(libc::SIGKILL).map(|_| ())
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn is_empty(&self) -> io::Result<bool> {
        // The Child has already reaped the group leader. Now reap adopted helpers in this group.
        loop {
            // SAFETY: a negative PID selects only this group, and the status word is optional.
            let pid = unsafe { libc::waitpid(-self.0, std::ptr::null_mut(), libc::WNOHANG) };
            if pid > 0 {
                continue;
            }
            if pid == 0 {
                return Ok(false);
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::ECHILD) => return self.signal(0).map(|exists| !exists),
                _ => return Err(error),
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) async fn kill_and_drain(&self) -> io::Result<()> {
        let mut pids = vec![0; 16];
        let mut zombies = Vec::new();
        loop {
            zombies.clear();
            let mut live = None;
            for &pid in self.members(&mut pids)? {
                if let Some(member) = self.member(pid, true)? {
                    if !member.zombie {
                        live = Some((pid, member));
                        break;
                    }
                    zombies.push((pid, member));
                }
            }
            if live.is_none() {
                // A member can fork and exit between the PID snapshot and the status query.
                // Confirm that every member of a fresh snapshot was already a zombie.
                zombies.sort_unstable_by_key(|&(pid, _)| pid);
                let mut empty = true;
                for &pid in self.members(&mut pids)? {
                    let Ok(index) = zombies.binary_search_by_key(&pid, |&(pid, _)| pid) else {
                        empty = false;
                        break;
                    };
                    if self.member(pid, true)? != Some(zombies[index].1) {
                        empty = false;
                        break;
                    }
                }
                if empty {
                    return Ok(());
                }
            }
            // Darwin signals a snapshot. Keep the leader unreaped and signal again if a
            // late fork or a process still exiting keeps the group from draining.
            if let Err(error) = self.signal(libc::SIGKILL)
                && (error.raw_os_error() != Some(libc::EPERM)
                    || if let Some((pid, member)) = live {
                        // Exiting processes can already be unsignalable but not yet SZOMB.
                        self.member(pid, false)? == Some(member)
                    } else {
                        false
                    })
            {
                return Err(error);
            }
            Timer::after(Duration::from_millis(10)).await;
        }
    }

    #[cfg(target_os = "macos")]
    fn members<'a>(&self, pids: &'a mut Vec<libc::pid_t>) -> io::Result<&'a [libc::pid_t]> {
        loop {
            let bytes = (pids.len() * size_of::<libc::pid_t>()) as libc::c_int;
            // SAFETY: libproc borrows the writable buffer and reports errors as zero with errno.
            let count = unsafe {
                *libc::__error() = 0;
                libc::proc_listpgrppids(self.0, pids.as_mut_ptr().cast(), bytes)
            };
            if count <= 0 {
                let error = io::Error::last_os_error();
                if count < 0 || error.raw_os_error() != Some(0) {
                    return Err(error);
                }
            }
            if (count as usize) < pids.len() {
                return Ok(&pids[..count as usize]);
            }
            pids.resize(pids.len() * 2, 0);
        }
    }

    #[cfg(target_os = "macos")]
    fn member(&self, pid: libc::pid_t, include_zombies: bool) -> io::Result<Option<Member>> {
        // SAFETY: the buffer matches PROC_PIDTBSDINFO; only arg 1 includes exiting processes.
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let bytes = size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                u64::from(include_zombies),
                info.as_mut_ptr().cast(),
                bytes,
            )
        };
        if read == bytes {
            // SAFETY: libproc filled the entire struct.
            let info = unsafe { info.assume_init() };
            return Ok((info.pbi_pgid == self.0 as u32).then_some(Member {
                started: (info.pbi_start_tvsec, info.pbi_start_tvusec),
                zombie: info.pbi_status == libc::SZOMB,
            }));
        }
        let error = io::Error::last_os_error();
        if read == 0 && error.raw_os_error() == Some(libc::ESRCH) {
            Ok(None)
        } else {
            Err(error)
        }
    }

    fn signal(&self, signal: libc::c_int) -> io::Result<bool> {
        // SAFETY: the negative PID selects the relay's dedicated process group.
        if unsafe { libc::kill(-self.0, signal) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else {
            Err(error)
        }
    }
}
