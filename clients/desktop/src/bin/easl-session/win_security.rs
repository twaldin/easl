//! Windows security primitives: current-user SID, owner-only named pipe SDDL,
//! private directory/file validation (matching `easld/internal/winlocal`), peer PID/SID verification,
//! process creation timestamps, and CSPRNG tokens.

use std::{
    ffi::{OsStr, c_void},
    io,
    mem::{size_of, zeroed},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, FILETIME, HANDLE,
        INVALID_HANDLE_VALUE, LocalFree,
    },
    Security::{
        ACCESS_ALLOWED_ACE, ACL, Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetTokenInformation, IsWellKnownSid,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
        TOKEN_QUERY, TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
        OPEN_EXISTING, READ_CONTROL,
    },
    System::{
        Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
        Threading::{
            GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        },
    },
};

const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;

pub fn to_wide_nul(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

pub fn str_to_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Owned `TOKEN_USER` buffer whose `sid()` pointer stays valid for the lifetime of this struct.
pub struct UserSid {
    buf: Vec<u8>,
    string_sid: String,
}

impl UserSid {
    pub fn current_process() -> io::Result<Self> {
        // SAFETY: pseudo-handle for current process is always valid.
        Self::for_process(unsafe { GetCurrentProcess() })
    }

    pub fn for_pid(pid: u32) -> io::Result<Self> {
        // SAFETY: requests minimal query-only access to inspect token user SID.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: OpenProcess returned a valid owned handle.
        let process = unsafe { OwnedHandle::from_raw_handle(handle) };
        Self::for_process(process.as_raw_handle())
    }

    fn for_process(process: HANDLE) -> io::Result<Self> {
        let mut token: HANDLE = null_mut();
        // SAFETY: `process` is valid; `token` receives an owned handle on success.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: OpenProcessToken succeeded and transferred ownership of `token`.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };

        let mut needed: u32 = 0;
        // SAFETY: probing required buffer size with null buffer.
        let ok = unsafe {
            GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut needed)
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
                return Err(err);
            }
        }
        if needed < size_of::<TOKEN_USER>() as u32 {
            return Err(io::Error::other("unexpected TOKEN_USER buffer size"));
        }

        let mut buf = vec![0u8; needed as usize];
        // SAFETY: `buf` is at least `needed` bytes and properly writable.
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: `buf` holds a valid `TOKEN_USER` structure written by `GetTokenInformation`.
        let sid = unsafe { (*(buf.as_ptr().cast::<TOKEN_USER>())).User.Sid };
        let string_sid = sid_to_string(sid)?;
        Ok(Self { buf, string_sid })
    }

    pub fn as_psid(&self) -> PSID {
        // SAFETY: `self.buf` contains the `TOKEN_USER` written in `for_process`.
        unsafe { (*(self.buf.as_ptr().cast::<TOKEN_USER>())).User.Sid }
    }

    pub fn as_str(&self) -> &str {
        &self.string_sid
    }

    pub fn equals_psid(&self, other: PSID) -> bool {
        if other.is_null() {
            return false;
        }
        // SAFETY: both SID pointers are valid when non-null.
        unsafe { EqualSid(self.as_psid(), other) != 0 }
    }
}

fn sid_to_string(sid: PSID) -> io::Result<String> {
    let mut wide_ptr = null_mut();
    // SAFETY: `sid` is valid; `wide_ptr` is allocated by Windows and freed with `LocalFree`.
    if unsafe { ConvertSidToStringSidW(sid, &mut wide_ptr) } == 0 {
        return Err(io::Error::last_os_error());
    }
    struct LocalFreeGuard(*mut c_void);
    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: pointer came from Windows `LocalAlloc`-backed API.
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }
    let _guard = LocalFreeGuard(wide_ptr.cast());
    let mut len = 0usize;
    // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 string.
    unsafe {
        while *wide_ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(wide_ptr, len);
        String::from_utf16(slice).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }
}

/// Owned Windows `SECURITY_DESCRIPTOR` allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
pub struct SecurityDescriptor {
    raw: PSECURITY_DESCRIPTOR,
}

