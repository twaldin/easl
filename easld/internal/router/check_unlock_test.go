package router

import (
	"bytes"
	"context"
	"encoding/json"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/check"
	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/textmeasure"
)

// measuringClient is a Mac client (client.attach) serving text.measure with clientSize's sizes
// (a client's: exact). It answers each batch at once, except the ones the test holds: those
// reach the test on calls, and are answered when it says.
type measuringClient struct {
	router  *Router
	mu      sync.Mutex
	holding int
	calls   chan measureCall
	done    chan struct{}
	once    sync.Once
}

type measureCall struct {
	texts  []string
	answer func()
}

// attachMeasuring attaches a measuringClient, which the clients wait a minute for; attach it once
// the board is set up, as what a write routes measures its labels through it too (holding the
// registry's lock).
func attachMeasuring(t *testing.T, r *Router, b *board.Board) *measuringClient {
	t.Helper()
	r.clients.MeasureDeadline = time.Minute
	c := &measuringClient{router: r, calls: make(chan measureCall), done: make(chan struct{})}
	t.Cleanup(c.hangUp)
	reply := r.HandleConn(map[string]any{"id": "attach", "method": "client.attach", "params": map[string]any{
		"version": float64(api.SchemaVersion), "schema": api.SchemaHash, "serves": []any{"text.measure"}, "boards": []any{b.ID()},
	}}, c).(map[string]any)
	if reply["ok"] != true {
		t.Fatalf("client.attach: %v", reply)
	}
	return c
}

// clientSize is what the test's client lays text out at: 8 points a character, wrapped at the
// width, 24 high, or 5000 for text with "tall" in it.
func clientSize(item map[string]any) map[string]any {
	text := item["text"].(string)
	w, h := 8*float64(len(text)), 24.0
	if width, ok := item["width"].(float64); ok {
		w = min(w, width)
	}
	if strings.Contains(text, "tall") {
		h = 5000
	}
	size := map[string]any{"w": w, "h": h}
	if item["kind"] == "note" {
		size["tableShortfall"] = 0.0
	}
	return size
}

func (c *measuringClient) Send(v any) bool {
	request := v.(map[string]any)
	if request["method"] != "text.measure" {
		return true
	}
	items := request["params"].(map[string]any)["items"].([]any)
	call := measureCall{texts: make([]string, len(items))}
	sizes := make([]any, len(items))
	for i, item := range items {
		call.texts[i] = item.(map[string]any)["text"].(string)
		sizes[i] = clientSize(item.(map[string]any))
	}
	reply := map[string]any{"id": request["id"], "ok": true, "result": map[string]any{"sizes": sizes}}
	call.answer = func() { c.router.clients.Answer(c, reply) }
	c.mu.Lock()
	held := c.holding > 0
	if held {
		c.holding--
	}
	c.mu.Unlock()
	// Send runs under the clients' lock: the answer, or the batch to the test, goes from a
	// goroutine of its own.
	go func() {
		if !held {
			call.answer()
			return
		}
		select {
		case c.calls <- call:
		case <-c.done:
		}
	}()
	return true
}

func (c *measuringClient) IsOpen() bool {
	select {
	case <-c.done:
		return false
	default:
		return true
	}
}
func (c *measuringClient) Done() <-chan struct{}    { return c.done }
func (c *measuringClient) Go(f func()) bool         { go f(); return true }
func (c *measuringClient) Context() context.Context { return context.Background() }
func (c *measuringClient) hangUp()                  { c.once.Do(func() { close(c.done) }) }

// hold makes the next n batches the client is sent the test's to answer (next).
func (c *measuringClient) hold(n int) {
	c.mu.Lock()
	c.holding += n
	c.mu.Unlock()
}

// next is the next batch held for the test.
func (c *measuringClient) next(t *testing.T) measureCall {
	t.Helper()
	select {
	case call := <-c.calls:
		return call
	case <-time.After(10 * time.Second):
		t.Fatal("no text.measure reached the client")
		return measureCall{}
	}
}

