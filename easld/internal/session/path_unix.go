//go:build !windows

package session

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"
)

const (
	// pathAge is when a PATH is asked anew, as startup files read files of their own.
	pathAge = 10 * time.Minute
	// pathRetry is when a shell that gave none is asked again.
	pathRetry = 30 * time.Second
)

// shellPaths are the PATHs that interactive login shells gave, by what the shells started from.
type shellPaths struct {
	mu    sync.Mutex
	known map[string]*shellPath
}

type shellPath struct {
	// startup is what the startup files were as the shell was asked.
	startup string
	// answered is closed once path and at are set.
	answered chan struct{}
	path     string
	at       time.Time
	// again says that the shell is being asked anew.
	again bool
}

// interactivePath is the PATH that `$SHELL -lic` has in `env`, started in `cwd`: what a command
// typed at the session's prompt is looked up on. A shell with nvm takes half a second, and many
// on a busy machine, so the answer is kept until a startup file changes, as the Mac app does
// (LoginShell.interactivePath). "" when the shell failed, or has not answered by PathTimeout: it
// goes on, and the next command has its answer.
func (m *Manager) interactivePath(env []string, cwd string) string {
	timeout := m.PathTimeout
	if timeout <= 0 {
		timeout = 5 * time.Second
	}
	key := strings.Join([]string{value(env, "PATH"), value(env, "ZDOTDIR"), cwd}, "\x00")
	startup := startupFiles(env)
	env = slices.Clone(env)
	ask := func() string { return m.askPath(env, cwd, 12*timeout) }

	p := &m.paths
	p.mu.Lock()
	known := p.known[key]
	if known == nil || known.startup != startup {
		known = &shellPath{startup: startup, answered: make(chan struct{})}
		if p.known == nil {
			p.known = map[string]*shellPath{}
		}
		p.known[key] = known
		go func() {
			known.path, known.at = ask(), time.Now()
			close(known.answered)
		}()
	}
	p.mu.Unlock()

	select {
	case <-known.answered:
	case <-time.After(timeout):
		return ""
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	path, age := known.path, pathAge
	if path == "" {
		age = pathRetry
	}
	if !known.again && time.Since(known.at) >= age {
		known.again = true
		go func() {
			path := ask()
			p.mu.Lock()
			defer p.mu.Unlock()
			if path != "" {
				known.path = path
			}
			known.at, known.again = time.Now(), false
		}()
	}
	return path
}

// askPath runs the shell. Only what it prints between a marker and an end marker counts, so a
// ~/.bash_logout or an EXIT trap that prints stays out. It runs in its own process group, ended
// at the deadline or when what the rc files started holds the output open after the shell exited.
func (m *Manager) askPath(env []string, cwd string, timeout time.Duration) string {
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	const marker, end = "__EASL_PATH__", "__EASL_END__"
	cmd := exec.CommandContext(ctx, m.Shell, "-lic", `printf '\n`+marker+`%s`+end+`' "$PATH"`)
	cmd.Env = env
	cmd.Dir = cwd
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	cmd.Cancel = func() error { return syscall.Kill(-cmd.Process.Pid, syscall.SIGKILL) }
	cmd.WaitDelay = 500 * time.Millisecond
	var out bytes.Buffer
	cmd.Stdout = &out
	if err := cmd.Run(); errors.Is(err, exec.ErrWaitDelay) {
		_ = syscall.Kill(-cmd.Process.Pid, syscall.SIGKILL)
	}
	if ctx.Err() != nil {
		return ""
	}
	_, rest, found := strings.Cut(out.String(), "\n"+marker)
	path, _, ended := strings.Cut(rest, end)
	if !found || !ended {
		return ""
	}
	return strings.TrimSpace(path)
}

// startupFiles changes when one of the files that a login shell of `env` reads first does.
func startupFiles(env []string) string {
	home := value(env, "HOME")
	config := value(env, "XDG_CONFIG_HOME")
	if config == "" {
		config = filepath.Join(home, ".config")
	}
	files := []string{"/etc/profile", "/etc/bash.bashrc", "/etc/bashrc", "/etc/zshenv", "/etc/zprofile", "/etc/zshrc", "/etc/zsh/zshenv",
		"/etc/zsh/zprofile", "/etc/zsh/zshrc", "/etc/paths", filepath.Join(config, "fish/config.fish"), filepath.Join(config, "fish/conf.d"), filepath.Join(config, "fish/fish_variables")}
	for _, name := range []string{".bash_profile", ".bash_login", ".profile", ".bashrc"} {
		files = append(files, filepath.Join(home, name))
	}
	for _, dir := range []string{value(env, "ZDOTDIR"), home, filepath.Join(home, ".config/zsh")} {
		if dir != "" {
			for _, name := range []string{".zshenv", ".zprofile", ".zshrc", ".zlogin"} {
				files = append(files, filepath.Join(dir, name))
			}
		}
	}
	var all strings.Builder
	for _, file := range files {
		if info, err := os.Stat(file); err == nil {
			fmt.Fprintf(&all, "%s %d %d\n", file, info.Size(), info.ModTime().UnixNano())
		}
	}
	return all.String()
}

// value is `name` in an environment.
func value(env []string, name string) string {
	for _, entry := range env {
		if key, value, _ := strings.Cut(entry, "="); key == name {
			return value
		}
	}
	return ""
}
