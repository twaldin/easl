//go:build linux || darwin

package measure

import (
	"context"
	"syscall"
	"time"
)

// kevent's EV_ERROR flag and NOTE_EXIT filter flag on darwin (exit_darwin.go checks).
const (
	evError  = 0x4000
	noteExit = 0x80000000
)

// exitEvent reads what one kevent call registering a NOTE_EXIT and waiting for it returned: n
// events and err, and the event's flags, fflags and data. observed: the process exited (or had
// already, a zombie refusing the registration with ESRCH); again: nothing is known yet, so the
// call is made again; neither: its exit cannot be observed. A registration error comes back
// either as err or as an EV_ERROR event carrying its errno in data.
func exitEvent(n int, err error, flags, fflags uint32, data int64) (observed, again bool) {
	switch {
	case err == syscall.EINTR:
		return false, true
	case err == syscall.ESRCH:
		return true, false
	case err != nil:
		return false, false
	case n == 0:
		return false, true
	case flags&evError != 0:
		return syscall.Errno(data) == syscall.ESRCH, false
	case fflags&noteExit != 0:
		return true, false
	default:
		return false, true
	}
}

// pollExit, for a git, pid, whose exit awaitExit could not observe, returns once git has
// exited unreaped, polling for it, and kills git's group at ctx's end meanwhile. Unable to poll,
// it waits for ctx's end and kills git's group then, unless killed already (git dies, so Wait
// returns at once): git is never reaped before it returns, so the group id stays git's.
func pollExit(ctx context.Context, pid int, killed bool, kill func()) {
	tick := time.NewTicker(5 * time.Millisecond)
	defer tick.Stop()
	done := ctx.Done()
	if killed {
		done = nil
	}
	for {
		exited, err := pollExited(pid)
		if exited {
			return
		}
		if err != nil {
			if done != nil {
				<-done
				kill()
			}
			return
		}
		select {
		case <-tick.C:
		case <-done:
			kill()
			done = nil
		}
	}
}

// pollExited is exitedUnreaped.
var pollExited = exitedUnreaped
