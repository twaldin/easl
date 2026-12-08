package measure

import "golang.org/x/sys/unix"

// awaitExit blocks until child pid has exited, without reaping it (WNOWAIT): until Wait reaps
// it, its pid and process group id name nothing else.
func awaitExit(pid int) {
	var info unix.Siginfo
	for unix.Waitid(unix.P_PID, pid, &info, unix.WEXITED|unix.WNOWAIT, nil) == unix.EINTR {
	}
}
