package clients

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"sync"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/server"
	"github.com/twaldin/easl/easld/internal/textmeasure"
)

// fakeConn is a client's connection: what the registry sends it is queued on sent, and hangUp
// closes it.
type fakeConn struct {
	sent chan map[string]any
	done chan struct{}
	once sync.Once
}

func newConn() *fakeConn {
	return &fakeConn{sent: make(chan map[string]any, 16), done: make(chan struct{})}
}

func (f *fakeConn) Send(v any) bool {
	select {
	case <-f.done:
		return false
	default:
	}
	f.sent <- v.(map[string]any)
	return true
}

func (f *fakeConn) Done() <-chan struct{} { return f.done }

func (f *fakeConn) hangUp() { f.once.Do(func() { close(f.done) }) }

type enqueueGateConn struct {
	*fakeConn
	started chan struct{}
	release chan struct{}
	gate    sync.Once
}

func (c *enqueueGateConn) Send(v any) bool {
	c.gate.Do(func() {
		close(c.started)
		<-c.release
	})
	return c.fakeConn.Send(v)
}

// request is the next request the registry sent the client.
func (f *fakeConn) request(t *testing.T) map[string]any {
	t.Helper()
	select {
	case m := <-f.sent:
		return m
	case <-time.After(5 * time.Second):
		t.Fatal("the client was sent no request")
		return nil
	}
}

const board = "brd_a"

// current is an attachment built from the server's own schema version.
func current(app, host string, serves []string, boards []string, focused string) Attachment {
	return Attachment{Version: api.SchemaVersion, Schema: api.SchemaHash, App: app, Host: host, Serves: serves, Boards: boards, Focused: focused}
}

func attach(t *testing.T, r *Registry, conn Conn, a Attachment) *Client {
	t.Helper()
	c, _, err := r.Attach(conn, a)
	if err != nil {
		t.Fatalf("attach %+v: %v", a, err)
	}
	return c
}

func expectFailure(t *testing.T, failure *Failure, code, message string) {
	t.Helper()
	if failure == nil || failure.Code != code || failure.Message != message {
		t.Fatalf("got %+v, want %s %q", failure, code, message)
	}
}

func TestChooseTakesTheBoardsFocusThenTheLatestFocusThenTheLastAttached(t *testing.T) {
	r := New()
	serves := []string{"view.get", "text.measure"}
	boards := []string{"brd_a", "brd_b", "brd_c"}
	studio := attach(t, r, newConn(), current("0.2.0", "studio", serves, boards, "brd_a"))
	laptop := attach(t, r, newConn(), current("0.2.0", "laptop", serves, boards, "brd_b"))
	mini := attach(t, r, newConn(), current("0.2.0", "mini", serves, boards, ""))
	name := map[*Client]string{studio: "studio", laptop: "laptop", mini: "mini", nil: "none"}
	expect := func(method, board string, want *Client) {
		t.Helper()
		if got := r.Choose(method, board); got != want {
			t.Errorf("%s on %q: got %s, want %s", method, board, name[got], name[want])
		}
	}
	// studio's user focused brd_a: it serves brd_a though laptop's focus is later and mini
	// attached last.
	expect("view.get", "brd_a", studio)
	expect("view.get", "brd_b", laptop)
	// Nobody focused brd_c: the most recent focus on any board wins over the last attached.
	expect("view.get", "brd_c", laptop)
	expect("text.measure", "", laptop)

	// studio's user moves to brd_c; attaching again without `focused` keeps a client's focus.
	attach(t, r, studio.conn, current("0.2.0", "studio", serves, boards, "brd_c"))
	attach(t, r, laptop.conn, current("0.2.0", "laptop", serves, boards, ""))
	expect("view.get", "brd_c", studio)
	expect("view.get", "brd_b", laptop)
	// Nobody's focus is on brd_a any more: studio focused last.
	expect("view.get", "brd_a", studio)

	// Only clients that serve the method and show the board are candidates.
	attach(t, r, studio.conn, current("0.2.0", "studio", []string{"text.measure"}, boards, "brd_c"))
	expect("view.get", "brd_c", laptop)
	attach(t, r, laptop.conn, current("0.2.0", "laptop", serves, []string{"brd_a"}, ""))
	expect("view.get", "brd_c", mini)
	expect("view.render", "brd_c", nil)
	expect("view.get", "brd_z", nil)
}

