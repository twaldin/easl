//! Starts the browser on Windows, which has no descriptors 3 and 4: Chromium takes the two handles
//! of its pipe from `--remote-debugging-io-pipes`. The browser and its children are in a job that
//! ends them with this app. A command shell outside that job removes the private directory once
//! the app closes its stdin, by intent or by ending however it does.

use super::{CLOSE, FLAGS, PRIVATE_FLAGS};
use easl_desktop::JobProcess;
use smol::{Timer, Unblock};
use std::{
    env,
    ffi::OsString,
    fs, io,
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// The directory to remove, which the script has from its environment: no path is part of it.
const DIRECTORY: &str = "EASL_WEB_DIR";
/// Waits for the end of stdin, then tries for some 20 s: the browser's files stay open until its
/// processes are gone.
const GUARD: &str = r#"/d /s /v:off /c "set /p _= & for /l %i in (1,1,20) do @if exist "%EASL_WEB_DIR%\" (rd /s /q "%EASL_WEB_DIR%" & if exist "%EASL_WEB_DIR%\" ping -n 2 127.0.0.1)""#;

/// Windows keeps no lasting profile yet.
pub(super) enum Profile {}

impl Profile {
    pub(super) fn open(_: &Path, _: &Path) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn clear(_: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

pub(super) struct Process {
    browser: JobProcess,
    input: Option<io::PipeWriter>,
    output: Option<io::PipeReader>,
    guard: Child,
}

pub(super) fn spawn(browser: &Path, scale: f32, _: Option<Profile>) -> io::Result<(Process, PathBuf)> {
    let dir = env::temp_dir().join(crate::viewer::composer::submission_id().replace("sub_", "easl-web-"));
    fs::create_dir(&dir)?;
    // A guard that started removes the directory when it is dropped with an error.
    let guard = guard(&dir).inspect_err(|_| drop(fs::remove_dir(&dir)))?;
    let (commands, input) = io::pipe()?;
    let (output, replies) = io::pipe()?;
    let browser = JobProcess::spawn(browser, &arguments(scale, &dir, &commands, &replies), [commands.into(), replies.into()])?;
    Ok((Process { browser, input: Some(input), output: Some(output), guard }, dir))
}

fn arguments(scale: f32, dir: &Path, commands: &io::PipeReader, replies: &io::PipeWriter) -> Vec<OsString> {
    let mut profile = OsString::from("--user-data-dir=");
    profile.push(dir.join("profile"));
    // The one that the browser reads, then the one that it writes.
    let pipes = format!("--remote-debugging-io-pipes={},{}", commands.as_raw_handle() as u32, replies.as_raw_handle() as u32);
    FLAGS.iter().chain(PRIVATE_FLAGS).copied()
        // Started by an administrator, Chrome else starts itself again without our pipe.
        .chain(["--do-not-de-elevate", &pipes, &format!("--force-device-scale-factor={scale}")])
        .map(OsString::from)
        .chain([profile])
        .collect()
}

fn guard(dir: &Path) -> io::Result<Child> {
    let system = env::var_os("SystemRoot").map(PathBuf::from).filter(|root| root.is_absolute())
        .ok_or(io::ErrorKind::NotFound)?
        .join("System32");
    Command::new(system.join("cmd.exe"))
        .raw_arg(GUARD)
        .env(DIRECTORY, dir)
        // `ping` is looked for here first.
        .current_dir(&system)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
}

impl Process {
    pub(super) fn stdin(&mut self) -> io::Result<Unblock<io::PipeWriter>> {
        Ok(Unblock::new(self.input.take().expect("taken once")))
    }

    pub(super) fn stdout(&mut self) -> io::Result<Unblock<io::PipeReader>> {
        Ok(Unblock::new(self.output.take().expect("taken once")))
    }

    /// Waits for the browser, which was asked to end, kills what is left of it, and waits for its
    /// directory to go.
    pub(super) async fn finish(mut self) {
        super::within(CLOSE, async {
            while !self.browser.exited() {
                Timer::after(Duration::from_millis(10)).await;
            }
        })
        .await;
        if let Err(error) = self.browser.kill().await {
            eprintln!("stop browser: {error}");
        }
        drop(self.guard.stdin.take());
        let _ = smol::unblock(move || self.guard.wait()).await;
    }
}
