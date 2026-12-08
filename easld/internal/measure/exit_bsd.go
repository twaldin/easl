//go:build darwin || dragonfly || freebsd || netbsd || openbsd

package measure

import "golang.org/x/sys/unix"

// awaitExit blocks until child pid has exited, without reaping it (a kqueue NOTE_EXIT): until
// Wait reaps it, its pid and process group id name nothing else.
func awaitExit(pid int) {
	kq, err := unix.Kqueue()
	if err != nil {
		return
	}
	defer unix.Close(kq)
	var change unix.Kevent_t
	unix.SetKevent(&change, pid, unix.EVFILT_PROC, unix.EV_ADD|unix.EV_ONESHOT)
	change.Fflags = unix.NOTE_EXIT
	events := make([]unix.Kevent_t, 1)
	for {
		// An exited child (a zombie already) refuses the registration: it has exited.
		if _, err := unix.Kevent(kq, []unix.Kevent_t{change}, events, nil); err != unix.EINTR {
			return
		}
	}
}
