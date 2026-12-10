package route

import (
	"cmp"
	"slices"
	"sort"

	"github.com/twaldin/easl/easld/internal/model"
)

// Geometry is BoardGeometry: a board's objects as a value, with the arrow label sizes the
// drawing layer measured, and the routing drawn last (Settled), from which routes nothing has
// touched since keep their way.
//
// Label sizes come from AppKit text layout in Swift (DrawingStyle.arrowLabel: the caption in
// Shantell Sans 15 pt wrapped at 240 pt, chip = ceil(width) + 8 by ceil(height)), which isn't
// portable; nil LabelSizes routes as Swift's Board.arrowPaths does (no labels).
type Geometry struct {
	Objects    map[string]model.Object
	LabelSizes map[string]Size
	Settled    *Result
}

// Routes is a board's arrow routes from object frames alone, labels unmeasured: shorthand for
// Geometry{objects, labelSizes, nil}.Routes(nil, only).
func Routes(objects map[string]model.Object, labelSizes map[string]Size, only []string) map[string][]Point {
	return Geometry{Objects: objects, LabelSizes: labelSizes}.Routes(nil, only)
}

// sortedObjects is the objects `keep` keeps, in id order. It sorts their ids, not copies of the
// objects (a few hundred bytes each), which a board-sized sort spent most of its time moving.
func sortedObjects(objects map[string]model.Object, keep func(model.Object) bool) []model.Object {
	var ids []string
	for id, o := range objects {
		if keep(o) {
			ids = append(ids, id)
		}
	}
	slices.Sort(ids)
	out := make([]model.Object, len(ids))
	for i, id := range ids {
		out[i] = objects[id]
	}
	return out
}

// BlocksRoutes: whether arrows route around this object and count as crossing it: tiles, text,
// and filled shapes. Unfilled rects and ellipses, ink, arrows, and groups never block.
func BlocksRoutes(o model.Object) bool {
	if o.Hidden() {
		return false
	}
	switch o.Type {
	case model.Arrow, model.Group:
		return false
	case model.Shape:
		spec, ok := ParseShape(o.Props)
		if !ok {
			return false
		}
		return spec.Kind == ShapeText || (spec.Kind != ShapeInk && spec.Fill != FillNone)
	}
	return true
}

// LeafMembers: members of a group, nested groups expanded, without the groups themselves.
func LeafMembers(id string, objects map[string]model.Object) []string {
	seen := map[string]bool{id: true}
	var result []string
	queue := []string{id}
	for len(queue) > 0 {
		next := queue[len(queue)-1]
		queue = queue[:len(queue)-1]
		group, ok := objects[next]
		if !ok {
			continue
		}
		spec, ok := ParseGroup(group.Props)
		if !ok {
			continue
		}
		for _, member := range spec.Members {
			if seen[member] {
				continue
			}
			seen[member] = true
			o, ok := objects[member]
			if !ok {
				continue
			}
			if o.Type == model.Group {
				queue = append(queue, member)
			} else {
				result = append(result, member)
			}
		}
	}
	return result
}

// Routes is every arrow's routed polyline (BoardGeometry.routes(rows:only:)); `only` keeps just
// those arrows (all are routed together). `rows` gives code tiles' visual rows for ends bound to
// lines (one row per line when absent).
func (g Geometry) Routes(rows map[string]CodeRows, only []string) map[string][]Point {
	paths := g.Routing(rows).Paths
	if only == nil {
		return paths
	}
	keep := map[string]bool{}
	for _, id := range only {
		keep[id] = true
	}
	out := map[string][]Point{}
	for id, p := range paths {
		if keep[id] {
			out[id] = p
		}
	}
	return out
}

