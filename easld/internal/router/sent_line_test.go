package router

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/server"
	"github.com/twaldin/easl/easld/internal/session"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// replyID is a request id whose JSON takes board.ReplyIDLimit bytes: the longest a write leaves
// room for in a board.get's or object.get's reply.
var replyID = strings.Repeat("q", board.ReplyIDLimit-2)

// line is the line easld sends, newline included, as its reply to method with params under
// replyID, and that reply.
func (f *fixture) line(method string, params map[string]any) (int, map[string]any) {
	f.t.Helper()
	reply := f.router.HandleConn(map[string]any{"id": replyID, "method": method, "params": params}, f.conn)
	data, err := swiftjson.Encode(reply, false, true)
	if err != nil {
		f.t.Fatal(err)
	}
	return len(data) + 1, reply.(map[string]any)
}

// boardLine is board.get's longest line on board as a write measures it: as easld sends it to
// replyID, `changed` since before any object changed included.
func (f *fixture) boardLine(board string) int {
	f.t.Helper()
	n, _ := f.line("board.get", map[string]any{"board": board, "since": -1.0})
	return n
}

// stamped has board's writes stamped at one time, so that a write adds what it writes and no more.
func (f *fixture) stamped(board string) {
	f.t.Helper()
	b, ok := f.router.reg.Board(board)
	if !ok {
		f.t.Fatalf("board %s is not open", board)
	}
	at := time.Date(2026, 12, 12, 9, 30, 0, 250_000_000, time.UTC)
	b.Clock = func() time.Time { return at }
}

// twin opens a second board whose root is as long as the fixture's, with files written in both
// roots and both boards' writes stamped at one time: the same writes on both send lines as long.
func (f *fixture) twin(files map[string]string) string {
	f.t.Helper()
	other, root := f.openBoard("root")
	if len(root) != len(f.board.Root()) {
		f.t.Fatalf("the twin's root %s isn't as long as %s", root, f.board.Root())
	}
	for _, dir := range []string{f.board.Root(), root} {
		for name, content := range files {
			if err := os.WriteFile(filepath.Join(dir, name), []byte(content), 0o644); err != nil {
				f.t.Fatal(err)
			}
		}
	}
	f.stamped(f.board.ID())
	f.stamped(other)
	f.unlimited(other)
	return other
}

func requireTooLarge(t *testing.T, reply map[string]any, within string) string {
	t.Helper()
	code, message := errorOf(reply)
	if code != "too_large" || !strings.Contains(message, within) {
		t.Fatalf("answered %s: %s, not too_large past %s", code, message, within)
	}
	return message
}

// The review of the answer path filled a board with an ask and a note short of what easld sends
// by 200 KiB, and marked the note with a 128 KiB attention message: the answer with a 100 KiB note
// was taken, as only the objects were counted, and board.get grew from 33,481,567 to 33,584,082
// bytes, past the 33,554,432 easld can send. board.get is measured as the line it sends,
// attention and all, and the answer is refused.
func TestTheReviewsAnswerPastBoardGetWithAttentionIsRefused(t *testing.T) {
	f := newFixture(t)
	ask := f.ask(nil)["id"].(string)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "x", "title": strings.Repeat("t", server.MaxPendingOutput-200<<10)})))
	f.result("view.attention", map[string]any{"id": id, "message": strings.Repeat("m", 128<<10)})
	before, _ := f.line("board.get", map[string]any{})
	message := requireTooLarge(t, f.call("object.update", map[string]any{"id": ask, "rev": 1.0, "props": answering(strings.Repeat("a", 100<<10))}), "board.get")
	if after, _ := f.line("board.get", map[string]any{}); after != before || f.questionOn(f.board.ID(), ask).Props["status"] != "open" {
		t.Fatalf("the refused answer changed the board: %d bytes, was %d", after, before)
	}
	t.Logf("board.get with the 128 KiB marker: %d bytes; the 100 KiB answer: %s", before, message)
}

// board.get is measured as the line it sends to the byte: its objects, its attention, its fields,
// and the reply around them. A write that fills it exactly goes on, a byte more is refused, and an
// attention message is measured as a write is.
func TestBoardGetIsMeasuredToTheByteWithAttention(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	ask := f.ask(nil)["id"].(string)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "x", "title": "t"})))
	message := strings.Repeat("look/", 200)
	f.result("view.attention", map[string]any{"id": id, "message": message})
	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"title": "t"}})
	limit := f.boardLine(board) + 20
	f.limited(board, limit)
	// `/` and é take two bytes, \x01 six, 😀 four.
	title := "t/é\x01😀abcdef"
	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"title": title}})
	if got := f.boardLine(board); got != limit {
		t.Fatalf("board.get filled to a %d-byte line, not %d", got, limit)
	}
	requireTooLarge(t, f.call("object.update", map[string]any{"id": id, "props": map[string]any{"title": title + "a"}}), "board.get")
	requireTooLarge(t, f.call("view.attention", map[string]any{"id": id, "message": message + "!"}), "board.get")
	if got, rev := f.boardLine(board), f.questionOn(board, id).Rev; got != limit || rev != 3 {
		t.Fatalf("the refused writes left a %d-byte line, the note at rev %d", got, rev)
	}
	f.result("view.attention", map[string]any{"id": id, "message": message[1:]})
	requireTooLarge(t, f.call("object.update", map[string]any{"id": ask, "rev": 1.0, "props": answering("")}), "board.get")
	if got := f.boardLine(board); got != limit-1 {
		t.Fatalf("a shorter marker left a %d-byte line, not %d", got, limit-1)
	}
}

// object.get is measured as the line it sends to the byte, its note's fences, read from their
// files, included: a markdown edit that fills it exactly goes on, a byte more is refused.
func TestObjectGetIsMeasuredToTheByteWithFences(t *testing.T) {
	f := newFixture(t)
	twin := f.twin(map[string]string{"a.go": "package a\n\nfunc A() {}\n"})
	fence := func(line int) string {
		return "```go file=a.go lines=" + string(rune('0'+line)) + "-" + string(rune('0'+line)) + "\n```\n"
	}
	pad := strings.Repeat("padding beyond what board.get lists\n", 30)
	markdown := fence(1) + pad
	ids := map[string]string{}
	for _, b := range []string{f.board.ID(), twin} {
		ids[b] = idOf(f.result("object.create", map[string]any{"board": b, "type": "note", "props": map[string]any{"markdown": markdown}, "frame": map[string]any{"x": 0.0, "y": 0.0, "w": 200.0, "h": 100.0}}))
		f.result("object.update", map[string]any{"id": ids[b], "board": b, "props": map[string]any{"markdown": markdown}})
	}
	grown := markdown + fence(3)
	f.result("object.update", map[string]any{"id": ids[twin], "board": twin, "props": map[string]any{"markdown": grown}})
	limit, reply := f.line("object.get", map[string]any{"id": ids[twin]})
	if fences := reply["result"].(map[string]any)["fences"].([]any); len(fences) != 2 {
		t.Fatalf("the twin's object.get has fences %v", fences)
	}
	f.limited(f.board.ID(), limit)
	own := ids[f.board.ID()]
	f.result("object.update", map[string]any{"id": own, "props": map[string]any{"markdown": grown}})
	if got, _ := f.line("object.get", map[string]any{"id": own}); got != limit {
		t.Fatalf("object.get filled to a %d-byte line, not %d", got, limit)
	}
	requireTooLarge(t, f.call("object.update", map[string]any{"id": own, "props": map[string]any{"markdown": grown + "x"}}), "object.get")
	// A fence more is past it too, in markdown as long.
	another := fence(1) + fence(2) + pad[len(fence(2)):] + fence(3)
	if len(another) != len(grown) {
		t.Fatalf("the markdown with a fence more is %d bytes, not %d", len(another), len(grown))
	}
	requireTooLarge(t, f.call("object.update", map[string]any{"id": own, "props": map[string]any{"markdown": another}}), "object.get")
	if got, _ := f.line("object.get", map[string]any{"id": own}); got != limit {
		t.Fatalf("the refused edits left a %d-byte line, not %d", got, limit)
	}
}

