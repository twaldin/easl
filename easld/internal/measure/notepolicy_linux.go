package measure

import (
	"os"
	"strings"

	"golang.org/x/sys/unix"
)

func openNoFollow(path string) (*os.File, error) {
	path = StandardPath(path)
	if !strings.HasPrefix(path, "/") || path == "/" {
		return nil, unix.ELOOP
	}
	parts := strings.Split(path[1:], "/")
	const directory = unix.O_PATH | unix.O_DIRECTORY | unix.O_NOFOLLOW | unix.O_CLOEXEC
	dir, err := unix.Open("/", directory, 0)
	if err != nil {
		return nil, err
	}
	for _, component := range parts[:len(parts)-1] {
		if component == "" || component == "." || component == ".." {
			unix.Close(dir)
			return nil, unix.ELOOP
		}
		next, err := unix.Openat(dir, component, directory, 0)
		unix.Close(dir)
		if err != nil {
			return nil, err
		}
		dir = next
	}
	last := parts[len(parts)-1]
	if last == "" || last == "." || last == ".." {
		unix.Close(dir)
		return nil, unix.ELOOP
	}
	fd, err := unix.Openat(dir, last, unix.O_RDONLY|unix.O_NOFOLLOW|unix.O_NONBLOCK|unix.O_CLOEXEC, 0)
	unix.Close(dir)
	if err != nil {
		return nil, err
	}
	return os.NewFile(uintptr(fd), path), nil
}
