package route

import (
	"math"
	"math/rand/v2"
	"testing"
)

// coverRef is cover as it was written before it hoisted the rect's bounds and what its window
// implies: every cell asks the long form of each edge.
func (g *grid) coverRef(rect Rect) {
	i0 := g.lower(g.xs, rect.MinX())
	i1 := g.upper(g.xs, rect.MaxX()) - 1
	j0 := g.lower(g.ys, rect.MinY())
	j1 := g.upper(g.ys, rect.MaxY()) - 1
	if i0 > i1 || j0 > j1 {
		return
	}
	hug := float32(hugCost)
	for j := j0; j <= j1; j++ {
		edgeY := math.Abs(g.ys[j]-rect.MinY()) < gridEpsilon || math.Abs(g.ys[j]-rect.MaxY()) < gridEpsilon
		for i := i0; i <= i1; i++ {
			n := j*g.nx + i
			if gridInside(rect, g.xs[i], g.ys[j]) {
				g.node[n]++
			}
			if i < i1 {
				if spansRight(rect, g.xs[i], g.xs[i+1], g.ys[j]) {
					g.right[n]++
				} else if edgeY {
					g.rightFactor[n] += hug
					g.rightHugs[n]++
				}
			}
			if j < j1 {
				edgeX := math.Abs(g.xs[i]-rect.MinX()) < gridEpsilon || math.Abs(g.xs[i]-rect.MaxX()) < gridEpsilon
				if spansDown(rect, g.ys[j], g.ys[j+1], g.xs[i]) {
					g.down[n]++
				} else if edgeX {
					g.downFactor[n] += hug
					g.downHugs[n]++
				}
			}
		}
	}
}

// softenRef is soften as it was written before it hoisted the frame's bounds out of its loops.
func (g *grid) softenRef(region Region) {
	frame := region.Frame
	title := region.Title()
	border := float32(borderCost)
	titled := float32(titleCost)
	i0 := g.lower(g.xs, frame.MinX()-borderBand)
	i1 := g.upper(g.xs, frame.MaxX()+borderBand) - 1
	j0 := g.lower(g.ys, frame.MinY()-borderBand)
	j1 := g.upper(g.ys, frame.MaxY()+borderBand) - 1
	if i0 > i1 || j0 > j1 {
		return
	}
	for j := j0; j <= j1; j++ {
		y := g.ys[j]
		for i := i0; i <= i1; i++ {
			x := g.xs[i]
			n := j*g.nx + i
			if i+1 < g.nx && g.xs[i+1] > frame.MinX() && x < frame.MaxX() {
				if math.Abs(y-frame.MinY()) < borderBand || math.Abs(y-frame.MaxY()) < borderBand || math.Abs(y-title.MaxY()) < borderBand {
					g.rightFactor[n] += border
				}
				if y > title.MinY() && y < title.MaxY() {
					g.rightFactor[n] += titled
				}
			}
			if j+1 < g.ny && g.ys[j+1] > frame.MinY() && y < frame.MaxY() {
				if math.Abs(x-frame.MinX()) < borderBand || math.Abs(x-frame.MaxX()) < borderBand {
					g.downFactor[n] += border
				}
			}
		}
	}
}

// sameTables: every table of a and b, every float to the bit.
func sameTables(a, b *tables) bool {
	for k := range a.node {
		if a.node[k] != b.node[k] || a.right[k] != b.right[k] || a.down[k] != b.down[k] ||
			a.rightHugs[k] != b.rightHugs[k] || a.downHugs[k] != b.downHugs[k] ||
			math.Float32bits(a.rightFactor[k]) != math.Float32bits(b.rightFactor[k]) ||
			math.Float32bits(a.downFactor[k]) != math.Float32bits(b.downFactor[k]) {
			return false
		}
	}
	return true
}

