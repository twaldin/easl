package router

import (
	"bytes"
	"fmt"
	"maps"
	"math"
	"reflect"
	"slices"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// A terminal at x 1e308 and 1e308 wide, every field finite, has a right edge past the float
// range: the slot at +Inf beside it is clear and its distance NaN. A create from that terminal
// without a frame, or with only a size, still lands at a finite origin, and the board still
// saves.
func TestCreateWithoutFrameBesideAnOverflowedTerminal(t *testing.T) {
	f := newFixture(t)
	term := idOf(f.result("object.create", map[string]any{
		"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": 1e308, "y": 0.0, "w": 1e308, "h": 100.0},
	}))
	notFinite := func(v float64) bool { return math.IsInf(v, 0) || math.IsNaN(v) }
	for _, size := range []map[string]any{nil, {"w": 40.0, "h": 40.0}} {
		params := map[string]any{"type": "note", "caller": term, "props": map[string]any{"markdown": "n"}}
		if size != nil {
			params["frame"] = size
		}
		got := frameAt(f.result("object.create", params))
		if slices.ContainsFunc([]float64{got.X, got.Y, got.W, got.H}, notFinite) {
			t.Fatalf("a create of size %v beside the overflowed terminal landed at %v", size, got)
		}
		if _, err := f.board.Snapshot().Encode(); err != nil {
			t.Fatalf("after a create of size %v at %v the board does not save: %v", size, got, err)
		}
	}
}

// A terminal at 2e307 that is 1.7e308 wide and high: 2e307 - 1e308 rounds to -8e307, where a
// 1e308 note would end past 2e307, inside the terminal, so the old search put one at +Inf. A
// create of that size from the terminal lands just outside it, at a finite origin, and the board
// still saves.
func TestCreateWithOnlyASizeBesideAGiantTerminal(t *testing.T) {
	f := newFixture(t)
	terminal := model.Frame{X: 2e307, Y: 2e307, W: 1.7e308, H: 1.7e308}
	term := idOf(f.result("object.create", map[string]any{"type": "terminal", "props": map[string]any{}, "frame": terminal.JSON()}))
	got := frameAt(f.result("object.create", map[string]any{
		"type": "note", "caller": term, "props": map[string]any{"markdown": "n"}, "frame": map[string]any{"w": 1e308, "h": 1e308},
	}))
	if want := (model.Frame{X: -8.000000000000001e307, Y: 2e307, W: 1e308, H: 1e308}); got != want || got.Intersects(terminal) {
		t.Fatalf("a 1e308 create beside the giant terminal landed at %v, want %v", got, want)
	}
	if _, err := f.board.Snapshot().Encode(); err != nil {
		t.Fatalf("after a create at %v the board does not save: %v", got, err)
	}
}

// coverPastTheFloatRange creates terminals that reach past the float range on every side, which
// leave no 1e308 slot a board file holds, and returns the last.
func coverPastTheFloatRange(f *fixture) string {
	m := math.MaxFloat64
	var corner string
	for _, at := range [][2]float64{{-m, -m}, {1e293, -m}, {-m, 1e293}, {1e293, 1e293}} {
		corner = idOf(f.result("object.create", map[string]any{
			"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": at[0], "y": at[1], "w": m, "h": m},
		}))
	}
	return corner
}

// On that board a create of that size, from one of the terminals or from no caller, lands at the
// center anyway, and the board still saves.
func TestCreateWithOnlyASizeWhereNoSlotIsFinite(t *testing.T) {
	f := newFixture(t)
	corner := coverPastTheFloatRange(f)
	for _, caller := range []string{corner, ""} {
		params := map[string]any{"type": "note", "props": map[string]any{"markdown": "n"}, "frame": map[string]any{"w": 1e308, "h": 1e308}}
		if caller != "" {
			params["caller"] = caller
		}
		got := frameAt(f.result("object.create", params))
		if want := (model.Frame{X: -5e307, Y: -5e307, W: 1e308, H: 1e308}); got != want {
			t.Fatalf("a 1e308 create, caller %q, landed at %v, want %v", caller, got, want)
		}
		if _, err := f.board.Snapshot().Encode(); err != nil {
			t.Fatalf("after a create at %v the board does not save: %v", got, err)
		}
	}
}

