//! What runs in terminals of this machine, so that closing one can name what it ends.
// Only on Linux can it tell, so far.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

/// The program in front of a terminal, if it is not at its shell's prompt, and what runs behind it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Session {
    pub(crate) program: Option<String>,
    pub(crate) background: Vec<String>,
}

#[derive(Debug)]
struct Process {
    pid: i32,
    parent: i32,
    argv: Vec<String>,
}

const INTERPRETERS: &[&str] =
    &["node", "bun", "deno", "python", "ruby", "perl", "php", "sh", "bash", "zsh", "dash", "fish"];
const SHELLS: &[&str] =
    &["sh", "bash", "zsh", "dash", "fish", "ksh", "tcsh", "csh", "nu", "elvish", "xonsh", "login"];
/// At most how many words name a program: `npm run dev`.
const WORDS: usize = 3;

fn last_part(word: &str) -> &str {
    word.trim_end_matches('/').rsplit('/').next().unwrap_or(word)
}

fn is_shell(argv: &[String]) -> bool {
    argv.first().is_none_or(|name| {
        let name = last_part(name);
        SHELLS.contains(&name.strip_prefix('-').unwrap_or(name))
    })
}

/// A shell that waits for a command, and is not itself one that runs.
fn at_prompt(argv: &[String]) -> bool {
    is_shell(argv) && argv.iter().skip(1).all(|word| word.starts_with('-'))
}

/// A command line as a person names it: its program, or the script that an interpreter runs, and the
/// words after that up to its first option.
fn name(argv: &[String]) -> Option<String> {
    let (first, mut words) = argv.split_first()?;
    let mut name = last_part(first);
    if INTERPRETERS.contains(&name.to_lowercase().trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')) {
        while let [option, rest @ ..] = words && option.starts_with('-') {
            // What follows is source, and names nothing: only a shell's is a command.
            words = if matches!(option.as_str(), "-c" | "-e") && !is_shell(argv) { &[] } else { rest };
        }
        if let [script, rest @ ..] = words && script.contains(['/', '.']) {
            (name, words) = (last_part(script), rest);
        }
    }
    let words = words.iter().take_while(|word| !word.is_empty() && !word.starts_with('-')).take(WORDS - 1);
    (!name.is_empty()).then(|| words.fold(name.to_owned(), |name, word| name + " " + last_part(word)))
}

/// What of `below`, all that `leader` started, is in front, with `foreground` the terminal's process
/// group there, and what is behind. A shell only wraps what it runs, and the workers of a server
/// count with it.
fn session(leader: &Process, foreground: i32, below: &[Process]) -> Session {
    let program = below.iter().find(|process| process.pid == foreground && !at_prompt(&process.argv))
        .or_else(|| (!is_shell(&leader.argv)).then_some(leader));
    let front = program.map(|process| process.pid);
    let named = |process: &Process| Some(process.pid) != front && !is_shell(&process.argv);
    let mut background: Vec<_> = below.iter()
        .filter(|process| {
            let mut above = below.iter().find(|other| other.pid == process.parent);
            named(process) && loop {
                match above {
                    Some(parent) if named(parent) => break false,
                    Some(parent) => above = below.iter().find(|other| other.pid == parent.parent),
                    None => break true,
                }
            }
        })
        .collect();
    background.sort_by_key(|process| process.pid);
    Session {
        program: program.and_then(|process| name(&process.argv)),
        background: background.into_iter().filter_map(|process| name(&process.argv)).collect(),
    }
}

/// The sessions of `tiles` on `board`, each None if it is not found. It reads all of `/proc`: off the
/// UI thread.
#[cfg(target_os = "linux")]
pub(crate) fn sessions(board: &str, tiles: &[String]) -> Vec<Option<Session>> {
    use std::{collections::HashMap, fs};

    struct Stat {
        parent: i32,
        /// It leads a session that has a terminal.
        leads: bool,
        foreground: i32,
        started: u64,
    }
    fn stat(pid: i32) -> Option<Stat> {
        let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The program's name, in brackets, can have any character.
        let mut fields = text.rsplit_once(')')?.1.split_ascii_whitespace().skip(1);
        let mut next = |skipped| fields.nth(skipped).and_then(|field| field.parse::<i64>().ok());
        let parent = next(0)?;
        let (session, terminal, foreground, started) = (next(1)?, next(0)?, next(0)?, next(13)?);
        Some(Stat {
            parent: parent as i32,
            leads: session == i64::from(pid) && terminal != 0,
            foreground: foreground as i32,
            started: started as u64,
        })
    }
    let strings = |pid: i32, file: &str| -> Vec<String> {
        let bytes = fs::read(format!("/proc/{pid}/{file}")).unwrap_or_default();
        bytes.split(|&byte| byte == 0).filter(|word| !word.is_empty())
            .map(|word| String::from_utf8_lossy(word).into_owned()).collect()
    };
    let stats: HashMap<i32, Stat> = fs::read_dir("/proc").into_iter().flatten().flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter_map(|pid| Some((pid, stat(pid)?)))
        .collect();
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for (&pid, stat) in &stats {
        children.entry(stat.parent).or_default().push(pid);
    }
    // What a terminal runs can lead sessions of its own, which have its tile's name too: the first
    // to start is the terminal's.
    let mut leaders: HashMap<String, i32> = HashMap::new();
    for (&pid, stat) in stats.iter().filter(|(_, stat)| stat.leads) {
        let variables = strings(pid, "environ");
        let value = |name| variables.iter().find_map(|variable| variable.strip_prefix(name));
        // A board that was copied has the same tiles.
        if value("EASL_BOARD_ID=") == Some(board)
            && let Some(tile) = value("EASL_TILE_ID=").filter(|tile| tiles.iter().any(|other| other == tile))
        {
            let first = leaders.entry(tile.to_owned()).or_insert(pid);
            if (stat.started, pid) < (stats[first].started, *first) {
                *first = pid;
            }
        }
    }
    tiles.iter().map(|tile| {
        let &pid = leaders.get(tile)?;
        let leader = Process { pid, parent: stats[&pid].parent, argv: strings(pid, "cmdline") };
        let (mut below, mut open) = (Vec::new(), vec![pid]);
        while let Some(parent) = open.pop() {
            for &child in children.get(&parent).into_iter().flatten() {
                below.push(Process { pid: child, parent, argv: strings(child, "cmdline") });
                open.push(child);
            }
        }
        Some(session(&leader, stats[&pid].foreground, &below))
    }).collect()
}

