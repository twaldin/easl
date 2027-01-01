//go:build !windows

package server

import (
	"net"
	"os"
	"runtime"
	"sync"
	"syscall"
)

const socketRefused = syscall.ECONNREFUSED

// sunPathMax includes the NUL on the end of a sockaddr_un path.
func sunPathMax() int {
	if runtime.GOOS == "linux" {
		return 108
	}
	return 104
}

func socketDirectory(path string) (*os.File, error) {
	return nil, os.MkdirAll(path, 0o700)
}

var umaskMu sync.Mutex

// Bind privately from the start; chmod after bind would leave a window of access.
func listenPrivate(path string) (*net.UnixListener, error) {
	umaskMu.Lock()
	defer umaskMu.Unlock()
	old := syscall.Umask(0o177)
	defer syscall.Umask(old)
	return net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
}
