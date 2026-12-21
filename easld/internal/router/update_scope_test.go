package router

import (
	"bufio"
	"encoding/json"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/server"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// answering is the props of an answer to a question with option "a" and `note`.
func answering(note string) map[string]any {
	answer := map[string]any{"option": "a"}
	if note != "" {
		answer["note"] = note
	}
	return map[string]any{"status": "answered", "answer": answer}
}

// openOn is the board.get `opening` of the board the fixture follows now.
func (f *fixture) openOn(board string) string {
	f.t.Helper()
	opening, _ := f.result("board.get", map[string]any{"board": board})["opening"].(string)
	if opening == "" {
		f.t.Fatalf("board.get reports no opening for %s", board)
	}
	return opening
}

// restored writes a board file for root holding a copy of question q, its question reworded:
// a board restored from another's file, or this board's own file restored while it was closed.
func (f *fixture) restored(root string, q model.Object, question string) string {
	f.t.Helper()
	id := store.PathID(root)
	format := 3
	q.Props = model.Merge(q.Props, map[string]any{"question": question}).(map[string]any)
	snap := &store.Snapshot{Format: &format, ID: id, Root: root, Revision: 5, Objects: []model.Object{q}}
	if err := f.router.reg.Store.Write(snap); err != nil {
		f.t.Fatal(err)
	}
	return id
}

func (f *fixture) questionOn(board, id string) model.Object {
	f.t.Helper()
	b, ok := f.router.reg.Board(board)
	if !ok {
		f.t.Fatalf("board %s is not open", board)
	}
	o, err := b.Object(id)
	if err != nil {
		f.t.Fatal(err)
	}
	return o
}

// unlimited lifts the limit on what writes may make of open board `board`: a test's board past
// what easld can send, as only a board file written elsewhere brings one.
func (f *fixture) unlimited(board string) { f.limited(board, 0) }

// limited has open board `board` refuse an API write that leaves a line past n bytes to send (0:
// none), as easld's boards do at server.MaxPendingOutput.
func (f *fixture) limited(board string, n int) {
	f.t.Helper()
	f.router.reg.Mu.Lock()
	defer f.router.reg.Mu.Unlock()
	b, ok := f.router.reg.Board(board)
	if !ok {
		f.t.Fatalf("board %s is not open", board)
	}
	b.MaxLine = n
}

// The review of the answer path closed the board and opened it again, restored with the opposite
// question at the same ID and revision, before the viewer heard of it: the answer it then sent for
// the first question answered the second. Naming the opening it was composed in, it is a conflict,
// and only the opening that board.get reports now takes it.
func TestAnUpdateForAnEarlierOpeningOfItsBoardChangesNothing(t *testing.T) {
	f := newFixture(t)
	id := f.ask(nil)["id"].(string)
	board, root := f.board.ID(), f.board.Root()
	first := f.openOn(board)
	shipped := f.questionOn(board, id)
	f.result("board.close", map[string]any{"board": board})
	f.restored(root, shipped, "Cancel the release instead?")
	f.result("board.open", map[string]any{"root": root})
	second := f.openOn(board)
	if second == first {
		t.Fatalf("the board reopened in the same opening %q", first)
	}
	reopened := f.questionOn(board, id)
	if reopened.Rev != shipped.Rev {
		t.Fatalf("restored question is at rev %d, not %d", reopened.Rev, shipped.Rev)
	}

	stale := map[string]any{"id": id, "board": board, "opening": first, "rev": float64(shipped.Rev), "props": answering("")}
	code, message := errorOf(f.call("object.update", stale))
	if code != "conflict" || !strings.Contains(message, first) {
		t.Fatalf("an update for the closed opening answered %s: %s", code, message)
	}
	if now := f.questionOn(board, id); now.Rev != reopened.Rev || now.Props["status"] != "open" || now.Props["answer"] != nil {
		t.Fatalf("the refused update changed the reopened question: %v", now.Props)
	}
	// An opening needs its board, and must be a string.
	if message := f.refused("object.update", map[string]any{"id": id, "opening": second, "props": answering("")}); message != "opening needs board" {
		t.Errorf("opening without board: %s", message)
	}
	if message := f.refused("object.update", map[string]any{"id": id, "board": board, "opening": 7.0, "props": answering("")}); message != "opening must be a string" {
		t.Errorf("a numeric opening: %s", message)
	}

	current := map[string]any{"id": id, "board": board, "opening": second, "rev": float64(reopened.Rev), "props": answering("")}
	answered := f.result("object.update", current)["object"].(map[string]any)
	if propsOf(answered)["status"] != "answered" || propsOf(answered)["question"] != "Cancel the release instead?" {
		t.Fatalf("the current opening's update: %v", answered)
	}
}

// The review of the answer path opened a second board holding a restored copy of the question:
// the bare ID answered the copy on whichever board sorted first. An update that names its board
// changes the object there alone, and a bare ID that two open boards hold is refused.
func TestAnUpdateGoesOnlyToTheOpenBoardItNames(t *testing.T) {
	f := newFixture(t)
	id := f.ask(nil)["id"].(string)
	own := f.board.ID()
	other := filepath.Join(t.TempDir(), "restored")
	if err := os.MkdirAll(other, 0o755); err != nil {
		t.Fatal(err)
	}
	copied := f.restored(other, f.questionOn(own, id), "Cancel the release instead?")
	f.result("board.open", map[string]any{"root": other})
	if copied == own {
		t.Fatal("the restored board has the first board's ID")
	}

	bare := map[string]any{"id": id, "rev": 1.0, "props": answering("")}
	if message := f.refused("object.update", bare); !strings.Contains(message, "more than one open board") ||
		!strings.Contains(message, own) || !strings.Contains(message, copied) {
		t.Fatalf("a bare ID two boards hold: %s", message)
	}
	for _, board := range []string{own, copied} {
		if status := f.questionOn(board, id).Props["status"]; status != "open" {
			t.Fatalf("the ambiguous update answered the question on %s", board)
		}
	}

	scoped := map[string]any{"id": id, "board": own, "rev": 1.0, "props": answering("")}
	if got := f.result("object.update", scoped)["object"].(map[string]any); propsOf(got)["question"] != "Ship it?" {
		t.Fatalf("the update scoped to %s answered %v", own, propsOf(got)["question"])
	}
	if status := f.questionOn(own, id).Props["status"]; status != "answered" {
		t.Fatalf("the question on the named board is %v", status)
	}
	if copy := f.questionOn(copied, id); copy.Props["status"] != "open" || copy.Props["answer"] != nil {
		t.Fatalf("the update to %s changed the copy on %s: %v", own, copied, copy.Props)
	}
	code, message := errorOf(f.call("object.update", map[string]any{"id": "obj_nowhere", "board": own, "props": answering("")}))
	if code != "not_found" || !strings.Contains(message, own) {
		t.Fatalf("an object the named board lacks: %s: %s", code, message)
	}

	// Once one board holds the ID, a bare ID is the object there, as it always was.
	f.result("board.close", map[string]any{"board": copied})
	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"keep": true}})
	if keep := f.questionOn(own, id).Props["keep"]; keep != true {
		t.Fatalf("a bare ID on one board updated nothing: keep %v", keep)
	}
}

