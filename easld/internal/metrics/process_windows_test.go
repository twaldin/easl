package metrics

import (
	"testing"
	"time"
)

func TestWindowsProcessAccounting(t *testing.T) {
	m := New()
	before := processCPU()
	for until := time.Now().Add(50 * time.Millisecond); time.Now().Before(until); {
	}
	if after := processCPU(); after <= before {
		t.Fatalf("process CPU time did not increase: %f to %f seconds", before, after)
	}
	process := m.Snapshot()["process"].(map[string]any)
	current := process["footprintMB"].(float64)
	peak := process["peakFootprintMB"].(float64)
	if current <= 0 || peak < current {
		t.Fatalf("invalid working set: %v MB, peak %v MB", current, peak)
	}
}
