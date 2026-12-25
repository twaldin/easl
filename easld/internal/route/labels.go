package route

import (
	"math"
	"slices"
	"sort"
)

type labelCandidate struct {
	rect   Rect
	leader []Point
	// onLine: centred on its own route (the chip interrupts the line).
	onLine bool
	// bundled: beside a stretch of its route other arrows run alongside, or led from one.
	bundled bool
	// tethered: beside a bundled stretch of its own line, led to a stretch where it runs alone.
	tethered bool
}

// placeLabels decides where each caption goes: beside its arrow's segments (the ones no other
// arrow runs along first, longest first) from their middles outward; then on the line itself;
// then leaderReaches away with a leader. A spot keeps off tiles, title bands, other arrows' lines
// and labels. Labels with the fewest clear spots go first; one left without takes a spot a single
// other label is in the way of when that one can move, else the spot with the fewest collisions.
//
// A label whose spots were found among last's things (nil for none), none of which has changed within
// its reach since, has the same spots: they are not found again. What the labels were placed among now
// is returned for the next time.
func placeLabels(connectors []Connector, routes [][]Point, obstacles, titles, groups []Rect, last *labelField) (map[string]Label, *labelField) {
	field := &labelField{obstacles: obstacles, groups: groups, routes: make(map[string][]Point, len(connectors)), spots: map[string]*labelSpots{}}
	for i, c := range connectors {
		field.routes[c.ID] = routes[i]
	}
	var labelled []int
	for i, c := range connectors {
		if c.Label != nil && len(routes[i]) >= 2 {
			labelled = append(labelled, i)
		}
	}
	if len(labelled) == 0 {
		return map[string]Label{}, field
	}
	segs := newLabelSegments(routes, obstacles, titles, groups)
	var scratch labelScratch
	candidates := map[int][]labelCandidate{}
	clearCount := map[int]int{}
	var scores []int
	// find gives label `index` its candidates and clearCount, and is their reach.
	find := func(index int) edges {
		all := labelCandidates(routes[index], index, *connectors[index].Label, segs, &scratch)
		// The label's collisions only look at what can reach its own spots.
		near := segs.near(all)
		// Acceptable spots, best first: clear beside or on the route, then beside it with another
		// line close by, then a clear leader; equals as found. A score under underCost picks one of
		// a few buckets, so the order is a counting sort.
		scores = scores[:0]
		var starts [underCost + 1]int
		for _, spot := range all {
			score := near.collisions(spot, index, nil, underCost)
			scores = append(scores, score)
			if score < underCost {
				starts[score+1]++
			}
		}
		for k := range underCost {
			starts[k+1] += starts[k]
		}
		reach := reachOf(all, routes[index])
		open := starts[underCost]
		if open == 0 {
			candidates[index] = keepSpots(all, &scratch)
		} else {
			spots := make([]labelCandidate, open)
			for k, score := range scores {
				if score < underCost {
					spots[starts[score]] = all[k]
					starts[score]++
				}
			}
			candidates[index] = spots
		}
		clearCount[index] = open
		return reach
	}
	// first says whose candidates are only their first few.
	first := map[int]bool{}
	changed := field.changedSince(last)
	for _, index := range labelled {
		c := connectors[index]
		spots := last.spotsOf(c.ID)
		if spots == nil || !spots.stand(routes[index], *c.Label, changed) {
			reach := find(index)
			spots = keptSpots(candidates[index], clearCount[index])
			spots.route, spots.size, spots.reach = routes[index], *c.Label, reach
		} else {
			candidates[index], clearCount[index], first[index] = spots.best, spots.open, len(spots.best) < spots.open
		}
		field.spots[c.ID] = spots
	}
	// all is every candidate of label `index`, best first.
	all := func(index int) []labelCandidate {
		if first[index] {
			find(index)
			first[index] = false
		}
		return candidates[index]
	}
	// clash: two placed labels in each other's way: chips closer than 2 points, or a leader
	// through the other chip.
	clash := func(a, b labelCandidate) bool {
		if a.rect.InsetBy(-2, -2).Intersects(b.rect.InsetBy(0.5, 0.5)) {
			return true
		}
		if len(a.leader) == 2 && segmentIntersects(a.leader[0], a.leader[1], b.rect) {
			return true
		}
		if len(b.leader) == 2 && segmentIntersects(b.leader[0], b.leader[1], a.rect) {
			return true
		}
		return false
	}
	order := append([]int(nil), labelled...)
	sort.SliceStable(order, func(a, b int) bool {
		ca, cb := clearCount[order[a]], clearCount[order[b]]
		if ca != cb {
			return ca < cb
		}
		return connectors[order[a]].ID < connectors[order[b]].ID
	})
	chosen := map[int]labelCandidate{}
	var stuck []int
	for _, index := range order {
		if clearCount[index] > 0 {
			place := func(spots []labelCandidate) bool {
				for _, spot := range spots {
					free := true
					for _, other := range chosen {
						if clash(spot, other) {
							free = false
							break
						}
					}
					if free {
						chosen[index] = spot
						return true
					}
				}
				return false
			}
			if tried := len(candidates[index]); place(candidates[index]) || place(all(index)[tried:]) {
				continue
			}
		}
		stuck = append(stuck, index)
		placed := make([]Rect, 0, len(chosen))
		for _, c := range chosen {
			placed = append(placed, c.rect)
		}
		fewest := math.MaxInt
		near := segs.near(candidates[index])
		for _, candidate := range candidates[index] {
			if count := near.collisions(candidate, index, placed, fewest); count < fewest {
				fewest = count
				chosen[index] = candidate
			}
		}
	}
	// A label left without a clear spot takes one that a single other label is in the way of,
	// when that label has another clear spot.
	for _, index := range stuck {
		if !(clearCount[index] > 0) {
			continue
		}
	search:
		for _, spot := range candidates[index] {
			var blocking []int
			for key, value := range chosen {
				if key != index && clash(spot, value) {
					blocking = append(blocking, key)
				}
			}
			if len(blocking) != 1 || !(clearCount[blocking[0]] > 0) {
				continue
			}
			other := blocking[0]
			for _, mv := range all(other) {
				if clash(mv, spot) {
					continue
				}
				hit := false
				for key, value := range chosen {
					if key != index && key != other && clash(mv, value) {
						hit = true
						break
					}
				}
				if hit {
					continue
				}
				chosen[other] = mv
				chosen[index] = spot
				break search
			}
		}
	}
	result := map[string]Label{}
	for index, spot := range chosen {
		// Off the slab every spot's leader shares.
		result[connectors[index].ID] = Label{Rect: spot.rect, Leader: slices.Clone(spot.leader)}
	}
	return result, field
}

