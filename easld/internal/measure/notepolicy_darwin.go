package measure

import (
	"os"
	"path/filepath"

	"golang.org/x/sys/unix"
)

func openNoFollow(path string) (*os.File, error) {
	path = StandardPath(path)
	if !filepath.IsAbs(path) || path == "/" {
		return nil, unix.ELOOP
	}
	fd, err := unix.Open(path, unix.O_RDONLY|unix.O_NOFOLLOW_ANY|unix.O_NONBLOCK|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	return os.NewFile(uintptr(fd), path), nil
}
