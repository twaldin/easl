//go:build linux || darwin

package measure

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"
)

// These fixtures use POSIX shells, signals and unreaped process groups.
// A git that hangs is stopped even when the caller gave no timeout (easld runs requests under
// one lock), and a process it started that keeps its output open doesn't hold the call either.
func TestHungGitIsStopped(t *testing.T) {
	bin := t.TempDir()
	if err := os.WriteFile(filepath.Join(bin, "git"), []byte("#!/bin/sh\nsleep 30\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", bin+string(os.PathListSeparator)+os.Getenv("PATH"))
	saved := gitTimeout
	gitTimeout = 200 * time.Millisecond
	t.Cleanup(func() { gitTimeout = saved })
	started := time.Now()
	_, err := RunGit([]string{"remote"}, t.TempDir(), nil, 0, 0)
	var failure *GitError
	if !errors.As(err, &failure) || failure.Kind != "timedOut" {
		t.Fatalf("got %v", err)
	}
	if elapsed := time.Since(started); elapsed > 5*time.Second {
		t.Fatalf("returned after %v", elapsed)
	}
}

// helperGit puts a git on PATH that starts a helper in its group, writes the helper's pid to
// a file, and exits; the returned func is that pid once written. closesOutput: git first sends
// its output (the helper's too) to /dev/null, then runs on beside the helper; otherwise the
// helper holds git's output open.
func helperGit(t *testing.T, closesOutput bool) func() int {
	bin := t.TempDir()
	pidFile := filepath.Join(bin, "helper.pid")
	script := "#!/bin/sh\nsleep 30 &\necho $! > \"" + pidFile + ".tmp\"\nmv \"" + pidFile + ".tmp\" \"" + pidFile + "\"\nexit 0\n"
	if closesOutput {
		script = "#!/bin/sh\nexec >/dev/null 2>&1\nsleep 30 &\necho $! > \"" + pidFile + ".tmp\"\nmv \"" + pidFile + ".tmp\" \"" + pidFile + "\"\nexec sleep 30\n"
	}
	if err := os.WriteFile(filepath.Join(bin, "git"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", bin+string(os.PathListSeparator)+os.Getenv("PATH"))
	return func() int {
		for deadline := time.Now().Add(5 * time.Second); time.Now().Before(deadline); time.Sleep(5 * time.Millisecond) {
			if data, err := os.ReadFile(pidFile); err == nil {
				pid, _ := strconv.Atoi(strings.TrimSpace(string(data)))
				return pid
			}
		}
		t.Fatal("git never started its helper")
		return 0
	}
}

// gone fails t unless process pid ends within 2 s.
func gone(t *testing.T, pid int) {
	t.Helper()
	for deadline := time.Now().Add(2 * time.Second); time.Now().Before(deadline); time.Sleep(5 * time.Millisecond) {
		if syscall.Kill(pid, 0) != nil {
			return
		}
	}
	syscall.Kill(pid, syscall.SIGKILL)
	t.Fatalf("git's helper %d outlived it", pid)
}

// A git run cancelled after git exited, while a helper it started still holds its output open,
// returns at once and kills that helper.
func TestACancelledGitKillsAHelperHoldingItsOutput(t *testing.T) {
	helper := helperGit(t, false)
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() {
		_, err := RunGitContext(ctx, []string{"remote"}, t.TempDir(), nil, 0, 0)
		done <- err
	}()
	pid := helper()
	time.Sleep(50 * time.Millisecond) // git has exited; its helper holds the pipe
	cancelled := time.Now()
	cancel()
	err := <-done
	var failure *GitError
	if !errors.As(err, &failure) || failure.Kind != "cancelled" {
		t.Fatalf("got %v", err)
	}
	if took := time.Since(cancelled); took > 500*time.Millisecond {
		t.Fatalf("returned %v after the cancel", took)
	}
	gone(t, pid)
}

// A git run cancelled while git, its output closed, runs on beside a helper in its group
// kills that helper too.
func TestACancelledGitKillsItsGroupAfterItsOutputCloses(t *testing.T) {
	helper := helperGit(t, true)
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() {
		_, err := RunGitContext(ctx, []string{"remote"}, t.TempDir(), nil, 0, 0)
		done <- err
	}()
	pid := helper()
	time.Sleep(50 * time.Millisecond) // git's output is closed; git and its helper run
	cancel()
	err := <-done
	var failure *GitError
	if !errors.As(err, &failure) || failure.Kind != "cancelled" {
		t.Fatalf("got %v", err)
	}
	gone(t, pid)
}

// A git outgrowing its output limit after closing its stderr is stopped at the limit, not
// left blocked on the pipe until its timeout.
func TestOutputPastItsLimitWithStderrClosedStopsGitAtOnce(t *testing.T) {
	bin := t.TempDir()
	if err := os.WriteFile(filepath.Join(bin, "git"), []byte("#!/bin/sh\nexec 2>&-\nexec head -c 50000000 /dev/zero\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", bin+string(os.PathListSeparator)+os.Getenv("PATH"))
	saved := gitTimeout
	gitTimeout = 5 * time.Second
	t.Cleanup(func() { gitTimeout = saved })
	started := time.Now()
	_, err := RunGit([]string{"remote"}, t.TempDir(), nil, 1024, 0)
	var failure *GitError
	if !errors.As(err, &failure) || failure.Kind != "outputTooLarge" {
		t.Fatalf("got %v", err)
	}
	if took := time.Since(started); took > time.Second {
		t.Fatalf("stopped after %v", took)
	}
}

// unobservedGit makes git's exit unobservable to awaitExit, and, unpollable, to pollExited.
func unobservedGit(t *testing.T, unpollable bool) {
	savedAwait, savedPoll := awaitExit, pollExited
	t.Cleanup(func() { awaitExit, pollExited = savedAwait, savedPoll })
	awaitExit = func(int) bool { return false }
	if unpollable {
		pollExited = func(int) (bool, error) { return false, syscall.ENOSYS }
	}
}

// A git whose exit awaitExit cannot observe, its output closed, ends with its context, git
// and the helper in its group killed: polled or not.
func TestAnUnobservedGitEndsWithItsContextGroupAndAll(t *testing.T) {
	for _, unpollable := range []bool{false, true} {
		t.Run(fmt.Sprint("unpollable=", unpollable), func(t *testing.T) {
			helper := helperGit(t, true)
			unobservedGit(t, unpollable)
			ctx, cancel := context.WithTimeout(context.Background(), 60*time.Millisecond)
			defer cancel()
			started := time.Now()
			_, err := RunGitContext(ctx, []string{"remote"}, t.TempDir(), nil, 0, 0)
			var failure *GitError
			if !errors.As(err, &failure) || failure.Kind != "timedOut" {
				t.Fatalf("got %v", err)
			}
			if took := time.Since(started); took > 250*time.Millisecond {
				t.Fatalf("returned after %v", took)
			}
			gone(t, helper())
		})
	}
}

// A git whose exit awaitExit cannot observe returns once it exits, not at its timeout.
func TestAnUnobservedGitReturnsOnceItExits(t *testing.T) {
	bin := t.TempDir()
	if err := os.WriteFile(filepath.Join(bin, "git"), []byte("#!/bin/sh\nexec >/dev/null 2>&1\nexec sleep 0.05\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", bin+string(os.PathListSeparator)+os.Getenv("PATH"))
	unobservedGit(t, false)
	started := time.Now()
	if _, err := RunGit([]string{"remote"}, t.TempDir(), nil, 0, 5*time.Second); err != nil {
		t.Fatal(err)
	}
	if took := time.Since(started); took > 500*time.Millisecond {
		t.Fatalf("returned after %v", took)
	}
}

// A git whose exit can be neither observed nor polled for, killed for outgrowing its output
// limit, is reaped at once, not at its context's end.
func TestAKilledUnobservedGitIsReapedAtOnce(t *testing.T) {
	bin := t.TempDir()
	if err := os.WriteFile(filepath.Join(bin, "git"), []byte("#!/bin/sh\nexec 2>&-\nexec head -c 50000000 /dev/zero\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", bin+string(os.PathListSeparator)+os.Getenv("PATH"))
	unobservedGit(t, true)
	ctx, cancel := context.WithTimeout(context.Background(), 500*time.Millisecond)
	defer cancel()
	started := time.Now()
	_, err := RunGitContext(ctx, []string{"remote"}, t.TempDir(), nil, 1024, 0)
	var failure *GitError
	if !errors.As(err, &failure) || failure.Kind != "outputTooLarge" {
		t.Fatalf("got %v", err)
	}
	if took := time.Since(started); took > 150*time.Millisecond {
		t.Fatalf("returned after %v", took)
	}
}

// kevent's answers to a NOTE_EXIT registration: a registration error arrives as err or as an
// EV_ERROR event, ESRCH (an exited child) meaning exited either way.
func TestExitEventReadsKevent(t *testing.T) {
	for _, c := range []struct {
		name            string
		n               int
		err             error
		flags, fflags   uint32
		data            int64
		observed, again bool
	}{
		{name: "interrupted", err: syscall.EINTR, again: true},
		{name: "exited before registering", err: syscall.ESRCH, observed: true},
		{name: "refused", err: syscall.EBADF},
		{name: "nothing yet", again: true},
		{name: "EV_ERROR ESRCH", n: 1, flags: evError, data: int64(syscall.ESRCH), observed: true},
		{name: "EV_ERROR ENOMEM", n: 1, flags: evError, data: int64(syscall.ENOMEM)},
		{name: "EV_ERROR NOTE_EXIT ENOMEM", n: 1, flags: evError, fflags: noteExit, data: int64(syscall.ENOMEM)},
		{name: "NOTE_EXIT", n: 1, fflags: noteExit, observed: true},
		{name: "another event", n: 1, again: true},
	} {
		if observed, again := exitEvent(c.n, c.err, c.flags, c.fflags, c.data); observed != c.observed || again != c.again {
			t.Errorf("%s: observed %v again %v", c.name, observed, again)
		}
	}
}

// A git run whose helper keeps its output open after git exits is ended at its timeout,
// helper and all.
func TestAGitWhoseHelperHoldsItsOutputEndsAtItsTimeout(t *testing.T) {
	helper := helperGit(t, false)
	saved := gitTimeout
	gitTimeout = 200 * time.Millisecond
	t.Cleanup(func() { gitTimeout = saved })
	_, err := RunGit([]string{"remote"}, t.TempDir(), nil, 0, 0)
	var failure *GitError
	if !errors.As(err, &failure) || failure.Kind != "timedOut" {
		t.Fatalf("got %v", err)
	}
	gone(t, helper())
}

// git's process group is signalled only while git is not yet reaped, so its id is still the
// group's; nothing the run started outlives it.
func TestGitsGroupIsSignalledBeforeGitIsReaped(t *testing.T) {
	helper := helperGit(t, false)
	saved := signalGroup
	t.Cleanup(func() { signalGroup = saved })
	var unreaped []bool
	signalGroup = func(pid int) {
		unreaped = append(unreaped, syscall.Kill(pid, 0) == nil)
		saved(pid)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
	defer cancel()
	before := runtime.NumGoroutine()
	_, err := RunGitContext(ctx, []string{"remote"}, t.TempDir(), nil, 0, 0)
	if after := runtime.NumGoroutine(); after > before {
		t.Fatalf("%d goroutines outlived the run", after-before)
	}
	if err == nil {
		t.Fatal("a run past its context succeeded")
	}
	if len(unreaped) != 1 || !unreaped[0] {
		t.Fatalf("git's group signalled %v (true: git not yet reaped)", unreaped)
	}
	gone(t, helper())
}

// A run whose context already ended starts no git, whichever a free slot or the ended context
// a select would take.
func TestACancelledGitRunStartsNoGit(t *testing.T) {
	bin := t.TempDir()
	ran := filepath.Join(bin, "ran")
	if err := os.WriteFile(filepath.Join(bin, "git"), []byte("#!/bin/sh\ntouch \""+ran+"\"\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", bin+string(os.PathListSeparator)+os.Getenv("PATH"))
	saved := signalGroup
	t.Cleanup(func() { signalGroup = saved })
	started := 0
	signalGroup = func(pid int) {
		started++
		saved(pid)
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	for range 32 {
		_, err := RunGitContext(ctx, []string{"remote"}, t.TempDir(), nil, 0, 0)
		var failure *GitError
		if !errors.As(err, &failure) || failure.Kind != "cancelled" {
			t.Fatalf("got %v", err)
		}
	}
	if _, err := os.Stat(ran); err == nil || started > 0 {
		t.Fatalf("cancelled runs started git %d times", started)
	}
}