// Routing is every arrow's route and label placement, as drawn (BoardGeometry.routing): straight
// and orthogonal arrows between the same two objects offset apart; `avoid` arrows routed together
// around blocking objects; an end bound to `lines` of a code tile at that line's row; captions
// clear of tiles, group titles, other arrows, and each other where there is room.
func (g Geometry) Routing(rows map[string]CodeRows) *Result {
	type arrow struct {
		object model.Object
		spec   ArrowSpec
	}
	var arrows []arrow
	for _, o := range sortedObjects(g.Objects, func(o model.Object) bool { return o.Type == model.Arrow }) {
		if spec, ok := ParseArrow(o.Props); ok {
			arrows = append(arrows, arrow{o, spec})
		}
	}
	var parallel []ParallelArrow
	for _, a := range arrows {
		if a.spec.Route != Avoid {
			parallel = append(parallel, ParallelArrow{a.object.ID, a.spec.From.Object, a.spec.To.Object})
		}
	}
	offsets := ParallelOffsets(parallel)
	var connectors []Connector
	for _, a := range arrows {
		from, ok1 := g.arrowEnd(a.spec.From, rows)
		to, ok2 := g.arrowEnd(a.spec.To, rows)
		if !ok1 || !ok2 {
			continue
		}
		c := Connector{ID: a.object.ID, From: from, To: to, FromObject: a.spec.From.Object, ToObject: a.spec.To.Object}
		if size, ok := g.LabelSizes[a.object.ID]; ok {
			s := size
			c.Label = &s
		}
		if a.spec.Route != Avoid {
			c.Path = Path(from, to, a.spec.Route, offsets[a.object.ID], nil, ArrowGap)
		}
		connectors = append(connectors, c)
	}
	var obstacles []Obstacle
	for _, o := range sortedObjects(g.Objects, BlocksRoutes) {
		obstacles = append(obstacles, Obstacle{ID: o.ID, Rect: RectOf(o.Frame)})
	}
	return Router{Connectors: connectors, Obstacles: obstacles, Regions: g.Regions()}.Route(g.Settled)
}

// Regions is the board's groups as the router sees them: frame, leaf members, and flow.
func (g Geometry) Regions() []Region {
	var out []Region
	for _, o := range sortedObjects(g.Objects, func(o model.Object) bool {
		return o.Type == model.Group && o.Frame.W > 0 && o.Frame.H > 0
	}) {
		spec, ok := ParseGroup(o.Props)
		if !ok {
			continue
		}
		members := map[string]bool{}
		for _, id := range LeafMembers(o.ID, g.Objects) {
			if !g.Objects[id].Hidden() {
				members[id] = true
			}
		}
		out = append(out, Region{ID: o.ID, Frame: RectOf(o.Frame), Members: members, Flow: spec.Flow})
	}
	return out
}

// RegionsShown is BoardGeometry.regions(shown:): the groups as they are shown while objects are
// shown away from their frames (tiles held mid-drag): a group holding such a member, nested
// groups included, takes the frame the drop will fit it to; every other group keeps its frame.
func (g Geometry) RegionsShown(shown map[string]Rect) []Region {
	moved := map[string]bool{}
	for id, rect := range shown {
		if o, ok := g.Objects[id]; ok && RectOf(o.Frame) != rect {
			moved[id] = true
		}
	}
	regions := g.Regions()
	if len(moved) == 0 {
		return regions
	}
	type fit struct {
		rect Rect
		ok   bool
	}
	fitted := map[string]fit{}
	var frameOf func(id string, visiting map[string]bool) (Rect, bool)
	frameOf = func(id string, visiting map[string]bool) (Rect, bool) {
		if known, ok := fitted[id]; ok {
			return known.rect, known.ok
		}
		group, ok := g.Objects[id]
		if !ok {
			return Rect{}, false
		}
		spec, ok := ParseGroup(group.Props)
		if !ok {
			return Rect{}, false
		}
		result := RectOf(group.Frame)
		holds := false
		for _, leaf := range LeafMembers(id, g.Objects) {
			if moved[leaf] {
				holds = true
				break
			}
		}
		if holds {
			var rects []Rect
			for _, member := range spec.Members {
				o, ok := g.Objects[member]
				if member == id || visiting[member] || !ok || o.Hidden() || o.Type == model.Arrow || (o.Type == model.Group && (o.Frame.W <= 0 || o.Frame.H <= 0)) {
					continue
				}
				if o.Type == model.Group {
					inner := map[string]bool{id: true}
					for k := range visiting {
						inner[k] = true
					}
					if r, ok := frameOf(member, inner); ok {
						rects = append(rects, r)
					}
					continue
				}
				if r, ok := shown[member]; ok {
					rects = append(rects, r)
				} else {
					rects = append(rects, RectOf(o.Frame))
				}
			}
			if r, ok := spec.FrameAround(rects); ok {
				result = r
			}
		}
		fitted[id] = fit{result, true}
		return result, true
	}
	for i := range regions {
		if r, ok := frameOf(regions[i].ID, map[string]bool{}); ok {
			regions[i].Frame = r
		}
	}
	return regions
}

