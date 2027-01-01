//go:build !windows

package zmxtest

import (
	"os"
	"path/filepath"
)

// Install writes Script as `dir/zmx` and returns its path.
func Install(dir string) (string, error) {
	path := filepath.Join(dir, "zmx")
	return path, os.WriteFile(path, []byte(Script), 0o755)
}
