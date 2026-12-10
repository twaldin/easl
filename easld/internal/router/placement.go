package router

import (
	"sort"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
)

// geomOp is the last placement decision for an object. A layout command holds the frame it chose.
type geomOp struct {
	index         int
	hold          bool
	allow         bool
	caller, group string
}

func overlapAllow(p map[string]any) (bool, error) {
	v, ok := p["overlap"]
	if !ok {
		return false, nil
	}
	if v == "allow" {
		return true, nil
	}
	return false, invalid(`overlap must be "allow"`)
}

func viewerGesture(p map[string]any) bool {
	_, viewer := p["viewer"]
	_, step := p["step"]
	return viewer || step
}

func placementExempt(typ model.ObjectType) bool {
	return typ == model.Group || typ == model.Arrow || typ == model.Shape
}

// explicitPlacement is a requested origin or an update frame, not automatic placement and not
// a size:fit that keeps its origin (that refit already avoids new overlaps).
func explicitPlacement(method string, p map[string]any, size *fit) bool {
	frame := asMap(p["frame"])
	_, hasX := frame["x"].(float64)
	_, hasY := frame["y"].(float64)
	switch method {
	case "object.create":
		return hasX || hasY
	case "object.update":
		if size != nil && !hasX && !hasY {
			return false
		}
		_, hasFrame := p["frame"]
		return hasFrame || (size != nil && (hasX || hasY))
	}
	return false
}

func (r *Router) wantsSeparation(method string, p map[string]any, fromUpsert bool, size *fit) bool {
	if viewerGesture(p) || !explicitPlacement(method, p, size) {
		return false
	}
	// A lone update is a user edit unless a terminal caller or an upsert owns it.
	if method == "object.update" && !fromUpsert && r.callerOf(p) == "" {
		return false
	}
	return true
}

// separateIf moves an explicit frame off a new accidental overlap before the write.
// overlap:allow, a remote drag, and a user update keep the requested frame.
func (r *Router) separateIf(method string, original, fitted map[string]any, fromUpsert bool, size *fit) (map[string]any, bool, error) {
	if _, err := overlapAllow(original); err != nil {
		return nil, false, err
	}
	if !r.wantsSeparation(method, original, fromUpsert, size) {
		return fitted, false, nil
	}
	allow, err := overlapAllow(original)
	if err != nil || allow {
		return fitted, false, err
	}
	return r.separateFrame(method, fitted)
}

func (r *Router) separateFrame(method string, p map[string]any) (map[string]any, bool, error) {
	var b *board.Board
	var current *model.Frame
	var id string
	var wasHidden bool
	var err error
	if method == "object.update" {
		id, err = str(p, "id")
		if err != nil {
			return nil, false, err
		}
		b, err = r.boardForObject(id)
		if err != nil {
			return nil, false, err
		}
		o, err := b.Object(id)
		if err != nil {
			return nil, false, err
		}
		if placementExempt(o.Type) || questionStaysArchived(o, p) {
			return p, false, nil
		}
		current = &o.Frame
		wasHidden = o.Hidden()
	} else {
		b, err = r.boardOf(p)
		if err != nil {
			return nil, false, err
		}
		if typ, ok := model.ParseObjectType(stringOf(p["type"])); ok && (placementExempt(typ) || (typ == model.Question && asMap(p["props"])["archived"] == true)) {
			return p, false, nil
		}
	}
	requested, err := parseFrame(p["frame"], current)
	if err != nil {
		return nil, false, err
	}
	group, _ := p["group"].(string)
	ignoring := b.PlacementIgnore(id, r.callerOf(p), group)
	keep := map[string]bool{}
	if current != nil && !wasHidden {
		for _, other := range b.Objects() {
			if ignoring[other.ID] || !route.CountsForOverlaps(other) || !current.Intersects(other.Frame) {
				continue
			}
			keep[other.ID] = true
		}
	}
	if !frameHits(requested, b.BlockingFrames(ignoring, keep)) {
		return p, false, nil
	}
	clear := board.ClearOrigin(requested, b.BlockingFrames(ignoring, nil))
	if clear.X == requested.X && clear.Y == requested.Y {
		return p, false, nil
	}
	out := copyParams(p)
	out["frame"] = clear.JSON()
	return out, true, nil
}