// labelSegments: every route's segments, tiles, title bands, and group frames (whose borders a
// tether keeps off), for label collision tests, held as the edges those tests compare: segments'
// bounds as they are and half a point wider (padded, as a chip tests them), and by route (lines,
// for a chip's distance from its own); tiles as they are, and half a point in as a leader tests
// them (insets, whose edges are insetEdges).
type labelSegments struct {
	owners                        []int
	starts, ends                  []Point
	bounds, padded                []edges
	routes                        [][]Point
	lines                         [][]edges
	obstacles, titles, insetEdges []edges
	insets, groups                []Rect
}

func newLabelSegments(routes [][]Point, obstacles, titles, groups []Rect) *labelSegments {
	s := &labelSegments{routes: routes, groups: groups, obstacles: make([]edges, len(obstacles)), titles: make([]edges, len(titles)),
		insets: make([]Rect, len(obstacles)), insetEdges: make([]edges, len(obstacles)), lines: make([][]edges, len(routes))}
	for k, o := range obstacles {
		s.obstacles[k], s.insets[k] = edgesOf(o), o.InsetBy(0.5, 0.5)
		s.insetEdges[k] = edgesOf(s.insets[k])
	}
	for k, t := range titles {
		s.titles[k] = edgesOf(t)
	}
	for owner, route := range routes {
		for i := range len(route) - 1 {
			a, b := route[i], route[i+1]
			bounds := Rect{swiftMin(a.X, b.X), swiftMin(a.Y, b.Y), math.Abs(a.X - b.X), math.Abs(a.Y - b.Y)}
			s.owners = append(s.owners, owner)
			s.starts = append(s.starts, a)
			s.ends = append(s.ends, b)
			s.bounds = append(s.bounds, edgesOf(bounds))
			s.padded = append(s.padded, edgesOf(bounds.InsetBy(-0.5, -0.5)))
			s.lines[owner] = append(s.lines[owner], segmentEdges(a, b))
		}
	}
	return s
}

