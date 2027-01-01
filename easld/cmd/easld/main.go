// Command easld serves easl's boards and API over a unix socket.
package main

import (
	"flag"
	"fmt"
	"io"
	"math"
	"os"
	"os/signal"
	"path/filepath"
	"runtime"
	"strconv"
	"syscall"
	"time"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/question"
	"github.com/twaldin/easl/easld/internal/relay"
	"github.com/twaldin/easl/easld/internal/router"
	"github.com/twaldin/easl/easld/internal/server"
	"github.com/twaldin/easl/easld/internal/session"
	"github.com/twaldin/easl/easld/internal/store"
)

// orphanGrace is how long a session of easld's home must have been without its terminal (on a
// board that is open) before easld ends it (Router.SweepOrphans).
const orphanGrace = time.Minute

// defaultHome is $EASL_HOME, else the platform's per-user state directory.
func defaultHome() string {
	if home := os.Getenv("EASL_HOME"); home != "" {
		return home
	}
	return platformHome()
}

// macAppHome is where the Mac app keeps its boards.
func macAppHome() string {
	user, _ := os.UserHomeDir()
	return filepath.Join(user, "Library", "Application Support", "Easl")
}

// ParseFloat accepts NaN, which bounds comparisons alone do not reject.
func parseQuestionArchiveAfter(s string) (float64, error) {
	n, err := strconv.ParseFloat(s, 64)
	if err != nil || math.IsNaN(n) || n < 0 || n > question.MaxArchiveAfter {
		return 0, fmt.Errorf("a finite number of seconds from 0 to 86400")
	}
	return n, nil
}

func main() {
	os.Exit(run(os.Args[1:], os.Stderr))
}

// run is easld: it serves until SIGINT, SIGTERM or SIGHUP, then saves the boards and returns
// the exit status.
func run(args []string, stderr io.Writer) int {
	return runIO(args, os.Stdin, os.Stdout, stderr)
}