// The review of the answer path wrote a note of 15,000 file fences, 33,485,020 bytes as an object:
// object.get added its fences and sent 33,569,655 bytes, past the 33,554,432 easld can send. A
// note is measured with the fences object.get adds to it, and that one is refused.
func TestTheReviewsNoteOf15000FencesIsRefused(t *testing.T) {
	f := newFixture(t)
	if err := os.WriteFile(filepath.Join(f.board.Root(), "x.txt"), []byte("alpha\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	// Anchored as written, so the create keeps them as they are.
	fences := strings.Repeat("```txt file=x.txt lines=1-1 anchor=alpha\nalpha\n```\n", 15000)
	markdown := fences + strings.Repeat("p", server.MaxPendingOutput-120<<10-len(fences))
	message := requireTooLarge(t, f.call("object.create", note(0, map[string]any{"markdown": markdown})), "object.get")
	if n := len(f.board.Objects()); n != 0 {
		t.Fatalf("the refused note left %d objects", n)
	}
	// The same markdown without its fences fits.
	plain := idOf(f.result("object.create", note(0, map[string]any{"markdown": strings.Repeat("p", len(markdown))})))
	n, _ := f.line("object.get", map[string]any{"id": plain})
	t.Logf("a %d-byte note of 15,000 fences: %s; without them object.get is %d bytes", len(markdown), message, n)
}

// The review of the answer path created a code tile with a 33,484,800-byte title on a 128 KiB
// source line: its anchor, written back after the create, made board.get 33,616,360 bytes and
// object.get 33,616,236, past the 33,554,432 easld can send. The write-back is measured with the
// write, and the create refused, leaving nothing.
func TestACodeTilesAnchorWriteBackIsMeasuredWithItsWrite(t *testing.T) {
	f := newFixture(t)
	line := strings.Repeat("x", 128<<10)
	if err := os.WriteFile(filepath.Join(f.board.Root(), "big.rs"), []byte(line+"\nfn main() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	create := codeAnchorCreate(map[string]any{"path": "big.rs", "range": model.LineRange{Start: 1, End: 1}.JSON(), "caption": strings.Repeat("c", 33484800)})
	message := requireTooLarge(t, f.call("object.create", create), "object.get")
	if n := len(f.board.Objects()); n != 0 || f.board.Revision() != 0 {
		t.Fatalf("the refused create left %d objects at revision %d", n, f.board.Revision())
	}
	t.Logf("a 33,484,800-byte caption on a 128 KiB line: %s", message)

	// Exactly: the create fits a line as long as its twin's, write-back and all, and not a byte less.
	twin := f.twin(map[string]string{"small.rs": strings.Repeat("y", 300) + "\nfn main() {}\n"})
	small := codeAnchorCreate(map[string]any{"path": "small.rs", "range": model.LineRange{Start: 1, End: 1}.JSON(), "caption": strings.Repeat("c", 5000)})
	small["board"] = twin
	twinID := idOf(f.result("object.create", small))
	objectLine, _ := f.line("object.get", map[string]any{"id": twinID})
	boardLine := f.boardLine(twin)
	if anchor := f.questionOn(twin, twinID).Props["anchor"]; anchor != strings.Repeat("y", 300) {
		t.Fatalf("the twin's anchor is %v", anchor)
	}
	delete(small, "board")
	full := max(objectLine, boardLine)
	for _, limit := range []int{full - 1, full} {
		f.limited(f.board.ID(), limit)
		reply := f.call("object.create", small)
		if limit < full {
			requireTooLarge(t, reply, ".get")
			if n := len(f.board.Objects()); n != 0 {
				t.Fatalf("the refused create left %d objects", n)
			}
			continue
		}
		if reply["ok"] != true {
			t.Fatalf("a create filling the line answered %v", reply["error"])
		}
		got, _ := f.line("object.get", map[string]any{"id": idOf(reply["result"].(map[string]any))})
		if got != objectLine || f.boardLine(f.board.ID()) != boardLine {
			t.Fatalf("the anchored tile's object.get is %d bytes and board.get %d, its twin's %d and %d", got, f.boardLine(f.board.ID()), objectLine, boardLine)
		}
	}
}

// A question whose image paths the host refuses carries those warnings in the create reply.
// The warnings are measured with the write: a reply that fits without them and not with them
// is refused, and the question is not posted.
func TestRefusedImageWarningsAreMeasuredBeforeTheQuestionIsPosted(t *testing.T) {
	f := newFixture(t)
	twin := f.twin(nil)
	ask := func(board string) map[string]any {
		return map[string]any{
			"board": board,
			"type":  "question",
			"frame": map[string]any{"x": 10.0, "y": 20.0, "w": 460.0, "h": 294.0},
			"props": questionProps(map[string]any{"context": []any{
				map[string]any{"path": "../outside-a.png"},
				map[string]any{"path": "../outside-b.png"},
			}}),
		}
	}
	full, measured := f.line("object.create", ask(twin))
	if measured["ok"] != true {
		t.Fatalf("twin create: %v", measured["error"])
	}
	result := measured["result"].(map[string]any)
	if warnings, _ := result["warnings"].([]any); len(warnings) != 2 {
		t.Fatalf("twin warnings %v", result["warnings"])
	}
	bare := map[string]any{}
	for k, v := range result {
		if k != "warnings" {
			bare[k] = v
		}
	}
	if unwarned := lineLen(okReply(replyID, bare)); unwarned > full-1 {
		t.Fatalf("unwarned reply is %d bytes, not under the warned %d-byte line", unwarned, full)
	}
	board := f.board.ID()
	revision := f.board.Revision()
	events := &conn{}
	f.on(events, "events.subscribe", map[string]any{"board": board, "events": []any{"object.created"}})
	heard := len(events.messages())
	f.limited(board, full-1)
	_, refused := f.line("object.create", ask(board))
	requireTooLarge(t, refused, "reply")
	if f.board.Revision() != revision || len(f.board.Objects()) != 0 {
		t.Fatalf("refused create left revision %d and %d objects", f.board.Revision(), len(f.board.Objects()))
	}
	if got := events.messages(); len(got) != heard {
		t.Fatalf("refused create was heard: %v", got[heard:])
	}
	f.limited(board, full)
	n, reply := f.line("object.create", ask(board))
	if reply["ok"] != true || n != full {
		t.Fatalf("exact-limit create answered %v in %d bytes, want the %d-byte reply", reply["error"], n, full)
	}
}

// The review of the answer path moved a group's member without growing it, on a board at what
// board.get can send: the group re-fit around it, and grew board.get past it. A move is measured
// with the re-fit it makes, and refused, leaving both where they were.
func TestAGroupRefitIsMeasuredWithTheMoveThatMadeIt(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	child := idOf(f.result("object.create", map[string]any{"type": "shape", "props": map[string]any{"kind": "rect"}, "frame": map[string]any{"x": 1000.0, "y": 1000.0, "w": 100.0, "h": 80.0}}))
	group := idOf(f.result("object.create", map[string]any{"type": "group", "props": map[string]any{"members": []any{child}}}))
	// Moved once, so both carry who moved them.
	f.result("object.update", map[string]any{"id": child, "frame": map[string]any{"x": 1001.0}})
	pad := 1001.0 - f.questionOn(board, group).Frame.X
	// A move that keeps the member's x as long, and lengthens the group's.
	x := 0.0
	for candidate := 1000.0; candidate < 10000; candidate++ {
		if len(swiftjson.Number(candidate)) == 4 && len(swiftjson.Number(candidate-pad)) > len(swiftjson.Number(1001-pad)) {
			x = candidate
			break
		}
	}
	if x == 0 {
		t.Fatalf("no move lengthens a group padded by %v", pad)
	}
	limit := f.boardLine(board)
	f.limited(board, limit)
	groupBefore, childBefore := f.questionOn(board, group), f.questionOn(board, child)
	requireTooLarge(t, f.call("object.update", map[string]any{"id": child, "frame": map[string]any{"x": x}}), "board.get")
	if g, c := f.questionOn(board, group), f.questionOn(board, child); g.Frame != groupBefore.Frame || c.Frame != childBefore.Frame || g.Rev != groupBefore.Rev || c.Rev != childBefore.Rev {
		t.Fatalf("the refused move left the group at %v rev %d, the member at %v rev %d", g.Frame, g.Rev, c.Frame, c.Rev)
	}
	grown := len(swiftjson.Number(x-pad)) - len(swiftjson.Number(1001-pad))
	f.limited(board, limit+grown)
	f.result("object.update", map[string]any{"id": child, "frame": map[string]any{"x": x}})
	if got := f.boardLine(board); got != limit+grown {
		t.Fatalf("the move and its re-fit left a %d-byte line, not %d", got, limit+grown)
	}
}

// The review of the answer path put a marker on a tile, then batched its delete with a create too
// large to send: the batch was refused, but the tile came back without its marker, and the
// board's and the tile's revisions moved from 1 to 2. A refused batch changes nothing, and is
// never heard.
func TestARefusedBatchPutsBackItsAttentionAndRevisions(t *testing.T) {
	f := newFixture(t)
	tile := idOf(f.result("object.create", map[string]any{"type": "shape", "props": map[string]any{"kind": "rect"}, "frame": map[string]any{"x": 0.0, "y": 0.0, "w": 100.0, "h": 80.0}}))
	f.result("view.attention", map[string]any{"id": tile, "message": "look here"})
	events := &conn{}
	f.on(events, "events.subscribe", map[string]any{"board": f.board.ID()})
	marked := f.result("board.get", map[string]any{})["attention"]
	history := len(f.result("board.history", map[string]any{})["entries"].([]any))
	heard := len(events.messages())
	requireTooLarge(t, f.call("object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.delete", "params": map[string]any{"id": tile}},
		map[string]any{"method": "object.create", "params": note(0, map[string]any{"markdown": "x", "title": strings.Repeat("x", server.MaxPendingOutput)})},
	}}), "object.get")
	got := f.result("board.get", map[string]any{})
	if !model.Equal(got["attention"], marked) || got["revision"] != 1.0 || f.questionOn(f.board.ID(), tile).Rev != 1 {
		t.Fatalf("the refused batch left attention %v, revision %v, the tile at rev %d", got["attention"], got["revision"], f.questionOn(f.board.ID(), tile).Rev)
	}
	if n := len(f.result("board.history", map[string]any{})["entries"].([]any)); n != history || len(events.messages()) != heard {
		t.Fatalf("the refused batch logged %d entries, was %d, and was heard: %v", n, history, events.messages()[heard:])
	}
}

// The review of the answer path batched two one-letter title edits of a note of 17 MiB: both
// were taken, though the reply carried the note twice, 35,652,162 bytes, and easld ended the
// connection rather than send it. A batch whose reply can't be sent is refused before it changes
// anything.
func TestABatchWhoseReplyCantBeSentChangesNothing(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": strings.Repeat("m", 17<<20)})))
	revision := f.board.Revision()
	message := requireTooLarge(t, f.call("object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.update", "params": map[string]any{"id": id, "props": map[string]any{"title": "A"}}},
		map[string]any{"method": "object.update", "params": map[string]any{"id": id, "props": map[string]any{"title": "B"}}},
	}}), "reply")
	if o := f.questionOn(f.board.ID(), id); o.Rev != 1 || o.Props["title"] != nil || f.board.Revision() != revision {
		t.Fatalf("the refused batch left the note at rev %d titled %v, the board at revision %d", o.Rev, o.Props["title"], f.board.Revision())
	}
	t.Logf("two title edits of a 17 MiB note: %s", message)
	// One edit's reply carries it once, and is sent.
	n, reply := f.line("object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.update", "params": map[string]any{"id": id, "props": map[string]any{"title": "B"}}},
	}})
	if reply["ok"] != true || n > server.MaxPendingOutput {
		t.Fatalf("a batch of one edit answered %v in a %d-byte line", reply["error"], n)
	}
}

