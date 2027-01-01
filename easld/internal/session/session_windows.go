//go:build windows

package session

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"

	"github.com/twaldin/easl/easld/internal/winlocal"
	"golang.org/x/sys/windows"
)

const (
	sessionTool        = "easl-session"
	envCaseInsensitive = true
)

func defaultShell() string {
	if shell := os.Getenv("EASL_SHELL"); shell != "" {
		return shell
	}
	if path, err := exec.LookPath("pwsh.exe"); err == nil {
		return path
	}
	if path, err := exec.LookPath("powershell.exe"); err == nil {
		return path
	}
	if root := os.Getenv("SystemRoot"); root != "" {
		candidate := filepath.Join(root, "System32", "WindowsPowerShell", "v1.0", "powershell.exe")
		if info, err := os.Stat(candidate); err == nil && !info.IsDir() {
			return candidate
		}
	}
	if comspec := os.Getenv("COMSPEC"); comspec != "" {
		return comspec
	}
	return "powershell.exe"
}

func sameProgram(argv0, program string) bool {
	return matchProgram(argv0, program, true)
}

func missingBinaryError() error {
	return failure("unavailable", "easl-session.exe isn't installed beside easld (or start easld with --zmx <path>)")
}

func needsInteractivePath([]string) bool { return false }

// Secure makes Dir ready for easl-session.exe: created recursively with a protected DACL owned by
// the current user when missing, and verified when present.
func (m *Manager) Secure() error {
	if m.Dir == "" {
		return failure("unavailable", "session directory is empty")
	}
	if err := winlocal.MakePrivateDir(m.Dir); err != nil {
		return failure("unavailable", "session directory %s: %v", m.Dir, err)
	}
	return nil
}

// installed are this machine's easl-session.exe binaries: the colocated one beside easld.exe
// first, then any on PATH.
func installed() []string {
	var places []string
	seen := map[string]bool{}
	add := func(path string) {
		if path == "" {
			return
		}
		clean := filepath.Clean(path)
		key := strings.ToLower(clean)
		if seen[key] {
			return
		}
		info, err := os.Stat(clean)
		if err != nil || info.IsDir() {
			return
		}
		seen[key] = true
		places = append(places, clean)
	}
	if self, err := os.Executable(); err == nil {
		add(filepath.Join(filepath.Dir(self), "easl-session.exe"))
	}
	if path, err := exec.LookPath("easl-session.exe"); err == nil {
		add(path)
	}
	return places
}

func configureCmd(cmd *exec.Cmd, input *os.File) {
	if input != nil {
		cmd.Stdin = input
	}
	cmd.SysProcAttr = &syscall.SysProcAttr{
		HideWindow:    true,
		CreationFlags: windows.CREATE_NO_WINDOW,
	}
}

// createSession runs `easl-session.exe create [--labels k=v...] [--shell <shell>] [--after-shell]
// NAME [command...]`, passing Windows program arguments directly as argv (not a POSIX shell
// string). When a command is given, `--after-shell` drops into the interactive shell after it
// exits. easl-session.exe returns only after the session is ready.
func (m *Manager) createSession(name, labels, cwd string, env, reqCommand []string, _, _ string) error {
	args := []string{"create"}
	if labels != "" {
		args = append(args, "--labels", labels)
	}
	if m.Shell != "" {
		args = append(args, "--shell", m.Shell)
	}
	if len(reqCommand) > 0 {
		args = append(args, "--after-shell")
	}
	args = append(args, name)
	args = append(args, reqCommand...)
	out, err := m.runInput(m.timeout(), cwd, env, nil, args...)
	if err != nil {
		return failure("unavailable", "easl-session couldn't start %s: %s", name, describe(err, out))
	}
	return nil
}
