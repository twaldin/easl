mod answering;
mod clipboard;
mod ink;
#[cfg(target_os = "linux")]
mod keyboard;
mod palette;
mod text_input;
mod viewer;

use easl_desktop::{Link, Relay};
use gpui::{
    App, Bounds, QuitMode, TextRenderingMode, TitlebarOptions, WindowBounds, WindowOptions, px,
    size,
};
use std::{ffi::OsString, path::PathBuf, process::ExitCode};
use viewer::Viewer;

const USAGE: &str = "Usage: easl-desktop (--socket ABSOLUTE_PATH | --ssh TARGET [--host-socket PATH] | --relay COMMAND) [--board BOARD_ID]\n       easl-desktop --reply FILE --board BOARD_ID";
const SOURCES: &str = "--socket, --ssh, --relay or --reply";

#[derive(Debug, PartialEq)]
enum Source {
    Live(Link),
    Reply(PathBuf),
}

#[derive(Debug, PartialEq)]
struct Launch {
    source: Source,
    board: Option<String>,
}

impl Launch {
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Self, String> {
        const FLAGS: [&str; 6] = [
            "--socket",
            "--ssh",
            "--relay",
            "--reply",
            "--host-socket",
            "--board",
        ];
        let mut source = None;
        let mut host_socket = None;
        let mut board = None;
        while let Some(arg) = args.next() {
            let Some(flag) = FLAGS.into_iter().find(|flag| arg == *flag) else {
                return Err(format!("unknown option {}", arg.to_string_lossy()));
            };
            let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?;
            let slot = match flag {
                "--host-socket" => &mut host_socket,
                "--board" => &mut board,
                _ => {
                    if let Some((first, _)) = source {
                        return Err(if first == flag {
                            format!("{flag} is given twice")
                        } else {
                            format!(
                                "{first} and {flag} both name the board's host: pass one of {SOURCES}"
                            )
                        });
                    }
                    source = Some((flag, value));
                    continue;
                }
            };
            if slot.replace(value).is_some() {
                return Err(format!("{flag} is given twice"));
            }
        }
        let (flag, value) = source.ok_or_else(|| format!("pass one of {SOURCES}"))?;
        if host_socket.is_some() && flag != "--ssh" {
            return Err("--host-socket goes only with --ssh".into());
        }
        let text = |value: OsString, flag: &str| {
            value
                .into_string()
                .map_err(|value| format!("{flag} {} is not UTF-8", value.to_string_lossy()))
        };
        let source = match flag {
            "--socket" => socket(value)?,
            "--ssh" => {
                let host_socket = host_socket
                    .map(|path| text(path, "--host-socket"))
                    .transpose()?;
                let relay = Relay::ssh("ssh", &text(value, flag)?, host_socket.as_deref())?;
                Source::Live(Link::Relay(relay))
            }
            "--relay" => Source::Live(Link::Relay(Relay::command(&text(value, flag)?)?)),
            _ => Source::Reply(value.into()),
        };
        if board.is_none() && matches!(source, Source::Reply(_)) {
            return Err("--board is required with --reply".into());
        }
        Ok(Self {
            source,
            board: board.map(|id| text(id, "--board")).transpose()?,
        })
    }
}

#[cfg(unix)]
fn socket(path: OsString) -> Result<Source, String> {
    Ok(Source::Live(Link::Socket(path.into())))
}

#[cfg(not(unix))]
fn socket(_: OsString) -> Result<Source, String> {
    Err("--socket needs a Unix socket, which this platform lacks: use --ssh or --relay".into())
}