impl SecurityDescriptor {
    pub fn from_sddl(sddl: &str) -> io::Result<Self> {
        let wide = str_to_wide_nul(sddl);
        let mut raw: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `wide` is NUL-terminated; `raw` receives a LocalAlloc'd security descriptor.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut raw,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { raw })
    }

    /// Strict owner-only protected DACL for named pipes: ONLY the current user has access.
    pub fn owner_only_pipe() -> io::Result<Self> {
        let user = UserSid::current_process()?;
        let sid = user.as_str();
        Self::from_sddl(&format!("O:{sid}D:P(A;;GA;;;{sid})"))
    }

    /// Private directory protected DACL matching `easld/internal/winlocal`:
    /// current user, SYSTEM, and Administrators only.
    pub fn private_directory() -> io::Result<Self> {
        let user = UserSid::current_process()?;
        let sid = user.as_str();
        Self::from_sddl(&format!(
            "O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
        ))
    }

    pub fn security_attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.raw,
            bInheritHandle: 0,
        }
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
            unsafe {
                LocalFree(self.raw);
            }
        }
    }
}

/// Ensures `path` exists with a private owner-only/SYSTEM/Admins protected DACL, and verifies it
/// is a real directory (never a symlink/junction/reparse point) before returning an open hold handle.
pub fn ensure_private_dir(path: &Path) -> io::Result<OwnedHandle> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let sd = SecurityDescriptor::private_directory()?;
    let sa = sd.security_attributes();
    let wide = to_wide_nul(path.as_os_str());
    // SAFETY: `wide` is NUL-terminated and `sa` points to `sd` which outlives the call.
    if unsafe { CreateDirectoryW(wide.as_ptr(), &sa) } == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(err);
        }
    }
    hold_private_dir(path)
}

/// Opens an existing private directory without following reparse points and verifies its owner and DACL.
/// Keeping the returned handle open denies rename/delete of the directory while operating inside it.
pub fn hold_private_dir(path: &Path) -> io::Result<OwnedHandle> {
    open_and_verify_private(path, true)
}

/// Verifies an already-open file handle is a regular non-reparse file owned by the current user
/// with a private DACL.
pub fn verify_private_file_handle(handle: HANDLE) -> io::Result<()> {
    validate_handle(handle, false)
}

fn open_and_verify_private(path: &Path, expect_dir: bool) -> io::Result<OwnedHandle> {
    let wide = to_wide_nul(path.as_os_str());
    // SAFETY: opening existing object with read-control/attributes only and no reparse following.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            READ_CONTROL | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `handle` is a valid owned handle returned by `CreateFileW`.
    let owned = unsafe { OwnedHandle::from_raw_handle(handle) };
    validate_handle(owned.as_raw_handle(), expect_dir)?;
    Ok(owned)
}

fn validate_handle(handle: HANDLE, expect_dir: bool) -> io::Result<()> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    // SAFETY: `handle` is open and `info` is writable.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let attrs = info.dwFileAttributes;
    let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
    if is_reparse || is_dir != expect_dir {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            if is_reparse {
                "refusing reparse point / symlink in session namespace"
            } else if expect_dir {
                "session namespace path is not a directory"
            } else {
                "session entry is not a regular file"
            },
        ));
    }

    let current_user = UserSid::current_process()?;
    let mut owner: PSID = null_mut();
    let mut dacl: *mut ACL = null_mut();
    let mut sd_raw: PSECURITY_DESCRIPTOR = null_mut();

    // SAFETY: `handle` has READ_CONTROL; `sd_raw` is freed via LocalFree below.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd_raw,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    struct SdFree(PSECURITY_DESCRIPTOR);
    impl Drop for SdFree {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: allocated by `GetSecurityInfo`.
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }
    let _sd_guard = SdFree(sd_raw);

    if !current_user.equals_psid(owner) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "session directory/file is not owned by the current user",
        ));
    }
    if dacl.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "session directory/file has a NULL DACL (world-accessible)",
        ));
    }
    // SAFETY: `dacl` points inside `sd_raw` which stays alive for the rest of this function.
    let ace_count = unsafe { (*dacl).AceCount };
    if ace_count == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "session directory/file has an empty DACL",
        ));
    }

    for i in 0..u32::from(ace_count) {
        let mut ace_ptr: *mut c_void = null_mut();
        // SAFETY: `i < ace_count` and `dacl` is valid.
        if unsafe { GetAce(dacl, i, &mut ace_ptr) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `ACCESS_ALLOWED_ACE` starts with `ACE_HEADER` and `SidStart` for standard ACEs.
        let ace = unsafe { &*(ace_ptr.cast::<ACCESS_ALLOWED_ACE>()) };
        match ace.Header.AceType {
            ACCESS_DENIED_ACE_TYPE => continue,
            ACCESS_ALLOWED_ACE_TYPE => {
                let sid = (&raw const ace.SidStart) as PSID;
                let allowed = current_user.equals_psid(sid)
                    || unsafe { IsWellKnownSid(sid, WinLocalSystemSid) != 0 }
                    || unsafe { IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0 };
                if allowed {
                    continue;
                }
            }
            _ => {}
        }
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "session directory/file ACE {} grants access outside current user, SYSTEM, and Administrators",
                i + 1
            ),
        ));
    }
    Ok(())
}