// The review of the answer path answered with 40 MiB of note: easld kept it, then ended the
// viewer's connection on the reply, and every board.get after. An update whose object would be
// too large to send is refused before it changes anything, and the connection that sent it,
// which follows the board, goes on.
func TestAnUpdateTooLargeToSendChangesNothingAndTheConnectionGoesOn(t *testing.T) {
	f := newFixture(t)
	id := f.ask(nil)["id"].(string)
	board := f.board.ID()
	dir, err := os.MkdirTemp("", "update-limit-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	srv, err := server.Listen(filepath.Join(dir, "s.sock"), f.router.Handle, f.router.Answer, f.router.Push)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(srv.Close)
	nc, err := net.Dial("unix", srv.Path())
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { nc.Close() })
	if err := nc.SetDeadline(time.Now().Add(time.Minute)); err != nil {
		t.Fatal(err)
	}
	lines := bufio.NewReader(nc)
	call := func(rpc string, method string, params map[string]any) map[string]any {
		t.Helper()
		wire, err := swiftjson.Encode(map[string]any{"id": rpc, "method": method, "params": params}, false, true)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := nc.Write(append(wire, '\n')); err != nil {
			t.Fatal(err)
		}
		for {
			line, err := lines.ReadBytes('\n')
			if err != nil {
				t.Fatalf("%s: the connection ended instead of answering: %v", method, err)
			}
			var message map[string]any
			if err := json.Unmarshal(line, &message); err != nil {
				t.Fatal(err)
			}
			if message["id"] == rpc {
				return message
			}
		}
	}
	subscribed := call("subscribe", "events.subscribe", map[string]any{"board": board, "events": []any{"object.updated"}})
	if subscribed["ok"] != true {
		t.Fatalf("events.subscribe: %v", subscribed)
	}
	note := strings.Repeat("a", 40<<20)
	reply := call("answer", "object.update", map[string]any{"id": id, "rev": 1.0, "props": answering(note)})
	failure, _ := reply["error"].(map[string]any)
	if reply["ok"] != false || failure["code"] != "too_large" {
		t.Fatalf("a 40 MiB note answered %v", failure)
	}
	if q := f.questionOn(board, id); q.Rev != 1 || q.Props["status"] != "open" || q.Props["answer"] != nil {
		t.Fatalf("the refused answer changed the question: rev %d, %v", q.Rev, q.Props["status"])
	}
	read := call("read", "board.get", map[string]any{"board": board})
	if read["ok"] != true {
		t.Fatalf("board.get after the refusal: %v", read["error"])
	}
	answered := call("again", "object.update", map[string]any{"id": id, "board": board, "rev": 1.0, "props": answering("short")})
	if answered["ok"] != true {
		t.Fatalf("a short answer after the refusal: %v", answered["error"])
	}
}

