//go:build linux || darwin

package measure

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"syscall"
)

type gitProcess struct{ cmd *exec.Cmd }

func startGit(cmd *exec.Cmd, out, stderr *os.File) (gitProcess, error) {
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	cmd.Stdout, cmd.Stderr = out, stderr
	return gitProcess{cmd}, cmd.Start()
}

func (p gitProcess) kill() { signalGroup(p.cmd.Process.Pid) }

func (p gitProcess) wait(ctx context.Context, killed bool, kill func()) (int, error) {
	pid := p.cmd.Process.Pid
	exited := make(chan bool, 1)
	go func() { exited <- awaitExit(pid) }()
	select {
	case observed := <-exited:
		if !observed {
			pollExit(ctx, pid, killed, kill)
		}
	case <-ctx.Done():
		kill()
		if !<-exited {
			pollExit(ctx, pid, killed, kill)
		}
	}
	err := p.cmd.Wait()
	var exit *exec.ExitError
	if errors.As(err, &exit) {
		return exit.ExitCode(), nil
	}
	return 0, err
}

// The child is still unreaped, so its process group ID cannot have been reused.
var signalGroup = func(pid int) { syscall.Kill(-pid, syscall.SIGKILL) }

var awaitExit = observeExit