/// Verifies that the connected named pipe client process runs as the current user.
pub fn verify_pipe_client_same_user(pipe: HANDLE) -> io::Result<u32> {
    let mut pid: u32 = 0;
    // SAFETY: `pipe` is a connected server-side named pipe handle.
    if unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    verify_pid_same_user(pid)?;
    Ok(pid)
}

/// Verifies that the connected named pipe server process runs as the current user.
pub fn verify_pipe_server_same_user(pipe: HANDLE) -> io::Result<u32> {
    let mut pid: u32 = 0;
    // SAFETY: `pipe` is a connected client-side named pipe handle.
    if unsafe { GetNamedPipeServerProcessId(pipe, &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    verify_pid_same_user(pid)?;
    Ok(pid)
}

pub fn verify_pid_same_user(pid: u32) -> io::Result<()> {
    let me = UserSid::current_process()?;
    let peer = UserSid::for_pid(pid)?;
    if !me.equals_psid(peer.as_psid()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("peer process {pid} does not run as the current user"),
        ));
    }
    Ok(())
}

/// Returns a process's Windows creation timestamp (`FILETIME` as u64) for PID-reuse safety.
pub fn process_creation_time(pid: u32) -> io::Result<u64> {
    // SAFETY: minimal query access to read process creation time.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `handle` is owned.
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    creation_time(&process)
}

/// Keep the same process pinned from identity verification through wait and termination.
pub fn open_session_process(pid: u32, created: u64) -> io::Result<Option<OwnedHandle>> {
    if pid == 0 || created == 0 {
        return Err(io::Error::other("missing daemon process identity"));
    }
    // SAFETY: these rights query, wait on, and terminate this single process.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        let err = io::Error::last_os_error();
        return if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            Ok(None)
        } else {
            Err(err)
        };
    }
    // SAFETY: OpenProcess succeeded and transferred ownership.
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    if creation_time(&process)? != created {
        return Ok(None);
    }
    let peer = UserSid::for_process(process.as_raw_handle())?;
    if !UserSid::current_process()?.equals_psid(peer.as_psid()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "session runs under a different user",
        ));
    }
    Ok(Some(process))
}

fn creation_time(process: &OwnedHandle) -> io::Result<u64> {
    let mut created: FILETIME = unsafe { zeroed() };
    let mut exit: FILETIME = unsafe { zeroed() };
    let mut kernel: FILETIME = unsafe { zeroed() };
    let mut user: FILETIME = unsafe { zeroed() };
    // SAFETY: all four FILETIME out-pointers are valid.
    if unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &mut created,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

/// Generates 128 bits of cryptographic randomness formatted as 32 lowercase hex chars.
pub fn random_hex_128() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    // SAFETY: `BCryptGenRandom` with `BCRYPT_USE_SYSTEM_PREFERRED_RNG` fills `bytes`.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!(
            "BCryptGenRandom failed with NTSTATUS 0x{:08x}",
            status as u32
        )));
    }
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}
