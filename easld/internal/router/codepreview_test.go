package router

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"
	"testing/synctest"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/measure"
	"golang.org/x/sys/unix"
)

func codeTile(f *fixture, props map[string]any) string {
	f.t.Helper()
	return idOf(f.result("object.create", map[string]any{
		"type": "code", "props": props,
		"frame": map[string]any{"x": 0.0, "y": 0.0, "w": 300.0, "h": 200.0},
	}))
}

func codeFile(t *testing.T, root, path, data string) {
	t.Helper()
	if err := os.WriteFile(filepath.Join(root, path), []byte(data), 0o600); err != nil {
		t.Fatal(err)
	}
}

func codeView(t *testing.T, f *fixture, params map[string]any) api.CodePreview {
	t.Helper()
	c := &conn{}
	if failure := f.on(c, "code.preview", params); failure != nil {
		t.Fatalf("code.preview: %v", failure)
	}
	replies := c.messages()
	if len(replies) != 1 || replies[0]["ok"] != true {
		t.Fatalf("code.preview: %v", replies)
	}
	return replies[0]["result"].(api.CodePreview)
}

func TestCodeLocationValidationAndStrictCreate(t *testing.T) {
	f := newFixture(t)
	root := f.board.Root()
	codeFile(t, root, "justfile", "first\r\nsecond\r\n")
	codeFile(t, root, "empty", "")
	if err := os.Mkdir(filepath.Join(root, "directory"), 0o700); err != nil {
		t.Fatal(err)
	}
	outside := t.TempDir()
	codeFile(t, outside, "private", "outside\n")
	if err := os.Symlink(filepath.Join(outside, "private"), filepath.Join(root, "escape")); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		path string
		line float64
		code string
	}{
		{"justfile", 2, ""},
		{"justfile", 3, "invalid_params"},
		{"justfile", 1.5, "invalid_params"},
		{"empty", 1, "invalid_params"},
		{"makefile", 1, "not_found"},
		{"directory", 1, "refused"},
		{"escape", 1, "refused"},
		{filepath.Join(outside, "private"), 1, "refused"},
	} {
		reply := f.call("code.validate_location", map[string]any{
			"board": f.board.ID(), "opening": f.board.Opening(), "path": tc.path, "line": tc.line,
		})
		if code, _ := errorOf(reply); code != tc.code || (reply["ok"] == true) != (tc.code == "") {
			t.Errorf("validate %s:%g: %v, want %q", tc.path, tc.line, reply, tc.code)
		}
	}
	codeFile(t, root, "makefile", ".PHONY: all")
	f.result("code.validate_location", map[string]any{
		"board": f.board.ID(), "opening": f.board.Opening(), "path": "makefile", "line": 1.0,
	})
	if code, _ := errorOf(f.call("code.validate_location", map[string]any{
		"board": f.board.ID(), "opening": "old opening", "path": "justfile", "line": 1.0,
	})); code != "conflict" {
		t.Errorf("old opening: %s", code)
	}

	create := func(path string, line float64) map[string]any {
		return map[string]any{
			"board": f.board.ID(), "opening": f.board.Opening(), "type": "code",
			"frame":           map[string]any{"x": 0.0, "y": 0.0, "w": 300.0, "h": 200.0},
			"props":           map[string]any{"path": path, "range": map[string]any{"start": line, "end": line}},
			"requireLocation": true,
		}
	}
	for _, tc := range []struct {
		path string
		line float64
		code string
	}{
		{"justfile", 3, "invalid_params"},
		{"missing", 1, "not_found"},
		{"directory", 1, "refused"},
		{"escape", 1, "refused"},
	} {
		if code, _ := errorOf(f.call("object.create", create(tc.path, tc.line))); code != tc.code {
			t.Errorf("strict create %s:%g: %s, want %q", tc.path, tc.line, code, tc.code)
		}
	}
	if objects := f.result("board.get", nil)["objects"].([]any); len(objects) != 0 {
		t.Fatalf("refused create left broken objects: %v", objects)
	}
	f.result("object.create", create("justfile", 2))
	f.result("object.create", create("makefile", 1))
	for _, params := range []map[string]any{create("missing", 1), create("justfile", 3)} {
		delete(params, "requireLocation")
		f.result("object.create", params)
	}
}

