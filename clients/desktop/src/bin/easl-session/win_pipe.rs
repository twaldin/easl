//! Overlapped full-duplex Windows Named Pipe transport with owner-only SDDL,
//! `PIPE_REJECT_REMOTE_CLIENTS`, and peer-SID verification.

use crate::{
    protocol::Frame,
    win_security::{
        SecurityDescriptor, str_to_wide_nul, verify_pipe_client_same_user,
        verify_pipe_server_same_user,
    },
};
use std::{
    io,
    mem::zeroed,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::Arc,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA,
        ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ,
        GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
        PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
            PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
            WaitNamedPipeW,
        },
        Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject},
    },
};

const PIPE_BUFFER_BYTES: u32 = 64 * 1024;

/// Manual-reset Windows event handle for overlapped cancellation and shutdown signaling.
#[derive(Clone)]
pub struct WinEvent {
    handle: Arc<OwnedHandle>,
}

impl WinEvent {
    pub fn new_manual() -> io::Result<Self> {
        // SAFETY: anonymous manual-reset event, initially non-signaled.
        let raw = unsafe { CreateEventW(null(), 1, 0, null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateEventW` returned a valid owned handle.
        let owned = unsafe { OwnedHandle::from_raw_handle(raw) };
        Ok(Self {
            handle: Arc::new(owned),
        })
    }

    pub fn signal(&self) {
        // SAFETY: handle remains valid for the lifetime of `self`.
        unsafe {
            SetEvent(self.handle.as_raw_handle());
        }
    }

    pub fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }

    pub fn is_signaled(&self) -> bool {
        // SAFETY: the manual-reset event stays valid and is not consumed by waiting.
        unsafe { WaitForSingleObject(self.raw(), 0) == WAIT_OBJECT_0 }
    }
}

/// Overlapped full-duplex named pipe handle that can be safely cloned for concurrent read & write.
#[derive(Clone)]
pub struct PipeStream {
    handle: Arc<OwnedHandle>,
}

impl PipeStream {
    pub fn from_owned(handle: OwnedHandle) -> Self {
        Self {
            handle: Arc::new(handle),
        }
    }

    pub fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }

    pub fn disconnect_server(&self) {
        // SAFETY: valid server-side named pipe handle.
        unsafe {
            DisconnectNamedPipe(self.raw());
        }
    }

    pub fn read_frame(
        &self,
        stop: Option<&WinEvent>,
        timeout: Option<Duration>,
    ) -> io::Result<Frame> {
        let deadline = timeout.map(|d| Instant::now() + d);
        let mut header = [0u8; 5];
        read_exact_overlapped(self.raw(), &mut header, stop, deadline)?;
        let (tag, len) = Frame::parse_header(header)?;
        let mut payload = vec![0u8; len];
        if len > 0 {
            read_exact_overlapped(self.raw(), &mut payload, stop, deadline)?;
        }
        Ok(Frame { tag, payload })
    }

    pub fn write_frame(
        &self,
        frame: &Frame,
        stop: Option<&WinEvent>,
        timeout: Option<Duration>,
    ) -> io::Result<()> {
        let bytes = frame.encode_bytes()?;
        let deadline = timeout.map(|d| Instant::now() + d);
        write_all_overlapped(self.raw(), &bytes, stop, deadline)
    }
}

/// Creates an owner-only, local-only (`PIPE_REJECT_REMOTE_CLIENTS`) overlapped named pipe instance.
pub fn create_pipe_instance(
    pipe_name: &str,
    first_instance: bool,
    sd: &SecurityDescriptor,
) -> io::Result<OwnedHandle> {
    let wide = str_to_wide_nul(pipe_name);
    let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first_instance {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let pipe_mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let sa = sd.security_attributes();
    // SAFETY: `wide` is NUL-terminated and `sa` points to `sd` which outlives the call.
    let raw = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            open_mode,
            pipe_mode,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            0,
            &sa,
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `CreateNamedPipeW` succeeded and returned an owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// Waits for a client to connect to a server-side overlapped named pipe instance and verifies
/// the client runs as the same user SID. Returns `Ok(None)` if `stop` fired first.
pub fn accept_pipe_client(
    pipe: OwnedHandle,
    stop: &WinEvent,
    timeout: Option<Duration>,
) -> io::Result<Option<(PipeStream, u32)>> {
    let io_event = WinEvent::new_manual()?;
    let mut overlapped: OVERLAPPED = unsafe { zeroed() };
    overlapped.hEvent = io_event.raw();

    // SAFETY: `pipe` was opened with `FILE_FLAG_OVERLAPPED`; `overlapped` stays pinned on stack
    // until either immediate completion or `GetOverlappedResult(..., TRUE)` completes.
    let immediate = unsafe { ConnectNamedPipe(pipe.as_raw_handle(), &mut overlapped) };
    if immediate == 0 {
        let err = io::Error::last_os_error();
        match err.raw_os_error().map(|c| c as u32) {
            Some(ERROR_PIPE_CONNECTED) => {}
            Some(ERROR_IO_PENDING) => {
                let wait_ms = timeout
                    .map(|d| d.as_millis().min(u32::MAX as u128) as u32)
                    .unwrap_or(INFINITE);
                let handles = [io_event.raw(), stop.raw()];
                // SAFETY: both event handles are valid for the duration of the wait.
                let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms) };
                if wait == WAIT_OBJECT_0 {
                    let mut transferred: u32 = 0;
                    // SAFETY: IO signaled; finalize overlapped result.
                    if unsafe {
                        GetOverlappedResult(
                            pipe.as_raw_handle(),
                            &overlapped,
                            &mut transferred,
                            1,
                        )
                    } == 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                } else {
                    cancel_and_finish(pipe.as_raw_handle(), &overlapped);
                    if wait == WAIT_OBJECT_0 + 1 {
                        return Ok(None);
                    }
                    if wait == WAIT_TIMEOUT {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "timed out waiting for pipe client",
                        ));
                    }
                    return Err(io::Error::last_os_error());
                }
            }
            _ => return Err(err),
        }
    }

    let pid = match verify_pipe_client_same_user(pipe.as_raw_handle()) {
        Ok(pid) => pid,
        Err(err) => {
            // SAFETY: reject unauthorized peer immediately.
            unsafe {
                DisconnectNamedPipe(pipe.as_raw_handle());
            }
            return Err(err);
        }
    };
    Ok(Some((PipeStream::from_owned(pipe), pid)))
}

/// Connects to an existing local named pipe with `SECURITY_IDENTIFICATION` (preventing server
/// impersonation of the client) and verifies the server process runs as the current user.
pub fn connect_pipe_client(pipe_name: &str, timeout: Duration) -> io::Result<PipeStream> {
    let wide = str_to_wide_nul(pipe_name);
    let deadline = Instant::now() + timeout;

    loop {
        // SAFETY: `wide` is NUL-terminated; opens existing named pipe in overlapped mode.
        let raw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        if raw != INVALID_HANDLE_VALUE {
            // SAFETY: `CreateFileW` returned a valid owned handle.
            let owned = unsafe { OwnedHandle::from_raw_handle(raw) };
            verify_pipe_server_same_user(owned.as_raw_handle())?;
            return Ok(PipeStream::from_owned(owned));
        }

        let err = io::Error::last_os_error();
        let code = err.raw_os_error().map(|c| c as u32);
        if code == Some(ERROR_PIPE_BUSY) {
            let now = Instant::now();
            if now >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "named pipe remained busy past deadline",
                ));
            }
            let remaining = (deadline - now).as_millis().clamp(1, 500) as u32;
            // SAFETY: `wide` is NUL-terminated.
            unsafe {
                WaitNamedPipeW(wide.as_ptr(), remaining);
            }
            continue;
        }
        if code == Some(ERROR_FILE_NOT_FOUND) {
            return Err(io::Error::new(io::ErrorKind::NotFound, err));
        }
        return Err(err);
    }
}

fn remaining_wait_ms(deadline: Option<Instant>) -> io::Result<u32> {
    let Some(deadline) = deadline else {
        return Ok(INFINITE);
    };
    let now = Instant::now();
    if now >= deadline {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "pipe I/O timed out"));
    }
    Ok((deadline - now).as_millis().min(u32::MAX as u128 - 1) as u32)
}

fn cancel_and_finish(handle: HANDLE, overlapped: &OVERLAPPED) {
    // SAFETY: cancel pending overlapped operation and wait for kernel completion before
    // `overlapped` leaves the stack frame.
    unsafe {
        let _ = CancelIoEx(handle, overlapped);
        let mut transferred: u32 = 0;
        let _ = GetOverlappedResult(handle, overlapped, &mut transferred, 1);
    }
}

fn map_pipe_error(err: io::Error) -> io::Error {
    match err.raw_os_error().map(|c| c as u32) {
        Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA) => {
            io::Error::new(io::ErrorKind::UnexpectedEof, err)
        }
        Some(ERROR_OPERATION_ABORTED) => io::Error::new(io::ErrorKind::Interrupted, err),
        _ => err,
    }
}

fn read_exact_overlapped(
    handle: HANDLE,
    mut buf: &mut [u8],
    stop: Option<&WinEvent>,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let io_event = WinEvent::new_manual()?;
    while !buf.is_empty() {
        let chunk_len = buf.len().min(u32::MAX as usize) as u32;
        let mut overlapped: OVERLAPPED = unsafe { zeroed() };
        overlapped.hEvent = io_event.raw();
        let mut read_now: u32 = 0;

        // SAFETY: `handle` is overlapped; `buf` and `overlapped` outlive the operation.
        let ok = unsafe {
            ReadFile(
                handle,
                buf.as_mut_ptr(),
                chunk_len,
                &mut read_now,
                &mut overlapped,
            )
        };
        let n = if ok != 0 {
            read_now as usize
        } else {
            let err = io::Error::last_os_error();
            if err.raw_os_error().map(|c| c as u32) != Some(ERROR_IO_PENDING) {
                return Err(map_pipe_error(err));
            }
            wait_overlapped(handle, &overlapped, &io_event, stop, deadline)?
        };
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "pipe closed while reading",
            ));
        }
        buf = &mut buf[n..];
    }
    Ok(())
}

fn write_all_overlapped(
    handle: HANDLE,
    mut buf: &[u8],
    stop: Option<&WinEvent>,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let io_event = WinEvent::new_manual()?;
    while !buf.is_empty() {
        let chunk_len = buf.len().min(u32::MAX as usize) as u32;
        let mut overlapped: OVERLAPPED = unsafe { zeroed() };
        overlapped.hEvent = io_event.raw();
        let mut written_now: u32 = 0;

        // SAFETY: `handle` is overlapped; `buf` and `overlapped` outlive the operation.
        let ok = unsafe {
            WriteFile(
                handle,
                buf.as_ptr(),
                chunk_len,
                &mut written_now,
                &mut overlapped,
            )
        };
        let n = if ok != 0 {
            written_now as usize
        } else {
            let err = io::Error::last_os_error();
            if err.raw_os_error().map(|c| c as u32) != Some(ERROR_IO_PENDING) {
                return Err(map_pipe_error(err));
            }
            wait_overlapped(handle, &overlapped, &io_event, stop, deadline)?
        };
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "pipe wrote zero bytes",
            ));
        }
        buf = &buf[n..];
    }
    Ok(())
}

fn wait_overlapped(
    handle: HANDLE,
    overlapped: &OVERLAPPED,
    io_event: &WinEvent,
    stop: Option<&WinEvent>,
    deadline: Option<Instant>,
) -> io::Result<usize> {
    let wait_ms = match remaining_wait_ms(deadline) {
        Ok(ms) => ms,
        Err(err) => {
            cancel_and_finish(handle, overlapped);
            return Err(err);
        }
    };
    let (handles, count) = match stop {
        Some(ev) => ([io_event.raw(), ev.raw()], 2u32),
        None => ([io_event.raw(), null_mut()], 1u32),
    };
    // SAFETY: `handles[..count]` are valid event handles.
    let wait = unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, wait_ms) };
    if wait == WAIT_OBJECT_0 {
        let mut transferred: u32 = 0;
        // SAFETY: `io_event` signaled; read result.
        if unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, 1) } == 0 {
            return Err(map_pipe_error(io::Error::last_os_error()));
        }
        Ok(transferred as usize)
    } else {
        cancel_and_finish(handle, overlapped);
        if stop.is_some() && wait == WAIT_OBJECT_0 + 1 {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "pipe I/O cancelled by shutdown",
            ))
        } else if wait == WAIT_TIMEOUT {
            Err(io::Error::new(io::ErrorKind::TimedOut, "pipe I/O timed out"))
        } else {
            Err(io::Error::last_os_error())
        }
    }
}