func runIO(args []string, stdin io.Reader, stdout, stderr io.Writer) int {
	flags := flag.NewFlagSet("easld", flag.ContinueOnError)
	flags.SetOutput(stderr)
	home := flags.String("home", defaultHome(), "state directory; boards live in <home>/boards")
	// Not $EASL_SOCKET: every terminal tile of the app exports it, pointing at the app's socket.
	socket := flags.String("socket", "", "unix socket (default <home>/easl.sock)")
	stdio := flags.Bool("relay", false, "relay stdin and stdout to an already running easld on that socket")
	zmx := flags.String("zmx", "", "session program for hosted terminals (by default, zmx or easl-session.exe)")
	// Off by default: on a Mac the app runs its terminals, and an easld there must not compete.
	own := flags.Bool("own-terminals", false, "start and end the sessions of the terminals on its boards that have no props.host (a machine whose boards run wholly here)")
	// The process that started easld may crash, and nobody else would end what holds the home.
	follow := flags.Bool("with-parent", false, "stop once the process that started easld has ended")
	pipe := flags.Bool("stop-on-eof", false, "save and stop when the process that owns easld closes its stdin")
	archiveAfter := question.DefaultArchiveAfter
	flags.Func("question-archive-after", "seconds a new question with no archiveAfter waits after closing before it archives (default 10; finite, 0...86400)", func(s string) error {
		n, err := parseQuestionArchiveAfter(s)
		if err != nil {
			return err
		}
		archiveAfter = n
		return nil
	})
	if err := flags.Parse(args); err != nil {
		return 2
	}
	path := *socket
	if path == "" {
		path = filepath.Join(*home, "easl.sock")
	}
	fail := func(err error) int {
		fmt.Fprintln(stderr, "easld:", err)
		return 1
	}
	if *stdio {
		if err := relayStdio(path, stdin, stdout); err != nil {
			return fail(err)
		}
		return 0
	}
	signals := make(chan os.Signal, 1)
	signal.Notify(signals, os.Interrupt, syscall.SIGTERM, syscall.SIGHUP)
	defer signal.Stop(signals)
	if *follow {
		stop, err := watchParent(signals)
		if err != nil {
			return fail(err)
		}
		defer stop()
	}

	if err := makeHome(*home); err != nil {
		return fail(err)
	}
	lock, err := acquireInstanceLock(filepath.Join(*home, "instance.lock"))
	if err != nil {
		return fail(err)
	}
	defer lock.release()
	stopPasteMaintenance := startPasteMaintenance(*home, pasteSweepInterval, stderr)
	defer stopPasteMaintenance()
	// Integrations spool undelivered reports in `agent-reports/` beside the socket.
	reg := board.NewRegistry(filepath.Join(*home, "boards"), store.DefaultDebounce, filepath.Join(filepath.Dir(path), "agent-reports"))
	reg.DefaultQuestionArchiveAfter = archiveAfter
	r := router.New(reg)
	// Hosted and owned terminals' sessions keep their zmx sockets and logs in `<home>/zmx`, the
	// user's own.
	sessions := filepath.Join(*home, "zmx")
	if runtime.GOOS == "darwin" && *own && filepath.Clean(*home) == macAppHome() {
		dir, err := session.MacAppDir()
		if err != nil {
			return fail(err)
		}
		if err := session.Move(sessions, dir); err != nil {
			return fail(fmt.Errorf("can't take over the terminals in %s: %w", sessions, err))
		}
		sessions = dir
	}
	r.Sessions = session.New(session.Locate(*zmx, sessions), sessions)
	if r.Sessions.Zmx != "" {
		if err := r.Sessions.Secure(); err != nil {
			fmt.Fprintln(stderr, "easld: terminal sessions can't start:", err)
		}
	}
	// Owned terminals' sessions reach easld at its own socket, as absolute paths.
	if *own {
		socketPath, err := filepath.Abs(path)
		if err != nil {
			return fail(err)
		}
		homePath, err := filepath.Abs(*home)
		if err != nil {
			return fail(err)
		}
		r.Owns = &session.Owner{Socket: socketPath, Home: homePath, Resources: session.Resources(r.Sessions.Home)}
		r.Reopens = filepath.Join(*home, "open-boards.json")
		if runtime.GOOS == "darwin" {
			app := r.Reopens
			r.Reopens = filepath.Join(*home, "easld-boards.json")
			if err := store.TakeInMacBoards(r.Reopens, app); err != nil {
				fmt.Fprintf(stderr, "easld: can't read the boards open in the Mac app (%s): %v\n", app, err)
			}
		}
		// Whether each session it starts resumes its terminal's agent goes to the journal.
		r.Log = stderr
	}
	// Hosted terminals reach their board through `<home>/run/<instance>/` (relay.open).
	r.Relays = relay.New(filepath.Join(*home, "run"))
	r.Relays.Log = stderr
	defer r.Relays.Close()
	for _, err := range r.Relays.Restore() {
		fmt.Fprintln(stderr, "easld:", err)
	}
	// The boards it owned reopen, every one loaded and its spool replayed before it serves; their
	// missing sessions (after a reboot) start once it serves, so their agents' first reports
	// reach it.
	for _, err := range r.Restore() {
		fmt.Fprintln(stderr, "easld:", err)
	}
	srv, err := server.Listen(path, r.Handle, r.Answer, r.Push)
	if err != nil {
		return fail(err)
	}
	r.StartSessions()
	owns := ""
	if r.Owns != nil {
		owns = "; it starts and ends their terminals"
		// A session of easld's home left without its terminal ends after orphanGrace.
		stopped := make(chan struct{})
		defer close(stopped)
		go func() {
			r.SweepOrphans()
			orphans := time.NewTimer(orphanGrace)
			composer := time.NewTicker(time.Second)
			defer orphans.Stop()
			defer composer.Stop()
			for {
				select {
				case <-stopped:
					return
				case <-orphans.C:
					r.SweepOrphans()
					orphans.Reset(orphanGrace)
				case <-composer.C:
					r.SweepComposerExits()
				}
			}
		}()
	}
	fmt.Fprintf(stderr, "easld: serving %s (boards in %s%s)\n", path, filepath.Join(*home, "boards"), owns)
	var ownerGone <-chan struct{}
	if *pipe {
		done := make(chan struct{})
		ownerGone = done
		go func() {
			_, _ = io.Copy(io.Discard, stdin)
			close(done)
		}()
	}
	select {
	case <-signals:
	case <-ownerGone:
	}
	// Shutdown stops prompts still reading or waiting for the lock from queueing; Close stops
	// accepting, lets the requests already read finish and unlinks the socket (only if it is
	// still ours); the boards are saved after that, with nothing left changing them.
	r.Shutdown()
	srv.Close()
	r.CloseOwnedSockets()
	reg.Flush()
	return 0
}
