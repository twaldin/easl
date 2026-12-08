package measure

import "golang.org/x/sys/unix"

// observeExit blocks until child pid has exited, without reaping it (WNOWAIT): until Wait
// reaps it, its pid and process group id name nothing else. false: its exit could not be
// observed, so nothing is known of it.
func observeExit(pid int) bool {
	var info unix.Siginfo
	for {
		switch err := unix.Waitid(unix.P_PID, pid, &info, unix.WEXITED|unix.WNOWAIT, nil); err {
		case nil:
			return true
		case unix.EINTR:
		default:
			return false
		}
	}
}
