package route

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
)

// savedVersion names what Route makes of an input. Raise it with any change that makes Route give
// another routing for the same input: a routing an older easld saved is then not used
// (TestSavedVersionNamesTheRouting).
const savedVersion = 1

// saved is a Result as it is saved, its floats to the bit (encoding/json writes the shortest
// decimal that reads back the same, and the sign of zero).
type saved struct {
	Version int
	// Input is the hash of the Router whose routing this is (Router.hash), when routing that again
	// gives it back (Steady), else empty.
	Input                 string
	Paths                 map[string][]Point
	Labels                map[string]Label
	Centerlines, Sketches map[string][]Point
	Ends                  map[string][2]ArrowEnd
	Flows                 map[string]Flow
	Obstacles, Regions    map[string]Rect
}

// origin is where a Result came from: what DrawnRouting routed, or, once restored, that input's hash.
type origin struct {
	from     Router
	restored bool
	input    string
}

// asSaved is previous as a routing of r, when Restore gave it and r is what it was saved a steady
// routing of; nil when r has to be routed.
func (r Router) asSaved(previous *Result) *Result {
	if previous == nil || previous.input == "" || previous.input != r.hash() {
		return nil
	}
	return &Result{origin: origin{from: r}, Paths: previous.Paths, Labels: previous.Labels, memo: previous.memo}
}

// hash is the SHA-256 of all Route reads of r, "" when a coordinate isn't finite.
func (r Router) hash() string {
	data, err := json.Marshal(r)
	if err != nil {
		return ""
	}
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

// Save is r in bytes, for Restore. steady is whether r is Steady: then routing the same input gives
// back the restored Result as it is, else it routes on from it.
func (r *Result) Save(steady bool) ([]byte, error) {
	m := r.memo
	out := saved{savedVersion, "", r.Paths, r.Labels, m.centerlines, m.sketches, m.ends, m.flows, m.obstacles, m.regions}
	if steady {
		out.Input = r.from.hash()
	}
	data, err := json.Marshal(out)
	if err != nil {
		return nil, err
	}
	sum := sha256.Sum256(data)
	return append(sum[:], data...), nil
}

// Restore is the Result data was saved from, to route on from (Geometry.Settled). It fails on
// anything but what Save made, whole and of this savedVersion.
func Restore(data []byte) (*Result, error) {
	if len(data) < sha256.Size {
		return nil, errors.New("saved routing cut short")
	}
	sum, data := data[:sha256.Size], data[sha256.Size:]
	if got := sha256.Sum256(data); !bytes.Equal(got[:], sum) {
		return nil, errors.New("saved routing damaged")
	}
	var in saved
	if err := json.Unmarshal(data, &in); err != nil {
		return nil, err
	}
	if in.Version != savedVersion {
		return nil, errors.New("saved routing of another version")
	}
	return &Result{origin: origin{restored: true, input: in.Input}, Paths: in.Paths, Labels: in.Labels,
		memo: memo{centerlines: in.Centerlines, sketches: in.Sketches, ends: in.Ends, flows: in.Flows, obstacles: in.Obstacles, regions: in.Regions}}, nil
}

// Restored is whether r came from Restore: no board has been routed from it yet.
func (r *Result) Restored() bool { return r.origin.restored }
