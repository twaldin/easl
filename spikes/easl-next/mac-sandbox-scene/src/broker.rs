use std::{
    io::{self, ErrorKind, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};

pub const WIDTH: u32 = 480;
pub const HEIGHT: u32 = 280;
const BYTES: usize = (WIDTH * HEIGHT * 4) as usize;

#[derive(Clone, Copy)]
pub enum Input {
    Click(i32, i32),
    Key(u8),
    Wheel(i32, i32, i32),
    Quit,
}

#[derive(Clone, Copy, Debug)]
pub struct Stamp {
    pub serial: u64,
    pub tag: u32,
    pub dot_x: Option<u32>,
}

pub struct Frame(pub Stamp, pub Vec<u8>);

#[derive(Default)]
pub struct Feed {
    pub latest: Option<Frame>,
    pub ended: bool,
}

pub struct Broker {
    child: Child,
    pub feed: Arc<Mutex<Feed>>,
    pub input: mpsc::Sender<Input>,
    reader: JoinHandle<Result<()>>,
    writer: JoinHandle<io::Result<()>>,
}

impl Broker {
    pub fn start(path: &Path) -> Result<Self> {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("start signed CEF broker")?;
        eprintln!("GPUI_BROKER pid={}", child.id());
        let out = child.stdout.take().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let (input, rx) = mpsc::channel();
        let writer = thread::spawn(move || {
            for input in rx {
                match input {
                    Input::Click(x, y) => writeln!(stdin, "click {x} {y}")?,
                    Input::Key(key) => writeln!(stdin, "key {}", char::from(key))?,
                    Input::Wheel(x, y, dy) => writeln!(stdin, "wheel {x} {y} {dy}")?,
                    Input::Quit => {
                        writeln!(stdin, "quit")?;
                        break;
                    }
                }
            }
            Ok(())
        });
        let feed = Arc::new(Mutex::new(Feed::default()));
        let reader_feed = feed.clone();
        let reader = thread::spawn(move || {
            let result = read_frames(out, &reader_feed);
            if let Err(error) = &result {
                eprintln!("GPUI_FRAME_PIPE_ERROR {error:#}");
            }
            reader_feed.lock().unwrap().ended = true;
            result
        });
        Ok(Self { child, feed, input, reader, writer })
    }

    pub fn finish(mut self) -> Result<()> {
        let quit = self.input.send(Input::Quit);
        let deadline = Instant::now() + Duration::from_secs(8);
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                self.child.kill()?;
                let status = self.child.wait()?;
                anyhow::bail!("CEF broker did not quit in time; killed pid={} status={status}", self.child.id());
            }
            thread::sleep(Duration::from_millis(20));
        };
        eprintln!("GPUI_BROKER_EXIT pid={} status={status}", self.child.id());
        while !self.reader.is_finished() || !self.writer.is_finished() {
            ensure!(Instant::now() < deadline, "CEF broker's pipes did not close");
            thread::sleep(Duration::from_millis(20));
        }
        self.reader.join().expect("broker frame reader thread")?;
        self.writer.join().expect("broker command writer thread")?;
        ensure!(status.success() && quit.is_ok(), "CEF broker failed to exit after quit: {status}");
        Ok(())
    }
}

fn read_frames(mut source: impl Read, feed: &Mutex<Feed>) -> Result<()> {
    let (mut serial, mut renderer_tag) = (0, 0);
    let mut bytes = vec![0; BYTES];
    loop {
        let mut offset = 0;
        while offset < BYTES {
            match source.read(&mut bytes[offset..]) {
                Ok(0) if offset == 0 => return Ok(()),
                Ok(0) => anyhow::bail!("partial BGRA frame: {offset}/{BYTES} bytes"),
                Ok(n) => offset += n,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
        // The broker checks the renderer PID and sandbox before forwarding these frames.
        let i = (17 * WIDTH as usize + 174) * 4;
        let tag = u32::from_be_bytes([0, bytes[i + 2], bytes[i + 1], bytes[i]]);
        ensure!(bytes[i + 3] == 255 && tag != 0 && tag != 0x35526e, "missing opaque renderer marker: {tag:#08x}");
        if serial == 0 {
            renderer_tag = tag;
        }
        ensure!(tag == renderer_tag, "renderer marker changed: {renderer_tag:#08x} to {tag:#08x}");
        serial += 1;
        let dot_x = (292..388).find(|x| {
            let i = ((20 * WIDTH + x) * 4) as usize;
            let [b, g, r, a] = <[u8; 4]>::try_from(&bytes[i..i + 4]).unwrap();
            r >= 250 && g >= 218 && b <= 75 && a == 255
        });
        let previous = feed.lock().unwrap().latest.replace(Frame(Stamp { serial, tag, dot_x }, bytes));
        bytes = previous.map_or_else(|| vec![0; BYTES], |Frame(_, bytes)| bytes);
    }
}