// The same create inside object.batch, which settles what it wrote off the terminals it covers:
// every origin clear of them is past the float range, so the create keeps the center, and the
// board still saves.
func TestBatchCreateWithOnlyASizeWhereNoSlotIsFinite(t *testing.T) {
	f := newFixture(t)
	coverPastTheFloatRange(f)
	batch := f.result("object.batch", map[string]any{"ops": []any{map[string]any{"method": "object.create", "params": map[string]any{
		"type": "note", "props": map[string]any{"markdown": "n"}, "frame": map[string]any{"w": 1e308, "h": 1e308},
	}}}})
	result := batch["results"].([]any)[0].(map[string]any)
	stored, err := f.board.Object(idOf(result))
	if want := (model.Frame{X: -5e307, Y: -5e307, W: 1e308, H: 1e308}); err != nil || frameAt(result) != want || stored.Frame != want {
		t.Fatalf("a 1e308 create in a batch answered %v and holds %v (%v), want %v", frameAt(result), stored.Frame, err, want)
	}
	if _, err := f.board.Snapshot().Encode(); err != nil {
		t.Fatalf("after a batch create at %v the board does not save: %v", stored.Frame, err)
	}
}

// holding takes the board as a refused write must leave it, apart from the live board: its
// revision, its objects' ids and the board file it saves, which it must. The check it returns
// fails unless the board is still so, but for the revisions the write took: a failed step
// reverts what it wrote in one (Atomically).
func holding(t *testing.T, f *fixture) func(write string, revisions int) {
	t.Helper()
	take := func(revisions int) (int, []string, []byte) {
		t.Helper()
		s := f.board.Snapshot()
		s.Revision -= revisions
		file, err := s.Encode()
		if err != nil {
			t.Fatalf("the board does not save: %v", err)
		}
		return s.Revision, slices.Sorted(maps.Keys(f.board.Objects())), file
	}
	revision, ids, file := take(0)
	return func(write string, revisions int) {
		t.Helper()
		if r, i, fl := take(revisions); r != revision || !slices.Equal(i, ids) || !bytes.Equal(fl, file) {
			t.Fatalf("the refused %s wrote to the board: revision %d less %d, %d objects %v, file %s (was %d, %d %v, %s)",
				write, r+revisions, revisions, len(i), i, fl, revision, len(ids), ids, file)
		}
	}
}

// A question fitted to 1e308 at zoom 0.25 lays out 4e308 wide, past the float range. Its create,
// and the fit of one already on the board, are refused before either writes, and the board still
// saves.
func TestFitPastTheFloatRangeIsRefused(t *testing.T) {
	f := newFixture(t)
	props := questionProps(map[string]any{"zoom": 0.25})
	on := idOf(f.result("object.create", map[string]any{"type": "question", "props": props, "frame": model.Frame{W: 400, H: 300}.JSON()}))
	unchanged := holding(t, f)
	for _, c := range []struct {
		method string
		params map[string]any
	}{
		{"object.create", map[string]any{"type": "question", "props": props, "size": "fit", "frame": map[string]any{"w": 1e308}}},
		{"object.update", map[string]any{"id": on, "size": "fit", "frame": map[string]any{"w": 1e308}}},
	} {
		if code, message := errorOf(f.call(c.method, c.params)); code != "invalid_params" {
			t.Fatalf("%s fitted to 1e308 at zoom 0.25 answered %q: %s", c.method, code, message)
		}
		unchanged(c.method, 0)
	}
}