// arrowEnd is what a binding attaches to: a point, an object's frame (an ellipse's curve), the
// row of the first of `lines` on a code tile, or a diagram node's box. False when the object is
// gone or hidden.
func (g Geometry) arrowEnd(b Binding, rows map[string]CodeRows) (ArrowEnd, bool) {
	if b.IsPoint() {
		return PointEnd(b.Point), true
	}
	o, ok := g.Objects[b.Object]
	if !ok || o.Hidden() {
		return ArrowEnd{}, false
	}
	if b.Lines != nil && o.Type == model.Code {
		var r CodeRows
		if rows != nil {
			r = rows[b.Object]
		}
		return RowEnd(RectOf(o.Frame), CodeLineY(b.Lines.Start, o.Frame, o.Props, r)), true
	}
	if b.Node != nil && o.Type == model.Diagram {
		if rect, ok := diagramCanvasRect(*b.Node, o.Frame, o.Props); ok {
			return RectEnd(rect), true
		}
	}
	if o.Type == model.Shape {
		if spec, ok := ParseShape(o.Props); ok && spec.Kind == ShapeEllipse {
			return EllipseEnd(RectOf(o.Frame)), true
		}
	}
	return RectEnd(RectOf(o.Frame)), true
}

// CountsForOverlaps: whether an object can overlap others by accident: not arrows, ink, or
// unfilled rects and ellipses (annotations drawn over or around things).
func CountsForOverlaps(o model.Object) bool {
	if o.Hidden() || (o.Type == model.Group && (o.Frame.W <= 0 || o.Frame.H <= 0)) {
		return false
	}
	switch o.Type {
	case model.Arrow:
		return false
	case model.Shape:
		spec, ok := ParseShape(o.Props)
		if !ok {
			return true
		}
		return spec.Kind != ShapeInk && !((spec.Kind == ShapeRect || spec.Kind == ShapeEllipse) && spec.Fill == FillNone)
	}
	return true
}

// Overlaps is BoardGeometry.overlaps(scope:): pairs (sorted ids) of objects that overlap by
// accident, involving `scope` (every object when nil): CountsForOverlaps objects, a group and
// its (nested) members never. The pairs come in id order, by first id then second.
func Overlaps(objects map[string]model.Object, scope []string) [][]string {
	var inScope map[string]bool
	if scope != nil {
		inScope = make(map[string]bool, len(scope))
		for _, id := range scope {
			inScope[id] = true
		}
	}
	return overlaps(objects, inScope)
}

func overlaps(objects map[string]model.Object, scope map[string]bool) [][]string {
	groups := groupMembers{objects: objects, cache: map[string]map[string]bool{}}
	var pairs [][]string
	if scope == nil {
		pairs = overlapsAmong(objects, nil, &groups)
	} else {
		var targets []solidFrame
		inScope := make(map[string]bool, len(scope))
		for id, in := range scope {
			if o, ok := objects[id]; ok && in && CountsForOverlaps(o) {
				inScope[id] = true
				targets = append(targets, solidOf(&o))
			}
		}
		if len(targets) <= scanTargetsMax {
			pairs = overlapsWith(objects, targets, inScope, &groups)
		} else {
			pairs = overlapsAmong(objects, inScope, &groups)
		}
	}
	return sortedPairs(pairs)
}

// sortedPairs puts pairs in id order, by first id then second; no pairs is an empty list.
func sortedPairs(pairs [][]string) [][]string {
	sort.Slice(pairs, func(i, j int) bool {
		if pairs[i][0] != pairs[j][0] {
			return pairs[i][0] < pairs[j][0]
		}
		return pairs[i][1] < pairs[j][1]
	})
	if pairs == nil {
		return [][]string{}
	}
	return pairs
}

