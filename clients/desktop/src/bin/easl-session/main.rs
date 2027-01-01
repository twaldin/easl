//! Standalone native Windows ConPTY terminal-session owner (`easl-session.exe`).
//!
//! Implements the zmx-compatible CLI surface used by `easld/internal/session` and the
//! ownership-guarded attach contract for `easl-desktop`:
//! - `create [--labels k=v…] NAME [command…]`
//! - `attach [--labels k=v…] [--guard --expect-home H --expect-tile T --expect-board B…] NAME [command…]`
//! - `list`
//! - `get NAME`
//! - `kill NAME [--force]`
//! - `version`

#![cfg_attr(not(windows), allow(dead_code))]

mod cli;
mod command;
mod protocol;
mod screen;

#[cfg(windows)]
mod win_pipe;
#[cfg(windows)]
mod win_security;
#[cfg(windows)]
mod win_session;

use cli::{Command, format_version, parse_args, resolve_namespace_dir};
use std::io::{self, Write};

fn main() {
    let args = std::env::args_os().skip(1);
    let cmd = match parse_args(args) {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(2);
        }
    };

    let code = match cmd {
        Command::Version { dir_override } => match resolve_namespace_dir(dir_override.as_deref()) {
            Ok(dir) => {
                let _ = io::stdout().write_all(format_version(&dir).as_bytes());
                let _ = io::stdout().flush();
                0
            }
            Err(err) => {
                eprintln!("error: {err}");
                1
            }
        },
        other => run_platform_command(other),
    };
    std::process::exit(code);
}

#[cfg(windows)]
fn run_platform_command(cmd: Command) -> i32 {
    match cmd {
        Command::Create(args) => match resolve_namespace_dir(args.dir_override.as_deref()) {
            Ok(dir) => win_session::run_create(&dir, args),
            Err(err) => {
                eprintln!("error: {err}");
                1
            }
        },
        Command::Attach(args) => match resolve_namespace_dir(args.dir_override.as_deref()) {
            Ok(dir) => win_session::run_attach(&dir, args),
            Err(err) => {
                if args.guard.is_some() {
                    let _ = io::stdout().write_all(cli::format_refusal("DIR").as_bytes());
                    let _ = io::stdout().flush();
                    cli::REFUSAL_EXIT
                } else {
                    eprintln!("error: {err}");
                    1
                }
            }
        },
        Command::List { dir_override } => match resolve_namespace_dir(dir_override.as_deref()) {
            Ok(dir) => win_session::run_list(&dir),
            Err(err) => {
                eprintln!("error: {err}");
                1
            }
        },
        Command::Get { dir_override, name } => match resolve_namespace_dir(dir_override.as_deref())
        {
            Ok(dir) => win_session::run_get(&dir, &name),
            Err(err) => {
                eprintln!("error: {err}");
                1
            }
        },
        Command::Kill {
            dir_override,
            name,
            force,
        } => match resolve_namespace_dir(dir_override.as_deref()) {
            Ok(dir) => win_session::run_kill(&dir, &name, force),
            Err(err) => {
                eprintln!("error: {err}");
                1
            }
        },
        Command::Daemon(args) => win_session::run_daemon(args),
        Command::RunWrapped {
            program,
            args,
            after_shell,
        } => win_session::run_wrapped(program, args, after_shell),
        Command::Version { .. } => unreachable!(),
    }
}

