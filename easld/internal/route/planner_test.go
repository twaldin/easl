package route

import (
	"math"
	"math/rand/v2"
	"slices"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// signedZeroBoard: two `avoid` arrows end at x = +0 and x = -0: one grid line, which keeps the
// sign of whichever of them sorts first.
func signedZeroBoard() Geometry {
	var b board
	objects := map[string]model.Object{}
	var tiles []model.Object
	for _, f := range []model.Frame{{X: -198, Y: 84, W: 140, H: 45}, {X: -122, Y: 232, W: 73, H: 72}, {X: 155, Y: -33, W: 159, H: 51}, {X: -167, Y: -292, W: 72, H: 155}} {
		tile := b.tile(f.X, f.Y, f.W, f.H)
		tiles = append(tiles, tile)
		objects[tile.ID] = tile
	}
	for _, end := range []struct {
		from model.Object
		x, y float64
	}{{tiles[1], 0, 148}, {tiles[2], math.Copysign(0, -1), 37}} {
		arrow := b.arrow(end.from, end.from, "", "avoid")
		arrow.Props["to"] = map[string]any{"point": []any{end.x, end.y}}
		objects[arrow.ID] = arrow
	}
	return Geometry{Objects: objects}
}

// Routing a board again gives its routes to the bit: on signedZeroBoard the lines go in in the
// same order every time.
func TestRoutingAgainKeepsTheSignOfZero(t *testing.T) {
	g := signedZeroBoard()
	first := g.Routing(nil).Paths
	for range 64 {
		for id, path := range g.Routing(nil).Paths {
			want := first[id]
			if len(path) != len(want) {
				t.Fatalf("%s routed %v, then %v", id, want, path)
			}
			for i, p := range path {
				if math.Float64bits(p.X) != math.Float64bits(want[i].X) || math.Float64bits(p.Y) != math.Float64bits(want[i].Y) {
					t.Fatalf("%s routed %v, then %v", id, want, path)
				}
			}
		}
	}
}

// referenceRouteInTurn is routeInTurn as first written: pass 3 routes every arrow again.
func referenceRouteInTurn(g *grid, order []prepared, routeOne func(prepared) *found) map[int]*found {
	routes := map[int]*found{}
	for _, item := range order {
		f := routeOne(item)
		if f == nil {
			continue
		}
		g.use(f.nodes, 1)
		routes[item.index] = f
	}
	for _, item := range order {
		old, ok := routes[item.index]
		if !ok {
			continue
		}
		g.use(old.nodes, -1)
		f := routeOne(item)
		if f == nil {
			f = old
		}
		g.use(f.nodes, 1)
		routes[item.index] = f
	}
	return routes
}

// Passes 2 and 3 route every arrow as they do when pass 3 routes the last one again too: on
// grids cut up by tiles and groups, with arrows that share edges, take other ones on their second
// try or find no route, ports that cost nothing, something or everything, and edges whose counts
// wrap past 65535 and stop at 0.
func TestRoutingInTurnMatchesReroutingEveryArrow(t *testing.T) {
	var skipped, rerouted, lossy int
	for seed := range uint64(800) {
		rng := rand.New(rand.NewPCG(seed, 11))
		lines := func() []float64 {
			values := make([]float64, 3+rng.IntN(22))
			at := float64(rng.IntN(100) - 50)
			for i := range values {
				values[i] = at
				at += float64(10 * (1 + rng.IntN(4)))
			}
			return values
		}
		xs, ys := lines(), lines()
		nx, ny := len(xs), len(ys)
		pick := func(values []float64) float64 { return values[rng.IntN(len(values))] }
		span := func() Rect {
			x0, x1, y0, y1 := pick(xs), pick(xs), pick(ys), pick(ys)
			return Rect{min(x0, x1), min(y0, y1), math.Abs(x1 - x0), math.Abs(y1 - y0)}
		}
		var blocks []Rect
		for range rng.IntN(nx*ny/10 + 1) {
			blocks = append(blocks, span())
		}
		var regions []Region
		for range rng.IntN(3) {
			regions = append(regions, Region{Frame: span()})
		}
		ports := func() []port {
			out := make([]port, 1+rng.IntN(4))
			for i := range out {
				stub := Point{pick(xs), pick(ys)}
				heading := rng.IntN(4)
				back := [4]Point{{-10, 0}, {0, -10}, {10, 0}, {0, 10}}[heading]
				out[i] = port{point: Point{stub.X + back.X, stub.Y + back.Y}, stub: stub, heading: heading,
					cost: [4]float64{0, 0, 30, math.Inf(1)}[rng.IntN(4)]}
			}
			return out
		}
		whole := [4]int{0, nx - 1, 0, ny - 1}
		var order []prepared
		queries := map[int]gridQuery{}
		for k := range rng.IntN(8) {
			q := gridQuery{starts: ports(), goals: ports(), window: whole, congestion: true}
			if rng.IntN(2) == 0 {
				i0, j0 := rng.IntN(nx), rng.IntN(ny)
				q.window = [4]int{i0, i0 + rng.IntN(nx-i0), j0, j0 + rng.IntN(ny-j0)}
			}
			if len(blocks) > 0 && rng.IntN(3) == 0 {
				q.exempt = []Rect{blocks[rng.IntN(len(blocks))]}
			}
			if rng.IntN(4) == 0 {
				q.extra = []Rect{span()}
			}
			index := 3*k + rng.IntN(3)
			order = append(order, prepared{index: index})
			queries[index] = q
		}
		// One in three: a row of edges down, and a few others, that kept routes have nearly worn out.
		var worn []int
		if seed%3 == 0 {
			row := rng.IntN(ny) * nx
			for i := range nx {
				worn = append(worn, row+i)
			}
			for range 4 {
				worn = append(worn, rng.IntN(nx*ny))
			}
		}
		build := func() (*grid, func(prepared) *found) {
			g := newGrid(xs, ys, blocks, regions)
			for _, n := range worn {
				g.usedDown[n], g.usedRight[n] = math.MaxUint16, math.MaxUint16-1
			}
			return g, func(item prepared) *found {
				q := queries[item.index]
				if f := g.search(q); f != nil {
					return f
				}
				q.window = whole
				return g.search(q)
			}
		}
		g, routeOne := build()
		want, wantOne := build()
		calls, wantCalls := 0, 0
		got := routeInTurn(g, order, func(item prepared) *found { calls++; return routeOne(item) })
		routes := referenceRouteInTurn(want, order, func(item prepared) *found { wantCalls++; return wantOne(item) })
		if len(got) != len(routes) {
			t.Fatalf("seed %d: routed %d arrows, %d rerouting every one", seed, len(got), len(routes))
		}
		for index, f := range routes {
			h, ok := got[index]
			if !ok || !slices.Equal(h.nodes, f.nodes) || h.start != f.start || h.goal != f.goal ||
				math.Float64bits(h.cost) != math.Float64bits(f.cost) {
				t.Fatalf("seed %d: arrow %d routed %+v, %+v rerouting every one", seed, index, h, f)
			}
		}
		if !slices.Equal(g.usedRight, want.usedRight) || !slices.Equal(g.usedDown, want.usedDown) {
			t.Fatalf("seed %d: counts differ from rerouting every arrow", seed)
		}
		switch {
		case calls < wantCalls:
			skipped++
		case want.lossy:
			lossy++
		case len(routes) > 0:
			rerouted++
		}
		g.release()
		want.release()
	}
	if skipped == 0 || rerouted == 0 || lossy == 0 {
		t.Fatalf("skipped the last reroute %d times, rerouted it after others moved %d, on lossy counts %d", skipped, rerouted, lossy)
	}
}

// An arrow's own ends are never in its way, and the box of an end bound to something that is not an
// obstacle (a group, an unfilled shape) is a block only for that arrow: obstacles with no id are
// nobody's end, whatever an arrow bound to nothing names.
func TestPrepareExemptsObstaclesAnArrowPassesThrough(t *testing.T) {
	margin := func(r Rect) Rect { return r.InsetBy(-plannerMargin, -plannerMargin) }
	a, b := Rect{X: 0, Y: 0, W: 100, H: 60}, Rect{X: 300, Y: 0, W: 100, H: 60}
	unnamed, around := Rect{X: 150, Y: 10, W: 40, H: 40}, Rect{X: 140, Y: 0, W: 80, H: 80}
	obstacles := []Obstacle{{ID: "a", Rect: a}, {ID: "b", Rect: b}, {ID: "", Rect: unnamed}}
	cases := []struct {
		name          string
		c             Connector
		exempt, extra []Rect
	}{
		{"point ends in an unnamed obstacle", Connector{From: PointEnd(Point{160, 20}), To: PointEnd(Point{180, 40})}, []Rect{margin(unnamed)}, nil},
		{"tile ends are not exempt, and add no block", Connector{From: RectEnd(a), To: RectEnd(b), FromObject: "a", ToObject: "b"}, nil, nil},
		{"an end bound to a group blocks only here", Connector{From: RectEnd(a), To: RectEnd(around), FromObject: "a", ToObject: "g"}, []Rect{margin(unnamed)}, []Rect{margin(around)}},
		{"an end on nothing blocks too", Connector{From: RectEnd(around), To: PointEnd(Point{500, 500})}, []Rect{margin(unnamed)}, []Rect{margin(around)}},
	}
	for _, c := range cases {
		p := newPlanner(Router{Connectors: []Connector{c.c}, Obstacles: obstacles}, surroundings{})
		if exempt, extra := p.exempt(0), p.prepare(0, FlowRight).extra; !slices.Equal(exempt, c.exempt) || !slices.Equal(extra, c.extra) {
			t.Errorf("%s: exempt %v, extra %v; want %v, %v", c.name, exempt, extra, c.exempt, c.extra)
		}
	}
}