func TestChooseTakesTheLastAttachedWhenNobodyFocused(t *testing.T) {
	r := New()
	serves := []string{"view.get"}
	attach(t, r, newConn(), current("0.2.0", "studio", serves, []string{board}, ""))
	laptop := attach(t, r, newConn(), current("0.2.0", "laptop", serves, []string{board}, ""))
	if got := r.Choose("view.get", board); got != laptop {
		t.Fatalf("got %+v, want the client attached last", got)
	}
}

func TestAttachRefusesAnOlderSchemaVersionAndTakesTheSameOrANewerOne(t *testing.T) {
	r := New()
	older := current("0.1.0", "studio", []string{"view.get"}, []string{board}, board)
	older.Version, older.Schema = api.SchemaVersion-1, "5a0c1d7e9b3f2a64"
	_, _, err := r.Attach(newConn(), older)
	failure, _ := err.(*Failure)
	expectFailure(t, failure, api.CodeUnavailable, fmt.Sprintf("easl 0.1.0 on studio is older than this board's server (schema version %d, the server's %d); update it", api.SchemaVersion-1, api.SchemaVersion))
	unnamed := Attachment{Version: api.SchemaVersion - 1, Schema: older.Schema, Serves: older.Serves}
	_, _, err = r.Attach(newConn(), unnamed)
	failure, _ = err.(*Failure)
	expectFailure(t, failure, api.CodeUnavailable, fmt.Sprintf("a client is older than this board's server (schema version %d, the server's %d); update it", api.SchemaVersion-1, api.SchemaVersion))
	if r.Clients() != 0 || r.Choose("view.get", board) != nil {
		t.Fatalf("a refused client attached: %d", r.Clients())
	}

	// The same version with another schema hash serves what both know: names this server
	// doesn't know are dropped.
	same := current("0.2.1", "laptop", []string{"view.get", "view.zoom"}, []string{board}, "")
	same.Schema = "0123456789abcdef"
	peer := attach(t, r, newConn(), same)
	if r.Choose("view.get", board) != peer || r.Choose("view.zoom", board) != nil {
		t.Errorf("the same version: %+v", peer)
	}

	// A newer client is taken too; it speaks the server's version.
	newer := current("0.3.0", "studio", []string{"view.render", "view.zoom"}, []string{board}, board)
	newer.Version, newer.Schema = api.SchemaVersion+1, "fedcba9876543210"
	next := attach(t, r, newConn(), newer)
	if r.Choose("view.render", board) != next || r.Choose("view.get", board) != peer || r.Clients() != 2 {
		t.Errorf("a newer version: %+v", next)
	}
}

func TestAttachRefusesAFocusOutsideItsBoards(t *testing.T) {
	r := New()
	_, _, err := r.Attach(newConn(), current("0.2.0", "studio", []string{"view.get"}, []string{"brd_a"}, "brd_b"))
	failure, _ := err.(*Failure)
	expectFailure(t, failure, api.CodeInvalidParams, "focused names brd_b, which isn't one of boards")
}

func TestExactLookupTakesTheNewestEligibleLinkWhateverTheFocus(t *testing.T) {
	r := New()
	olderConn := newConn()
	older := current("0.2.0", "home", []string{"browser.call", "object.reload"}, []string{board}, board)
	older.Identity = "mch_home"
	olderClient := attach(t, r, olderConn, older)
	later := current("0.2.0", "work", []string{"browser.call", "object.reload"}, []string{board}, board)
	later.Identity = "mch_work"
	attach(t, r, newConn(), later)
	again := current("0.2.0", "home", []string{"browser.call"}, []string{board}, "")
	again.Identity = "mch_home"
	newest := attach(t, r, newConn(), again)
	if got := r.ChooseExact("mch_home", board, "browser.call"); got != newest {
		t.Fatalf("exact browser.call = %v, want the newest home link %s", got, newest.ID)
	}
	if got := r.ChooseExact("mch_home", board, "object.reload"); got != olderClient {
		t.Fatalf("exact object.reload = %v, want the older link that still serves it", got)
	}
	if r.ChooseExact("mch_home", "brd_other", "browser.call") != nil || r.ChooseExact("mch_missing", board, "browser.call") != nil {
		t.Fatal("exact lookup matched the wrong board or identity")
	}
	if r.Choose("object.reload", board) == nil {
		t.Fatal("focus routing still has to work for non-browser calls")
	}
	listed := r.List()
	if len(listed) != 3 || listed[0].Identity == "" {
		t.Fatalf("list omitted identity: %+v", listed)
	}
}