/// Only Linux tells one process of another's variables.
#[cfg(not(target_os = "linux"))]
pub(crate) fn sessions(_board: &str, tiles: &[String]) -> Vec<Option<Session>> {
    vec![None; tiles.len()]
}

/// What closing these terminals ends, None for one of which nothing is known.
pub(crate) fn closing(sessions: &[Option<Session>]) -> String {
    let one = sessions.len() == 1;
    let known = || sessions.iter().flatten();
    let mut parts: Vec<_> = known().filter_map(|session| session.program.clone()).collect();
    let idle = known().filter(|session| session.program.is_none()).count();
    let background: Vec<_> = known().flat_map(|session| &session.background).collect();
    match idle {
        0 => {}
        _ if one && background.is_empty() => return "Closing it ends its shell; nothing else is running in it.".into(),
        _ if one => parts.push("its shell".into()),
        1 => parts.push("1 idle shell".into()),
        _ => parts.push(format!("{idle} idle shells")),
    }
    if !background.is_empty() {
        let mut names: Vec<&str> = Vec::new();
        for name in &background {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
        let more = if names.len() > 3 { ", …" } else { "" };
        names.truncate(3);
        let (count, plural) = (background.len(), if background.len() == 1 { "" } else { "es" });
        parts.push(format!("{count} background process{plural} ({}{more})", names.join(", ")));
    }
    match sessions.iter().filter(|session| session.is_none()).count() {
        0 => {}
        _ if one => parts.push("anything running in it".into()),
        n if n == sessions.len() => parts.push("anything running in them".into()),
        1 => parts.push("anything running in the other".into()),
        _ => parts.push("anything running in the others".into()),
    }
    let last = parts.pop().unwrap_or_default();
    let list = if parts.is_empty() { last } else { format!("{} and {last}", parts.join(", ")) };
    format!("Closing {} ends {list}.", if one { "it" } else { "them" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    fn process(pid: i32, parent: i32, line: &str) -> Process {
        Process { pid, parent, argv: argv(line) }
    }

    #[test]
    fn a_program_is_named_by_what_the_user_typed() {
        for (line, expected) in [
            ("/usr/bin/cargo test --release", "cargo test"),
            ("npm run dev -- --port 3000", "npm run dev"),
            ("node --no-warnings /opt/bin/gemini -m pro", "gemini"),
            ("/usr/bin/python3.12 tools/serve.py 8000", "serve.py 8000"),
            ("python3 -m http.server", "http.server"),
            ("python3 -c time.sleep(3)", "python3"),
            ("node", "node"),
            ("-zsh", "-zsh"),
        ] {
            assert_eq!(name(&argv(line)).as_deref(), Some(expected), "{line}");
        }
        assert_eq!(name(&[]), None);
    }

    #[test]
    fn a_session_names_the_front_program_and_the_top_of_what_runs_behind_it() {
        let shell = process(10, 1, "-zsh");
        assert_eq!(session(&shell, 10, &[]), Session::default());
        let below = [
            process(11, 10, "omp --model opus"),
            process(12, 11, "bash -c pnpm"),
            process(13, 12, "node /srv/node_modules/.bin/next dev"),
            process(14, 13, "node worker.js"),
            process(15, 10, "vite"),
        ];
        assert_eq!(session(&shell, 11, &below), Session {
            program: Some("omp".into()),
            background: vec!["next dev".into(), "vite".into()],
        });
        // The host starts the user's shell from one of its own, and that is still a prompt.
        let below = [process(11, 10, "bash --login"), process(12, 11, "vite")];
        assert_eq!(session(&process(10, 1, "/bin/sh -l -c PATH=/bin"), 11, &below), Session {
            program: None, background: vec!["vite".into()],
        });
        // An agent made the terminal for the program alone, without a shell.
        assert_eq!(session(&process(10, 1, "htop"), 10, &[]).program.as_deref(), Some("htop"));
    }

    #[test]
    fn closing_says_what_ends() {
        let running = |program: &str, background: &[&str]| Some(Session {
            program: Some(program.to_owned()).filter(|name| !name.is_empty()),
            background: background.iter().map(|&name| name.to_owned()).collect(),
        });
        for (sessions, expected) in [
            (vec![running("", &[])], "Closing it ends its shell; nothing else is running in it."),
            (vec![running("omp", &["next dev"])], "Closing it ends omp and 1 background process (next dev)."),
            (vec![None], "Closing it ends anything running in it."),
            (vec![running("omp", &[]), running("", &["vite", "vite"]), None],
                "Closing them ends omp, 1 idle shell, 2 background processes (vite) and anything running in the other."),
        ] {
            assert_eq!(closing(&sessions), expected);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_tile_without_a_session_on_this_machine_is_unknown() {
        assert_eq!(sessions("brd_none", &["obj_of_no_terminal_here".to_owned()]), [None]);
    }
}
