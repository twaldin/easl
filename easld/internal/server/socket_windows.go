package server

import (
	"net"
	"os"

	"github.com/twaldin/easl/easld/internal/winlocal"
	"golang.org/x/sys/windows"
)

const socketRefused = windows.WSAECONNREFUSED

func sunPathMax() int { return 108 }

func socketDirectory(path string) (*os.File, error) {
	if err := winlocal.MakePrivateDir(path); err != nil {
		return nil, err
	}
	return winlocal.HoldDir(path)
}

func listenPrivate(path string) (*net.UnixListener, error) {
	// The socket inherits the owner's ACL. Check it before accepting any connection.
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		return nil, err
	}
	socket, err := winlocal.HoldSocket(path)
	if err != nil {
		listener.Close()
		return nil, err
	}
	socket.Close()
	return listener, nil
}