// groupMembers answers whether an object is in a group, nested groups included, reading each
// group's members once.
type groupMembers struct {
	objects map[string]model.Object
	cache   map[string]map[string]bool
}

func (g *groupMembers) of(group string) map[string]bool {
	if cached, ok := g.cache[group]; ok {
		return cached
	}
	all := map[string]bool{}
	for _, id := range LeafMembers(group, g.objects) {
		all[id] = true
	}
	queue := []string{group}
	for len(queue) > 0 {
		next := queue[len(queue)-1]
		queue = queue[:len(queue)-1]
		var props any
		if o, ok := g.objects[next]; ok {
			props = o.Props
		}
		spec, _ := ParseGroup(props)
		for _, member := range spec.Members {
			if o, ok := g.objects[member]; ok && o.Type == model.Group && !all[member] {
				all[member] = true
				queue = append(queue, member)
			}
		}
	}
	g.cache[group] = all
	return all
}

// together: whether a and b overlap by accident, both known to count for overlaps: their frames
// meet (Frame.intersects, not CGRect's), and neither is a group holding the other.
func (g *groupMembers) together(a, b *solidFrame) bool {
	if !a.frame.Intersects(b.frame) {
		return false
	}
	if a.group && g.of(a.id)[b.id] {
		return false
	}
	return !(b.group && g.of(b.id)[a.id])
}

type solidFrame struct {
	id     string
	frame  model.Frame
	group  bool
	scoped bool // in the scope a sweep is limited to
}

func solidOf(o *model.Object) solidFrame {
	return solidFrame{id: o.ID, frame: o.Frame, group: o.Type == model.Group}
}

func orderedPair(a, b string) []string {
	if b < a {
		a, b = b, a
	}
	return []string{a, b}
}

// scanTargetsMax is the most scope objects overlapsWith tests against every object's frame; a
// wider scope is swept, which sorts the board's left edges once, not once per object.
const scanTargetsMax = 8

// overlapsWith is the pairs that involve one of the targets (the scope objects that count for
// overlaps, inScope their ids), found by testing each against every object's frame, so cost
// grows with the board, not its square.
func overlapsWith(objects map[string]model.Object, targets []solidFrame, inScope map[string]bool, groups *groupMembers) [][]string {
	var pairs [][]string
	for _, o := range objects {
		other := solidOf(&o)
		for i := range targets {
			t := &targets[i]
			// A pair of two scope objects is found from the one that sorts first.
			if t.id == other.id || (inScope[other.id] && other.id < t.id) || !t.frame.Intersects(other.frame) || !CountsForOverlaps(o) {
				continue
			}
			if groups.together(t, &other) {
				pairs = append(pairs, orderedPair(t.id, other.id))
			}
		}
	}
	return pairs
}

// overlapsAmong is every overlapping pair with an object in scope (any, when it is nil), found
// by sweeping the objects' left edges, so objects far apart are never tested against each other.
func overlapsAmong(objects map[string]model.Object, scope map[string]bool, groups *groupMembers) [][]string {
	solid := make([]solidFrame, 0, len(objects))
	for _, o := range objects {
		if CountsForOverlaps(o) {
			s := solidOf(&o)
			s.scoped = scope == nil || scope[o.ID]
			solid = append(solid, s)
		}
	}
	// Sorting the left edges with their positions moves 16 bytes a swap, not a whole frame.
	order := make([]leftEdge, len(solid))
	for i := range solid {
		order[i] = leftEdge{solid[i].frame.X, int32(i)}
	}
	slices.SortFunc(order, func(a, b leftEdge) int { return cmp.Compare(a.x, b.x) })
	var pairs [][]string
	for i := range order {
		a := &solid[order[i].at]
		for _, next := range order[i+1:] {
			if next.x >= a.frame.MaxX() { // every later object starts no sooner
				break
			}
			if b := &solid[next.at]; (a.scoped || b.scoped) && groups.together(a, b) {
				pairs = append(pairs, orderedPair(a.id, b.id))
			}
		}
	}
	return pairs
}

type leftEdge struct {
	x  float64
	at int32
}
