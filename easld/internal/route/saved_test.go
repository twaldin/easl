package route

import (
	"crypto/sha256"
	"fmt"
	"math/rand/v2"
	"os"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// walkRoutings routes boards of tiles, groups and captioned arrows, each on from its last routing, as
// tiles move, grow and go, some steps changing nothing; step has each board as it was routed, and the
// routing it was routed on from.
func walkRoutings(seeds, steps int, step func(g Geometry, last, routed *Result)) {
	for seed := range uint64(seeds) {
		g := Geometry{Objects: scratchBoard(seed, 90, 14), LabelSizes: map[string]Size{}}
		rng := rand.New(rand.NewPCG(seed, 2))
		var tiles []string
		for i, id := range sortedKeys(g.Objects) {
			switch o := g.Objects[id]; {
			case o.Type == model.Note:
				tiles = append(tiles, id)
			case o.Type == model.Arrow && i%2 == 0:
				g.LabelSizes[id] = Size{W: float64(40 + i%5*12), H: 22}
			}
		}
		for range steps {
			last := g.Settled
			g.Settled = g.DrawnRouting(nil)
			step(g, last, g.Settled)
			id := tiles[rng.IntN(len(tiles))]
			o, ok := g.Objects[id]
			switch k := rng.IntN(8); {
			case !ok || k == 0:
			case k == 1:
				delete(g.Objects, id)
			case k == 2:
				o.Frame.H += 60
				g.Objects[id] = o
			default:
				o.Frame.X += float64(rng.IntN(900) - 450)
				o.Frame.Y += float64(rng.IntN(900) - 450)
				g.Objects[id] = o
			}
		}
	}
}

// A restored routing is the one saved, to the bit: the board routed on from it, changed or not, is
// what it is routed on from the one saved, and a steady one is given back as it is.
func TestARestoredRoutingIsTheOneSaved(t *testing.T) {
	var before Geometry
	var saved [2][]byte
	steady := 0
	walkRoutings(4, 25, func(g Geometry, last, routed *Result) {
		if last != nil {
			for i, data := range saved {
				restored, err := Restore(data)
				if err != nil {
					t.Fatal(err)
				}
				if !restored.Restored() || routingBits(restored) != routingBits(before.Settled) {
					t.Fatalf("saved %d: restored %v, want %v", i, routingBits(restored), routingBits(before.Settled))
				}
				again := Geometry{Objects: g.Objects, LabelSizes: g.LabelSizes, Settled: restored}.DrawnRouting(nil)
				if again.Restored() || routingBits(again) != routingBits(routed) {
					t.Fatalf("saved %d: routed on from the restored routing %v, from the one saved %v", i, routingBits(again), routingBits(routed))
				}
			}
		}
		if routed.Steady(last) {
			steady++
		}
		before = Geometry{Settled: routed}
		var err error
		if saved[0], err = routed.Save(false); err != nil {
			t.Fatal(err)
		}
		if saved[1], err = routed.Save(routed.Steady(last)); err != nil {
			t.Fatal(err)
		}
	})
	if steady < 5 {
		t.Fatalf("only %d routings were steady", steady)
	}
}

// Restore refuses a saved routing that is cut short or changed anywhere, and one of another version.
func TestRestoreRefusesADamagedRouting(t *testing.T) {
	data, err := Geometry{Objects: scratchBoard(1, 60, 8)}.DrawnRouting(nil).Save(true)
	if err != nil {
		t.Fatal(err)
	}
	for at := 0; at < len(data); at += 97 {
		if _, err := Restore(data[:at]); err == nil {
			t.Fatalf("restored the first %d of %d bytes", at, len(data))
		}
		data[at] ^= 1
		if _, err := Restore(data); err == nil {
			t.Fatalf("restored with byte %d of %d changed", at, len(data))
		}
		data[at] ^= 1
	}
	other := []byte(fmt.Sprintf(`{"Version":%d}`, savedVersion+1))
	sum := sha256.Sum256(other)
	if _, err := Restore(append(sum[:], other...)); err == nil {
		t.Fatal("restored a routing of another version")
	}
}

// savedVersion stands for the routings parityFile pins. When this fails, Route gives other routings
// than the easld that saved one did: raise savedVersion, and pin the file's new hash with it.
func TestSavedVersionNamesTheRouting(t *testing.T) {
	const version, pinned = 1, "3671182dd9fff42f3a787a3dd444a33c8e47537a32968dc5b80a4988753cf4fb"
	data, err := os.ReadFile(parityFile)
	if err != nil {
		t.Fatal(err)
	}
	if got := fmt.Sprintf("%x", sha256.Sum256(data)); savedVersion != version || got != pinned {
		t.Fatalf("version %d routes as %s; version %d was %s", savedVersion, got, version, pinned)
	}
}