// A group around the giant terminal alone saves. A 1e308 create into it lands clear of the
// terminal, but the group around both would reach past the float range: the create is refused
// and its step reverted, so it leaves no tile, the group keeps its frame and members, the board
// file is as it was but for the step's one revision, and the board still saves.
func TestCreateIntoAGroupPastTheFloatRangeIsRefused(t *testing.T) {
	f := newFixture(t)
	term := idOf(f.result("object.create", map[string]any{
		"type": "terminal", "props": map[string]any{}, "frame": model.Frame{X: 2e307, Y: 2e307, W: 1.7e308, H: 1.7e308}.JSON(),
	}))
	group := idOf(f.result("object.create", map[string]any{"type": "group", "props": map[string]any{"members": []any{term}}}))
	unchanged, held := holding(t, f), f.board.Objects()[group].Clone()
	code, message := errorOf(f.call("object.create", map[string]any{
		"type": "note", "group": group, "props": map[string]any{"markdown": "n"}, "frame": map[string]any{"w": 1e308, "h": 1e308},
	}))
	if code != "invalid_params" {
		t.Fatalf("a 1e308 create into the group answered %q: %s", code, message)
	}
	if now := f.board.Objects()[group]; now.Frame != held.Frame || !reflect.DeepEqual(now.Props["members"], held.Props["members"]) {
		t.Fatalf("after the refused create the group is %v %v, was %v %v", now.Frame, now.Props["members"], held.Frame, held.Props["members"])
	}
	unchanged("create into the group", 1)
}

// A 1e308 note placed beside the giant terminal saves, but a group created around both would
// reach past the float range: the create is refused before it writes, leaves no group, and the
// board still saves.
func TestCreateAGroupPastTheFloatRangeIsRefused(t *testing.T) {
	f := newFixture(t)
	term := idOf(f.result("object.create", map[string]any{
		"type": "terminal", "props": map[string]any{}, "frame": model.Frame{X: 2e307, Y: 2e307, W: 1.7e308, H: 1.7e308}.JSON(),
	}))
	note := idOf(f.result("object.create", map[string]any{
		"type": "note", "caller": term, "props": map[string]any{"markdown": "n"}, "frame": map[string]any{"w": 1e308, "h": 1e308},
	}))
	unchanged := holding(t, f)
	code, message := errorOf(f.call("object.create", map[string]any{"type": "group", "props": map[string]any{"members": []any{term, note}}}))
	if code != "invalid_params" {
		t.Fatalf("a group around the giant terminal and the 1e308 note answered %q: %s", code, message)
	}
	unchanged("group create", 0)
}

// BenchmarkCreateWithoutFrame is an agent's write of a note it gave no frame on boards of 100,
// 200 and 600 objects, then its delete: placed beside the agent's terminal, which sits among the
// tiles, stacked on the agent's last answer; and, with no caller, at the board's center.
func BenchmarkCreateWithoutFrame(b *testing.B) {
	for _, size := range []struct{ tiles, arrows int }{{92, 6}, {183, 13}, {550, 40}} {
		objects := arrowBoardObjects(1, size.tiles, size.arrows)
		term := objects[size.tiles/3].ID
		objects[size.tiles/3].Type, objects[size.tiles/3].Props = model.Terminal, map[string]any{}
		b.Run(fmt.Sprintf("objects=%d", len(objects)), func(b *testing.B) {
			r, bd := openArrowBoard(b, objects)
			create := func(caller string) map[string]any {
				p := map[string]any{"board": bd.ID(), "type": "note", "props": map[string]any{"markdown": "finding"}, "frame": map[string]any{"w": 300.0, "h": 200.0}}
				if caller != "" {
					p["caller"] = caller
				}
				return p
			}
			callOK(b, r, "object.create", create(term))
			for _, c := range []struct{ name, caller string }{{"beside", term}, {"center", ""}} {
				b.Run(c.name, func(b *testing.B) {
					b.ReportAllocs()
					for b.Loop() {
						created := callOK(b, r, "object.create", create(c.caller))
						callOK(b, r, "object.delete", map[string]any{"id": idOf(created)})
					}
				})
			}
		})
	}
}