// requestOn starts method on r; its reply arrives on the channel.
func requestOn(r *Router, method string, params map[string]any) <-chan map[string]any {
	reply := make(chan map[string]any, 1)
	go func() {
		reply <- r.HandleConn(map[string]any{"id": method, "method": method, "params": params}, &conn{}).(map[string]any)
	}()
	return reply
}

func replyOf(t *testing.T, replies <-chan map[string]any) map[string]any {
	t.Helper()
	select {
	case reply := <-replies:
		return reply
	case <-time.After(10 * time.Second):
		t.Fatal("no reply")
		return nil
	}
}

// answeredWhile is the reply on replies, which comes while the test holds `held`: none in 5 s is
// method waiting for it.
func answeredWhile(t *testing.T, method string, replies <-chan map[string]any, held string) map[string]any {
	t.Helper()
	select {
	case reply := <-replies:
		return reply
	case <-time.After(5 * time.Second):
		t.Fatalf("%s waited for %s", method, held)
		return nil
	}
}

// farNote is a note far left of arrowBoardObjects' tiles, in rows of its own.
func farNote(x float64, markdown string) map[string]any {
	return map[string]any{"type": "note", "props": map[string]any{"markdown": markdown}, "frame": map[string]any{"x": x, "y": -2000.0, "w": 200.0, "h": 100.0}}
}

func farFrame(x, h float64) map[string]any {
	return map[string]any{"x": x, "y": -2000.0, "w": 200.0, "h": h}
}

// flagged is the ids of a layout.check finding list, sorted.
func flagged(list any) []string {
	ids := []string{}
	for _, entry := range list.([]any) {
		ids = append(ids, entry.(map[string]any)["id"].(string))
	}
	slices.Sort(ids)
	return ids
}

func captioned(objects []model.Object) []model.Object {
	var arrows []model.Object
	for _, o := range objects {
		if o.Type == model.Arrow && o.Props["label"] != nil {
			arrows = append(arrows, o)
		}
	}
	return arrows
}

// While a client measures a 500-tile board's notes for layout.check, reads of the board answer
// (holding the registry's lock, each waited out the client): the client answers once they all
// have.
func TestLayoutCheckLeavesTheBoardUsableWhileAClientMeasures(t *testing.T) {
	objects := arrowBoardObjects(3, 500, 40)
	r, b := openArrowBoard(t, objects)
	callOK(t, r, "object.upsert", map[string]any{"key": "probe", "type": "note", "props": map[string]any{"markdown": "probe"}, "frame": farFrame(-3000, 100)})
	client := attachMeasuring(t, r, b)
	params := map[string]any{"board": b.ID()}
	// The first check measures the arrow labels too, which the clients keep from then on (as for
	// a board a client has drawn): the next measures only the notes.
	callOK(t, r, "layout.check", params)
	client.hold(1)
	checked := requestOn(r, "layout.check", params)
	notes := client.next(t)
	sent := time.Now()
	reads := []struct {
		method  string
		replies <-chan map[string]any
	}{
		{"object.get", requestOn(r, "object.get", map[string]any{"id": captioned(objects)[0].ID})},
		{"object.find", requestOn(r, "object.find", map[string]any{"key": "probe"})},
		{"board.get", requestOn(r, "board.get", params)},
	}
	for _, read := range reads {
		if reply := answeredWhile(t, read.method, read.replies, "the client measuring layout.check's notes"); reply["ok"] != true {
			t.Fatalf("%s: %v", read.method, reply["error"])
		}
		t.Logf("%s answered within %v while the client measured", read.method, time.Since(sent))
	}
	select {
	case reply := <-checked:
		t.Fatalf("layout.check answered before its client did: %v", reply)
	default:
	}
	notes.answer()
	if reply := replyOf(t, checked); reply["ok"] != true {
		t.Fatalf("layout.check: %v", reply["error"])
	}
}

