//! Native Windows ConPTY session daemon and CLI subcommands (`create`, `attach`, `list`, `get`,
//! `kill`, `version`, `__daemon`, `__run-batch`).

use crate::{
    cli::{
        AttachArgs, CreateArgs, DaemonArgs, OWNED_MARKER, REFUSAL_EXIT, format_labels,
        format_list_cleaning_up, format_list_empty, format_list_line, format_list_unreachable,
        format_refusal, sanitize_diagnostic, validate_session_name,
    },
    command::{LaunchPlan, resolve_launch_plan},
    protocol::{
        AttachReady, AttachRequest, ErrorReply, ExitedNotice, ExpectedOwner, Frame, KillRequest,
        KilledReply, LabelsReply, PROTOCOL_VERSION, ReadyReport, SessionMeta, SessionStatus,
        TAG_ATTACH_READY, TAG_ATTACH_REQ, TAG_CLAIM_SIZE, TAG_DETACH, TAG_ERROR, TAG_EXITED,
        TAG_GET_LABELS_REQ, TAG_INPUT, TAG_KILL_REQ, TAG_KILLED_RESP, TAG_LABELS_RESP, TAG_OUTPUT,
        TAG_RESIZE, TAG_SESSION_SIZE, TAG_STATUS_REQ, TAG_STATUS_RESP, ViewerTracker, clamp_size,
        decode_size_payload, encode_size_payload, owner_labels_conflict, verify_owner,
    },
    screen::TerminalState,
    win_pipe::{
        PipeStream, WinEvent, accept_pipe_client, connect_pipe_client, create_pipe_instance,
    },
    win_security::{
        SecurityDescriptor, ensure_private_dir, hold_private_dir, process_creation_time,
        random_hex_128, to_wide_nul, verify_pid_same_user, verify_private_file_handle,
    },
};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    mem::{size_of, size_of_val, zeroed},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, GENERIC_READ, GENERIC_WRITE, HANDLE,
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_TYPE_PIPE, GetFileType, LOCKFILE_EXCLUSIVE_LOCK,
        LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, OPEN_ALWAYS, OPEN_EXISTING, SetEndOfFile, UnlockFileEx,
    },
    System::{
        Console::{
            CONSOLE_SCREEN_BUFFER_INFO, CTRL_C_EVENT, DISABLE_NEWLINE_AUTO_RETURN,
            ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT,
            ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetConsoleOutputCP,
            GetConsoleScreenBufferInfo, GetStdHandle, ReadConsoleW, STD_ERROR_HANDLE,
            STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
            SetConsoleOutputCP,
        },
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        IO::OVERLAPPED,
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_BREAKAWAY_FROM_JOB, DETACHED_PROCESS, GetCurrentProcessId, OpenProcess,
            PROCESS_SET_QUOTA, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
        },
    },
};

/// Mandatory lock offset well past the JSON metadata so readers can read `<ZMX_DIR>/<NAME>`
/// while the daemon holds an exclusive lock on this byte for its entire lifetime.
const LOCK_OFFSET: u64 = 0x7FFF_0000;
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const LIST_PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const JOB_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
const CLIENT_CHANNEL_CAP: usize = 256;
const CP_UTF8: u32 = 65001;

// ---------------------------------------------------------------------------
// Public CLI subcommand entry points
// ---------------------------------------------------------------------------

pub fn run_create(dir: &Path, args: CreateArgs) -> i32 {
    let _hold = match ensure_private_dir(dir) {
        Ok(h) => h,
        Err(err) => {
            eprintln!("error: session directory {}: {err}", dir.display());
            return 1;
        }
    };

    // Check whether the session already exists and is alive.
    match probe_session(dir, &args.name, RPC_TIMEOUT) {
        ProbeResult::Live(status) => {
            if let Some(conflict) = owner_labels_conflict(&status.labels, &args.labels) {
                eprintln!("error: {}: {conflict}", args.name);
                return 1;
            }
            return 0;
        }
        ProbeResult::Unreachable => {
            eprintln!(
                "error: session {} already exists but is unreachable",
                args.name
            );
            return 1;
        }
        ProbeResult::Missing | ProbeResult::CleanedStale => {}
    }

    let (rows, cols) = (args.rows.unwrap_or(24), args.cols.unwrap_or(80));
    match spawn_detached_daemon(
        dir,
        &args.name,
        rows,
        cols,
        args.shell.as_deref(),
        args.after_shell,
        &args.labels,
        &args.command,
    ) {
        Ok(_) => 0,
        Err(err) => {
            eprintln!("error: failed to create session {}: {err}", args.name);
            1
        }
    }
}

pub fn run_list(dir: &Path) -> i32 {
    let _hold = match hold_private_dir(dir) {
        Ok(h) => h,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            print!("{}", format_list_empty(dir));
            return 0;
        }
        Err(err) => {
            eprintln!("error: session directory {}: {err}", dir.display());
            return 1;
        }
    };

    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) => {
            eprintln!("error: read session directory {}: {err}", dir.display());
            return 1;
        }
    };

    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str()
            && validate_session_name(name).is_ok()
        {
            names.push(name.to_owned());
        }
    }
    names.sort();

    if names.is_empty() {
        print!("{}", format_list_empty(dir));
        return 0;
    }

    let mut out = String::new();
    for name in &names {
        match probe_session(dir, name, LIST_PROBE_TIMEOUT) {
            ProbeResult::Live(status) => out.push_str(&format_list_line(&status)),
            ProbeResult::CleanedStale => out.push_str(&format_list_cleaning_up(name)),
            ProbeResult::Unreachable => out.push_str(&format_list_unreachable(name)),
            ProbeResult::Missing => {}
        }
    }
    if out.is_empty() {
        print!("{}", format_list_empty(dir));
    } else {
        print!("{out}");
    }
    let _ = io::stdout().flush();
    0
}

pub fn run_get(dir: &Path, name: &str) -> i32 {
    let _hold = match hold_private_dir(dir) {
        Ok(h) => h,
        Err(err) => {
            eprintln!("error: session directory {}: {err}", dir.display());
            return 1;
        }
    };
    let meta = match read_live_meta(dir, name) {
        Ok(Some(m)) => m,
        Ok(None) => {
            eprintln!("error: session {name} not found");
            return 1;
        }
        Err(err) => {
            eprintln!("error: session {name}: {err}");
            return 1;
        }
    };
    let stream = match connect_pipe_client(&meta.pipe_name, RPC_TIMEOUT) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("error: connect to session {name}: {err}");
            return 1;
        }
    };
    match rpc_get_labels(&stream, RPC_TIMEOUT) {
        Ok(labels) => {
            print!("{}", format_labels(&labels));
            let _ = io::stdout().flush();
            0
        }
        Err(err) => {
            eprintln!("error: get labels for {name}: {err}");
            1
        }
    }
}

pub fn run_kill(dir: &Path, name: &str, force: bool) -> i32 {
    let _hold = match hold_private_dir(dir) {
        Ok(h) => h,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            eprintln!("error: failed to kill session={name}: SessionNotFound");
            return 1;
        }
        Err(err) => {
            eprintln!("error: session directory {}: {err}", dir.display());
            return 1;
        }
    };

    let meta = match read_live_meta(dir, name) {
        Ok(Some(m)) => m,
        Ok(None) => {
            eprintln!("error: failed to kill session={name}: SessionNotFound");
            return 1;
        }
        Err(err) => {
            eprintln!("error: failed to kill session={name}: {err}");
            return 1;
        }
    };

    let mut killed = false;
    if let Ok(stream) = connect_pipe_client(&meta.pipe_name, RPC_TIMEOUT) {
        if let Ok(()) = rpc_kill(&stream, force, RPC_TIMEOUT) {
            killed = true;
        }
    }

    if !killed {
        // Fallback: terminate the exact daemon process verified by PID + creation time + same user.
        // Because the daemon owns the child Job Object with JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        // terminating the daemon tears down the entire shell process tree.
        if let Err(err) = force_terminate_daemon(&meta) {
            eprintln!("error: failed to kill session={name}: {err}");
            return 1;
        }
    }

    // Best-effort cleanup of metadata file if daemon didn't finish removing it before exit.
    let _ = fs::remove_file(dir.join(name));
    println!("killed session {name}");
    0
}

