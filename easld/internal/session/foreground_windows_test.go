//go:build windows

package session

import "testing"

func TestForegroundUnknownOnWindows(t *testing.T) {
	if pid, known := ForegroundState(1); pid != 0 || known {
		t.Fatalf("ForegroundState = (%d, %v), want (0, false)", pid, known)
	}
	if shell, prog, atPrompt := ForegroundProgram(1); shell != "" || prog != "" || atPrompt {
		t.Fatalf("ForegroundProgram = (%q, %q, %v), want empty unknown", shell, prog, atPrompt)
	}
}
