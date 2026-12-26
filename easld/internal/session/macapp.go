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
//
// `from` becomes a link to `to`: apps from before that show this Mac's boards from another machine
// (Easl Desktop to 0.3.2, easl.app) look for every session there, also for those that start later.
// What else was in it, zmx's logs, goes along.
func Move(from, to string) error {
	if err := os.MkdirAll(filepath.Join(to, "logs"), 0o700); err != nil {
		return err
	}
	info, err := os.Lstat(from)
	if errors.Is(err, fs.ErrNotExist) {
		return os.Symlink(to, from)
	}
	if err != nil {
		return err
	}
	if info.Mode().Type() == fs.ModeSymlink {
		if old, err := os.Readlink(from); err != nil || old == to {
			return err
		}
		// The home came from another Mac, whose temporary directory was another one.
		if err := os.Remove(from); err != nil {
			return err
		}
		return os.Symlink(to, from)
	}
	entries, err := os.ReadDir(from)
	if err != nil {
		return err
	}
	stays := false
	for _, entry := range entries {
		if entry.Type() != fs.ModeSocket {
			continue
		}
		target := filepath.Join(to, entry.Name())
		if _, err := os.Lstat(target); !strings.HasPrefix(entry.Name(), Prefix) || !errors.Is(err, fs.ErrNotExist) {
			stays = true
		} else if err := os.Rename(filepath.Join(from, entry.Name()), target); err != nil {
			return err
		}
	}
	if stays {
		return nil
	}
	rest, err := os.MkdirTemp(filepath.Join(to, "logs"), "before-")
	if err != nil {
		return err
	}
	if err := os.Rename(from, filepath.Join(rest, "zmx")); err != nil {
		return err
	}
	return os.Symlink(to, from)
}