// Painting rects and group frames on a grid, whatever their shape (flipped, empty, hanging off
// the grid, edges on its lines or a hair off them, lines a hair apart) and however many overlap,
// leaves every table as the long-form painting does, to the bit.
func TestCoverAndSoftenPaintAsTheLongForms(t *testing.T) {
	for seed := uint64(1); seed <= 3000; seed++ {
		rng := rand.New(rand.NewPCG(seed, 77))
		coord := func() float64 { return float64(rng.IntN(60)) * 10 }
		var xs, ys []float64
		for range 4 + rng.IntN(30) {
			xs = append(xs, coord()+[]float64{0, 0, 0.004, -0.004, 0.02}[rng.IntN(5)])
		}
		for range 4 + rng.IntN(30) {
			ys = append(ys, coord()+[]float64{0, 0, 0.004, -0.004, 0.02}[rng.IntN(5)])
		}
		// A rect whose edges are on grid lines, a hair off them, or anywhere, wider or taller than
		// the grid or not, flipped on some seeds.
		edge := func(lines []float64) float64 {
			v := lines[rng.IntN(len(lines))]
			switch rng.IntN(8) {
			case 0:
				v += gridEpsilon * 0.5
			case 1:
				v -= gridEpsilon * 1.5
			case 2:
				v = coord() + 3
			case 3:
				v += gridEpsilon
			case 4:
				v -= gridEpsilon
			}
			return v
		}
		rect := func() Rect {
			r := Rect{X: edge(xs), Y: edge(ys)}
			r.W, r.H = edge(xs)-r.X, edge(ys)-r.Y
			if rng.IntN(8) == 0 {
				r.W = 0
			}
			return r
		}
		a := newGrid(xs, ys, nil, nil)
		b := newGrid(xs, ys, nil, nil)
		if a == nil || b == nil {
			t.Fatalf("seed %d: no grid", seed)
		}
		for range 1 + rng.IntN(12) {
			r := rect()
			a.cover(r)
			b.coverRef(r)
		}
		for range rng.IntN(4) {
			region := Region{Frame: rect()}
			a.soften(region)
			b.softenRef(region)
		}
		if !sameTables(&a.tables, &b.tables) {
			t.Fatalf("seed %d: tables differ from the long forms' on a %d×%d grid", seed, a.nx, a.ny)
		}
		a.release()
		b.release()
	}
}

// A rect with a NaN or infinite bound, or flipped, has no span an edge could run inside: it
// blocks what the long form blocks (never an edge it cannot span).
func TestCoverPaintsNonFiniteRectsAsTheLongForm(t *testing.T) {
	inf, nan := math.Inf(1), math.NaN()
	rects := []Rect{
		{X: inf, W: -inf, Y: 0, H: 16},
		{X: 0, W: 16, Y: inf, H: -inf},
		{X: -inf, W: inf, Y: 0, H: 16},
		{X: 0, W: 16, Y: -inf, H: inf},
		{X: nan, W: 16, Y: 0, H: 16},
		{X: 0, W: nan, Y: 0, H: 16},
		{X: 0, W: 16, Y: nan, H: 16},
		{X: 0, W: 16, Y: 0, H: nan},
		{X: 16, W: -16, Y: 0, H: 16},
		{X: 0, W: 16, Y: 16, H: -16},
		{X: inf, W: -inf, Y: inf, H: -inf},
	}
	for _, r := range rects {
		a := newGrid([]float64{0, 16}, []float64{8}, nil, nil)
		b := newGrid([]float64{0, 16}, []float64{8}, nil, nil)
		a.cover(r)
		b.coverRef(r)
		if !sameTables(&a.tables, &b.tables) {
			t.Errorf("%+v: right %v down %v, the long form's right %v down %v", r, a.right, a.down, b.right, b.down)
		}
		a.release()
		b.release()
		a = newGrid([]float64{8}, []float64{0, 16}, nil, nil)
		b = newGrid([]float64{8}, []float64{0, 16}, nil, nil)
		a.cover(r)
		b.coverRef(r)
		if !sameTables(&a.tables, &b.tables) {
			t.Errorf("%+v transposed: right %v down %v, the long form's right %v down %v", r, a.right, a.down, b.right, b.down)
		}
		a.release()
		b.release()
	}
}