pub fn run_attach(dir: &Path, args: AttachArgs) -> i32 {
    if let Some(expect) = args.guard {
        return run_guarded_attach(dir, &args.name, args.rows, args.cols, expect);
    }

    let _hold = match ensure_private_dir(dir) {
        Ok(h) => h,
        Err(err) => {
            eprintln!("error: session directory {}: {err}", dir.display());
            return 1;
        }
    };

    let console_size = query_console_size();
    let init_rows = args.rows.or(console_size.map(|s| s.0)).unwrap_or(24);
    let init_cols = args.cols.or(console_size.map(|s| s.1)).unwrap_or(80);

    let meta = match read_live_meta(dir, &args.name) {
        Ok(Some(m)) => m,
        Ok(None) => {
            if let Err(err) = spawn_detached_daemon(
                dir,
                &args.name,
                init_rows,
                init_cols,
                args.shell.as_deref(),
                args.after_shell,
                &args.labels,
                &args.command,
            ) {
                eprintln!("error: failed to start session {}: {err}", args.name);
                return 1;
            }
            match read_live_meta(dir, &args.name) {
                Ok(Some(m)) => m,
                Ok(None) => {
                    eprintln!("error: session {} disappeared after start", args.name);
                    return 1;
                }
                Err(err) => {
                    eprintln!("error: read session {}: {err}", args.name);
                    return 1;
                }
            }
        }
        Err(err) => {
            eprintln!("error: session {}: {err}", args.name);
            return 1;
        }
    };

    let stream = match connect_pipe_client(&meta.pipe_name, RPC_TIMEOUT) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("error: connect to session {}: {err}", args.name);
            return 1;
        }
    };

    let allow_detach_key = std::env::var("ZMX_NO_DETACH_KEY").as_deref() != Ok("1");
    attach_loop(stream, args.rows, args.cols, None, allow_detach_key)
}

/// Ownership-guarded attach for local Windows boards (replaces Unix `GUARD` shell+Perl script).
///
/// Protocol contract with `clients/desktop/src/terminal_pty.rs` and `terminal.rs`:
/// - Missing or unsafe `ZMX_DIR`: emits `\r\nEASL!DIR\r\n` and exits `78` (`REFUSAL_EXIT`).
/// - Session owner labels (`canvas.home`, `canvas.tile`, `canvas.board`) do not match:
///   emits `\r\nEASL!OWNER\r\n` and exits `78` (`REFUSAL_EXIT`).
/// - Transient errors (session missing/unreachable/pipe error): writes sanitized diagnostic
///   (never containing `EASL-OWNED` or `EASL!`) to stderr and exits `2`.
/// - Verified owner on the same connected pipe: emits `\r\nEASL-OWNED\r\n`, then sends
///   `AttachRequest` with `expect: Some(...)` so the daemon double-checks atomically before
///   emitting `\x1b[2J\x1b[H` (`ATTACHED`) + restored screen + live output.
fn run_guarded_attach(
    dir: &Path,
    name: &str,
    rows: Option<u16>,
    cols: Option<u16>,
    expect: ExpectedOwner,
) -> i32 {
    let _hold = match hold_private_dir(dir) {
        Ok(h) => h,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let _ = io::stdout().write_all(format_refusal("DIR").as_bytes());
            let _ = io::stdout().flush();
            return REFUSAL_EXIT;
        }
        Err(err) => {
            eprintln!("easl-session: {}", sanitize_diagnostic(&err.to_string()));
            return 2;
        }
    };

    // Retry briefly while a newly spawned session finishes publishing its labels, matching `GUARD`.
    let naps = [0u64, 100, 200, 400, 800, 1000, 1000];
    let mut last_err = String::from("Terminal session is unavailable");
    let mut connected: Option<(PipeStream, BTreeMap<String, String>)> = None;

    for &nap_ms in &naps {
        if nap_ms > 0 {
            thread::sleep(Duration::from_millis(nap_ms));
        }
        let meta = match read_live_meta(dir, name) {
            Ok(Some(m)) => m,
            Ok(None) => {
                last_err = format!("session {name} is not running");
                continue;
            }
            Err(err) => {
                last_err = err.to_string();
                continue;
            }
        };
        let stream = match connect_pipe_client(&meta.pipe_name, Duration::from_secs(2)) {
            Ok(s) => s,
            Err(err) => {
                last_err = err.to_string();
                continue;
            }
        };
        match rpc_get_labels(&stream, Duration::from_secs(2)) {
            Ok(labels) => {
                if labels.keys().any(|k| k.starts_with("canvas.")) || nap_ms == *naps.last().unwrap()
                {
                    connected = Some((stream, labels));
                    break;
                }
            }
            Err(err) => {
                last_err = err.to_string();
            }
        }
    }

    let Some((stream, labels)) = connected else {
        eprintln!("easl-session get: {}", sanitize_diagnostic(&last_err));
        return 2;
    };

    if !verify_owner(&labels, &expect) {
        let _ = io::stdout().write_all(format_refusal("OWNER").as_bytes());
        let _ = io::stdout().flush();
        return REFUSAL_EXIT;
    }

    // Ownership verified on this exact pipe connection: announce `EASL-OWNED` before attaching.
    if io::stdout().write_all(OWNED_MARKER.as_bytes()).is_err() || io::stdout().flush().is_err() {
        return 1;
    }
    attach_loop(stream, rows, cols, Some(expect), false)
}

pub fn run_wrapped(program: OsString, args: Vec<OsString>, after_shell: Option<OsString>) -> i32 {
    // Handle Ctrl+C only in the wrapper; ignoring it with a null handler would also affect children.
    unsafe extern "system" fn keep_wrapper_alive(event: u32) -> i32 {
        i32::from(event == CTRL_C_EVENT)
    }
    // SAFETY: the handler has static lifetime and does not access process state.
    if unsafe { SetConsoleCtrlHandler(Some(keep_wrapper_alive), 1) } == 0 {
        eprintln!(
            "error: could not register console handler: {}",
            io::Error::last_os_error()
        );
        return 1;
    }

    // Rust stdlib's `Command` on Windows applies hardened `.cmd`/`.bat` argument escaping
    // and inherits the ConPTY console directly.
    let status = match Command::new(&program).args(&args).status() {
        Ok(status) => status.code().unwrap_or(0),
        Err(err) => {
            eprintln!("error: failed to run {:?}: {err}", program);
            1
        }
    };
    if let Some(shell) = after_shell {
        return match Command::new(&shell).status() {
            Ok(s) => s.code().unwrap_or(0),
            Err(err) => {
                eprintln!("error: failed to start shell {:?}: {err}", shell);
                1
            }
        };
    }
    status
}

// ---------------------------------------------------------------------------
// Interactive attach client loop
// ---------------------------------------------------------------------------