func TestANewPageGoesWhereTheBoardWasFocusedLastAlsoAfterAReconnect(t *testing.T) {
	r := New()
	conns := map[string]*fakeConn{}
	attachAs := func(host string, again bool, focused string) {
		t.Helper()
		if !again {
			conns[host] = newConn()
		}
		a := current("0.3.5", host, []string{"browser.call"}, []string{"brd_a", "brd_b"}, focused)
		a.Identity = "mch_" + host
		attach(t, r, conns[host], a)
	}
	expect := func(board, host string) {
		t.Helper()
		if owner, ok := r.Drawer(board); !ok || owner != (Owner{Identity: "mch_" + host, Host: host}) {
			t.Fatalf("a new page on %s goes to %+v %v, want %s", board, owner, ok, host)
		}
	}
	drop := func(host string) {
		t.Helper()
		conns[host].hangUp()
		for deadline := time.Now().Add(5 * time.Second); r.HasIdentity("mch_"+host, "brd_a"); time.Sleep(time.Millisecond) {
			if time.Now().After(deadline) {
				t.Fatalf("%s stayed attached after it hung up", host)
			}
		}
	}
	attachAs("mac", false, "")
	attachAs("pc", false, "")
	expect("brd_a", "mac")
	attachAs("pc", true, "brd_a")
	expect("brd_a", "pc")
	attachAs("mac", true, "brd_b")
	expect("brd_a", "pc")
	expect("brd_b", "mac")

	// In the background, an app that connects again names no focus.
	drop("pc")
	expect("brd_a", "mac")
	attachAs("pc", false, "")
	expect("brd_a", "pc")
	expect("brd_b", "mac")
	attachAs("mac", true, "brd_a")
	drop("mac")
	attachAs("mac", false, "")
	expect("brd_a", "mac")

	r.RemoveBoard("brd_a")
	drop("mac")
	attachAs("mac", false, "")
	attachAs("pc", true, "")
	expect("brd_a", "mac")
}

