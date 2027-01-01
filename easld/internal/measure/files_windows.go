package measure

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"unsafe"

	"golang.org/x/sys/windows"
)

func openLocalFile(path string) (*os.File, error) {
	if !validFilePath(path) {
		return nil, ErrNotRegular
	}
	return os.Open(path)
}

func validFilePath(path string) bool {
	volume := filepath.VolumeName(path)
	if volume != "" {
		if len(volume) != 2 || volume[1] != ':' || !filepath.IsAbs(path) {
			return false
		}
		drive := volume[0]
		if !(drive >= 'A' && drive <= 'Z' || drive >= 'a' && drive <= 'z') {
			return false
		}
		path = path[len(volume):]
	} else if strings.HasPrefix(path, "/") || strings.HasPrefix(path, `\`) {
		return false
	}
	for part := range strings.SplitSeq(filepath.ToSlash(path), "/") {
		if part == "" || part == "." || part == ".." {
			continue
		}
		if !filepath.IsLocal(part) || strings.HasSuffix(part, ".") || strings.HasSuffix(part, " ") || strings.ContainsAny(part, `<>:"|?*`) {
			return false
		}
		// Keep the same policy on Windows versions that accept device names with extensions.
		if stem, _, dotted := strings.Cut(part, "."); dotted && stem != "" && !filepath.IsLocal(strings.TrimRight(stem, " ")) {
			return false
		}
		for _, r := range part {
			if r < 32 {
				return false
			}
		}
	}
	return true
}

func openNoFollow(path string) (*os.File, error) {
	if !filepath.IsAbs(path) || !validFilePath(path) {
		return nil, syscall.ELOOP
	}
	path = StandardPath(path)
	if len(path) == 3 { // Drive root, not a file.
		return nil, syscall.ENOENT
	}

	// Resolve the drive letter, not a Win32 file path. SUBST, network drives, and device
	// namespaces are not local volume roots and must not introduce hidden path components.
	var target [windows.MAX_PATH]uint16
	drive := [3]uint16{uint16(path[0]), ':'}
	if _, err := windows.QueryDosDevice(&drive[0], &target[0], uint32(len(target))); err != nil {
		return nil, err
	}
	device := windows.UTF16ToString(target[:])
	volume, ok := strings.CutPrefix(device, `\Device\HarddiskVolume`)
	if !ok || volume == "" || strings.IndexFunc(volume, func(r rune) bool { return r < '0' || r > '9' }) >= 0 {
		return nil, syscall.ELOOP
	}

	dir, err := openNoReparse(0, device+`\`, true)
	if err != nil {
		return nil, err
	}
	components := path[3:]
	for {
		name, rest, intermediate := strings.Cut(components, `\`)
		next, err := openNoReparse(dir, name, intermediate)
		windows.CloseHandle(dir)
		if err != nil {
			return nil, err
		}
		if !intermediate {
			return os.NewFile(uintptr(next), path), nil
		}
		dir, components = next, rest
	}
}

func openNoReparse(parent windows.Handle, name string, directory bool) (windows.Handle, error) {
	ntName, err := windows.NewNTUnicodeString(name)
	if err != nil {
		return 0, err
	}
	attrs := windows.OBJECT_ATTRIBUTES{
		Length: uint32(unsafe.Sizeof(windows.OBJECT_ATTRIBUTES{})), RootDirectory: parent,
		ObjectName: ntName, Attributes: windows.OBJ_CASE_INSENSITIVE | windows.OBJ_DONT_REPARSE,
	}
	access := uint32(windows.FILE_READ_ATTRIBUTES | windows.SYNCHRONIZE | windows.FILE_READ_DATA)
	flags := uint32(windows.FILE_OPEN_REPARSE_POINT | windows.FILE_SYNCHRONOUS_IO_NONALERT)
	if directory {
		access = windows.FILE_READ_ATTRIBUTES | windows.SYNCHRONIZE | windows.FILE_TRAVERSE
		flags |= windows.FILE_DIRECTORY_FILE
	}
	var handle windows.Handle
	var status windows.IO_STATUS_BLOCK
	const share = windows.FILE_SHARE_READ | windows.FILE_SHARE_WRITE | windows.FILE_SHARE_DELETE
	if err := windows.NtCreateFile(&handle, access, &attrs, &status, nil, 0, share, windows.FILE_OPEN, flags, 0, 0); err != nil {
		switch err {
		case windows.STATUS_REPARSE_POINT_ENCOUNTERED, windows.STATUS_NOT_A_DIRECTORY,
			windows.STATUS_REPARSE_POINT_NOT_RESOLVED, windows.STATUS_IO_REPARSE_TAG_NOT_HANDLED:
			return 0, syscall.ELOOP
		case windows.STATUS_OBJECT_NAME_NOT_FOUND, windows.STATUS_OBJECT_PATH_NOT_FOUND:
			return 0, os.ErrNotExist
		}
		return 0, err
	}
	var tag [2]uint32 // FILE_ATTRIBUTE_TAG_INFO
	if err := windows.GetFileInformationByHandleEx(handle, windows.FileAttributeTagInfo, (*byte)(unsafe.Pointer(&tag)), uint32(unsafe.Sizeof(tag))); err != nil {
		windows.CloseHandle(handle)
		return 0, err
	}
	// OPEN_REPARSE_POINT makes the handle name the reparse object, even for tags
	// whose filesystem driver would otherwise open it without reporting a reparse.
	if tag[0]&windows.FILE_ATTRIBUTE_REPARSE_POINT != 0 {
		windows.CloseHandle(handle)
		return 0, syscall.ELOOP
	}
	return handle, nil
}

func imageFileState(f *os.File) (imageState, error) {
	h := windows.Handle(f.Fd())
	var st windows.ByHandleFileInformation
	if err := windows.GetFileInformationByHandle(h, &st); err != nil {
		return imageState{}, err
	}
	if st.FileAttributes&windows.FILE_ATTRIBUTE_DIRECTORY != 0 {
		return imageState{}, nil
	}
	var id struct {
		volume, low, high uint64 // FILE_ID_INFO includes the full 128-bit file ID.
	}
	if err := windows.GetFileInformationByHandleEx(h, windows.FileIdInfo, (*byte)(unsafe.Pointer(&id)), uint32(unsafe.Sizeof(id))); err != nil {
		return imageState{}, err
	}
	var times struct {
		created, accessed, modified, changed int64
		attributes, padding                  uint32
	}
	if err := windows.GetFileInformationByHandleEx(h, windows.FileBasicInfo, (*byte)(unsafe.Pointer(&times)), uint32(unsafe.Sizeof(times))); err != nil {
		return imageState{}, err
	}
	return imageState{
		volume: id.volume, idLow: id.low, idHigh: id.high,
		size:     int64(st.FileSizeHigh)<<32 | int64(st.FileSizeLow),
		modified: times.modified, changed: times.changed, regular: true,
	}, nil
}

func (st imageState) stamp() string {
	return fmt.Sprintf("%d:%016x%016x:%d:%d:%d", st.volume, st.idHigh, st.idLow, st.size, st.modified, st.changed)
}
