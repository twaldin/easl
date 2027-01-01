package router

import (
	"errors"
	"math"
	"path/filepath"
	"strings"

	"golang.org/x/sys/windows"
)

func absoluteHostPath(path string) bool {
	if !filepath.IsAbs(path) {
		return false
	}
	volume := filepath.VolumeName(path)
	if len(volume) != 2 || volume[1] != ':' {
		return false
	}
	tail := strings.TrimLeft(path[len(volume):], `/\`)
	return tail == "" || filepath.IsLocal(tail)
}

func processLives(pid int) bool {
	if pid < 1 || pid > math.MaxInt32 {
		return false
	}
	h, err := windows.OpenProcess(windows.SYNCHRONIZE, false, uint32(pid))
	if err != nil {
		return errors.Is(err, windows.ERROR_ACCESS_DENIED)
	}
	defer windows.CloseHandle(h)
	result, err := windows.WaitForSingleObject(h, 0)
	return err == nil && result == uint32(windows.WAIT_TIMEOUT)
}