#[cfg(not(windows))]
fn run_platform_command(_cmd: Command) -> i32 {
    eprintln!("error: easl-session runtime is Windows-only (ConPTY); use zmx on Unix hosts");
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cli::{
            format_labels, format_list_cleaning_up, format_list_empty, format_list_line,
            format_list_unreachable, format_version, parse_args, sanitize_diagnostic,
        },
        command::{LaunchPlan, resolve_launch_plan},
        protocol::{
            ExpectedOwner, Frame, PROTOCOL_VERSION, SessionStatus, TAG_INPUT, ViewerTracker,
            is_non_typing_control, owner_labels_conflict, verify_owner,
        },
        screen::{ATTACH_CLEAR, TerminalState},
    };
    use std::{
        collections::BTreeMap,
        ffi::{OsStr, OsString},
        fs,
        path::Path,
    };

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn cli_parses_create_with_space_separated_labels_and_raw_command_argv() {
        let cmd = parse_args(os_args(&[
            "create",
            "--labels",
            "canvas.board=brd_1 canvas.home=win-1 canvas.tile=obj_a",
            "canvas-obj_a",
            "claude",
            "--prompt",
            "a & b %TEMP% \"quoted\"",
        ]))
        .unwrap();
        let Command::Create(args) = cmd else {
            panic!("expected Create, got {cmd:?}");
        };
        assert_eq!(args.name, "canvas-obj_a");
        assert_eq!(args.labels.get("canvas.board").map(String::as_str), Some("brd_1"));
        assert_eq!(args.labels.get("canvas.home").map(String::as_str), Some("win-1"));
        assert_eq!(args.labels.get("canvas.tile").map(String::as_str), Some("obj_a"));
        assert_eq!(
            args.command,
            os_args(&["claude", "--prompt", "a & b %TEMP% \"quoted\""])
        );
    }

    #[test]
    fn cli_rejects_path_traversal_and_builtin_label_spoofing() {
        assert!(parse_args(os_args(&["create", "../escape"])).is_err());
        assert!(parse_args(os_args(&["create", "a/b"])).is_err());
        assert!(parse_args(os_args(&["create", "a\\b"])).is_err());
        assert!(parse_args(os_args(&["create", "--labels", "pid=999", "canvas-obj_1"])).is_err());
        assert!(parse_args(os_args(&["create", "--labels", "status=unreachable", "canvas-obj_1"])).is_err());
        assert!(parse_args(os_args(&["create", "--labels", "k=a\tb", "canvas-obj_1"])).is_err());
    }

    #[test]
    fn cli_parses_and_validates_guarded_attach_contract() {
        let cmd = parse_args(os_args(&[
            "attach",
            "--guard",
            "--expect-home",
            "C__Users_tim_easl",
            "--expect-tile",
            "obj_7",
            "--expect-board",
            "brd_main",
            "--expect-board",
            "brd_merged",
            "canvas-obj_7",
        ]))
        .unwrap();
        let Command::Attach(args) = cmd else {
            panic!("expected Attach");
        };
        assert_eq!(args.name, "canvas-obj_7");
        assert_eq!(
            args.guard,
            Some(ExpectedOwner {
                home: "C__Users_tim_easl".into(),
                tile: "obj_7".into(),
                boards: vec!["brd_main".into(), "brd_merged".into()],
            })
        );

        // Incomplete guard flags must fail instead of silently disabling ownership checks.
        assert!(parse_args(os_args(&["attach", "--guard", "canvas-obj_7"])).is_err());
        assert!(parse_args(os_args(&[
            "attach",
            "--expect-home",
            "h1",
            "--expect-tile",
            "obj_7",
            "canvas-obj_7",
        ]))
        .is_err());
        // Guarded attach must never accept a creation command or --labels.
        assert!(parse_args(os_args(&[
            "attach",
            "--guard",
            "--expect-home",
            "h1",
            "--expect-tile",
            "obj_7",
            "--expect-board",
            "brd_1",
            "canvas-obj_7",
            "powershell.exe",
        ]))
        .is_err());
    }

    #[test]
    fn list_version_and_get_match_easld_parse_contract_exact() {
        let mut labels = BTreeMap::new();
        labels.insert("canvas.board".into(), "brd_1".into());
        labels.insert("canvas.home".into(), "win-1".into());
        labels.insert("canvas.tile".into(), "obj_2".into());

        let status = SessionStatus {
            protocol_version: PROTOCOL_VERSION,
            name: "canvas-obj_2".into(),
            pid: 4321,
            daemon_pid: 1234,
            clients: 2,
            created: 1_700_000_000,
            cwd: "C:/Users/tim/my\trepo\r\nfake=1".into(),
            cmd: "pwsh.exe\t-NoLogo".into(),
            labels: labels.clone(),
            rows: 30,
            cols: 120,
        };
        let line = format_list_line(&status);
        assert!(line.ends_with('\n') && !line.ends_with("\r\n"), "line: {line:?}");
        // Verify exact easld/internal/session/session.go::Parse rules:
        // tabs separate key=value fields, no injected `fake=1` field, no `\r` on last label.
        let trimmed = line.trim_end_matches('\n').trim_start_matches([' ', '*', '→']);
        let fields: Vec<&str> = trimmed.split('\t').collect();
        assert_eq!(fields[0], "name=canvas-obj_2");
        assert_eq!(fields[1], "pid=4321");
        assert_eq!(fields[2], "clients=2");
        assert!(fields.contains(&"canvas.board=brd_1"));
        assert!(fields.contains(&"canvas.home=win-1"));
        assert!(fields.contains(&"canvas.tile=obj_2"));
        assert!(!fields.iter().any(|f| f.starts_with("fake=")), "injected tab field: {fields:?}");

        let unreachable = format_list_unreachable("canvas-obj_1");
        assert_eq!(unreachable, "  name=canvas-obj_1\terr=Timeout\tstatus=unreachable\n");
        let cleaning = format_list_cleaning_up("canvas-obj_3");
        assert_eq!(cleaning, "  name=canvas-obj_3\terr=ConnectionRefused\tstatus=cleaning up\n");
        assert!(format_list_empty(Path::new("/tmp/zmx")).starts_with("no sessions found in "));

        // `get` outputs ONLY space-separated sorted labels.
        assert_eq!(
            format_labels(&labels),
            "canvas.board=brd_1 canvas.home=win-1 canvas.tile=obj_2\n"
        );

        // Preserve the native path; `easld` cuts on the tab and uses the value as a path.
        let dir = Path::new("C:/Users/tim/AppData/Local/easl/sessions");
        let ver = format_version(dir);
        let log_dir = ver
            .split('\n')
            .find_map(|l| l.split_once('\t').filter(|(k, _)| *k == "log_dir").map(|(_, v)| v.trim()));
        assert_eq!(log_dir.map(Path::new), Some(dir.join("logs").as_path()));
    }

    #[test]
    fn ownership_verification_and_diagnostic_sanitization() {
        let mut labels = BTreeMap::new();
        labels.insert("canvas.home".into(), "home-a".into());
        labels.insert("canvas.tile".into(), "obj_1".into());
        labels.insert("canvas.board".into(), "brd_old".into());

        let expect = ExpectedOwner {
            home: "home-a".into(),
            tile: "obj_1".into(),
            boards: vec!["brd_new".into(), "brd_old".into()],
        };
        assert!(verify_owner(&labels, &expect));

        let wrong_home = ExpectedOwner {
            home: "home-b".into(),
            ..expect.clone()
        };
        assert!(!verify_owner(&labels, &wrong_home));

        let wrong_board = ExpectedOwner {
            boards: vec!["brd_other".into()],
            ..expect.clone()
        };
        assert!(!verify_owner(&labels, &wrong_board));

        // Conflict checks for `create` over existing session.
        let mut req_other = BTreeMap::new();
        req_other.insert("canvas.home".into(), "home-b".into());
        assert!(owner_labels_conflict(&labels, &req_other).is_some());
        assert!(owner_labels_conflict(&labels, &labels).is_none());

        // Diagnostics cannot spoof EASL-OWNED or EASL! frames.
        let evil = "bad\x1b[31m EASL-OWNED\nEASL!OWNER";
        let safe = sanitize_diagnostic(evil);
        assert!(!safe.contains("EASL-OWNED"));
        assert!(!safe.contains("EASL!"));
        assert!(!safe.contains('\x1b'));
    }

    #[test]
    fn frame_roundtrip_and_size_limit() {
        let frame = Frame::raw(TAG_INPUT, b"hello \xc3\xa9 \x03".to_vec());
        let encoded = frame.encode_bytes().unwrap();
        let (tag, len) = Frame::parse_header(encoded[..5].try_into().unwrap()).unwrap();
        assert_eq!(tag, TAG_INPUT);
        assert_eq!(len, frame.payload.len());
        assert_eq!(&encoded[5..], frame.payload.as_slice());

        // Reject oversized frame header.
        let huge = [TAG_INPUT, 0xff, 0xff, 0xff, 0x7f];
        assert!(Frame::parse_header(huge).is_err());
    }

    #[test]
    fn viewer_tracker_follows_last_typer_and_ignores_focus_events() {
        let mut tracker = ViewerTracker::new((24, 80));
        // First viewer adopts its size.
        assert_eq!(tracker.attach(1, Some((30, 100))), Some((30, 100)));
        assert_eq!(tracker.current_size(), (30, 100));
        // Second viewer joins with different size: does NOT steal size from viewer 1.
        assert_eq!(tracker.attach(2, Some((50, 140))), None);
        assert_eq!(tracker.current_size(), (30, 100));
        // Bare focus event from viewer 2 does NOT steal size.
        assert!(is_non_typing_control(b"\x1b[I"));
        assert!(is_non_typing_control(b"\x1b[O"));
        assert!(is_non_typing_control(b"\x1b[12;34R"));
        assert_eq!(tracker.input(2, b"\x1b[I"), None);
        assert_eq!(tracker.current_size(), (30, 100));
        // Real typing (including Ctrl+C and UTF-8) from viewer 2 claims size!
        assert!(!is_non_typing_control(b"\x03"));
        assert!(!is_non_typing_control("é".as_bytes()));
        assert_eq!(tracker.input(2, "é".as_bytes()), Some((50, 140)));
        assert_eq!(tracker.current_size(), (50, 140));
        // Resize from non-owner viewer 1 is recorded, not immediately applied.
        assert_eq!(tracker.resize(1, (40, 110)), None);
        // When viewer 2 detaches, sole remaining viewer 1 takes over its stored size.
        assert_eq!(tracker.detach(2), Some((40, 110)));
        assert_eq!(tracker.current_size(), (40, 110));
    }

    #[test]
    fn screen_restore_preserves_scrollback_colors_cursor_modes_and_title() {
        let mut state = TerminalState::new(4, 20);
        // Push 5 lines so 2 lines scroll into scrollback and 4 sit on the visible viewport.
        let replies = state.process(
            b"\x1b]2;My Terminal\x07\
              \x1b[?2004h\x1b[?1004h\x1b[>1u\x1b[5 q\
              \x1b[31mSB0\x1b[m\r\n\
              SB1\r\n\
              VIS0\r\n\
              \x1b[1;32mVIS1\x1b[m\r\n\
              VIS2\r\n\
              VIS3\x1b[2;5H",
        );
        assert!(replies.is_empty());

        let seq = state.restore_sequence();
        assert!(seq.starts_with(ATTACH_CLEAR));

        // Feed restore sequence into a brand-new vt100 parser of the same dimensions.
        let mut restored = TerminalState::new(4, 20);
        restored.process(&seq);

        // Verify visible viewport rows match.
        let orig_restore = state.restore_sequence();
        let copy_restore = restored.restore_sequence();
        assert!(String::from_utf8_lossy(&orig_restore).contains("\x1b]2;My Terminal\x07"));
        assert!(String::from_utf8_lossy(&copy_restore).contains("\x1b]2;My Terminal\x07"));
        assert!(String::from_utf8_lossy(&copy_restore).contains("\x1b[?2004h"));
        assert!(String::from_utf8_lossy(&copy_restore).contains("\x1b[?1004h"));
        assert!(String::from_utf8_lossy(&copy_restore).contains("\x1b[=1;1u"));
        assert!(String::from_utf8_lossy(&copy_restore).contains("\x1b[5 q"));

        // Verify exact scrollback + visible rows using a direct vt100::Parser.
        let mut p = vt100::Parser::new(4, 20, 100);
        p.process(&seq);
        assert_eq!(p.screen().cursor_position(), (1, 4));
        assert!(p.screen().bracketed_paste());
        assert_eq!(p.screen().rows(0, 20).collect::<Vec<_>>(), vec!["VIS0", "VIS1", "VIS2", "VIS3"]);
        p.screen_mut().set_scrollback(usize::MAX);
        assert_eq!(p.screen().scrollback(), 2);
        assert_eq!(p.screen().rows(0, 20).take(2).collect::<Vec<_>>(), vec!["SB0", "SB1"]);
    }

    #[test]
    fn screen_restore_preserves_alternate_screen_and_normal_screen_underneath() {
        let mut state = TerminalState::new(4, 20);
        state.process(b"shell prompt\r\n");
        state.process(b"\x1b[?1049h\x1b[2J\x1b[H-- VIM --\x1b[2;3H~");

        let seq = state.restore_sequence();
        let mut p = vt100::Parser::new(4, 20, 100);
        p.process(&seq);
        assert!(p.screen().alternate_screen());
        assert_eq!(p.screen().rows(0, 20).next().as_deref(), Some("-- VIM --"));

        // Exiting alternate screen restores the captured normal screen underneath!
        p.process(b"\x1b[?1049l");
        assert!(!p.screen().alternate_screen());
        assert_eq!(p.screen().rows(0, 20).next().as_deref(), Some("shell prompt"));
    }

    #[test]
    fn screen_restore_preserves_wrapped_scrollback_and_wide_glyphs() {
        let mut state = TerminalState::new(3, 10);
        // 15 chars wraps across two 10-col rows, then pushes into scrollback alongside wide CJK text.
        state.process("0123456789abcde\r\n日本語test\r\nline3\r\nline4".as_bytes());

        let seq = state.restore_sequence();
        let mut p = vt100::Parser::new(3, 10, 100);
        p.process(&seq);
        assert_eq!(
            p.screen().rows(0, 10).collect::<Vec<_>>(),
            vec!["日本語test", "line3", "line4"]
        );
        p.screen_mut().set_scrollback(usize::MAX);
        assert_eq!(p.screen().scrollback(), 2);
        assert_eq!(
            p.screen().rows(0, 10).take(2).collect::<Vec<_>>(),
            vec!["0123456789", "abcde"]
        );
        assert!(p.screen().row_wrapped(0));
    }

    #[test]
    fn screen_answers_headless_conpty_dsr_and_da_queries() {
        let mut state = TerminalState::new(24, 80);
        let replies = state.process(b"\x1b[5;10H\x1b[6n\x1b[5n\x1b[0c\x1b[>c");
        assert_eq!(
            replies,
            vec![
                b"\x1b[5;10R".to_vec(),
                b"\x1b[0n".to_vec(),
                b"\x1b[?62;22c".to_vec(),
                b"\x1b[>1;2500;0c".to_vec(),
            ]
        );
    }

    #[test]
    fn command_resolution_handles_default_shell_and_npm_cmd_scripts() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        fs::create_dir(&bin_dir).unwrap();
        let pwsh = bin_dir.join("pwsh.exe");
        let claude_cmd = bin_dir.join("claude.cmd");
        let dotted_cmd = bin_dir.join("my.tool.cmd");
        fs::write(&pwsh, b"").unwrap();
        fs::write(&claude_cmd, b"@echo off\r\n").unwrap();
        fs::write(&dotted_cmd, b"@echo off\r\n").unwrap();
        // A directory named `claude` must NOT shadow `claude.cmd`.
        fs::create_dir(bin_dir.join("claude")).unwrap();

        let path_env = OsString::from(bin_dir.as_os_str());
        let pathext = OsStr::new(".COM;.EXE;.BAT;.CMD");

        let default_plan = resolve_launch_plan(
            &[],
            tmp.path(),
            Some(&path_env),
            Some(pathext),
            None,
            None,
            false,
        );
        assert_eq!(
            default_plan,
            LaunchPlan::Direct {
                program: pwsh.clone(),
                args: vec![],
                display_cmd: "pwsh.exe".into(),
            }
        );

        // Explicit --shell / EASL_SHELL overrides default shell selection.
        let custom_shell = bin_dir.join("nu.exe");
        fs::write(&custom_shell, b"").unwrap();
        let override_plan = resolve_launch_plan(
            &[],
            tmp.path(),
            Some(&path_env),
            Some(pathext),
            None,
            Some(OsStr::new("nu.exe")),
            false,
        );
        assert_eq!(
            override_plan,
            LaunchPlan::Direct {
                program: custom_shell.clone(),
                args: vec![],
                display_cmd: "nu.exe".into(),
            }
        );

        let batch_plan = resolve_launch_plan(
            &os_args(&["claude", "--msg", "a & b %TEMP% \"q\""]),
            tmp.path(),
            Some(&path_env),
            Some(pathext),
            None,
            None,
            true,
        );
        let LaunchPlan::Wrapped {
            program,
            args,
            after_shell,
            display_cmd,
        } = batch_plan
        else {
            panic!("expected a wrapped batch command, got {batch_plan:?}");
        };
        assert_eq!(
            fs::canonicalize(program).unwrap(),
            fs::canonicalize(claude_cmd).unwrap(),
        );
        assert_eq!(args, os_args(&["--msg", "a & b %TEMP% \"q\""]));
        assert_eq!(after_shell, Some(pwsh));
        assert_eq!(display_cmd, "claude --msg a & b %TEMP% \"q\"");

        // Filenames with dots must append `.cmd` instead of replacing the dot segment.
        let dotted_plan = resolve_launch_plan(
            &os_args(&["my.tool"]),
            tmp.path(),
            Some(&path_env),
            Some(pathext),
            None,
            None,
            false,
        );
        let LaunchPlan::Wrapped {
            program,
            args,
            after_shell,
            display_cmd,
        } = dotted_plan
        else {
            panic!("expected a wrapped batch command, got {dotted_plan:?}");
        };
        assert_eq!(
            fs::canonicalize(program).unwrap(),
            fs::canonicalize(dotted_cmd).unwrap(),
        );
        assert!(args.is_empty());
        assert_eq!(after_shell, None);
        assert_eq!(display_cmd, "my.tool");
    }
}
