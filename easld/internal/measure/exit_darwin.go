package measure

import "golang.org/x/sys/unix"

// kevent's flag and filter flag exitEvent reads are darwin's.
var (
	_ [unix.EV_ERROR - evError]struct{}
	_ [evError - unix.EV_ERROR]struct{}
	_ [unix.NOTE_EXIT - noteExit]struct{}
	_ [noteExit - unix.NOTE_EXIT]struct{}
)

// observeExit blocks until child pid has exited, without reaping it (a kqueue NOTE_EXIT):
// until Wait reaps it, its pid and process group id name nothing else. false: its exit could
// not be observed, so nothing is known of it.
func observeExit(pid int) bool {
	kq, err := unix.Kqueue()
	if err != nil {
		return false
	}
	defer unix.Close(kq)
	var change unix.Kevent_t
	unix.SetKevent(&change, pid, unix.EVFILT_PROC, unix.EV_ADD|unix.EV_ONESHOT)
	change.Fflags = unix.NOTE_EXIT
	events := make([]unix.Kevent_t, 1)
	for {
		n, err := unix.Kevent(kq, []unix.Kevent_t{change}, events, nil)
		ev := events[0]
		if observed, again := exitEvent(n, err, uint32(ev.Flags), ev.Fflags, ev.Data); !again {
			return observed
		}
	}
}

// sZomb is sys/proc.h's SZOMB: a process exited and not yet reaped.
const sZomb = 5

// exitedUnreaped: child pid has exited and is not yet reaped (a zombie), as its kinfo_proc
// says.
func exitedUnreaped(pid int) (bool, error) {
	info, err := unix.SysctlKinfoProc("kern.proc.pid", pid)
	if err != nil {
		return false, err
	}
	return info.Proc.P_stat == sZomb, nil
}