// The review of the answer path sent an answer naming an earlier opening of a board restored
// without the question: easld answered not_found, where the schema promises conflict. An opening
// that has closed is a conflict, whatever the board holds now.
func TestAStaleOpeningIsAConflictEvenForAnIDTheBoardNoLongerHolds(t *testing.T) {
	f := newFixture(t)
	id := f.ask(nil)["id"].(string)
	board, root := f.board.ID(), f.board.Root()
	first := f.openOn(board)
	f.result("board.close", map[string]any{"board": board})
	f.copyOn(root)
	f.result("board.open", map[string]any{"root": root})
	second := f.openOn(board)
	code, message := errorOf(f.call("object.update", map[string]any{"id": id, "board": board, "opening": first, "rev": 1.0, "props": answering("")}))
	if code != "conflict" || !strings.Contains(message, first) {
		t.Fatalf("a stale opening for an ID the board lacks answered %s: %s", code, message)
	}
	if code, _ := errorOf(f.call("object.update", map[string]any{"id": id, "board": board, "opening": second, "rev": 1.0, "props": answering("")})); code != "not_found" {
		t.Fatalf("the current opening for an ID the board lacks answered %s", code)
	}
}

// The review of the answer path batched two title edits of a note already past what object.get
// can send: both were taken, and the batch answered in a 6,684-byte line against a 3,417-byte
// limit, though a note past the line only lets it go on when it doesn't grow. That holds for the
// note alone: a reply past the line is never sent, and the batch is refused.
func TestAReplyPastTheLineIsRefusedHoweverLongWhatItCarriesWas(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": strings.Repeat("m", 3000), "title": "A"})))
	edit := func(title string) map[string]any {
		return map[string]any{"id": id, "props": map[string]any{"title": title}}
	}
	f.result("object.update", edit("B"))
	n, _ := f.line("object.get", map[string]any{"id": id})
	f.limited(board, n-1)
	requireTooLarge(t, f.call("object.batch", map[string]any{"ops": []any{
		map[string]any{"method": "object.update", "params": edit("C")},
		map[string]any{"method": "object.update", "params": edit("D")},
	}}), "reply")
	if o := f.questionOn(board, id); o.Rev != 2 || o.Props["title"] != "B" {
		t.Fatalf("the refused batch left the note at rev %d titled %v", o.Rev, o.Props["title"])
	}
	// The note past the line, which an edit doesn't grow, takes it, its reply sent.
	size, reply := f.line("object.update", edit("E"))
	if reply["ok"] != true || size > n-1 {
		t.Fatalf("an edit that grows nothing answered %v in a %d-byte line", reply["error"], size)
	}
}