fn main() -> ExitCode {
    #[cfg(target_os = "macos")]
    if let Some(code) = clipboard::pasteboard_child() {
        return code;
    }
    let mut args = std::env::args_os().skip(1).peekable();
    if args
        .peek()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let launch = match Launch::parse(args) {
        Ok(launch) => launch,
        Err(problem) => {
            eprintln!("easl-desktop: {problem}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    gpui_platform::application().run(move |cx: &mut App| {
        // Grayscale like macOS: subpixel text fringes light ink on the near-black board with color.
        cx.set_text_rendering_mode(TextRenderingMode::Grayscale);
        let bounds = Bounds::centered(None, size(px(960.), px(660.)), cx);
        let window = match cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("easl · Board".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| viewer::open(launch, window, cx),
        ) {
            Ok(window) => window,
            Err(err) => {
                eprintln!("Could not open viewer window: {err}");
                std::process::exit(1);
            }
        };
        clipboard::watch(cx);
        let viewer = window
            .update(cx, |_, _, cx| cx.entity())
            .expect("the viewer window is open");
        // Quit once the window closes and the viewer's link has ended, with any relay it ran
        // killed and reaped, never before.
        cx.set_quit_mode(QuitMode::Explicit);
        cx.on_window_closed(move |cx, _| {
            let stopped = viewer.update(cx, Viewer::stop);
            cx.spawn(async move |cx| {
                stopped.await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        })
        .detach();
    });
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Launch, String> {
        Launch::parse(args.iter().map(OsString::from))
    }

    fn live(args: &[&str]) -> Link {
        match parse(args).unwrap() {
            Launch {
                source: Source::Live(link),
                board,
            } if board.as_deref() == Some("brd_x") => link,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    #[test]
    fn ssh_and_relay_flags_build_their_relays() {
        assert_eq!(
            live(&["--ssh", "tim@deckbox", "--board", "brd_x"]),
            Link::Relay(Relay::ssh("ssh", "tim@deckbox", None).unwrap())
        );
        assert_eq!(
            live(&["--ssh", "tim@fd7a:115c:a1e0::273b:5327", "--board", "brd_x"]),
            Link::Relay(Relay::ssh("ssh", "tim@fd7a:115c:a1e0::273b:5327", None).unwrap())
        );
        assert_eq!(
            live(&[
                "--host-socket",
                "~/my state/easl.sock",
                "--board",
                "brd_x",
                "--ssh",
                "deckbox"
            ]),
            Link::Relay(Relay::ssh("ssh", "deckbox", Some("~/my state/easl.sock")).unwrap())
        );
        assert_eq!(
            live(&[
                "--board",
                "brd_x",
                "--relay",
                "wsl.exe -e nc -U -N '/home/u/my state/easl.sock'"
            ]),
            Link::Relay(
                Relay::command("wsl.exe -e nc -U -N '/home/u/my state/easl.sock'").unwrap()
            )
        );
        assert_eq!(
            parse(&["--reply", "board.ndjson", "--board", "brd_x"]),
            Ok(Launch {
                source: Source::Reply("board.ndjson".into()),
                board: Some("brd_x".into()),
            })
        );
    }

    #[test]
    fn discovers_on_a_live_host_but_not_from_a_capture() {
        assert_eq!(
            parse(&["--ssh", "deckbox"]),
            Ok(Launch {
                source: Source::Live(Link::Relay(Relay::ssh("ssh", "deckbox", None).unwrap())),
                board: None,
            })
        );
        assert_eq!(
            parse(&["--reply", "board.ndjson"]).unwrap_err(),
            "--board is required with --reply"
        );
    }

    #[test]
    fn exactly_one_way_to_the_host() {
        for (args, problem) in [
            (
                &["--socket", "/s", "--ssh", "deckbox", "--board", "b"][..],
                "--socket and --ssh both name",
            ),
            (
                &["--ssh", "deckbox", "--relay", "nc", "--board", "b"],
                "--ssh and --relay both name",
            ),
            (
                &["--relay", "nc", "--reply", "f", "--board", "b"],
                "--relay and --reply both name",
            ),
            (
                &["--ssh", "a", "--ssh", "b", "--board", "b"],
                "--ssh is given twice",
            ),
            (
                &["--board", "b"],
                "pass one of --socket, --ssh, --relay or --reply",
            ),
            (
                &["--relay", "nc", "--host-socket", "/s", "--board", "b"],
                "--host-socket goes only with --ssh",
            ),
            (
                &["--reply", "f", "--host-socket", "/s", "--board", "b"],
                "--host-socket goes only with --ssh",
            ),
            (
                &[
                    "--ssh",
                    "deckbox",
                    "--host-socket",
                    "/a",
                    "--host-socket",
                    "/b",
                    "--board",
                    "b",
                ],
                "--host-socket is given twice",
            ),
            (
                &["--ssh", "deckbox", "--board", "a", "--board", "b"],
                "--board is given twice",
            ),
            (&["--ssh", "deckbox", "--board"], "--board needs a value"),
            (
                &["--ssh", "deckbox", "--board", "b", "--verbose"],
                "unknown option --verbose",
            ),
            (
                &["--ssh=deckbox", "--board", "b"],
                "unknown option --ssh=deckbox",
            ),
        ] {
            let error = parse(args).unwrap_err();
            assert!(error.contains(problem), "{args:?}: {error}");
        }
    }

    #[test]
    fn unsafe_ssh_and_relay_values_are_refused_before_anything_runs() {
        for (args, problem) in [
            (
                &["--ssh", "-oProxyCommand=id", "--board", "b"][..],
                "starts with -",
            ),
            (&["--ssh", "deck box", "--board", "b"], "no spaces"),
            (&["--ssh", "", "--board", "b"], "empty"),
            (&["--ssh", "deckbox;id", "--board", "b"], "metacharacters"),
            (
                &["--ssh", "ssh://%2DoProxyCommand=id@deckbox", "--board", "b"],
                "URI",
            ),
            (&["--ssh", "urn:example:host", "--board", "b"], "URI"),
            (
                &["--ssh", "mailto:fixture@example.test", "--board", "b"],
                "URI",
            ),
            (&["--ssh", "ssh:deckbox", "--board", "b"], "URI"),
            (&["--ssh", "ssh:user@host", "--board", "b"], "URI"),
            (&["--relay", "''", "--board", "b"], "names no program"),
            (
                &[
                    "--ssh",
                    "deckbox",
                    "--host-socket",
                    "/s\nid",
                    "--board",
                    "b",
                ],
                "control character",
            ),
            (
                &["--ssh", "deckbox", "--host-socket", "-s", "--board", "b"],
                "starts with -",
            ),
            (&["--relay", "", "--board", "b"], "relay command is empty"),
            (&["--relay", "nc 'open", "--board", "b"], "unterminated"),
        ] {
            let error = parse(args).unwrap_err();
            assert!(error.contains(problem), "{args:?}: {error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn socket_names_a_local_socket() {
        assert_eq!(
            live(&["--socket", "/run/easl.sock", "--board", "brd_x"]),
            Link::Socket("/run/easl.sock".into())
        );
    }

    #[cfg(not(unix))]
    #[test]
    fn socket_is_refused_without_unix_sockets() {
        let error = parse(&["--socket", "/run/easl.sock", "--board", "brd_x"]).unwrap_err();
        assert!(error.contains("use --ssh or --relay"), "{error}");
    }
}