fn attach_loop(
    stream: PipeStream,
    rows_override: Option<u16>,
    cols_override: Option<u16>,
    expect: Option<ExpectedOwner>,
    allow_detach_key: bool,
) -> i32 {
    let console_guard = match ConsoleModeGuard::enter() {
        Ok(guard) => guard,
        Err(err) => {
            eprintln!("error: could not set console input mode: {err}");
            return 1;
        }
    };
    let console_input = console_guard.as_ref().map(|guard| guard.in_handle as usize);
    let initial_size = match (rows_override, cols_override) {
        (Some(r), Some(c)) => Some((r, c)),
        _ => query_console_size(),
    };
    let (rows, cols) = initial_size.unwrap_or((0, 0));

    let req = AttachRequest {
        protocol_version: PROTOCOL_VERSION,
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
        expect,
    };
    let Ok(frame) = Frame::json(TAG_ATTACH_REQ, &req) else {
        return 1;
    };
    if let Err(err) = stream.write_frame(&frame, None, Some(RPC_TIMEOUT)) {
        eprintln!("error: attach handshake failed: {err}");
        return 1;
    }

    match stream.read_frame(None, Some(RPC_TIMEOUT)) {
        Ok(reply) if reply.tag == TAG_ATTACH_READY => {
            let _ready: Result<AttachReady, _> = reply.decode_json();
        }
        Ok(reply) if reply.tag == TAG_ERROR => {
            let err: ErrorReply = reply.decode_json().unwrap_or(ErrorReply {
                code: "error".into(),
                message: "attach rejected".into(),
            });
            if err.code == "owner_mismatch" {
                let _ = io::stdout().write_all(format_refusal("OWNER").as_bytes());
                let _ = io::stdout().flush();
                return REFUSAL_EXIT;
            }
            eprintln!("error: {}", sanitize_diagnostic(&err.message));
            return 2;
        }
        Ok(_) => {
            eprintln!("error: unexpected attach response");
            return 1;
        }
        Err(err) => {
            eprintln!("error: attach failed: {err}");
            return 1;
        }
    }

    let stop = match WinEvent::new_manual() {
        Ok(ev) => ev,
        Err(_) => return 1,
    };
    let done = Arc::new(AtomicBool::new(false));
    let write_lock = Arc::new(Mutex::new(()));

    // Resize watcher thread when running inside a real console or ConPTY.
    if console_input.is_some() && rows_override.is_none() && cols_override.is_none() {
        let resize_stream = stream.clone();
        let resize_stop = stop.clone();
        let resize_done = done.clone();
        let resize_lock = write_lock.clone();
        let mut last = initial_size;
        thread::spawn(move || {
            while !resize_done.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(50));
                if resize_done.load(Ordering::Relaxed) {
                    break;
                }
                let now = query_console_size();
                if let Some((r, c)) = now
                    && now != last
                {
                    last = now;
                    let frame = Frame::raw(TAG_RESIZE, encode_size_payload(r, c));
                    let _guard = resize_lock.lock().unwrap();
                    if resize_stream
                        .write_frame(&frame, Some(&resize_stop), Some(Duration::from_secs(2)))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        });
    }

    // Stdin reader thread -> sends TAG_INPUT frames to the daemon.
    {
        let in_stream = stream.clone();
        let in_stop = stop.clone();
        let in_done = done.clone();
        let in_lock = write_lock.clone();
        let detach_on_ctrl_backslash = allow_detach_key && console_input.is_some();
        thread::spawn(move || {
            let mut stdin = io::stdin();
            let mut buf = [0u8; 4096];
            let mut wide = [0u16; 1024];
            let mut carry = 0;
            while !in_done.load(Ordering::Relaxed) {
                let input = match console_input {
                    Some(handle) => {
                        // Rust's console stdin drops a trailing Ctrl+Z (DOS EOF).
                        let mut len = 0;
                        // SAFETY: the standard handle stays open and the buffer holds the requested UTF-16 units.
                        let ok = unsafe {
                            ReadConsoleW(
                                handle as HANDLE,
                                wide[carry..].as_mut_ptr().cast(),
                                (wide.len() - carry) as u32,
                                &mut len,
                                null_mut(),
                            )
                        };
                        if ok == 0 {
                            Err(io::Error::last_os_error())
                        } else if len == 0 {
                            continue;
                        } else {
                            let len = carry + len as usize;
                            carry = usize::from(matches!(wide[len - 1], 0xD800..=0xDBFF));
                            let end = len - carry;
                            let bytes = String::from_utf16_lossy(&wide[..end]).into_bytes();
                            if carry != 0 {
                                wide[0] = wide[end];
                            }
                            if bytes.is_empty() {
                                continue;
                            }
                            Ok(bytes)
                        }
                    }
                    None => stdin.read(&mut buf).map(|n| buf[..n].to_vec()),
                };
                match input {
                    Ok(chunk) if chunk.is_empty() || (detach_on_ctrl_backslash && chunk.contains(&0x1c)) => {
                        if !in_done.load(Ordering::Relaxed) {
                            let _guard = in_lock.lock().unwrap();
                            let _ = in_stream.write_frame(
                                &Frame::empty(TAG_DETACH),
                                Some(&in_stop),
                                Some(Duration::from_secs(1)),
                            );
                            in_done.store(true, Ordering::Relaxed);
                            in_stop.signal();
                        }
                        break;
                    }
                    Ok(chunk) => {
                        if in_done.load(Ordering::Relaxed) {
                            break;
                        }
                        let frame = Frame::raw(TAG_INPUT, chunk);
                        let _guard = in_lock.lock().unwrap();
                        if in_stream
                            .write_frame(&frame, Some(&in_stop), Some(Duration::from_secs(5)))
                            .is_err()
                        {
                            in_done.store(true, Ordering::Relaxed);
                            in_stop.signal();
                            break;
                        }
                    }
                    Err(_) => {
                        in_done.store(true, Ordering::Relaxed);
                        in_stop.signal();
                        break;
                    }
                }
            }
        });
    }

    // Main thread reads server frames -> writes terminal output directly to stdout.
    let mut stdout = io::stdout();
    let mut exit_code = 0i32;
    loop {
        match stream.read_frame(Some(&stop), None) {
            Ok(frame) => match frame.tag {
                TAG_OUTPUT => {
                    if stdout.write_all(&frame.payload).is_err() || stdout.flush().is_err() {
                        break;
                    }
                }
                TAG_SESSION_SIZE => {
                    // Forwarded as informational size update; local ConPTY draws at its own size.
                }
                TAG_EXITED => {
                    if let Ok(notice) = frame.decode_json::<ExitedNotice>() {
                        exit_code = notice.exit_code.unwrap_or(0) as i32;
                    }
                    break;
                }
                TAG_ERROR => {
                    if let Ok(err) = frame.decode_json::<ErrorReply>() {
                        eprintln!("error: {}", sanitize_diagnostic(&err.message));
                    }
                    exit_code = 1;
                    break;
                }
                _ => {}
            },
            Err(_) => break,
        }
    }

    done.store(true, Ordering::Relaxed);
    stop.signal();
    // Restore console modes explicitly before exiting; the stdin thread may still be blocked.
    drop(console_guard);
    std::process::exit(exit_code);
}

struct ConsoleModeGuard {
    in_handle: HANDLE,
    orig_in_mode: u32,
    output: Option<(HANDLE, u32, u32)>,
}