// The review of the answer path moved the line a note's fence is anchored to further down its
// file: the note's object.get grew from 2,114 to 2,151 bytes with no write to it, and a title edit
// then passed a 2,152-byte limit and left a 2,188-byte line. What object.get reads of files is read
// again for each write of an object that reads any, and that edit is refused.
func TestFencesAreReadAgainFromTheirFilesForEachWrite(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	path := filepath.Join(f.board.Root(), "x.txt")
	if err := os.WriteFile(path, []byte("alpha\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	markdown := "```txt file=x.txt lines=1-1 anchor=alpha\nalpha\n```\n" + strings.Repeat("n", 1500)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": markdown, "title": "A"})))
	edit := func(title string) map[string]any {
		return map[string]any{"id": id, "props": map[string]any{"title": title}}
	}
	f.result("object.update", edit("B"))
	before, _ := f.line("object.get", map[string]any{"id": id})
	if err := os.WriteFile(path, []byte(strings.Repeat("different\n", 15)+"alpha\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	moved, _ := f.line("object.get", map[string]any{"id": id})
	if moved <= before {
		t.Fatalf("the fence's line moving left object.get at %d bytes, was %d", moved, before)
	}
	f.limited(board, moved+1)
	requireTooLarge(t, f.call("object.update", edit(strings.Repeat("x", moved-before+1))), "object.get")
	if got, _ := f.line("object.get", map[string]any{"id": id}); got != moved {
		t.Fatalf("the refused edit left object.get at %d bytes, not %d", got, moved)
	}
	f.result("object.update", edit("BB"))
	if got, _ := f.line("object.get", map[string]any{"id": id}); got != moved+1 {
		t.Fatalf("an edit filling the line left object.get at %d bytes, not %d", got, moved+1)
	}
}

// The review of the answer path filled board.get to exactly the 33,554,432 bytes easld can send
// for a 128-byte request id, and the write was refused as 33,554,447: its revision was counted 16
// digits wide. An arrow's frame counted as wide as numbers get, and every viewer's composer
// receipts counted together, were bounds too. Past the line as counted, the line is measured
// again exactly: a write that fills board.get's longest line to the byte goes on, and a byte
// more is refused.
func TestBoardGetsLongestLineIsMeasuredExactlyAtTheLine(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	terminal := idOf(f.result("object.create", map[string]any{"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": 0.0, "y": 400.0, "w": 300.0, "h": 200.0}}))
	a := idOf(f.result("object.create", note(0, map[string]any{"markdown": "x", "title": "t"})))
	c := idOf(f.result("object.create", note(600, map[string]any{"markdown": "x", "title": "t"})))
	f.result("object.create", map[string]any{"type": "arrow", "props": map[string]any{"from": map[string]any{"object": a}, "to": map[string]any{"object": c}}, "frame": map[string]any{"x": 0.0, "y": 0.0, "w": 0.0, "h": 0.0}})
	// Two viewers' composer prompts mention a note, whose delete returns them: a receipt each,
	// the first viewer's longer.
	gone := idOf(f.result("object.create", note(1200, map[string]any{"markdown": "x", "title": "gone"})))
	for viewer, n := range map[string]int{"vw_viewer01": 8, "vw_viewer02": 2} {
		var mentions []model.Mention
		for i := range n {
			mentions = append(mentions, model.Mention{ID: fmt.Sprintf("men_%s_%04d", viewer, i), Target: map[string]any{"kind": "object", "object": gone}, Label: "ref", StagedAt: time.Now()})
		}
		f.board.QueueComposerPrompt("see these", terminal, mentions, false, viewer, time.Now())
	}
	f.result("object.delete", map[string]any{"id": gone})
	if len(f.board.ComposerReceipts("vw_viewer01")) != 1 || len(f.board.ComposerReceipts("vw_viewer02")) != 1 {
		t.Fatalf("the viewers' receipts are %v and %v", f.board.ComposerReceipts("vw_viewer01"), f.board.ComposerReceipts("vw_viewer02"))
	}
	longest := func() int {
		n, _ := f.line("board.get", map[string]any{"since": -1.0, "viewer": "vw_viewer01"})
		return n
	}
	f.result("object.update", map[string]any{"id": a, "props": map[string]any{"title": "t"}})
	limit := longest() + 20
	f.limited(board, limit)
	// `/` and é take two bytes, \x01 six, 😀 four.
	title := "t/é\x01😀abcdef"
	f.result("object.update", map[string]any{"id": a, "props": map[string]any{"title": title}})
	if got := longest(); got != limit {
		t.Fatalf("board.get filled to a %d-byte line, not %d", got, limit)
	}
	requireTooLarge(t, f.call("object.update", map[string]any{"id": a, "props": map[string]any{"title": title + "a"}}), "board.get")
	if got := longest(); got != limit {
		t.Fatalf("the refused write left a %d-byte line, not %d", got, limit)
	}
}

