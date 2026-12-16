use smol::process::Child;
use std::{
    io,
    mem::{offset_of, size_of, size_of_val},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    ptr::{null, null_mut},
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenProcess, OpenThread,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
            ResumeThread, THREAD_SUSPEND_RESUME, TerminateProcess, WaitForSingleObject,
        },
    },
};

pub(super) struct Scope {
    job: OwnedHandle,
    terminating: Vec<OwnedHandle>,
    job_termination: Option<io::Result<()>>,
}

impl Scope {
    pub(super) fn spawn(mut command: std::process::Command) -> io::Result<(Child, Self)> {
        let scope = Self::new()?;
        // A running relay could spawn a helper before AssignProcessToJobObject.
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        let child = super::spawn_piped(command)?;
        // SAFETY: both handles remain valid; the suspended child has not run any code.
        check(unsafe {
            AssignProcessToJobObject(scope.job.as_raw_handle(), child.as_raw_handle())
        })?;
        resume(child.id())?;
        Ok((child, scope))
    }

    fn new() -> io::Result<Self> {
        // SAFETY: null pointers request an unnamed job with default security and no inheritance.
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateJobObjectW transferred this valid handle to the caller.
        let job = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the buffer and size match JobObjectExtendedLimitInformation.
        check(unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        })?;

        Ok(Self {
            job,
            terminating: Vec::new(),
            job_termination: None,
        })
    }

    pub(super) async fn exited(&self, child: &mut Child) -> io::Result<()> {
        child.status().await.map(|_| ())
    }

    pub(super) async fn kill_and_drain(&mut self) -> io::Result<()> {
        let deadline = Instant::now() + super::DRAIN_TIMEOUT;
        if self.job_termination.is_none() {
            if self.drain_members(deadline).await.is_ok() {
                return Ok(());
            }
            // SAFETY: the job handle remains owned through the drain.
            self.job_termination = Some(check(unsafe {
                TerminateJobObject(self.job.as_raw_handle(), 1)
            }));
        }

        // Even if the job-wide request fails, check both barriers within the original deadline.
        let handles = self.wait_for_members(deadline).await;
        let job = super::wait_for_drain(deadline, || self.job_is_empty()).await;
        self.job_termination.take().unwrap().and(handles).and(job)
    }

    async fn drain_members(&mut self, deadline: Instant) -> io::Result<()> {
        let mut pids = vec![0usize; 16];
        loop {
            self.wait_for_members(deadline).await?;
            // Rescan after waiting for each batch's possible spawners.
            let members = self.members(&mut pids, deadline)?;
            if members.is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let mut failed = Ok(());
            for &pid in members {
                match self.open_member(pid as u32) {
                    Ok(Some(process)) => {
                        // SAFETY: the owned handle was verified in this job and can terminate.
                        if let Err(error) =
                            check(unsafe { TerminateProcess(process.as_raw_handle(), 1) })
                            && error.raw_os_error() != Some(ERROR_ACCESS_DENIED as i32)
                        {
                            failed = Err(error);
                        }
                        // An already exiting process can deny termination; still wait on it.
                        self.terminating.push(process);
                    }
                    Ok(None) => {}
                    Err(error) => failed = Err(error),
                }
            }
            failed?;
        }
    }

    async fn wait_for_members(&mut self, deadline: Instant) -> io::Result<()> {
        // Keep handles across cancellation: job accounting can drop a member before it signals.
        super::wait_for_drain(deadline, || {
            while let Some(process) = self.terminating.last() {
                // SAFETY: the owned process handle has SYNCHRONIZE access.
                match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
                    WAIT_OBJECT_0 => {
                        self.terminating.pop();
                    }
                    WAIT_TIMEOUT => return Ok(false),
                    _ => return Err(io::Error::last_os_error()),
                }
            }
            Ok(true)
        })
        .await
    }

    fn job_is_empty(&self) -> io::Result<bool> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the buffer and size match JobObjectBasicAccountingInformation.
        check(unsafe {
            QueryInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
                null_mut(),
            )
        })?;
        Ok(info.ActiveProcesses == 0)
    }

    fn members<'a>(
        &self,
        buffer: &'a mut Vec<usize>,
        deadline: Instant,
    ) -> io::Result<&'a [usize]> {
        const HEADER: usize =
            offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList) / size_of::<usize>();
        loop {
            let list = buffer
                .as_mut_ptr()
                .cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
            // SAFETY: the aligned buffer holds the header and the variable-length PID list.
            let queried = check(unsafe {
                QueryInformationJobObject(
                    self.job.as_raw_handle(),
                    JobObjectBasicProcessIdList,
                    list.cast(),
                    size_of_val(buffer.as_slice()) as u32,
                    null_mut(),
                )
            });
            match queried {
                Ok(()) => {
                    // SAFETY: a successful query wrote both counts in the header.
                    let (assigned, copied) = unsafe {
                        (
                            (*list).NumberOfAssignedProcesses,
                            (*list).NumberOfProcessIdsInList,
                        )
                    };
                    if assigned == copied {
                        return Ok(&buffer[HEADER..HEADER + copied as usize]);
                    }
                }
                Err(error) if error.raw_os_error() == Some(ERROR_MORE_DATA as i32) => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            buffer.resize(buffer.len() * 2, 0);
        }
    }

    fn open_member(&self, pid: u32) -> io::Result<Option<OwnedHandle>> {
        // SAFETY: the returned handle, if any, is non-inheritable and owned by this call.
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
                0,
                pid,
            )
        };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        // SAFETY: OpenProcess returned a valid owned handle.
        let process = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut in_job = 0;
        // SAFETY: both handles remain valid and the result is writable.
        check(unsafe { IsProcessInJob(handle, self.job.as_raw_handle(), &mut in_job) })?;
        if in_job == 0 {
            return Ok(None); // The snapshot PID was recycled.
        }
        Ok(Some(process))
    }
}

