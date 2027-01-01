//! Windows command resolution: default shell selection, PATH + PATHEXT resolution,
//! and `.cmd`/`.bat` trampoline detection.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchPlan {
    /// Direct executable launch via `portable-pty::CommandBuilder`.
    Direct {
        program: PathBuf,
        args: Vec<OsString>,
        display_cmd: String,
    },
    /// Launched via `easl-session.exe __run-wrapped [--after-shell <shell>] -- <program> <args...>`
    /// either because `<program>` is a `.cmd`/`.bat` script (so Rust's hardened batch spawner
    /// preserves spaces, quotes, `%`, and `&`) or because `--after-shell` requests dropping into
    /// the interactive shell once `<program>` exits.
    Wrapped {
        program: PathBuf,
        args: Vec<OsString>,
        after_shell: Option<PathBuf>,
        display_cmd: String,
    },
}

/// Resolves the session command to launch:
/// - Empty `argv`: picks `preferred_shell`, else `pwsh.exe`, else `powershell.exe`,
///   else `COMSPEC`/`cmd.exe`.
/// - Non-empty `argv`: resolves `argv[0]` against `cwd` or `PATH` + `PATHEXT` (checking `is_file()`
///   and appending extensions without stripping existing dots). Uses `Wrapped` for `.cmd`/`.bat`
///   scripts or when `after_shell` is true.
pub fn resolve_launch_plan(
    argv: &[OsString],
    cwd: &Path,
    path_env: Option<&OsStr>,
    pathext_env: Option<&OsStr>,
    comspec_env: Option<&OsStr>,
    preferred_shell: Option<&OsStr>,
    after_shell: bool,
) -> LaunchPlan {
    let default_pathext = OsString::from(".COM;.EXE;.BAT;.CMD");
    let pathext_str = pathext_env
        .filter(|v| !v.is_empty())
        .unwrap_or(default_pathext.as_os_str());
    let exts = parse_pathext(pathext_str);

    let default_shell = || {
        pick_default_shell(
            cwd,
            path_env,
            &exts,
            comspec_env,
            preferred_shell,
        )
    };

    if argv.is_empty() {
        let shell = default_shell();
        let display_cmd = shell
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or("powershell.exe")
            .to_owned();
        if is_batch_script(&shell) {
            return LaunchPlan::Wrapped {
                program: shell,
                args: Vec::new(),
                after_shell: None,
                display_cmd,
            };
        }
        return LaunchPlan::Direct {
            program: shell,
            args: Vec::new(),
            display_cmd,
        };
    }

    let raw_prog = &argv[0];
    let args = argv[1..].to_vec();
    let resolved = resolve_program(raw_prog, cwd, path_env, &exts)
        .unwrap_or_else(|| PathBuf::from(raw_prog));
    let display_cmd = format_display_cmd(argv);

    if is_batch_script(&resolved) || after_shell {
        LaunchPlan::Wrapped {
            program: resolved,
            args,
            after_shell: after_shell.then(default_shell),
            display_cmd,
        }
    } else {
        LaunchPlan::Direct {
            program: resolved,
            args,
            display_cmd,
        }
    }
}

fn pick_default_shell(
    cwd: &Path,
    path_env: Option<&OsStr>,
    exts: &[String],
    comspec_env: Option<&OsStr>,
    preferred_shell: Option<&OsStr>,
) -> PathBuf {
    if let Some(explicit) = preferred_shell.filter(|value| !value.is_empty()) {
        if let Some(found) = resolve_program(explicit, cwd, path_env, exts) {
            return found;
        }
        return PathBuf::from(explicit);
    }
    for candidate in ["pwsh.exe", "powershell.exe"] {
        if let Some(found) = search_path(OsStr::new(candidate), path_env, exts) {
            return found;
        }
    }
    if let Some(comspec) = comspec_env
        && !comspec.is_empty()
    {
        return PathBuf::from(comspec);
    }
    PathBuf::from("powershell.exe")
}

pub fn is_batch_script(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

pub fn parse_pathext(pathext: &OsStr) -> Vec<String> {
    pathext
        .to_string_lossy()
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.starts_with('.') {
                s.to_owned()
            } else {
                format!(".{s}")
            }
        })
        .collect()
}

pub fn resolve_program(
    prog: &OsStr,
    cwd: &Path,
    path_env: Option<&OsStr>,
    exts: &[String],
) -> Option<PathBuf> {
    let text = prog.to_string_lossy();
    let has_sep = text.contains('\\') || text.contains('/') || text.contains(':');
    if has_sep {
        let base = if Path::new(prog).is_absolute() {
            PathBuf::from(prog)
        } else {
            cwd.join(prog)
        };
        return probe_candidate(&base, exts);
    }
    search_path(prog, path_env, exts)
}

fn search_path(prog: &OsStr, path_env: Option<&OsStr>, exts: &[String]) -> Option<PathBuf> {
    let path_env = path_env?;
    for dir in split_search_path(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(prog);
        if let Some(found) = probe_candidate(&candidate, exts) {
            return Some(found);
        }
    }
    None
}

fn split_search_path(path_env: &OsStr) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        std::env::split_paths(path_env).collect()
    }
    #[cfg(not(windows))]
    {
        // Support Windows-style `;` PATH tests on Unix hosts as well.
        let s = path_env.to_string_lossy();
        let sep = if s.contains(';') { ';' } else { ':' };
        s.split(sep).filter(|p| !p.is_empty()).map(PathBuf::from).collect()
    }
}

fn probe_candidate(base: &Path, exts: &[String]) -> Option<PathBuf> {
    if base.is_file() {
        return Some(base.to_path_buf());
    }
    let has_known_ext = base.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        let dotted = format!(".{ext}");
        exts.iter().any(|known| known.eq_ignore_ascii_case(&dotted))
    });
    if has_known_ext {
        return None;
    }
    // Append extension instead of `Path::with_extension` so filenames containing dots
    // (e.g. `node.tool`) resolve to `node.tool.cmd` rather than `node.cmd`.
    // Try both the PATHEXT casing and lowercase so case-sensitive directories also resolve.
    for ext in exts {
        let mut appended = base.as_os_str().to_os_string();
        appended.push(ext);
        let candidate = PathBuf::from(appended);
        if candidate.is_file() {
            return Some(candidate);
        }
        let lower = ext.to_ascii_lowercase();
        if lower != *ext {
            let mut appended_lower = base.as_os_str().to_os_string();
            appended_lower.push(&lower);
            let candidate_lower = PathBuf::from(appended_lower);
            if candidate_lower.is_file() {
                return Some(candidate_lower);
            }
        }
    }
    None
}

fn format_display_cmd(argv: &[OsString]) -> String {
    let mut out = String::new();
    for (idx, arg) in argv.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let s = arg.to_string_lossy();
        if idx == 0 {
            let base = Path::new(arg)
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or(&s);
            out.push_str(base);
        } else {
            out.push_str(&s);
        }
        if out.len() >= 120 {
            out.truncate(120);
            break;
        }
    }
    out
}
