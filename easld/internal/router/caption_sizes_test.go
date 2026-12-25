package router

import (
	"fmt"
	"maps"
	"math/rand/v2"
	"slices"
	"testing"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/textmeasure"
)

// The captions a board measures are those its arrows have, whatever changed since it last measured:
// captions and relations written and cleared, arrows made, deleted, let go and brought back, and
// batches refused after they changed one.
func TestABoardMeasuresTheCaptionsItHas(t *testing.T) {
	const viewer = "vw_captions"
	accepted := map[string]int{}
	for seed := range uint64(4) {
		r, b := openArrowBoard(t, arrowBoardObjects(seed, 30, 12))
		rng := rand.New(rand.NewPCG(seed, 9))
		lastDelete := 0.0
		for step := range 80 {
			var arrows, tiles []string
			for _, id := range slices.Sorted(maps.Keys(b.Objects())) {
				if b.Objects()[id].Type == model.Arrow {
					arrows = append(arrows, id)
				} else {
					tiles = append(tiles, id)
				}
			}
			tile := tiles[rng.IntN(len(tiles))]
			var arrow string
			if len(arrows) > 0 {
				arrow = arrows[rng.IntN(len(arrows))]
			}
			caption := map[string]any{"method": "object.update", "params": map[string]any{"id": arrow, "props": map[string]any{
				[]string{"label", "relation"}[rng.IntN(2)]: []any{fmt.Sprint("step ", step), "calls", nil}[rng.IntN(3)]}}}
			remove := func(id string) any {
				return map[string]any{"method": "object.delete", "params": map[string]any{"id": id}}
			}
			var method string
			params := map[string]any{"board": b.ID()}
			did := []string{"caption", "caption", "arrow", "delete arrow", "delete tile", "undo", "refused batch"}[rng.IntN(7)]
			switch did {
			case "caption":
				method, params = "object.update", caption["params"].(map[string]any)
			case "arrow":
				method, params["type"] = "object.create", "arrow"
				params["props"] = map[string]any{"from": map[string]any{"object": tile}, "to": map[string]any{"point": []any{0.0, 0.0}}, "label": fmt.Sprint("made ", step)}
			case "delete arrow", "delete tile":
				lastDelete = float64(step + 1)
				method, params["opening"], params["rev"], params["viewer"], params["step"] = "object.batch", b.Opening(), float64(b.Revision()), viewer, lastDelete
				params["ops"] = []any{remove(map[string]string{"delete arrow": arrow, "delete tile": tile}[did])}
			case "undo":
				method, params["viewer"], params["step"] = "board.undo", viewer, lastDelete
			case "refused batch":
				method, params["ops"] = "object.batch", []any{caption, remove("obj_absent")}
			}
			reply := decoded(r.HandleConn(map[string]any{"id": "w", "method": method, "params": params}, &conn{}).(map[string]any))
			if reply["ok"] == true {
				accepted[did]++
			}

			want := map[string]route.Size{}
			for id, o := range b.Objects() {
				if spec, ok := route.ParseArrow(o.Props); o.Type == model.Arrow && ok && spec.Caption() != "" {
					size := textmeasure.Approximate([]measure.TextItem{{Kind: "arrowLabel", Text: spec.Caption()}})[0]
					want[id] = route.Size{W: size.W, H: size.H}
				}
			}
			for range 2 {
				if got, approximate := b.LabelSizes(b.Texts); !maps.Equal(got, want) || len(approximate) != len(want) {
					t.Fatalf("seed %d step %d (%s): captions of %v, want %v", seed, step, did, got, want)
				}
			}
		}
	}
	for _, did := range []string{"caption", "arrow", "delete arrow", "delete tile", "undo"} {
		if accepted[did] == 0 {
			t.Fatalf("no %s was accepted: %v", did, accepted)
		}
	}
	if accepted["refused batch"] > 0 {
		t.Fatal("a batch deleting an absent object was accepted")
	}
}