// questionStaysArchived is a question this write leaves archived, including an update that
// archives and moves in one call. Those frames are not relocated.
func questionStaysArchived(o model.Object, p map[string]any) bool {
	if o.Type != model.Question {
		return false
	}
	if v, present := asMap(p["props"])["archived"]; present {
		archived, _ := v.(bool)
		return archived
	}
	return o.Hidden()
}

func frameHits(frame model.Frame, blocked []model.Frame) bool {
	for _, o := range blocked {
		if frame.Intersects(o) {
			return true
		}
	}
	return false
}

// An originless refit doesn't replace the op that put the tile there.
func recordsPlacement(method string, p map[string]any) bool {
	if method == "object.create" {
		return true
	}
	if method != "object.update" || p["frame"] == nil {
		return false
	}
	frame := asMap(p["frame"])
	_, hasX := frame["x"].(float64)
	_, hasY := frame["y"].(float64)
	return p["size"] != "fit" || hasX || hasY
}

// overlapsBefore is what settleOverlaps needs of the board as a batch found it: each object's
// frame, and for each object the ones it overlapped by accident.
type overlapsBefore struct {
	frames   map[string]model.Frame
	partners map[string][]string
}

func overlapsBeforeBatch(objects map[string]model.Object) overlapsBefore {
	pre := overlapsBefore{frames: make(map[string]model.Frame, len(objects)), partners: map[string][]string{}}
	for id, o := range objects {
		pre.frames[id] = o.Frame
	}
	for _, pair := range route.Overlaps(objects, nil) {
		if len(pair) == 2 {
			pre.partners[pair[0]] = append(pre.partners[pair[0]], pair[1])
			pre.partners[pair[1]] = append(pre.partners[pair[1]], pair[0])
		}
	}
	return pre
}

// settleOverlaps moves batch objects whose final frames created overlap pairs that were not
// on the board before the batch. Later ops are considered first, so an earlier request keeps
// its spot. Layout commands are left as written.
func (r *Router) settleOverlaps(b *board.Board, results []map[string]any, last map[string]geomOp, pre overlapsBefore) error {
	ids := make([]string, 0, len(last))
	for id, op := range last {
		if op.hold || op.allow {
			continue
		}
		ids = append(ids, id)
	}
	sort.Slice(ids, func(i, j int) bool {
		if last[ids[i]].index != last[ids[j]].index {
			return last[ids[i]].index > last[ids[j]].index
		}
		return ids[i] > ids[j]
	})
	for _, id := range ids {
		o, err := b.Object(id)
		if err != nil || placementExempt(o.Type) || o.Hidden() {
			continue
		}
		if before, ok := pre.frames[id]; ok && before == o.Frame {
			continue
		}
		op := last[id]
		ignoring := b.PlacementIgnore(id, op.caller, op.group)
		keep := map[string]bool{}
		for _, other := range pre.partners[id] {
			keep[other] = true
		}
		blocked := b.BlockingFrames(ignoring, keep)
		if !frameHits(o.Frame, blocked) {
			continue
		}
		clear := board.ClearOrigin(o.Frame, b.BlockingFrames(ignoring, nil))
		if clear == o.Frame {
			continue
		}
		moved, err := b.Update(id, nil, &clear, nil, nil, op.caller, "")
		if err != nil {
			return err
		}
		if op.index < 0 || op.index >= len(results) {
			continue
		}
		results[op.index]["object"] = objectJSON(b.ReportedOne(moved))
		results[op.index]["placement"] = "moved"
	}
	return nil
}