// lockedCheck is layout.check as it was before it let the registry's lock go: everything,
// measuring included, holding it, and Board.Settled measuring the labels again.
func lockedCheck(t *testing.T, r *Router, b *board.Board, ids []string, rect *model.Frame) []byte {
	t.Helper()
	r.reg.Mu.Lock()
	defer r.reg.Mu.Unlock()
	labels, approximate := b.LabelSizes(r.clients)
	again, _ := b.LabelSizes(r.clients)
	env := check.Env{
		Root: b.Root(), LabelSizes: labels, LabelApproximate: approximate, Settled: b.Settled(again), Texts: r.clients,
		NoteRoot: func(o model.Object) string { return pathRoot(b, o.Type, o.Props) },
	}
	data, err := json.Marshal(check.Check(b.Objects(), env, ids, rect))
	if err != nil {
		t.Fatal(err)
	}
	return data
}

// On a board nothing changes while it is measured, layout.check answers what it answered holding
// the registry's lock throughout, to the byte: for the whole board, `ids` and `rect`, and again.
func TestLayoutCheckOfAnUnchangedBoardIsWhatHoldingTheLockGave(t *testing.T) {
	objects := arrowBoardObjects(5, 500, 40)
	for i, o := range objects {
		switch {
		case o.Type == model.Note && i%9 == 0:
			objects[i].Props = map[string]any{"markdown": "a tall note"}
		case o.Type == model.Arrow && o.Props["label"] != nil && i%3 == 0:
			objects[i].Props["label"] = "a tall caption"
		}
	}
	held, heldBoard := openArrowBoard(t, objects)
	attachMeasuring(t, held, heldBoard)
	unheld, unheldBoard := openArrowBoard(t, objects)
	attachMeasuring(t, unheld, unheldBoard)
	var ids []any
	var scoped []string
	for _, o := range objects {
		if (o.Type == model.Note || o.Type == model.Arrow) && len(ids) < 12 {
			ids = append(ids, o.ID)
			scoped = append(scoped, o.ID)
		}
	}
	rect := model.Frame{X: 0, Y: 0, W: 4000, H: 2500}
	for round := range 2 {
		for _, scope := range []struct {
			name   string
			params map[string]any
			ids    []string
			rect   *model.Frame
		}{
			{"board", map[string]any{"board": unheldBoard.ID()}, nil, nil},
			{"ids", map[string]any{"ids": ids}, scoped, nil},
			{"rect", map[string]any{"board": unheldBoard.ID(), "rect": rect.JSON()}, nil, &rect},
		} {
			want := lockedCheck(t, held, heldBoard, scope.ids, scope.rect)
			got, err := json.Marshal(callOK(t, unheld, "layout.check", scope.params))
			if err != nil {
				t.Fatal(err)
			}
			if !bytes.Equal(got, want) {
				t.Fatalf("round %d, %s: layout.check\n%s\nholding the lock\n%s", round+1, scope.name, got, want)
			}
			if scope.name == "board" && (!strings.Contains(string(got), `"overflow":[{`) || !strings.Contains(string(got), `"labelOverlaps":[{`)) {
				t.Fatalf("round %d: nothing on the board overflows or lies on a label, so the check compares little: %s", round+1, got)
			}
		}
	}
}