// edges: a rect's sides as Intersects compares them, whether it is null, and its extent: its
// largest coordinate or size, which the rounding of any side (its own, or standardized and inset,
// which a negative size can round far off) stays within a few ulps of.
type edges struct {
	x0, y0, x1, y1, extent float64
	null                   bool
}

func edgesOf(r Rect) edges {
	return edges{r.MinX(), r.MinY(), r.MaxX(), r.MaxY(), max(math.Abs(r.X), math.Abs(r.Y), math.Abs(r.W), math.Abs(r.H)), r.IsNull()}
}

// segmentEdges: segment a–b's bounds as edges, their size (b - a, which segmentIntersects and
// DistanceToSegment measure the segment by) in the extent: one whose size overflows is never apart.
func segmentEdges(a, b Point) edges {
	return edges{min(a.X, b.X), min(a.Y, b.Y), max(a.X, b.X), max(a.Y, b.Y),
		max(math.Abs(a.X), math.Abs(a.Y), math.Abs(b.X), math.Abs(b.Y), math.Abs(b.X-a.X), math.Abs(b.Y-a.Y)), false}
}

// intersects is Rect.Intersects of the rects e and o are the edges of.
func (e edges) intersects(o edges) bool {
	return !e.null && !o.null && e.x0 < o.x1 && o.x0 < e.x1 && e.y0 < o.y1 && o.y0 < e.y1
}

// apart: whether e and o keep more than `gap` apart on an axis, by a margin past any rounding of
// their sides. Then of a segment (segmentEdges) and a rect (edgesOf), no point of the segment comes
// within `gap` of the rect as segmentIntersects, DistanceToSegment and distanceToRectBorder
// compute it: none crosses the rect, and each distance is past `gap` or NaN. A NaN or infinite
// extent is never apart.
func (e edges) apart(o edges, gap float64) bool {
	margin := gap + 1e-6 + 1e-9*max(e.extent, o.extent)
	return e.x0 > o.x1+margin || e.x1 < o.x0-margin || e.y0 > o.y1+margin || e.y1 < o.y0-margin
}

// near is s cut down to what collisions can count for `spots`: the tiles, title bands, and other
// arrows' segments that come within reach of their bounds (a spot's own clearance, half a point
// more for a segment's bounds). The margin is wide enough that rounding never decides what is
// left out; a spot that isn't finite keeps everything.
func (s *labelSegments) near(spots []labelCandidate) *labelSegments {
	x0, y0, x1, y1 := math.Inf(1), math.Inf(1), math.Inf(-1), math.Inf(-1)
	add := func(x, y float64) {
		x0, y0, x1, y1 = min(x0, x), min(y0, y), max(x1, x), max(y1, y)
	}
	for _, spot := range spots {
		add(spot.rect.MinX(), spot.rect.MinY())
		add(spot.rect.MaxX(), spot.rect.MaxY())
		for _, p := range spot.leader {
			add(p.X, p.Y)
		}
	}
	for _, v := range []float64{x0, y0, x1, y1} {
		if math.IsInf(v, 0) || math.IsNaN(v) {
			return s
		}
	}
	spread := max(math.Abs(x0), math.Abs(y0), math.Abs(x1), math.Abs(y1))
	// reaches: e comes within reach, by a margin past any rounding of the spots' coordinates or
	// e's sides. A NaN side always reaches.
	reaches := func(e edges) bool {
		margin := LabelClearance + 1 + 1e-9*max(spread, e.extent)
		return !(e.x0 > x1+margin || e.x1 < x0-margin || e.y0 > y1+margin || e.y1 < y0-margin)
	}
	out := &labelSegments{routes: s.routes, lines: s.lines, groups: s.groups}
	for k, o := range s.obstacles {
		if reaches(o) {
			out.obstacles = append(out.obstacles, o)
			out.insets = append(out.insets, s.insets[k])
			out.insetEdges = append(out.insetEdges, s.insetEdges[k])
		}
	}
	for _, t := range s.titles {
		if reaches(t) {
			out.titles = append(out.titles, t)
		}
	}
	for k, b := range s.bounds {
		if reaches(b) {
			out.owners = append(out.owners, s.owners[k])
			out.starts = append(out.starts, s.starts[k])
			out.ends = append(out.ends, s.ends[k])
			out.bounds = append(out.bounds, b)
			out.padded = append(out.padded, s.padded[k])
		}
	}
	return out
}

