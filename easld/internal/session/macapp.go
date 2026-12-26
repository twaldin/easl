package session

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

// MacAppDir is where the Mac app keeps the sessions of its default home: zmx's own directory for
// an app in the user's login session (`$TMPDIR/zmx-<uid>`). An easld on that home keeps them there
// too, so that each finds what the other started, and neither starts it a second time.
func MacAppDir() (string, error) {
	out, err := exec.Command("/usr/bin/getconf", "DARWIN_USER_TEMP_DIR").Output()
	temp := strings.TrimSpace(string(out))
	if err != nil || !filepath.IsAbs(temp) {
		return "", fmt.Errorf("can't find the user's temporary directory, where the Mac app's terminals run: %q (%v)", temp, err)
	}
	return filepath.Join(temp, fmt.Sprintf("zmx-%d", os.Getuid())), nil
}

// Move takes the sessions of `from`, where an earlier easld kept them, to `to`. They keep running:
// a socket answers wherever its file goes. One whose name `to` has already stays.
func Move(from, to string) error {
	entries, err := os.ReadDir(from)
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	for _, entry := range entries {
		if entry.Type() != fs.ModeSocket || !strings.HasPrefix(entry.Name(), Prefix) {
			continue
		}
		if err = os.MkdirAll(to, 0o700); err != nil {
			break
		}
		target := filepath.Join(to, entry.Name())
		if _, taken := os.Lstat(target); errors.Is(taken, fs.ErrNotExist) {
			err = errors.Join(err, os.Rename(filepath.Join(from, entry.Name()), target))
		}
	}
	return err
}
