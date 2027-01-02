# Windows host

The Windows ZIP includes native board hosting through **This Computer**, local ConPTY terminals, and a board-only OpenSSH subsystem. The design notes from `16d07bd` (0.3.6) start at [Result](#result).

## Supported Windows host and OpenSSH subsystem setup

Use binaries from a tested `easl-desktop-windows-x64.zip` archive extracted into a space-free directory such as `C:\Easl`, keeping `easl-desktop.exe`, `easl-desktop-launcher.exe`, `easld.exe`, and `easl-session.exe` side by side.

1. Run `easld.exe --own-terminals` under your own Windows user account. By default it listens on `%LOCALAPPDATA%\easl\easl.sock` inside a private user-owned directory. Never expose the raw board socket publicly or bridge it over unauthenticated TCP.
2. In your existing private Windows OpenSSH server (`C:\ProgramData\ssh\sshd_config`), register the subsystem with a space-free executable path (Win32-OpenSSH splits `Subsystem` entries on whitespace) and restart `sshd`:

   ```text
   Subsystem easl C:/Easl/easld.exe --relay
   ```

   Use key-based authentication for the same Windows account that runs `easld.exe`. `easld.exe --relay` enforces same-user ownership and a private DACL on the socket directory before connecting.
3. In Easl Desktop, connect via **Choose a Machine ▸ SSH Subsystem** with `user@host` and subsystem `easl` (the default when left blank).

Current limitations and pending integration:

- Remote connections over **SSH Subsystem** serve boards only; Windows-native remote terminals over SSH are not supported.
- No Windows installer (MSI/NSIS), Authenticode signing, or Windows service integration is included.
- Windows `easl` CLI and agent hooks, and live browser tiles, are not included.

## Result

On Windows 11 x64, a user unzips Easl Desktop, opens it, and gets a local board with terminals. The terminals keep running when the app quits, crashes or updates. `easl` works in them, and Claude Code and Codex report to the board.

Not in this plan:

- Live web pages on Windows. HTML and video tiles got them later: `web_engine_windows.rs` starts the installed Chrome, Chromium, or Edge with its DevTools pipe, in a job that ends it with the app. Browser tiles still need a lasting profile there: a directory that only its user can read, held by one browser at a time, and a browser that closes by itself, so that sign-ins are written. Their uploads, downloads, and forwarded ports are untested on Windows.
- Connecting to a Windows host from another machine. The SSH attach guard is a POSIX script.
- Windows on Arm, UNC roots and `\\wsl$` roots. Refuse those roots with a clear error.
- Sessions that survive a sign-out or a reboot. After a reboot, `easld` restores terminals as it does on Linux.

## What was measured

On Windows 11 with Go 1.26.12, `CGO_ENABLED=0 go build -gcflags=-e ./...` in `easld/` fails in three packages: `metrics`, `session` and `measure`. The packages that import them were not reached, so this list is not complete. A search finds more Unix calls in `cmd/easld`, `router`, `server` and `store`.

A small Go server on an `AF_UNIX` socket in `%TEMP%` gave these results:

| Check | Result |
| --- | --- |
| Go listens and dials | works |
| Bun 1.3.14 `node:net` `connect(path)`, as `cli/easl.ts` does | works |
| Bun 1.3.14 `Bun.connect({unix})` | works |
| `os.Lstat` says `ModeSocket` | yes |
| Permission bits | `rw-rw-rw-`, so they say nothing about who may connect |
| Dial of a stale socket | `WSAECONNREFUSED` (10061), and `errors.Is(err, syscall.ECONNREFUSED)` is **false** |

So the protocol and the CLI's transport can stay as they are. `removeStale` in `internal/server/server.go` needs the Windows error, or `easld` refuses to start after a crash.

## Decisions to confirm first

Each has a recommendation. Steps 2 and 3 depend on them.

1. **Terminal sessions.** zmx has releases for macOS and Linux only. Recommended: a small Rust program, `easl-session.exe`, that takes the zmx commands `easld` uses. The desktop already depends on `portable-pty`, which has ConPTY, and on `vt100`. The alternative is a ConPTY port of zmx itself, which shares more code but depends on its Zig sources and maintainer.
2. **Paths.** Recommended: on Windows, the API and the board files hold absolute paths as `C:/Users/tim/repo`, with an uppercase drive and forward slashes. Convert to native form only where a path goes to the OS or a program. Relative repository paths already use `/`.
3. **Shell.** Recommended: `pwsh.exe` if installed, else `powershell.exe`, with a setting to choose another. Git Bash is not required.
4. **State directory.** Recommended: `%LOCALAPPDATA%\easl`. `EASL_HOME` overrides it, as elsewhere.

## Steps

Each step is one pull request that leaves Linux and macOS behavior as it is. Put OS code in `_unix.go` and `_windows.go` files behind one small function, not in `runtime.GOOS` branches.

### 1. `easld` builds and starts on Windows

| Where | Today | On Windows |
| --- | --- | --- |
| `cmd/easld/instancelock.go` | `flock` | `LockFileEx` on a byte past the pid text. Windows locks are mandatory, so a lock on the text would stop `lockHolder` from reading it. |
| `cmd/easld/main.go` | signals, `--with-parent` polls `Getppid` | Wait on a handle to the parent process. The parent id does not change on Windows when the parent ends. |
| `cmd/easld/paste.go`, `session.go` `secure` | uid and mode bits | Owner SID and DACL: only the user, SYSTEM and Administrators. |
| `internal/server/server.go` | umask, `ECONNREFUSED`, `sunPathMax` | Private DACL on the parent directory before bind, `WSAECONNREFUSED`, and a tested path limit. |
| `internal/measure/notepolicy*.go`, `imagepreview.go`, `video.go` | `openNoFollow`, `Fstat` | Open without following reparse points in any path component, and compare volume and file id. |
| `internal/measure/git.go`, `exit*.go`, `session/path.go` | process groups, `kill(-pid)` | One Job Object per child tree, ended with the job. |
| `internal/store/adopt.go` | device and inode, `O_NOFOLLOW` | Volume serial and file id from the open handle. |
| `internal/metrics/metrics.go` | `getrusage` | `GetProcessTimes`, `GetProcessMemoryInfo`. |
| `internal/router/agents.go` | `kill(pid, 0)` | Open the process and check that it has not exited. |
| `internal/session/foreground.go` | `/proc` | The session's process tree from `easl-session` (step 3). Report unknown until then. |

`openNoFollow` guards which files a board may read. Do not replace it with a plain `os.Open` to get the build through. Until the Windows form is done, refuse the read.

Check every save that renames over an existing file. On Windows that fails while a reader holds the file open without delete sharing. `connect.rs` already handles this for the recents file.

**Done when** `go build ./...` and `go vet ./...` pass on a Windows runner, and `easld --home <temp>` serves `board.list`, refuses a second instance and names its pid, and starts again after `taskkill /F` leaves a stale socket.

### 2. Paths and repositories

`strings.HasPrefix(path, "/")` stands for "is absolute" in 17 files of `easld`, not counting tests and `_linux.go` files. They are in `board`, `measure`, `mention`, `router` and `store`. Go's `filepath.IsAbs("/x")` is false on Windows, so a search and replace is not enough.

- Add one package for host paths: is absolute, normalize, join, relative to a root, and to native form.
- Go through each use and decide whether it means a host path, a repository path or a URL path. Only host paths change.
- Board ids come from the root (`PathID`). `c:\repo`, `C:\Repo` and `C:/repo/` must give one board. Get the stored case from the file system, and do not lowercase.
- Refuse a relative path that has a drive (`C:foo`), a device name (`NUL`), or an alternate data stream (`a.txt:x`).
- Test CRLF files, `core.autocrlf`, worktrees, and a repository on another drive.
- Look for the same assumption in `clients/desktop/src`. `absolute_home` in `terminal_pty.rs` is one.

**Done when** table tests cover the forms above on every OS, and on Windows a board opens a repository and shows code tiles, a changes tile and a note that quotes code.

### 3. Terminal sessions

`internal/session/session.go` calls zmx through its command line, so `easl-session.exe` can take the same calls:

| Command | Contract |
| --- | --- |
| `attach [--labels k=v…] NAME [command…]` | Creates the session or attaches. Passes input, output and resizes. Shows the current screen on attach. |
| `list` | The tab-separated fields that `Parse` reads: `name`, `pid`, `clients`, labels, `status`, `err`. |
| `get NAME` | Labels only. The attach guard relies on that. |
| `kill NAME` | Ends the session and every process in it. |
| `version` | Has the `log_dir` line. |

- One detached process per session owns the pseudoconsole, a Job Object with the session's processes, and the screen state. It must not be in a job that ends with the app or `easld`.
- Clients reach it over a socket in `<home>/sessions`, in a directory with a private DACL.
- Creating a session without a client must work. `Spawn` writes `0x1c` to a pipe and starts `/usr/bin/env -u` to get this from zmx. Give `easl-session` an explicit `create` command, and keep the zmx workaround in the Unix file.
- The size follows the viewer that typed last, as `terminal_size.rs` expects.
- Restore scrollback, the alternate screen, modes, cursor and title. ConPTY rewrites output, so test what it sends instead of what the program wrote.
- `loginCommand`, `askPath` and `Quote` are POSIX. On Windows, start the program from an argument list, use the user's environment for `PATH`, and open the shell when the command ends. Resolve `.cmd` files, since npm installs agents that way, and test arguments with spaces, quotes, `%` and `&`.

**Done when** a test on Windows starts a session, detaches, ends `easld`, starts it again, and finds the same pid and screen. The same test covers two viewers, a resize, a full-screen program, Ctrl+C, non-ASCII input, and a kill that leaves no child process.

### 4. The desktop uses the local host

- `connect.rs`: allow `HostKey::Local`, detect the default socket, and drop "Unavailable on Windows".
- `daemon_spawn.rs`: a Windows form that finds `easld.exe` and `easl-session.exe` beside the app. Start them without a console window.
- `terminate` sends `SIGTERM` so that `easld` can save its boards. Windows has none. Give `easld` a stop request, for example the end of a pipe on its stdin, and end the process only after the same 3 s.
- `live.rs` `open_socket`: smol's `UnixStream` is Unix-only. Use an `AF_UNIX` stream on Windows. Check that the user owns the socket's directory, that its DACL is private, and that the peer process runs as the same user.
- `terminal_pty.rs`: `GUARD` is a shell and Perl script. For a local Windows board, have `easl-session attach` check home, tile and board labels itself, then write the same `EASL-OWNED` line. A session of another home must never be attached.
- Image paste for local terminals. It is off on Windows today.

**Done when** a clean Windows user profile opens the app, makes a board, runs a command in a terminal, quits, opens the app again, and finds the terminal running. SSH and relay boards still work.

### 5. `easl` and the agents

- `bin/easl` and the wrappers `claude`, `codex`, `gemini`, `opencode` and `aider` are `sh` scripts. Add `.cmd` files that call one Bun or Rust launcher. Do not write the logic again in batch.
- The launcher keeps the rules of `extensions/agent-hooks/wrap.sh`: it skips easl's own directory on `PATH`, honors `EASL_AGENT_HOOKS=0`, and leaves nested agents alone.
- Check every hook command in `extensions/` for `sh`, `/tmp` and quoting. `extensions/agent-hooks/run` is one.
- Add PowerShell integration to `extensions/shell` for command marks and the working directory. It must not edit the user's profile or change the execution policy.
- `open` and `xdg-open` have no Windows counterpart to replace. Leave `start` alone.

**Done when** `easl` can list boards and add a note from PowerShell and from cmd, and Claude Code and Codex each show working, waiting and done on their tile and receive a prompt from the board.

### 6. Package, update and document

- `package-windows.ps1`: add `easld.exe`, `easl-session.exe`, the `easl` files and their licenses to the zip.
- `update.rs`: replace the app while old sessions run. Windows cannot overwrite a running program, so keep the old `easl-session.exe` until its sessions end. New viewers must be able to talk to older sessions.
- `desktop.yml`: set up Go on Windows, build all three programs, and smoke test the zip. `ci.yml`: add a Windows job for `easld`.
- Update README, `clients/desktop/README.md`, `docs/install.md`, `docs/contracts.md` and the changelog. Move shipped behavior out of this file, as `next.md` does.

**Done when** an update from the last release keeps a running terminal, the installed app opens a local board with no Go, Rust or WSL on the machine, and a rollback to the previous zip still opens the boards.

## Order and risk

Steps 1 and 3 can start together, since `easl-session` does not need `easld`. Step 2 needs step 1. Step 4 needs steps 1 to 3. Steps 5 and 6 follow.

Start step 3 with a prototype that detaches and restores Claude Code, Codex and `vim`. It is the largest unknown. If the restored screen is wrong and cannot be fixed there, reconsider decision 1 before building the rest.

Keep **This Computer** off in Windows releases until step 5 is done, so that a release never has boards whose terminals or agents do not work.

## Checks for every step

- Linux and macOS: the existing `easld`, desktop and conformance suites pass unchanged.
- Windows: `go vet ./...`, the `easld` tests that apply, and `cargo test --locked --release` pass on a Windows runner. Skip a Unix-only test by name with a reason. Do not skip a whole package.
- Test with a user name and a repository path that have a space and a non-ASCII character.
- A second Windows account on the same machine cannot connect to the board socket or to a session.
