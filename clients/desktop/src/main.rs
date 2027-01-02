mod agent_guide;
mod answering;
mod clipboard;
mod daemon_spawn;
mod ghostty;
mod ink;
#[cfg(unix)]
mod instance;
#[cfg(target_os = "linux")]
mod keyboard;
#[cfg(target_os = "linux")]
mod motion;
#[cfg_attr(not(target_os = "linux"), path = "offscreen_absent.rs")]
mod offscreen;
mod palette;
#[cfg(target_os = "linux")]
mod raise;
mod replace;
mod sessions;
mod settings;
mod themes;
mod terminal;
mod terminal_pty;
mod text_input;
mod viewer;
#[cfg(target_os = "linux")]
mod xkb_x11;

use easl_desktop::{Link, Relay};
use gpui::{
    App, Bounds, QuitMode, TextRenderingMode, TitlebarOptions, WindowBounds, WindowOptions, px,
    size,
};
use std::{ffi::OsString, path::PathBuf, process::ExitCode};
use viewer::Viewer;

const USAGE: &str = "Usage: easl-desktop [--connect | --socket ABSOLUTE_PATH | --ssh TARGET [--host-socket PATH] | --relay COMMAND] [--board BOARD_ID] [--no-recent]\n       easl-desktop --reply FILE --board BOARD_ID\n       easl-desktop -V | --version";
const SOURCES: &str = "--socket, --ssh, --relay or --reply";

#[derive(Clone, Debug, PartialEq)]
enum Source {
    Live(Link),
    Reply(PathBuf),
    Auto,
    Connect,
}

#[derive(Clone, Debug, PartialEq)]
struct Launch {
    source: Source,
    board: Option<String>,
    no_recent: bool,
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
        let mut connect = false;
        let mut no_recent = false;
        while let Some(arg) = args.next() {
            if arg == "--connect" || arg == "--no-recent" {
                let given = if arg == "--connect" {
                    &mut connect
                } else {
                    &mut no_recent
                };
                if std::mem::replace(given, true) {
                    return Err(format!("{} is given twice", arg.to_string_lossy()));
                }
                continue;
            }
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
        if connect && source.is_some() {
            return Err(format!("--connect cannot be combined with {SOURCES}"));
        }
        if host_socket.is_some() && source.is_none() && !connect {
            return Err(format!("pass one of {SOURCES}"));
        }
        if host_socket.is_some() && !matches!(source, Some(("--ssh", _))) {
            return Err("--host-socket goes only with --ssh".into());
        }
        let text = |value: OsString, flag: &str| {
            value
                .into_string()
                .map_err(|value| format!("{flag} {} is not UTF-8", value.to_string_lossy()))
        };
        let source = match source {
            None if connect => Source::Connect,
            None => Source::Auto,
            Some(("--socket", value)) => socket(value)?,
            Some((flag @ "--ssh", value)) => {
                let host_socket = host_socket
                    .map(|path| text(path, "--host-socket"))
                    .transpose()?;
                let relay = Relay::ssh("ssh", &text(value, flag)?, host_socket.as_deref())?;
                Source::Live(Link::Relay(relay))
            }
            Some((flag @ "--relay", value)) => {
                Source::Live(Link::Relay(Relay::command(&text(value, flag)?)?))
            }
            Some((_, value)) => Source::Reply(value.into()),
        };
        if board.is_none() && matches!(source, Source::Reply(_)) {
            return Err("--board is required with --reply".into());
        }
        Ok(Self {
            source,
            board: board.map(|id| text(id, "--board")).transpose()?,
            no_recent,
        })
    }
}

impl Launch {
    /// Whether this window sees to the local easld as `keepServing` says. One that keeps nothing,
    /// or was told which socket to use, never stops or replaces a host that stayed.
    fn tends_local(&self) -> bool {
        #[cfg(unix)]
        if matches!(self.source, Source::Live(Link::Socket(_))) {
            return false;
        }
        !self.no_recent
    }
}

#[cfg(unix)]
fn socket(path: OsString) -> Result<Source, String> {
    Ok(Source::Live(Link::Socket(path.into())))
}

