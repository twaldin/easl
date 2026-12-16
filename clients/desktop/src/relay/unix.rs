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

    #[cfg(not(target_os = "macos"))]
    pub(super) fn kill(&self) -> io::Result<()> {
        self.signal(libc::SIGKILL).map(|_| ())
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn is_empty(&self) -> io::Result<bool> {
        Ok(self.reap_children(libc::WNOHANG)? && !self.signal(0)?)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn reap_later(&self) {
        // The leader is gone; the numeric PGID is safe only for waiting on our own children.
        let scope = Self(self.0);
        if let Err(error) = std::thread::Builder::new().spawn(move || {
            if let Err(error) = scope.reap_children(0) {
                eprintln!("reap relay helpers: {error}");
            }
        }) {
            eprintln!("start relay helper reaper: {error}");
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn reap_children(&self, flags: libc::c_int) -> io::Result<bool> {
        // The Child has already reaped the group leader. Now reap adopted helpers in this group.
        loop {
            // SAFETY: a negative PID selects only this group, and the status word is optional.
            let pid = unsafe { libc::waitpid(-self.0, std::ptr::null_mut(), flags) };
            if pid > 0 {
                continue;
            }
            if pid == 0 {
                return Ok(false);
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::ECHILD) => return Ok(true),
                _ => return Err(error),
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) async fn kill_and_drain(&self) -> io::Result<()> {
        drain_group(self).await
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

#[cfg(any(target_os = "macos", test))]
trait DrainGroup {
    fn sigkill(&self) -> io::Result<()>;
    fn members<'a>(&self, pids: &'a mut Vec<libc::pid_t>) -> io::Result<&'a [libc::pid_t]>;
    fn zombie_id(&self, pid: libc::pid_t) -> io::Result<Option<u64>>;
}

#[cfg(any(target_os = "macos", test))]
const MAX_SNAPSHOT_RETRIES: usize = 16;

#[cfg(any(target_os = "macos", test))]
async fn drain_group(group: &impl DrainGroup) -> io::Result<()> {
    let mut pids = vec![0; 16];
    let mut previous = Vec::new();
    let mut current = Vec::new();
    let mut retries = MAX_SNAPSHOT_RETRIES;
    loop {
        // Signal before inspecting: permission to signal does not imply permission to inspect.
        let denied = match group.sigkill() {
            Ok(()) => None,
            Err(error) if error.raw_os_error() == Some(libc::EPERM) => Some(error),
            Err(error) => return Err(error),
        };
        let pids = match group.members(&mut pids) {
            Ok(pids) => pids,
            Err(error) => return Err(denied.unwrap_or(error)),
        };
        let mut stable = true;
        let mut vanished = false;
        let mut unresolved = false;
        let mut new_unresolved = false;
        current.clear();
        for &pid in pids {
            let id = match group.zombie_id(pid) {
                Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {
                    stable = false;
                    vanished = true;
                    continue;
                }
                result => result.unwrap_or(None),
            };
            let member = (pid, id);
            let seen = previous.binary_search(&member).is_ok();
            stable &= id.is_some() && seen;
            if id.is_none() {
                unresolved = true;
                new_unresolved |= !seen;
            }
            current.push(member);
        }
        if stable {
            return Ok(());
        }
        // A newly observed member may have missed the signal snapshot; a vanished PID
        // may have been replaced in the group. Neither proves that the signal was denied.
        let refresh = vanished || (denied.is_some() && new_unresolved);
        if let Some(error) = denied
            && unresolved
            && (!refresh || retries == 0)
        {
            return Err(error);
        }
        if refresh {
            if retries == 0 {
                return Err(io::Error::from_raw_os_error(libc::ETIMEDOUT));
            }
            retries -= 1;
        }
        current.sort_unstable();
        std::mem::swap(&mut previous, &mut current);
        Timer::after(Duration::from_millis(10)).await;
    }
}

#[cfg(target_os = "macos")]
impl DrainGroup for Scope {
    fn sigkill(&self) -> io::Result<()> {
        self.signal(libc::SIGKILL).map(|_| ())
    }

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

    fn zombie_id(&self, pid: libc::pid_t) -> io::Result<Option<u64>> {
        let id = unique_id(pid)?;
        // SAFETY: ProcBsdShortInfo matches the XNU layout for this flavor.
        let info = unsafe { pid_info::<ProcBsdShortInfo>(pid, PROC_PIDT_SHORTBSDINFO)? };
        if info.pbsi_pgid != self.0 as u32 || info.pbsi_status != libc::SZOMB {
            return Ok(None);
        }
        // PID reuse between the two flavors must not attach another process's ID to a zombie.
        Ok((unique_id(pid)? == id).then_some(id))
    }
}

// XNU's <sys/proc_info.h> and <sys/proc_info_private.h>; libc has neither flavor.
#[cfg(target_os = "macos")]
const PROC_PIDT_SHORTBSDINFO: libc::c_int = 13;
#[cfg(target_os = "macos")]
const PROC_PIDUNIQIDENTIFIERINFO: libc::c_int = 17;

#[cfg(target_os = "macos")]
#[repr(C)]
struct ProcBsdShortInfo {
    pbsi_pid: u32,
    pbsi_ppid: u32,
    pbsi_pgid: u32,
    pbsi_status: u32,
    pbsi_comm: [libc::c_char; 16],
    pbsi_flags: u32,
    pbsi_uid: libc::uid_t,
    pbsi_gid: libc::gid_t,
    pbsi_ruid: libc::uid_t,
    pbsi_rgid: libc::gid_t,
    pbsi_svuid: libc::uid_t,
    pbsi_svgid: libc::gid_t,
    pbsi_rfu: u32,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct ProcUniqIdentifierInfo {
    p_uuid: [u8; 16],
    p_uniqueid: u64,
    p_puniqueid: u64,
    p_idversion: i32,
    p_orig_ppidversion: i32,
    p_reserve2: u64,
    p_reserve3: u64,
}

#[cfg(target_os = "macos")]
const _: () = {
    assert!(size_of::<ProcBsdShortInfo>() == 64);
    assert!(size_of::<ProcUniqIdentifierInfo>() == 56);
};

#[cfg(target_os = "macos")]
fn unique_id(pid: libc::pid_t) -> io::Result<u64> {
    // SAFETY: ProcUniqIdentifierInfo matches the XNU layout for this flavor.
    let info = unsafe { pid_info::<ProcUniqIdentifierInfo>(pid, PROC_PIDUNIQIDENTIFIERINFO)? };
    Ok(info.p_uniqueid)
}

#[cfg(target_os = "macos")]
// SAFETY: T must match the C struct written by this flavor.
unsafe fn pid_info<T>(pid: libc::pid_t, flavor: libc::c_int) -> io::Result<T> {
    let mut info = std::mem::MaybeUninit::<T>::uninit();
    let bytes = size_of::<T>() as libc::c_int;
    // SAFETY: info is the writable buffer for this flavor. Arg 1 includes zombies.
    let read = unsafe { libc::proc_pidinfo(pid, flavor, 1, info.as_mut_ptr().cast(), bytes) };
    if read == bytes {
        // SAFETY: libproc filled the entire struct.
        Ok(unsafe { info.assume_init() })
    } else if read == 0 {
        Err(io::Error::last_os_error())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short libproc PID info",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Debug)]
    enum Step {
        Signal(Result<(), libc::c_int>),
        List(&'static [libc::pid_t]),
        Inspect(libc::pid_t, Result<Option<u64>, libc::c_int>),
    }

    struct Script<I>(RefCell<I>);

    impl<I: Iterator<Item = Step>> Script<I> {
        fn next(&self) -> Step {
            self.0
                .borrow_mut()
                .next()
                .expect("unexpected drain operation")
        }
    }

    impl<I: Iterator<Item = Step>> DrainGroup for Script<I> {
        fn sigkill(&self) -> io::Result<()> {
            let step = self.next();
            let Step::Signal(result) = step else {
                panic!("expected signal, got {step:?}");
            };
            result.map_err(io::Error::from_raw_os_error)
        }

        fn members<'a>(&self, pids: &'a mut Vec<libc::pid_t>) -> io::Result<&'a [libc::pid_t]> {
            let step = self.next();
            let Step::List(members) = step else {
                panic!("expected list, got {step:?}");
            };
            pids.clear();
            pids.extend_from_slice(members);
            Ok(pids)
        }

        fn zombie_id(&self, pid: libc::pid_t) -> io::Result<Option<u64>> {
            let step = self.next();
            let Step::Inspect(expected, result) = step else {
                panic!("expected inspection, got {step:?}");
            };
            assert_eq!(pid, expected);
            result.map_err(io::Error::from_raw_os_error)
        }
    }

    use Step::{Inspect, List, Signal};

    fn drain(steps: impl IntoIterator<Item = Step>, expected: Result<(), libc::c_int>) {
        let group = Script(RefCell::new(steps.into_iter()));
        let result = smol::block_on(drain_group(&group));
        assert_eq!(
            result.map_err(|error| error.raw_os_error().unwrap()),
            expected,
        );
        assert!(
            group.0.into_inner().next().is_none(),
            "returned before drain finished"
        );
    }

    #[test]
    fn late_member_requires_another_signal_and_stable_zombies() {
        late_member_drains(Ok(()));
    }

    #[test]
    fn eperm_before_late_member_signals_again_and_drains() {
        late_member_drains(Err(libc::EPERM));
    }

    fn late_member_drains(first_signal: Result<(), libc::c_int>) {
        drain(
            [
                Signal(first_signal),
                // PID 2 joined after the kernel took the first signal snapshot.
                List(&[1, 2]),
                Inspect(1, Ok(Some(10))),
                Inspect(2, Ok(None)),
                Signal(Ok(())),
                List(&[1, 2]),
                Inspect(1, Ok(Some(10))),
                Inspect(2, Ok(Some(20))),
                Signal(Err(libc::EPERM)),
                List(&[2, 1]),
                Inspect(2, Ok(Some(20))),
                Inspect(1, Ok(Some(10))),
            ],
            Ok(()),
        );
    }

    #[test]
    fn inspection_denial_after_successful_signal_requires_another_pass() {
        drain(
            [
                Signal(Ok(())),
                List(&[1, 2]),
                Inspect(1, Ok(Some(10))),
                Inspect(2, Err(libc::EPERM)),
                Signal(Ok(())),
                List(&[1, 2]),
                Inspect(1, Ok(Some(10))),
                Inspect(2, Ok(Some(20))),
                Signal(Err(libc::EPERM)),
                List(&[1, 2]),
                Inspect(1, Ok(Some(10))),
                Inspect(2, Ok(Some(20))),
            ],
            Ok(()),
        );
    }

    #[test]
    fn signal_denial_is_an_error_with_a_live_or_uninspectable_member() {
        for member in [Ok(None), Err(libc::EPERM), Err(libc::EIO)] {
            drain(
                [
                    Signal(Ok(())),
                    List(&[1, 2]),
                    Inspect(1, Ok(Some(10))),
                    Inspect(2, member),
                    Signal(Err(libc::EPERM)),
                    List(&[1, 2]),
                    Inspect(1, Ok(Some(10))),
                    Inspect(2, member),
                ],
                Err(libc::EPERM),
            );
        }
    }

    #[test]
    fn eperm_with_a_reaped_member_refreshes_the_snapshot() {
        drain(
            [
                Signal(Err(libc::EPERM)),
                List(&[1, 2]),
                Inspect(1, Ok(Some(10))),
                Inspect(2, Err(libc::ESRCH)),
                Signal(Err(libc::EPERM)),
                List(&[1]),
                Inspect(1, Ok(Some(10))),
            ],
            Ok(()),
        );
    }

    #[test]
    fn repeatedly_vanishing_members_time_out() {
        for signal in [Ok(()), Err(libc::EPERM)] {
            drain(
                (0..=MAX_SNAPSHOT_RETRIES).flat_map(|_| {
                    [
                        Signal(signal),
                        List(&[1, 2]),
                        Inspect(1, Ok(Some(10))),
                        Inspect(2, Err(libc::ESRCH)),
                    ]
                }),
                Err(libc::ETIMEDOUT),
            );
        }
    }

    #[test]
    fn signal_denial_with_changing_members_is_bounded() {
        drain(
            (0..=MAX_SNAPSHOT_RETRIES).flat_map(|pass| {
                let (pids, pid): (&[_], _) = if pass % 2 == 0 {
                    (&[1, 2], 2)
                } else {
                    (&[1, 3], 3)
                };
                [
                    Signal(Err(libc::EPERM)),
                    List(pids),
                    Inspect(1, Ok(Some(10))),
                    Inspect(pid, Ok(None)),
                ]
            }),
            Err(libc::EPERM),
        );
    }

    #[test]
    fn signal_denial_accepts_only_already_observed_zombie_ids() {
        drain(
            [
                Signal(Err(libc::EPERM)),
                List(&[1, 2]),
                Inspect(1, Ok(Some(10))),
                Inspect(2, Ok(Some(20))),
                Signal(Err(libc::EPERM)),
                List(&[1, 2]),
                Inspect(1, Ok(Some(10))),
                Inspect(2, Ok(Some(21))),
                Signal(Err(libc::EPERM)),
                List(&[1, 2]),
                Inspect(1, Ok(Some(10))),
                Inspect(2, Ok(Some(21))),
            ],
            Ok(()),
        );
    }
}