impl ConsoleModeGuard {
    fn enter() -> io::Result<Option<Self>> {
        // SAFETY: these APIs check whether the standard handles refer to a console.
        unsafe {
            let in_handle = GetStdHandle(STD_INPUT_HANDLE);
            let mut orig_in_mode = 0;
            if GetConsoleMode(in_handle, &mut orig_in_mode) == 0 {
                return Ok(None);
            }
            if SetConsoleMode(in_handle, ENABLE_VIRTUAL_TERMINAL_INPUT) == 0 {
                return Err(io::Error::last_os_error());
            }

            let out_handle = GetStdHandle(STD_OUTPUT_HANDLE);
            let mut orig_out_mode = 0;
            let output = if GetConsoleMode(out_handle, &mut orig_out_mode) != 0 {
                let orig_out_cp = GetConsoleOutputCP();
                let _ = SetConsoleMode(
                    out_handle,
                    orig_out_mode
                        | ENABLE_PROCESSED_OUTPUT
                        | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                        | DISABLE_NEWLINE_AUTO_RETURN,
                );
                let _ = SetConsoleOutputCP(CP_UTF8);
                Some((out_handle, orig_out_mode, orig_out_cp))
            } else {
                None
            };

            Ok(Some(Self {
                in_handle,
                orig_in_mode,
                output,
            }))
        }
    }
}

impl Drop for ConsoleModeGuard {
    fn drop(&mut self) {
        // SAFETY: restoring previously saved console modes and code page.
        unsafe {
            let _ = SetConsoleMode(self.in_handle, self.orig_in_mode);
            if let Some((handle, mode, cp)) = self.output {
                let _ = SetConsoleMode(handle, mode);
                if cp != 0 {
                    let _ = SetConsoleOutputCP(cp);
                }
            }
        }
    }
}

fn query_console_size() -> Option<(u16, u16)> {
    // SAFETY: queries stdout console window dimensions if stdout is attached to a console/ConPTY.
    unsafe {
        let out_handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if out_handle.is_null() || out_handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = zeroed();
        if GetConsoleScreenBufferInfo(out_handle, &mut info) == 0 {
            return None;
        }
        let rows = (info.srWindow.Bottom - info.srWindow.Top + 1).max(0) as u16;
        let cols = (info.srWindow.Right - info.srWindow.Left + 1).max(0) as u16;
        clamp_size(rows, cols)
    }
}

// ---------------------------------------------------------------------------
// Detached daemon spawner + readiness handshake
// ---------------------------------------------------------------------------

fn spawn_detached_daemon(
    dir: &Path,
    name: &str,
    rows: u16,
    cols: u16,
    shell: Option<&std::ffi::OsStr>,
    after_shell: bool,
    labels: &BTreeMap<String, String>,
    command: &[OsString],
) -> io::Result<u32> {
    let exe = std::env::current_exe()?;
    let session_token = random_hex_128()?;
    let ready_token = random_hex_128()?;
    let pipe_name = format!(r"\\.\pipe\easl-session-{session_token}");
    let ready_pipe = format!(r"\\.\pipe\easl-session-ready-{ready_token}");

    let sd = SecurityDescriptor::owner_only_pipe()?;
    let ready_server = create_pipe_instance(&ready_pipe, true, &sd)?;

    let mut label_str = String::new();
    for (idx, (k, v)) in labels.iter().enumerate() {
        if idx > 0 {
            label_str.push(' ');
        }
        label_str.push_str(k);
        label_str.push('=');
        label_str.push_str(v);
    }

    // Null stdio doesn't stop Rust's CreateProcessW from inheriting other inheritable handles,
    // including the original stdio pipes. Clear their flags in this short-lived create process.
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: stdio handles are borrowed; only valid pipe handles have their flags changed.
        unsafe {
            let handle = GetStdHandle(id);
            if GetFileType(handle) == FILE_TYPE_PIPE
                && SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
    }

    let build_cmd = |flags: u32| {
        let mut cmd = Command::new(&exe);
        cmd.arg("__daemon")
            .arg("--dir")
            .arg(dir)
            .arg("--name")
            .arg(name)
            .arg("--pipe")
            .arg(&pipe_name)
            .arg("--ready-pipe")
            .arg(&ready_pipe)
            .arg("--rows")
            .arg(rows.to_string())
            .arg("--cols")
            .arg(cols.to_string());
        if let Some(sh) = shell {
            cmd.arg("--shell").arg(sh);
        }
        if after_shell {
            cmd.arg("--after-shell");
        }
        if !label_str.is_empty() {
            cmd.arg("--labels").arg(&label_str);
        }
        cmd.arg("--").args(command);
        // The detached daemon does not use the create process's stdio.
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.creation_flags(flags);
        cmd
    };

    // Prefer breaking away from caller's Job Object so the session outlives `easld` and desktop.
    // Fall back without `CREATE_BREAKAWAY_FROM_JOB` only if caller's job forbids breakaway.
    // CREATE_NEW_PROCESS_GROUP would also disable Ctrl+C in descendant ConPTY processes.
    let mut child = match build_cmd(DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB).spawn() {
        Ok(child) => child,
        Err(err) if err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            build_cmd(DETACHED_PROCESS).spawn()?
        }
        Err(err) => return Err(err),
    };

    let stop = WinEvent::new_manual()?;
    // Watch for unexpected early daemon exit so `accept_pipe_client` never waits the full timeout.
    let child_handle = child.as_raw_handle() as usize;
    let stop_on_exit = stop.clone();
    let exit_watched = Arc::new(AtomicBool::new(false));
    let exit_flag = exit_watched.clone();
    thread::spawn(move || {
        // SAFETY: handle stays alive until `child` is dropped after `accept_pipe_client` returns.
        unsafe {
            WaitForSingleObject(child_handle as HANDLE, STARTUP_TIMEOUT.as_millis() as u32);
        }
        if !exit_flag.load(Ordering::Relaxed) {
            stop_on_exit.signal();
        }
    });

    let accepted = accept_pipe_client(ready_server, &stop, Some(STARTUP_TIMEOUT));
    exit_watched.store(true, Ordering::Relaxed);
    let Some((stream, _daemon_pid)) = accepted? else {
        let status = child.try_wait().ok().flatten();
        return Err(io::Error::other(format!(
            "session daemon exited before becoming ready ({status:?})"
        )));
    };

    let frame = stream.read_frame(None, Some(STARTUP_TIMEOUT))?;
    let report: ReadyReport = frame.decode_json()?;
    if !report.ok {
        return Err(io::Error::other(
            report
                .error
                .unwrap_or_else(|| "daemon startup failed".to_owned()),
        ));
    }
    Ok(report.pid)
}

// ---------------------------------------------------------------------------
// Background ConPTY session daemon (`__daemon`)
// ---------------------------------------------------------------------------

struct ClientSink {
    tx: mpsc::SyncSender<Arc<Frame>>,
    stop: WinEvent,
}

struct DaemonCore {
    terminal: TerminalState,
    viewers: ViewerTracker,
    clients: HashMap<u64, ClientSink>,
    exited: Option<Option<u32>>,
}

impl DaemonCore {
    fn process_output(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        let replies = self.terminal.process(chunk);
        if !self.clients.is_empty() {
            broadcast_locked(self, Frame::raw(TAG_OUTPUT, chunk.to_vec()));
        }
        replies
    }

    fn apply_size(&mut self, (rows, cols): (u16, u16)) {
        self.terminal.set_size(rows, cols);
        if !self.clients.is_empty() {
            broadcast_locked(self, Frame::raw(TAG_SESSION_SIZE, encode_size_payload(rows, cols)));
        }
    }
}