// The board changes while layout.check measures it: the check is of the board as it is once its
// arrow labels are measured, and reports it as it was when its notes were.
func TestLayoutCheckOfABoardThatChangesWhileItIsMeasured(t *testing.T) {
	objects := arrowBoardObjects(11, 120, 20)
	r, b := openArrowBoard(t, objects)
	early := idOf(callOK(t, r, "object.create", farNote(-3000, "tall early")))
	late := idOf(callOK(t, r, "object.create", farNote(-3400, "tall late")))
	moved := idOf(callOK(t, r, "object.create", farNote(-3800, "tall moved")))
	edited := idOf(callOK(t, r, "object.create", farNote(-4200, "short")))
	arrows := captioned(objects)
	client := attachMeasuring(t, r, b)
	client.hold(1)
	checked := requestOn(r, "layout.check", map[string]any{"board": b.ID()})

	labels := client.next(t)
	callOK(t, r, "object.delete", map[string]any{"id": early})
	callOK(t, r, "object.update", map[string]any{"id": moved, "frame": farFrame(-3800, 6000)})
	callOK(t, r, "object.update", map[string]any{"id": arrows[0].ID, "props": map[string]any{"label": "renamed"}})
	callOK(t, r, "object.delete", map[string]any{"id": arrows[1].ID})
	callOK(t, r, "object.create", map[string]any{"type": "arrow", "props": map[string]any{
		"from": map[string]any{"object": late}, "to": map[string]any{"object": moved}, "label": "added"}})
	client.hold(1)
	labels.answer()

	notes := client.next(t)
	if !slices.Contains(notes.texts, "tall late") || !slices.Contains(notes.texts, "tall moved") || slices.Contains(notes.texts, "tall early") {
		t.Fatalf("the notes measured aren't the board's once its labels were: %v", notes.texts)
	}
	callOK(t, r, "object.delete", map[string]any{"id": late})
	callOK(t, r, "object.update", map[string]any{"id": moved, "frame": farFrame(-3800, 100)})
	callOK(t, r, "object.update", map[string]any{"id": edited, "props": map[string]any{"markdown": "tall now"}})
	callOK(t, r, "object.delete", map[string]any{"id": arrows[2].ID})
	notes.answer()

	reply := replyOf(t, checked)
	if reply["ok"] != true {
		t.Fatalf("layout.check: %v", reply["error"])
	}
	if got := flagged(reply["result"].(map[string]any)["overflow"]); !slices.Equal(got, []string{late}) {
		t.Fatalf("overflow %v, want only %s, deleted once its notes were measured", got, late)
	}
	// Checked again, it is the board as the edits left it.
	want := []string{edited, moved}
	slices.Sort(want)
	if got := flagged(callOK(t, r, "layout.check", map[string]any{"board": b.ID()})["overflow"]); !slices.Equal(got, want) {
		t.Fatalf("checked again, overflow %v, want %v", got, want)
	}
}

// An arrow added or recaptioned while the labels are measured is sized by the glyph table; one
// deleted has no size; a caption the client measured keeps its size on any arrow it is on.
func TestLabelsMeasuredWhileArrowsChangeAreOfTheArrowsAfter(t *testing.T) {
	objects := arrowBoardObjects(13, 60, 12)
	r, b := openArrowBoard(t, objects)
	var notes []string
	for _, o := range objects {
		if o.Type == model.Note {
			notes = append(notes, o.ID)
		}
	}
	arrows := captioned(objects)
	client := attachMeasuring(t, r, b)
	client.hold(1)
	type labels struct {
		sizes       map[string]route.Size
		approximate map[string]bool
	}
	measured := make(chan labels, 1)
	go func() {
		r.reg.Mu.Lock()
		defer r.reg.Mu.Unlock()
		sizes, approximate := b.LabelSizes(unlockedTexts{r})
		measured <- labels{sizes, approximate}
	}()
	call := client.next(t)
	callOK(t, r, "object.update", map[string]any{"id": arrows[0].ID, "props": map[string]any{"label": "renamed"}})
	callOK(t, r, "object.delete", map[string]any{"id": arrows[1].ID})
	reused := arrows[2].Props["label"].(string)
	again := idOf(callOK(t, r, "object.create", map[string]any{"type": "arrow", "props": map[string]any{
		"from": map[string]any{"object": notes[0]}, "to": map[string]any{"object": notes[1]}, "label": reused}}))
	added := idOf(callOK(t, r, "object.create", map[string]any{"type": "arrow", "props": map[string]any{
		"from": map[string]any{"object": notes[1]}, "to": map[string]any{"object": notes[2]}, "label": "added"}}))
	call.answer()
	got := <-measured

	glyphs := func(caption string) route.Size {
		size := textmeasure.Approximate([]measure.TextItem{{Kind: "arrowLabel", Text: caption}})[0]
		return route.Size{W: size.W, H: size.H}
	}
	measuredByClient := func(caption string) route.Size {
		size := clientSize(map[string]any{"kind": "arrowLabel", "text": caption})
		return route.Size{W: size["w"].(float64), H: size["h"].(float64)}
	}
	if glyphs("renamed") == measuredByClient("renamed") {
		t.Fatal("the glyph table and the client measure alike: the test can't tell them apart")
	}
	want := map[string]route.Size{arrows[0].ID: glyphs("renamed"), again: measuredByClient(reused), added: glyphs("added")}
	for _, a := range arrows[2:] {
		want[a.ID] = measuredByClient(a.Props["label"].(string))
	}
	if !exact(got.sizes, want) {
		t.Fatalf("label sizes %v, want %v", got.sizes, want)
	}
	if wantApproximate := map[string]bool{arrows[0].ID: true, added: true}; !exact(got.approximate, wantApproximate) {
		t.Fatalf("approximate %v, want %v", got.approximate, wantApproximate)
	}
}

