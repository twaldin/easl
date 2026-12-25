package board

import (
	"errors"
	"fmt"
	"maps"
	"math"
	"math/rand/v2"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// replyID is a request id whose JSON takes ReplyIDLimit bytes.
var replyID = strings.Repeat("q", ReplyIDLimit-2)

// encoded is the JSON of v as easld sends it.
func encoded(t testing.TB, v any) []byte {
	t.Helper()
	data, err := swiftjson.Encode(v, false, true)
	if err != nil {
		t.Fatal(err)
	}
	return data
}

// api is an API write of body (Sending) without a reply.
func api(b *Board, body func() error) error { return b.Sending(body, nil) }

func requireTooLarge(t *testing.T, err error, what string) {
	t.Helper()
	var e *Error
	if !errors.As(err, &e) || e.Code != "too_large" {
		t.Fatalf("%s: %v, not too_large", what, err)
	}
}

// boardGetLine is the longest line easld sends of board.get on b, as the router builds its reply
// to replyID with `changed` since before any object and the composerReceipts of the viewer with
// the most, of the whole board or any branch: what boardGetExact measures; and counted, what
// boardGetLen measures, each arrow's frame's numbers counted as wide as numbers get, and the
// regions of a branch as every region's beside every object.
func boardGetLine(t testing.TB, b *Board) (line, counted int) {
	t.Helper()
	whole, slack := boardGetReply(t, b, nil, nil)
	line = whole
	branches := map[string]bool{"no such branch": true}
	keyed := []any{}
	for _, id := range slices.Sorted(maps.Keys(b.objects)) {
		o := b.objects[id]
		if key, ok := o.Props["key"].(string); ok && strings.HasPrefix(key, "branch:") {
			keyed = append(keyed, id)
			if o.Type == model.Group {
				branches[strings.TrimPrefix(key, "branch:")] = true
			}
		}
		if ref, ok := o.Props["ref"].(string); ok {
			branches[ref] = true
		}
		if branch, ok := o.Props["branch"].(string); ok && o.Type == model.Terminal {
			branches[branch] = true
		}
	}
	for name := range branches {
		n, _ := boardGetReply(t, b, b.ObjectsOfBranch(name), b.RegionsOfBranch(name))
		line = max(line, n)
	}
	return line, whole + slack + len(`,"regions":`) + len(encoded(t, keyed))
}

// boardGetReply is the line easld sends of board.get on b, as boardGetLine has the router build
// it: of the whole board, scope nil, or of a branch, the objects scope holds and the branch's
// regions; and slack, how much wider than it each arrow's frame's numbers are counted.
func boardGetReply(t testing.TB, b *Board, scope map[string]bool, regions []string) (line, slack int) {
	t.Helper()
	list := []any{}
	var ordered []model.Object
	for _, id := range slices.Sorted(maps.Keys(b.objects)) {
		if scope == nil || scope[id] {
			ordered = append(ordered, b.objects[id])
		}
	}
	for _, o := range b.Reported(ordered) {
		list = append(list, Summarized(o).APIJSON())
		if o.Type == model.Arrow {
			slack += 4*widestNumber - len(encoded(t, []any{o.Frame.X, o.Frame.Y, o.Frame.W, o.Frame.H})) + len("[,,,]")
		}
	}
	changed := []any{}
	for _, id := range b.Changed(math.MinInt) {
		changed = append(changed, id)
	}
	result := map[string]any{"board": b.ID(), "root": b.Root(), "revision": float64(b.Revision()), "objects": list, "changed": changed}
	if b.Opening() != "" {
		result["opening"] = b.Opening()
	}
	if markers := b.AttentionMarkers(scope); len(markers) > 0 {
		attention := make([]any, len(markers))
		for i, m := range markers {
			attention[i] = m
		}
		result["attention"] = attention
	}
	most := 0
	for _, r := range b.composerReceipts {
		if receipts := b.ComposerReceipts(r["viewer"].(string)); len(encoded(t, receipts)) > most {
			result["composerReceipts"], most = receipts, len(encoded(t, receipts))
		}
	}
	if scope != nil {
		ids := []any{}
		for _, id := range regions {
			ids = append(ids, id)
		}
		result["regions"] = ids
	}
	return len(encoded(t, map[string]any{"id": replyID, "ok": true, "result": result})) + 1, slack
}

// Every value easld writes in a prop is counted as swiftjson writes it, without being written:
// escapes, UTF-8, invalid UTF-8, numbers as Swift writes them, nesting, and a value of a type no
// JSON decodes to.
func TestValueLenIsWhatSwiftjsonWrites(t *testing.T) {
	var all strings.Builder
	for c := range 256 {
		all.WriteByte(byte(c))
	}
	values := []any{
		nil, true, false, "", "plain", `"quoted" \ back/slash`, "\x00\x01\x1f\x7f", "é😀\u2028\u2029", "\xff\xc3\xe2\x82",
		"</script>", all.String(), strings.Repeat("/", 300),
		0.0, math.Copysign(0, -1), 1.0, -1.0, 0.1, 1e-5, 1e-4, 1e21, 1e16, 9007199254740993.0, math.MaxFloat64,
		math.SmallestNonzeroFloat64, -2.2250738585072014e-308, 123456.789, int64(1 << 53),
		[]any{}, map[string]any{}, []any{1.0, "x/", nil, []any{map[string]any{"deep": true}}},
		map[string]any{"k\x01/é": "v", "": nil, "list": []any{[]any{1.5, -2.0, 0.25}}},
		7, []string{"a/", "b"}, map[string]string{"x": "y"},
	}
	for _, v := range values {
		if got, want := valueLen(v), len(encoded(t, v)); got != want {
			t.Errorf("%#v counted %d bytes, written %d", v, got, want)
		}
	}
	for k, v := range map[string]any{"title": "a/b", "k\"é": []any{1.0}, "x": nil} {
		if got, want := entryLen(k, v), len(encoded(t, map[string]any{k: v}))-2; got != want {
			t.Errorf("entry %q counted %d bytes, written %d", k, got, want)
		}
	}
}

// measuredMeansSent checks that every object b has measured is measured at what easld sends of
// it: object.get's object, board.get's listing, what object.get adds; and board.get's line.
func measuredMeansSent(t *testing.T, b *Board, step string) {
	t.Helper()
	for id, m := range b.sized {
		o, ok := b.objects[id]
		if !ok {
			t.Fatalf("%s: %s is measured but gone", step, id)
		}
		if full := b.measured(o); m.sent != full.sent || m.listed != full.listed || m.later != full.later {
			t.Fatalf("%s: %s %s measured at %+v, all of it at %+v", step, o.Type, id, m, full)
		}
		if sent := len(encoded(t, o.APIJSON())); m.sent != sent {
			t.Fatalf("%s: %s %s measured at %d bytes, sent as %d", step, o.Type, id, m.sent, sent)
		}
		if listed := len(encoded(t, Summarized(o).APIJSON())) + routedSlack(o) + b.laterSlack(o); m.listed != listed {
			t.Fatalf("%s: %s %s listed at %d bytes, lists as %d", step, o.Type, id, m.listed, listed)
		}
		if extra, _ := b.extraOf(o); m.extra >= 0 && m.extra != extra {
			t.Fatalf("%s: %s %s's fences or range status measured at %d bytes, are %d", step, o.Type, id, m.extra, extra)
		}
	}
	line, counted := boardGetLine(t, b)
	if most, now := b.boardGetLens(); now != counted || int64(most) != int64(now)+b.laterSum {
		t.Fatalf("%s: board.get measured at a %d-byte line, and %d as it may come to be; sends %d and is counted at %d", step, now, most, line, counted)
	}
	if most, now := b.boardGetExact(b.routedFrames()); now != line || b.laterSum == 0 && b.moving == 0 && most != now {
		t.Fatalf("%s: board.get measured exactly at a %d-byte line, and %d as it may come to be; sends %d", step, now, most, line)
	}
}

// The review of the answer path found small edits measured by every untouched prop, and follow-on
// writes not measured at all. Every write of an API write is measured by what it changed alone,
// and must come to what easld sends to the byte: notes crossing the 400 characters board.get
// lists, pages whose state changes their summary, code tiles' histories and anchors, browsers'
// intents, ink, routed arrows, group re-fits, escaped and nested props, nulls, frames, stacking,
// expiry, deletes, refused and failed writes put back, system writes and reloads.
func TestEveryWriteIsMeasuredByWhatItChangesToTheByte(t *testing.T) {
	root := t.TempDir()
	if err := os.WriteFile(filepath.Join(root, "a.go"), []byte("package a\n\nfunc A() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	b := New("brd", root)
	b.opening = "OPENINGOPENINGOPENINGOPENI"
	b.MaxLine = math.MaxInt
	rng := rand.New(rand.NewPCG(7, 151))
	soon := time.Date(2027, 1, 2, 3, 4, 5, 6, time.UTC)
	texts := []string{"", "a", `q"uote`, "sl/ash", "é", "😀", "\x01\x1f", "\xff", strings.Repeat("ß", 199), strings.Repeat("x/", 300)}
	text := func() string { return texts[rng.IntN(len(texts))] + texts[rng.IntN(len(texts))] }
	value := func() any {
		switch rng.IntN(8) {
		case 0:
			return nil
		case 1:
			return rng.IntN(2) == 0
		case 2:
			return []float64{0, math.Copysign(0, -1), 1e21, -0.000123456789, 33.3, 7}[rng.IntN(6)]
		case 3:
			return []any{text(), float64(rng.IntN(1000)), map[string]any{"k/": text()}}
		case 4:
			return map[string]any{"nested": map[string]any{"list": []any{text(), nil}}, text(): 1.5}
		}
		return text()
	}
	markdown := func() string {
		n := 395 + rng.IntN(10)
		if rng.IntN(4) == 0 {
			n = rng.IntN(30)
		}
		md := strings.Repeat("m", n) + []string{"", "é", "😀", "\xff"}[rng.IntN(4)]
		if rng.IntN(3) == 0 {
			md += "\n```go file=a.go lines=3-3\nfunc A() {}\n```\n"
		}
		return md
	}
	pick := func(types ...model.ObjectType) (model.Object, bool) {
		var ids []string
		for _, id := range slices.Sorted(maps.Keys(b.objects)) {
			if len(types) == 0 || slices.Contains(types, b.objects[id].Type) {
				ids = append(ids, id)
			}
		}
		if len(ids) == 0 {
			return model.Object{}, false
		}
		return b.objects[ids[rng.IntN(len(ids))]], true
	}
	place := func() *model.Frame {
		return &model.Frame{X: float64(rng.IntN(4000)) - 0.5, Y: float64(rng.IntN(4000)) * 1.25, W: 100, H: 80}
	}
	cases := 0
	write := func(step string, body func() error) {
		t.Helper()
		before := b.revision
		// An object's event is counted as it is announced, from what it measures at: as it is sent.
		if err := api(b, func() error {
			err := body()
			for _, e := range b.tx.events {
				if sent := len(encoded(t, map[string]any{"event": e.Name, "board": b.id, "data": e.Data})) + 1; e.line != 0 && e.line != sent {
					t.Fatalf("%s: its %s event counted at a %d-byte line, sent as %d", step, e.Name, e.line, sent)
				}
			}
			return err
		}); err != nil {
			t.Fatalf("%s: %v", step, err)
		}
		if b.revision == before && len(b.objects) > 0 {
			t.Fatalf("%s wrote nothing", step)
		}
		cases++
		measuredMeansSent(t, b, step)
	}
	for i := range 420 {
		step := fmt.Sprintf("write %d", i)
		switch op := rng.IntN(16); op {
		case 0:
			write(step+" creates a note", func() error {
				_, err := b.Create(model.Note, map[string]any{"markdown": markdown(), "title": text(), "tags": []any{text()}}, place(), "", "")
				return err
			})
		case 1:
			if o, ok := pick(model.Note); ok {
				write(step+" edits a note's markdown", func() error {
					_, err := b.Update(o.ID, nil, nil, nil, map[string]any{"markdown": markdown()}, "", "")
					return err
				})
			}
		case 2:
			if o, ok := pick(); ok {
				write(step+" edits props", func() error {
					_, err := b.Update(o.ID, nil, nil, nil, map[string]any{[]string{"title", "tag", "meta", "color", "list", "k\x01/é"}[rng.IntN(6)]: value(), "note": value()}, "obj_writer", "")
					return err
				})
			}
		case 3:
			write(step+" creates a page", func() error {
				_, err := b.Create(model.HTML, map[string]any{"html": "<p>" + text() + "</p>", "state": map[string]any{"a": 1.0}}, place(), "", "")
				return err
			})
		case 4:
			if o, ok := pick(model.HTML); ok {
				state := map[string]any{text(): value()}
				if rng.IntN(2) == 0 {
					state["submitted"] = map[string]any{"id": "sub_" + text()}
				}
				if rng.IntN(3) == 0 {
					state["applied"] = "sub_a"
				}
				patch := map[string]any{"state": state}
				if rng.IntN(3) == 0 {
					patch["html"] = strings.Repeat("<b>", rng.IntN(50))
				}
				write(step+" changes a page", func() error {
					_, err := b.Update(o.ID, nil, nil, nil, patch, "", "")
					return err
				})
			}
		case 5:
			write(step+" creates a code tile", func() error {
				_, err := b.Create(model.Code, map[string]any{"path": "a.go", "range": map[string]any{"start": 3.0, "end": 3.0}, "anchor": "func A() {}"}, place(), "", "")
				return err
			})
		case 6:
			if o, ok := pick(model.Code); ok {
				var patch map[string]any
				switch rng.IntN(3) {
				case 0:
					patch = map[string]any{"history": []any{map[string]any{"path": text()}, "x"}[:1+rng.IntN(2)]}
				case 1:
					patch = map[string]any{"range": map[string]any{"start": float64(1 + rng.IntN(3)), "end": 3.0}}
				default:
					patch = map[string]any{"history": nil, "caption": text()}
				}
				write(step+" edits a code tile", func() error {
					_, err := b.Update(o.ID, nil, nil, nil, patch, "", "")
					return err
				})
				if _, pinned := b.objects[o.ID].Props["range"]; pinned && rng.IntN(2) == 0 {
					anchor := fmt.Sprintf("anchor %d %s", i, text())
					write(step+" re-anchors it", func() error {
						return b.Reanchor(o.ID, model.LineRange{Start: 1 + rng.IntN(5), End: 9}, &anchor)
					})
				}
			}
		case 7:
			write(step+" draws ink", func() error {
				points := make([]any, 1+rng.IntN(40))
				for i := range points {
					points[i] = []any{float64(rng.IntN(300)) / 7, float64(i), 0.5}
				}
				_, err := b.Create(model.Shape, map[string]any{"kind": "ink", "points": points, "color": "black"}, place(), "", "")
				return err
			})
		case 8:
			if o, ok := pick(model.Shape); ok {
				write(step+" recolors a shape", func() error {
					_, err := b.Update(o.ID, nil, nil, nil, map[string]any{"color": []string{"red", "#00ff00", "violet"}[rng.IntN(3)]}, "", "")
					return err
				})
			}
		case 9:
			from, ok1 := pick(model.Shape, model.Note)
			to, ok2 := pick(model.Shape, model.Note)
			if ok1 && ok2 && from.ID != to.ID {
				write(step+" draws an arrow", func() error {
					_, err := b.Create(model.Arrow, map[string]any{"from": map[string]any{"object": from.ID}, "to": map[string]any{"object": to.ID}, "label": text()}, &model.Frame{}, "", "")
					return err
				})
			}
		case 10:
			if o, ok := pick(model.Shape, model.Note, model.Code, model.HTML); ok {
				z := float64(rng.IntN(100)) + 0.5
				write(step+" moves a tile", func() error {
					_, err := b.Update(o.ID, nil, place(), &z, nil, "", "", Expiry{At: &soon})
					return err
				})
			}
		case 11:
			a, ok1 := pick(model.Shape, model.Note)
			c, ok2 := pick(model.Shape, model.Note, model.Code)
			if ok1 && ok2 && a.ID != c.ID {
				props := map[string]any{"members": []any{a.ID, c.ID}}
				if i%2 == 0 {
					// A branch's region, which board.get(branch:) lists with what it holds.
					props["key"] = fmt.Sprintf("branch:b%d", i)
				}
				write(step+" groups two tiles", func() error {
					_, err := b.Create(model.Group, props, nil, "", "")
					return err
				})
			}
		case 12:
			if o, ok := pick(model.Browser); ok {
				write(step+" navigates a browser", func() error {
					_, err := b.Update(o.ID, nil, nil, nil, map[string]any{"url": "https://example.com/" + text()}, "", "")
					return err
				})
			} else {
				write(step+" opens a browser", func() error {
					_, err := b.Create(model.Browser, map[string]any{"url": "about:blank"}, place(), "", "")
					return err
				})
			}
		case 13:
			if o, ok := pick(); ok && len(b.objects) > 6 {
				write(step+" deletes", func() error { return b.Delete(o.ID, "") })
			}
		case 14:
			// Refused, as if it never ran; or failed of itself, as it left itself, and measured so.
			if o, ok := pick(); ok {
				file := boardFile(t, b)
				refuse := rng.IntN(2) == 0
				err := api(b, func() error {
					if _, err := b.Update(o.ID, nil, nil, nil, map[string]any{fmt.Sprintf("grown %d", i): strings.Repeat("g", 100)}, "", ""); err != nil {
						return err
					}
					if refuse {
						b.MaxLine = 1
						return nil
					}
					return Conflict("failed")
				})
				b.MaxLine = math.MaxInt
				if refuse {
					requireTooLarge(t, err, step+" refused")
					if boardFile(t, b) != file {
						t.Fatalf("%s: a refused write changed the board", step)
					}
				} else if err == nil || boardFile(t, b) == file {
					t.Fatalf("%s: a write that failed of itself answered %v, its change gone", step, err)
				}
				measuredMeansSent(t, b, step+" refused or failed")
				cases++
			}
		case 15:
			if rng.IntN(2) == 0 {
				// A system write, outside any API write: measured again when one asks.
				if o, ok := pick(); ok {
					if _, err := b.Update(o.ID, nil, nil, nil, map[string]any{"system": text()}, "", SystemActor); err != nil {
						t.Fatal(err)
					}
				}
			} else {
				// A reload: nothing measured until a write asks.
				reloaded := FromSnapshot(b.Snapshot())
				reloaded.MaxLine, reloaded.opening = b.MaxLine, b.opening
				b = reloaded
			}
		}
	}
	if cases < 151 {
		t.Fatalf("only %d writes were measured", cases)
	}
}

// boardFile is b as its board file holds it, objects sorted.
func boardFile(t testing.TB, b *Board) string {
	t.Helper()
	s := b.Snapshot()
	slices.SortFunc(s.Objects, func(x, y model.Object) int { return strings.Compare(x.ID, y.ID) })
	data, err := s.Encode()
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

// The review of the answer path batched a tile's delete and a create too large to send: the
// batch was refused, but the tile came back without its attention marker, and the board's and
// the tile's revisions had moved on. An API write that is refused leaves the board as it found
// it, to the byte, and unheard: objects and revisions, markers, the tray, keys, names, the
// activity log, even entries it pushed out, and no event, session or bounce.
func TestARefusedWriteLeavesNothingOfItself(t *testing.T) {
	b := New("brd", "/r")
	b.Activity = NewActivityLog(4, nil)
	var ended int
	b.OnTerminals = func(created, gone []model.Object) { ended += len(created) + len(gone) }
	term, _ := b.Create(model.Terminal, map[string]any{"name": "alpha"}, frame(0, 0, 100, 100), "", "")
	tile, _ := b.Create(model.Shape, map[string]any{"kind": "rect"}, frame(200, 0, 100, 100), "", "")
	keyed, _ := b.Create(model.Note, map[string]any{"markdown": "k", "key": "K"}, frame(400, 0, 100, 100), "", "")
	b.Create(model.Arrow, map[string]any{"from": map[string]any{"object": tile.ID}, "to": map[string]any{"object": keyed.ID}}, &model.Frame{}, "", "")
	message := strings.Repeat("look ", 20)
	if _, _, err := b.RaiseAttention(tile.ID, &message, ""); err != nil {
		t.Fatal(err)
	}
	if _, err := b.Stage(map[string]any{"kind": "object", "object": tile.ID}); err != nil {
		t.Fatal(err)
	}
	file, log, changed := boardFile(t, b), b.Activity.Entries(), b.Changed(0)
	highs, times := maps.Clone(b.revHighWater), maps.Clone(b.changedAt)
	events, ended := recorder(b), 0
	b.MaxLine = b.boardGetLen()
	err := api(b, func() error {
		if _, err := b.Update(term.ID, nil, nil, nil, map[string]any{"name": "beta"}, "", ""); err != nil {
			return err
		}
		if _, err := b.Update(keyed.ID, nil, frame(900, 900, 100, 100), nil, map[string]any{"key": "K2"}, "", ""); err != nil {
			return err
		}
		if err := b.Atomically(func() error { return b.Delete(tile.ID, "") }); err != nil {
			return err
		}
		if _, err := b.Create(model.Terminal, map[string]any{}, frame(0, 900, 100, 100), "", ""); err != nil {
			return err
		}
		_, err := b.Create(model.Note, map[string]any{"markdown": strings.Repeat("big", 100)}, frame(0, 600, 100, 100), "", "")
		return err
	})
	requireTooLarge(t, err, "a write growing board.get past its line")
	if got := boardFile(t, b); got != file {
		t.Fatalf("the write left the board\n%s\nnot\n%s", got, file)
	}
	if !reflect.DeepEqual(b.Activity.Entries(), log) || !reflect.DeepEqual(b.Changed(0), changed) {
		t.Fatalf("the write left the log %v", b.Activity.Entries())
	}
	if !maps.Equal(b.revHighWater, highs) || !maps.Equal(b.changedAt, times) {
		t.Fatalf("the write left revisions %v %v, were %v %v", b.revHighWater, b.changedAt, highs, times)
	}
	if o, ok, _ := b.Holder("K"); !ok || o.ID != keyed.ID || len(*events) != 0 || ended != 0 {
		t.Fatalf("the write left key K on %v, %d events, %d sessions", o.ID, len(*events), ended)
	}
	if b.names[len("alpha")][term.ID] != "alpha" || len(b.names[len("beta")]) != 0 || len(b.Aliases(term.ID)) != 0 {
		t.Fatalf("the write left the terminal's names %v, aliases %v", b.names, b.Aliases(term.ID))
	}
	// What comes next is heard as ever.
	if _, err := b.Update(keyed.ID, nil, nil, nil, map[string]any{"title": "next"}, "", ""); err != nil {
		t.Fatal(err)
	}
	if len(*events) != 1 || b.Objects()[keyed.ID].Rev != keyed.Rev+1 {
		t.Fatalf("after the refusals, a write is heard %d times, at rev %d", len(*events), b.Objects()[keyed.ID].Rev)
	}
}

// A refused write puts the activity log back however it changed it: entries it logged go, and
// entries it pushed out of a full log, amended or removed come back, in order.
func TestARefusedWritePutsTheActivityLogBack(t *testing.T) {
	l := NewActivityLog(3, nil)
	for i := range 4 {
		l.Record(KindCreated, UserActor, i, fmt.Sprintf("obj_%d", i), model.Note, fmt.Sprintf("entry %d", i), "")
	}
	was := l.Entries()
	l.hold()
	l.Record(KindUpdated, UserActor, 9, "obj_9", model.Note, "new", "")
	l.Amend(was[1].Seq, "amended")
	l.Remove(was[2].Seq)
	l.Record(KindUpdated, UserActor, 9, "obj_9", model.Note, "newer", "")
	l.Record(KindUpdated, UserActor, 9, "obj_9", model.Note, "newest", "")
	l.rollback()
	if got := l.Entries(); !reflect.DeepEqual(got, was) || l.Cursor() != 4 {
		t.Fatalf("the log is %v at %d, was %v at 4", got, l.Cursor(), was)
	}
	l.Record(KindUpdated, UserActor, 10, "obj_10", model.Note, "after", "")
	if got := l.Entries(); len(got) != 3 || got[2].Seq != 5 || got[0].Seq != was[1].Seq {
		t.Fatalf("after the rollback the log is %v", got)
	}
}

// smallWrite is the guard of one small write of o's prop k to v, on a board whose objects are
// all measured: o measured by what changed (remeasured), then object.get and board.get measured
// as the write's check does. The object written is a deep copy, as a write makes it.
func smallWrite(tb testing.TB, b *Board, id, k string, v any) func() {
	tb.Helper()
	b.MaxLine = math.MaxInt
	b.boardGetLen()
	was := b.objects[id]
	b.objectGetLen(was)
	prev := b.sized[id]
	o := was.Clone()
	o.Props = model.MergeProps(o.Type, o.Props, map[string]any{k: v})
	o.Rev++
	patch := map[string]any{k: v}
	return func() {
		b.record(id, b.remeasured(prev, was, o, patch))
		b.objectGetLen(o)
		b.boardGetLen()
	}
}

// inkBoard is a board holding one ink stroke of n points.
func inkBoard(n int) (*Board, string) {
	b := clockedAt("/r")
	points := make([]any, n)
	for i := range points {
		points[i] = []any{float64(i) * 1.5, float64(i%97) / 3, 0.5}
	}
	o, _ := b.Create(model.Shape, map[string]any{"kind": "ink", "points": points, "color": "black"}, frame(0, 0, 400, 300), "", "")
	return b, o.ID
}

// titledBoard is a board holding one 401-character note with an 8 MiB title.
func titledBoard() (*Board, string) {
	b := clockedAt("/r")
	o, _ := b.Create(model.Note, map[string]any{"markdown": strings.Repeat("n", 401), "title": strings.Repeat("t", 8<<20), "tags": []any{"a"}}, frame(0, 0, 400, 300), "", "")
	return b, o.ID
}

func clockedAt(root string) *Board {
	b := New("brd", root)
	at := time.Date(2026, 12, 12, 9, 30, 0, 250_000_000, time.UTC)
	b.Clock = func() time.Time { return at }
	return b
}

// allocated is the bytes f allocates, on average over n runs.
func allocated(f func(), n int) uint64 {
	f()
	least := uint64(math.MaxUint64)
	for range 3 { // What else allocates meanwhile only adds.
		var before, after runtime.MemStats
		runtime.GC()
		runtime.ReadMemStats(&before)
		for range n {
			f()
		}
		runtime.ReadMemStats(&after)
		least = min(least, (after.TotalAlloc-before.TotalAlloc)/uint64(n))
	}
	return least
}

// The review of the answer path found a color change on a 65,536-point ink stroke traversing
// every point, and a 1-byte tag edit on a note with an 8 MiB title re-encoding the summary, 8.4
// MB a write. A small write is measured by what it changed alone: the same allocations whatever
// the stroke's length, and under a kilobyte and a half whatever the title's. (BenchmarkSmallWrite
// times them.)
func TestASmallWriteIsMeasuredInWhatItChangedAlone(t *testing.T) {
	short, shortID := inkBoard(32)
	long, longID := inkBoard(65536)
	few := testing.AllocsPerRun(50, smallWrite(t, short, shortID, "color", "red"))
	many := testing.AllocsPerRun(50, smallWrite(t, long, longID, "color", "red"))
	if few != many {
		t.Fatalf("recoloring 65,536 points allocates %v times, 32 points %v", many, few)
	}
	// Bytes, read from the whole process, are bounded rather than matched: the stroke alone is
	// 1.5 MB of JSON.
	shortBytes, longBytes := allocated(smallWrite(t, short, shortID, "color", "red"), 50), allocated(smallWrite(t, long, longID, "color", "red"), 50)
	if shortBytes > 1536 || longBytes > 1536 {
		t.Fatalf("recoloring 65,536 points allocates %d bytes, 32 points %d", longBytes, shortBytes)
	}
	titled, id := titledBoard()
	if n := allocated(smallWrite(t, titled, id, "tags", []any{"a", "b"}), 50); n > 1536 {
		t.Fatalf("a tag edit beside an 8 MiB title allocates %d bytes", n)
	}
	t.Logf("ink recolor: %v allocations, %d bytes, at 32 and 65,536 points alike; tag edit beside an 8 MiB title: %d bytes", few, shortBytes, allocated(smallWrite(t, titled, id, "tags", []any{"a", "b"}), 50))
}

// board.get's line is looked up, not counted, once its objects are measured: the same
// allocations through 16,384 objects as through 16.
func TestBoardGetsLineIsLookedUpWhateverTheBoardsSize(t *testing.T) {
	sized := func(n int) *Board {
		b := clockedAt("/r")
		for i := range n {
			b.Create(model.Note, map[string]any{"markdown": fmt.Sprintf("note %d", i)}, frame(float64(i%128)*300, float64(i/128)*200, 200, 100), "", "")
		}
		b.boardGetLen()
		return b
	}
	small, large := sized(16), sized(16384)
	if few, many := testing.AllocsPerRun(50, func() { small.boardGetLen() }), testing.AllocsPerRun(50, func() { large.boardGetLen() }); few != many {
		t.Fatalf("board.get's line through 16,384 objects allocates %v times, through 16 %v", many, few)
	}
}

func BenchmarkSmallWrite(b *testing.B) {
	for _, n := range []int{32, 65536} {
		b.Run(fmt.Sprintf("ink-color/points=%d", n), func(b *testing.B) {
			board, id := inkBoard(n)
			write := smallWrite(b, board, id, "color", "red")
			b.ReportAllocs()
			for b.Loop() {
				write()
			}
		})
	}
	b.Run("note-tag/title=8MiB", func(b *testing.B) {
		board, id := titledBoard()
		write := smallWrite(b, board, id, "tags", []any{"a", "b"})
		b.ReportAllocs()
		for b.Loop() {
			write()
		}
	})
}

func BenchmarkBoardGetLine(b *testing.B) {
	for _, n := range []int{16, 16384} {
		b.Run(fmt.Sprintf("objects=%d", n), func(b *testing.B) {
			board := clockedAt("/r")
			for i := range n {
				board.Create(model.Note, map[string]any{"markdown": fmt.Sprintf("note %d", i)}, frame(float64(i%128)*300, float64(i/128)*200, 200, 100), "", "")
			}
			board.boardGetLen()
			b.ReportAllocs()
			for b.Loop() {
				board.boardGetLen()
			}
		})
	}
}

// markedBoard is a board of n notes, each marked for attention, every one measured; and its first
// note.
func markedBoard(n int) (*Board, string) {
	b := clockedAt("/r")
	at := time.Date(2026, 12, 12, 9, 30, 0, 0, time.UTC)
	var first string
	for i := range n {
		o, _ := b.Create(model.Note, map[string]any{"markdown": fmt.Sprintf("note %d", i)}, frame(float64(i%128)*300, float64(i/128)*200, 200, 100), "", "")
		b.attention[o.ID] = store.Attention{Object: o.ID, RaisedAt: at, Stamp: AttentionStamp(at)}
		if i == 0 {
			first = o.ID
		}
	}
	b.MaxLine = math.MaxInt
	b.boardGetLen()
	return b, first
}

// transactions are writes whose transaction (Sending) costs what the write changes, each of the
// note id on b, in a run of them: none, its title's next letter, and an agent's view.attention
// marker on it.
var transactions = []struct {
	name  string
	write func(b *Board, id string) func() error
}{
	{"empty", func(*Board, string) func() error { return func() error { return nil } }},
	{"title", func(b *Board, id string) func() error {
		n := 0
		return func() error {
			n++
			_, err := b.Update(id, nil, nil, nil, map[string]any{"title": string(rune('a' + n%2))}, "", "")
			return err
		}
	}},
	{"attention", func(b *Board, id string) func() error {
		return func() error {
			_, _, err := b.RaiseAttention(id, nil, "obj_agent")
			return err
		}
	}},
}

// transacted is the API write of body on b, run and checked; run first as often as the activity log
// holds entries, so that what it logs takes their place.
func transacted(tb testing.TB, b *Board, body func() error) func() {
	run := func() {
		if err := api(b, body); err != nil {
			tb.Fatal(err)
		}
	}
	for range b.Activity.Capacity() {
		run()
	}
	return run
}

// The review of the answer path found a write's transaction copying every attention marker, tray
// mention and queue on the board as it began: with objects measured, 2,048 bytes beside one marker
// and 853,440 beside 4,096; and an agent's view.attention gathering and sorting the ID of every
// marker to find those it clears, 1,783 bytes beside one marker and 241,720 beside 4,096. A
// transaction journals only what its write changes: an empty one, a title edit and an agent's
// marker allocate as often and as much beside 4,096 markers as beside one.
// (BenchmarkTransaction times them.)
func TestATransactionCostsWhatItsWriteChanges(t *testing.T) {
	few, fewID := markedBoard(1)
	many, manyID := markedBoard(4096)
	for _, tx := range transactions {
		small, large := transacted(t, few, tx.write(few, fewID)), transacted(t, many, tx.write(many, manyID))
		fewAllocs, manyAllocs := testing.AllocsPerRun(64, small), testing.AllocsPerRun(64, large)
		fewBytes, manyBytes := allocated(small, 64), allocated(large, 64)
		if fewAllocs != manyAllocs || manyBytes > fewBytes+64 {
			t.Fatalf("%s: beside 4,096 markers a transaction allocates %v times, %d bytes; beside one %v times, %d bytes", tx.name, manyAllocs, manyBytes, fewAllocs, fewBytes)
		}
		t.Logf("%s: %v allocations, %d bytes beside 1 marker; %v, %d beside 4,096", tx.name, fewAllocs, fewBytes, manyAllocs, manyBytes)
	}
}

func BenchmarkTransaction(b *testing.B) {
	for _, tx := range transactions {
		for _, n := range []int{1, 4096} {
			b.Run(fmt.Sprintf("%s/markers=%d", tx.name, n), func(b *testing.B) {
				board, id := markedBoard(n)
				run := transacted(b, board, tx.write(board, id))
				b.ReportAllocs()
				for b.Loop() {
					run()
				}
			})
		}
	}
}

// refBoard is a board of n notes, each naming a branch of its own (props.ref), at a limit of
// board.get's longest line exactly: counted at most past it, so that every write measures it
// exactly, each branch's board.get(branch:) among it.
func refBoard(n int) *Board {
	b := clockedAt("/r")
	for i := range n {
		b.Create(model.Note, map[string]any{"markdown": fmt.Sprintf("note %d", i), "ref": fmt.Sprintf("topic-%d", i)}, frame(float64(i%128)*300, float64(i/128)*200, 200, 100), "", "")
	}
	b.MaxLine, _ = b.boardGetExact(b.routedFrames())
	return b
}

// emptyWrite is an API write on b that changes nothing.
func emptyWrite(tb testing.TB, b *Board) func() {
	return func() {
		if err := api(b, func() error { return nil }); err != nil {
			tb.Fatal(err)
		}
	}
}

// The review of the answer path wrote nothing on a board of 600 notes, each naming a branch of its
// own, at the line board.get can send: measured exactly, as it was counted past the line, each
// branch's board.get(branch:) read the whole board through again, 77 ms and 12.1 MB under the
// registry's lock. Every branch is read from one pass over the board: four times the branches cost
// about four times as much, not sixteen. (BenchmarkNearLimitBranches times it.)
func TestEveryBranchIsMeasuredFromOnePassOverTheBoard(t *testing.T) {
	few, many := refBoard(150), refBoard(600)
	if few.boardGetLen() <= few.MaxLine || many.boardGetLen() <= many.MaxLine {
		t.Fatal("board.get is counted within the limit, so no write measures it exactly")
	}
	fewBytes, manyBytes := allocated(emptyWrite(t, few), 16), allocated(emptyWrite(t, many), 16)
	if manyBytes > 6*fewBytes {
		t.Fatalf("beside 600 branches an empty write allocates %d bytes, beside 150 %d", manyBytes, fewBytes)
	}
	t.Logf("an empty write allocates %d bytes beside 150 branches, %d beside 600", fewBytes, manyBytes)
}

func BenchmarkNearLimitBranches(b *testing.B) {
	for _, n := range []int{150, 600} {
		b.Run(fmt.Sprintf("empty/refs=%d", n), func(b *testing.B) {
			board := refBoard(n)
			write := emptyWrite(b, board)
			b.ReportAllocs()
			for b.Loop() {
				write()
			}
		})
	}
}

// A spooled report is replayed as agent.report and agent.release apply one: a report the board
// couldn't send is refused, its seq and the approval it waits on with it, unheard; the next one
// spooled with that seq goes on, and so does a release.
func TestASpooledReportPastTheLineIsRefusedAsALiveOne(t *testing.T) {
	b := New("brd", "/r")
	term, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 100, 100), "", "")
	b.Replay([]SpoolEntry{{Tile: term.ID, Seq: 1, Method: "agent.report", Params: map[string]any{"kind": "omp", "state": "idle", "seq": 1.0}}})
	b.MaxLine = b.boardGetLen() + 200
	file, events := boardFile(t, b), recorder(b)
	blocked := func(message string) SpoolEntry {
		return SpoolEntry{Tile: term.ID, Seq: 2, Method: "agent.report", Params: map[string]any{"kind": "omp", "state": "blocked", "call": "c1", "message": message, "seq": 2.0}}
	}
	b.Replay([]SpoolEntry{blocked(strings.Repeat("m", b.MaxLine))})
	if got := boardFile(t, b); got != file || len(*events) != 0 || b.lifecycleSeq[term.ID+"|omp"] != 1 || len(b.pendingApprovals) != 0 {
		t.Fatalf("the refused report left seq %d, approvals %v, %d events, the board\n%s", b.lifecycleSeq[term.ID+"|omp"], b.pendingApprovals, len(*events), got)
	}
	b.Replay([]SpoolEntry{blocked("Allow edit?")})
	if lifecycle := b.Objects()[term.ID].Props["lifecycle"].(map[string]any); lifecycle["state"] != "blocked" || lifecycle["message"] != "Allow edit?" {
		t.Fatalf("the report after the refused one left %v", lifecycle)
	}
	b.Replay([]SpoolEntry{{Tile: term.ID, Seq: 3, Method: "agent.release", Params: map[string]any{"kind": "omp"}}})
	if _, reported := b.Objects()[term.ID].Props["lifecycle"]; reported || b.lifecycleSeq[term.ID+"|omp"] != 3 {
		t.Fatalf("the release left %v, seq %d", b.Objects()[term.ID].Props, b.lifecycleSeq[term.ID+"|omp"])
	}
}
