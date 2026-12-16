use smol::{Timer, process::Child};
use std::{io, os::unix::process::CommandExt, time::Duration};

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

    pub(super) fn kill(&self) -> io::Result<()> {
        self.signal(libc::SIGKILL).map(|_| ())
    }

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