// othersNear: whether another arrow's line comes within `reach` of `rect`.
func (s *labelSegments) othersNear(rect Rect, owner int, reach float64) bool {
	area := rect.InsetBy(-reach, -reach)
	sides := edgesOf(area)
	for k, o := range s.owners {
		if o == owner || !s.padded[k].intersects(sides) {
			continue
		}
		if segmentIntersects(s.starts[k], s.ends[k], area) {
			return true
		}
	}
	return false
}

// othersCrossing: how many other arrows' segments cross segment a–b.
func (s *labelSegments) othersCrossing(a, b Point, owner int) int {
	box := edgesOf(Rect{swiftMin(a.X, b.X), swiftMin(a.Y, b.Y), math.Abs(a.X - b.X), math.Abs(a.Y - b.Y)}.InsetBy(-0.5, -0.5))
	count := 0
	for k, o := range s.owners {
		if o != owner && s.bounds[k].intersects(box) && properlyIntersect(a, b, s.starts[k], s.ends[k]) {
			count++
		}
	}
	return count
}

// othersUnder: how many other arrows' segments run under `rect` (whose edges are `sides`).
func (s *labelSegments) othersUnder(rect Rect, sides edges, owner int) int {
	count := 0
	for k, o := range s.owners {
		if o != owner && s.padded[k].intersects(sides) && segmentIntersects(s.starts[k], s.ends[k], rect) {
			count++
		}
	}
	return count
}

// collisions: how bad a label at `candidate` would be, 0 when clear, counted up to `limit`: a
// tile, title band, placed label, or its own route under it (unless on it) counts coverCost;
// another arrow's line under it underCost; a leader leaderCost; another arrow nearer than its own
// (beside the route) 1; each line its leader crosses 3, and each tile or label coverCost. Every
// term adds, so the count stops once it reaches `limit` (callers tell nothing past it apart): the
// terms that test nothing come first, then the rest from the cheapest.
func (s *labelSegments) collisions(candidate labelCandidate, owner int, labels []Rect, limit int) int {
	rect := candidate.rect
	leader := candidate.leader
	led := len(leader) == 2
	count := 0
	if led {
		count += leaderCost
		if !candidate.tethered && hypot(leader[1].X-leader[0].X, leader[1].Y-leader[0].Y) > shortLeader+LabelClearance {
			count++
		}
	}
	// A leader from a bundle costs what a spot beside it does.
	if candidate.bundled {
		if leader == nil {
			count += bundleCost
		} else {
			count += bundleCost - leaderCost
		}
	}
	if count >= limit {
		return count
	}
	inner := rect.InsetBy(0.5, 0.5)
	sides := edgesOf(inner)
	for _, o := range s.obstacles {
		if o.intersects(sides) {
			count += coverCost
			if count >= limit {
				return count
			}
		}
	}
	for _, t := range s.titles {
		if t.intersects(sides) {
			count += coverCost
			if count >= limit {
				return count
			}
		}
	}
	for _, l := range labels {
		if l.InsetBy(-2, -2).Intersects(inner) {
			count += coverCost
			if count >= limit {
				return count
			}
		}
	}
	under := s.othersUnder(inner, sides, owner)
	count += underCost * under
	if count >= limit {
		return count
	}
	if led {
		if under == 0 && s.othersNear(rect, owner, 3) {
			count++
		}
		count += 3 * s.othersCrossing(leader[0], leader[1], owner)
		if count >= limit {
			return count
		}
		along := segmentEdges(leader[0], leader[1])
		for k, o := range s.insetEdges {
			if !along.apart(o, 0) && segmentIntersects(leader[0], leader[1], s.insets[k]) {
				count += coverCost
				if count >= limit {
					return count
				}
			}
		}
		for _, l := range labels {
			if segmentIntersects(leader[0], leader[1], l) {
				count += coverCost
				if count >= limit {
					return count
				}
			}
		}
	} else if under == 0 && !candidate.onLine && s.othersNear(rect, owner, LabelClearance-1) {
		count++
	}
	if count < limit && !candidate.onLine && pathWithin(s.routes[owner], s.lines[owner], rect, LabelClearance-1) {
		count += coverCost
	}
	return count
}

