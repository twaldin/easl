package board

import (
	"fmt"
	"math"
	"slices"
	"strconv"
	"strings"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// listedArrow is an arrow's routed line as a cursor read last listed it, and that read's number:
// routing moves an arrow around a tile that moved, and writes nothing to the arrow.
type listedArrow struct {
	path []route.Point
	read int
}

// cursorNumbers is the length of a cursor after its opening: two numbers of a fixed width.
const cursorNumbers = len(".00000000000000.00000000000000")

// cursor names what a board.get has listed: this opening, its revision and the cursor reads so
// far.
func (b *Board) cursor() string {
	return fmt.Sprintf("%s.%014x.%014x", b.opening, b.revision, b.reads)
}

// readCursor is the revision and the read cursor names, false for one of another opening or that names
// a revision or a read this one hasn't had (ListSince counts reads from 1). A cursor is opaque and
// names a random opening, so one that passes and wasn't given was made up by its reader, and misleads
// only that reader: easld keeps no list of those it gave, which would grow with every read.
func (b *Board) readCursor(cursor string) (revision, read int, ok bool) {
	numbers, ok := strings.CutPrefix(cursor, b.opening+".")
	if !ok || len(numbers) != cursorNumbers-1 || numbers[14] != '.' {
		return 0, 0, false
	}
	first, err := strconv.ParseInt(numbers[:14], 16, 64)
	second, err2 := strconv.ParseInt(numbers[15:], 16, 64)
	revision, read = int(first), int(second)
	return revision, read, err == nil && err2 == nil && revision <= b.revision && 1 <= read && read <= b.reads
}

// ListSince is what a reader that holds what cursor named lacks of listed and paths, every object
// of the board as the API reports it and its arrows' lines (ReportedPaths): the objects changed since, an arrow routed anew
// included, the ids of those removed since, and the cursor that names listed ("" for a board of a
// few objects). removed is nil, and changed all of listed, when cursor isn't one this opening gave
// ("" for a first read) or when as much has changed as the board holds: a reply is never longer
// than the whole board's.
func (b *Board) ListSince(cursor string, listed []model.Object, paths map[string][]route.Point) (changed []model.Object, removed []string, next string) {
	// The longest reply an API write leaves room for (boardGetLen) lists every id as `changed`. A
	// cursor's reply goes without, and must fit in their place, or a board at the limit couldn't be
	// read: one of so few objects is always listed whole.
	if b.idsLen < len(`"cursor":"","removed":[]`)+len(b.opening)+cursorNumbers {
		return listed, nil, ""
	}
	revision, read, known := b.readCursor(cursor)
	b.reads++
	for _, o := range listed {
		last, seen := b.listedArrows[o.ID]
		if o.Type == model.Arrow && (!seen || !samePath(last.path, paths[o.ID])) {
			last = listedArrow{paths[o.ID], b.reads}
			b.listedArrows[o.ID] = last
		}
		if known && (b.changedAt[o.ID] > revision || last.read > read) {
			changed = append(changed, o)
		}
	}
	next = b.cursor()
	if !known {
		return listed, nil, next
	}
	removed = []string{}
	for id, at := range b.removedAt {
		if _, back := b.objects[id]; at > revision && !back {
			removed = append(removed, id)
		}
	}
	if len(changed)+len(removed) > len(listed) {
		return listed, nil, next
	}
	slices.Sort(removed)
	return changed, removed, next
}

// samePath: the same points, bit for bit.
func samePath(a, b []route.Point) bool {
	return slices.EqualFunc(a, b, func(p, q route.Point) bool {
		return math.Float64bits(p.X) == math.Float64bits(q.X) && math.Float64bits(p.Y) == math.Float64bits(q.Y)
	})
}

// ListedRoutes is board.get's `routes`: the points of paths for each `avoid` arrow in listed that
// has some, by its id. Nil when the reply's line may not have room for them (boardGetLen).
func (b *Board) ListedRoutes(listed []model.Object, paths map[string][]route.Point) *swiftjson.Tape {
	room := math.MaxInt
	if b.MaxLine > 0 {
		room = b.MaxLine - b.boardGetLen() - len(`,"routes":{}`)
	}
	routes := &swiftjson.Tape{}
	w := routes.Writer()
	w.BeginObject()
	for _, o := range listed {
		path := paths[o.ID]
		if spec, ok := route.ParseArrow(o.Props); o.Type != model.Arrow || len(path) == 0 || !ok || spec.Route != route.Avoid {
			continue
		}
		if room -= stringLen(o.ID) + len(`:[],`) + len(path)*(2*widestNumber+len(`[,],`)); room < 0 {
			return nil
		}
		w.Key(o.ID)
		w.BeginArray()
		for _, p := range path {
			w.BeginArray()
			w.Number(p.X)
			w.Number(p.Y)
			w.EndArray()
		}
		w.EndArray()
	}
	w.EndObject()
	return routes
}
