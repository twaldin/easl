package router

import (
	"sort"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
)

// geomOp is the last geometry-producing batch op for an object. hold means a layout command
// or a refit-without-origin chose the frame; that position stays.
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

// geomOf records a create, including a frameless or size-only one, or an update that writes a
// frame. A size:fit without an origin holds: RefitFrame already chose.
func geomOf(method string, p map[string]any) (record, hold bool) {
	frame := asMap(p["frame"])
	_, hasX := frame["x"].(float64)
	_, hasY := frame["y"].(float64)
	switch method {
	case "object.create":
		return true, false
	case "object.update":
		if p["size"] == "fit" && !hasX && !hasY {
			return true, true
		}
		if p["frame"] == nil {
			return false, false
		}
		return true, false
	}
	return false, false
}

func pairKey(a, b string) string {
	if a > b {
		a, b = b, a
	}
	return a + "\x00" + b
}

// settleOverlaps moves batch objects whose final frames created overlap pairs that were not
// on the board before the batch. Later ops are considered first, so an earlier request keeps
// its spot. Layout and refit-without-origin are left as written.
func (r *Router) settleOverlaps(b *board.Board, results []map[string]any, last map[string]geomOp, pre map[string]model.Object) error {
	prePairs := map[string]bool{}
	for _, pair := range route.Overlaps(pre, nil) {
		if len(pair) == 2 {
			prePairs[pairKey(pair[0], pair[1])] = true
		}
	}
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
		if before, ok := pre[id]; ok && before.Frame == o.Frame {
			continue
		}
		op := last[id]
		ignoring := b.PlacementIgnore(id, op.caller, op.group)
		keep := map[string]bool{}
		for other := range b.Objects() {
			if prePairs[pairKey(id, other)] {
				keep[other] = true
			}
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