func TestCodePreviewWindowAndRevisionGuards(t *testing.T) {
	f := newFixture(t)
	var lines []string
	for i := 1; i <= 450; i++ {
		lines = append(lines, fmt.Sprintf("line %d", i))
	}
	put := func(rows []string) { codeFile(t, f.board.Root(), "a.go", strings.Join(rows, "\r\n")+"\r\n") }
	put(lines)
	id := codeTile(f, map[string]any{"path": "a.go", "range": map[string]any{"start": 10.0, "end": 11.0}, "anchor": "line 10"})
	board := f.result("board.get", nil)
	p := map[string]any{"id": id, "board": board["board"], "opening": board["opening"], "rev": 1.0}
	got := codeView(t, f, p)
	if got.Opening != board["opening"] || got.Rev != 1 || got.StartLine != 7 || got.TotalLines != len(lines) || got.Truncated ||
		!reflect.DeepEqual(got.Lines, lines[6:206]) || got.HighlightStart == nil || *got.HighlightStart != 10 || *got.HighlightEnd != 11 || *got.RangeState != "live" {
		t.Fatalf("initial window: %+v", got)
	}
	put(append([]string{"inserted", "inserted"}, lines...))
	got = codeView(t, f, p)
	if got.StartLine != 9 || got.HighlightStart == nil || *got.HighlightStart != 12 || *got.HighlightEnd != 13 || *got.RangeState != "moved" {
		t.Fatalf("moved range: %+v", got)
	}
	lines[9] = "removed"
	put(lines)
	got = codeView(t, f, p)
	if got.StartLine != 1 || got.HighlightStart != nil || got.RangeState == nil || *got.RangeState != "stale" {
		t.Fatalf("stale range: %+v", got)
	}
	got = codeView(t, f, map[string]any{"id": id, "startLine": 48.0, "maxLines": 400.0})
	if got.StartLine != 48 || !reflect.DeepEqual(got.Lines, lines[47:447]) || got.Truncated {
		t.Fatalf("explicit window: start=%d count=%d truncated=%t", got.StartLine, len(got.Lines), got.Truncated)
	}
	got = codeView(t, f, map[string]any{"id": id, "startLine": 1e100})
	if got.StartLine != len(lines) || !reflect.DeepEqual(got.Lines, lines[len(lines)-1:]) {
		t.Fatalf("past EOF: %+v", got)
	}

	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"caption": "new revision"}})
	if code, _ := errorOf(f.call("code.preview", p)); code != "conflict" {
		t.Fatalf("old rev: %s", code)
	}
	f.result("board.close", map[string]any{"board": board["board"]})
	f.result("board.open", map[string]any{"root": board["root"]})
	delete(p, "rev")
	if code, _ := errorOf(f.call("code.preview", p)); code != "conflict" {
		t.Fatalf("old opening: %s", code)
	}
	delete(p, "board")
	if code, _ := errorOf(f.call("code.preview", p)); code != "invalid_params" {
		t.Fatalf("opening without board: %s", code)
	}
}

func TestCodePreviewScopesDuplicateIDs(t *testing.T) {
	f := newFixture(t)
	codeFile(t, f.board.Root(), "a.go", "first")
	id := codeTile(f, map[string]any{"path": "a.go"})
	other, root := f.openBoard("duplicate")
	codeFile(t, root, "a.go", "second")
	f.router.reg.Mu.Lock()
	duplicate, _ := f.router.reg.Board(other)
	duplicate.Objects()[id] = f.board.Objects()[id]
	f.router.reg.Mu.Unlock()

	if code, _ := errorOf(f.call("code.preview", map[string]any{"id": id})); code != "invalid_params" {
		t.Fatalf("ambiguous ID without board: %s", code)
	}
	for _, board := range []struct{ id, opening, text string }{
		{f.board.ID(), f.board.Opening(), "first"},
		{duplicate.ID(), duplicate.Opening(), "second"},
	} {
		got := codeView(t, f, map[string]any{"id": id, "board": board.id, "opening": board.opening})
		if got.Opening != board.opening || !reflect.DeepEqual(got.Lines, []string{board.text}) {
			t.Errorf("preview on %s: %+v", board.id, got)
		}
	}
	if code, _ := errorOf(f.call("code.preview", map[string]any{"id": id, "board": other, "opening": f.board.Opening()})); code != "conflict" {
		t.Fatalf("opening of a different board with the same ID: %s", code)
	}
}