// Each object may fit, but not both in one board.get: the update that would make the board too
// large to read is refused, and one that grows nothing goes on whatever the board's size.
func TestAnUpdateThatWouldOutgrowItsBoardsReadChangesNothing(t *testing.T) {
	f := newFixture(t)
	first := f.ask(nil)["id"].(string)
	second := f.ask(nil)["id"].(string)
	half := strings.Repeat("b", 17<<20)
	f.result("object.update", map[string]any{"id": first, "props": answering(half)})
	code, message := errorOf(f.call("object.update", map[string]any{"id": second, "props": answering(half)}))
	if code != "too_large" || !strings.Contains(message, "board.get") {
		t.Fatalf("an update past what board.get can carry answered %s: %s", code, message)
	}
	if q := f.questionOn(f.board.ID(), second); q.Props["status"] != "open" {
		t.Fatalf("the refused update answered %s", second)
	}
	f.result("object.update", map[string]any{"id": second, "props": map[string]any{"question": "Still small"}})
	if got := f.result("board.get", map[string]any{}); len(got["objects"].([]any)) != 2 {
		t.Fatalf("board.get after the refusal: %v objects", len(got["objects"].([]any)))
	}
}

// copyOn writes a board file for root holding copies of objects, at their IDs: a board restored
// from another's file. Its ID.
func (f *fixture) copyOn(root string, objects ...model.Object) string {
	f.t.Helper()
	id := store.PathID(root)
	format := 3
	snap := &store.Snapshot{Format: &format, ID: id, Root: root, Revision: 5, Objects: objects}
	if err := f.router.reg.Store.Write(snap); err != nil {
		f.t.Fatal(err)
	}
	return id
}