func TestDetachHookRunsAfterTheRegistryLockIsReleased(t *testing.T) {
	r := New()
	ran := make(chan []string, 1)
	r.OnPresence(func(boards []string) {
		r.List()
		ran <- boards
	})
	conn := newConn()
	a := current("0.2.0", "home", []string{"browser.call"}, []string{board}, "")
	a.Identity = "mch_home"
	attach(t, r, conn, a)
	conn.hangUp()
	select {
	case boards := <-ran:
		if len(boards) != 1 || boards[0] != board {
			t.Fatalf("detach boards %v", boards)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("detach hook did not run after releasing the registry lock")
	}
	if r.HasIdentity("mch_home", board) {
		t.Fatal("the hung-up client was still attached")
	}
}

func TestCallRelaysTheClientsResultOrError(t *testing.T) {
	r := New()
	conn := newConn()
	c := attach(t, r, conn, current("0.2.0", "studio", []string{"view.get"}, []string{board}, board))
	other := newConn()
	attach(t, r, other, current("0.2.0", "laptop", []string{"view.get"}, []string{board}, ""))

	type outcome struct {
		result  any
		failure *Failure
	}
	call := func() chan outcome {
		out := make(chan outcome, 1)
		go func() {
			result, failure := r.Call(context.Background(), c, board, "view.get", map[string]any{"board": board}, 5*time.Second)
			out <- outcome{result, failure}
		}()
		return out
	}
	done := call()
	request := conn.request(t)
	if request["method"] != "view.get" || request["params"].(map[string]any)["board"] != board {
		t.Fatalf("request %v", request)
	}
	// Another client's line with the same id isn't the answer.
	r.Answer(other, map[string]any{"id": request["id"], "ok": true, "result": map[string]any{"from": "laptop"}})
	if !r.Answer(conn, map[string]any{"id": request["id"], "ok": true, "result": map[string]any{"visible": true}}) {
		t.Fatal("the answer wasn't taken")
	}
	got := <-done
	if got.failure != nil || got.result.(map[string]any)["visible"] != true {
		t.Fatalf("result %+v", got)
	}

	done = call()
	request = conn.request(t)
	r.Answer(conn, map[string]any{"id": request["id"], "ok": false, "error": map[string]any{"code": "conflict", "message": "the window is closing"}})
	got = <-done
	expectFailure(t, got.failure, "conflict", "the window is closing")

	// A line with `ok` that answers nothing forwarded is a request for the router.
	if r.Answer(conn, map[string]any{"id": "r1", "ok": true}) || r.Answer(conn, map[string]any{"id": "easld-1", "method": "board.get", "ok": true}) {
		t.Fatal("took a line that answers no forwarded call")
	}
}

func TestCallFailsUnavailableAtItsDeadlineAndDropsTheLateAnswer(t *testing.T) {
	r := New()
	conn := newConn()
	c := attach(t, r, conn, current("0.2.0", "studio", []string{"view.get"}, []string{board}, board))
	start := time.Now()
	_, failure := r.Call(context.Background(), c, board, "view.get", map[string]any{"board": board}, 50*time.Millisecond)
	if elapsed := time.Since(start); elapsed < 50*time.Millisecond {
		t.Errorf("gave up after %v", elapsed)
	}
	expectFailure(t, failure, api.CodeUnavailable, "easl 0.2.0 on studio (client "+c.ID+") didn't answer view.get within 0.05 s")
	request := conn.request(t)
	if !r.Answer(conn, map[string]any{"id": request["id"], "ok": true, "result": map[string]any{}}) {
		t.Fatal("the late answer went on to the router")
	}

	// The next call waits for its own answer.
	done := make(chan *Failure, 1)
	go func() {
		_, failure := r.Call(context.Background(), c, board, "view.get", map[string]any{"board": board}, 5*time.Second)
		done <- failure
	}()
	next := conn.request(t)
	if next["id"] == request["id"] {
		t.Fatalf("an id was used twice: %v", next["id"])
	}
	r.Answer(conn, map[string]any{"id": next["id"], "ok": true, "result": map[string]any{}})
	if failure := <-done; failure != nil {
		t.Fatal(failure)
	}
}

func TestCallFailsUnavailableWhenTheClientDisconnects(t *testing.T) {
	r := New()
	conn := newConn()
	c := attach(t, r, conn, current("0.2.0", "studio", []string{"view.render"}, []string{board}, board))
	done := make(chan *Failure, 1)
	go func() {
		_, failure := r.Call(context.Background(), c, board, "view.render", map[string]any{"board": board}, time.Minute)
		done <- failure
	}()
	conn.request(t)
	conn.hangUp()
	select {
	case failure := <-done:
		expectFailure(t, failure, api.CodeUnavailable, "easl 0.2.0 on studio (client "+c.ID+") disconnected before answering view.render")
	case <-time.After(5 * time.Second):
		t.Fatal("the call outlived its client")
	}
	// The client is gone: it isn't chosen, and a call already holding it fails at once.
	for deadline := time.Now().Add(5 * time.Second); r.Choose("view.render", board) != nil; {
		if time.Now().After(deadline) {
			t.Fatal("the client stayed attached")
		}
		time.Sleep(time.Millisecond)
	}
	_, failure := r.Call(context.Background(), c, board, "view.render", map[string]any{"board": board}, time.Minute)
	expectFailure(t, failure, api.CodeUnavailable, "easl 0.2.0 on studio (client "+c.ID+") disconnected before answering view.render")
}

// What the glyph table measures it measures the same each time it is asked, a caption's text as another
// kind of item too, and while it is asked by many at once.
func TestMeasureTextRepeatsTheGlyphTable(t *testing.T) {
	r := New()
	items := []measure.TextItem{{Kind: "arrowLabel", Text: "calls"}, {Kind: "text", Text: "calls"}, {Kind: "arrowLabel", Text: "a caption long enough to wrap onto a second line"},
		{Kind: "label", Text: "calls"}, {Kind: "arrowLabel", Text: "calls"}}
	want := textmeasure.Approximate(items)
	var wg sync.WaitGroup
	for range 8 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for range 3 {
				if got := r.MeasureText(items); !slices.Equal(got, want) {
					t.Errorf("measured %v, want %v", got, want)
				}
			}
		}()
	}
	wg.Wait()
}

func TestMeasureTextFallsBackToTheGlyphTableWhenTheClientMissesItsDeadline(t *testing.T) {
	r := New()
	r.MeasureDeadline = 50 * time.Millisecond
	conn := newConn()
	attach(t, r, conn, current("0.2.0", "studio", []string{"text.measure"}, nil, ""))
	items := []measure.TextItem{{Kind: "arrowLabel", Text: "input"}}
	got := r.MeasureText(items)
	if want := textmeasure.Approximate(items); got[0] != want[0] || !got[0].Approximate {
		t.Fatalf("got %+v, want the glyph table's %+v", got, want)
	}
	conn.request(t)

	// Answered in time, the client's size is exact, and an arrow label's is kept: asked once.
	r.MeasureDeadline = 5 * time.Second
	go func() {
		request := <-conn.sent
		r.Answer(conn, map[string]any{"id": request["id"], "ok": true, "result": map[string]any{"sizes": []any{map[string]any{"w": 61.0, "h": 26.0}}}})
	}()
	exact := measure.TextSize{W: 61, H: 26}
	if got := r.MeasureText(items); got[0] != exact {
		t.Fatalf("got %+v, want the client's %+v", got, exact)
	}
	if got := r.MeasureText(items); got[0] != exact || len(conn.sent) != 0 {
		t.Fatalf("got %+v, asked again: %d", got, len(conn.sent))
	}
}