// The review of the answer path took a write that left board.get(since: 0) a 630-byte line against
// a 608-byte limit: board.get was measured without `since`. It is measured at its longest, the
// `changed` of a `since` before any object changed included.
func TestBoardGetSinceIsMeasured(t *testing.T) {
	f := newFixture(t)
	f.router.Owns = &session.Owner{Home: "/separate/terminal home"}
	board, _ := f.openBoard("owned")
	f.stamped(board)
	create := note(0, map[string]any{"markdown": "small"})
	create["board"] = board
	id := idOf(f.result("object.create", create))
	f.result("object.update", map[string]any{"board": board, "id": id, "props": map[string]any{"title": "X"}})
	limit := f.boardLine(board)
	f.limited(board, limit)
	requireTooLarge(t, f.call("object.update", map[string]any{"board": board, "id": id, "props": map[string]any{"title": "XY"}}), "board.get")
	if plain, _ := f.line("board.get", map[string]any{"board": board}); plain+1 > limit {
		t.Fatalf("board.get without since, %d bytes, has no room for the refused byte under %d", plain, limit)
	}
	if n, _ := f.line("board.get", map[string]any{"board": board, "since": 0.0}); n != limit {
		t.Fatalf("board.get(since: 0) is a %d-byte line, not %d", n, limit)
	}
}

// The review of the answer path deleted a note that a viewer's queued composer prompt mentioned
// 32 times, on a board at the line board.get can send: the delete was taken, and the receipt that
// returned the mentions to the viewer, added once it was, grew the viewer's board.get from 757 to
// 1,556 bytes. The receipts a write leaves are measured with it, and announced only once it goes
// on: that delete is refused, and leaves the prompt and its mentions as they were.
func TestTheReceiptsAWriteLeavesAreMeasuredWithIt(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	terminal := idOf(f.result("object.create", map[string]any{"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": 0.0, "y": 0.0, "w": 100.0, "h": 100.0}}))
	target := idOf(f.result("object.create", note(200, map[string]any{"markdown": "a"})))
	var mentions []model.Mention
	for i := range 32 {
		mentions = append(mentions, model.Mention{ID: fmt.Sprintf("men_%020d", i), Target: map[string]any{"kind": "object", "object": target}, Label: "ref", StagedAt: time.Now()})
	}
	f.board.QueueComposerPrompt("see these", terminal, mentions, false, "vw_viewer01", time.Now())
	viewers := func() int {
		n, _ := f.line("board.get", map[string]any{"since": -1.0, "viewer": "vw_viewer01"})
		return n
	}
	limit := viewers()
	f.limited(board, limit)
	events := &conn{}
	f.on(events, "events.subscribe", map[string]any{"board": board})
	heard := len(events.messages())
	requireTooLarge(t, f.call("object.delete", map[string]any{"id": target}), "board.get")
	if got := viewers(); got != limit || len(f.board.ComposerReceipts("vw_viewer01")) != 0 || len(events.messages()) != heard {
		t.Fatalf("the refused delete left the viewer's board.get at %d bytes, not %d, with receipts %v, and was heard: %v", got, limit, f.board.ComposerReceipts("vw_viewer01"), events.messages()[heard:])
	}
	f.questionOn(board, target)
	f.unlimited(board)
	f.result("object.delete", map[string]any{"id": target})
	if receipts := f.board.ComposerReceipts("vw_viewer01"); len(receipts) != 1 || len(receipts[0]["ids"].([]any)) != 32 {
		t.Fatalf("the delete returned %v to the viewer", receipts)
	}
}

// The review of the answer path batched two deletes of one note on a board at the line board.get
// can send: the second failed, and the first was reverted as the app reverts a failed batch, the
// note back at a revision of its own, which grew board.get from 554 to 587 bytes against a
// 569-byte limit. A reversion that would leave the board past the line is put back unheard, and
// the batch fails as it did; one that fits is heard as ever.
func TestAFailedBatchsReversionPastTheLineIsPutBackUnheard(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "a"})))
	deleteTwice := map[string]any{"ops": []any{
		map[string]any{"method": "object.delete", "params": map[string]any{"id": id}},
		map[string]any{"method": "object.delete", "params": map[string]any{"id": id}},
	}}
	limit := f.boardLine(board)
	f.limited(board, limit)
	events := &conn{}
	f.on(events, "events.subscribe", map[string]any{"board": board})
	heard := len(events.messages())
	if code, _ := errorOf(f.call("object.batch", deleteTwice)); code != "not_found" {
		t.Fatalf("deleting a note twice answered %s", code)
	}
	if got := f.boardLine(board); got != limit || f.questionOn(board, id).Rev != 1 || f.board.Revision() != 1 || len(events.messages()) != heard {
		t.Fatalf("the failed batch left a %d-byte line, not %d, the note at rev %d, the board at %d, and was heard: %v", got, limit, f.questionOn(board, id).Rev, f.board.Revision(), events.messages()[heard:])
	}
	f.unlimited(board)
	if code, _ := errorOf(f.call("object.batch", deleteTwice)); code != "not_found" {
		t.Fatalf("deleting a note twice answered %s", code)
	}
	if f.questionOn(board, id).Rev == 1 || len(events.messages()) == heard {
		t.Fatalf("with room for it, the failed batch's reversion left the note at rev 1, unheard")
	}
}

// failedBatch runs ops as a batch that fails, as its last op names no object.
func (f *fixture) failedBatch(ops ...any) {
	f.t.Helper()
	ops = append(ops, map[string]any{"method": "object.delete", "params": map[string]any{"id": "obj_missing"}})
	if code, _ := errorOf(f.call("object.batch", map[string]any{"ops": ops})); code != "not_found" {
		f.t.Fatalf("the batch answered %s", code)
	}
}

// The review of the answer path batched a delete of a terminal whose agent had finished its turn
// with an answer: the batch failed, and the terminal came back without its answer. A failed batch
// puts back what its deletes took beside the objects, a terminal's final answer and turn error too.
func TestAFailedBatchPutsBackATerminalsFinalAnswer(t *testing.T) {
	f := newFixture(t)
	term := idOf(f.result("object.create", map[string]any{"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": 0.0, "y": 0.0, "w": 100.0, "h": 100.0}}))
	f.result("agent.report", map[string]any{"tile": term, "kind": "claude", "state": "idle", "final": "finished", "turnOutcome": "aborted"})
	f.failedBatch(map[string]any{"method": "object.delete", "params": map[string]any{"id": term}})
	answer, _ := f.board.FinalAnswer(term)
	turn, _ := f.board.TurnError(term)
	if f.questionOn(f.board.ID(), term).ID != term || answer != "finished" || turn != "interrupted" {
		t.Fatalf("the failed batch left the terminal's answer %q and turn error %q", answer, turn)
	}
}