// The review of the answer path filled an object to what easld can send, was refused a byte more,
// then grew it further with a short title edit, as only an update of over 64 KiB was measured; a
// create, an upsert's or a batch's, wasn't measured at all. Every write is measured as the
// object.get and board.get reply lines it leaves, however small it is, as JSON escapes it and
// UTF-8 writes it, and one past what easld can send is refused before anything changes.
func TestNoWriteGrowsAnObjectOrItsBoardPastWhatEasldSends(t *testing.T) {
	f := newFixture(t)
	limit := server.MaxPendingOutput
	tooLarge := func(what, method string, params map[string]any) {
		t.Helper()
		if code, message := errorOf(f.call(method, params)); code != "too_large" {
			t.Fatalf("%s answered %s: %s", what, code, message)
		}
		if n := len(f.board.Objects()); n != 0 {
			t.Fatalf("%s left %d objects on the board", what, n)
		}
	}
	tooLarge("a create past the limit once its quotes are escaped", "object.create",
		note(0, map[string]any{"markdown": "x", "title": strings.Repeat(`"`, limit/2+1)}))
	tooLarge("a create past the limit in bytes of UTF-8, not in characters", "object.create",
		note(0, map[string]any{"markdown": "x", "title": strings.Repeat("😀", limit/4+1)}))
	tooLarge("an upsert's create past the limit once its slashes are escaped", "object.upsert",
		map[string]any{"key": "big", "type": "note", "props": map[string]any{"markdown": "x", "title": strings.Repeat("/", limit/2+1)}})
	tooLarge("a batch's create past the limit", "object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.create", "params": note(0, map[string]any{"markdown": "small"})},
		map[string]any{"method": "object.create", "params": note(0, map[string]any{"markdown": "x", "title": strings.Repeat("é", limit/2+1)})},
	}})
	half := note(0, map[string]any{"markdown": "x", "title": strings.Repeat("h", limit/2)})
	tooLarge("a batch of creates that fit alone but not in one board.get", "object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.create", "params": half},
		map[string]any{"method": "object.create", "params": half},
	}})

	// Short of the limit, grown by small edits of another prop, 20 bytes of UTF-8 at a time: first
	// a note whose markdown fills its object.get while board.get lists its start alone, then
	// beside it one whose title fills board.get.
	for _, fill := range []struct {
		prop, limit string
		short       int
	}{{"markdown", "object.get", 600}, {"title", "board.get", 2100}} {
		props := map[string]any{fill.prop: strings.Repeat("f", limit-fill.short)}
		field, value := "title", ""
		if fill.prop == "title" {
			field, value = "markdown", "x"
			props[field] = value
		}
		id := idOf(f.result("object.create", note(0, props)))
		refused := ""
		for range 60 {
			code, message := errorOf(f.call("object.update", map[string]any{"id": id, "props": map[string]any{field: value + strings.Repeat("é", 10)}}))
			if code == "too_large" {
				refused = message
				break
			}
			if code != "" {
				t.Fatalf("a small update answered %s: %s", code, message)
			}
			value += strings.Repeat("é", 10)
		}
		if !strings.Contains(refused, fill.limit) {
			t.Fatalf("60 small updates of a note's %s beside its %s: %q, not past the limit of %s", field, fill.prop, refused, fill.limit)
		}
		n, reply := f.line("object.get", map[string]any{"id": id})
		if propsOf(reply["result"].(map[string]any)["object"].(map[string]any))[field] != value {
			t.Fatal("the refused update changed the object")
		}
		if n > limit {
			t.Fatalf("object.get sends a %d-byte line, past %d", n, limit)
		}
		if n, _ := f.line("board.get", map[string]any{}); n > limit {
			t.Fatalf("board.get sends a %d-byte line, past %d", n, limit)
		}
	}
	code, _ := errorOf(f.call("object.create", note(0, map[string]any{"markdown": "one more"})))
	if code != "too_large" || len(f.board.Objects()) != 2 {
		t.Fatalf("a create on the full board answered %q, leaving %d objects", code, len(f.board.Objects()))
	}
}

