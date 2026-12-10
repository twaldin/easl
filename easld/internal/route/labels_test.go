package route

import (
	"fmt"
	"maps"
	"math"
	"math/rand/v2"
	"runtime"
	"slices"
	"testing"
	"weak"

	"github.com/twaldin/easl/easld/internal/model"
)

// denseBoard is a seeded board of tiles packed in loose rows, a group over two of them, and
// captioned arrows of every route style between near neighbours.
func denseBoard(seed uint64) Geometry {
	rng := rand.New(rand.NewPCG(seed, seed))
	var b board
	objects := map[string]model.Object{}
	var tiles []model.Object
	for i := range 120 {
		t := b.tile(float64(i%12*260+rng.IntN(40)), float64(i/12*200+rng.IntN(30)), float64(120+rng.IntN(100)), float64(60+rng.IntN(80)))
		tiles = append(tiles, t)
		objects[t.ID] = t
	}
	g := b.group(tiles[13:15], "down")
	objects[g.ID] = g
	labels := map[string]Size{}
	styles := []string{"avoid", "straight", "orthogonal"}
	for a := range 30 {
		from := rng.IntN(len(tiles))
		to := min(from+1+rng.IntN(13), len(tiles)-1)
		if to == from {
			to = from - 1
		}
		arrow := b.arrow(tiles[from], tiles[to], fmt.Sprintf("label %d", a), styles[a%len(styles)])
		objects[arrow.ID] = arrow
		labels[arrow.ID] = Size{W: float64(40 + rng.IntN(80)), H: 20}
	}
	return Geometry{Objects: objects, LabelSizes: labels}
}

// negativeWidthBoard is a captioned line along a group's title band, beside a tile whose stored
// width is negative and huge: the tile's own right edge is at -1000, but standardized and inset
// (as a leader is tested against it) its right edge rounds to 0, over the line.
func negativeWidthBoard() Geometry {
	var b board
	tile := b.tile(-1000, -300, -1e22, 295)
	member := b.tile(-200, 40, 300, 100)
	group := b.group([]model.Object{member}, "")
	line := b.line(Point{-90, 0}, Point{-20, 0})
	line.Props["label"] = "calls"
	return Geometry{
		Objects:    map[string]model.Object{tile.ID: tile, member.ID: member, group.ID: group, line.ID: line},
		LabelSizes: map[string]Size{line.ID: {W: 48, H: 20}},
	}
}

// tangledBoard is a seeded board of tiles packed so they overlap, a group, and captioned arrows
// of every route style, some bundled (two between the same tiles), some with a free end, with
// chips from a dot to wider than the segments they sit by, all `offset` from the origin.
func tangledBoard(seed uint64, offset float64) Geometry {
	rng := rand.New(rand.NewPCG(seed, seed))
	var b board
	objects := map[string]model.Object{}
	var tiles []model.Object
	for i := range 48 {
		t := b.tile(offset+float64(i%8*110+rng.IntN(60)), offset+float64(i/8*90+rng.IntN(50)), float64(60+rng.IntN(160)), float64(40+rng.IntN(120)))
		tiles = append(tiles, t)
		objects[t.ID] = t
	}
	g := b.group(tiles[9:11], "right")
	objects[g.ID] = g
	labels := map[string]Size{}
	styles := []string{"avoid", "straight", "orthogonal"}
	for a := range 24 {
		from := rng.IntN(len(tiles))
		to := (from + 1 + rng.IntN(10)) % len(tiles)
		arrows := []model.Object{b.arrow(tiles[from], tiles[to], fmt.Sprintf("label %d", a), styles[a%len(styles)])}
		if a%5 == 0 {
			arrows = append(arrows, b.arrow(tiles[from], tiles[to], fmt.Sprintf("label %d too", a), styles[a%len(styles)]))
		}
		if a%7 == 3 {
			arrows[0].Props["to"] = map[string]any{"point": []any{tiles[to].Frame.X - 40, tiles[to].Frame.Y + 20}}
		}
		for _, arrow := range arrows {
			objects[arrow.ID] = arrow
			labels[arrow.ID] = []Size{{W: 6, H: 4}, {W: float64(30 + rng.IntN(90)), H: 20}, {W: float64(260 + rng.IntN(200)), H: 28}}[rng.IntN(3)]
		}
	}
	return Geometry{Objects: objects, LabelSizes: labels}
}

