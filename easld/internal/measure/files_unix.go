//go:build linux || darwin

package measure

import (
	"fmt"
	"os"

	"golang.org/x/sys/unix"
)

func openLocalFile(path string) (*os.File, error) {
	return os.OpenFile(path, os.O_RDONLY|unix.O_NONBLOCK|unix.O_NOCTTY, 0)
}

func validFilePath(string) bool { return true }

func imageFileState(f *os.File) (imageState, error) {
	var st unix.Stat_t
	if err := unix.Fstat(int(f.Fd()), &st); err != nil {
		return imageState{}, err
	}
	return imageState{
		volume: uint64(st.Dev), idLow: st.Ino, size: st.Size,
		modified: st.Mtim.Sec*1_000_000_000 + st.Mtim.Nsec,
		changed:  st.Ctim.Sec*1_000_000_000 + st.Ctim.Nsec,
		regular:  st.Mode&unix.S_IFMT == unix.S_IFREG,
	}, nil
}

func (st imageState) stamp() string {
	return fmt.Sprintf("%d:%d:%d:%d:%d", st.volume, st.idLow, st.size, st.modified, st.changed)
}
