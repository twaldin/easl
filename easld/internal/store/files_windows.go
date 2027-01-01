package store

import (
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"unsafe"

	"golang.org/x/sys/windows"
)

func pathIdentity(root string) string {
	if root == "" {
		return ""
	}
	return realPath(Standardized(root))
}

const nonRegularAttributes = windows.FILE_ATTRIBUTE_DIRECTORY | windows.FILE_ATTRIBUTE_REPARSE_POINT | windows.FILE_ATTRIBUTE_DEVICE

type fileBasicInfo struct {
	creationTime, lastAccessTime, lastWriteTime, changeTime int64
	attributes, _                                           uint32
}

func basicInfo(h windows.Handle) (fileBasicInfo, error) {
	var info fileBasicInfo
	err := windows.GetFileInformationByHandleEx(h, windows.FileBasicInfo, (*byte)(unsafe.Pointer(&info)), uint32(unsafe.Sizeof(info)))
	return info, err
}

func stampHandle(h windows.Handle) (fileStamp, error) {
	basic, err := basicInfo(h)
	if err != nil {
		return fileStamp{}, err
	}
	if basic.attributes&nonRegularAttributes != 0 {
		return fileStamp{}, errNotRegular
	}
	var id struct {
		volume uint64
		file   [2]uint64
	}
	if err := windows.GetFileInformationByHandleEx(h, windows.FileIdInfo, (*byte)(unsafe.Pointer(&id)), uint32(unsafe.Sizeof(id))); err != nil {
		return fileStamp{}, err
	}
	if id.file[1] != 0 {
		return fileStamp{}, errors.New("file ID does not fit the store's 64-bit identity")
	}
	const unixEpoch = 116444736000000000 // 100 ns ticks since 1601
	return fileStamp{dev: id.volume, ino: id.file[0], ctime: (basic.changeTime - unixEpoch) * 100}, nil
}

func stampOf(f *os.File) (fileStamp, error) {
	conn, err := f.SyscallConn()
	if err != nil {
		return fileStamp{}, err
	}
	var stamp fileStamp
	if controlErr := conn.Control(func(fd uintptr) { stamp, err = stampHandle(windows.Handle(fd)) }); controlErr != nil {
		return fileStamp{}, controlErr
	}
	return stamp, err
}

func stampAt(path string, _ bool) (fileStamp, error) {
	h, err := openStoreHandle(path, windows.FILE_READ_ATTRIBUTES, windows.FILE_NON_DIRECTORY_FILE)
	if err != nil {
		return fileStamp{}, err
	}
	defer windows.CloseHandle(h)
	return stampHandle(h)
}

func matchesMoveIdentity(path string, _ fs.FileInfo, m *backupMove) (bool, error) {
	stamp, err := stampAt(path, false)
	if errors.Is(err, fs.ErrNotExist) || errors.Is(err, errNotRegular) {
		return false, nil
	}
	return stamp.dev == m.Dev && stamp.ino == m.Ino, err
}

func openStoreHandle(path string, access, options uint32) (windows.Handle, error) {
	abs, err := filepath.Abs(path)
	if err != nil {
		return windows.InvalidHandle, err
	}
	abs = strings.TrimPrefix(abs, `\\?\`)
	// Only filesystem paths on a drive, not device names, UNC paths, or alternate streams.
	if volume := filepath.VolumeName(abs); len(volume) != 2 || volume[1] != ':' || strings.Contains(abs[2:], ":") {
		return windows.InvalidHandle, errNotRegular
	}
	name, err := windows.NewNTUnicodeString(`\??\` + abs)
	if err != nil {
		return windows.InvalidHandle, err
	}
	attrs := windows.OBJECT_ATTRIBUTES{
		ObjectName: name,
		Attributes: windows.OBJ_CASE_INSENSITIVE | windows.OBJ_DONT_REPARSE,
	}
	attrs.Length = uint32(unsafe.Sizeof(attrs))
	var h windows.Handle
	err = windows.NtCreateFile(&h, access|windows.SYNCHRONIZE, &attrs, &windows.IO_STATUS_BLOCK{}, nil, 0,
		windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE|windows.FILE_SHARE_DELETE, windows.FILE_OPEN,
		options|windows.FILE_OPEN_REPARSE_POINT|windows.FILE_SYNCHRONOUS_IO_NONALERT, 0, 0)
	switch err {
	case nil:
		return h, nil
	case windows.STATUS_REPARSE_POINT_ENCOUNTERED, windows.STATUS_FILE_IS_A_DIRECTORY:
		return windows.InvalidHandle, errNotRegular
	default:
		if status, ok := err.(windows.NTStatus); ok {
			err = status.Errno()
		}
		return windows.InvalidHandle, &os.PathError{Op: "open", Path: path, Err: err}
	}
}

func openNoFollow(path string) (*os.File, error) {
	return openRegularHandle(path, windows.FILE_GENERIC_READ)
}

func openRegularHandle(path string, access uint32) (*os.File, error) {
	h, err := openStoreHandle(path, access, windows.FILE_NON_DIRECTORY_FILE)
	if err != nil {
		return nil, err
	}
	kind, err := windows.GetFileType(h)
	if err == nil && kind != windows.FILE_TYPE_DISK {
		err = errNotRegular
	}
	if err == nil {
		var info fileBasicInfo
		info, err = basicInfo(h)
		if err == nil && info.attributes&nonRegularAttributes != 0 {
			err = errNotRegular
		}
	}
	if err != nil {
		windows.CloseHandle(h)
		return nil, err
	}
	return os.NewFile(uintptr(h), path), nil
}

func regularInfoAt(path string) (fs.FileInfo, error) {
	f, err := openRegularHandle(path, windows.FILE_READ_ATTRIBUTES)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	return f.Stat()
}

func openRegular(path string) (*os.File, fs.FileInfo, error) {
	f, err := openFile(path)
	if err != nil {
		return nil, nil, err
	}
	info, err := f.Stat()
	if err != nil {
		f.Close()
		return nil, nil, err
	}
	return f, info, nil
}

func openBoardFile(path string, version *boardFileVersion) (*os.File, fs.FileInfo, error) {
	f, info, err := openRegular(path)
	if err != nil || version == nil {
		return f, info, err
	}
	stamp, err := stampOf(f)
	if err != nil {
		f.Close()
		return nil, nil, err
	}
	*version = boardFileVersion{entry: stamp, target: stamp}
	return f, info, nil
}

func isFolder(path string) bool {
	h, err := openStoreHandle(path, windows.FILE_READ_ATTRIBUTES, windows.FILE_DIRECTORY_FILE)
	if err != nil {
		return false
	}
	defer windows.CloseHandle(h)
	info, err := basicInfo(h)
	return err == nil && info.attributes&windows.FILE_ATTRIBUTE_REPARSE_POINT == 0
}

func syncDir(dir string) error {
	// FlushFileBuffers needs write access even when the handle is a directory.
	h, err := openStoreHandle(dir, windows.FILE_GENERIC_WRITE|windows.FILE_READ_ATTRIBUTES,
		windows.FILE_DIRECTORY_FILE|windows.FILE_OPEN_FOR_BACKUP_INTENT)
	if err != nil {
		return err
	}
	info, err := basicInfo(h)
	if err != nil || info.attributes&windows.FILE_ATTRIBUTE_REPARSE_POINT != 0 {
		windows.CloseHandle(h)
		if err == nil {
			err = errNotRegular
		}
		return err
	}
	f := os.NewFile(uintptr(h), dir)
	err = fsync(f)
	if closeErr := f.Close(); err == nil {
		err = closeErr
	}
	return err
}
