package board

import (
	"fmt"
	"maps"
	"slices"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/store"
)

func TestGroupIndexParity(t *testing.T) {
	a := groupIndexObject("obj_a", model.Group, *frame(0, 0, 50, 50), "obj_leaf", "obj_leaf", "obj_peer", "obj_b", "obj_a", float64(7))
	a.CreatedBy = model.ActorFor(agentTile)
	a.Props["name"] = "legacy title"
	b := groupIndexBoard(FromSnapshot, []model.Object{
		groupIndexObject("obj_spare", model.Group, *frame(0, 0, 50, 50), "obj_peer"), // replaced below
		groupIndexObject("obj_leaf", model.Note, *frame(0, 0, 50, 50)),
		groupIndexObject("obj_peer", model.Note, *frame(160, 0, 50, 50)),
		groupIndexObject("obj_spare", model.Note, *frame(330, 0, 50, 50)),
		a,
		groupIndexObject("obj_b", model.Group, *frame(0, 0, 50, 50), "obj_a", "obj_leaf"),
		groupIndexObject("obj_c", model.Group, *frame(0, 0, 50, 50), "obj_b", "obj_missing"),
		groupIndexObject("obj_d", model.Group, *frame(0, 0, 50, 50), "obj_leaf", "obj_spare"),
	})
	check := func(stage string) {
		t.Run(stage, func(t *testing.T) {
			checkGroupIndexReads(t, b)
			checkGroupRefit(t, b)
		})
	}
	replay := func(stage string, step int, redo bool) {
		t.Helper()
		if got := replayOf(t, b, viewerA, step, redo); !got.pushed {
			t.Fatalf("%s did not replay: %+v", stage, got)
		}
		check(stage)
	}
	check("snapshot")
	patch := func(id string, members ...any) error {
		_, err := b.Update(id, nil, nil, nil, map[string]any{"members": members}, "", "")
		return err
	}
	viewerWrite(t, b, viewerA, 1, func() error { return patch("obj_a", "obj_a", "obj_b", "obj_spare") })
	check("member edit")
	replay("undo member edit", 1, false)
	replay("redo member edit", 1, true)
	viewerWrite(t, b, viewerA, 2, func() error { return b.Delete("obj_a", "") })
	check("group delete")
	replay("undo group delete", 2, false)
	replay("redo group delete", 2, true)
	if err := b.Delete("obj_spare", ""); err != nil {
		t.Fatal(err)
	}
	check("leaf delete")

	b.MaxLine = 1 << 20
	err := b.Sending(func() error {
		if err := patch("obj_b", "obj_peer"); err != nil {
			return err
		}
		if err := b.Delete("obj_d", ""); err != nil {
			return err
		}
		if _, err := b.Create(model.Group, map[string]any{"members": []any{"obj_peer"}}, nil, "", agentTile); err != nil {
			return err
		}
		checkGroupIndexReads(t, b)
		return nil
	}, func(bool) int { return 1 << 21 })
	requireTooLarge(t, err, "group write reply")
	b.MaxLine = 0
	check("refused sending")
}

func groupIndexObject(id string, typ model.ObjectType, f model.Frame, members ...any) model.Object {
	o := model.Object{ID: id, Type: typ, Frame: f, Rev: 1, CreatedBy: model.ActorFor("")}
	if typ == model.Group {
		o.Props = map[string]any{"members": members}
	}
	return o
}

func groupIndexBoard(load func(*store.Snapshot) *Board, objects []model.Object) *Board {
	format := store.Format
	return load(&store.Snapshot{Format: &format, ID: "brd", Revision: 1, Objects: objects})
}

func checkGroupIndexReads(t *testing.T, b *Board) {
	t.Helper()
	ids := append(b.sortedIDs(), "obj_a", "obj_spare", "obj_missing", "")
	for _, id := range ids {
		if got, want := b.GroupsContaining(id), scanGroupAncestors(b, id); !slices.Equal(got, want) {
			t.Errorf("GroupsContaining(%q) = %v, want %v", id, got, want)
		}
		for _, group := range []string{"", "obj_a", "obj_b"} {
			for _, caller := range []string{"", agentTile} {
				got, want := b.PlacementIgnore(id, caller, group), scanPlacementIgnore(b, id, caller, group)
				if !maps.Equal(got, want) {
					t.Errorf("PlacementIgnore(%q, %q, %q) = %v, want %v", id, caller, group, got, want)
				}
			}
		}
		if current, ok := b.objects[id]; ok {
			w, h := current.Frame.W+100, current.Frame.H+100
			if got, err := b.RefitFrame(id, w, h); err != nil || got != scanRefitFrame(b, current, w, h) {
				t.Errorf("RefitFrame(%q, %v, %v) = %v, %v; want %v", id, w, h, got, err, scanRefitFrame(b, current, w, h))
			}
		}
	}
}

// Scan from every candidate group down; an ancestor is reached only by following at least one edge.
func scanGroupAncestors(b *Board, id string) []string {
	var ancestors []string
	for _, gid := range b.sortedIDs() {
		seen := map[string]bool{}
		var reaches func(string) bool
		reaches = func(parent string) bool {
			g := b.objects[parent]
			if g.Type != model.Group || seen[parent] {
				return false
			}
			seen[parent] = true
			for _, member := range groupMembers(g) {
				if member == id || reaches(member) {
					return true
				}
			}
			return false
		}
		if reaches(gid) {
			ancestors = append(ancestors, gid)
		}
	}
	return ancestors
}

