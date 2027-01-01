package main

import (
	"io"
	"io/fs"
	"net"
	"os"
	"path/filepath"
	"syscall"
	"time"

	"github.com/twaldin/easl/easld/internal/winlocal"
	"golang.org/x/sys/windows"
)

func platformHome() string {
	if state := os.Getenv("LOCALAPPDATA"); state != "" {
		return filepath.Join(state, "easl")
	}
	user, _ := os.UserHomeDir()
	return filepath.Join(user, "AppData", "Local", "easl")
}

func makeHome(path string) error { return winlocal.MakePrivateDir(path) }

const errInstanceBusy = windows.ERROR_LOCK_VIOLATION

func lockInstanceFile(file *os.File) error {
	// Windows enforces the byte-range lock on reads. Keep the PID below it readable.
	return windows.LockFileEx(windows.Handle(file.Fd()), windows.LOCKFILE_EXCLUSIVE_LOCK|windows.LOCKFILE_FAIL_IMMEDIATELY,
		0, 1, 0, &windows.Overlapped{Offset: lockPIDBytes})
}

func watchParent(signals chan<- os.Signal) (func(), error) {
	parent, err := windows.OpenProcess(windows.SYNCHRONIZE, false, uint32(os.Getppid()))
	if err != nil {
		return nil, err
	}
	done := make(chan struct{})
	go func() {
		defer windows.CloseHandle(parent)
		tick := time.NewTicker(time.Second)
		defer tick.Stop()
		for {
			event, err := windows.WaitForSingleObject(parent, 0)
			if err != nil || event != uint32(windows.WAIT_TIMEOUT) {
				select {
				case signals <- syscall.SIGTERM:
				case <-done:
				}
				return
			}
			select {
			case <-done:
				return
			case <-tick.C:
			}
		}
	}()
	return func() { close(done) }, nil
}

func pasteDirectoryName() string { return "easl-paste" }

func privatePasteDirectory(path string, info fs.FileInfo) bool {
	return info.IsDir() && winlocal.PrivateDir(path) == nil
}

func relayStdio(path string, in io.Reader, out io.Writer) error {
	conn, err := dialPrivate(path)
	if err != nil {
		return err
	}
	return copySocket(conn, in, out)
}

func dialPrivate(path string) (*net.UnixConn, error) {
	dir, err := winlocal.HoldDir(filepath.Dir(path))
	if err != nil {
		return nil, err
	}
	defer dir.Close()
	socket, err := winlocal.HoldSocket(path)
	if err != nil {
		return nil, err
	}
	defer socket.Close()
	conn, err := net.DialTimeout("unix", path, 3*time.Second)
	if err != nil {
		return nil, err
	}
	return conn.(*net.UnixConn), nil
}