// layout.check fails as it would have before it started when, while it measures, its board
// closes or an object in its `ids` goes.
func TestLayoutCheckWhoseBoardOrScopeGoesWhileItIsMeasured(t *testing.T) {
	closeBoard := func(t *testing.T, r *Router, b *board.Board, _ string) {
		callOK(t, r, "board.close", map[string]any{"board": b.ID()})
	}
	reopenBoard := func(t *testing.T, r *Router, b *board.Board, note string) {
		closeBoard(t, r, b, note)
		callOK(t, r, "board.open", map[string]any{"root": b.Root()})
	}
	deleteNote := func(t *testing.T, r *Router, _ *board.Board, note string) {
		callOK(t, r, "object.delete", map[string]any{"id": note})
	}
	closed := func(b *board.Board, _ string) string {
		return "board " + b.ID() + " was closed while layout.check measured its text"
	}
	gone := func(_ *board.Board, note string) string { return "object " + note + " on this board" }
	for _, c := range []struct {
		name string
		// during runs while the batch numbered `at` is measured: 0 the labels, 1 the notes.
		at     int
		during func(t *testing.T, r *Router, b *board.Board, note string)
		want   func(b *board.Board, note string) string
	}{
		{"board closed while the labels are measured", 0, closeBoard, closed},
		{"board closed while the notes are measured", 1, closeBoard, closed},
		{"board closed and opened again while the notes are measured", 1, reopenBoard, closed},
		{"scoped note deleted while the labels are measured", 0, deleteNote, gone},
		{"scoped note deleted while the notes are measured", 1, deleteNote, gone},
	} {
		t.Run(c.name, func(t *testing.T) {
			objects := arrowBoardObjects(19, 60, 12)
			r, b := openArrowBoard(t, objects)
			note := idOf(callOK(t, r, "object.create", farNote(-3000, "tall")))
			client := attachMeasuring(t, r, b)
			client.hold(1)
			checked := requestOn(r, "layout.check", map[string]any{"ids": []any{note, captioned(objects)[0].ID}})
			for at := 0; at <= c.at; at++ {
				call := client.next(t)
				if at == c.at {
					c.during(t, r, b, note)
				} else {
					client.hold(1)
				}
				call.answer()
			}
			code, message := errorOf(replyOf(t, checked))
			if code != "not_found" || message != c.want(b, note) {
				t.Fatalf("layout.check failed %s %q, want not_found %q", code, message, c.want(b, note))
			}
		})
	}
}

// A client that doesn't answer in time, or hangs up, leaves layout.check to the glyph table, the
// board usable meanwhile.
func TestLayoutCheckWhoseClientDoesNotAnswer(t *testing.T) {
	for _, hangUp := range []bool{false, true} {
		r, b := openArrowBoard(t, arrowBoardObjects(23, 60, 12))
		note := idOf(callOK(t, r, "object.create", farNote(-3000, "short")))
		client := attachMeasuring(t, r, b)
		r.clients.MeasureDeadline = 200 * time.Millisecond
		client.hold(2)
		checked := requestOn(r, "layout.check", map[string]any{"board": b.ID()})
		client.next(t)
		callOK(t, r, "object.update", map[string]any{"id": note, "props": map[string]any{"markdown": "tall, edited while unanswered"}})
		callOK(t, r, "object.get", map[string]any{"id": note})
		if hangUp {
			client.hangUp()
		} else {
			client.next(t) // the notes, unanswered too
		}
		reply := replyOf(t, checked)
		if reply["ok"] != true {
			t.Fatalf("hang up %v: layout.check: %v", hangUp, reply["error"])
		}
		if got := flagged(reply["result"].(map[string]any)["overflow"]); !slices.Equal(got, []string{}) {
			t.Fatalf("hang up %v: overflow %v, want none: the glyph table measured the note (the client would make it 5000 high)", hangUp, got)
		}
	}
}