// The review of the answer path batched a layout.place on one board, of a tile that another open
// board, restored from its file, held a copy of: it was taken from the other board. Every op of a
// batch, layout and delete too, acts on the batch's board alone, whatever else is open.
func TestEveryOpOfABatchActsOnItsBoardAlone(t *testing.T) {
	f := newFixture(t)
	shape := func(x float64) string {
		return idOf(f.result("object.create", map[string]any{"type": "shape", "props": map[string]any{"kind": "rect"},
			"frame": map[string]any{"x": x, "y": 0.0, "w": 100.0, "h": 80.0}}))
	}
	moved, anchor, stacked, gone := shape(0), shape(1000), shape(2000), shape(3000)
	own := f.board.ID()
	var originals []model.Object
	for _, o := range f.board.Objects() {
		originals = append(originals, o)
	}
	root := filepath.Join(t.TempDir(), "restored")
	if err := os.MkdirAll(root, 0o755); err != nil {
		t.Fatal(err)
	}
	copied := f.copyOn(root, originals...)
	f.result("board.open", map[string]any{"root": root})
	frames := func(board string) map[string]model.Frame {
		b, _ := f.router.reg.Board(board)
		out := map[string]model.Frame{}
		for id, o := range b.Objects() {
			out[id] = o.Frame
		}
		return out
	}
	for _, scope := range []string{own, copied} {
		other := map[string]string{own: copied, copied: own}[scope]
		untouched, before := frames(other), frames(scope)
		f.result("object.batch", map[string]any{"board": scope, "ops": []any{
			map[string]any{"method": "layout.place", "params": map[string]any{"id": moved, "near": anchor, "side": "below", "gap": 10.0}},
			map[string]any{"method": "layout.stack", "params": map[string]any{"ids": []any{anchor, stacked}, "origin": map[string]any{"x": 500.0, "y": 500.0}}},
			map[string]any{"method": "layout.translate", "params": map[string]any{"ids": []any{stacked}, "dx": 7.0, "dy": 3.0}},
			map[string]any{"method": "layout.grid", "params": map[string]any{"cells": []any{
				map[string]any{"id": gone, "row": 0.0, "col": 0.0}, map[string]any{"id": moved, "row": 0.0, "col": 1.0},
			}}},
			map[string]any{"method": "object.delete", "params": map[string]any{"id": gone}},
		}})
		after := frames(scope)
		if _, ok := after[gone]; ok {
			t.Fatalf("the batch on %s left %s there", scope, gone)
		}
		for _, id := range []string{moved, anchor, stacked} {
			if after[id] == before[id] {
				t.Errorf("the batch on %s didn't move %s there", scope, id)
			}
		}
		if now := frames(other); len(now) != len(untouched) || now[moved] != untouched[moved] ||
			now[anchor] != untouched[anchor] || now[stacked] != untouched[stacked] {
			t.Fatalf("the batch on %s changed %s: %v, was %v", scope, other, now, untouched)
		}
	}
}