#[cfg(windows)]
fn socket(path: OsString) -> Result<Source, String> {
    daemon_spawn::link(&PathBuf::from(path)).map(Source::Live)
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
        println!("{USAGE}\n\n--reply is read-only.");
        return ExitCode::SUCCESS;
    }
    if args
        .peek()
        .is_some_and(|arg| arg == "-V" || arg == "--version")
    {
        println!("easl-desktop {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let args: Vec<_> = args.collect();
    #[cfg(target_os = "macos")]
    if args.is_empty() && viewer::update::hand_over() {
        return ExitCode::SUCCESS;
    }
    let launch = match Launch::parse(args.iter().cloned()) {
        Ok(launch) => launch,
        Err(problem) => {
            eprintln!("easl-desktop: {problem}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    #[cfg(target_os = "linux")]
    if let Err(problem) = display() {
        eprintln!("easl-desktop: {problem}");
        return ExitCode::FAILURE;
    }
    let snapshot = matches!(launch.source, Source::Reply(_));
    let alone = launch.no_recent || snapshot;
    let config_dir = if snapshot { None } else { viewer::config_dir() };
    #[cfg(unix)]
    let instance = match config_dir.as_ref().filter(|_| !alone) {
        None => None,
        Some(dir) => {
            let token = std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|token| !token.is_empty());
            match instance::claim(dir, &instance::name(), &args, token) {
                instance::Claim::First(instance) => instance,
                instance::Claim::Running => return ExitCode::SUCCESS,
            }
        }
    };
    if let Some(dir) = config_dir {
        smol::unblock(move || {
            if let Err(error) = agent_guide::install(&dir) {
                eprintln!("easl-desktop: could not write agent guide in {}: {error}", dir.display());
            }
        })
        .detach();
    }
    // The next version finds the tabs again, unless this window kept nothing.
    let next = if alone { args } else { Vec::new() };
    let platform = gpui_platform::current_platform(false);
    viewer::miniature::set_fonts(platform.text_system());
    offscreen::share(&*platform);
    gpui::Application::with_platform(platform).run(move |cx: &mut App| {
        // Grayscale like macOS: subpixel text fringes light ink on the near-black board with color.
        cx.set_text_rendering_mode(TextRenderingMode::Grayscale);
        #[cfg(target_os = "linux")]
        {
            settings::add_fonts(cx);
            motion::follow(cx);
        }
        settings::dress_window(cx);
        let bounds = Bounds::centered(None, size(px(960.), px(690.)), cx);
        let window = match cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("easl · Board".into()),
                    ..Default::default()
                }),
                app_id: Some("easl-desktop".into()),
                #[cfg(target_os = "linux")]
                icon: icon(),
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
        #[cfg(unix)]
        let mut instance = instance.map(|instance| {
            cx.spawn(async move |cx| loop {
                let request = instance.next().await;
                let (launch, token) = (request.launch.clone(), request.token.clone());
                let opened = window.update(cx, |viewer, window, cx| {
                    viewer.open_launch(launch, window, cx);
                    bring_forward(token, window, cx);
                });
                // Closed: the launch takes over once this app has quit.
                if opened.is_ok() {
                    request.taken().await;
                }
            })
        });
        let viewer = window
            .update(cx, |_, _, cx| cx.entity())
            .expect("the viewer window is open");
        // Quit once the window closes and the viewer's link has ended, with any relay it ran
        // killed and reaped, never before.
        cx.set_quit_mode(QuitMode::Explicit);
        cx.on_window_closed(move |cx, _| {
            let stopped = viewer.update(cx, Viewer::stop);
            #[cfg(unix)]
            let instance = instance.take();
            #[cfg(target_os = "macos")]
            let next = next.clone();
            cx.spawn(async move |cx| {
                stopped.await;
                // Everything is saved, so a launch that waits can start.
                #[cfg(unix)]
                drop(instance);
                // The app takes this process with it, so what comes next waits outside.
                #[cfg(target_os = "macos")]
                if let Err(error) = viewer::update::restart(&next) {
                    eprintln!("Could not restart: {error}");
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        })
        .detach();
    });
    #[cfg(not(target_os = "macos"))]
    if let Err(error) = viewer::update::restart(&next) {
        eprintln!("Could not restart: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(target_os = "linux")]
fn on_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty())
}

/// Whether the window goes to an X server, as GPUI picks it. `gpui::guess_compositor` does not
/// know of X11 in this build.
#[cfg(target_os = "linux")]
fn on_x11() -> bool {
    !on_wayland() && std::env::var_os("DISPLAY").is_some_and(|value| !value.is_empty())
}

/// Why no window can open here. GPUI would run without one, or crash.
#[cfg(target_os = "linux")]
fn display() -> Result<(), &'static str> {
    if on_wayland() || on_x11() && xkb_x11::available() {
        Ok(())
    } else if on_x11() {
        Err("X11 needs libxkbcommon-x11.so.0. Install libxkbcommon-x11-0 (apt) or libxkbcommon-x11 (dnf, pacman).")
    } else {
        Err("no display: neither WAYLAND_DISPLAY nor DISPLAY is set")
    }
}

/// The window's icon on X11. Wayland takes it from the desktop entry that `app_id` names.
#[cfg(target_os = "linux")]
fn icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    if !on_x11() {
        return None;
    }
    let png = include_bytes!("../packaging/icons/easl-desktop-128.png");
    image::load_from_memory(png).ok().map(|icon| std::sync::Arc::new(icon.into_rgba8()))
}

#[cfg(unix)]
fn bring_forward(token: Option<String>, window: &gpui::Window, cx: &App) {
    #[cfg(target_os = "linux")]
    if raise::raise(window, token) {
        return;
    }
    #[cfg(not(target_os = "linux"))]
    drop(token);
    cx.activate(true);
    window.activate_window();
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
                ..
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
                no_recent: false,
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
                no_recent: false,
            })
        );
        assert_eq!(
            parse(&["--reply", "board.ndjson"]).unwrap_err(),
            "--board is required with --reply"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_window_that_keeps_nothing_or_names_its_socket_leaves_the_local_host_to_others() {
        let tends = |args: &[&str]| parse(args).unwrap().tends_local();
        assert!(tends(&[]) && tends(&["--connect"]) && tends(&["--ssh", "deckbox"]));
        assert!(!tends(&["--no-recent"]) && !tends(&["--connect", "--no-recent"]));
        assert!(!tends(&["--socket", "/state/easl.sock"]));
    }

    #[test]
    fn selects_auto_or_forces_the_launcher_without_reading_the_environment() {
        assert_eq!(parse(&[]).unwrap().source, Source::Auto);
        assert_eq!(
            parse(&["--connect", "--board", "b", "--no-recent"]),
            Ok(Launch {
                source: Source::Connect,
                board: Some("b".into()),
                no_recent: true
            })
        );
        assert_eq!(
            parse(&["--board", "b"]).unwrap().board.as_deref(),
            Some("b")
        );
        assert!(parse(&["--connect", "--relay", "nc"]).is_err());
        assert_eq!(
            parse(&["--connect", "--connect"]).unwrap_err(),
            "--connect is given twice"
        );
        assert_eq!(
            parse(&["--no-recent", "--no-recent"]).unwrap_err(),
            "--no-recent is given twice"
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
}
