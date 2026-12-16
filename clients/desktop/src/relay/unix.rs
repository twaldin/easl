use smol::{Timer, process::Child};
#[cfg(target_os = "linux")]
use std::{
    collections::HashMap,
    sync::{Condvar, LazyLock, Mutex},
};
use std::{io, os::unix::process::CommandExt, time::Duration};

pub struct Scope(libc::pid_t, #[cfg(target_os = "linux")] u64);

impl Scope {
    pub(super) fn spawn(command: std::process::Command) -> io::Result<(Child, Self)> {
        Self::spawn_with(command, super::spawn_piped)
    }

    pub(super) fn spawn_with(
        mut command: std::process::Command,
        spawn: impl FnOnce(std::process::Command) -> io::Result<Child>,
    ) -> io::Result<(Child, Self)> {
        #[cfg(target_os = "linux")]
        Self::enable_subreaper()?;
        command.process_group(0);
        let child = spawn(command)?;
        #[cfg(target_os = "linux")]
        let scope = Self::register(child.id());
        #[cfg(not(target_os = "linux"))]
        let scope = Self(child.id() as libc::pid_t);
        Ok((child, scope))
    }

    #[cfg(target_os = "linux")]
    fn enable_subreaper() -> io::Result<()> {
        // Orphaned helpers must be adopted here before we can wait for them by group.
        // SAFETY: this prctl takes an unsigned long flag and no pointer arguments.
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
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn register(pid: u32) -> Self {
        let group = pid as libc::pid_t;
        Self(group, REAPER.register(group))
    }

    #[cfg(all(target_os = "linux", feature = "viewer"))]
    pub fn spawn_pty(
        slave: &dyn portable_pty::SlavePty,
        command: portable_pty::CommandBuilder,
    ) -> Result<(Box<dyn portable_pty::Child + Send + Sync>, Self), String> {
        Self::enable_subreaper().map_err(|err| err.to_string())?;
        // portable-pty creates a new session and group. Spawn before locking the registry.
        let child = slave.spawn_command(command).map_err(|err| err.to_string())?;
        let scope = Self::register(child.process_id().expect("Unix PTY child has a PID"));
        Ok((child, scope))
    }

    pub(super) async fn exited(&self, _: &mut Child) -> io::Result<()> {
        self.wait_for_exit().await
    }

    pub async fn wait_for_exit(&self) -> io::Result<()> {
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
    /// Signal while the caller still owns the unreaped leader that reserves this PGID.
    pub fn kill(&self) -> io::Result<()> {
        self.signal(libc::SIGKILL).map(|_| ())
    }

    #[cfg(target_os = "linux")]
    fn is_empty(&self) -> io::Result<bool> {
        let state = REAPER.state.lock().unwrap();
        if !state.owns(self) {
            return Ok(true);
        }
        match reap_children(self.0)? {
            GroupWait::Pending => Ok(false),
            GroupWait::NoChildren => Ok(!self.signal(0)? || leader_exists(self.0)),
            GroupWait::Replaced => Ok(true),
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub(super) fn is_empty(&self) -> io::Result<bool> {
        Ok(reap_children(self.0)? && !self.signal(0)?)
    }

    #[cfg(target_os = "linux")]
    pub async fn drain(&self) -> io::Result<()> {
        let result =
            super::wait_for_drain(std::time::Instant::now() + super::DRAIN_TIMEOUT, || {
                self.is_empty()
            })
            .await;
        if matches!(&result, Err(error) if error.kind() == io::ErrorKind::TimedOut) {
            self.reap_later();
        }
        result
    }

    #[cfg(target_os = "linux")]
    /// After collecting the leader, let any adopted helpers exit on their own and reap them.
    pub fn reap_later(&self) {
        let mut state = REAPER.state.lock().unwrap();
        if !state.owns(self) {
            return;
        }
        let start = !state.started;
        state.started = true;
        state.groups.insert(self.0, Group::Late);
        REAPER.ready.notify_one();
        drop(state);
        if start
            && let Err(error) = std::thread::Builder::new()
                .name("easl-relay-reap".into())
                .spawn(|| REAPER.run())
        {
            REAPER.state.lock().unwrap().started = false;
            eprintln!("start relay helper reaper: {error}");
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

#[cfg(target_os = "linux")]
impl Drop for Scope {
    fn drop(&mut self) {
        let mut state = REAPER.state.lock().unwrap();
        if state.owns(self) {
            state.groups.remove(&self.0);
        }
    }
}

#[cfg(target_os = "linux")]
enum GroupWait {
    Pending,
    NoChildren,
    Replaced,
}

#[cfg(target_os = "linux")]
fn leader_exists(group: libc::pid_t) -> bool {
    // SAFETY: signal zero only checks whether this positive PID exists.
    let rc = unsafe { libc::kill(group, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(target_os = "linux")]
fn reap_children(group: libc::pid_t) -> io::Result<GroupWait> {
    loop {
        // SAFETY: info is writable and zeroed for the no-event case. WNOWAIT leaves any
        // reported zombie in our child table, with its PID and PGID pinned.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::waitid(
                libc::P_PGID,
                group as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            // The old leader was reaped before this call. Check for a replacement after
            // peeking: no other group waiter can reap this zombie and free its PGID.
            // SAFETY: waitid succeeded and leaves si_pid zero if there was no event.
            let pid = unsafe { info.si_pid() };
            if pid == group || leader_exists(group) {
                return Ok(GroupWait::Replaced);
            }
            if pid == 0 {
                return Ok(GroupWait::Pending);
            }
            // SAFETY: wait only for the known zombie, never for another group member.
            let reaped = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
            if reaped > 0 {
                continue;
            }
            if reaped == 0 {
                return Ok(GroupWait::Pending);
            }
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::ECHILD) => return Ok(GroupWait::NoChildren),
            _ => return Err(error),
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn reap_children(group: libc::pid_t) -> io::Result<bool> {
    loop {
        // SAFETY: a negative PID selects only this group, and the status word is optional.
        let pid = unsafe { libc::waitpid(-group, std::ptr::null_mut(), libc::WNOHANG) };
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

#[cfg(target_os = "linux")]
static REAPER: LazyLock<Reaper> = LazyLock::new(Reaper::new);

#[cfg(target_os = "linux")]
struct Reaper {
    state: Mutex<ReaperState>,
    ready: Condvar,
}

#[cfg(target_os = "linux")]
struct ReaperState {
    groups: HashMap<libc::pid_t, Group>,
    generation: u64,
    started: bool,
}

#[cfg(target_os = "linux")]
#[derive(PartialEq, Eq)]
enum Group {
    Active(u64),
    Late,
}

#[cfg(target_os = "linux")]
impl Reaper {
    fn new() -> Self {
        Self {
            state: Mutex::new(ReaperState {
                groups: HashMap::new(),
                generation: 0,
                started: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn register(&self, group: libc::pid_t) -> u64 {
        let mut state = self.state.lock().unwrap();
        state.generation += 1;
        let generation = state.generation;
        state.groups.insert(group, Group::Active(generation));
        generation
    }

    fn run(&self) {
        let mut state = self.state.lock().unwrap();
        loop {
            let (pending, error) = state.reap_pending();
            if let Some(error) = error {
                drop(state);
                eprintln!("reap relay helpers: {error}");
                state = self.state.lock().unwrap();
                continue;
            }
            state = if pending {
                self.ready
                    .wait_timeout(state, Duration::from_millis(50))
                    .unwrap()
                    .0
            } else {
                self.ready.wait(state).unwrap()
            };
        }
    }
}

#[cfg(target_os = "linux")]
impl ReaperState {
    fn owns(&self, scope: &Scope) -> bool {
        self.groups.get(&scope.0) == Some(&Group::Active(scope.1))
    }

    fn reap_pending(&mut self) -> (bool, Option<io::Error>) {
        let mut pending = false;
        let mut failure = None;
        self.groups.retain(|&group, owner| {
            if *owner != Group::Late {
                return true;
            }
            match reap_children(group) {
                Ok(GroupWait::Pending) => {
                    pending = true;
                    true
                }
                Ok(GroupWait::NoChildren | GroupWait::Replaced) => false,
                Err(error) => {
                    failure = Some(error);
                    false
                }
            }
        });
        (pending, failure)
    }
}

/// Starts and registers a clipboard leader without enabling adoption for the whole viewer.
#[cfg(all(target_os = "linux", feature = "viewer"))]
pub fn spawn_group_leader(
    command: &mut std::process::Command,
) -> io::Result<(std::process::Child, Scope)> {
    let child = command.process_group(0).spawn()?;
    let scope = Scope::register(child.id());
    Ok((child, scope))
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

    #[cfg(target_os = "linux")]
    #[test]
    fn a_replacement_relay_keeps_its_exit_status() {
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "read -r _; exit 37"]);
        let (mut child, scope) = Scope::spawn(command).unwrap();
        assert!(matches!(reap_children(scope.0), Ok(GroupWait::Replaced)));
        let mut member = std::process::Command::new("/bin/true")
            .process_group(scope.0)
            .spawn()
            .unwrap();
        // Put a nonleader zombie in the replacement group while its leader is still alive.
        let mut info = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: info is writable and WNOWAIT leaves the child for its owner.
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    member.id(),
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            if rc == 0 {
                break;
            }
            assert_eq!(
                io::Error::last_os_error().kind(),
                io::ErrorKind::Interrupted
            );
        }
        assert!(matches!(reap_children(scope.0), Ok(GroupWait::Replaced)));
        assert!(member.wait().unwrap().success());
        drop(child.stdin.take());
        smol::block_on(scope.exited(&mut child)).unwrap();

        // Model reuse without controlling the kernel's PID allocator.
        let reaper = Reaper::new();
        reaper
            .state
            .lock()
            .unwrap()
            .groups
            .insert(scope.0, Group::Late);
        assert!(matches!(reap_children(scope.0), Ok(GroupWait::Replaced)));
        assert!(matches!(
            reaper.state.lock().unwrap().reap_pending(),
            (false, None)
        ));
        assert_eq!(smol::block_on(child.status()).unwrap().code(), Some(37));
    }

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
