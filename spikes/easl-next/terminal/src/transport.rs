use crate::engine::{CELL_H, CELL_W, GridSize};
use anyhow::Result;
use async_channel::Receiver;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    ffi::OsString,
    io::{Read, Write},
    thread,
    time::Instant,
};

pub struct Attachment {
    master: Box<dyn MasterPty + Send>,
    input: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
}

pub struct Output {
    pub at: Instant,
    pub bytes: Vec<u8>,
}

impl Attachment {
    pub fn open(argv: Vec<OsString>, size: GridSize) -> Result<(Self, Receiver<Output>)> {
        let pair = native_pty_system().openpty(geometry(size))?;
        let mut reader = pair.master.try_clone_reader()?;
        let input = pair.master.take_writer()?;
        let child = pair.slave.spawn_command(CommandBuilder::from_argv(argv))?;
        drop(pair.slave);
        let (send, recv) = async_channel::bounded(32);
        thread::spawn(move || {
            let mut buf = [0; 16384];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if send
                            .send_blocking(Output {
                                at: Instant::now(),
                                bytes: buf[..n].to_vec(),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    #[cfg(target_os = "linux")]
                    Err(err) if err.raw_os_error() == Some(5) => break,
                    Err(err) => {
                        eprintln!("PTY read: {err}");
                        break;
                    }
                }
            }
        });
        Ok((
            Self {
                master: pair.master,
                input,
                child,
            },
            recv,
        ))
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.input.write_all(bytes)?;
        Ok(())
    }

    pub fn resize(&mut self, size: GridSize) -> Result<()> {
        self.master.resize(geometry(size))
    }

    pub fn exit_status(&mut self) -> Result<Option<u32>> {
        Ok(self.child.try_wait()?.map(|s| s.exit_code()))
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn geometry(size: GridSize) -> PtySize {
    PtySize {
        rows: size.rows,
        cols: size.cols,
        pixel_width: size.cols * CELL_W,
        pixel_height: size.rows * CELL_H,
    }
}