// The review of the answer path upserted a code tile by its key, naming no board, while a board
// restored from its board's file held a copy: the caption changed, but its range stayed on line 1,
// as the write-back looked for the tile without the board that the upsert resolved. It re-anchors
// the tile the upsert wrote, there.
func TestAnUpsertReanchorsTheCodeTileOnTheBoardItResolved(t *testing.T) {
	f := newFixture(t)
	other := filepath.Join(t.TempDir(), "restored")
	if err := os.MkdirAll(other, 0o755); err != nil {
		t.Fatal(err)
	}
	for _, root := range []string{f.board.Root(), other} {
		if err := os.WriteFile(filepath.Join(root, "inside.rs"), []byte("inside anchor\ninside second\n"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	upsert := codeAnchorCreate(map[string]any{"path": "inside.rs", "range": model.LineRange{Start: 1, End: 1}.JSON()})
	upsert["key"] = "code-key"
	id := idOf(f.result("object.upsert", upsert))
	own := f.board.ID()
	copied := f.copyOn(other, f.questionOn(own, id))
	f.result("board.open", map[string]any{"root": other})
	for _, root := range []string{f.board.Root(), other} {
		if err := os.WriteFile(filepath.Join(root, "inside.rs"), []byte("inserted\ninside anchor\ninside second\n"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	upsert["props"] = map[string]any{"caption": "refresh"}
	f.result("object.upsert", upsert)
	tile, copy := f.questionOn(own, id), f.questionOn(copied, id)
	if tile.Props["caption"] != "refresh" || !model.Equal(tile.Props["range"], model.LineRange{Start: 2, End: 2}.JSON()) {
		t.Fatalf("the upserted tile on %s: caption %v, range %v, not on line 2", own, tile.Props["caption"], tile.Props["range"])
	}
	if copy.Props["caption"] != nil || !model.Equal(copy.Props["range"], model.LineRange{Start: 1, End: 1}.JSON()) {
		t.Fatalf("the upsert to %s changed the copy on %s: %v", own, copied, copy.Props)
	}
}

// The desktop editor reads a long note whole with object.get, as board.get lists only its first
// 400 characters, while a board restored from its board's file holds a copy at the same ID and
// revision whose listing matches: the bare ID read whichever board sorted first. A read that names
// its board reads the note there alone, with that note's fences and graph, as object.find by key
// does; a board that lacks the ID or isn't open is not_found, never the copy.
func TestAnObjectGetReadsOnlyTheOpenBoardItNames(t *testing.T) {
	f := newFixture(t)
	prefix := strings.Repeat("Long note. ", 40)[:400]
	tails := map[string]string{}
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": prefix + " the first tail", "key": "long"})))
	target := idOf(f.result("object.create", note(500, map[string]any{"markdown": "target"})))
	arrow := idOf(f.result("object.create", map[string]any{"type": "arrow", "props": map[string]any{
		"from": map[string]any{"object": id}, "to": map[string]any{"object": target},
	}}))
	own := f.board.ID()
	tails[own] = " the first tail"
	other := filepath.Join(t.TempDir(), "restored")
	if err := os.MkdirAll(other, 0o755); err != nil {
		t.Fatal(err)
	}
	twin := f.questionOn(own, id)
	twin.Props = model.Merge(twin.Props, map[string]any{"markdown": prefix + " the copy's tail\n\n```rs file=inside.rs#L1\n```\n"}).(map[string]any)
	copied := f.copyOn(other, twin)
	tails[copied] = " the copy's tail\n\n```rs file=inside.rs#L1\n```\n"
	f.result("board.open", map[string]any{"root": other})
	if a, b := f.questionOn(own, id), f.questionOn(copied, id); a.Rev != b.Rev || b.Props["markdown"] != prefix+tails[copied] {
		t.Fatalf("the copy on %s: rev %d (own %d), markdown %q", copied, b.Rev, a.Rev, b.Props["markdown"])
	}
	listed := func(board string) any {
		for _, o := range f.result("board.get", map[string]any{"board": board})["objects"].([]any) {
			if o := o.(map[string]any); o["id"] == id {
				return propsOf(o)["markdown"]
			}
		}
		return nil
	}
	if a, b := listed(own), listed(copied); a != prefix+"…" || b != a {
		t.Fatalf("the listings differ past the prefix: %q and %q", a, b)
	}

	for board, tail := range tails {
		for _, as := range []string{"raw", "graph"} {
			got := f.result("object.get", map[string]any{"id": id, "board": board, "as": as})
			if markdown := propsOf(got["object"].(map[string]any))["markdown"]; markdown != prefix+tail {
				t.Fatalf("object.get on %s read %q", board, markdown)
			}
			if fences, _ := got["fences"].([]any); len(fences) != map[string]int{own: 0, copied: 1}[board] {
				t.Fatalf("object.get on %s: the fences of another note: %v", board, fences)
			}
			if as == "graph" {
				out, _ := got["graph"].(map[string]any)["arrowsOut"].([]any)
				if want := map[string]int{own: 1, copied: 0}[board]; len(out) != want || (want == 1 && out[0].(map[string]any)["arrow"] != arrow) {
					t.Fatalf("object.get on %s: the graph of another board: %v", board, out)
				}
			}
		}
		found := f.result("object.find", map[string]any{"board": board, "key": "long"})
		if markdown := propsOf(found["object"].(map[string]any))["markdown"]; markdown != prefix+tail {
			t.Fatalf("object.find on %s read %q", board, markdown)
		}
		if fences, _ := found["fences"].([]any); len(fences) != map[string]int{own: 0, copied: 1}[board] {
			t.Fatalf("object.find on %s: the fences of another note: %v", board, fences)
		}
	}

	// Without board, the read is what it always was: the open board that sorts first.
	first, _ := f.router.reg.Containing(id)
	if markdown := propsOf(f.result("object.get", map[string]any{"id": id})["object"].(map[string]any))["markdown"]; markdown != prefix+tails[first.ID()] {
		t.Fatalf("a bare object.get read %q, not the note on %s", markdown, first.ID())
	}

	only := idOf(f.result("object.create", map[string]any{"board": copied, "type": "note", "props": map[string]any{"markdown": "only on the copy"}}))
	for _, params := range []map[string]any{
		{"id": only, "board": own},
		{"id": id, "board": "brd_notopen"},
		{"id": id, "board": ""},
	} {
		if code, message := errorOf(f.call("object.get", params)); code != "not_found" || !strings.Contains(message, "board") {
			t.Fatalf("object.get %v: %s: %s", params, code, message)
		}
	}
	for _, board := range []any{42.0, nil, true, map[string]any{"id": own}} {
		if message := f.refused("object.get", map[string]any{"id": id, "board": board}); message != "board must be a board id" {
			t.Fatalf("object.get with board %v: %s", board, message)
		}
	}
}
