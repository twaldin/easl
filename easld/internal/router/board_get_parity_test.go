package router

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	"math/rand/v2"
	"os"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// updateParity rewrites testdata/board_get_parity.txt from the current routing: run it only to pin
// a routing a change meant to alter. The file as committed was written by the routing before the
// search's heap and blocking checks were rewritten (7bd286c4).
var updateParity = flag.Bool("update-parity", false, "rewrite testdata/board_get_parity.txt")

const parityFile = "testdata/board_get_parity.txt"

// withoutVolatile: a board.get reply as JSON with what differs run to run left out: the board's id,
// root (a temp dir) and opening (new each time easld opens it), and every timestamp.
func withoutVolatile(tb testing.TB, reply map[string]any) string {
	tb.Helper()
	data, err := json.Marshal(reply)
	if err != nil {
		tb.Fatal(err)
	}
	var tree any
	if err := json.Unmarshal(data, &tree); err != nil {
		tb.Fatal(err)
	}
	var strip func(v any)
	strip = func(v any) {
		switch v := v.(type) {
		case map[string]any:
			for key, child := range v {
				if key == "board" || key == "root" || key == "opening" || strings.HasSuffix(key, "At") {
					delete(v, key)
					continue
				}
				strip(child)
			}
		case []any:
			for _, child := range v {
				strip(child)
			}
		}
	}
	strip(tree)
	if data, err = json.Marshal(tree); err != nil {
		tb.Fatal(err)
	}
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:12])
}

// Reading 14 seeded boards (30 to 160 tiles and shapes with arrows of every route style, groups,
// captions, an archived question) over a run of moves of the tiles their arrows leave and enter,
// each read twice, gives the same board.get JSON, timestamps aside, as before the search's heap and
// blocking checks were rewritten: every object, every arrow's frame, to the bit.
func TestBoardGetRoutesAsBeforeTheSearchRewrite(t *testing.T) {
	var got []string
	for seed := uint64(1); seed <= 14; seed++ {
		rng := rand.New(rand.NewPCG(seed, 11))
		tiles := 30 + int(seed-1)*10
		objects := arrowBoardObjects(seed, tiles, 4+tiles/6)
		r, bd := openArrowBoard(t, objects)
		get := map[string]any{"board": bd.ID()}
		frames := map[string]model.Frame{}
		types := map[string]model.ObjectType{}
		for _, o := range objects {
			frames[o.ID], types[o.ID] = o.Frame, o.Type
		}
		var bound []string // tiles an arrow leaves or enters
		for _, o := range objects {
			if o.Type == model.Arrow {
				for _, end := range []string{"from", "to"} {
					if id, ok := o.Props[end].(map[string]any)["object"].(string); ok && types[id] != model.Arrow && types[id] != model.Question {
						bound = append(bound, id)
					}
				}
			}
		}
		got = append(got, fmt.Sprintf("seed-%d read-0 %s", seed, withoutVolatile(t, callOK(t, r, "board.get", get))))
		for move := 1; move <= 5; move++ {
			id := bound[rng.IntN(len(bound))]
			frame := frames[id]
			frame.X += float64(rng.IntN(161)-80) + float64(rng.IntN(4))/4
			frame.Y += float64(rng.IntN(101) - 50)
			frames[id] = frame
			callOK(t, r, "object.update", map[string]any{"id": id, "frame": frame.JSON()})
			for read := 1; read <= 2; read++ {
				got = append(got, fmt.Sprintf("seed-%d move-%d read-%d %s", seed, move, read, withoutVolatile(t, callOK(t, r, "board.get", get))))
			}
		}
	}
	if *updateParity {
		if err := os.WriteFile(parityFile, []byte(strings.Join(got, "\n")+"\n"), 0o644); err != nil {
			t.Fatal(err)
		}
		return
	}
	data, err := os.ReadFile(parityFile)
	if err != nil {
		t.Fatal(err)
	}
	want := strings.Split(strings.TrimSpace(string(data)), "\n")
	if len(got) != len(want) {
		t.Fatalf("%d reads, %d pinned", len(got), len(want))
	}
	for i := range got {
		if got[i] != want[i] {
			t.Errorf("read %q, pinned %q", got[i], want[i])
		}
	}
}
