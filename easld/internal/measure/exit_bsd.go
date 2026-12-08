//go:build darwin || dragonfly || freebsd || netbsd || openbsd

package measure

import "golang.org/x/sys/unix"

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
		switch _, err := unix.Kevent(kq, []unix.Kevent_t{change}, events, nil); err {
		case nil, unix.ESRCH:
			// ESRCH: an exited child (a zombie already) refuses the registration.
			return true
		case unix.EINTR:
		default:
			return false
		}
	}
}
