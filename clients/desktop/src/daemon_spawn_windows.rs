use easl_desktop::{Link, Relay, api_call};
use smol::{Timer, future, process::Child};
use std::{
    env,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

fn sibling(name: &str) -> Result<PathBuf, String> {
    env::current_exe()
        .map(|viewer| viewer.with_file_name(name))
        .map_err(|err| format!("Can't locate {name} next to easl-desktop: {err}."))
}

pub(crate) fn session_binary() -> Result<PathBuf, String> {
    sibling("easl-session.exe")
}

fn daemon_binary() -> Result<PathBuf, String> {
    let Some(bin) = env::var_os("EASL_DAEMON_BIN").map(PathBuf::from) else {
        return sibling("easld.exe");
    };
    if !bin.is_absolute() {
        return Err("Set EASL_DAEMON_BIN to the absolute path of easld.exe.".into());
    }
    Ok(bin)
}

pub(crate) fn link(socket: &Path) -> Result<Link, String> {
    Relay::local(&daemon_binary()?, socket).map(Link::Relay)
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Installed {
    pub(crate) easld: bool,
    session: bool,
}

impl Installed {
    pub(crate) fn here() -> Self {
        Self {
            easld: daemon_binary().is_ok_and(|path| path.is_file()),
            session: session_binary().is_ok_and(|path| path.is_file()),
        }
    }

    pub(crate) fn needs(self) -> Option<&'static str> {
        match (self.easld, self.session) {
            (true, true) => None,
            (true, false) => Some("easl-session.exe is not installed"),
            (false, true) => Some("easld.exe is not installed"),
            (false, false) => Some("easld.exe and easl-session.exe are not installed"),
        }
    }
}

pub(super) fn command() -> Result<Command, String> {
    let mut command = Command::new(daemon_binary()?);
    command
        .creation_flags(CREATE_NO_WINDOW)
        .arg("--zmx")
        .arg(session_binary()?)
        .arg("--stop-on-eof");
    Ok(command)
}

pub(crate) fn ready(socket: &Path, timeout: Duration) -> bool {
    // The filesystem entry can survive a daemon that failed to start or shut down. Only a
    // reply through the native relay proves that the private socket serves the board API.
    if timeout.is_zero() || socket.symlink_metadata().is_err() {
        return false;
    }
    let Ok(link) = link(socket) else { return false };
    smol::block_on(future::or(async {
        api_call(&link, "system.ping", serde_json::json!({})).await
            .is_ok_and(|reply| reply["app"] == "easl")
    }, async {
        Timer::after(timeout).await;
        false
    }))
}

pub(super) fn terminate(mut child: Child) {
    // The daemon drains in-flight requests and saves boards after EOF. It does not own the
    // lifetime of the detached terminal leaves, so never put it in a relay's kill-on-close job.
    drop(child.stdin.take());
    smol::block_on(async {
        let exited = future::or(async { Some(child.status().await) }, async {
            Timer::after(Duration::from_secs(3)).await;
            None
        }).await;
        if let Some(status) = exited {
            if let Err(err) = status {
                eprintln!("Can't wait for local easld: {err}");
            }
            return;
        }
        eprintln!("Local easld did not stop after its stdin closed; forcing it to stop.");
        if let Err(err) = child.kill() {
            eprintln!("Can't stop local easld: {err}");
            return;
        }
        future::or(async {
            let _ = child.status().await;
        }, async {
            Timer::after(Duration::from_millis(250)).await;
        }).await;
    });
}