// pathWithin: whether `path` (its segments' edges `lines`) comes within `gap` of `rect`
// (distanceFromPath is under it), measured once a segment isn't apart from it.
func pathWithin(path []Point, lines []edges, rect Rect, gap float64) bool {
	sides := edgesOf(rect)
	for _, line := range lines {
		if !line.apart(sides, gap) {
			return distanceFromPath(path, rect) < gap
		}
	}
	return len(path) < 2 && distanceFromPath(path, rect) < gap
}

type stretch struct{ lo, hi float64 }

// footChunk is how many points of leaders a labelScratch allocates at a time.
const footChunk = 2048

// labelScratch is the memory placeLabels passes from one label's labelCandidates to the next.
type labelScratch struct {
	// spots is the slab a label's spots are built on, left behind (grown to what that label
	// needed) for the next label to overwrite: placeLabels copies out the spots it keeps.
	spots []labelCandidate
	// feet is the chunk the leaders are cut from, each two points with their capacity fixed. A
	// leader outlives its label's spots (a placed spot's is cloned only at the end), so a full
	// chunk is left to the leaders on it and a new one started, never reused.
	feet []Point
}

// keepSpots is `all`, the spots of a label with no clear one (scratch.spots, as labelCandidates left
// it), in memory that holds them alone, not what an earlier, larger label grew the slab to. Few
// spots (under half the slab's room) are copied out and the slab stays with scratch for the next
// label; none are nil, with no copy. Most of the slab in use, it goes to the label as it is, its
// tail cleared of the leaders an earlier label left there, and the next label starts a slab of its
// own. It stays a call of its own: inlined, it slows placeLabels' hot loop by 5-12%, though few
// labels reach it.
//
//go:noinline
func keepSpots(all []labelCandidate, scratch *labelScratch) []labelCandidate {
	switch {
	case len(all) == 0:
		return nil
	case len(all) < cap(all)/2:
		kept := make([]labelCandidate, len(all))
		copy(kept, all)
		return kept
	}
	clear(all[len(all):cap(all)])
	scratch.spots = nil
	return all[:len(all):len(all)]
}

