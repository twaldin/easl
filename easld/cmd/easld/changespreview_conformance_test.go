package main

import (
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/twaldin/easl/conformance"
)

func TestChangesPreviewConformance(t *testing.T) {
	t.Setenv("GIT_CONFIG_GLOBAL", os.DevNull)
	t.Setenv("GIT_CONFIG_NOSYSTEM", "1")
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
	scenarios, err = conformance.Select(scenarios, []string{"changes-preview"})
	if err != nil {
		t.Fatal(err)
	}
	// Unix socket paths on macOS are limited to 104 bytes. TMPDIR may be long.
	dir, err := os.MkdirTemp("/tmp", "easld-changes-")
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
