use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

const CUA: &str = "/Applications/CuaDriver.app/Contents/MacOS/cua-driver";

#[derive(Clone)]
pub struct Capture {
    output: PathBuf,
    session: String,
    used_cua: Arc<AtomicBool>,
}

impl Capture {
    pub fn new(output: PathBuf) -> Self {
        Self {
            output,
            session: format!("EaslMacSandboxScene-{}", std::process::id()),
            used_cua: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn identify(&self, window: u32, scale: f32) -> Result<()> {
        let pid = std::process::id();
        writeln!(
            File::create_new(self.output.join("own-window.json"))?,
            "{}",
            json!({"pid": pid, "window_id": window, "session": self.session, "scale_factor": scale}),
        )?;
        eprintln!("GPUI_WINDOW pid={pid} window_id={window} session={} scale_factor={scale} active=false key=false", self.session);
        Ok(())
    }

    pub fn capture(&self, stage: &str, window: u32) -> Result<Option<(String, String)>> {
        let pid = std::process::id();
        let path = self.output.join(format!("{stage}.png"));
        ensure!(!path.exists(), "capture path already exists: {}", path.display());
        let mut report = Command::new("/usr/sbin/screencapture");
        report
            .args(["-x", "-o", "-t", "png", "-l", &window.to_string()])
            .arg(&path)
            .stderr(File::create_new(self.output.join(format!("{stage}.screencapture.stderr")))?)
            .stdout(Stdio::null());
        match run(&mut report, "screencapture").and_then(|status| {
            ensure!(status.success(), "screencapture exit={status}");
            png_dimensions(&path)
        }) {
            Ok((w, h)) => {
                eprintln!("CAPTURE stage={stage} method=screencapture pid={pid} window_id={window} width={w} height={h}");
                return Ok(None);
            }
            Err(error) => eprintln!("CAPTURE_FALLBACK stage={stage} pid={pid} window_id={window} {error:#}"),
        }
        if path.exists() {
            let rejected = self.output.join(format!("{stage}.screencapture-rejected.png"));
            ensure!(!rejected.exists(), "rejected capture path already exists");
            fs::rename(&path, rejected)?;
        }
        let receipt = self.output.join(format!("{stage}.capture.json"));
        let mut report = Command::new(CUA);
        report
            .args(["call", "get_window_state", &json!({
                "pid": pid,
                "window_id": window,
                "session": self.session,
                "include_accessibility_tree": false,
                "max_image_dimension": 0,
                "screenshot_out_file": path,
            }).to_string()])
            .stdout(File::create_new(&receipt)?)
            .stderr(File::create_new(self.output.join(format!("{stage}.capture.stderr")))?);
        self.used_cua.store(true, Ordering::Relaxed);
        let status = run(&mut report, "CuaDriver get_window_state")?;
        ensure!(status.success(), "CuaDriver capture stage={stage} exit={status}");
        let response: Value = serde_json::from_reader(File::open(&receipt)?)?;
        let response = response.get("structuredContent").unwrap_or(&response);
        ensure!(response["pid"].as_u64() == Some(pid.into()) && response["window_id"].as_u64() == Some(window.into()),
            "CuaDriver capture returned a different window: {}", receipt.display());
        if let Some(session) = response.get("session") {
            ensure!(session.as_str() == Some(self.session.as_str()), "CuaDriver capture used another session");
        }
        ensure!(response["screenshot_frame_valid"].as_bool() == Some(true), "CuaDriver rejected screenshot pixels");
        let id = |key: &str| response[key].as_str().filter(|id| !id.is_empty()).map(str::to_owned)
            .with_context(|| format!("CuaDriver capture missing {key}"));
        let (capture, snapshot) = (id("capture_id")?, id("snapshot_id")?);
        let (w, h) = png_dimensions(&path)?;
        eprintln!("CAPTURE stage={stage} method=cua_driver pid={pid} window_id={window} session={} capture_id={capture} snapshot_id={snapshot} width={w} height={h}", self.session);
        Ok(Some((capture, snapshot)))
    }

    pub fn end_session(&self) -> Result<()> {
        if !self.used_cua.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut cmd = Command::new(CUA);
        cmd
            .args(["call", "end_session", &json!({"session": self.session}).to_string()])
            .stdout(File::create_new(self.output.join("cua-end-session.json"))?)
            .stderr(File::create_new(self.output.join("cua-end-session.stderr"))?);
        let status = run(&mut cmd, "CuaDriver end_session")?;
        eprintln!("CUA_END_SESSION session={} status={status}", self.session);
        ensure!(status.success(), "CuaDriver end_session failed: {status}");
        Ok(())
    }
}

fn run(cmd: &mut Command, label: &str) -> Result<ExitStatus> {
    let mut child = cmd.stdin(Stdio::null()).spawn().with_context(|| format!("launch {label}"))?;
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait()?;
            anyhow::bail!("{label} timed out");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn png_dimensions(path: &Path) -> Result<(u32, u32)> {
    let size = image::ImageReader::with_format(std::io::BufReader::new(File::open(path)?), image::ImageFormat::Png)
        .into_dimensions()?;
    ensure!(size.0 > 0 && size.1 > 0, "empty screenshot: {}", path.display());
    Ok(size)
}