// The review of the answer path batched an edit of a note whose mention was staged, and the batch
// failed: the note came back as it was, its mention still marked edited. A failed batch puts the
// tray's mentions back as they were, and says so.
func TestAFailedBatchPutsBackTheTraysEditedMarks(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", note(300, map[string]any{"markdown": "old"})))
	if _, err := f.board.Stage(map[string]any{"kind": "object", "object": id}); err != nil {
		t.Fatal(err)
	}
	events := &conn{}
	f.on(events, "events.subscribe", map[string]any{"board": f.board.ID(), "events": []any{"tray.changed"}})
	f.failedBatch(map[string]any{"method": "object.update", "params": map[string]any{"id": id, "props": map[string]any{"markdown": "new"}}})
	if o := f.questionOn(f.board.ID(), id); o.Props["markdown"] != "old" || f.board.Tray()[0].Edited {
		t.Fatalf("the failed batch left the note %q, its mention edited %v", o.Props["markdown"], f.board.Tray()[0].Edited)
	}
	heard := events.messages()
	last := heard[len(heard)-1]["data"].(map[string]any)["mentions"].([]any)[0].(map[string]any)
	if last["edited"] == true {
		t.Fatalf("the tray was last heard with its mention edited: %v", heard)
	}
}

// The review of the answer path moved a tile with layout.translate under a request id long enough
// that its reply was an 860-byte line against a 762-byte limit: the tile moved, and the reply
// couldn't be sent. A write run on its own (a layout op, a delete, an attention marker) measures
// its reply to the id of the request it answers, and is refused with nothing changed.
func TestAWriteOnItsOwnMeasuresItsReplyToItsRequestsID(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "a"})))
	other := idOf(f.result("object.create", note(900, map[string]any{"markdown": "b"})))
	limit := f.boardLine(board) + 200
	f.limited(board, limit)
	long := strings.Repeat("r", limit)
	for method, params := range map[string]map[string]any{
		"layout.translate": {"ids": []any{id}, "dx": 20.0, "dy": 0.0},
		"layout.place":     {"id": id, "near": other},
		"layout.stack":     {"ids": []any{id}},
		"layout.grid":      {"cells": []any{map[string]any{"id": id, "row": 0.0, "col": 0.0}}, "origin": map[string]any{"x": 50.0, "y": 50.0}},
		"view.attention":   {"id": id},
		"object.delete":    {"id": id},
	} {
		reply := f.router.HandleConn(map[string]any{"id": long, "method": method, "params": params}, f.conn).(map[string]any)
		if code, _ := errorOf(reply); code != "too_large" {
			t.Fatalf("%s under a %d-byte id answered %v", method, len(long), reply["error"])
		}
	}
	if o := f.questionOn(board, id); o.Frame.X != 0 || o.Rev != 1 || f.result("board.get", map[string]any{})["attention"] != nil {
		t.Fatalf("the refused writes left the note at x %v rev %d", o.Frame.X, o.Rev)
	}
	f.result("layout.translate", map[string]any{"ids": []any{id}, "dx": 20.0, "dy": 0.0})
	if x := f.questionOn(board, id).Frame.X; x != 20 {
		t.Fatalf("under a short id, layout.translate left the note at x %v", x)
	}
}

// The review of the answer path undid a viewer's edit that had freed room on the board, once
// another tile had taken that room: board.get grew from 1,828 to 2,851 bytes against a 1,887-byte
// limit. An undo or redo is measured as any write is, before the viewer's history moves: refused,
// it changes nothing, and goes once there is room again.
func TestAnUndoIsMeasuredBeforeTheViewersHistoryMoves(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	a := idOf(f.result("object.create", note(0, map[string]any{"markdown": "x", "title": strings.Repeat("a", 1024)})))
	z := idOf(f.result("object.create", note(500, map[string]any{"markdown": "x", "title": "b"})))
	limit := f.boardLine(board) + 100
	f.limited(board, limit)
	f.result("object.update", map[string]any{"id": a, "viewer": testViewer, "step": 1.0, "props": map[string]any{"title": "a"}})
	f.result("object.update", map[string]any{"id": z, "props": map[string]any{"title": strings.Repeat("b", 1024)}})
	before := f.boardLine(board)
	requireTooLarge(t, f.call("board.undo", map[string]any{"viewer": testViewer, "step": 1.0}), "board.get")
	if got := f.boardLine(board); got != before || f.questionOn(board, a).Props["title"] != "a" {
		t.Fatalf("the refused undo left a %d-byte line, not %d, the note titled %v", got, before, f.questionOn(board, a).Props["title"])
	}
	f.result("object.update", map[string]any{"id": z, "props": map[string]any{"title": "b"}})
	if undone := f.result("board.undo", map[string]any{"viewer": testViewer, "step": 1.0}); undone["pushed"] != true {
		t.Fatalf("the undo answered %v", undone)
	}
	if title := f.questionOn(board, a).Props["title"]; title != strings.Repeat("a", 1024) {
		t.Fatalf("the undo left the note titled %v", title)
	}
}

// The review of the answer path refused a board's first create: nothing was left of it, yet the
// board was saved, and its file, which hadn't existed, did once the saves pending were flushed. A
// refused write saves nothing.
func TestARefusedWriteSavesNothing(t *testing.T) {
	f := newFixture(t)
	path := f.router.reg.Store.Path(f.board.ID())
	if _, err := os.Stat(path); !os.IsNotExist(err) {
		t.Fatalf("the board's file is there before any write: %v", err)
	}
	f.limited(f.board.ID(), 1024)
	requireTooLarge(t, f.call("object.create", note(0, map[string]any{"markdown": "x", "title": strings.Repeat("a", 2048)})), "object.get")
	f.router.reg.Flush()
	if _, err := os.Stat(path); !os.IsNotExist(err) {
		t.Fatalf("the refused create saved the board: %v", err)
	}
}