// labelInputs is what placeLabels gets for g's arrows (by id): their routes, the tiles, and the
// groups' title bands and frames.
type labelInputs struct {
	ids                       []string
	routes                    [][]Point
	obstacles, titles, frames []Rect
}

func labelInputsOf(g Geometry) labelInputs {
	routing := g.Routing(nil)
	in := labelInputs{ids: slices.Sorted(maps.Keys(routing.Paths))}
	for _, id := range in.ids {
		in.routes = append(in.routes, routing.Paths[id])
	}
	for _, o := range sortedObjects(g.Objects, BlocksRoutes) {
		in.obstacles = append(in.obstacles, RectOf(o.Frame))
	}
	for _, region := range g.Regions() {
		in.titles, in.frames = append(in.titles, region.Title()), append(in.frames, region.Frame)
	}
	return in
}

// A label's spots collide with the tiles, title bands, and lines near them exactly as with every
// one on the board, as placeLabels asks (alone, short of an acceptable score; among placed labels,
// in full), so it counts only those near.
func TestLabelSpotsCollideWithWhatIsNearThemAsWithEverything(t *testing.T) {
	boards := []Geometry{geometry(t, atlas(t), nil), negativeWidthBoard()}
	for seed := range uint64(3) {
		boards = append(boards, denseBoard(seed))
	}
	for n, g := range boards {
		in := labelInputsOf(g)
		segs := newLabelSegments(in.routes, in.obstacles, in.titles, in.frames)
		for owner, id := range in.ids {
			size, ok := g.LabelSizes[id]
			if !ok {
				continue
			}
			spots := labelCandidates(in.routes[owner], owner, size, segs, &labelScratch{})
			near := segs.near(spots)
			type ask struct {
				placed []Rect
				limit  int
			}
			asks := []ask{{nil, underCost}, {[]Rect{spots[0].rect, spots[len(spots)/2].rect}, math.MaxInt}}
			for _, spot := range spots {
				for _, a := range asks {
					if got, want := near.collisions(spot, owner, a.placed, a.limit), segs.collisions(spot, owner, a.placed, a.limit); got != want {
						t.Fatalf("board %d, %s at %+v (limit %d): %d collisions near, %d with everything", n, id, spot.rect, a.limit, got, want)
					}
				}
			}
		}
	}
}

// referenceCollisions is collisions with every term counted in full, each tile, title band, and
// other arrow's segment tested on its own rect.
func referenceCollisions(routes [][]Point, obstacles, titles []Rect, candidate labelCandidate, owner int, labels []Rect) int {
	rect := candidate.rect
	inner := rect.InsetBy(0.5, 0.5)
	bounds := func(a, b Point) Rect {
		return Rect{swiftMin(a.X, b.X), swiftMin(a.Y, b.Y), math.Abs(a.X - b.X), math.Abs(a.Y - b.Y)}
	}
	// others: how many other arrows' segments pass `test`.
	others := func(test func(a, b Point) bool) int {
		n := 0
		for o, route := range routes {
			for i := range len(route) - 1 {
				if o != owner && test(route[i], route[i+1]) {
					n++
				}
			}
		}
		return n
	}
	near := func(reach float64) bool {
		area := rect.InsetBy(-reach, -reach)
		return others(func(a, b Point) bool {
			return bounds(a, b).InsetBy(-0.5, -0.5).Intersects(area) && segmentIntersects(a, b, area)
		}) > 0
	}
	count := 0
	for _, o := range append(slices.Clone(obstacles), titles...) {
		if o.Intersects(inner) {
			count += coverCost
		}
	}
	for _, l := range labels {
		if l.InsetBy(-2, -2).Intersects(inner) {
			count += coverCost
		}
	}
	under := others(func(a, b Point) bool {
		return bounds(a, b).InsetBy(-0.5, -0.5).Intersects(inner) && segmentIntersects(a, b, inner)
	})
	count += underCost * under
	if leader := candidate.leader; len(leader) == 2 {
		count += leaderCost
		if !candidate.tethered && hypot(leader[1].X-leader[0].X, leader[1].Y-leader[0].Y) > shortLeader+LabelClearance {
			count++
		}
		if under == 0 && near(3) {
			count++
		}
		box := bounds(leader[0], leader[1]).InsetBy(-0.5, -0.5)
		count += 3 * others(func(a, b Point) bool {
			return bounds(a, b).Intersects(box) && properlyIntersect(leader[0], leader[1], a, b)
		})
		for _, o := range obstacles {
			if segmentIntersects(leader[0], leader[1], o.InsetBy(0.5, 0.5)) {
				count += coverCost
			}
		}
		for _, l := range labels {
			if segmentIntersects(leader[0], leader[1], l) {
				count += coverCost
			}
		}
	} else if under == 0 && !candidate.onLine && near(LabelClearance-1) {
		count++
	}
	if candidate.bundled {
		if candidate.leader == nil {
			count += bundleCost
		} else {
			count += bundleCost - leaderCost
		}
	}
	if !candidate.onLine && distanceFromPath(routes[owner], rect) < LabelClearance-1 {
		count += coverCost
	}
	return count
}