// The client protocol over a real socket: a client's answer arrives while its own request waits
// for it (object.measure holding a board while the client measures). The server reads answers
// off the connection as they come, so the request gets the client's exact size, not the glyph
// table's after MeasureDeadline.
func TestAnAnswerIsNotQueuedBehindTheClientsOwnRequest(t *testing.T) {
	dir, err := os.MkdirTemp("/tmp", "ecli")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	r := New()
	r.MeasureDeadline = time.Minute
	handle := func(req any, c *server.Conn) any {
		m := req.(map[string]any)
		switch m["method"] {
		case "attach":
			if _, _, err := r.Attach(c, current("0.2.0", "studio", []string{"text.measure"}, nil, "")); err != nil {
				return map[string]any{"id": m["id"], "ok": false, "error": map[string]any{"code": "internal", "message": err.Error()}}
			}
			return map[string]any{"id": m["id"], "ok": true, "result": map[string]any{}}
		default:
			size := r.MeasureText([]measure.TextItem{{Kind: "text", Text: "Label text"}})[0]
			return map[string]any{"id": m["id"], "ok": true, "result": map[string]any{"w": size.W, "h": size.H, "approximate": size.Approximate}}
		}
	}
	srv, err := server.Listen(filepath.Join(dir, "s.sock"), handle, func(c *server.Conn, line map[string]any) bool { return r.Answer(c, line) }, nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(srv.Close)
	nc, err := net.Dial("unix", srv.Path())
	if err != nil {
		t.Fatal(err)
	}
	defer nc.Close()
	nc.SetDeadline(time.Now().Add(10 * time.Second))
	lines := bufio.NewScanner(nc)
	write := func(v any) {
		t.Helper()
		data, _ := json.Marshal(v)
		if _, err := nc.Write(append(data, '\n')); err != nil {
			t.Fatal(err)
		}
	}
	read := func() map[string]any {
		t.Helper()
		if !lines.Scan() {
			t.Fatalf("connection ended: %v", lines.Err())
		}
		var m map[string]any
		if err := json.Unmarshal(lines.Bytes(), &m); err != nil {
			t.Fatal(err)
		}
		return m
	}

	write(map[string]any{"id": "r1", "method": "attach"})
	if reply := read(); reply["ok"] != true {
		t.Fatalf("attach: %v", reply)
	}
	write(map[string]any{"id": "r2", "method": "object.measure"})
	request := read()
	if request["method"] != "text.measure" {
		t.Fatalf("expected the server's text.measure, got %v", request)
	}
	write(map[string]any{"id": request["id"], "ok": true, "result": map[string]any{"sizes": []any{map[string]any{"w": 98, "h": 28}}}})
	reply := read()
	result, _ := reply["result"].(map[string]any)
	if reply["id"] != "r2" || result["w"] != 98.0 || result["h"] != 28.0 || result["approximate"] != false {
		t.Fatalf("the client's own request got %v, want the size it answered", reply)
	}
}

func TestCancelledCallReleasesPendingAnswerWithoutClosingTheClient(t *testing.T) {
	r := New()
	conn := newConn()
	t.Cleanup(conn.hangUp)
	c := attach(t, r, conn, current("0.2.0", "studio", []string{"object.reload"}, []string{board}, board))
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)
	done := make(chan *Failure, 1)
	go func() {
		_, failure := r.Call(ctx, c, board, "object.reload", map[string]any{"id": "obj_old"}, time.Minute)
		done <- failure
	}()
	old := conn.request(t)
	cancel()
	select {
	case failure := <-done:
		expectFailure(t, failure, api.CodeUnavailable, "easl 0.2.0 on studio (client "+c.ID+")'s object.reload was cancelled")
	case <-time.After(5 * time.Second):
		t.Fatal("cancelled call retained its waiter")
	}
	r.mu.Lock()
	pending := len(r.pending)
	r.mu.Unlock()
	if pending != 0 {
		t.Fatalf("cancelled call retained %d pending answers", pending)
	}
	next := make(chan any, 1)
	go func() {
		result, failure := r.Call(context.Background(), c, board, "object.reload", map[string]any{"id": "obj_new"}, time.Minute)
		if failure != nil {
			next <- failure
			return
		}
		next <- result
	}()
	request := conn.request(t)
	r.Answer(conn, map[string]any{"id": old["id"], "ok": true, "result": map[string]any{"id": "obj_old", "loaded": true}})
	r.Answer(conn, map[string]any{"id": request["id"], "ok": true, "result": map[string]any{"id": "obj_new", "loaded": true}})
	select {
	case result := <-next:
		value, ok := result.(map[string]any)
		if !ok || value["id"] != "obj_new" || value["loaded"] != true || r.Choose("object.reload", board) != c {
			t.Fatalf("new call inherited cancelled state or lost its client: %v", result)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("new call did not receive its own answer")
	}
}

func TestRemoveBoardFailsOnlyItsCallsAndKeepsTheClientServingOtherBoards(t *testing.T) {
	r := New()
	conn := newConn()
	t.Cleanup(conn.hangUp)
	c := attach(t, r, conn, current("0.2.0", "studio", []string{"object.reload"}, []string{board, "brd_b"}, board))
	type outcome struct {
		result  any
		failure *Failure
	}
	call := func(id string) <-chan outcome {
		done := make(chan outcome, 1)
		go func() {
			result, failure := r.Call(context.Background(), c, id, "object.reload", map[string]any{"id": "obj_" + id}, time.Minute)
			done <- outcome{result, failure}
		}()
		return done
	}
	closed := call(board)
	old := conn.request(t)
	other := call("brd_b")
	request := conn.request(t)
	r.RemoveBoard(board)
	select {
	case got := <-closed:
		expectFailure(t, got.failure, api.CodeNotFound, "board brd_a was closed")
	case <-time.After(5 * time.Second):
		t.Fatal("closed board retained its delegated call")
	}
	if got := r.List(); len(got) != 1 || got[0].Focused != "" || len(got[0].Boards) != 1 || got[0].Boards[0] != "brd_b" {
		t.Fatalf("client retained closed board or lost other board: %+v", got)
	}
	if r.Choose("object.reload", board) != nil || r.Choose("object.reload", "brd_b") != c {
		t.Fatal("closed board remains routable or other board lost its client")
	}
	_, failure := r.Call(context.Background(), c, board, "object.reload", map[string]any{"id": "obj_stale"}, time.Minute)
	expectFailure(t, failure, api.CodeNotFound, "board brd_a was closed")
	if !r.Answer(conn, map[string]any{"id": old["id"], "ok": true, "result": map[string]any{"loaded": true}}) {
		t.Fatal("late answer to closed board was not discarded")
	}
	r.Answer(conn, map[string]any{"id": request["id"], "ok": true, "result": map[string]any{"id": "obj_b", "loaded": true}})
	select {
	case got := <-other:
		result, ok := got.result.(map[string]any)
		if got.failure != nil || !ok || result["id"] != "obj_b" || result["loaded"] != true {
			t.Fatalf("other board call failed: %+v", got)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("other board did not receive its delegated result")
	}
}

func TestPromptDispatchChecksTheCurrentAttachment(t *testing.T) {
	for _, test := range []struct {
		name   string
		serves []string
		boards []string
	}{
		{"now ambiguous", []string{"agent.prompt"}, []string{board, "brd_b"}},
		{"no longer serving prompts", []string{"view.get"}, []string{board}},
	} {
		t.Run(test.name, func(t *testing.T) {
			r := New()
			conn := newConn()
			t.Cleanup(conn.hangUp)
			attach(t, r, conn, current("", "", []string{"agent.prompt"}, []string{board}, board))
			selected := r.Choose("agent.prompt", board)
			if selected == nil {
				t.Fatal("a single-board prompt delegate was not selectable")
			}
			attach(t, r, conn, current("", "", test.serves, test.boards, board))
			_, failure := r.Call(context.Background(), selected, board, "agent.prompt", map[string]any{"target": "term_a", "text": "not safe to type"}, 0)
			if failure == nil || failure.Code != api.CodeUnavailable || failure.Transport {
				t.Fatalf("expected a definite dispatch refusal, got %+v", failure)
			}
			select {
			case request := <-conn.sent:
				t.Fatalf("refused prompt reached the delegate: %v", request)
			default:
			}
		})
	}
}

func TestRemoveBoardCannotRejectThenEnqueueAnOverlappingPrompt(t *testing.T) {
	r := New()
	conn := &enqueueGateConn{fakeConn: newConn(), started: make(chan struct{}), release: make(chan struct{})}
	t.Cleanup(conn.hangUp)
	release := sync.OnceFunc(func() { close(conn.release) })
	t.Cleanup(release)
	c := attach(t, r, conn, current("0.2.0", "studio", []string{"agent.prompt"}, []string{board}, board))
	closed := make(chan *Failure, 1)
	go func() {
		_, failure := r.Call(context.Background(), c, board, "agent.prompt", map[string]any{"target": "term_a", "text": "late prompt"}, time.Minute)
		closed <- failure
	}()
	select {
	case <-conn.started:
	case <-time.After(5 * time.Second):
		t.Fatal("prompt did not reach the enqueue boundary")
	}

	var queuedAtClose int
	// Expose an unprotected enqueue to closure, or let a protected enqueue finish first.
	if r.mu.TryLock() {
		r.mu.Unlock()
		r.RemoveBoard(board)
		queuedAtClose = len(conn.sent)
		release()
	} else {
		release()
		r.RemoveBoard(board)
		queuedAtClose = len(conn.sent)
	}
	select {
	case failure := <-closed:
		expectFailure(t, failure, api.CodeNotFound, "board brd_a was closed")
	case <-time.After(5 * time.Second):
		t.Fatal("closed board retained its overlapping prompt")
	}
	if got := len(conn.sent); got != queuedAtClose {
		t.Fatalf("closed board enqueued a prompt after removal returned: %d queued at close, %d afterward", queuedAtClose, got)
	}
	request := conn.request(t)
	params, _ := request["params"].(map[string]any)
	if request["method"] != "agent.prompt" || params["target"] != "term_a" || params["text"] != "late prompt" {
		t.Fatalf("client received %v, want the prompt that won dispatch before closure", request)
	}
	_, failure := r.Call(context.Background(), c, board, "agent.prompt", map[string]any{"target": "term_a", "text": "must not be typed"}, time.Minute)
	expectFailure(t, failure, api.CodeNotFound, "board brd_a was closed")

	attach(t, r, conn, current("0.2.0", "studio", []string{"view.get", "text.measure"}, []string{"brd_b"}, "brd_b"))

	for _, next := range []struct {
		board, method, result string
	}{
		{"brd_b", "view.get", "other board answer"},
		{"", "text.measure", "global answer"},
	} {
		done := make(chan answer, 1)
		go func() {
			result, failure := r.Call(context.Background(), c, next.board, next.method, map[string]any{"board": next.board}, time.Minute)
			done <- answer{result: result, failure: failure}
		}()
		request := conn.request(t)
		params, _ := request["params"].(map[string]any)
		if request["method"] != next.method || params["board"] != next.board {
			t.Fatalf("client received %v after close, want %s on %q", request, next.method, next.board)
		}
		r.Answer(conn, map[string]any{"id": request["id"], "ok": true, "result": next.result})
		select {
		case got := <-done:
			if got.failure != nil || got.result != next.result {
				t.Fatalf("%s after close returned %+v, want %q", next.method, got, next.result)
			}
		case <-time.After(5 * time.Second):
			t.Fatalf("%s after close did not receive its answer", next.method)
		}
	}
	select {
	case <-conn.Done():
		t.Fatal("board removal disconnected the client")
	default:
	}
	if got := len(conn.sent); got != 0 {
		t.Fatalf("client received %d unexpected requests after close", got)
	}
}

// drawing is an attachment of the Mac mch_studio, which draws browser tiles on board.
func drawing(serves ...string) Attachment {
	a := current("0.2.0", "studio", serves, []string{board}, board)
	a.Identity = "mch_studio"
	return a
}

// surface.stream carries its viewer's events beside params, and a stream the Mac opens after
// the open gave up goes to late instead of being lost; the next call is plain.
func TestOpenSurfaceCarriesItsEventsAndHandsALateStreamToLate(t *testing.T) {
	r := New()
	conn := newConn()
	t.Cleanup(conn.hangUp)
	c := attach(t, r, conn, drawing("surface.stream", "view.get"))
	late := make(chan any, 1)
	params := map[string]any{"id": "obj_page", "scale": 1.0}
	_, failure := r.OpenSurface(c, "mch_studio", board, params, []string{"surface.frame"}, 50*time.Millisecond, func(result any) { late <- result })
	expectFailure(t, failure, api.CodeUnavailable, "easl 0.2.0 on studio (client "+c.ID+") didn't answer surface.stream within 0.05 s")
	request := conn.request(t)
	if request["method"] != "surface.stream" || !reflect.DeepEqual(request["params"], params) || !reflect.DeepEqual(request["surfaceEvents"], []string{"surface.frame"}) {
		t.Fatalf("the client was asked %v", request)
	}
	opened := map[string]any{"stream": "str_late"}
	if !r.Answer(conn, map[string]any{"id": request["id"], "ok": true, "result": opened}) {
		t.Fatal("the late answer went on to the router")
	}
	select {
	case got := <-late:
		if !reflect.DeepEqual(got, opened) {
			t.Fatalf("late got %v, want %v", got, opened)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("the late stream was dropped")
	}

	done := make(chan *Failure, 1)
	go func() {
		_, failure := r.Call(context.Background(), c, board, "view.get", map[string]any{"board": board}, 5*time.Second)
		done <- failure
	}()
	next := conn.request(t)
	if _, has := next["surfaceEvents"]; has {
		t.Fatalf("a plain call carried surfaceEvents: %v", next)
	}
	r.Answer(conn, map[string]any{"id": next["id"], "ok": true, "result": map[string]any{}})
	if failure := <-done; failure != nil {
		t.Fatal(failure)
	}
}

// An open goes only to the link that draws the Mac's pages as it is sent: one that reattached
// as another Mac, dropped surface.stream or the board, or has a newer link, is asked nothing.
func TestOpenSurfaceGoesOnlyToTheLinkThatDrawsAsItIsSent(t *testing.T) {
	other := drawing("surface.stream")
	other.Identity = "mch_other"
	elsewhere := drawing("surface.stream")
	elsewhere.Boards, elsewhere.Focused = []string{"brd_b"}, ""
	for name, change := range map[string]func(r *Registry, conn *fakeConn){
		"another identity":  func(r *Registry, conn *fakeConn) { attach(t, r, conn, other) },
		"no surface.stream": func(r *Registry, conn *fakeConn) { attach(t, r, conn, drawing("browser.call")) },
		"no board":          func(r *Registry, conn *fakeConn) { attach(t, r, conn, elsewhere) },
		"a newer link": func(r *Registry, conn *fakeConn) {
			newer := newConn()
			t.Cleanup(newer.hangUp)
			attach(t, r, newer, drawing("surface.stream"))
		},
	} {
		r := New()
		conn := newConn()
		t.Cleanup(conn.hangUp)
		c := attach(t, r, conn, drawing("surface.stream"))
		change(r, conn)
		_, failure := r.OpenSurface(c, "mch_studio", board, map[string]any{"id": "obj_page"}, []string{"surface.frame"}, time.Minute, nil)
		expectFailure(t, failure, api.CodeUnavailable, "easl 0.2.0 on studio (client "+c.ID+") no longer draws mch_studio's pages on board "+board)
		if len(conn.sent) != 0 {
			t.Fatalf("%s: the link was asked %v", name, <-conn.sent)
		}
	}
}

// A link that closes takes its Mac's streams with it: an open it never answered in time is
// forgotten then, and nothing answers late for it.
func TestAnOpenGivenUpOnIsForgottenWhenItsClientDisconnects(t *testing.T) {
	r := New()
	conn := newConn()
	c := attach(t, r, conn, drawing("surface.stream"))
	late := make(chan any, 1)
	if _, failure := r.OpenSurface(c, "mch_studio", board, map[string]any{"id": "obj_page"}, []string{"surface.frame"}, 10*time.Millisecond, func(result any) { late <- result }); failure == nil {
		t.Fatal("an unanswered open succeeded")
	}
	request := conn.request(t)
	conn.hangUp()
	pending := func() int {
		r.mu.Lock()
		defer r.mu.Unlock()
		return len(r.pending)
	}
	for deadline := time.Now().Add(5 * time.Second); pending() != 0; {
		if time.Now().After(deadline) {
			t.Fatal("the given-up open outlived its client")
		}
		time.Sleep(time.Millisecond)
	}
	r.Answer(conn, map[string]any{"id": request["id"], "ok": true, "result": map[string]any{"stream": "str_gone"}})
	select {
	case got := <-late:
		t.Fatalf("late got %v from a closed link", got)
	case <-time.After(50 * time.Millisecond):
	}
}
