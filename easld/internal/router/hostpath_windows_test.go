package router

import "testing"

func createTestFIFO(*testing.T, string) bool { return false }

func TestWindowsHostRoots(t *testing.T) {
	for _, path := range []string{`C:\`, `c:/work/Easl board`, `D:\démo\board`} {
		if !absoluteHostPath(path) {
			t.Errorf("rejected local absolute root %q", path)
		}
	}
	for _, path := range []string{`C:board`, `\board`, `\\host\share`, `\\?\C:\board`, `C:\board\NUL`, `C:\board\note.txt:other`} {
		if absoluteHostPath(path) {
			t.Errorf("accepted unsupported root %q", path)
		}
	}
}