// Short of its limit, a spot's collisions are every term counted in full (past it, past it), on
// boards of overlapping tiles, bundles, free ends, and chips from a dot to wider than their
// segments, near the origin and far from it.
func TestLabelSpotsCountEveryTermShortOfTheLimit(t *testing.T) {
	boards := []Geometry{geometry(t, atlas(t), nil), negativeWidthBoard()}
	for seed := range uint64(2) {
		boards = append(boards, denseBoard(seed))
		for _, offset := range []float64{0, -2.5e5, 3e9} {
			boards = append(boards, tangledBoard(seed, offset))
		}
	}
	for n, g := range boards {
		in := labelInputsOf(g)
		segs := newLabelSegments(in.routes, in.obstacles, in.titles, in.frames)
		for owner, id := range in.ids {
			size, ok := g.LabelSizes[id]
			if !ok {
				continue
			}
			spots := labelCandidates(in.routes[owner], owner, size, segs, &labelScratch{})
			near := segs.near(spots)
			placed := []Rect{spots[0].rect, spots[len(spots)/2].rect, spots[len(spots)-1].rect}
			for _, spot := range spots {
				for _, a := range []struct {
					placed []Rect
					limit  int
				}{{nil, underCost}, {placed, coverCost + 1}, {placed, math.MaxInt}} {
					got := near.collisions(spot, owner, a.placed, a.limit)
					want := referenceCollisions(in.routes, in.obstacles, in.titles, spot, owner, a.placed)
					if min(got, a.limit) != min(want, a.limit) {
						t.Fatalf("board %d, %s at %+v (limit %d): %d collisions, %d counted in full", n, id, spot.rect, a.limit, got, want)
					}
				}
			}
		}
	}
}

// A segment apart from a rect neither crosses it nor comes within the gap of it as
// segmentIntersects and distanceFromPath measure, at every scale up to the largest float (where a
// segment's span or a rect's side overflows) and up against the margin; a NaN or infinite
// coordinate is never apart. pathWithin is distanceFromPath under the gap.
func TestSegmentsApartFromARectKeepClearOfIt(t *testing.T) {
	rng := rand.New(rand.NewPCG(11, 11))
	scales := []float64{1, 1e-4, 1e5, 1e12, 1e22, 1e300, 1e308, math.MaxFloat64}
	special := []float64{math.NaN(), math.Inf(1), math.Inf(-1)}
	coordinate := func(scale float64) float64 { return (2*rng.Float64() - 1) * scale }
	apartSeen := 0
	for range 300000 {
		scale := scales[rng.IntN(len(scales))]
		r := Rect{coordinate(scale), coordinate(scale), coordinate(scale), coordinate(scale)}
		gap := []float64{0, LabelClearance - 1}[rng.IntN(2)]
		sides := edgesOf(r)
		// Ends past one side of r: one by the gap and up to a few margins (give or take an ulp),
		// the other there too or anywhere farther.
		margin := 1e-6 + 1e-9*max(scale, sides.extent)
		past := func(edge, way float64) float64 {
			v := edge + way*(gap+margin*[]float64{0, 0.5, 1, 1 + 1e-7, 2, 1e3 * rng.Float64()}[rng.IntN(6)])
			toward := math.Inf(2*rng.IntN(2) - 1)
			for range rng.IntN(4) {
				v = math.Nextafter(v, toward)
			}
			return v
		}
		farther := func(edge, way float64) float64 {
			if rng.IntN(2) == 0 {
				return past(edge, way)
			}
			return edge + way*(gap+rng.Float64()*scale*[]float64{1e-12, 1e-6, 1, 1e6}[rng.IntN(4)])
		}
		var a, b Point
		switch rng.IntN(5) {
		case 0:
			a, b = Point{past(sides.x0, -1), coordinate(scale)}, Point{farther(sides.x0, -1), coordinate(scale)}
		case 1:
			a, b = Point{past(sides.x1, 1), coordinate(scale)}, Point{farther(sides.x1, 1), coordinate(scale)}
		case 2:
			a, b = Point{coordinate(scale), past(sides.y0, -1)}, Point{coordinate(scale), farther(sides.y0, -1)}
		case 3:
			a, b = Point{coordinate(scale), past(sides.y1, 1)}, Point{coordinate(scale), farther(sides.y1, 1)}
		default:
			a, b = Point{coordinate(scale), coordinate(scale)}, Point{coordinate(scale), coordinate(scale)}
		}
		if rng.IntN(2) == 0 {
			a, b = b, a
		}
		c := Point{coordinate(scale), coordinate(scale)}
		if rng.IntN(40) == 0 {
			v := special[rng.IntN(len(special))]
			switch rng.IntN(3) {
			case 0:
				a.X = v
			case 1:
				b.Y = v
			default:
				r.W = v
			}
			sides = edgesOf(r)
		}
		if segmentEdges(a, b).apart(sides, gap) {
			apartSeen++
			if segmentIntersects(a, b, r) {
				t.Fatalf("%v–%v apart from %+v by %v, but crosses it", a, b, r, gap)
			}
			if d := distanceFromPath([]Point{a, b}, r); d < gap {
				t.Fatalf("%v–%v apart from %+v by %v, but %v from it", a, b, r, gap, d)
			}
		}
		path := []Point{a, b, c}
		lines := []edges{segmentEdges(a, b), segmentEdges(b, c)}
		if got, want := pathWithin(path, lines, r, gap), distanceFromPath(path, r) < gap; got != want {
			t.Fatalf("%v within %v of %+v: %v, distanceFromPath says %v", path, gap, r, got, want)
		}
	}
	if apartSeen < 100000 {
		t.Fatalf("only %d segments apart", apartSeen)
	}
}

