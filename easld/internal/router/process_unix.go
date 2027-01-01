//go:build !windows

package router

import (
	"errors"
	"math"
	"path/filepath"
	"syscall"
)

func absoluteHostPath(path string) bool { return filepath.IsAbs(path) }

func processLives(pid int) bool {
	if pid < 1 || pid > math.MaxInt32 {
		return false
	}
	err := syscall.Kill(pid, 0)
	return err == nil || errors.Is(err, syscall.EPERM)
}
