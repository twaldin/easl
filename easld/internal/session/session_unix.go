//go:build !windows

package session

import (
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"
)

const (
	sessionTool        = "zmx"
	envCaseInsensitive = false
)

func defaultShell() string {
	if shell := os.Getenv("SHELL"); shell != "" {
		return shell
	}
	return "/bin/sh"
}

func sameProgram(argv0, program string) bool {
	return matchProgram(argv0, program, false)
}

func missingBinaryError() error {
	return failure("unavailable", "zmx isn't installed on this machine (scripts/offload-setup.sh installs it in ~/.local/bin; or start easld with --zmx <path>)")
}

func needsInteractivePath(command []string) bool {
	return len(command) > 0
}

// Secure makes Dir ready for zmx: created for the user only when it is missing. A symlink, a
// directory another user owns, or one others can write to is refused (`unavailable`): what
// they could have put in it (a `logs/zmx.log` symlink to one of the user's files) zmx would
// follow. One that others can only read is closed to them (0700).
func (m *Manager) Secure() error {
	if err := os.MkdirAll(m.Dir, 0o700); err != nil {
		return failure("unavailable", "can't make zmx's directory %s: %v", m.Dir, err)
	}
	return secure(m.Dir, os.Getuid())
}

// secure checks that `dir` is a directory of user `uid`'s that nobody else can write to, and
// closes it to them.
func secure(dir string, uid int) error {
	info, err := os.Lstat(dir)
	if err != nil {
		return failure("unavailable", "zmx's directory %s: %v", dir, err)
	}
	if !info.IsDir() {
		return failure("unavailable", "zmx's directory %s is not a directory (%v): easld runs no session there", dir, info.Mode().Type())
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok || int(stat.Uid) != uid {
		owner := "unknown"
		if ok {
			owner = strconv.Itoa(int(stat.Uid))
		}
		return failure("unavailable", "zmx's directory %s belongs to uid %s, not this user (%d): easld runs no session there", dir, owner, uid)
	}
	if perm := info.Mode().Perm(); perm&0o022 != 0 {
		return failure("unavailable", "others can write to zmx's directory %s (%04o): easld runs no session there; check what is in it, then chmod 700 it", dir, perm)
	} else if perm&0o077 != 0 {
		if err := os.Chmod(dir, 0o700); err != nil {
			return failure("unavailable", "can't close zmx's directory %s to others: %v", dir, err)
		}
	}
	return nil
}

// installed are this machine's zmx programs: the user's own, on PATH or where Homebrew puts it
// (an app opened in Finder has a PATH without it, and the Mac app looks there too), then
// ~/.local/bin/zmx (scripts/offload-setup.sh, install-linux.sh), then the one that came with this
// easld.
func installed() []string {
	var places []string
	if path, err := exec.LookPath("zmx"); err == nil {
		places = append(places, path)
	}
	places = append(places, "/opt/homebrew/bin/zmx", "/usr/local/bin/zmx")
	if home, err := os.UserHomeDir(); err == nil {
		places = append(places, filepath.Join(home, ".local", "bin", "zmx"))
	}
	if self, err := os.Executable(); err == nil {
		places = append(places, filepath.Join(filepath.Dir(self), "zmx"))
	}
	return slices.DeleteFunc(places, func(path string) bool {
		info, err := os.Stat(path)
		return err != nil || info.IsDir() || info.Mode()&0o111 == 0
	})
}

func configureCmd(cmd *exec.Cmd, input *os.File) {
	if input != nil {
		cmd.Stdin = input
		cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	}
}

func (m *Manager) createSession(name, labels, cwd string, env, reqCommand []string, path, firstPath string) error {
	// zmx 8bab1f0 can drop Init at stdin EOF. Preload Detach and set tracking
	// empty, not unset, to keep both in one socket read. The creator needs no
	// controlling TTY so its Init uses the daemon's headless size.
	input, held, err := os.Pipe()
	if err != nil {
		return failure("unavailable", "can't open zmx creator input: %v", err)
	}
	defer input.Close()
	defer held.Close()
	command := []string{"/usr/bin/env", "-u", "ZMX_TRACK_ENV"}
	creatorEnv := env[:0]
	for _, entry := range env {
		key, _, _ := strings.Cut(entry, "=")
		if key == "ZMX_NO_DETACH_KEY" || key == "ZMX_TRACK_ENV" {
			command = append(command, entry)
		} else {
			creatorEnv = append(creatorEnv, entry)
		}
	}
	env = append(creatorEnv, "ZMX_TRACK_ENV=")
	command = append(command, m.loginCommand(reqCommand, path, firstPath)...)
	args := []string{"attach"}
	if labels != "" {
		args = append(args, "--labels", labels)
	}
	args = append(append(args, name), command...)
	for try := 1; ; try++ {
		if _, err := held.Write([]byte{0x1c}); err != nil {
			return failure("unavailable", "can't prepare zmx creator input: %v", err)
		}
		out, err := m.runInput(m.timeout(), cwd, env, input, args...)
		if err == nil {
			break
		}
		// On a busy host the creator can give up on the daemon that it started. The session then has no
		// labels, or had no first client, and zmx shows the next one nothing of what it printed before.
		if found, unlisted := m.find(name); try == 3 || unlisted != nil || found == nil {
			return failure("unavailable", "zmx couldn't start %s: %s", name, describe(err, out))
		}
	}
	// The daemon lists the session once its socket is up.
	deadline := time.Now().Add(2 * time.Second)
	for {
		if found, err := m.find(name); err == nil && found != nil {
			return nil
		}
		if time.Now().After(deadline) {
			return failure("unavailable", "zmx started %s but doesn't list it", name)
		}
		time.Sleep(50 * time.Millisecond)
	}
}

// loginCommand is what the session runs: `command` in the login shell, then the login shell,
// as a terminal tile on the Mac does (LoginSession.tileStart). The command gets `path`, what an
// interactive login shell sets up in the session (interactivePath), with `first` (easl's bin)
// before it: `-l -c` reads neither ~/.zshrc nor a ~/.bashrc past its interactive guard, where
// PATH is often set (bun's and nvm's installers write there). Without one ("": that shell
// didn't answer) the command has the login shell's own PATH.
func (m *Manager) loginCommand(command []string, path, first string) []string {
	if len(command) == 0 {
		return []string{m.Shell, "-l"}
	}
	run := Quote(command)
	if path != "" {
		run = "PATH=" + shellWord(commandPath(path, first), m.Shell) + " " + run
	}
	return []string{m.Shell, "-l", "-c", run + "; exec " + Quote([]string{m.Shell}) + " -l"}
}

// shellWord is `value` as one single-quoted word of `shell` (LoginSession.word): fish reads `\\`
// and `\'` as escapes inside single quotes, POSIX shells read nothing.
func shellWord(value, shell string) string {
	if filepath.Base(shell) != "fish" {
		return Quote([]string{value})
	}
	return "'" + strings.NewReplacer(`\`, `\\`, `'`, `\'`).Replace(value) + "'"
}

// commandPath is `path` with `first`'s entries before it, each once: easl's bin first, where
// the shell integration puts it after the user's startup files.
func commandPath(path, first string) string {
	if first == "" {
		return path
	}
	leading := strings.Split(first, ":")
	entries := slices.Clone(leading)
	for _, entry := range strings.Split(path, ":") {
		if !slices.Contains(leading, entry) {
			entries = append(entries, entry)
		}
	}
	return strings.Join(entries, ":")
}