// A segment whose span overflows (finite ends, b - a infinite) is measured across that infinite
// span: segmentIntersects has it cross a rect off its end, and distanceFromPath 0. It is never
// apart, so a chip on a tile there, beside its route or led along it, counts as in full.
func TestSegmentsWhoseSpanOverflowsAreNeverApart(t *testing.T) {
	const gap = LabelClearance - 1
	for _, c := range []struct {
		a, b Point
		r    Rect
	}{
		{Point{-1e308, 0}, Point{1e308, 0}, Rect{1.25e308, -1, 1, 2}},
		{Point{0, -1e308}, Point{0, 1e308}, Rect{-1, 1.25e308, 2, 1}},
	} {
		path := []Point{c.a, c.b}
		if d := distanceFromPath(path, c.r); segmentEdges(c.a, c.b).apart(edgesOf(c.r), gap) {
			t.Errorf("%v–%v apart from %+v by %v, but %v from it", c.a, c.b, c.r, gap, d)
		}
		if got, want := pathWithin(path, []edges{segmentEdges(c.a, c.b)}, c.r, gap), distanceFromPath(path, c.r) < gap; got != want {
			t.Errorf("%v within %v of %+v: %v, distanceFromPath says %v", path, gap, c.r, got, want)
		}
		routes, obstacles := [][]Point{path}, []Rect{c.r}
		segs := newLabelSegments(routes, obstacles, nil, nil)
		for _, spot := range []labelCandidate{{rect: c.r}, {rect: c.r, leader: path}} {
			near := segs.near([]labelCandidate{spot})
			want := referenceCollisions(routes, obstacles, nil, spot, 0, nil)
			for _, limit := range []int{underCost, coverCost + 1, math.MaxInt} {
				if got := near.collisions(spot, 0, nil, limit); min(got, limit) != min(want, limit) {
					t.Errorf("%+v by %v (limit %d): %d collisions, %d counted in full", spot, path, limit, got, want)
				}
			}
		}
	}
}

