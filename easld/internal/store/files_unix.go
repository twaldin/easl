//go:build unix

package store

import (
	"errors"
	"io/fs"
	"os"
	"syscall"

	"golang.org/x/sys/unix"
)

func stampOf(f *os.File) (fileStamp, error) {
	conn, err := f.SyscallConn()
	if err != nil {
		return fileStamp{}, err
	}
	var st unix.Stat_t
	if controlErr := conn.Control(func(fd uintptr) { err = unix.Fstat(int(fd), &st) }); controlErr != nil {
		return fileStamp{}, controlErr
	}
	return fileStamp{dev: uint64(st.Dev), ino: uint64(st.Ino), ctime: st.Ctim.Nano()}, err
}

func stampAt(path string, follow bool) (fileStamp, error) {
	stat := unix.Lstat
	if follow {
		stat = unix.Stat
	}
	var st unix.Stat_t
	err := stat(path, &st)
	return fileStamp{dev: uint64(st.Dev), ino: uint64(st.Ino), ctime: st.Ctim.Nano()}, err
}

func matchesMoveIdentity(_ string, info fs.FileInfo, m *backupMove) (bool, error) {
	st, ok := info.Sys().(*syscall.Stat_t)
	return ok && uint64(st.Dev) == m.Dev && uint64(st.Ino) == m.Ino, nil
}

func openNoFollow(path string) (*os.File, error) {
	return os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
}

var regularInfoAt = os.Lstat

func pathIdentity(root string) string { return Standardized(root) }

// isFolder reports a directory without following a symlink at path.
func isFolder(path string) bool {
	info, err := os.Lstat(path)
	return err == nil && info.IsDir()
}

// openRegular opens the regular file at path, never through a symbolic link, and its file info:
// fs.ErrNotExist when nothing is there, errNotRegular when something else is, which it doesn't
// open (os.Lstat), or once another file took its place as it opened (O_NOFOLLOW, then Fstat).
func openRegular(path string) (*os.File, fs.FileInfo, error) {
	before, err := os.Lstat(path)
	if err != nil {
		return nil, nil, err
	}
	if !before.Mode().IsRegular() {
		return nil, nil, errNotRegular
	}
	f, err := openFile(path)
	if errors.Is(err, syscall.ELOOP) {
		return nil, nil, errNotRegular
	}
	if err != nil {
		return nil, nil, err
	}
	info, err := f.Stat()
	if err == nil && (!info.Mode().IsRegular() || !os.SameFile(before, info)) {
		err = errNotRegular
	}
	if err != nil {
		f.Close()
		return nil, nil, err
	}
	return f, info, nil
}

// openBoardFile follows symlinks to regular files without waiting on a FIFO.
func openBoardFile(path string, version *boardFileVersion) (*os.File, fs.FileInfo, error) {
	if version != nil {
		entry, err := stampAt(path, false)
		if err != nil {
			return nil, nil, err
		}
		version.entry = entry
	}
	f, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NONBLOCK, 0)
	if err != nil {
		if errors.Is(err, fs.ErrNotExist) {
			// Open also reports ENOENT when the name is a dangling symlink.
			if _, lerr := os.Lstat(path); lerr == nil {
				return nil, nil, errNotRegular
			} else {
				return nil, nil, lerr
			}
		}
		return nil, nil, err
	}
	info, err := f.Stat()
	if err == nil && !info.Mode().IsRegular() {
		err = errNotRegular
	}
	if err == nil && version != nil {
		version.target, err = stampOf(f)
	}
	if err != nil {
		f.Close()
		return nil, nil, err
	}
	return f, info, nil
}

// syncDir makes what was renamed, linked or unlinked in dir durable: a rename that must land
// before a file moves (a pending run's) is on disk when the move starts, and a file's link into
// BackupFolder before the file leaves the store.
func syncDir(dir string) error {
	f, err := os.Open(dir)
	if err != nil {
		return err
	}
	err = fsync(f)
	if closeErr := f.Close(); err == nil {
		err = closeErr
	}
	return err
}
