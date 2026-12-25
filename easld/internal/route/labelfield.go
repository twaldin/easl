package route

import (
	"math"
	"slices"
)

// labelField is what labels were placed among, and the spots each was found.
type labelField struct {
	obstacles, groups []Rect
	routes            map[string][]Point // by arrow
	spots             map[string]*labelSpots
}

// labelSpots is what placeLabels finds of a label before it places any. It follows from the label's
// route and size and from what comes within labelReach of reach: its route and all its spots.
type labelSpots struct {
	route []Point
	size  Size
	reach edges
	// best is the first of its acceptable spots, open how many it has; best is all its spots when it
	// has none, for the label then takes the one with the fewest collisions.
	best []labelCandidate
	open int
}

// labelReach is past the farthest labelCandidates and collisions look from a label's route and spots
// for a tile, a title band, another arrow's line or a group's border: the 1.5 track spacings of a
// bundle, a tether's borderClearance, a spot's LabelClearance.
const labelReach = 1.5*ParallelSpacing + borderClearance + LabelClearance

// firstSpots is how many acceptable spots are kept of a label: nearly every label takes its first or
// one soon after, and all of them take some 30 KB a label. A variable for tests to run out of them.
var firstSpots = 8

// keptSpots is `spots`, a label's candidates, to keep, in memory of their own.
func keptSpots(spots []labelCandidate, open int) *labelSpots {
	if open > firstSpots {
		spots = spots[:firstSpots]
	}
	best := slices.Clone(spots)
	var feet []Point
	for _, spot := range spots {
		feet = append(feet, spot.leader...)
	}
	for i, spot := range spots {
		if n := len(spot.leader); n > 0 {
			best[i].leader, feet = feet[:n:n], feet[n:]
		}
	}
	return &labelSpots{best: best, open: open}
}

func reachOf(spots []labelCandidate, route []Point) edges {
	low, high := Point{math.Inf(1), math.Inf(1)}, Point{math.Inf(-1), math.Inf(-1)}
	add := func(x, y float64) {
		low, high = Point{min(low.X, x), min(low.Y, y)}, Point{max(high.X, x), max(high.Y, y)}
	}
	for _, spot := range spots {
		add(spot.rect.MinX(), spot.rect.MinY())
		add(spot.rect.MaxX(), spot.rect.MaxY())
		for _, p := range spot.leader {
			add(p.X, p.Y)
		}
	}
	for _, p := range route {
		add(p.X, p.Y)
	}
	return segmentEdges(low, high)
}

// spotsOf is the spots arrow id's label was found, nil for none.
func (f *labelField) spotsOf(id string) *labelSpots {
	if f == nil {
		return nil
	}
	return f.spots[id]
}

// stand: whether a label of `size` on `route` has the same spots still, `changed` being all that is
// not as it was. A coordinate that isn't finite is never apart from anything.
func (s *labelSpots) stand(route []Point, size Size, changed []edges) bool {
	return s.size == size && samePath(s.route, route) &&
		!slices.ContainsFunc(changed, func(c edges) bool { return !s.reach.apart(c, labelReach) })
}

// changedSince is the edges of all that only one of f and last holds: tiles, the sides of groups
// (labelReach is past the title band under the top one), and the segments of routes that differ.
func (f *labelField) changedSince(last *labelField) []edges {
	if last == nil {
		return nil
	}
	var changed []edges
	for _, r := range differing(f.obstacles, last.obstacles) {
		changed = append(changed, edgesOf(r))
	}
	lines := func(path []Point) {
		for i := range len(path) - 1 {
			changed = append(changed, segmentEdges(path[i], path[i+1]))
		}
	}
	for _, r := range differing(f.groups, last.groups) {
		corner := Point{r.MinX(), r.MinY()}
		lines([]Point{corner, {r.MaxX(), r.MinY()}, {r.MaxX(), r.MaxY()}, {r.MinX(), r.MaxY()}, corner})
	}
	for id, route := range f.routes {
		if was := last.routes[id]; !samePath(was, route) {
			lines(was)
			lines(route)
		}
	}
	for id, was := range last.routes {
		if _, ok := f.routes[id]; !ok {
			lines(was)
		}
	}
	return changed
}

// differing is the rects a and b don't hold as many of.
func differing(a, b []Rect) []Rect {
	if slices.Equal(a, b) {
		return nil
	}
	counts := make(map[Rect]int, len(a))
	for _, r := range a {
		counts[r]++
	}
	for _, r := range b {
		counts[r]--
	}
	var out []Rect
	for r, n := range counts {
		if n != 0 {
			out = append(out, r)
		}
	}
	return out
}
