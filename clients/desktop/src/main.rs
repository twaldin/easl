mod viewer;

use easl_desktop::{BoardSnapshot, read_board, read_reply};
use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use std::{ffi::OsString, path::PathBuf, process::ExitCode};

const USAGE: &str = "Usage: easl-desktop (--socket ABSOLUTE_PATH | --reply FILE) --board BOARD_ID";

enum Source {
    Socket(PathBuf),
    Reply(PathBuf),
}

struct Launch {
    source: Source,
    board: String,
}

impl Launch {
    fn parse(mut args: impl Iterator<Item = OsString>) -> Option<Self> {
        let mut source = None;
        let mut board = None;
        while let Some(flag) = args.next() {
            let value = args.next()?;
            match flag.to_str()? {
                "--socket" if source.is_none() => source = Some(Source::Socket(value.into())),
                "--reply" if source.is_none() => source = Some(Source::Reply(value.into())),
                "--board" if board.is_none() => board = Some(value.into_string().ok()?),
                _ => return None,
            }
        }
        Some(Self {
            source: source?,
            board: board?,
        })
    }

    fn read(self) -> Result<BoardSnapshot, String> {
        match self.source {
            Source::Socket(path) => read_board(&path, &self.board),
            Source::Reply(path) => read_reply(&path, &self.board),
        }
        .map_err(|err| err.to_string())
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1).peekable();
    if args
        .peek()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let Some(launch) = Launch::parse(args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    gpui_platform::application().run(move |cx: &mut App| {
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let bounds = Bounds::centered(None, size(px(960.), px(660.)), cx);
        if let Err(err) = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("easl · Read-only board".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| viewer::open(launch, window, cx),
        ) {
            eprintln!("Could not open viewer window: {err}");
            std::process::exit(1);
        }
    });
    ExitCode::SUCCESS
}
