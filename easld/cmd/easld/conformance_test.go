package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/conformance"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/router"
	"github.com/twaldin/easl/easld/internal/server"
	"github.com/twaldin/easl/easld/internal/session"
	"github.com/twaldin/easl/easld/internal/session/zmxtest"
	"github.com/twaldin/easl/easld/internal/store"
)

// passing are the conformance scenarios (conformance/scenarios) easld answers exactly as the
// app did when they were recorded. The test fails when one of them stops passing; a scenario
// that starts passing is reported, so it can join the list.
var passing = []string{
	"agent-control", "agent-control-owned", "agents", "app-update-daemon", "app-update-validation", "archived-layout", "arrows", "batch", "batch-scope-refusal", "batch-scoped-gestures", "board-close", "board-close-owned", "board-get-history", "board-lifecycle", "boards", "browser-drawing", "client-delegation", "client-failures", "client-mode", "client-surface-relay", "client-versions",
	"code-tiles", "events", "follow-attention", "graph-diagrams", "groups", "keys-upsert-find", "layout", "layout-check", "messages",
	"metrics", "no-client", "object-cleanup", "object-get-scope", "objects-crud", "open-url", "owned-terminals", "placement", "prompt-submissions", "protocol", "question-cleanup", "questions", "remote-attention", "remote-composer", "remote-undo", "tray", "video", "viewer-serve",
}

// Not passing, and why:
//   - browser-surfaces: recorded against a Mac host that draws the page itself, in its own
//     WKWebView. easld draws no page: it relays surface.* to the tile's attached drawing Mac,
//     which client-surface-relay replays through a scripted one.
//   - measure-notes: recorded against the app, whose AppKit measured its notes and text shapes
//     exactly (SF Pro, TextKit 2; Shantell Sans with GPOS kerning). With no client attached easld
//     measures them from the glyph table (measure/glyphs): within a few points, and marked
//     `approximate: true`. client-delegation replays exact measurement through a scripted client.

// owning are the scenarios replayed against an easld that owns its boards' terminals
// (--own-terminals), with a zmx that runs no session (zmxtest); the rest run against one in its
// default mode (an easld on a Mac, where the app runs its terminals): no zmx, no ownership.
var owning = map[string]bool{"owned-terminals": true, "agent-control-owned": true, "board-close-owned": true}

// The suite replayed against easld in-process: a fresh home, the real router and socket server,
// in the mode each scenario needs (owning).
func TestConformance(t *testing.T) {
	if testing.Short() {
		t.Skip("replays the whole conformance suite")
	}
	// Unix socket paths are short (104 bytes on macOS), and TMPDIR there is long.
	dir, err := os.MkdirTemp("/tmp", "easld-conformance-")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(dir)

	wd, _ := os.Getwd()
	suite, err := conformance.FindSuite(wd)
	if err != nil {
		t.Fatal(err)
	}
	scenarios, err := conformance.LoadScenarios(filepath.Join(suite.Dir, "scenarios"))
	if err != nil {
		t.Fatal(err)
	}
	var plain, owned []conformance.Scenario
	for _, sc := range scenarios {
		if owning[sc.Name] {
			owned = append(owned, sc)
		} else {
			plain = append(plain, sc)
		}
	}
	var results []conformance.ScenarioResult
	var uncovered []string
	var table strings.Builder
	for _, run := range []struct {
		home      string
		own       bool
		scenarios []conformance.Scenario
	}{{filepath.Join(dir, "default"), false, plain}, {filepath.Join(dir, "owning"), true, owned}} {
		socket, stop := serve(t, run.home, run.own)
		report, err := suite.ReplayAll(run.scenarios, conformance.Options{Socket: socket, WorkDir: dir, Settle: 40 * time.Millisecond})
		stop()
		if err != nil {
			t.Fatal(err)
		}
		report.Print(&table)
		results = append(results, report.Scenarios...)
		// Uncovered is the whole suite's (every scenario on disk), the same for both runs.
		uncovered = report.Uncovered
	}
	t.Log("\n" + table.String())

	expected := map[string]bool{}
	for _, name := range passing {
		expected[name] = true
	}
	for _, sc := range results {
		switch {
		case expected[sc.Scenario] && !sc.Pass:
			t.Errorf("scenario %s no longer passes (see the table above)", sc.Scenario)
		case !expected[sc.Scenario] && sc.Pass:
			t.Logf("scenario %s passes now: add it to `passing`", sc.Scenario)
		}
		delete(expected, sc.Scenario)
	}
	for name := range expected {
		t.Errorf("`passing` names %s, which is no scenario (renamed or removed?)", name)
	}
	if len(uncovered) > 0 {
		t.Errorf("schema methods with no scenario and not delegated: %v", uncovered)
	}
}

func TestViewSeenConformance(t *testing.T) {
	runEasldScenario(t, "view-seen-scope")
}

func TestPageSendConformance(t *testing.T) {
	runEasldScenario(t, "page-send")
}

func TestScopedBatchReferencesConformance(t *testing.T) {
	runEasldScenario(t, "batch-object-refs")
}

func runEasldScenario(t *testing.T, name string) {
	t.Helper()
	wd, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	suite, err := conformance.FindSuite(wd)
	if err != nil {
		t.Fatal(err)
	}
	scenarios, err := conformance.LoadScenarios(filepath.Join(suite.Dir, "easld"))
	if err != nil {
		t.Fatal(err)
	}
	scenarios, err = conformance.Select(scenarios, []string{name})
	if err != nil {
		t.Fatal(err)
	}
	dir, err := os.MkdirTemp("/tmp", "easld-scenario-")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(dir)
	socket, stop := serve(t, filepath.Join(dir, "host"), false)
	defer stop()
	records, err := conformance.RunScenario(scenarios[0], conformance.Options{
		Socket: socket, WorkDir: dir, Settle: 40 * time.Millisecond, Schema: suite.Schema,
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, record := range records {
		if len(record.Unsubscribed) > 0 {
			t.Errorf("%s emitted events to an unsubscribed connection: %v", record.Step, record.Unsubscribed)
		}
	}
}

// serve is easld on `home` (its socket there): by default, or owning its boards' terminals with
// zmxtest's zmx (--own-terminals). stop shuts it down in easld's own order and saves its boards;
// defer it after the home's removal, so no debounced save lands in a removed home.
func serve(t *testing.T, home string, own bool) (socket string, stop func()) {
	t.Helper()
	if err := os.MkdirAll(home, 0o700); err != nil {
		t.Fatal(err)
	}
	socket = filepath.Join(home, "easl.sock")
	reg := board.NewRegistry(filepath.Join(home, "boards"), store.DefaultDebounce, filepath.Join(home, "agent-reports"))
	r := router.New(reg)
	if own {
		zmx, err := zmxtest.Install(home)
		if err != nil {
			t.Fatal(err)
		}
		r.Sessions = session.New(zmx, filepath.Join(home, "sessions"))
		r.Owns = &session.Owner{Socket: socket, Home: home, Resources: session.Resources(r.Sessions.Home)}
	}
	srv, err := server.Listen(socket, r.Handle, r.Answer, r.Push)
	if err != nil {
		t.Fatal(err)
	}
	return srv.Path(), func() {
		r.Shutdown()
		srv.Close()
		r.CloseOwnedSockets()
		reg.Flush()
	}
}
