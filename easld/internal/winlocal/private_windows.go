// Package winlocal protects the Windows files and sockets used for local IPC.
package winlocal

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"unsafe"

	"golang.org/x/sys/windows"
)

func MakePrivateDir(path string) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return err
	}
	name, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return err
	}
	user, err := windows.GetCurrentProcessToken().GetTokenUser()
	if err != nil {
		return err
	}
	sid := user.User.Sid.String()
	sd, err := windows.SecurityDescriptorFromString("O:" + sid + "D:P(A;OICI;FA;;;" + sid + ")(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")
	if err != nil {
		return err
	}
	sa := windows.SecurityAttributes{SecurityDescriptor: sd}
	sa.Length = uint32(unsafe.Sizeof(sa))
	if err := windows.CreateDirectory(name, &sa); err != nil && !errors.Is(err, windows.ERROR_ALREADY_EXISTS) {
		return &os.PathError{Op: "mkdir private", Path: path, Err: err}
	}
	return PrivateDir(path)
}

func PrivateDir(path string) error {
	dir, err := HoldDir(path)
	if err != nil {
		return err
	}
	return dir.Close()
}

// HoldDir denies rename and deletion while the caller uses names within the directory.
func HoldDir(path string) (*os.File, error) {
	return private(path, os.ModeDir)
}

// HoldSocket pins a private AF_UNIX pathname during connection setup.
func HoldSocket(path string) (*os.File, error) {
	return private(path, os.ModeSocket)
}

func PrivateFile(path string) error {
	file, err := private(path, 0)
	if err != nil {
		return err
	}
	return file.Close()
}

func private(path string, kind os.FileMode) (*os.File, error) {
	name, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return nil, err
	}
	h, err := windows.CreateFile(name, windows.READ_CONTROL|windows.FILE_READ_ATTRIBUTES, windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE,
		nil, windows.OPEN_EXISTING, windows.FILE_FLAG_BACKUP_SEMANTICS|windows.FILE_FLAG_OPEN_REPARSE_POINT, 0)
	if err != nil {
		return nil, &os.PathError{Op: "open private", Path: path, Err: err}
	}
	if err := validate(h, kind); err != nil {
		windows.CloseHandle(h)
		return nil, &os.PathError{Op: "validate private", Path: path, Err: err}
	}
	return os.NewFile(uintptr(h), path), nil
}

func validateKind(h windows.Handle, kind os.FileMode) error {
	var info struct{ attrs, tag uint32 }
	if err := windows.GetFileInformationByHandleEx(h, windows.FileAttributeTagInfo, (*byte)(unsafe.Pointer(&info)), uint32(unsafe.Sizeof(info))); err != nil {
		return err
	}
	switch {
	case info.attrs&windows.FILE_ATTRIBUTE_DIRECTORY != 0 && info.attrs&windows.FILE_ATTRIBUTE_REPARSE_POINT == 0:
		if kind != os.ModeDir {
			return errors.New("expected a file, not a directory")
		}
	case info.tag == 0x80000023: // IO_REPARSE_TAG_AF_UNIX
		if kind != os.ModeSocket {
			return errors.New("expected an ordinary file, not a socket")
		}
	case info.attrs&(windows.FILE_ATTRIBUTE_DIRECTORY|windows.FILE_ATTRIBUTE_REPARSE_POINT) != 0 || kind != 0:
		return errors.New("unexpected file type")
	}
	return nil
}

func validate(h windows.Handle, kind os.FileMode) error {
	if err := validateKind(h, kind); err != nil {
		return err
	}
	user, err := windows.GetCurrentProcessToken().GetTokenUser()
	if err != nil {
		return err
	}
	sd, err := windows.GetSecurityInfo(h, windows.SE_FILE_OBJECT, windows.OWNER_SECURITY_INFORMATION|windows.DACL_SECURITY_INFORMATION)
	if err != nil {
		return err
	}
	owner, _, err := sd.Owner()
	if err != nil {
		return err
	}
	// Files created by an elevated process can have the Administrators group as their owner.
	if !owner.Equals(user.User.Sid) && !(kind != os.ModeDir && owner.IsWellKnown(windows.WinBuiltinAdministratorsSid)) {
		return errors.New("not owned by the current user")
	}
	dacl, _, err := sd.DACL()
	if err != nil {
		return err
	}
	if dacl == nil || dacl.AceCount == 0 {
		return errors.New("missing private access rules")
	}
	for i := range uint32(dacl.AceCount) {
		var ace *windows.ACCESS_ALLOWED_ACE
		if err := windows.GetAce(dacl, i, &ace); err != nil {
			return err
		}
		switch ace.Header.AceType {
		case windows.ACCESS_DENIED_ACE_TYPE:
			continue
		case windows.ACCESS_ALLOWED_ACE_TYPE:
			sid := (*windows.SID)(unsafe.Pointer(&ace.SidStart))
			if sid.Equals(user.User.Sid) || sid.IsWellKnown(windows.WinLocalSystemSid) || sid.IsWellKnown(windows.WinBuiltinAdministratorsSid) {
				continue
			}
		}
		return fmt.Errorf("access rule %d is outside the current user, SYSTEM, and Administrators", i+1)
	}
	return nil
}
