package metrics

import (
	"unsafe"

	"golang.org/x/sys/windows"
)

func processCPU() float64 {
	var created, exited, kernel, user windows.Filetime
	if err := windows.GetProcessTimes(windows.CurrentProcess(), &created, &exited, &kernel, &user); err != nil {
		return 0
	}
	// Unlike calendar FILETIMEs, CPU times are durations in 100 ns ticks.
	ticks := func(t windows.Filetime) uint64 { return uint64(t.HighDateTime)<<32 | uint64(t.LowDateTime) }
	return float64(ticks(kernel)+ticks(user)) / 10_000_000
}

var getProcessMemoryInfo = windows.NewLazySystemDLL("kernel32.dll").NewProc("K32GetProcessMemoryInfo")

func processMemory() (current, peak uint64) {
	var counters struct {
		size, pageFaults               uint32
		peakWorkingSet, workingSet     uintptr
		peakPagedPool, pagedPool       uintptr
		peakNonPagedPool, nonPagedPool uintptr
		pagefile, peakPagefile         uintptr
	}
	counters.size = uint32(unsafe.Sizeof(counters))
	ok, _, _ := getProcessMemoryInfo.Call(uintptr(windows.CurrentProcess()), uintptr(unsafe.Pointer(&counters)), uintptr(counters.size))
	if ok == 0 {
		return 0, 0
	}
	return uint64(counters.workingSet), uint64(counters.peakWorkingSet)
}