fn resume(pid: u32) -> io::Result<()> {
    // std's Child keeps only the process handle. The not-yet-started child has one thread.
    // SAFETY: TH32CS_SNAPTHREAD takes a system-wide thread snapshot and ignores the PID parameter.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful snapshot call transferred ownership of this handle.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    // SAFETY: entry is writable and initialized with its size as required by ToolHelp.
    let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    while found != 0 {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: the thread ID came from the snapshot of the still-suspended child.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: OpenThread transferred a valid handle with resume permission.
            let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
            return check((unsafe { ResumeThread(thread.as_raw_handle()) } != u32::MAX).into());
        }
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        // SAFETY: the snapshot is still open and entry has its size reset.
        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    Err(io::Error::last_os_error())
}

fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    use windows_sys::Win32::{
        Security::{
            ACL, ACL_REVISION, AdjustTokenPrivileges, DACL_SECURITY_INFORMATION, DuplicateTokenEx,
            InitializeAcl, InitializeSecurityDescriptor, RevertToSelf, SECURITY_DESCRIPTOR,
            SecurityImpersonation, SetKernelObjectSecurity, SetSecurityDescriptorDacl,
            TOKEN_ADJUST_PRIVILEGES, TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TokenImpersonation,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken, SetThreadToken},
    };

    struct RevertThreadToken;

    impl RevertThreadToken {
        fn without_privileges() -> io::Result<Self> {
            let mut handle = null_mut();
            // SAFETY: the pseudo-handle denotes this process and handle is writable.
            check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE, &mut handle) })?;
            // SAFETY: OpenProcessToken transferred this handle to the caller.
            let primary = unsafe { OwnedHandle::from_raw_handle(handle) };
            // SAFETY: primary is owned and handle is writable.
            check(unsafe {
                DuplicateTokenEx(
                    primary.as_raw_handle(),
                    TOKEN_ADJUST_PRIVILEGES | TOKEN_IMPERSONATE,
                    null(),
                    SecurityImpersonation,
                    TokenImpersonation,
                    &mut handle,
                )
            })?;
            // SAFETY: DuplicateTokenEx transferred the new handle to the caller.
            let token = unsafe { OwnedHandle::from_raw_handle(handle) };
            // SAFETY: token is owned. Disabling all privileges needs no input or output buffer.
            check(unsafe {
                AdjustTokenPrivileges(token.as_raw_handle(), 1, null(), 0, null_mut(), null_mut())
            })?;
            // SAFETY: null selects this thread, which retains its own reference to the token.
            check(unsafe { SetThreadToken(null(), token.as_raw_handle()) })?;
            Ok(Self)
        }
    }

    impl Drop for RevertThreadToken {
        fn drop(&mut self) {
            // SAFETY: this guard is dropped on the impersonating test thread.
            if unsafe { RevertToSelf() } == 0 {
                std::process::abort();
            }
        }
    }

    #[test]
    fn drains_the_job_when_a_member_cannot_be_opened() {
        let mut scope = Scope::new().unwrap();
        let member = || {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
            let child = super::super::spawn_piped(command).unwrap();
            // SAFETY: both handles remain valid and the child never runs test code.
            check(unsafe {
                AssignProcessToJobObject(scope.job.as_raw_handle(), child.as_raw_handle())
            })
            .unwrap();
            child
        };
        let restricted = member();
        let ordinary = member();

        let mut acl = ACL::default();
        let mut sd = SECURITY_DESCRIPTOR::default();
        let descriptor = (&raw mut sd).cast();
        // SAFETY: the empty ACL and descriptor stay valid until the DACL is copied to the process.
        unsafe {
            check(InitializeAcl(
                &mut acl,
                size_of::<ACL>() as u32,
                ACL_REVISION,
            ))
            .unwrap();
            check(InitializeSecurityDescriptor(descriptor, 1)).unwrap();
            check(SetSecurityDescriptorDacl(descriptor, 1, &acl, 0)).unwrap();
            check(SetKernelObjectSecurity(
                restricted.as_raw_handle(),
                DACL_SECURITY_INFORMATION,
                descriptor,
            ))
            .unwrap();
        }
        {
            // SeDebugPrivilege can bypass the DACL. block_on polls the drain on this thread.
            let _token = RevertThreadToken::without_privileges().unwrap();
            assert_eq!(
                scope
                    .open_member(restricted.id())
                    .unwrap_err()
                    .raw_os_error(),
                Some(ERROR_ACCESS_DENIED as i32)
            );
            assert!(scope.open_member(ordinary.id()).unwrap().is_some());
            smol::block_on(scope.kill_and_drain()).unwrap();
        }
        assert!(scope.job_is_empty().unwrap());
        // SAFETY: Child retains the original process handles even after the DACL changes.
        unsafe {
            assert_eq!(
                WaitForSingleObject(ordinary.as_raw_handle(), 0),
                WAIT_OBJECT_0
            );
            // Job accounting is the fallback, not an exact process-handle barrier.
            assert_eq!(
                WaitForSingleObject(
                    restricted.as_raw_handle(),
                    super::super::DRAIN_TIMEOUT.as_millis() as u32
                ),
                WAIT_OBJECT_0
            );
        }
    }
}