struct DaemonContext {
    name: String,
    daemon_pid: u32,
    shell_pid: u32,
    created: u64,
    initial_cwd: String,
    display_cmd: String,
    labels: BTreeMap<String, String>,
    core: Mutex<DaemonCore>,
    pty_master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    pty_writer: Mutex<Box<dyn Write + Send>>,
    job: Mutex<JobObject>,
    shutdown: WinEvent,
    next_client_id: AtomicU64,
}

impl DaemonContext {
    fn status(&self) -> SessionStatus {
        let core = self.core.lock().unwrap();
        let (rows, cols) = core.viewers.current_size();
        let cwd = core
            .terminal
            .osc_cwd()
            .map(str::to_owned)
            .unwrap_or_else(|| self.initial_cwd.clone());
        SessionStatus {
            protocol_version: PROTOCOL_VERSION,
            name: self.name.clone(),
            pid: self.shell_pid,
            daemon_pid: self.daemon_pid,
            clients: core.viewers.client_count(),
            created: self.created,
            cwd,
            cmd: self.display_cmd.clone(),
            labels: self.labels.clone(),
            rows,
            cols,
        }
    }

    fn update_viewers<T>(&self, update: impl FnOnce(&mut DaemonCore) -> T) -> T {
        // Serialize size changes, but never hold the output reader's lock in a ConPTY call.
        let master = self.pty_master.lock().unwrap();
        let mut core = self.core.lock().unwrap();
        let old_size = core.viewers.current_size();
        let result = update(&mut core);
        let (rows, cols) = core.viewers.current_size();
        drop(core);
        if (rows, cols) != old_size
            && let Some(master) = master.as_ref()
        {
            let _ = master.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
        result
    }

    fn close_pty(&self) {
        let master = self.pty_master.lock().unwrap().take();
        // ClosePseudoConsole can block until its final output is drained.
        drop(master);
    }

    fn terminate_session(&self) {
        self.close_pty();
        let job = self.job.lock().unwrap();
        let _ = job.terminate_and_drain(JOB_DRAIN_TIMEOUT);
        self.shutdown.signal();
    }
}

fn broadcast_locked(core: &mut DaemonCore, frame: Frame) {
    let frame = Arc::new(frame);
    core.clients.retain(|_, sink| {
        if sink.tx.try_send(frame.clone()).is_ok() {
            return true;
        }
        // Losing bytes can corrupt the viewer's VT state. Disconnect it so reattach restores it.
        sink.stop.signal();
        false
    });
}

pub fn run_daemon(args: DaemonArgs) -> i32 {
    match run_daemon_inner(args) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("easl-session __daemon error: {err}");
            1
        }
    }
}

fn run_daemon_inner(args: DaemonArgs) -> io::Result<()> {
    let result = start_and_serve_daemon(&args);
    if let Err(ref err) = result {
        let _ = send_ready_report(
            &args.ready_pipe,
            &ReadyReport {
                ok: false,
                pid: 0,
                error: Some(err.to_string()),
            },
        );
    }
    result
}

fn send_ready_report(ready_pipe: &str, report: &ReadyReport) -> io::Result<()> {
    let stream = connect_pipe_client(ready_pipe, Duration::from_secs(5))?;
    let frame = Frame::json(TAG_STATUS_RESP, report)?;
    stream.write_frame(&frame, None, Some(Duration::from_secs(5)))
}

