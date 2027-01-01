//go:build !windows

package main

import (
	"io"
	"io/fs"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"syscall"
	"time"
)

func platformHome() string {
	if runtime.GOOS == "darwin" {
		return macAppHome()
	}
	if state := os.Getenv("XDG_STATE_HOME"); state != "" {
		return filepath.Join(state, "easl")
	}
	user, _ := os.UserHomeDir()
	return filepath.Join(user, ".local", "state", "easl")
}

func makeHome(path string) error { return os.MkdirAll(path, 0o700) }

const errInstanceBusy = syscall.EWOULDBLOCK

func lockInstanceFile(file *os.File) error {
	return syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
}

func watchParent(signals chan<- os.Signal) (func(), error) {
	parent := os.Getppid()
	done := make(chan struct{})
	go func() {
		tick := time.NewTicker(time.Second)
		defer tick.Stop()
		for parent != 1 && os.Getppid() == parent {
			select {
			case <-done:
				return
			case <-tick.C:
			}
		}
		select {
		case signals <- syscall.SIGTERM:
		case <-done:
		}
	}()
	return func() { close(done) }, nil
}

func pasteDirectoryName() string { return "easl-paste-" + strconv.Itoa(os.Getuid()) }

func privatePasteDirectory(_ string, info fs.FileInfo) bool {
	owner, ok := info.Sys().(*syscall.Stat_t)
	return info.IsDir() && info.Mode().Perm()&0o077 == 0 && ok && int(owner.Uid) == os.Getuid()
}

func relayStdio(path string, in io.Reader, out io.Writer) error {
	conn, err := net.DialTimeout("unix", path, 3*time.Second)
	if err != nil {
		return err
	}
	return copySocket(conn.(*net.UnixConn), in, out)
}