// The review of the answer path deleted, as a viewer's edit, a note that the viewer's queued
// composer prompt mentioned 32 times, on a board at the line board.get can send: the delete that
// was refused without a viewer was taken with one, as the receipt returning the mentions was
// written once the viewer's step closed, after the write was measured, and the viewer's board.get
// grew from 794 to 1,573 bytes. A viewer's step closes inside its write, so the receipts it leaves
// are measured with it: that delete is refused, leaving the prompt, its mentions and the viewer's
// history as they were, and goes, to be undone, once there is room.
func TestAViewersDeleteMeasuresTheReceiptsItLeaves(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	terminal := idOf(f.result("object.create", map[string]any{"type": "terminal", "props": map[string]any{}, "frame": map[string]any{"x": 0.0, "y": 0.0, "w": 100.0, "h": 100.0}}))
	target := idOf(f.result("object.create", note(200, map[string]any{"markdown": "a"})))
	var mentions []model.Mention
	for i := range 32 {
		mentions = append(mentions, model.Mention{ID: fmt.Sprintf("men_%020d", i), Target: map[string]any{"kind": "object", "object": target}, Label: "ref", StagedAt: time.Now()})
	}
	f.board.QueueComposerPrompt("see these", terminal, mentions, false, testViewer, time.Now())
	viewers := func() int {
		n, _ := f.line("board.get", map[string]any{"since": -1.0, "viewer": testViewer})
		return n
	}
	limit := viewers()
	f.limited(board, limit)
	events := &conn{}
	f.on(events, "events.subscribe", map[string]any{"board": board})
	heard := len(events.messages())
	deleting := map[string]any{"id": target, "viewer": testViewer, "step": 1.0}
	requireTooLarge(t, f.call("object.delete", deleting), "board.get")
	if got := viewers(); got != limit || len(f.board.ComposerReceipts(testViewer)) != 0 || len(events.messages()) != heard {
		t.Fatalf("the refused delete left the viewer's board.get at %d bytes, not %d, with receipts %v, and was heard: %v", got, limit, f.board.ComposerReceipts(testViewer), events.messages()[heard:])
	}
	f.questionOn(board, target)
	f.unlimited(board)
	f.result("object.delete", deleting)
	if receipts := f.board.ComposerReceipts(testViewer); len(receipts) != 1 || len(receipts[0]["ids"].([]any)) != 32 {
		t.Fatalf("the delete returned %v to the viewer", receipts)
	}
	if undone := f.result("board.undo", map[string]any{"viewer": testViewer, "step": 1.0}); undone["pushed"] != true {
		t.Fatalf("the viewer's undo of the delete answered %v", undone)
	}
	f.questionOn(board, target)
}

// The review of the answer path read board.get(branch:) of a board holding one branch's region,
// which kept every object: the filter took nothing away and added `regions`, a 608-byte line beside
// board.get's 571 under the same request id and `since`, though a write measures board.get at its
// longest. A branch's board.get is measured too, exactly at the line: a write that fills it to the
// byte goes on, and a byte more is refused.
func TestBoardGetOfABranchIsMeasuredAtTheLine(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "x", "title": "t"})))
	f.result("object.create", map[string]any{"type": "group", "props": map[string]any{"members": []any{id}, "key": "branch:topic", "title": "topic"}})
	branchLine := func() int {
		n, _ := f.line("board.get", map[string]any{"since": -1.0, "branch": "topic"})
		return n
	}
	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"title": "t"}})
	limit := branchLine() + 20
	f.limited(board, limit)
	// `/` and é take two bytes, \x01 six, 😀 four.
	title := "t/é\x01😀abcdef"
	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"title": title}})
	if got, whole := branchLine(), f.boardLine(board); got != limit || whole >= limit {
		t.Fatalf("board.get(branch:) filled to a %d-byte line, not %d, board.get to %d", got, limit, whole)
	}
	requireTooLarge(t, f.call("object.update", map[string]any{"id": id, "props": map[string]any{"title": title + "a"}}), "board.get")
	if got := branchLine(); got != limit || f.questionOn(board, id).Props["title"] != title {
		t.Fatalf("the refused write left a %d-byte line, not %d, the note titled %v", got, limit, f.questionOn(board, id).Props["title"])
	}
}

// The review of the answer path batched a 1-byte edit of an arrow whose object.get was a 441-byte
// line, at a 441-byte limit, with a delete shrinking the board, which was past the line already:
// the arrow's line grew to 442 bytes, and the batch was taken, as the arrow was measured against
// itself before counted at most, its frame's numbers as wide as numbers get, 529 bytes. An arrow
// that grows is measured against its line before exactly, as it routed, and that batch is refused;
// one that leaves the arrow as long goes on.
func TestAnArrowsGrowthIsMeasuredAgainstItsRoutedLineBefore(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	a := idOf(f.result("object.create", note(0, map[string]any{"markdown": "x", "title": "a"})))
	c := idOf(f.result("object.create", note(600, map[string]any{"markdown": "x", "title": "c"})))
	arrow := idOf(f.result("object.create", map[string]any{"type": "arrow", "props": map[string]any{"from": map[string]any{"object": a}, "to": map[string]any{"object": c}, "label": "x"}, "frame": map[string]any{"x": 0.0, "y": 0.0, "w": 0.0, "h": 0.0}}))
	spare := idOf(f.result("object.create", note(1200, map[string]any{"markdown": strings.Repeat("s", 300)})))
	f.result("object.update", map[string]any{"id": arrow, "props": map[string]any{"label": "x"}})
	limit, _ := f.line("object.get", map[string]any{"id": arrow})
	f.limited(board, limit)
	labeled := func(label string) map[string]any {
		return map[string]any{"ops": []any{
			map[string]any{"method": "object.update", "params": map[string]any{"id": arrow, "props": map[string]any{"label": label}}},
			map[string]any{"method": "object.delete", "params": map[string]any{"id": spare}},
		}}
	}
	requireTooLarge(t, f.call("object.batch", labeled("xy")), "object.get of "+arrow)
	if n, _ := f.line("object.get", map[string]any{"id": arrow}); n != limit || f.questionOn(board, arrow).Props["label"] != "x" {
		t.Fatalf("the refused batch left the arrow's object.get a %d-byte line, not %d, labeled %v", n, limit, f.questionOn(board, arrow).Props["label"])
	}
	f.questionOn(board, spare)
	f.result("object.batch", labeled("y"))
	if n, _ := f.line("object.get", map[string]any{"id": arrow}); n != limit {
		t.Fatalf("the batch left the arrow's object.get a %d-byte line, not %d", n, limit)
	}
}

// sentLine is the line easld sends of message m, its newline included.
func sentLine(t *testing.T, m map[string]any) int {
	t.Helper()
	data, err := swiftjson.Encode(m, false, true)
	if err != nil {
		t.Fatal(err)
	}
	return len(data) + 1
}

// The review of the answer path batched an edit growing a note's title past the line easld can
// send and one putting it back, then failed: reverted, the note and the board were within the
// line, so the batch was heard, and with it the first edit's held object.updated, a line past the
// limit, for which easld ends the connection of every subscriber to the board. A failed batch that
// would announce a line past the limit is put back unheard, and fails as it did; one whose every
// line fits is heard as ever.
func TestAFailedBatchWhoseEventsArePastTheLineIsPutBackUnheard(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "x", "title": "t"})))
	before := f.boardLine(board)
	limit := before + 200
	f.limited(board, limit)
	events := &conn{}
	f.on(events, "events.subscribe", map[string]any{"board": board})
	heard := len(events.messages())
	retitle := func(title string) map[string]any {
		return map[string]any{"method": "object.update", "params": map[string]any{"id": id, "props": map[string]any{"title": title}}}
	}
	f.failedBatch(retitle(strings.Repeat("t", limit)), retitle("t"))
	for _, m := range events.messages()[heard:] {
		if n := sentLine(t, m); n > limit {
			t.Fatalf("the failed batch was heard in a %d-byte line, past the %d easld can send: %v", n, limit, m["event"])
		}
	}
	if got := f.boardLine(board); got != before || f.questionOn(board, id).Rev != 1 || len(events.messages()) != heard || !events.IsOpen() {
		t.Fatalf("the failed batch left a %d-byte line, not %d, the note at rev %d, and was heard: %v", got, before, f.questionOn(board, id).Rev, events.messages()[heard:])
	}
	f.failedBatch(retitle("tt"), retitle("t"))
	if f.questionOn(board, id).Rev == 1 || len(events.messages()) == heard {
		t.Fatalf("with every line within the limit, the failed batch's reversion left the note at rev 1, unheard")
	}
	for _, m := range events.messages()[heard:] {
		if n := sentLine(t, m); n > limit {
			t.Fatalf("the failed batch was heard in a %d-byte line, past the %d easld can send: %v", n, limit, m["event"])
		}
	}
}