// labelCandidates is the spots for one label on `route`, in a slab that is scratch.spots, so only
// valid until the next call with the same scratch (and not at all after scratch.spots is cleared).
func labelCandidates(route []Point, owner int, size Size, segs *labelSegments, scratch *labelScratch) []labelCandidate {
	spacing := ParallelSpacing * 1.5
	// Each segment's length that no other arrow runs alongside (within 1.5 track spacings).
	type ranked struct {
		index            int
		distinct, length float64
	}
	var ranks []ranked
	// The stretches of each segment other arrows run alongside (bundled), and those no other line
	// runs closer to than half a track spacing (where a leader's foot names this line alone).
	bundles := map[int][]stretch{}
	alone := map[int][]stretch{}
	for index := range len(route) - 1 {
		a, b := route[index], route[index+1]
		horizontal := math.Abs(a.Y-b.Y) < 0.5
		vertical := math.Abs(a.X-b.X) < 0.5
		length := hypot(b.X-a.X, b.Y-a.Y)
		if !(length > 0.5) {
			continue
		}
		low, high := swiftMin(a.Y, b.Y), swiftMax(a.Y, b.Y)
		if horizontal {
			low, high = swiftMin(a.X, b.X), swiftMax(a.X, b.X)
		}
		var covered, close []stretch
		if horizontal || vertical {
			for k, o := range segs.owners {
				if o == owner {
					continue
				}
				p, q := segs.starts[k], segs.ends[k]
				var parallel bool
				var gap, pl, ph float64
				if horizontal {
					parallel, gap = math.Abs(p.Y-q.Y) < 0.5, math.Abs(p.Y-a.Y)
					pl, ph = swiftMin(p.X, q.X), swiftMax(p.X, q.X)
				} else {
					parallel, gap = math.Abs(p.X-q.X) < 0.5, math.Abs(p.X-a.X)
					pl, ph = swiftMin(p.Y, q.Y), swiftMax(p.Y, q.Y)
				}
				if !parallel || !(gap < spacing) {
					continue
				}
				l, h := swiftMax(low, pl), swiftMin(high, ph)
				if !(h > l) {
					continue
				}
				covered = append(covered, stretch{l, h})
				if gap < ParallelSpacing/2 {
					close = append(close, stretch{l, h})
				}
			}
		}
		union := 0.0
		reach := math.Inf(-1)
		sortedCovered := append([]stretch(nil), covered...)
		sort.SliceStable(sortedCovered, func(x, y int) bool { return sortedCovered[x].lo < sortedCovered[y].lo })
		for _, st := range sortedCovered {
			start := swiftMax(st.lo, reach)
			if st.hi > start {
				union += st.hi - start
			}
			reach = swiftMax(reach, st.hi)
		}
		ranks = append(ranks, ranked{index, length - union, length})
		bundles[index] = covered
		if !(horizontal || vertical) {
			continue
		}
		var free []stretch
		open := low
		sort.SliceStable(close, func(x, y int) bool { return close[x].lo < close[y].lo })
		for _, st := range close {
			if st.lo > open {
				free = append(free, stretch{open, st.lo})
			}
			open = swiftMax(open, st.hi)
		}
		if high > open {
			free = append(free, stretch{open, high})
		}
		var kept []stretch
		for _, st := range free {
			if st.hi-st.lo >= 8 {
				kept = append(kept, st)
			}
		}
		alone[index] = kept
	}
	// Descending by (distinct, length, -index).
	sort.SliceStable(ranks, func(x, y int) bool {
		a, b := ranks[x], ranks[y]
		if a.distinct != b.distinct {
			return a.distinct > b.distinct
		}
		if a.length != b.length {
			return a.length > b.length
		}
		return -a.index > -b.index
	})
	w, h := size.W, size.H
	clearance := LabelClearance
	first, last := route[0], route[len(route)-1]
	// Room for a chip on the line at each spot and two beside it per reach (a segment shorter
	// than the chip hangs more), on one slab, and a chunk of leaders at a time.
	total := 0
	for _, seg := range ranks {
		total += len(fractions(seg.length))
	}
	out := scratch.spots[:0]
	if room := total * (3 + 2*len(leaderReaches)); cap(out) < room {
		out = make([]labelCandidate, 0, room)
	}
	lead := func(foot, end Point) []Point {
		if len(scratch.feet)+2 > cap(scratch.feet) {
			scratch.feet = make([]Point, 0, min(footChunk, total*4*len(leaderReaches)))
		}
		scratch.feet = append(scratch.feet, foot, end)
		n := len(scratch.feet)
		return scratch.feet[n-2 : n : n]
	}
	// bundled: whether a chip beside segment `index` spanning low…high along it (a leader: its
	// foot) sits by a bundled stretch.
	bundled := func(index int, low, high float64) bool {
		for _, st := range bundles[index] {
			if swiftMin(st.hi, high)-swiftMax(st.lo, low) > 0 {
				return true
			}
		}
		return false
	}
	aloneKeys := make([]int, 0, len(alone))
	for k := range alone {
		aloneKeys = append(aloneKeys, k)
	}
	sort.Ints(aloneKeys)
	// tether: the shortest leader from `chip` straight to a stretch where the route runs alone,
	// within the chip's extent, longer than the chip's clearance and no longer than the longest
	// leader.
	tether := func(chip Rect) []Point {
		var best []Point
		shortest := leaderReaches[len(leaderReaches)-1] + clearance
		for _, index := range aloneKeys {
			stretches := alone[index]
			a, b := route[index], route[index+1]
			horizontal := math.Abs(a.Y-b.Y) < 0.5
			var across, s0, s1, near, far float64
			if horizontal {
				across, s0, s1 = a.Y, chip.MinX()+4, chip.MaxX()-4
				near, far = chip.MinY(), chip.MaxY()
			} else {
				across, s0, s1 = a.X, chip.MinY()+4, chip.MaxY()-4
				near, far = chip.MinX(), chip.MaxX()
			}
			if !(across < near || across > far) {
				continue
			}
			edge := far
			if across < near {
				edge = near
			}
			length := math.Abs(edge - across)
			if !(length > clearance+1 && length < shortest) {
				continue
			}
			for _, st := range stretches {
				from, to := swiftMax(st.lo, s0), swiftMin(st.hi, s1)
				if !(to >= from) {
					continue
				}
				// Off group borders it would run along: the spot in the stretch farthest from them
				// (up to borderClearance), nearest its middle.
				low, high := swiftMin(across, edge), swiftMax(across, edge)
				var borders []float64
				for _, f := range segs.groups {
					start, end := f.MinX(), f.MaxX()
					if horizontal {
						start, end = f.MinY(), f.MaxY()
					}
					if !(start < high && end > low) {
						continue
					}
					if horizontal {
						borders = append(borders, f.MinX(), f.MaxX())
					} else {
						borders = append(borders, f.MinY(), f.MaxY())
					}
				}
				middle := (from + to) / 2
				spots := []float64{middle, from, to}
				for _, bd := range borders {
					for _, v := range []float64{bd - borderClearance, bd + borderClearance} {
						if v >= from && v <= to {
							spots = append(spots, v)
						}
					}
				}
				room := func(t float64) float64 {
					if len(borders) == 0 {
						return borderClearance
					}
					least := math.Abs(borders[0] - t)
					for _, bd := range borders[1:] {
						if d := math.Abs(bd - t); d < least {
							least = d
						}
					}
					return swiftMin(borderClearance, least)
				}
				// max by (room, -|t - middle|): the first of equals.
				t := spots[0]
				for _, v := range spots[1:] {
					rt, rv := room(t), room(v)
					if rt < rv || (rt == rv && -math.Abs(t-middle) < -math.Abs(v-middle)) {
						t = v
					}
				}
				if horizontal {
					best = []Point{{t, across}, {t, edge}}
				} else {
					best = []Point{{across, t}, {edge, t}}
				}
				shortest = length
				break
			}
		}
		return best
	}
	// add keeps `spot`, unless a chip on the line that would hide the arrowhead or the tail; one
	// beside a bundle is tried first led to where its line runs alone.
	add := func(spot labelCandidate) {
		if spot.onLine {
			if spot.rect.InsetBy(-12, -12).Contains(last) || spot.rect.InsetBy(-6, -6).Contains(first) {
				return
			}
			out = append(out, spot)
			return
		}
		if spot.bundled && spot.leader == nil {
			if leader := tether(spot.rect); leader != nil {
				out = append(out, labelCandidate{rect: spot.rect, leader: leader, tethered: true})
			}
		}
		out = append(out, spot)
	}
	// Beside the route, on it (-1), then leaders.
	reaches := []float64{clearance, -1}
	for _, r := range leaderReaches {
		reaches = append(reaches, r+clearance)
	}
	for _, reach := range reaches {
		onLine := reach < 0
		leader := reach > clearance
		for _, seg := range ranks {
			a, b := route[seg.index], route[seg.index+1]
			horizontal := math.Abs(a.Y-b.Y) < 0.5
			vertical := math.Abs(a.X-b.X) < 0.5
			for _, fraction := range fractions(seg.length) {
				switch {
				case horizontal:
					low, high := swiftMin(a.X, b.X), swiftMax(a.X, b.X)
					x := low + float64((high-low)*fraction)
					if high-low >= w {
						x = swiftMin(swiftMax(x, low+w/2), high-w/2)
					}
					if onLine {
						add(labelCandidate{rect: Rect{x - w/2, a.Y - h/2, w, h}, onLine: true})
						continue
					}
					// Centred on the spot, or (a segment shorter than the chip) hanging off either
					// end of it.
					shifts := []float64{0}
					if !(high-low >= w) {
						shifts = []float64{0, w/2 - 10, 10 - w/2}
					}
					for _, shift := range shifts {
						above := Rect{x - w/2 + shift, a.Y - reach - h, w, h}
						below := Rect{x - w/2 + shift, a.Y + reach, w, h}
						ca := labelCandidate{rect: above}
						cb := labelCandidate{rect: below}
						if leader {
							ca.leader = lead(Point{x, a.Y}, Point{x, above.MaxY()})
							cb.leader = lead(Point{x, a.Y}, Point{x, below.MinY()})
							ca.bundled = bundled(seg.index, x-0.5, x+0.5)
							cb.bundled = ca.bundled
						} else {
							ca.bundled = bundled(seg.index, above.MinX(), above.MaxX())
							cb.bundled = bundled(seg.index, below.MinX(), below.MaxX())
						}
						add(ca)
						add(cb)
					}
				case vertical:
					low, high := swiftMin(a.Y, b.Y), swiftMax(a.Y, b.Y)
					y := low + float64((high-low)*fraction)
					if high-low >= h {
						y = swiftMin(swiftMax(y, low+h/2), high-h/2)
					}
					if onLine {
						add(labelCandidate{rect: Rect{a.X - w/2, y - h/2, w, h}, onLine: true})
						continue
					}
					right := Rect{a.X + reach, y - h/2, w, h}
					left := Rect{a.X - reach - w, y - h/2, w, h}
					var spanBundled bool
					if leader {
						spanBundled = bundled(seg.index, y-0.5, y+0.5)
					} else {
						spanBundled = bundled(seg.index, y-h/2, y+h/2)
					}
					cr := labelCandidate{rect: right, bundled: spanBundled}
					cl := labelCandidate{rect: left, bundled: spanBundled}
					if leader {
						cr.leader = lead(Point{a.X, y}, Point{right.MinX(), y})
						cl.leader = lead(Point{a.X, y}, Point{left.MaxX(), y})
					}
					add(cr)
					add(cl)
				default:
					length := hypot(b.X-a.X, b.Y-a.Y)
					point := Point{a.X + float64((b.X-a.X)*fraction), a.Y + float64((b.Y-a.Y)*fraction)}
					if onLine {
						add(labelCandidate{rect: Rect{point.X - w/2, point.Y - h/2, w, h}, onLine: true})
						continue
					}
					normal := Point{(a.Y - b.Y) / length, (b.X - a.X) / length}
					if normal.Y > 0 {
						normal = Point{-normal.X, -normal.Y}
					}
					for _, sign := range []float64{1, -1} {
						n := Point{normal.X * sign, normal.Y * sign}
						lift := float64(math.Abs(n.X)*w)/2 + float64(math.Abs(n.Y)*h)/2 + reach
						center := Point{point.X + float64(n.X*lift), point.Y + float64(n.Y*lift)}
						rect := Rect{center.X - w/2, center.Y - h/2, w, h}
						edge := Point{center.X - float64(n.X*(lift-reach)), center.Y - float64(n.Y*(lift-reach))}
						c := labelCandidate{rect: rect}
						if leader {
							c.leader = lead(point, edge)
						}
						add(c)
					}
				}
			}
		}
	}
	scratch.spots = out
	return out
}