// text.measure leaves the board usable while a client measures.
func TestTextMeasureLeavesTheBoardUsableWhileAClientMeasures(t *testing.T) {
	r, b := openArrowBoard(t, arrowBoardObjects(29, 60, 12))
	client := attachMeasuring(t, r, b)
	client.hold(1)
	measured := requestOn(r, "text.measure", map[string]any{"board": b.ID(), "items": []any{
		map[string]any{"kind": "note", "text": "a tall note", "width": 60.0},
	}})
	call := client.next(t)
	callOK(t, r, "board.get", map[string]any{"board": b.ID()})
	callOK(t, r, "object.create", farNote(-3000, "written while measured"))
	select {
	case reply := <-measured:
		t.Fatalf("text.measure answered before its client did: %v", reply)
	default:
	}
	call.answer()
	reply := replyOf(t, measured)
	if want := map[string]any{"sizes": []any{map[string]any{"w": 60.0, "h": 5000.0, "tableShortfall": 0.0}}}; !exact(reply["result"], want) {
		t.Fatalf("text.measure %v, want %v", reply["result"], want)
	}
}

// layout.check and text.measure queue no session job, so they don't wait for those queued while
// their client measured: here the end of a terminal easld owns, deleted on another board, which
// the test holds until both have answered. The delete waits for it.
func TestMeasuredReadsDoNotWaitForAnotherBoardsSessions(t *testing.T) {
	r, b := openArrowBoard(t, arrowBoardObjects(19, 60, 12))
	state := own(t, r)
	r.reg.Mu.Lock()
	other, err := r.reg.Open(t.TempDir())
	r.reg.Mu.Unlock()
	if err != nil {
		t.Fatal(err)
	}
	create := terminal(map[string]any{})
	create["board"] = other.ID()
	tile := idOf(callOK(t, r, "object.create", create))
	release, queued := make(chan struct{}), make(chan struct{})
	free := sync.OnceFunc(func() { close(release) })
	t.Cleanup(free)
	r.reg.Mu.Lock()
	terminals := r.reg.Terminals
	r.reg.Terminals = func(on *board.Board, created, ended []model.Object) {
		if len(ended) > 0 {
			// The session job ending the terminal runs once the test releases this one.
			r.queueSession(func() { <-release })
		}
		terminals(on, created, ended)
		if len(ended) > 0 {
			close(queued)
		}
	}
	r.reg.Mu.Unlock()

	client := attachMeasuring(t, r, b)
	client.hold(2)
	checked := requestOn(r, "layout.check", map[string]any{"board": b.ID()})
	labels := client.next(t)
	measured := requestOn(r, "text.measure", map[string]any{"board": b.ID(), "items": []any{
		map[string]any{"kind": "note", "text": "a tall note", "width": 60.0},
	}})
	texts := client.next(t)
	deleted := requestOn(r, "object.delete", map[string]any{"id": tile})
	select {
	case <-queued:
	case <-time.After(5 * time.Second):
		t.Fatal("object.delete queued no session job")
	}
	labels.answer()
	texts.answer()
	const held = "the end of a terminal's session on another board"
	if reply := answeredWhile(t, "layout.check", checked, held); reply["ok"] != true {
		t.Fatalf("layout.check: %v", reply["error"])
	}
	if reply := answeredWhile(t, "text.measure", measured, held); reply["ok"] != true {
		t.Fatalf("text.measure: %v", reply["error"])
	}
	select {
	case reply := <-deleted:
		t.Fatalf("object.delete answered before its terminal's session ended: %v", reply)
	default:
	}
	if got := sessions(t, state); !slices.Equal(got, []string{tile}) {
		t.Fatalf("sessions %v, want %s's, still held", got, tile)
	}
	free()
	if reply := replyOf(t, deleted); reply["ok"] != true {
		t.Fatalf("object.delete: %v", reply["error"])
	}
	if got := sessions(t, state); len(got) != 0 {
		t.Fatalf("sessions %v once object.delete answered", got)
	}
}