func scanPlacementIgnore(b *Board, subject, caller, group string) map[string]bool {
	ignoring := map[string]bool{}
	if subject != "" {
		ignoring[subject] = true
	}
	consider := map[string]bool{}
	for _, id := range []string{subject, group} {
		if id != "" {
			for _, gid := range scanGroupAncestors(b, id) {
				consider[gid] = true
			}
		}
	}
	if group != "" {
		consider[group] = true
	}
	for gid := range consider {
		ignoring[gid] = true
		g := b.objects[gid]
		if caller != "" && g.Type == model.Group && g.CreatedBy == model.ActorFor(caller) {
			ignoreOwnedMembers(gid, b.objects, ignoring)
		}
	}
	return ignoring
}

func scanRefitFrame(b *Board, current model.Object, w, h float64) model.Frame {
	ignoring := map[string]bool{current.ID: true}
	for gid, g := range b.objects {
		if g.Type == model.Group && slices.Contains(route.LeafMembers(gid, b.objects), current.ID) {
			ignoring[gid] = true
		}
	}
	if f, ok := LayoutRefit(current.Frame, w, h, b.BlockingFrames(ignoring, nil)); ok {
		return f
	}
	anchor := model.Frame{X: current.Frame.X, Y: current.Frame.Y, W: w, H: h}
	within := max(w, h)
	if f, ok := b.freeSlot(w, h, anchor, false, nil, []side{sideRight, sideBelow, sideLeft, sideAbove}, ignoring, &within); ok {
		return f
	}
	return anchor // All test fixtures use whole-point origins and finite dimensions.
}

func checkGroupRefit(t *testing.T, b *Board) {
	t.Helper()
	const id = "obj_leaf"
	want := &Board{objects: maps.Clone(b.objects)}
	moved := want.objects[id]
	moved.Frame.X += 2000
	want.objects[id] = moved
	order := scanGroupRefits(want, id, map[string]bool{})
	if err := b.CheckWrite(func() error {
		if _, err := b.Update(id, nil, &moved.Frame, nil, nil, "", ""); err != nil {
			return err
		}
		var got []string
		for _, event := range b.tx.events {
			if event.Name == EventObjectUpdated {
				if updated := event.Data.(map[string]any)["id"].(string); updated != id {
					got = append(got, updated)
				}
			}
		}
		if !slices.Equal(got, order) {
			t.Errorf("group refit order = %v, want %v", got, order)
		}
		for gid, g := range want.objects {
			if g.Type == model.Group && b.objects[gid].Frame != g.Frame {
				t.Errorf("refit %s = %v, want %v", gid, b.objects[gid].Frame, g.Frame)
			}
		}
		return nil
	}, nil); err != nil {
		t.Fatal(err)
	}
}

func scanGroupRefits(b *Board, id string, visited map[string]bool) []string {
	var order []string
	for _, gid := range b.sortedIDs() {
		g := b.objects[gid]
		if g.Type != model.Group || visited[gid] || !slices.Contains(groupMembers(g), id) {
			continue
		}
		if f, ok := b.fittedFrame(g); ok && f != g.Frame {
			g.Frame = f
			b.objects[gid] = g
			order = append(order, gid)
			next := maps.Clone(visited)
			next[id] = true
			order = append(order, scanGroupRefits(b, gid, next)...)
		}
	}
	return order
}

func TestGroupIndexRefitFrameKeepsGroupAncestorsAsObstacles(t *testing.T) {
	// Raw stored frames touch the outer group but do not overlap it until grown to the right.
	b := groupIndexBoard(fromSnapshot, []model.Object{
		groupIndexObject("obj_leaf", model.Note, *frame(0, 0, 50, 50)),
		groupIndexObject("obj_inner", model.Group, *frame(0, 70, 50, 50), "obj_leaf"),
		groupIndexObject("obj_outer", model.Group, *frame(50, 0, 50, 200), "obj_inner"),
	})
	for id, want := range map[string]model.Frame{
		"obj_leaf":  *frame(0, 0, 100, 50),
		"obj_inner": *frame(-50, 70, 100, 50),
	} {
		if got, err := b.RefitFrame(id, 100, 50); err != nil || got != want {
			t.Errorf("RefitFrame(%q) = %v, %v; want %v", id, got, err, want)
		}
	}
}

func TestGroupIndexUngroupedTileDoesNotAllocateOnBusyBoard(t *testing.T) {
	objects := make([]model.Object, 0, 600)
	for i := range 590 {
		objects = append(objects, groupIndexObject(fmt.Sprintf("obj_tile_%03d", i), model.Note, *frame(0, 0, 50, 50)))
	}
	for i := range 10 {
		objects = append(objects, groupIndexObject(fmt.Sprintf("obj_group_%02d", i), model.Group, *frame(0, 0, 50, 50), objects[i].ID))
	}
	b := groupIndexBoard(FromSnapshot, objects)
	const ungrouped = "obj_tile_589"
	if got := testing.AllocsPerRun(100, func() { b.GroupsContaining(ungrouped) }); got != 0 {
		t.Errorf("GroupsContaining allocated %v times per ungrouped lookup, want 0", got)
	}
	if got := testing.AllocsPerRun(100, func() { b.refitGroups(ungrouped, UserActor, "", nil) }); got != 0 {
		t.Errorf("refitGroups allocated %v times per ungrouped lookup, want 0", got)
	}
}