func TestCodePreviewRefusesUnauthorizedPathsAndMalformedRequests(t *testing.T) {
	f := newFixture(t)
	outside := t.TempDir()
	codeFile(t, outside, "private.go", "private")
	codeFile(t, f.board.Root(), "inside.go", "inside")
	for path, target := range map[string]string{"escape.go": filepath.Join(outside, "private.go"), "inside-link.go": "inside.go", "sub": outside} {
		if err := os.Symlink(target, filepath.Join(f.board.Root(), path)); err != nil {
			t.Fatal(err)
		}
	}
	for _, path := range []string{filepath.Join(outside, "private.go"), "../private.go", "escape.go", "inside-link.go", "sub/private.go", "~/private.go", "bad\x00.go"} {
		id := codeTile(f, map[string]any{"path": path})
		if code, _ := errorOf(f.call("code.preview", map[string]any{"id": id})); code != "refused" {
			t.Errorf("path %q: %s", path, code)
		}
	}
	if err := unix.Mkfifo(filepath.Join(f.board.Root(), "fifo.go"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{"fifo.go", "missing.go"} {
		id := codeTile(f, map[string]any{"path": path})
		if code, _ := errorOf(f.call("code.preview", map[string]any{"id": id})); code != "not_found" {
			t.Errorf("path %q: %s", path, code)
		}
	}
	wrong := idOf(f.result("object.create", note(0, map[string]any{"text": "not code"})))
	if code, _ := errorOf(f.call("code.preview", map[string]any{"id": wrong})); code != "invalid_params" {
		t.Fatal(code)
	}
	id := codeTile(f, map[string]any{"path": "inside.go"})
	for name, values := range map[string][]any{
		"startLine": {nil, true, "1", 0.0, -1.0, 1.5},
		"maxLines":  {nil, true, "1", 0.0, -1.0, 1.5, 401.0},
		"rev":       {nil, "1", 0.0, 1.5},
		"opening":   {nil, "", 1.0},
		"path":      {"inside.go"},
	} {
		for _, v := range values {
			params := map[string]any{"id": id, "board": f.board.ID(), name: v}
			if code, _ := errorOf(f.call("code.preview", params)); code != "invalid_params" {
				t.Errorf("%s=%v: %s", name, v, code)
			}
		}
	}
}

func TestCreateRangedCodeRefusesUnscopedNonRegularAndOversizeSources(t *testing.T) {
	f := newFixture(t)
	root := f.board.Root()
	outside := filepath.Join(filepath.Dir(root), "outside.go")
	codeFile(t, filepath.Dir(root), "outside.go", "private\n")
	codeFile(t, root, "inside.go", "visible\n")
	if err := os.Symlink(outside, filepath.Join(root, "escape.go")); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("inside.go", filepath.Join(root, "alias.go")); err != nil {
		t.Fatal(err)
	}
	if err := unix.Mkfifo(filepath.Join(root, "fifo.go"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filepath.Join(root, "directory"), 0o700); err != nil {
		t.Fatal(err)
	}
	codeFile(t, root, "large.go", "visible\n"+strings.Repeat("x", 1<<20))

	for _, tc := range []struct{ path, code string }{
		{outside, "refused"}, {"../outside.go", "refused"}, {"escape.go", "refused"},
		{"alias.go", "refused"}, {"fifo.go", "refused"}, {"directory", "refused"},
		{"large.go", "unreadable"},
	} {
		t.Run(tc.path, func(t *testing.T) {
			props := map[string]any{"path": tc.path, "range": map[string]any{"start": 1.0, "end": 1.0}}
			p := map[string]any{"type": "code", "props": props}
			if code, message := errorOf(f.call("object.create", p)); code != tc.code {
				t.Errorf("create: %s %s, want %s", code, message, tc.code)
			}
			p["size"] = "fit"
			if got := f.call("object.create", p); got["ok"] != false {
				t.Errorf("fit bypassed the source boundary: %v", got)
			}
			if len(f.board.Objects()) != 0 {
				t.Fatal("refused create changed the board")
			}
			status, ok := measure.CodeRangeStatus(props, root)
			if !ok || status["state"] != "stale" || status["range"] != nil {
				t.Errorf("write-path range status used refused source: %v", status)
			}
		})
	}
	id := codeTile(f, map[string]any{"path": "inside.go", "range": map[string]any{"start": 1.0, "end": 1.0}})
	got := f.result("object.get", map[string]any{"id": id})
	if status := asMap(got["rangeStatus"]); status["state"] != "live" {
		t.Fatalf("allowed source did not resolve its range: %v", got)
	}
}

func TestCodePreviewCapsAndDecodesSource(t *testing.T) {
	f := newFixture(t)
	root := f.board.Root()
	for _, test := range []struct {
		name, data string
		binary     bool
	}{
		{"binary", "abc\x00def", true},
		{"empty", "", false},
	} {
		codeFile(t, root, test.name, test.data)
		id := codeTile(f, map[string]any{"path": test.name})
		got := codeView(t, f, map[string]any{"id": id, "startLine": 4.0})
		if got.Binary != test.binary || got.StartLine != 1 || got.TotalLines != 0 || !reflect.DeepEqual(got.Lines, []string{}) {
			t.Errorf("%s: %+v", test.name, got)
		}
	}
	long := strings.Repeat("🙂", 512)
	codeFile(t, root, "large", "\tbad\xe2\x82?\n"+long+strings.Repeat("x", 1<<20))
	id := codeTile(f, map[string]any{"path": "large"})
	got := codeView(t, f, map[string]any{"id": id})
	if !got.Truncated || got.TruncatedLine == nil || !*got.TruncatedLine || got.TotalLines != 2 || !reflect.DeepEqual(got.Lines, []string{"\tbad�?", long}) {
		t.Fatalf("oversized file: lines=%v count=%d truncated=%t shortened=%v", len(got.Lines), got.TotalLines, got.Truncated, got.TruncatedLine)
	}
	codeFile(t, root, "many", strings.Repeat("\n", measure.CodePreviewLineLimit-1)+"last shown\nnot shown\n")
	id = codeTile(f, map[string]any{"path": "many"})
	got = codeView(t, f, map[string]any{"id": id, "startLine": 50001.0})
	if !got.Truncated || got.TotalLines != measure.CodePreviewLineLimit || got.StartLine != got.TotalLines || !reflect.DeepEqual(got.Lines, []string{"last shown"}) {
		t.Fatalf("line cap: %+v", got)
	}
}

func TestCodePreviewUsesTheGuardedSnapshotDuringAnUpdate(t *testing.T) {
	f := newFixture(t)
	codeFile(t, f.board.Root(), "old", "old contents")
	codeFile(t, f.board.Root(), "new", "new contents")
	id := codeTile(f, map[string]any{"path": "old"})
	started, release := make(chan struct{}), make(chan struct{})
	unblock := sync.OnceFunc(func() { close(release) })
	t.Cleanup(unblock)
	f.router.readCodePreview = func(ctx context.Context, props map[string]any, root string, start, count int) (api.CodePreview, error) {
		close(started)
		<-release
		return measure.ReadCodePreview(ctx, props, root, start, count)
	}
	c := &conn{}
	done := make(chan any, 1)
	go func() {
		done <- f.router.HandleConn(map[string]any{"id": "preview", "method": "code.preview", "params": map[string]any{
			"id": id, "board": f.board.ID(), "opening": f.board.Opening(), "rev": 1.0,
		}}, c)
	}()
	waitFor(t, started, "the guarded preview")
	updated := make(chan map[string]any, 1)
	go func() {
		updated <- f.router.HandleConn(map[string]any{"id": "update", "method": "object.update", "params": map[string]any{
			"id": id, "props": map[string]any{"path": "new"},
		}}, &conn{}).(map[string]any)
	}()
	select {
	case reply := <-updated:
		if reply["ok"] != true {
			t.Fatalf("concurrent update: %v", reply)
		}
	case <-time.After(time.Second):
		t.Fatal("concurrent update did not reply")
	}
	unblock()
	select {
	case reply := <-done:
		sent := c.messages()
		if reply != nil || len(sent) != 1 || sent[0]["ok"] != true {
			t.Fatalf("guarded preview: %v %v", reply, sent)
		}
		got := sent[0]["result"].(api.CodePreview)
		if got.Rev != 1 || got.Opening != f.board.Opening() || !reflect.DeepEqual(got.Lines, []string{"old contents"}) {
			t.Fatalf("reply tagged with old revision read the updated tile: %+v", got)
		}
	case <-time.After(time.Second):
		t.Fatal("guarded preview did not reply")
	}
}

func TestCodePreviewCancelKeepsWorkersBoundedAndBoardResponsive(t *testing.T) {
	f := newFixture(t)
	root := f.board.Root()
	codeFile(t, root, "held", "old")
	codeFile(t, root, "next", "new")
	id := codeTile(f, map[string]any{"path": "held"})
	held := make(chan struct{}, 2)
	release := make(chan struct{})
	unblock := sync.OnceFunc(func() { close(release) })
	t.Cleanup(unblock)
	f.router.readCodePreview = func(ctx context.Context, props map[string]any, root string, start, count int) (api.CodePreview, error) {
		if props["path"] == "held" {
			held <- struct{}{}
			<-release
		}
		return measure.ReadCodePreview(ctx, props, root, start, count)
	}
	call := func(c *conn) <-chan any {
		done := make(chan any, 1)
		go func() {
			done <- f.router.HandleConn(map[string]any{"id": "preview", "method": "code.preview", "params": map[string]any{"id": id}}, c)
		}()
		return done
	}
	first, second := &conn{}, &conn{}
	a, b := call(first), call(second)
	for range 2 {
		waitFor(t, held, "the preview worker to enter its read")
	}
	first.close()
	select {
	case got := <-a:
		if got != nil {
			t.Fatalf("a canceled request replied: %v", got)
		}
	case <-time.After(time.Second):
		t.Fatal("the disconnected request waited for the blocked read")
	}
	update := make(chan map[string]any, 1)
	go func() {
		update <- f.router.HandleConn(map[string]any{"id": "update", "method": "object.update", "params": map[string]any{
			"id": id, "props": map[string]any{"path": "next"},
		}}, &conn{}).(map[string]any)
	}()
	select {
	case got := <-update:
		if got["ok"] != true {
			t.Fatalf("write while previews were held: %v", got)
		}
	case <-time.After(time.Second):
		t.Fatal("preview worker still held the board lock")
	}
	select {
	case got := <-b:
		if code, _ := errorOf(got.(map[string]any)); code != "timeout" {
			t.Fatalf("blocked read did not time out: %v", got)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("deadline did not return while the read was blocked")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 25*time.Millisecond)
	defer cancel()
	queued := &conn{ctx: ctx}
	select {
	case got := <-call(queued):
		if got != nil || len(queued.messages()) != 0 {
			t.Fatalf("request was admitted while canceled workers still held both slots: %v %v", got, queued.messages())
		}
	case <-time.After(time.Second):
		t.Fatal("queued request ignored connection cancellation")
	}
	unblock()
	if got := codeView(t, f, map[string]any{"id": id}); got.Rev != 2 || !reflect.DeepEqual(got.Lines, []string{"new"}) {
		t.Fatalf("next read did not resume at the new revision: %+v", got)
	}
}

func TestCodePreviewQueueLeavesTheFullReadBudget(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		r := &Router{
			codePreviewSlots: make(chan struct{}, 2),
			readCodePreview: func(ctx context.Context, _ map[string]any, _ string, _, _ int) (api.CodePreview, error) {
				time.Sleep(1500 * time.Millisecond)
				return api.CodePreview{Lines: []string{"loaded"}}, ctx.Err()
			},
		}
		for range 2 {
			r.codePreviewSlots <- struct{}{}
		}
		go func() {
			time.Sleep(time.Second)
			<-r.codePreviewSlots
			<-r.codePreviewSlots
		}()
		c := &conn{}
		reply := r.replyCodePreview(c, codePreviewRead{})
		sent := c.messages()
		if reply != nil || len(sent) != 1 || sent[0]["ok"] != true {
			t.Fatalf("queued preview did not finish its read: %v %v", reply, sent)
		}
	})
}

func TestCodePreviewWorkerPanicReturnsInternalAndReleasesSlot(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		r := &Router{
			codePreviewSlots: make(chan struct{}, 1),
			readCodePreview: func(ctx context.Context, _ map[string]any, _ string, start, _ int) (api.CodePreview, error) {
				switch start {
				case 1:
					panic("failed read")
				case 2:
					<-ctx.Done()
					panic("failed read after timeout")
				default:
					return api.CodePreview{Lines: []string{"loaded"}}, nil
				}
			},
		}
		for start, want := range []string{api.CodeInternal, api.CodeTimeout} {
			reply := r.replyCodePreview(&conn{}, codePreviewRead{start: start + 1})
			if got, ok := reply.(map[string]any); !ok {
				t.Fatalf("want %s, got %v", want, reply)
			} else if code, _ := errorOf(got); code != want {
				t.Fatalf("want %s, got %v", want, reply)
			}
			c := &conn{}
			reply = r.replyCodePreview(c, codePreviewRead{start: 3})
			sent := c.messages()
			if reply != nil || len(sent) != 1 || sent[0]["ok"] != true {
				t.Fatalf("preview slot unavailable after %s: %v %v", want, reply, sent)
			}
		}
	})
}
