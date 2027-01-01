//go:build linux || darwin

package metrics

import (
	"runtime"
	"syscall"
	"time"
)

func processCPU() float64 {
	var r syscall.Rusage
	syscall.Getrusage(syscall.RUSAGE_SELF, &r)
	return time.Duration(r.Utime.Nano() + r.Stime.Nano()).Seconds()
}

func processMemory() (current, peak uint64) {
	var mem runtime.MemStats
	runtime.ReadMemStats(&mem)
	var r syscall.Rusage
	syscall.Getrusage(syscall.RUSAGE_SELF, &r)
	peak = uint64(r.Maxrss) // bytes on macOS, KiB on Linux
	if runtime.GOOS != "darwin" {
		peak *= 1024
	}
	return mem.Sys - mem.HeapReleased, peak
}