fn start_and_serve_daemon(args: &DaemonArgs) -> io::Result<()> {
    let _dir_hold = ensure_private_dir(&args.dir)?;
    let logs_dir = args.dir.join("logs");
    let _logs_hold = ensure_private_dir(&logs_dir)?;

    let log_path = logs_dir.join(format!("{}.log", args.name));
    let mut log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();

    let meta_path = args.dir.join(&args.name);
    let mut session_lock = SessionLock::acquire_exclusive(&meta_path)?;

    let pipe_sd = SecurityDescriptor::owner_only_pipe()?;
    let first_pipe = create_pipe_instance(&args.pipe_name, true, &pipe_sd)?;

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let path_env = std::env::var_os("PATH");
    let pathext_env = std::env::var_os("PATHEXT");
    let comspec_env = std::env::var_os("COMSPEC");
    let easl_shell_env = std::env::var_os("EASL_SHELL");
    let plan = resolve_launch_plan(
        &args.command,
        &cwd,
        path_env.as_deref(),
        pathext_env.as_deref(),
        comspec_env.as_deref(),
        args.shell
            .as_deref()
            .filter(|shell| !shell.is_empty())
            .or(easl_shell_env.as_deref()),
        args.after_shell,
    );

    let (mut cmd_builder, display_cmd) = match plan {
        LaunchPlan::Direct {
            program,
            args: prog_args,
            display_cmd,
        } => {
            let mut cb = CommandBuilder::new(program);
            cb.args(prog_args);
            (cb, display_cmd)
        }
        LaunchPlan::Wrapped {
            program,
            args: prog_args,
            after_shell,
            display_cmd,
        } => {
            let self_exe = std::env::current_exe()?;
            let mut cb = CommandBuilder::new(self_exe);
            cb.arg("__run-wrapped");
            if let Some(sh) = after_shell {
                cb.arg("--after-shell");
                cb.arg(sh);
            }
            cb.arg("--");
            cb.arg(program);
            cb.args(prog_args);
            (cb, display_cmd)
        }
    };

    cmd_builder.cwd(&cwd);
    if std::env::var_os("TERM").is_none() {
        cmd_builder.env("TERM", "xterm-256color");
    }
    if std::env::var_os("COLORTERM").is_none() {
        cmd_builder.env("COLORTERM", "truecolor");
    }
    cmd_builder.env_remove("ZMX_SESSION");
    cmd_builder.env_remove("ZMX_SESSION_PREFIX");

    let initial_size = clamp_size(args.rows, args.cols).unwrap_or((24, 80));
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: initial_size.0,
            cols: initial_size.1,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|err| io::Error::other(format!("open ConPTY: {err}")))?;

    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|err| io::Error::other(format!("clone ConPTY reader: {err}")))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|err| io::Error::other(format!("take ConPTY writer: {err}")))?;

    let job = JobObject::new_kill_on_close()?;
    let mut child = pair
        .slave
        .spawn_command(cmd_builder)
        .map_err(|err| io::Error::other(format!("spawn session command: {err}")))?;
    let shell_pid = child.process_id().unwrap_or(0);
    if let Some(raw_proc) = child.as_raw_handle() {
        job.assign_process_and_sweep(raw_proc, shell_pid)?;
    }
    // Release the slave side now that the child is running.
    drop(pair.slave);

    let daemon_pid = unsafe { GetCurrentProcessId() };
    let daemon_creation_time = process_creation_time(daemon_pid).unwrap_or(0);
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let meta = SessionMeta {
        version: PROTOCOL_VERSION,
        name: args.name.clone(),
        pipe_name: args.pipe_name.clone(),
        daemon_pid,
        daemon_creation_time,
        shell_pid,
        created,
    };
    session_lock.write_meta(&meta)?;

    if let Some(f) = log_file.as_mut() {
        let _ = writeln!(
            f,
            "started name={} daemon_pid={} shell_pid={} cmd={}",
            args.name, daemon_pid, shell_pid, display_cmd
        );
    }

    let shutdown = WinEvent::new_manual()?;
    let ctx = Arc::new(DaemonContext {
        name: args.name.clone(),
        daemon_pid,
        shell_pid,
        created,
        initial_cwd: cwd.to_string_lossy().into_owned(),
        display_cmd,
        labels: args.labels.clone(),
        core: Mutex::new(DaemonCore {
            terminal: TerminalState::new(initial_size.0, initial_size.1),
            viewers: ViewerTracker::new(initial_size),
            clients: HashMap::new(),
            exited: None,
        }),
        pty_master: Mutex::new(Some(pair.master)),
        pty_writer: Mutex::new(writer),
        job: Mutex::new(job),
        shutdown: shutdown.clone(),
        next_client_id: AtomicU64::new(1),
    });

    // ConPTY input can block; even terminal query replies must not block the output reader.
    let (reply_tx, reply_rx) = mpsc::sync_channel::<Vec<Vec<u8>>>(32);
    {
        let reply_ctx = ctx.clone();
        thread::spawn(move || {
            while let Ok(batch) = reply_rx.recv() {
                let mut writer = reply_ctx.pty_writer.lock().unwrap();
                if batch.iter().try_for_each(|reply| writer.write_all(reply)).is_err() {
                    break;
                }
            }
        });
    }

    // PTY reader thread: updates vt100 state, queues headless query replies and broadcasts output.
    {
        let pty_ctx = ctx.clone();
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let replies = pty_ctx.core.lock().unwrap().process_output(&buf[..n]);
                        if !replies.is_empty() {
                            // Bound replies even if the application floods queries without reading input.
                            let _ = reply_tx.try_send(replies);
                        }
                    }
                }
            }
        });
    }

    // Child exit waiter thread: notifies viewers and shuts down daemon once the primary shell ends.
    {
        let exit_ctx = ctx.clone();
        thread::spawn(move || {
            let code = child.wait().ok().map(|s| s.exit_code());
            {
                let mut core = exit_ctx.core.lock().unwrap();
                core.exited = Some(code);
                if let Ok(frame) = Frame::json(TAG_EXITED, &ExitedNotice { exit_code: code }) {
                    broadcast_locked(&mut core, frame);
                }
            }
            exit_ctx.close_pty();
            // Give clients a brief moment to read the Exited frame before terminating remaining job children.
            thread::sleep(Duration::from_millis(50));
            let job = exit_ctx.job.lock().unwrap();
            let _ = job.terminate_and_drain(JOB_DRAIN_TIMEOUT);
            exit_ctx.shutdown.signal();
        });
    }

    // Session is now live (pipe listening, ConPTY spawned, metadata written): signal `create`.
    let _ = send_ready_report(
        &args.ready_pipe,
        &ReadyReport {
            ok: true,
            pid: shell_pid,
            error: None,
        },
    );

    // Accept loop on the owner-only named pipe.
    let mut pending_pipe = Some(first_pipe);
    loop {
        let pipe = match pending_pipe.take() {
            Some(p) => p,
            None => create_pipe_instance(&args.pipe_name, false, &pipe_sd)?,
        };
        match accept_pipe_client(pipe, &shutdown, None) {
            Ok(Some((stream, _client_pid))) => {
                // Immediately prepare next instance so concurrent callers never hit ERROR_FILE_NOT_FOUND.
                pending_pipe = create_pipe_instance(&args.pipe_name, false, &pipe_sd).ok();
                let client_ctx = ctx.clone();
                thread::spawn(move || handle_client(client_ctx, stream));
            }
            Ok(None) => break, // Shutdown signaled.
            Err(err) => {
                if let Some(f) = log_file.as_mut() {
                    let _ = writeln!(f, "accept error: {err}");
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    // Clean up session metadata while we still hold the exclusive lock, then drop lock & exit.
    let _ = fs::remove_file(&meta_path);
    drop(session_lock);
    Ok(())
}

fn handle_client(ctx: Arc<DaemonContext>, stream: PipeStream) {
    loop {
        let frame = match stream.read_frame(Some(&ctx.shutdown), Some(Duration::from_secs(30))) {
            Ok(f) => f,
            Err(_) => break,
        };
        match frame.tag {
            TAG_STATUS_REQ => {
                let status = ctx.status();
                if let Ok(reply) = Frame::json(TAG_STATUS_RESP, &status) {
                    let _ = stream.write_frame(&reply, Some(&ctx.shutdown), Some(RPC_TIMEOUT));
                }
            }
            TAG_GET_LABELS_REQ => {
                let reply = LabelsReply {
                    protocol_version: PROTOCOL_VERSION,
                    labels: ctx.labels.clone(),
                };
                if let Ok(frame) = Frame::json(TAG_LABELS_RESP, &reply) {
                    let _ = stream.write_frame(&frame, Some(&ctx.shutdown), Some(RPC_TIMEOUT));
                }
            }
            TAG_KILL_REQ => {
                let _req: Result<KillRequest, _> = frame.decode_json();
                ctx.terminate_session();
                if let Ok(reply) = Frame::json(TAG_KILLED_RESP, &KilledReply { ok: true }) {
                    let _ = stream.write_frame(&reply, None, Some(Duration::from_secs(2)));
                }
                break;
            }
            TAG_ATTACH_REQ => {
                handle_attach_session(&ctx, &stream, frame);
                break;
            }
            _ => {
                if let Ok(err) = Frame::json(
                    TAG_ERROR,
                    &ErrorReply {
                        code: "invalid_request".into(),
                        message: format!("unknown frame tag 0x{:02x}", frame.tag),
                    },
                ) {
                    let _ = stream.write_frame(&err, Some(&ctx.shutdown), Some(RPC_TIMEOUT));
                }
                break;
            }
        }
    }
    stream.disconnect_server();
}

fn handle_attach_session(ctx: &Arc<DaemonContext>, stream: &PipeStream, req_frame: Frame) {
    let req: AttachRequest = match req_frame.decode_json() {
        Ok(r) => r,
        Err(err) => {
            if let Ok(reply) = Frame::json(
                TAG_ERROR,
                &ErrorReply {
                    code: "invalid_params".into(),
                    message: err.to_string(),
                },
            ) {
                let _ = stream.write_frame(&reply, Some(&ctx.shutdown), Some(RPC_TIMEOUT));
            }
            return;
        }
    };

    if let Some(expect) = &req.expect
        && !verify_owner(&ctx.labels, expect)
    {
        if let Ok(reply) = Frame::json(
            TAG_ERROR,
            &ErrorReply {
                code: "owner_mismatch".into(),
                message: "session owner labels do not match".into(),
            },
        ) {
            let _ = stream.write_frame(&reply, Some(&ctx.shutdown), Some(RPC_TIMEOUT));
        }
        return;
    }

    let Ok(client_stop) = WinEvent::new_manual() else {
        return;
    };
    let client_id = ctx.next_client_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::sync_channel(CLIENT_CHANNEL_CAP);

    let (ready, restore, already_exited) = ctx.update_viewers(|core| {
        let client_size = clamp_size(req.rows, req.cols);
        if let Some(new_size) = core.viewers.attach(client_id, client_size) {
            core.apply_size(new_size);
        }
        let restore = core.terminal.restore_sequence();
        let (rows, cols) = core.viewers.current_size();
        let exited = core.exited;
        core.clients.insert(
            client_id,
            ClientSink { tx, stop: client_stop.clone() },
        );
        (
            AttachReady {
                protocol_version: PROTOCOL_VERSION,
                rows,
                cols,
            },
            restore,
            exited,
        )
    });

    let Ok(ready_frame) = Frame::json(TAG_ATTACH_READY, &ready) else {
        detach_client(ctx, client_id);
        return;
    };
    if stream
        .write_frame(&ready_frame, Some(&client_stop), Some(RPC_TIMEOUT))
        .is_err()
    {
        detach_client(ctx, client_id);
        return;
    }
    if stream
        .write_frame(&Frame::raw(TAG_OUTPUT, restore), Some(&client_stop), Some(RPC_TIMEOUT))
        .is_err()
    {
        detach_client(ctx, client_id);
        return;
    }
    if let Some(code) = already_exited {
        if let Ok(frame) = Frame::json(TAG_EXITED, &ExitedNotice { exit_code: code }) {
            let _ = stream.write_frame(&frame, None, Some(Duration::from_secs(2)));
        }
        detach_client(ctx, client_id);
        return;
    }

    // Outbound writer thread: drains per-client output channel onto the overlapped pipe.
    let writer_ctx = ctx.clone();
    let writer_stream = stream.clone();
    let writer_stop = client_stop.clone();
    let writer_handle = thread::spawn(move || {
        while let Ok(frame) = rx.recv() {
            if writer_stop.is_signaled()
                || writer_stream
                    .write_frame(&frame, Some(&writer_stop), Some(Duration::from_secs(10)))
                    .is_err()
            {
                break;
            }
        }
        writer_stop.signal();
        drop(rx);
        // Disconnect even if the inbound thread is currently blocked in ConPTY input.
        writer_stream.disconnect_server();
        detach_client(&writer_ctx, client_id);
    });

    // Inbound reader loop: handles client Input, Resize, ClaimSize, and Detach frames.
    while !client_stop.is_signaled() {
        match stream.read_frame(Some(&client_stop), None) {
            Ok(frame) => match frame.tag {
                TAG_INPUT => {
                    let mut writer = ctx.pty_writer.lock().unwrap();
                    if client_stop.is_signaled() {
                        break;
                    }
                    ctx.update_viewers(|core| {
                        if let Some(new_size) = core.viewers.input(client_id, &frame.payload) {
                            core.apply_size(new_size);
                        }
                    });
                    if writer.write_all(&frame.payload).is_err() {
                        break;
                    }
                }
                TAG_RESIZE => {
                    if let Some(size) = decode_size_payload(&frame.payload) {
                        ctx.update_viewers(|core| {
                            if let Some(new_size) = core.viewers.resize(client_id, size) {
                                core.apply_size(new_size);
                            }
                        });
                    }
                }
                TAG_CLAIM_SIZE => {
                    let size = decode_size_payload(&frame.payload);
                    ctx.update_viewers(|core| {
                        if let Some(new_size) = core.viewers.claim(client_id, size) {
                            core.apply_size(new_size);
                        }
                    });
                }
                TAG_DETACH => break,
                _ => {}
            },
            Err(_) => break,
        }
    }

    client_stop.signal();
    detach_client(ctx, client_id);
    let _ = writer_handle.join();
}

fn detach_client(ctx: &DaemonContext, client_id: u64) {
    ctx.update_viewers(|core| {
        core.clients.remove(&client_id);
        if let Some(new_size) = core.viewers.detach(client_id) {
            core.apply_size(new_size);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lagged_viewer_disconnects_without_losing_the_latest_screen() {
        let mut core = DaemonCore {
            terminal: TerminalState::new(24, 80),
            viewers: ViewerTracker::new((24, 80)),
            clients: HashMap::new(),
            exited: None,
        };
        let (slow_tx, slow_rx) = mpsc::sync_channel(1);
        let (fast_tx, fast_rx) = mpsc::sync_channel(1);
        let slow_stop = WinEvent::new_manual().unwrap();
        let fast_stop = WinEvent::new_manual().unwrap();
        core.clients.insert(1, ClientSink { tx: slow_tx, stop: slow_stop.clone() });
        core.clients.insert(2, ClientSink { tx: fast_tx, stop: fast_stop.clone() });

        core.process_output(b"first");
        assert_eq!(fast_rx.try_recv().unwrap().payload, b"first");
        core.process_output(b"\r\nlatest");

        assert_eq!(slow_rx.try_recv().unwrap().payload, b"first");
        assert!(slow_stop.is_signaled(), "the lagged pipe must stop instead of dropping bytes");
        assert!(!fast_stop.is_signaled(), "other viewers should stay attached");
        assert_eq!(fast_rx.try_recv().unwrap().payload, b"\r\nlatest");
        let restore = core.terminal.restore_sequence();
        assert!(restore.starts_with(crate::screen::ATTACH_CLEAR));
        assert!(restore.windows(b"latest".len()).any(|bytes| bytes == b"latest"));
    }
}

// ---------------------------------------------------------------------------
// Session metadata file locking & stale detection
// ---------------------------------------------------------------------------

struct SessionLock {
    file: fs::File,
}

impl SessionLock {
    fn acquire_exclusive(path: &Path) -> io::Result<Self> {
        let sd = SecurityDescriptor::private_directory()?;
        let sa = sd.security_attributes();
        let wide = to_wide_nul(path.as_os_str());
        // Retry briefly if an exiting daemon just marked the previous metadata file delete-pending.
        let mut raw = INVALID_HANDLE_VALUE;
        for attempt in 0..6 {
            // SAFETY: open/create session file without following reparse points; share read+delete so
            // readers can inspect JSON metadata at offset 0 while we hold the lock at `LOCK_OFFSET`.
            raw = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_DELETE,
                    &sa,
                    OPEN_ALWAYS,
                    FILE_FLAG_OPEN_REPARSE_POINT,
                    null_mut(),
                )
            };
            if raw != INVALID_HANDLE_VALUE {
                break;
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) && attempt < 5 {
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            return Err(err);
        }
        // SAFETY: `CreateFileW` returned a valid owned handle.
        let owned = unsafe { OwnedHandle::from_raw_handle(raw) };
        verify_private_file_handle(owned.as_raw_handle())?;
        lock_byte_nonblocking(owned.as_raw_handle())?;
        let file = fs::File::from(owned);
        Ok(Self { file })
    }

    fn write_meta(&mut self, meta: &SessionMeta) -> io::Result<()> {
        let data = serde_json::to_vec(meta)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&data)?;
        self.file.flush()?;
        // SAFETY: truncates file to current write position (leaving LOCK_OFFSET past EOF).
        if unsafe { SetEndOfFile(self.file.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn lock_byte_nonblocking(handle: HANDLE) -> io::Result<()> {
    let mut overlapped: OVERLAPPED = unsafe { zeroed() };
    overlapped.Anonymous.Anonymous.Offset = LOCK_OFFSET as u32;
    overlapped.Anonymous.Anonymous.OffsetHigh = (LOCK_OFFSET >> 32) as u32;
    // SAFETY: locks 1 byte at LOCK_OFFSET exclusively without blocking.
    if unsafe {
        LockFileEx(
            handle,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn unlock_byte(handle: HANDLE) {
    let mut overlapped: OVERLAPPED = unsafe { zeroed() };
    overlapped.Anonymous.Anonymous.Offset = LOCK_OFFSET as u32;
    overlapped.Anonymous.Anonymous.OffsetHigh = (LOCK_OFFSET >> 32) as u32;
    // SAFETY: unlocks the 1-byte lock at LOCK_OFFSET.
    unsafe {
        let _ = UnlockFileEx(handle, 0, 1, 0, &mut overlapped);
    }
}

enum ProbeResult {
    Live(SessionStatus),
    Unreachable,
    CleanedStale,
    Missing,
}

fn probe_session(dir: &Path, name: &str, timeout: Duration) -> ProbeResult {
    let path = dir.join(name);
    if is_stale_and_clean(&path) {
        return ProbeResult::CleanedStale;
    }
    let meta = match read_meta_file(&path) {
        Ok(Some(m)) => m,
        Ok(None) => return ProbeResult::Missing,
        Err(_) => return ProbeResult::Unreachable,
    };
    let stream = match connect_pipe_client(&meta.pipe_name, timeout) {
        Ok(s) => s,
        Err(_) => {
            if is_stale_and_clean(&path) {
                return ProbeResult::CleanedStale;
            }
            return ProbeResult::Unreachable;
        }
    };
    match rpc_status(&stream, timeout) {
        Ok(status) => ProbeResult::Live(status),
        Err(_) => {
            if is_stale_and_clean(&path) {
                ProbeResult::CleanedStale
            } else {
                ProbeResult::Unreachable
            }
        }
    }
}

/// Tests whether `<ZMX_DIR>/<NAME>` exists without a live daemon holding `LOCK_OFFSET`.
/// If unlocked, the daemon is guaranteed dead: removes the stale file and returns `true`.
fn is_stale_and_clean(path: &Path) -> bool {
    let wide = to_wide_nul(path.as_os_str());
    // SAFETY: open existing file without following reparse points.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return false;
    }
    // SAFETY: `raw` is a valid owned handle.
    let owned = unsafe { OwnedHandle::from_raw_handle(raw) };
    if verify_private_file_handle(owned.as_raw_handle()).is_err() {
        return false;
    }
    match lock_byte_nonblocking(owned.as_raw_handle()) {
        Ok(()) => {
            unlock_byte(owned.as_raw_handle());
            drop(owned);
            let _ = fs::remove_file(path);
            true
        }
        Err(err) if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) => false,
        Err(_) => false,
    }
}

fn read_live_meta(dir: &Path, name: &str) -> io::Result<Option<SessionMeta>> {
    let path = dir.join(name);
    if is_stale_and_clean(&path) {
        return Ok(None);
    }
    read_meta_file(&path)
}

fn read_meta_file(path: &Path) -> io::Result<Option<SessionMeta>> {
    let wide = to_wide_nul(path.as_os_str());
    // SAFETY: read-only non-reparse open sharing read/write/delete so it coexists with daemon lock.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(err);
    }
    // SAFETY: `raw` is a valid owned handle.
    let owned = unsafe { OwnedHandle::from_raw_handle(raw) };
    verify_private_file_handle(owned.as_raw_handle())?;
    let mut file = fs::File::from(owned);
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    if buf.is_empty() {
        return Ok(None);
    }
    let meta: SessionMeta = serde_json::from_slice(&buf)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    Ok(Some(meta))
}

// ---------------------------------------------------------------------------
// RPC helpers & fallback forced termination
// ---------------------------------------------------------------------------

fn rpc_status(stream: &PipeStream, timeout: Duration) -> io::Result<SessionStatus> {
    stream.write_frame(&Frame::empty(TAG_STATUS_REQ), None, Some(timeout))?;
    let reply = stream.read_frame(None, Some(timeout))?;
    if reply.tag != TAG_STATUS_RESP {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected status response tag 0x{:02x}", reply.tag),
        ));
    }
    reply.decode_json()
}

fn rpc_get_labels(
    stream: &PipeStream,
    timeout: Duration,
) -> io::Result<BTreeMap<String, String>> {
    stream.write_frame(&Frame::empty(TAG_GET_LABELS_REQ), None, Some(timeout))?;
    let reply = stream.read_frame(None, Some(timeout))?;
    if reply.tag != TAG_LABELS_RESP {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected labels response tag 0x{:02x}", reply.tag),
        ));
    }
    let parsed: LabelsReply = reply.decode_json()?;
    Ok(parsed.labels)
}

fn rpc_kill(stream: &PipeStream, force: bool, timeout: Duration) -> io::Result<()> {
    let req = Frame::json(TAG_KILL_REQ, &KillRequest { force })?;
    stream.write_frame(&req, None, Some(timeout))?;
    let reply = stream.read_frame(None, Some(timeout))?;
    if reply.tag != TAG_KILLED_RESP {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected kill response tag 0x{:02x}", reply.tag),
        ));
    }
    let parsed: KilledReply = reply.decode_json()?;
    if parsed.ok {
        Ok(())
    } else {
        Err(io::Error::other("daemon reported kill failure"))
    }
}

fn force_terminate_daemon(meta: &SessionMeta) -> io::Result<()> {
    if meta.daemon_pid == 0 {
        return Err(io::Error::other("missing daemon PID in metadata"));
    }
    verify_pid_same_user(meta.daemon_pid)?;
    if meta.daemon_creation_time != 0 {
        let actual_created = process_creation_time(meta.daemon_pid)?;
        if actual_created != meta.daemon_creation_time {
            return Err(io::Error::other(
                "daemon PID was reused by another process; refusing to terminate",
            ));
        }
    }
    // SAFETY: verified same user and matching creation timestamp.
    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, meta.daemon_pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `handle` is owned.
    let proc = unsafe { OwnedHandle::from_raw_handle(handle) };
    // SAFETY: terminating verified daemon process closes its KILL_ON_JOB_CLOSE job.
    if unsafe { TerminateProcess(proc.as_raw_handle(), 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Job Object for deterministic process-tree termination
// ---------------------------------------------------------------------------

struct JobObject {
    handle: OwnedHandle,
}

impl JobObject {
    fn new_kill_on_close() -> io::Result<Self> {
        // SAFETY: unnamed job object with default security and non-inheritable handle.
        let raw = unsafe { CreateJobObjectW(null(), null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateJobObjectW` returned a valid owned handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` matches `JobObjectExtendedLimitInformation`.
        if unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { handle })
    }

    fn assign_process_and_sweep(&self, proc_handle: HANDLE, root_pid: u32) -> io::Result<()> {
        // SAFETY: both handles are valid.
        if unsafe { AssignProcessToJobObject(self.handle.as_raw_handle(), proc_handle) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if root_pid == 0 {
            return Ok(());
        }
        // Sweep any immediate descendants that may have spawned between CreateProcessW and assign.
        for pid in descendant_pids(root_pid) {
            // SAFETY: best-effort assign of immediate descendants.
            let h = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
            if !h.is_null() {
                let owned = unsafe { OwnedHandle::from_raw_handle(h) };
                unsafe {
                    let _ = AssignProcessToJobObject(
                        self.handle.as_raw_handle(),
                        owned.as_raw_handle(),
                    );
                }
            }
        }
        Ok(())
    }

    fn terminate_and_drain(&self, timeout: Duration) -> io::Result<()> {
        // SAFETY: terminates all processes currently in the job.
        if unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.is_empty()? {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn is_empty(&self) -> io::Result<bool> {
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { zeroed() };
        // SAFETY: buffer matches `JobObjectBasicAccountingInformation`.
        if unsafe {
            QueryInformationJobObject(
                self.handle.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.ActiveProcesses == 0)
    }
}

fn descendant_pids(root_pid: u32) -> Vec<u32> {
    // SAFETY: snapshot all running processes to find immediate children of `root_pid`.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let snap = unsafe { OwnedHandle::from_raw_handle(snap) };
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    if unsafe { Process32FirstW(snap.as_raw_handle(), &mut entry) } != 0 {
        loop {
            children
                .entry(entry.th32ParentProcessID)
                .or_default()
                .push(entry.th32ProcessID);
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            if unsafe { Process32NextW(snap.as_raw_handle(), &mut entry) } == 0 {
                break;
            }
        }
    }
    let mut result = Vec::new();
    let mut stack = vec![root_pid];
    while let Some(parent) = stack.pop() {
        if let Some(kids) = children.get(&parent) {
            for &kid in kids {
                if kid != root_pid && !result.contains(&kid) {
                    result.push(kid);
                    stack.push(kid);
                }
            }
        }
    }
    result
}
