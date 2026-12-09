//go:build !race

package swiftjson

import (
	"runtime"
	"strings"
	"testing"
)

// An output too big for the pool is handed over as it was written, not copied again, whether or
// not the pool holds a buffer to start from. The race detector makes bytes.Buffer allocate its
// growth twice, so this counts bytes without it.
func TestEncodeDoesNotCopyAnOutputThePoolWillNotKeep(t *testing.T) {
	big := strings.Repeat("x", 2*maxKept)
	for _, pool := range []string{"as it is", "holding a buffer just under the most it keeps"} {
		if pool != "as it is" {
			Encode(strings.Repeat("p", maxKept-2), false, false)
		}
		var before, after runtime.MemStats
		runtime.ReadMemStats(&before)
		out, err := Encode(big, false, true)
		runtime.ReadMemStats(&after)
		if err != nil || len(out) != len(big)+2 || out[0] != '"' {
			t.Fatalf("%s: output is %d bytes (%v)", pool, len(out), err)
		}
		// Writing it takes one buffer about its size; copying it out would add another.
		if grown := after.TotalAlloc - before.TotalAlloc; grown >= uint64(3*len(big)/2) {
			t.Errorf("%s: a %d-byte output took %d bytes to write", pool, len(big), grown)
		}
	}
}
