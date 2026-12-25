package route

import (
	"fmt"
	"maps"
	"math"
	"math/rand/v2"
	"slices"
	"testing"
)

// crowdedBoards are boards whose labels are in each other's and everything's way, near the origin
// and far from it.
func crowdedBoards(seeds uint64) []Geometry {
	boards := []Geometry{negativeWidthBoard()}
	for seed := range seeds {
		boards = append(boards, denseBoard(seed), tangledBoard(seed, 0), tangledBoard(seed, -2.5e5))
	}
	return boards
}

// What comes to stand farther than labelReach from a label's route and spots changes none of its spots
// nor what they collide with: a tile, a group, or another arrow's line, beside its route or anywhere
// around it.
func TestNothingBeyondItsReachChangesALabelsSpots(t *testing.T) {
	farthest := map[string]float64{}
	changes := 0
	for n, g := range crowdedBoards(2) {
		in := labelInputsOf(g)
		rng := rand.New(rand.NewPCG(uint64(n), 7))
		for owner, id := range in.ids {
			size, ok := g.LabelSizes[id]
			if !ok {
				continue
			}
			// found is the label's spots with what each collides with, and their reach.
			found := func(routes [][]Point, obstacles, titles, frames []Rect) (string, edges) {
				segs := newLabelSegments(routes, obstacles, titles, frames)
				spots := labelCandidates(routes[owner], owner, size, segs, &labelScratch{})
				near := segs.near(spots)
				scores := make([]int, len(spots))
				for i, spot := range spots {
					scores[i] = near.collisions(spot, owner, nil, underCost)
				}
				return fmt.Sprint(spots, scores), reachOf(spots, routes[owner])
			}
			was, reach := found(in.routes, in.obstacles, in.titles, in.frames)
			for range 24 {
				// A rect off one side of the reach, mostly by a few points and by up to 60, anywhere along it.
				by := 60 * math.Pow(rng.Float64(), 4)
				w, h := rng.Float64()*400, rng.Float64()*400
				r := Rect{reach.x0 - w + rng.Float64()*(reach.x1-reach.x0+w), reach.y0 - h + rng.Float64()*(reach.y1-reach.y0+h), w, h}
				side := rng.IntN(4)
				switch side {
				case 0:
					r.X = reach.x0 - by - w
				case 1:
					r.X = reach.x1 + by
				case 2:
					r.Y = reach.y0 - by - h
				default:
					r.Y = reach.y1 + by
				}
				routes, obstacles, titles, frames := in.routes, in.obstacles, in.titles, in.frames
				kind := []string{"tile", "group", "line"}[rng.IntN(3)]
				switch kind {
				case "tile":
					obstacles = append(slices.Clone(obstacles), r)
				case "group":
					frames, titles = append(slices.Clone(frames), r), append(slices.Clone(titles), Region{Frame: r}.Title())
				case "line": // the rect's side toward the label, level with it
					a, b := Point{r.X, r.Y}, Point{r.X, r.Y + h}
					switch side {
					case 0:
						a.X, b.X = r.X+w, r.X+w
					case 2:
						a, b = Point{r.X, r.Y + h}, Point{r.X + w, r.Y + h}
					case 3:
						b = Point{r.X + w, r.Y}
					}
					routes = append(slices.Clone(routes), []Point{a, b})
				}
				if now, _ := found(routes, obstacles, titles, frames); now != was {
					changes++
					farthest[kind] = max(farthest[kind], by)
				}
			}
		}
	}
	if changes < 100 {
		t.Fatalf("only %d of the things put near a label changed its spots", changes)
	}
	for kind, by := range farthest {
		if by >= labelReach {
			t.Errorf("a %s %v points from a label's spots and route changed them; labelReach is %v", kind, by, labelReach)
		}
	}
}

// Labels placed on from the last placing are those placed with nothing kept: over random changes of
// what they are placed among, a tile, a group, an arrow's line or a caption at a time.
func TestLabelsPlacedOnFromTheLastAreThosePlacedAfresh(t *testing.T) {
	defer func(n int) { firstSpots = n }(firstSpots)
	stood, found := 0, 0
	boards := crowdedBoards(10)
	for _, n := range []int{0, 1, 2, 3, 4, 5, 6, 29} { // on 29, a label moves another to a spot past its first
		g := boards[n]
		firstSpots = []int{8, 1}[n%2]
		rng := rand.New(rand.NewPCG(uint64(n), 5))
		in := labelInputsOf(g)
		arrows, routes := map[string]Connector{}, map[string][]Point{}
		for i, id := range in.ids {
			arrows[id], routes[id] = Connector{ID: id}, in.routes[i]
			if size, ok := g.LabelSizes[id]; ok {
				arrows[id] = Connector{ID: id, Label: &size}
			}
		}
		var last *labelField
		for step := range 60 {
			var connectors []Connector
			var lines [][]Point
			for _, id := range sortedKeys(routes) {
				connectors, lines = append(connectors, arrows[id]), append(lines, routes[id])
			}
			var titles []Rect
			for _, f := range in.frames {
				titles = append(titles, Region{Frame: f}.Title())
			}
			before := last
			var labels map[string]Label
			labels, last = placeLabels(connectors, lines, in.obstacles, titles, in.frames, last)
			afresh, _ := placeLabels(connectors, lines, in.obstacles, titles, in.frames, nil)
			if got, want := fmt.Sprintf("%#v", labels), fmt.Sprintf("%#v", afresh); got != want {
				t.Fatalf("board %d, step %d: labels %v, placed afresh %v", n, step, got, want)
			}
			for id, spots := range last.spots {
				if before.spotsOf(id) == spots {
					stood++
				} else {
					found++
				}
			}

			// What placeLabels was given is kept: change copies.
			in.obstacles, in.frames, routes = slices.Clone(in.obstacles), slices.Clone(in.frames), maps.Clone(routes)
			by := []float64{1, 10, 40, 300}[rng.IntN(4)]
			dx, dy := (2*rng.Float64()-1)*by, (2*rng.Float64()-1)*by
			id := in.ids[rng.IntN(len(in.ids))]
			switch k := rng.IntN(12); {
			case k < 4 && len(in.obstacles) > 0:
				r := &in.obstacles[rng.IntN(len(in.obstacles))]
				r.X, r.Y = r.X+dx, r.Y+dy
			case k == 4 && len(in.obstacles) > 0:
				i := rng.IntN(len(in.obstacles))
				in.obstacles = append(slices.Delete(in.obstacles, i, i+1), Rect{dx, dy, 30, 30})
			case k < 7 && len(in.frames) > 0:
				f := &in.frames[rng.IntN(len(in.frames))]
				f.X, f.Y = f.X+dx, f.Y+dy
			case k == 7:
				size := Size{W: 20 + rng.Float64()*200, H: 20}
				arrows[id] = Connector{ID: id, Label: &size}
			case k == 8 && routes[id] != nil && len(routes) > 1:
				delete(routes, id)
			case routes[id] == nil:
				routes[id] = in.routes[slices.Index(in.ids, id)]
			default:
				line := slices.Clone(routes[id])
				for i := range line {
					line[i].X, line[i].Y = line[i].X+dx, line[i].Y+dy
				}
				routes[id] = line
			}
		}
	}
	if stood < found {
		t.Fatalf("%d labels' spots stood, %d were found again", stood, found)
	}
}
