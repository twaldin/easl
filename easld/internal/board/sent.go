package board

import (
	"context"
	"fmt"
	"maps"
	"math"
	"slices"
	"strconv"
	"time"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/mention"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/question"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// Summarized is an object as board.get (and object.find's lists) report it: heavy props trimmed
// (listedProp).
func Summarized(o model.Object) model.Object {
	if !trimmed(o) {
		return o
	}
	c := o
	c.Props = make(map[string]any, len(o.Props))
	for k := range o.Props {
		if v, listed := listedProp(o, k); listed {
			c.Props[k] = v
		}
	}
	return c
}

// trimmed is whether board.get lists o other than as it is: an HTML page's html and state, a long
// note's markdown, a code tile's history.
func trimmed(o model.Object) bool {
	switch o.Type {
	case model.HTML:
		return true
	case model.Note:
		md, ok := o.Props["markdown"].(string)
		if !ok {
			return false
		}
		_, long := runesCut(md, 400)
		return long
	case model.Code:
		_, ok := o.Props["history"].([]any)
		return ok
	}
	return false
}

// trims is whether board.get may list objects of type t other than as they are (trimmed).
func trims(t model.ObjectType) bool { return t == model.HTML || t == model.Note || t == model.Code }

// listedProp is o's prop k as board.get lists it, and whether it lists it: an HTML page's html
// as its summary and not its state, a note's markdown cut to its first 400 characters, a code
// tile's history as its count; anything else as it is.
func listedProp(o model.Object, k string) (any, bool) {
	v, ok := o.Props[k]
	if !ok {
		return nil, false
	}
	switch o.Type {
	case model.HTML:
		if k == "state" {
			return nil, false
		}
		if html, isString := v.(string); k == "html" && isString {
			return htmlSummary(html, o.Props["state"]), true
		}
	case model.Note:
		if md, isString := v.(string); k == "markdown" && isString {
			if cut, long := runesCut(md, 400); long {
				return string([]rune(md[:cut])) + "…", true
			}
		}
	case model.Code:
		if hist, isList := v.([]any); k == "history" && isList {
			return "(" + strconv.Itoa(len(hist)) + " locations, use object.get)", true
		}
	}
	return v, true
}

// listedCount is how many props board.get lists of o: all but an HTML page's state.
func listedCount(o model.Object) int {
	if _, state := o.Props["state"]; state && o.Type == model.HTML {
		return len(o.Props) - 1
	}
	return len(o.Props)
}

// htmlSummary is what board.get lists of a page's html: its length and its state's.
func htmlSummary(html string, rawState any) string {
	summary := "(" + strconv.Itoa(len(html)) + " bytes"
	if state, ok := rawState.(map[string]any); ok {
		summary += ", state " + strconv.Itoa(len(state)) + " keys"
		if submitted, ok := state["submitted"].(map[string]any); ok {
			if id, ok := submitted["id"].(string); ok {
				summary += ", submission " + id
				if state["applied"] != id {
					summary += " pending"
				}
			}
		}
	}
	return summary + ", use object.get)"
}

// runesCut is where the first n runes of s end, and whether more follow: a long note is read no
// further than its summary.
func runesCut(s string, n int) (int, bool) {
	for i := range s {
		if n == 0 {
			return i, true
		}
		n--
	}
	return len(s), false
}

// ReplyIDLimit is the most JSON a request's id takes that a write leaves room for in the reply
// to a board.get or object.get: what a write leaves is measured as those reply lines, each
// answering a request whose id is this long.
const ReplyIDLimit = 128

// replyFrame is what a reply line holds around its id and result: `{"id":`, `,"ok":true,"result":`
// and `}`, and its newline.
const replyFrame = len(`{"id":`) + len(`,"ok":true,"result":`) + len(`}`) + 1

// objectGetFrame is what object.get's reply line holds besides the request's id, the object and
// what object.get adds to it (extraOf): `{"object":` and `}` around the object.
const objectGetFrame = replyFrame + len(`{"object":`) + len(`}`)

// widestNumber is the most bytes easld writes a number in (swiftjson.AppendNumber): a sign, 17
// digits and a point, then `e`, the exponent's sign and three digits.
const widestNumber = 24

// numberLen is the JSON of number v, as easld writes it.
func numberLen(v float64) int {
	var scratch [32]byte
	return len(swiftjson.AppendNumber(scratch[:0], v))
}

// frameLen is the JSON of frame f's numbers.
func frameLen(f model.Frame) int {
	return numberLen(f.X) + numberLen(f.Y) + numberLen(f.W) + numberLen(f.H)
}

// routedSlack is how much wider than o itself board.get and object.get may write it: an arrow's
// frame is the bounds of its routed line, which only routing finds, so its numbers are counted as
// wide as numbers get, until a line counted so is past the limit (boardGetExact, objectGetExact).
func routedSlack(o model.Object) int {
	if o.Type != model.Arrow {
		return 0
	}
	return 4*widestNumber - frameLen(o.Frame)
}

// laterSlack is how much longer than o reads now board.get and object.get may come to write it
// with no write asked of it, as easld changes it itself: a terminal saved working or blocked is
// marked restored as its board opens again (restoredSlack), an open ask expires and a closed one is
// archived (settlingSlack); and as easld writes it as it changes what o depends on, deleting an
// object past its expires (vanishes) or settling an ask: a group refits around its members
// (refitSlack), an arrow lets go of an end (detachSlack), a terminal stops following its follow
// tile (unfollowSlack). A write measures o with it, so that what o comes to fits the line it was
// let into; a change to what o depends on measures o again (unlistDependents).
func (b *Board) laterSlack(o model.Object) int {
	switch o.Type {
	case model.Terminal:
		return restoredSlack(o) + b.unfollowSlack(o)
	case model.Question:
		return settlingSlack(o)
	case model.Group:
		return b.refitSlack(o)
	case model.Arrow:
		return b.detachSlack(o)
	}
	return 0
}

// restoredSlack is how much longer terminal o's lifecycle reads once a board that opens again
// marks it (MarkRestored).
func restoredSlack(o model.Object) int {
	lc, ok := o.Props["lifecycle"].(map[string]any)
	if !ok {
		return 0
	}
	g := grower{m: lc}
	restoredMarks(lc, o.UpdatedAt, g.set)
	return g.n
}

// settles is what easld itself may yet write of ask o with no write asked of it: expiring it,
// open past its expiresAt, and archiving it, closed past its archive delay (ExpireQuestions,
// ArchiveQuestions).
func settles(o model.Object) (expiring, archiving bool) {
	spec := question.Read(o.Props)
	expiring = spec.Status == question.Open && spec.ExpiresAt != nil
	archiving = !spec.Archived && !spec.Keep && (expiring || spec.Status != question.Open)
	return expiring, archiving
}

// settlings is how many writes easld itself may yet make of o with no write asked of it
// (settles): 0 for anything but an ask.
func settlings(o model.Object) int {
	if o.Type != model.Question {
		return 0
	}
	n := 0
	if expiring, archiving := settles(o); expiring && archiving {
		n = 2
	} else if expiring || archiving {
		n = 1
	}
	return n
}

// settlingSlack is how much longer ask o reads once easld expires it, open past its expiresAt,
// and archives it, closed past its archive delay (ExpireQuestions, ArchiveQuestions): its status
// expired and its frame shrunk to the closed tile's, `archived`, and each write's stamp
// (stampSlack).
func settlingSlack(o model.Object) int {
	expiring, archiving := settles(o)
	if !expiring && !archiving {
		return 0
	}
	g := grower{m: o.Props}
	writes := 0
	if expiring {
		writes++
		g.set("status", string(question.Expired))
		expired := maps.Clone(o.Props)
		expired["status"] = string(question.Expired)
		if f := closedFrame(o, expired); f != nil {
			g.n += max(0, numberLen(f.H)-numberLen(o.Frame.H))
		}
	}
	if archiving {
		writes++
		g.set("archived", true)
	}
	return g.n + stampSlack(o, writes)
}

// stampSlack is how much longer o reads once easld itself has written it `writes` times: each
// write stamps it, credits the user, and moves its rev and the board's revision on by one, a digit
// more each, at most.
func stampSlack(o model.Object, writes int) int {
	n := max(0, widestNumber-numberLen(model.APITime(o.UpdatedAt))) + 2*writes
	if o.UpdatedBy == nil {
		n += len(`,"updatedBy":{"kind":"user"}`)
	}
	return n
}

// vanishes is whether easld deletes o with no write asked of it (ExpireObjects): past its
// expires, or as the follow tile of a terminal that is (FollowTiles).
func (b *Board) vanishes(o model.Object) bool {
	if o.Expires != nil {
		return true
	}
	if len(b.expiring) == 0 || o.Type != model.Code {
		return false
	}
	of, _ := o.Props["followOf"].(string)
	return b.expiring[of] && b.objects[of].Type == model.Terminal
}

// members calls f with each object id group g lists (route.ParseGroup's members), without
// gathering them.
func members(g model.Object, f func(id string)) {
	items, _ := g.Props["members"].([]any)
	for _, item := range items {
		if id, ok := item.(string); ok {
			f(id)
		}
	}
}

// refitSlack is how much longer group g reads once easld refits it (refitGroups) around members
// it deletes, expires or archives with no write asked of it, however deep (memberSettlings): its
// frame's numbers as wide as numbers get, and each refit's stamp (stampSlack).
func (b *Board) refitSlack(g model.Object) int {
	if b.moving == 0 {
		return 0
	}
	writes := b.memberSettlings(g)
	if writes == 0 {
		return 0
	}
	return 4*widestNumber - frameLen(g.Frame) + stampSlack(g, writes)
}

// A larger route count already exceeds the wire budget (32 MiB), even on 386.
const maxGroupSettlings = 1 << 29

// memberSettlings counts each route to a member that can move or hide by itself. A
// subtree that never hits an ancestor contributes the same count on every route.
func (b *Board) memberSettlings(g model.Object) int {
	type tally struct {
		writes        int
		active, exact bool
	}
	seen := map[string]tally{}
	// Counting simple paths through a cycle is not a DAG walk. When repeated
	// traversal exceeds this budget, reserve more than can fit rather than undercount.
	rewalk := 4096
	var walk func(model.Object) (int, bool)
	walk = func(group model.Object) (int, bool) {
		prior, known := seen[group.ID]
		if prior.exact {
			return prior.writes, true
		}
		items, _ := group.Props["members"].([]any)
		if known {
			rewalk -= len(items) + 1
			if rewalk < 0 {
				return maxGroupSettlings, false
			}
		}
		seen[group.ID] = tally{active: true}
		n, exact := 0, true
		for _, item := range items {
			id, ok := item.(string)
			if !ok || id == group.ID {
				continue
			}
			m, ok := b.objects[id]
			if !ok || m.Type == model.Arrow {
				continue
			}
			if seen[id].active {
				exact = false
				continue
			}
			if b.vanishes(m) {
				n++
			}
			switch m.Type {
			case model.Question:
				n += settlings(m)
			case model.Group:
				writes, reusable := walk(m)
				n += writes
				exact = exact && reusable
			}
			if n >= maxGroupSettlings {
				n, exact = maxGroupSettlings, false
				break
			}
		}
		seen[group.ID] = tally{writes: n, exact: exact}
		return n, exact
	}
	n, _ := walk(g)
	return n
}

// widestPoint is the JSON of an arrow's end bound to a point (route.Binding.JSON), its numbers as
// wide as numbers get.
const widestPoint = len(`{"point":[,]}`) + 2*widestNumber

// detachSlack is how much longer arrow a reads once easld detaches it (detachArrows) from what it
// deletes with no write asked of it (vanishes): both ends written again as they parse, one bound
// to what went a point, and each write's stamp (stampSlack).
func (b *Board) detachSlack(a model.Object) int {
	if len(b.expiring) == 0 {
		return 0
	}
	spec, ok := route.ParseArrow(a.Props)
	if !ok {
		return 0
	}
	from, to := b.vanishing(spec.From.Object), b.vanishing(spec.To.Object)
	writes := 0
	if from {
		writes++
	}
	if to && spec.To.Object != spec.From.Object {
		writes++
	}
	if writes == 0 {
		return 0
	}
	n := stampSlack(a, writes)
	for _, end := range [...]struct {
		key      string
		binding  route.Binding
		detached bool
	}{{"from", spec.From, from}, {"to", spec.To, to}} {
		most := valueLen(end.binding.JSON())
		if end.detached {
			most = max(most, widestPoint)
		}
		n += max(0, most-valueLen(a.Props[end.key]))
	}
	return n
}

// vanishing is whether id names an object easld deletes with no write asked of it (vanishes).
func (b *Board) vanishing(id string) bool {
	o, ok := b.objects[id]
	return ok && id != "" && b.vanishes(o)
}

// unfollowSlack is how much longer terminal t reads once easld deletes a follow tile of it with no
// write asked of it (vanishes) and so stops it following (delete): `follow` false, and the write's
// stamp (stampSlack).
func (b *Board) unfollowSlack(t model.Object) int {
	if len(b.expiring) == 0 || t.Props["follow"] == false {
		return 0
	}
	for id := range b.expiring {
		if f := b.objects[id]; f.Type == model.Code && f.Props["followOf"] == t.ID {
			g := grower{m: t.Props}
			g.set("follow", false)
			return g.n + stampSlack(t, 1)
		}
	}
	return 0
}

// reshapes is whether an object's change from was to now (nil: none) may change what other
// objects may come to with no write asked of them (laterSlack), or the receipts its composer
// prompts may return (partialReturns): one past whose expires easld deletes it coming or going,
// or now so or no longer, a follow tile, which goes with its terminal, coming, going or following
// another terminal, an ask settling otherwise (settlings), a group's members.
func reshapes(was, now *model.Object) bool {
	switch {
	case was == nil:
		return shapesOthers(*now)
	case now == nil:
		return shapesOthers(*was)
	case (was.Expires == nil) != (now.Expires == nil):
		return true
	case now.Type == model.Code:
		return followed(*was) != followed(*now)
	case now.Type == model.Question:
		return settlings(*was) != settlings(*now)
	case now.Type == model.Group:
		return !model.Equal(was.Props["members"], now.Props["members"])
	}
	return false
}

// shapesOthers is whether o coming or going may change what other objects may come to with no
// write asked of them (reshapes).
func shapesOthers(o model.Object) bool {
	return moves(o) || o.Type == model.Group || o.Type == model.Code && followed(o) != ""
}

// followed is the terminal o follows (props.followOf), "" for none.
func followed(o model.Object) string {
	of, _ := o.Props["followOf"].(string)
	return of
}

// moves is whether easld may yet delete, expire or archive o with no write asked of it, moving or
// hiding it (moving).
func moves(o model.Object) bool { return o.Expires != nil || settlings(o) > 0 }

// unlistDependents forgets what the objects whose laterSlack o's change may change were measured
// at (reshapes), so that they are measured again: the groups listing it, however deep, the
// arrows bound to it and, a follow tile, its terminal, and the one it followed before (was, nil
// for none); a terminal's follow tiles', which go with it, too. Before anything is measured (a
// board loading) there is nothing to forget.
func (b *Board) unlistDependents(o model.Object, was *model.Object) {
	if len(b.sized) == 0 {
		return
	}
	if of := followed(o); of != "" {
		b.unlist(of, false)
	}
	if was != nil {
		if of := followed(*was); of != "" && of != followed(o) {
			b.unlist(of, false)
		}
	}
	seen := map[string]bool{o.ID: true}
	for queue := []string{o.ID}; len(queue) > 0; {
		x := queue[len(queue)-1]
		queue = queue[:len(queue)-1]
		for id, d := range b.objects {
			if seen[id] {
				continue
			}
			switch d.Type {
			case model.Group:
				listed := false
				members(d, func(m string) { listed = listed || m == x })
				if listed {
					seen[id] = true
					b.unlist(id, false)
					queue = append(queue, id)
				}
			case model.Arrow:
				if boundTo(d, x) {
					b.unlist(id, false)
				}
			case model.Code:
				if x == o.ID && o.Type == model.Terminal && d.Props["followOf"] == x {
					seen[id] = true
					queue = append(queue, id)
				}
			}
		}
	}
}

// boundTo is whether arrow a has an end bound to object id.
func boundTo(a model.Object, id string) bool {
	for _, k := range [...]string{"from", "to"} {
		if end, ok := a.Props[k].(map[string]any); ok && end["object"] == id {
			return true
		}
	}
	return false
}

// grower counts how much longer the JSON of m reads as each key set is given a value (set): a key
// it adds to the byte, its comma too, and one it replaces by what its value grows, if it does.
type grower struct {
	m     map[string]any
	n     int
	added bool
}

func (g *grower) set(k string, v any) {
	was, has := g.m[k]
	if has {
		g.n += max(0, valueLen(v)-valueLen(was))
		return
	}
	if len(g.m) > 0 || g.added {
		g.n++
	}
	g.n += entryLen(k, v)
	g.added = true
}

// jsonLen is the length of the JSON write writes, as easld sends it; 0 for JSON easld can't
// write (a NaN), which nothing it sends then carries.
func jsonLen(write func(*swiftjson.Writer)) int {
	n, err := swiftjson.CompactLen(write)
	if err != nil {
		return 0
	}
	return n
}

// valueLen is the JSON of v, generic JSON, as easld writes it, counted without being written:
// `/` escaped, and every other byte as swiftjson writes it.
func valueLen(v any) int {
	switch x := v.(type) {
	case nil:
		return len("null")
	case bool:
		if x {
			return len("true")
		}
		return len("false")
	case string:
		return stringLen(x)
	case float64:
		var scratch [32]byte
		return len(swiftjson.AppendNumber(scratch[:0], x))
	case []string:
		n := 2 + commas(len(x))
		for _, e := range x {
			n += stringLen(e)
		}
		return n
	case []any:
		n := 2 + commas(len(x))
		for _, e := range x {
			n += valueLen(e)
		}
		return n
	case map[string]any:
		n := 2 + commas(len(x))
		for k, e := range x {
			n += entryLen(k, e)
		}
		return n
	}
	return jsonLen(func(w *swiftjson.Writer) { w.Any(v) })
}

// stringLen is the JSON of string s, its quotes included, as valueLen counts it.
func stringLen(s string) int { return 2 + swiftjson.EscapedLen(s, true, math.MaxInt) }

// entryLen is the JSON of key k with value v in an object, the key's quotes and colon included.
func entryLen(k string, v any) int {
	return 3 + swiftjson.EscapedLen(k, true, math.MaxInt) + valueLen(v)
}

// commas is how many commas come between n values.
func commas(n int) int { return max(0, n-1) }

// envelopeLen is the JSON of o with its props empty: `"props":{}`.
func envelopeLen(o model.Object) int {
	o.Props = nil
	return jsonLen(o.WriteAPI)
}

// jsonSizes is what an object was measured at: sent, the JSON easld sends of it (object.get's
// `object`, as it is stored); listed, the JSON board.get lists it as, at most (routedSlack,
// laterSlack); later, how much longer than it is it may come to read with no write asked of it
// (laterSlack), which listed holds and object.get adds; extra, what object.get adds beside it
// (extraOf), -1 until it is measured; and files, whether that is read from files, which change
// with no write to the object, so it is read again each time it is asked.
type jsonSizes struct {
	sent, listed, later, extra int
	files                      bool
}

// measured is what o measures at, every prop of it counted.
func (b *Board) measured(o model.Object) jsonSizes {
	env := envelopeLen(o) - len("{}")
	m := jsonSizes{sent: env + valueLen(o.Props), extra: -1}
	m.listed = m.sent
	if trimmed(o) {
		n := 2 + commas(listedCount(o))
		for k := range o.Props {
			if v, listed := listedProp(o, k); listed {
				n += entryLen(k, v)
			}
		}
		m.listed = env + n
	}
	m.later = b.laterSlack(o)
	m.listed += routedSlack(o) + m.later
	if !extras(o.Type) {
		m.extra = 0
	}
	return m
}

// extras is whether object.get adds anything to objects of type t: a note's fences, a code tile's
// rangeStatus.
func extras(t model.ObjectType) bool { return t == model.Note || t == model.Code }

// fenceProps are the props of a note its object.get fences are read from.
var fenceProps = map[string]bool{"markdown": true, "ref": true, "refSha": true, "root": true}

// remeasured is what o measures at, from what was, the object before a write, measured at (prev):
// only the props the write gave (patch) and also, which it may have set itself, are measured,
// with its envelope, and nothing it left as it was, however large.
func (b *Board) remeasured(prev jsonSizes, was, o model.Object, patch map[string]any, also ...string) jsonSizes {
	env := envelopeLen(o) - envelopeLen(was)
	later := b.laterSlack(o)
	m := jsonSizes{sent: prev.sent + env, listed: prev.listed + env + routedSlack(o) - routedSlack(was) + later - prev.later, later: later, extra: prev.extra, files: prev.files}
	m.sent += commas(len(o.Props)) - commas(len(was.Props))
	trimming := trims(o.Type)
	if trimming {
		m.listed += commas(listedCount(o)) - commas(listedCount(was))
	} else {
		m.listed += commas(len(o.Props)) - commas(len(was.Props))
	}
	html := false
	each := func(k string) {
		d := propLen(o, k) - propLen(was, k)
		m.sent += d
		if !trimming {
			m.listed += d
		} else if o.Type == model.HTML && (k == "html" || k == "state") {
			html = true
		} else {
			m.listed += listedLen(o, k) - listedLen(was, k)
		}
		if o.Type == model.Code || o.Type == model.Note && fenceProps[k] {
			m.extra = -1
		}
	}
	for k := range patch {
		each(k)
	}
	for _, k := range also {
		if _, given := patch[k]; !given {
			each(k)
		}
	}
	// A page's html is listed as a summary of its state too.
	if html {
		m.listed += listedLen(o, "html") - listedLen(was, "html")
	}
	return m
}

// propLen is the JSON of o's prop k, its key included; 0 when o has none.
func propLen(o model.Object, k string) int {
	v, ok := o.Props[k]
	if !ok {
		return 0
	}
	return entryLen(k, v)
}

// listedLen is the JSON board.get lists of o's prop k, its key included; 0 when it lists none.
func listedLen(o model.Object, k string) int {
	v, ok := listedProp(o, k)
	if !ok {
		return 0
	}
	return entryLen(k, v)
}

// extraOf is what object.get adds to o, its key and comma included: a note's fences and a code
// tile's rangeStatus, as they read from the files and history they name now; and whether it reads
// any, a note's anchored fences or a code tile's range.
func (b *Board) extraOf(o model.Object) (n int, files bool) {
	switch o.Type {
	case model.Note:
		markdown, _ := o.Props["markdown"].(string)
		fences := mention.NoteFences(markdown, measure.ReadingFor(context.Background(), o.Props, b.root))
		return len(`"fences":,`) + valueLen(fences), len(fences) > 0
	case model.Code:
		if status, ok := b.CodeSource(o.Props).RangeStatus(o.Props, b.root); ok {
			return len(`,"rangeStatus":`) + valueLen(status), true
		}
	}
	return 0, false
}

// unlist forgets what id was measured at, as its object changes or (gone) goes: an object that
// changes is measured again when a write needs it (listedTotal).
func (b *Board) unlist(id string, gone bool) {
	if m, ok := b.sized[id]; ok {
		b.listedSum -= int64(m.listed)
		b.laterSum -= int64(m.later)
		delete(b.sized, id)
	}
	if gone {
		delete(b.unlisted, id)
	} else {
		b.unlisted[id] = true
	}
}

// record keeps m as what object id measures at.
func (b *Board) record(id string, m jsonSizes) {
	b.unlist(id, true)
	b.sized[id] = m
	b.listedSum += int64(m.listed)
	b.laterSum += int64(m.later)
}

// sizesOf is what o, one of the board's objects, measures at: measured once after it changes.
func (b *Board) sizesOf(o model.Object) jsonSizes {
	m, ok := b.sized[o.ID]
	if !ok {
		m = b.measured(o)
		b.record(o.ID, m)
	}
	return m
}

// listedTotal is the JSON of the objects board.get lists, at most: only the objects that changed
// since a write last asked are measured again.
func (b *Board) listedTotal() int64 {
	for id := range b.unlisted {
		if o, ok := b.objects[id]; ok {
			m := b.measured(o)
			b.sized[id] = m
			b.listedSum += int64(m.listed)
			b.laterSum += int64(m.later)
		}
	}
	clear(b.unlisted)
	// The brackets of the list, and a comma between each two objects.
	return 2 + b.listedSum + int64(commas(len(b.objects)))
}

// markerLen is the JSON of attention marker a as board.get lists it.
func markerLen(a store.Attention) int { return valueLen(AttentionMarkerJSON(a)) }

// attentionListLen is the JSON of board.get's attention, every marker on the board: counted once,
// then kept as markers come, change and go (putMarker).
func (b *Board) attentionListLen() int {
	if b.attentionSum < 0 {
		b.attentionSum = 0
		for _, a := range b.attention {
			b.attentionSum += markerLen(a) + 1
		}
	}
	return 1 + b.attentionSum
}

// receiptsListLen is the JSON of board.get's composerReceipts as the viewer whose receipts take
// the most asks for them, since board.get lists only the asking viewer's: now, as they are, and
// pending, as they may come to be once every composer prompt queued with mentions has gone back
// to its viewer, with no write asked of it (a board's close, an agent's exit, a prompt's expiry,
// what easld deletes taking back the mentions that name it: partialReturns), or been taken
// (receiptLen); 0 for none.
func (b *Board) receiptsListLen() (now, pending int) {
	if b.receiptsLen < 0 {
		lists, pendingLists := map[string]int{}, map[string]int{}
		for _, receipt := range b.composerReceipts {
			viewer, _ := receipt["viewer"].(string)
			n := valueLen(receipt) + 1
			lists[viewer] += n
			pendingLists[viewer] += n
		}
		for terminal, queue := range b.composerPrompts {
			for _, prompt := range queue {
				// What returnComposer returns: a viewer's mentions, in as many receipts as they may
				// go back in, each with its own fields.
				if prompt.Viewer != "" && len(prompt.Origins) > 0 {
					fields := receiptLen(ComposerPrompt{Viewer: prompt.Viewer}, terminal)
					pendingLists[prompt.Viewer] += receiptLen(prompt, terminal) + 1 + b.partialReturns(prompt)*fields
				}
			}
		}
		b.receiptsLen, b.pendingReceiptsLen = 0, 0
		for _, n := range lists {
			b.receiptsLen = max(b.receiptsLen, 1+n)
		}
		for _, n := range pendingLists {
			b.pendingReceiptsLen = max(b.pendingReceiptsLen, 1+n)
		}
	}
	return b.receiptsLen, b.pendingReceiptsLen
}

// partialReturns is how many receipts, beside the one its last mentions go back in, composer
// prompt's mentions may go back to its viewer in with no write asked of it: each object easld
// deletes so (vanishing) takes back the mentions naming it, those still queued, in a receipt of
// its own (ForgetComposerPrompts), the others staying queued. One for each such object its
// mentions name, and no more than its mentions less one.
func (b *Board) partialReturns(prompt ComposerPrompt) int {
	if len(b.expiring) == 0 || len(prompt.Origins) < 2 {
		return 0
	}
	var named map[string]bool
	for i, m := range prompt.Mentions {
		if i >= len(prompt.Origins) {
			break
		}
		for _, id := range model.MentionObjects(m.Target) {
			if !named[id] && b.vanishing(id) {
				if named == nil {
					named = map[string]bool{}
				}
				named[id] = true
			}
		}
	}
	return min(len(named), len(prompt.Origins)-1)
}

// receiptIDLen is the JSON of a composer receipt's id: every one is as long.
var receiptIDLen = stringLen(model.NewID("crp"))

// receiptLen is the JSON of the receipt that prompt, queued for terminal, leaves its viewer, at
// most: once it goes back (composer.returned) or is taken (composer.submitted), its origins its
// ids, under the longer of the two events' names.
func receiptLen(prompt ComposerPrompt, terminal string) int {
	n := len(`{"receipt":,"event":,"viewer":,"terminal":,"ids":[]}`) + receiptIDLen +
		max(stringLen(EventComposerReturned), stringLen(EventComposerSubmitted)) + stringLen(prompt.Viewer) + stringLen(terminal)
	n += commas(len(prompt.Origins))
	for _, origin := range prompt.Origins {
		n += stringLen(origin)
	}
	return n
}

// boardGetLen is board.get's longest reply line, at most: its objects, attention and fields,
// with, as a request may ask for them, `changed` since before any object changed, the
// composerReceipts of the viewer with the most and a `branch`'s regions, answering a request
// whose id takes ReplyIDLimit bytes; and what it may come to with no write asked of it: its
// objects as easld settles them (laterSlack) and the receipts of the composer prompts queued
// (receiptsListLen). Only an arrow's frame, and the regions, counted as though one branch kept
// every object and held every region, are counted wider than they may be (routedSlack,
// boardGetExact).
func (b *Board) boardGetLen() int {
	most, _ := b.boardGetLens()
	return most
}

// boardGetLens is boardGetLen, most, and board.get's longest reply line as the board reads now,
// at most: without what it may come to with no write asked of it.
func (b *Board) boardGetLens() (most, now int) {
	n, fields, pending := b.boardGetFields()
	if len(b.attention) > 0 {
		fields++
		n += len(`"attention":`) + b.attentionListLen()
	}
	total := int64(n+commas(fields)+len(`,"regions":`)+max(2, 1+b.regionsLen)) + b.listedTotal()
	return int(min(total, math.MaxInt)), int(min(total-int64(pending)-b.laterSum, math.MaxInt))
}

// boardGetFields is what board.get's reply line holds beside the list of its objects, its
// attention and a branch's regions, and the commas between its fields, as boardGetLen counts it:
// answering a request whose id takes ReplyIDLimit bytes, its composerReceipts as they may come to
// be; how many fields that is, `objects` among them; and pending, how much of it the receipts
// still to come take.
func (b *Board) boardGetFields() (n, fields, pending int) {
	fields = 5
	n = replyFrame + ReplyIDLimit + 2 + entryLen("board", b.id) + len(`"objects":`) + len(`"revision":`) + numberLen(float64(b.revision)) +
		entryLen("root", b.root) + len(`"changed":`) + max(2, 1+b.idsLen)
	if b.opening != "" {
		fields++
		n += entryLen("opening", b.opening)
	}
	if b.terminalHome != "" {
		fields++
		n += entryLen("terminalHome", b.terminalHome)
	}
	if receipts, most := b.receiptsListLen(); most > 0 {
		fields++
		n += len(`"composerReceipts":`) + most
		pending = most - receipts
		if receipts == 0 {
			// The field and its comma, which board.get holds only once a receipt is there.
			pending = len(`"composerReceipts":`) + most + 1
		}
	}
	if b.Repo != nil && len(b.Repo.Merged) > 0 {
		fields++
		n += entryLen("merged", b.Repo.Merged)
	}
	return n, fields, pending
}

// routedFrames is the JSON of each arrow's frame's numbers as board.get and object.get write it,
// the bounds of its routed line, by the arrow's id; nil for a board without arrows.
func (b *Board) routedFrames() map[string]int {
	var arrows []model.Object
	for _, o := range b.objects {
		if o.Type == model.Arrow {
			arrows = append(arrows, o)
		}
	}
	if len(arrows) == 0 {
		return nil
	}
	routed := make(map[string]int, len(arrows))
	for _, o := range b.Reported(arrows) {
		routed[o.ID] = frameLen(o.Frame)
	}
	return routed
}

// boardGetExact is board.get's longest reply line exactly, as boardGetLen counts it at most: each
// arrow's frame as it routes (routed, routedFrames), and the longest of board.get and of each
// branch's board.get(branch:), with its regions as they are, every branch read from one pass over
// the board (branchIndex). Only for a line past the limit as counted, as it routes every arrow.
// most is that line as it may come to be with no write asked of it, as boardGetLen counts it, and
// now that line as it reads now. While anything on the board may move, hide or go with no write
// asked of it (moving), which routes the arrows anew, most counts each arrow's frame as wide as
// it may be, as boardGetLen does.
func (b *Board) boardGetExact(routed map[string]int) (most, now int) {
	base, fields, pending := b.boardGetFields()
	base += commas(fields)
	n := int64(base) + b.listedTotal()
	wide := 0
	for _, f := range routed {
		n += int64(f - 4*widestNumber)
		wide += 4*widestNumber - f
	}
	if len(b.attention) > 0 {
		n += int64(len(`,"attention":`) + b.attentionListLen())
	}
	if b.moving == 0 {
		wide = 0
	}
	most, now = int(min(n+int64(wide), math.MaxInt)), int(min(n-int64(pending)-b.laterSum, math.MaxInt))
	// A branch that the board names nothing of keeps no object, marker or region.
	empty := base + len(`[],"regions":[]`)
	most, now = max(most, empty), max(now, empty-pending)
	x := b.branchIndex()
	branch := func(name string) {
		n, later, wide := b.branchGetExact(x, name, base, routed)
		if b.moving == 0 {
			wide = 0
		}
		most = max(most, int(min(n+int64(wide), math.MaxInt)))
		now = max(now, int(min(n-int64(pending)-later, math.MaxInt)))
	}
	for name := range x.regions {
		branch(name)
	}
	for name := range x.refs {
		if _, measured := x.regions[name]; !measured {
			branch(name)
		}
	}
	return most, now
}

// branchGetExact is board.get(branch: name)'s reply line exactly, from base, what it holds beside
// its objects, attention and regions (boardGetFields, with the commas between those fields): the
// objects the branch keeps (x.scope), each arrow's frame as it routes (routed), the markers on
// them, and its regions; later, how much of it its objects may yet grow by (laterSlack); and wide,
// how much longer its arrows' frames may yet route.
func (b *Board) branchGetExact(x *branchIndex, name string, base int, routed map[string]int) (n, later int64, wide int) {
	n, kept, markers := int64(base), 0, 0
	for _, id := range x.scope(name) {
		o, ok := b.objects[id]
		if !ok {
			continue
		}
		kept++
		m := b.sizesOf(o)
		n += int64(m.listed)
		later += int64(m.later)
		if f, ok := routed[id]; ok {
			n += int64(f - 4*widestNumber)
			wide += 4*widestNumber - f
		}
		if a, ok := b.attention[id]; ok {
			markers += markerLen(a) + 1
		}
	}
	n += int64(2 + commas(kept))
	if markers > 0 {
		n += int64(len(`,"attention":`) + 1 + markers)
	}
	regions := x.regions[name]
	n += int64(len(`,"regions":`) + 2 + commas(len(regions)))
	for _, id := range regions {
		n += int64(valueLen(id))
	}
	return n, later, wide
}

// objectGetLen is object.get's reply line of o, one of the board's objects, at most: the object,
// as it may come to be with no write asked of it (laterSlack), and its fences or rangeStatus, read
// again when files hold them, answering a request whose id takes ReplyIDLimit bytes. Not `as:
// graph`. Only an arrow's frame is counted wider than it may be (objectGetExact).
func (b *Board) objectGetLen(o model.Object) int {
	m := b.sizesOf(o)
	if m.extra < 0 || m.files {
		m.extra, m.files = b.extraOf(o)
		b.sized[o.ID] = m
	}
	return objectGetFrame + ReplyIDLimit + m.sent + routedSlack(o) + m.later + m.extra
}

// objectGetExact is object.get's reply line of o exactly, from n, what objectGetLen counted, as it
// may come to be (most) and as it reads now: an arrow's frame as it routes, but in most, while
// anything on the board may move, hide or go with no write asked of it (moving), as wide as it
// may route then.
func (b *Board) objectGetExact(o model.Object, n int) (most, now int) {
	now = n - b.sized[o.ID].later
	if o.Type != model.Arrow {
		return n, now
	}
	routed := frameLen(b.ReportedOne(o).Frame) - 4*widestNumber
	if b.moving > 0 {
		return n, now + routed
	}
	return n + routed, now + routed
}

// WrittenLen is the JSON of object id at revision rev, as the API write running (Sending) wrote
// it, at most (an arrow's frame routed): what a reply carrying it holds of it. -1 when it isn't
// known: no write running, no MaxLine, or none that wrote it so.
func (b *Board) WrittenLen(id string, rev int) int {
	if b.tx == nil {
		return -1
	}
	if n, ok := b.tx.written[writtenAt{id, rev}]; ok {
		return n
	}
	return -1
}

// writtenAt is an object at a revision of it.
type writtenAt struct {
	id  string
	rev int
}

// wrote records that the write running left o at m: the first measure of each revision of it,
// before any bookkeeping written at the same revision, is what a reply carries (WrittenLen).
func (b *Board) wrote(o model.Object, m jsonSizes) {
	b.record(o.ID, m)
	if k := (writtenAt{o.ID, o.Rev}); b.tx != nil {
		if _, seen := b.tx.written[k]; !seen {
			b.tx.written[k] = m.sent + routedSlack(o)
		}
	}
}

// tooLarge is the refusal of a write that would leave something easld can't send.
func tooLarge(format string, args ...any) error {
	return &Error{"too_large", fmt.Sprintf(format, args...) + "; nothing was changed"}
}

// sending is an API write as it runs (Sending): what the board was as it began, to be put back
// should the write be refused, and what the write would have the board's listeners hear, held
// until it is let go.
type sending struct {
	// revision and boardLen are the board's revision and board.get's reply line (boardGetLens,
	// exactly once past MaxLine) as the write began, as it may come to be with no write asked of
	// it; nowLen, that line as it read then. Both 0 without MaxLine. routed is the frame of each
	// arrow as it routed then (routedFrames), once board.get was measured exactly.
	revision, boardLen, nowLen int
	routed                     map[string]int
	// originals are the objects the write has changed, as they were before it (touch), in the
	// order it first changed them.
	originals map[string]*original
	touched   []string
	// mark and floor are where the open step's changes, and the changes they merge with,
	// stood as the write began.
	mark, floor int
	// events and after are the events the write announced (heldEvent) and the work it left for
	// once it is let go (afterSent); changed, whether it changed what the board saves (OnChange);
	// written, what it wrote of each object (WrittenLen).
	events      []heldEvent
	after       []func()
	changed     bool
	written     map[writtenAt]int
	codeSources measure.CodeSources
}

// heldEvent is an event a write running (Sending) announced, held until it is let go, and its
// line (eventLineLen), when that was counted as it was announced (emitObject); 0 until audible
// counts it.
type heldEvent struct {
	model.Event
	line int
}

// original is an object as it was before a write changed it: existed false for one it created.
type original struct {
	object                  model.Object
	existed                 bool
	changedAt, revHighWater int
	hadChange, hadHighWater bool
	sizes                   jsonSizes
	measured                bool
}

// Sending runs body, an API write (any change a method makes to what a board's lines carry: an
// object written, a layout op, an attention marker, a mention staged or taken out, an agent's
// report, an undo or redo), as one transaction. Should it leave any object it wrote past what
// object.get, or the board past what board.get, can send in a line of MaxLine bytes
// (objectGetLen, boardGetLen), or reply (the length of the write's reply line, at most or exactly;
// nil for none) past that, or announce an event whose line is (audible), it is refused with
// too_large: every change it made is put back as it was, revisions, attention markers, the tray,
// an agent's bookkeeping and a viewer's history too, and nothing it did is heard: the events it
// would have announced, the save, the sessions, bounces and notices it would have handed on. A
// write that grows no object and not the board past the limit goes on, as does one that only
// shrinks what is already past it; one whose reply or any of whose events is past it never does. A
// write that fails of itself is as it left itself (a failed batch reverted, as the app reverts
// one), unless that leaves something past the limit, or would announce a line past it (an edit
// that it reverted among them): then it is put back unheard, and fails as it did. A write that
// would take the board's revision, or an object's rev, past model.MaxRevision, the last a board
// file holds exactly, is refused with conflict, put back as it was (bumpRevision, restore); one
// that writes nothing goes on. A Sending inside another is part of it.
func (b *Board) Sending(body func() error, reply func(exact bool) int) error {
	return b.sending(body, reply, sendWrite)
}

// WithCodeSources supplies the preflight reads for the active Sending transaction.
func (b *Board) WithCodeSources(sources measure.CodeSources) {
	b.tx.codeSources = sources
}

func (b *Board) CodeSource(props map[string]any) *measure.CodeSnapshot {
	if b.tx == nil || len(b.tx.codeSources) == 0 {
		return nil
	}
	return b.tx.codeSources[measure.CodeSourceOf(props)]
}

// SendingOrRollback is Sending without publishing failed writes or their reversals.
func (b *Board) SendingOrRollback(body func() error, reply func(exact bool) int) error {
	return b.sending(body, reply, sendSuccessfulWrite)
}

// CheckWrite runs the same checks as Sending but always rolls back, including on boards
// without a line limit.
func (b *Board) CheckWrite(body func() error, reply func(exact bool) int) error {
	return b.sending(body, reply, checkWrite)
}

type writeMode uint8

const (
	sendWrite writeMode = iota
	sendSuccessfulWrite
	checkWrite
)

func (b *Board) sending(body func() error, reply func(exact bool) int, mode writeMode) error {
	if b.writesPaused {
		return Conflict("board %s is closing", b.id)
	}
	if b.tx != nil {
		return body()
	}
	tx := b.begin()
	b.revisionSpent = false
	done := false
	defer func() {
		if !done {
			b.revisionSpent = false
			b.rollback(tx)
		}
	}()
	err := body()
	if err != nil && mode == sendSuccessfulWrite {
		return err
	}
	var refused error
	switch {
	case b.revisionSpent:
		refused = spentRevision(b)
	case err == nil:
		refused = b.sendable(tx, reply)
	default:
		// What fails replies with its error, and is heard as it left itself.
		refused = b.sendable(tx, nil)
	}
	b.revisionSpent = false
	if refused == nil {
		refused = b.audible(tx)
	}
	done = true
	if mode == checkWrite || refused != nil {
		b.rollback(tx)
		if err == nil {
			err = refused
		}
		return err
	}
	b.letGo(tx)
	return err
}

// Trying measures body as Sending measures a write, with reply, its reply, and puts back whatever
// it changed, as Sending puts back a write it refuses: nil when Sending would let it go, else what
// it would refuse it with. Nothing body does is heard or saved. For what a method does only once it
// can no longer be refused (a board's close, an agent's relaunch), measured before it begins.
func (b *Board) Trying(body func(), reply func(exact bool) int) error {
	if b.MaxLine <= 0 || b.tx != nil {
		return nil
	}
	return b.CheckWrite(func() error {
		body()
		return nil
	}, reply)
}

// SendingAfter validates the write before effect and commits it only if effect succeeds.
// The caller holds the board's lock; effect may let it go but must return with it held.
func (b *Board) SendingAfter(body, effect func() error) error {
	at, clock := b.now(), b.Clock
	texts := b.Texts
	measured := writeTexts{source: texts}
	settled, steady := b.settled, b.steady
	// Replay with the same timestamps and routing inputs even if a drawing client
	// supplied new measurements while the registry lock was released.
	run := func(f func() error) error {
		b.Clock = func() time.Time { return at }
		if texts != nil {
			b.Texts = &measured
		}
		defer func() { b.Clock, b.Texts = clock, texts }()
		return f()
	}
	err := run(func() error { return b.CheckWrite(body, nil) })
	b.settled, b.steady = settled, steady
	if err != nil {
		return err
	}
	b.writesPaused = true
	b.StopQuestionExpiry()
	b.StopComposerExpiry()
	err = effect()
	b.writesPaused = false
	defer b.ScheduleQuestionExpiry()
	defer b.scheduleComposerExpiry()
	if err != nil {
		return err
	}
	b.settled, b.steady = settled, steady
	return run(func() error { return b.Sending(body, nil) })
}

type writeTextBatch struct {
	items []measure.TextItem
	sizes []measure.TextSize
}

type writeTexts struct {
	source  measure.Texts
	batches []writeTextBatch
}

func (m *writeTexts) MeasureText(items []measure.TextItem) []measure.TextSize {
	for _, batch := range m.batches {
		if slices.Equal(items, batch.items) {
			return batch.sizes
		}
	}
	sizes := m.source.MeasureText(items)
	m.batches = append(m.batches, writeTextBatch{items, sizes})
	return sizes
}

// audible refuses the events of the write tx, held, when easld can't send a line of one: its
// event line, as each subscriber to the board is sent it, is past MaxLine. A line counted as it
// was announced (heldEvent) is not counted again.
func (b *Board) audible(tx *sending) error {
	if b.MaxLine <= 0 {
		return nil
	}
	for _, e := range tx.events {
		n := e.line
		if n == 0 {
			n = b.eventLineLen(e.Event)
		}
		if n > b.MaxLine {
			return tooLarge("its %s event would be a %d-byte line, past the %d that easld can send", e.Name, n, b.MaxLine)
		}
	}
	return nil
}

// eventLineLen is the line, its newline included, that easld sends each subscriber of event e on
// the board: `{"event":…,"board":…,"data":…}`.
func (b *Board) eventLineLen(e model.Event) int { return b.eventLine(e.Name, valueLen(e.Data)) }

// eventLine is eventLineLen of an event named name whose data's JSON is data bytes.
func (b *Board) eventLine(name string, data int) int {
	return len(`{"event":`) + stringLen(name) + len(`,"board":`) + stringLen(b.id) + len(`,"data":`) + data + len("}\n")
}

// begin starts a write (Sending).
func (b *Board) begin() *sending {
	tx := &sending{revision: b.revision, originals: map[string]*original{}, written: map[writtenAt]int{}}
	if b.MaxLine > 0 {
		if tx.boardLen, tx.nowLen = b.boardGetLens(); tx.boardLen > b.MaxLine {
			tx.routed = b.routedFrames()
			tx.boardLen, tx.nowLen = b.boardGetExact(tx.routed)
		}
	}
	b.journalBegin()
	// Changes the write records merge with none recorded before it, so dropping them leaves those.
	tx.mark, tx.floor = len(b.history.open), b.history.mergeFloor
	b.history.mergeFloor = tx.mark
	b.Activity.hold()
	b.tx = tx
	return tx
}

// touch keeps object id as it is, before the write running changes it.
func (b *Board) touch(id string) {
	tx := b.tx
	if tx == nil {
		return
	}
	if _, kept := tx.originals[id]; kept {
		return
	}
	o, existed := b.objects[id]
	orig := &original{object: o, existed: existed}
	orig.changedAt, orig.hadChange = b.changedAt[id]
	orig.revHighWater, orig.hadHighWater = b.revHighWater[id]
	orig.sizes, orig.measured = b.sized[id]
	tx.originals[id] = orig
	tx.touched = append(tx.touched, id)
}

// measuring is whether a write is running that measures what it writes (Sending with MaxLine).
func (b *Board) measuring() bool { return b.tx != nil && b.MaxLine > 0 }

// holding is whether what a change hands on (terminals, bounces, notices) waits: for the step
// open to close, or the write running (Sending) to be let go.
func (b *Board) holding() bool { return b.history.isOpen() || b.tx != nil }

// setsItself are the props a write of an object of a type may set itself, beside those it is
// given: a browser's urlIntent, the anchor a code tile's moved range drops.
var setsItself = map[model.ObjectType][]string{model.Browser: {"urlIntent"}, model.Code: {"anchor"}}

// measuredWrite measures o, written over was, which measured at prev (known false: unmeasured)
// before, by what the write changed (remeasured).
func (b *Board) measuredWrite(was, o model.Object, prev jsonSizes, known bool, patch map[string]any, also ...string) {
	if !b.measuring() {
		return
	}
	if !known {
		b.wrote(o, b.measured(o))
		return
	}
	b.wrote(o, b.remeasured(prev, was, o, patch, also...))
}

// afterSent runs f once the write running (Sending) is let go, and never should it be refused;
// at once outside one.
func (b *Board) afterSent(f func()) {
	if b.tx != nil {
		b.tx.after = append(b.tx.after, f)
		return
	}
	f()
}

// sendable refuses the write tx, as it has run, when it leaves an object it wrote, or the board,
// past MaxLine and grew it there, as it reads now or as it may come to be with no write asked of
// it (laterSlack, composer prompts' receipts), or (reply) its own reply past it. Each is counted
// at most (objectGetLen, boardGetLen, reply(false)), and exactly, its arrows routed, only once that
// is past the limit; an object that grew, against itself before the write, exactly too
// (originalGetLen).
func (b *Board) sendable(tx *sending, reply func(exact bool) int) error {
	limit := b.MaxLine
	if limit <= 0 {
		return nil
	}
	for _, id := range tx.touched {
		o, ok := b.objects[id]
		if !ok {
			continue
		}
		n := b.objectGetLen(o)
		now := n - b.sized[id].later
		if n > limit {
			n, now = b.objectGetExact(o, n)
		}
		if n <= limit {
			continue
		}
		if orig := tx.originals[id]; orig.existed {
			if most, was := b.originalGetLen(tx, orig); n <= most && (now <= limit || now <= was) {
				continue
			}
		}
		return pastLine("object.get of "+id, n, now, limit)
	}
	if n := b.boardGetLen(); n > limit {
		if most, now := b.boardGetExact(b.routedFrames()); most > limit && most > tx.boardLen || now > limit && now > tx.nowLen {
			return pastLine("board.get of board "+b.id, most, now, limit)
		}
	}
	if reply == nil {
		return nil
	}
	// A reply past the line can't be sent, however long what it carries already was.
	if n := reply(false); n > limit {
		if n = reply(true); n > limit {
			return tooLarge("the reply would be a %d-byte line, past the %d that easld can send", n, limit)
		}
	}
	return nil
}

// pastLine is the refusal of a write that leaves what's line past limit: as it would read, now,
// or, within the limit now, as it may come to read, most, with no write asked of it.
func pastLine(what string, most, now, limit int) error {
	if now > limit {
		return tooLarge("%s would be a %d-byte line, past the %d that easld can send", what, now, limit)
	}
	return tooLarge("%s would come to a %d-byte line as easld settles the board (an ask expired or archived, a terminal restored, a composer prompt returned or taken), past the %d that easld can send", what, most, limit)
}

// originalGetLen is object.get's reply line of orig's object as it was before the write tx, as
// it might have come to be with no write asked of it (most, laterSlack) and as it read (now): its
// fences or rangeStatus read again when files hold them, and an arrow's frame as it routed as the
// write began, once board.get was measured exactly then (tx.routed), but in most as wide as it
// may route while anything may move with no write asked of it (objectGetExact). Otherwise an
// arrow's frame is counted as wide as it may be, which leaves its line within the limit, as
// board.get, which lists the arrow, was.
func (b *Board) originalGetLen(tx *sending, orig *original) (most, now int) {
	m := orig.sizes
	if !orig.measured {
		m = b.measured(orig.object)
	}
	if m.extra < 0 || m.files {
		m.extra, _ = b.extraOf(orig.object)
	}
	now = objectGetFrame + ReplyIDLimit + m.sent + m.extra + routedSlack(orig.object)
	most = now + m.later
	if routed, ok := tx.routed[orig.object.ID]; ok {
		now += routed - 4*widestNumber
		if b.moving == 0 {
			most = now + m.later
		}
	}
	return most, now
}

// letGo ends the write tx as it went: what it announced is heard, what it changed saved, and
// what it handed on goes, once no step is open.
func (b *Board) letGo(tx *sending) {
	b.tx = nil
	b.journalEnd()
	b.history.mergeFloor = tx.floor
	b.Activity.release()
	for _, f := range tx.after {
		f()
	}
	if b.OnEvent != nil {
		for _, e := range tx.events {
			b.OnEvent(e.Event)
		}
	}
	if tx.changed {
		b.changed()
	}
	b.flushBounces()
	b.flushComposerNotices()
	b.flushTerminals()
	b.flushDroppedNotices()
}

// rollback puts the board back as the write tx found it, unheard and unsaved.
func (b *Board) rollback(tx *sending) {
	b.tx = nil
	for _, id := range tx.touched {
		b.putBack(id, tx.originals[id])
	}
	b.revision = tx.revision
	b.journalUndo()
	b.journalEnd()
	// Routing is read again from the objects put back.
	b.edits++
	if len(b.history.open) >= tx.mark {
		b.history.discard(tx.mark)
	}
	b.history.mergeFloor = tx.floor
	b.Activity.rollback()
	b.ScheduleQuestionExpiry()
	b.scheduleComposerExpiry()
}

// putBack puts object id back as orig.
func (b *Board) putBack(id string, orig *original) {
	cur, has := b.objects[id]
	switch {
	case has && orig.existed:
		b.indexed(&cur, &orig.object)
		b.reindexKey(id, cur.Props, orig.object.Props)
		b.objects[id] = orig.object
	case has:
		b.indexed(&cur, nil)
		b.reindexKey(id, cur.Props, nil)
		delete(b.objects, id)
	case orig.existed:
		b.indexed(nil, &orig.object)
		b.reindexKey(id, nil, orig.object.Props)
		b.objects[id] = orig.object
	}
	if orig.hadChange {
		b.changedAt[id] = orig.changedAt
	} else {
		delete(b.changedAt, id)
	}
	if orig.hadHighWater {
		b.revHighWater[id] = orig.revHighWater
	} else {
		delete(b.revHighWater, id)
	}
	if orig.measured {
		b.record(id, orig.sizes)
	} else if !orig.existed {
		b.unlist(id, true)
	}
}
