package measure

import (
	"bytes"
	"errors"
	"os"
	"strconv"

	"golang.org/x/sys/unix"
)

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

// exitedUnreaped: child pid has exited and is not yet reaped (a zombie), as its /proc stat
// says.
func exitedUnreaped(pid int) (bool, error) {
	stat, err := os.ReadFile("/proc/" + strconv.Itoa(pid) + "/stat")
	if err != nil {
		return false, err
	}
	// The state follows the command name, which closes with the stat's last ')'.
	i := bytes.LastIndexByte(stat, ')')
	if i < 0 || i+2 >= len(stat) {
		return false, errors.New("unreadable /proc stat")
	}
	return stat[i+2] == 'Z', nil
}