// The review of the answer path drew arrows ending on arrows inside one branch's region: as
// board.get(branch:) read the board's arrows in no order, an arrow ending on another was kept only
// when that one had been read first, and the branch's board.get was a 1,237- or a 1,571-byte line
// at one revision, while a write measured whichever it read: a 1-byte edit was taken at a
// 1,571-byte limit, and the next read was 1,572 bytes. A branch keeps every arrow whose bound ends
// it keeps, however arrows chain: every read of it at a revision is the one line a write
// measures, so a write that fills it to the byte goes on and a byte more is refused, every time.
func TestABranchsChainedArrowsAreOneLineEveryRead(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "x", "title": "t"})))
	end := idOf(f.result("object.create", note(600, map[string]any{"markdown": "x", "title": "e"})))
	f.result("object.create", map[string]any{"type": "group", "props": map[string]any{"members": []any{id, end}, "key": "branch:topic", "title": "topic"}})
	var arrows []string
	for range 8 {
		end = idOf(f.result("object.create", map[string]any{"type": "arrow", "props": map[string]any{"from": map[string]any{"object": id}, "to": map[string]any{"object": end}}, "frame": map[string]any{"x": 0.0, "y": 0.0, "w": 0.0, "h": 0.0}}))
		arrows = append(arrows, end)
	}
	branchLine := func() int {
		n, _ := f.line("board.get", map[string]any{"since": -1.0, "branch": "topic"})
		return n
	}
	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"title": "t"}})
	line := branchLine()
	for range 64 {
		if got := branchLine(); got != line {
			t.Fatalf("board.get(branch:) at one revision read a %d-byte line, then a %d-byte one", line, got)
		}
	}
	kept := map[string]bool{}
	for _, o := range f.result("board.get", map[string]any{"branch": "topic"})["objects"].([]any) {
		kept[o.(map[string]any)["id"].(string)] = true
	}
	for _, arrow := range arrows {
		if !kept[arrow] {
			t.Fatalf("board.get(branch:) left out the chained arrow %s, keeping %v", arrow, kept)
		}
	}
	limit := line + 20
	f.limited(board, limit)
	// `/` and é take two bytes, \x01 six, 😀 four.
	title := "t/é\x01😀abcdef"
	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"title": title}})
	if got, whole := branchLine(), f.boardLine(board); got != limit || whole >= limit {
		t.Fatalf("board.get(branch:) filled to a %d-byte line, not %d, board.get to %d", got, limit, whole)
	}
	for range 16 {
		requireTooLarge(t, f.call("object.update", map[string]any{"id": id, "props": map[string]any{"title": title + "a"}}), "board.get")
		if got := branchLine(); got != limit || f.questionOn(board, id).Props["title"] != title {
			t.Fatalf("the refused write left a %d-byte line, not %d, the note titled %v", got, limit, f.questionOn(board, id).Props["title"])
		}
	}
}

// The review of the answer path had a viewer delete a note that a staged mention was of, stage
// another mention, and undo the delete: the undo put the note's mention back in the tray and was
// taken, its reply a 327-byte line and board.get 823, while the tray.changed it announced was a
// 2,010-byte line against a 1,853-byte limit, for which easld ends the connection of every
// subscriber to the board. Every line a write announces is measured before it goes on: that undo
// is refused, the board, the tray and the viewer's history left as they were and nothing heard,
// as is a stage whose tray.changed would be past the line; the undo goes once there is room.
func TestAnUndoWhoseTrayChangedIsPastTheLineIsRefused(t *testing.T) {
	f := newFixture(t)
	board := f.board.ID()
	f.stamped(board)
	staged := func(id, name string) map[string]any {
		return map[string]any{"target": map[string]any{"kind": "group", "objects": []any{id}, "name": strings.Repeat(name, 1000)}}
	}
	a := idOf(f.result("object.create", note(0, map[string]any{"markdown": "x", "title": "a"})))
	z := idOf(f.result("object.create", note(600, map[string]any{"markdown": "x", "title": "z"})))
	f.result("tray.stage", staged(a, "a"))
	events := &conn{}
	f.on(events, "events.subscribe", map[string]any{"board": board})
	f.result("object.delete", map[string]any{"id": a, "viewer": testViewer, "step": 1.0})
	f.result("tray.stage", staged(z, "z"))
	heard := events.messages()
	last := heard[len(heard)-1]
	if last["event"] != "tray.changed" {
		t.Fatalf("the stage was last heard as %v", last["event"])
	}
	limit := sentLine(t, last) + 200
	f.limited(board, limit)
	if whole := f.boardLine(board); whole >= limit {
		t.Fatalf("board.get is a %d-byte line, past the %d-byte limit", whole, limit)
	}
	unchanged := func(what string) {
		t.Helper()
		tray := f.board.Tray()
		if _, back := f.board.Objects()[a]; back || len(tray) != 1 || tray[0].Target["objects"].([]any)[0] != z {
			t.Fatalf("%s left the note back %v and the tray %v", what, back, tray)
		}
		if got := events.messages(); len(got) != len(heard) || !events.IsOpen() {
			t.Fatalf("%s was heard: %v", what, got[len(heard):])
		}
	}
	requireTooLarge(t, f.call("board.undo", map[string]any{"viewer": testViewer, "step": 1.0}), "tray.changed")
	unchanged("the refused undo")
	requireTooLarge(t, f.call("tray.stage", staged(z, "y")), "tray.changed")
	unchanged("the refused stage")
	f.unlimited(board)
	if undone := f.result("board.undo", map[string]any{"viewer": testViewer, "step": 1.0}); undone["pushed"] != true {
		t.Fatalf("the undo answered %v", undone)
	}
	if f.questionOn(board, a); len(f.board.Tray()) != 2 {
		t.Fatalf("the undo left the tray %v", f.board.Tray())
	}
	for _, m := range events.messages()[len(heard):] {
		if m["event"] == "tray.changed" && sentLine(t, m) <= limit {
			t.Fatalf("the tray was heard in a %d-byte line, within the %d-byte limit the undo was refused at", sentLine(t, m), limit)
		}
	}
}