// One labelScratch passed from label to label builds each label's spots as a fresh one does, and
// the leaders it cut for a label are still what they were, two points with no room to grow into
// their neighbours', after the labels that came after: across the chunks it moves on to, the
// slab it overwrites for the next label, and a label with more spots than any before it.
func TestLabelSpotsOnAScratchPassedAlongAreThoseOnAFreshOne(t *testing.T) {
	boards := []Geometry{geometry(t, atlas(t), nil), negativeWidthBoard()}
	for seed := range uint64(3) {
		boards = append(boards, denseBoard(seed))
	}
	mostFeet := 0
	for n, g := range boards {
		in := labelInputsOf(g)
		segs := newLabelSegments(in.routes, in.obstacles, in.titles, in.frames)
		var shared labelScratch
		type kept struct {
			leader []Point
			want   string
		}
		var held []kept
		for owner, id := range in.ids {
			size, ok := g.LabelSizes[id]
			if !ok {
				continue
			}
			want := labelCandidates(in.routes[owner], owner, size, segs, &labelScratch{})
			got := labelCandidates(in.routes[owner], owner, size, segs, &shared)
			if len(got) != len(want) {
				t.Fatalf("board %d, arrow %d: %d spots on a scratch passed along, %d on a fresh one", n, owner, len(got), len(want))
			}
			for k := range want {
				if g, w := fmt.Sprintf("%#v", got[k]), fmt.Sprintf("%#v", want[k]); g != w {
					t.Fatalf("board %d, arrow %d, spot %d: %s on a scratch passed along, %s on a fresh one", n, owner, k, g, w)
				}
				if l := got[k].leader; l != nil {
					if len(l) != 2 || cap(l) != 2 {
						t.Fatalf("board %d, arrow %d, spot %d: a leader of %d points with room for %d", n, owner, k, len(l), cap(l))
					}
					held = append(held, kept{l, fmt.Sprintf("%#v", l)})
				}
			}
		}
		for k, h := range held {
			if got := fmt.Sprintf("%#v", h.leader); got != h.want {
				t.Fatalf("board %d: leader %d of %d is %s, was %s when its label's spots were built", n, k, len(held), got, h.want)
			}
		}
		mostFeet = max(mostFeet, 2*len(held))
	}
	if mostFeet <= footChunk {
		t.Fatalf("no board's labels cut more than %d points of leaders: none takes a scratch past its first chunk", mostFeet)
	}
}

// A label left with no clear spot keeps only its own spots, not the slab an earlier, larger label
// grew: none keep nothing, a few are copied out (the slab stays for the next label), and most of
// the slab is kept as it is, with none of the earlier label's leaders left in its tail.
func TestBlockedLabelsKeepNoMoreThanTheirOwnSpots(t *testing.T) {
	const slab = 4096
	stale := []Point{{1, 2}, {3, 4}}
	filled := func(n int) ([]labelCandidate, weak.Pointer[labelCandidate]) {
		all := make([]labelCandidate, slab)
		for k := range all {
			all[k] = labelCandidate{rect: Rect{X: float64(k)}, leader: stale}
		}
		return all[:n], weak.Make(&all[0])
	}
	for _, n := range []int{0, 3, slab/2 - 1} {
		var scratch labelScratch
		var kept []labelCandidate
		var slabRef weak.Pointer[labelCandidate]
		func() {
			scratch.spots, slabRef = filled(n)
			want := append([]labelCandidate(nil), scratch.spots...)
			kept = keepSpots(scratch.spots, &scratch)
			if len(kept) != n || (n == 0) != (kept == nil) {
				t.Fatalf("%d spots kept as %d (nil: %v)", n, len(kept), kept == nil)
			}
			if cap(kept) >= slab {
				t.Fatalf("%d spots kept in room for %d, the slab of an earlier label", n, cap(kept))
			}
			for k := range want {
				if fmt.Sprintf("%#v", kept[k]) != fmt.Sprintf("%#v", want[k]) {
					t.Fatalf("spot %d of %d changed in the copy", k, n)
				}
			}
			if cap(scratch.spots) != slab {
				t.Fatalf("%d spots took the slab (room for %d) from the next label", n, cap(scratch.spots))
			}
		}()
		scratch = labelScratch{} // placeLabels returns: only what it kept is left
		runtime.GC()
		if slabRef.Value() != nil {
			t.Fatalf("%d spots kept hold the earlier label's slab of %d", n, slab)
		}
		runtime.KeepAlive(kept)
	}

	var scratch labelScratch
	all, _ := filled(slab/2 + 1)
	scratch.spots = all
	kept := keepSpots(all, &scratch)
	if len(kept) != slab/2+1 || cap(kept) != len(kept) {
		t.Fatalf("most of the slab kept as %d spots with room for %d", len(kept), cap(kept))
	}
	if scratch.spots != nil {
		t.Fatal("a slab given to a label was left to the next one too")
	}
	for k, spot := range all[len(kept):slab] {
		if spot.leader != nil || spot.rect != (Rect{}) {
			t.Fatalf("slot %d past the kept spots still holds an earlier label's spot", len(kept)+k)
		}
	}
}