// fractionTable[n]: the n+1 spots that cut a segment in n, from its middle outward.
var fractionTable = func() (table [25][]float64) {
	for steps := 2; steps < len(table); steps++ {
		out := make([]float64, steps+1)
		for k := range out {
			out[k] = float64(k) / float64(steps)
		}
		sort.SliceStable(out, func(x, y int) bool {
			dx, dy := math.Abs(out[x]-0.5), math.Abs(out[y]-0.5)
			if dx != dy {
				return dx < dy
			}
			return out[x] < out[y]
		})
		table[steps] = out
	}
	return table
}()

// fractions: spots along a segment of `length`, from its middle outward, about every 12 pt
// (fractionTable's, read only).
func fractions(length float64) []float64 {
	return fractionTable[max(2, min(24, int(length/12)))]
}

// properlyIntersect: whether segments a–b and c–d cross at a point inside both (touching ends
// or running along each other doesn't count).
func properlyIntersect(a, b, c, d Point) bool {
	cross := func(o, p, q Point) float64 {
		return float64((p.X-o.X)*(q.Y-o.Y)) - float64((p.Y-o.Y)*(q.X-o.X))
	}
	d1, d2, d3, d4 := cross(c, d, a), cross(c, d, b), cross(a, b, c), cross(a, b, d)
	scale := float64(swiftMax(1, float64(hypot(b.X-a.X, b.Y-a.Y)*hypot(d.X-c.X, d.Y-c.Y))) * 1e-6)
	return ((d1 > scale && d2 < -scale) || (d1 < -scale && d2 > scale)) && ((d3 > scale && d4 < -scale) || (d3 < -scale && d4 > scale))
}
