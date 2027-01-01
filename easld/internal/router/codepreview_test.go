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
	if err := os.Symlink("justfile", filepath.Join(root, "alias")); err != nil {
		t.Fatal(err)
	}
	realRoot, err := filepath.EvalSymlinks(root)
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		path string
		line float64
		code string
	}{
		{"justfile", 2, ""},
		{"./justfile", 2, ""},
		{filepath.Join(root, "justfile"), 2, ""},
		{"justfile", 3, "invalid_params"},
		{"justfile", 1.5, "invalid_params"},
		{"empty", 1, "invalid_params"},
		{"makefile", 1, "not_found"},
		{"directory", 1, "refused"},
		{"escape", 1, "refused"},
		{"alias", 1, "refused"},
		{filepath.Join(outside, "private"), 1, "refused"},
	} {
		reply := f.call("code.validate_location", map[string]any{
			"board": f.board.ID(), "opening": f.board.Opening(), "path": tc.path, "line": tc.line,
		})
		if code, _ := errorOf(reply); code != tc.code || (reply["ok"] == true) != (tc.code == "") {
			t.Errorf("validate %s:%g: %v, want %q", tc.path, tc.line, reply, tc.code)
		}
		if tc.code == "" {
			want := map[string]any{"path": filepath.Join(realRoot, "justfile"), "matches": map[string]int{}}
			if !reflect.DeepEqual(reply["result"], want) {
				t.Errorf("validate %q = %v, want %v", tc.path, reply, want)
			}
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
	validate := func() map[string]any {
		return f.result("code.validate_location", map[string]any{
			"board": f.board.ID(), "opening": f.board.Opening(), "path": "./justfile", "line": 2.0,
		})
	}
	first := validate()
	if !reflect.DeepEqual(first["matches"], map[string]int{}) {
		t.Fatalf("first validation: %v", first)
	}
	strict := create(first["path"].(string), 2)
	winner := idOf(f.result("object.create", strict))
	if second := validate(); !reflect.DeepEqual(second["matches"], map[string]int{winner: f.board.Objects()[winner].Rev}) {
		t.Fatalf("second validation did not find the strict create: %v", second)
	}
	if code, _ := errorOf(f.call("object.create", strict)); code != api.CodeConflict {
		t.Fatalf("strict create with an existing match: %s", code)
	}
	if objects := f.result("board.get", nil)["objects"].([]any); len(objects) != 1 || asMap(objects[0])["id"] != winner {
		t.Fatalf("repeat left objects other than the winner: %v", objects)
	}
	f.result("object.create", create("makefile", 1))
	for _, params := range []map[string]any{create("missing", 1), create("justfile", 3)} {
		params["requireLocation"] = "true"
		if code, _ := errorOf(f.call("object.create", params)); code != api.CodeInvalidParams {
			t.Errorf("non-boolean requireLocation: %s", code)
		}
		params["requireLocation"] = false
		f.result("object.create", params)
		delete(params, "requireLocation")
		f.result("object.create", params)
	}
}

func TestCodeLocationWholeFileAndExactRanges(t *testing.T) {
	f := newFixture(t)
	root := f.board.Root()
	codeFile(t, root, "source", "one\ntwo\nthree\nfour\n")
	codeFile(t, root, "empty", "")
	query := func(path string, lines ...float64) map[string]any {
		p := map[string]any{"board": f.board.ID(), "opening": f.board.Opening(), "path": path}
		if len(lines) != 0 {
			p["line"] = lines[0]
		}
		if len(lines) == 2 {
			p["endLine"] = lines[1]
		}
		return p
	}
	create := func(path string, lines ...float64) map[string]any {
		props := map[string]any{"path": path}
		if len(lines) == 2 {
			props["range"] = map[string]any{"start": lines[0], "end": lines[1]}
		}
		return map[string]any{
			"board": f.board.ID(), "opening": f.board.Opening(), "type": "code",
			"props": props, "requireLocation": true,
		}
	}
	assertError := func(method string, params map[string]any, expected string) {
		t.Helper()
		if reply := f.call(method, params); reply["ok"] == true {
			t.Fatalf("%s accepted %v, wanted %s", method, params, expected)
		} else if code, _ := errorOf(reply); code != expected {
			t.Fatalf("%s %v: %v, wanted %s", method, params, reply, expected)
		}
	}
	assertMatches := func(params map[string]any, ids ...string) {
		t.Helper()
		want := map[string]int{}
		for _, id := range ids {
			want[id] = f.board.Objects()[id].Rev
		}
		if got := f.result("code.validate_location", params)["matches"]; !reflect.DeepEqual(got, want) {
			t.Fatalf("%v matched %v, wanted %v", params, got, want)
		}
	}
	for _, bounds := range [][2]float64{{0, 2}, {3, 2}, {2, 2.5}, {2, 5}} {
		assertError("code.validate_location", query("source", bounds[:]...), api.CodeInvalidParams)
		assertError("object.create", create("source", bounds[:]...), api.CodeInvalidParams)
	}
	endOnly := query("source")
	endOnly["endLine"] = 2.0
	assertError("code.validate_location", endOnly, api.CodeInvalidParams)
	assertError("code.validate_location", query("missing"), api.CodeNotFound)
	assertError("object.create", create("missing"), api.CodeNotFound)

	empty := idOf(f.result("object.create", create("empty")))
	assertMatches(query("empty"), empty)
	assertError("object.create", create("./empty"), api.CodeConflict)
	assertMatches(query("source"))
	whole := idOf(f.result("object.create", create("source")))
	assertMatches(query("source"), whole)
	assertMatches(query("source", 2), whole)
	assertError("object.create", create("source", 2, 2), api.CodeConflict)
	assertMatches(query("source", 2, 3))
	winner := idOf(f.result("object.create", create("./source", 2, 3)))
	assertMatches(query("source", 2, 3), winner)
	assertError("object.create", create("source", 2, 3), api.CodeConflict)
	overlap := idOf(f.result("object.create", create("source", 2, 4)))
	assertMatches(query("source", 2, 4), overlap)
	assertMatches(query("source", 2, 3), winner)
	assertMatches(query("source"), whole)
}

func TestCodeLocationMatchesOnlyAuthorizedSavedSources(t *testing.T) {
	for _, throughSymlink := range []bool{false, true} {
		t.Run(fmt.Sprintf("symlink=%v", throughSymlink), func(t *testing.T) {
			f := newFixture(t)
			root, id := f.board.Root(), f.board.ID()
			codeFile(t, root, "justfile", "first\nsecond\n")
			if throughSymlink {
				alias := filepath.Join(filepath.Dir(root), "linked")
				if err := os.Symlink(root, alias); err != nil {
					t.Fatal(err)
				}
				id = f.result("board.open", map[string]any{"root": alias})["board"].(string)
				if got := f.result("board.get", map[string]any{"board": id})["root"]; got != alias {
					t.Fatalf("expected the board's lexical alias, got %v", got)
				}
			}
			create := func(props map[string]any) string {
				return idOf(f.result("object.create", map[string]any{
					"board": id, "type": "code", "props": props, "overlap": "allow",
					"viewer": testViewer, "step": 1.0,
					"frame": map[string]any{"x": 0.0, "y": 0.0, "w": 300.0, "h": 200.0},
				}))
			}
			unrelated := filepath.Join(filepath.Dir(root), "unrelated")
			if err := os.Mkdir(unrelated, 0o700); err != nil {
				t.Fatal(err)
			}
			refused := create(map[string]any{"root": unrelated, "path": "../root/justfile"})
			create(map[string]any{"path": "~/../justfile"})
			singleton := create(map[string]any{"path": "./justfile", "range": map[string]any{"start": 1.0, "end": 1.0}})
			create(map[string]any{"path": "./justfile", "range": map[string]any{"start": 1.0, "end": 2.0}})
			create(map[string]any{"path": "./justfile", "range": map[string]any{"start": 2.0, "end": 2.0}})
			create(map[string]any{"path": "./justfile", "pinnedCommit": strings.Repeat("a", 40)})
			f.result("object.create", map[string]any{
				"board": id, "type": "code", "props": map[string]any{"path": "./justfile"}, "overlap": "allow",
				"frame": map[string]any{"x": 0.0, "y": 0.0, "w": 0.0, "h": 200.0},
			})
			saved := create(map[string]any{"path": "./justfile"})
			second := create(map[string]any{"path": "justfile"})
			manifest := f.result("board.get", map[string]any{"board": id})
			if code, _ := errorOf(f.call("code.preview", map[string]any{"board": id, "id": refused})); code != "refused" {
				t.Fatalf("code.preview allowed the invalid saved root: %q", code)
			}
			one := asMap(f.result("object.get", map[string]any{"board": id, "id": singleton})["object"])
			for _, query := range []string{"justfile", "./justfile"} {
				result := f.result("code.validate_location", map[string]any{
					"board": id, "opening": manifest["opening"], "path": query, "line": 1.0,
				})
				want := map[string]any{
					"path":    filepath.Join(measure.RealPath(root), "justfile"),
					"matches": map[string]int{saved: 1, second: 1, singleton: int(one["rev"].(float64))},
				}
				if !reflect.DeepEqual(result, want) {
					t.Errorf("validate %q = %v, want %v", query, result, want)
				}
			}
		})
	}
}

func TestStrictCodeCreateConflictsWithConcurrentMatch(t *testing.T) {
	for _, tc := range []struct {
		name, method string
		first, last  float64
	}{
		{"single-line", "object.create", 1, 1},
		{"batch", "object.batch", 1, 1},
		{"whole-file", "object.create", 0, 0},
		{"range", "object.create", 1, 2},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newFixture(t)
			codeFile(t, f.board.Root(), "source", "one\ntwo\n")
			query := map[string]any{"board": f.board.ID(), "opening": f.board.Opening(), "path": "./source"}
			var span map[string]any
			if tc.first != 0 {
				query["line"] = tc.first
				span = map[string]any{"start": tc.first, "end": tc.last}
				if tc.first != tc.last {
					query["endLine"] = tc.last
				}
			}
			first := f.result("code.validate_location", query)
			if !reflect.DeepEqual(first["matches"], map[string]int{}) {
				t.Fatalf("initial validation: %v", first)
			}
			props := map[string]any{"path": first["path"]}
			if span != nil {
				props["range"] = span
			}
			strict := map[string]any{
				"board": query["board"], "opening": query["opening"], "type": "code", "requireLocation": true,
				"props": props,
			}
			params := strict
			if tc.method == "object.batch" {
				params = map[string]any{"board": query["board"], "ops": []any{
					fitOp("object.create", note(0, map[string]any{"markdown": "also rolled back"})),
					fitOp("object.create", strict),
				}}
			}

			entered, release := make(chan struct{}), make(chan struct{})
			unblock := sync.OnceFunc(func() { close(release) })
			c := &conn{}
			defer c.close()
			defer unblock()
			read := f.router.readLiveCode
			f.router.readLiveCode = func(ctx context.Context, props map[string]any, root string, ref *measure.RefSource) *measure.CodeSnapshot {
				got := read(ctx, props, root, ref)
				if props["path"] == first["path"] {
					close(entered)
					<-release
				}
				return got
			}
			reply := make(chan map[string]any, 1)
			go func() {
				reply <- asMap(f.router.HandleConn(map[string]any{"id": "strict", "method": tc.method, "params": params}, c))
			}()
			waitFor(t, entered, "the strict create's source read")
			winnerProps := map[string]any{"path": "./source"}
			if tc.first != tc.last {
				winnerProps["range"] = span
			}
			winner := codeTile(f, winnerProps)
			unblock()
			select {
			case got := <-reply:
				if code, _ := errorOf(got); code != api.CodeConflict {
					t.Fatalf("stale strict create: %v", got)
				}
			case <-time.After(time.Second):
				t.Fatal("strict create did not return after the source read")
			}
			if objects := f.result("board.get", nil)["objects"].([]any); len(objects) != 1 || asMap(objects[0])["id"] != winner {
				t.Fatalf("concurrent writes left objects other than the winner: %v", objects)
			}
			if second := f.result("code.validate_location", query); !reflect.DeepEqual(second["matches"], map[string]int{winner: 1}) {
				t.Fatalf("fresh validation did not find the winner: %v", second)
			}
		})
	}
}

func TestCodeLocationReadLeavesRegistryUnlocked(t *testing.T) {
	for _, tc := range []struct {
		name, method          string
		fit, reopen, checkout bool
		moveCaller            bool
	}{
		{name: "preflight", method: "code.validate_location"},
		{name: "preflight-reopened", method: "code.validate_location", reopen: true},
		{name: "create", method: "object.create"},
		{name: "fitted-create", method: "object.create", fit: true},
		{name: "create-reopened", method: "object.create", reopen: true},
		{name: "batch", method: "object.batch", fit: true},
		{name: "batch-reopened", method: "object.batch", reopen: true},
		{name: "checkout-create", method: "object.create", fit: true, checkout: true},
		{name: "checkout-create-reopened", method: "object.create", fit: true, checkout: true, reopen: true},
		{name: "checkout-batch", method: "object.batch", fit: true, checkout: true},
		{name: "checkout-caller-moved", method: "object.create", checkout: true, moveCaller: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newFixture(t)
			id, opening, root := f.board.ID(), f.board.Opening(), f.board.Root()
			other := f.result("board.open", map[string]any{"root": t.TempDir()})["board"]
			line := strings.Repeat("x", 160)
			entered, release := make(chan struct{}), make(chan struct{})
			var caller, checkout string
			var lookups int
			unblock := sync.OnceFunc(func() { close(release) })
			if tc.checkout {
				root = t.TempDir()
				git(t, root, "init", "-q", "-b", "main")
				git(t, root, "commit", "-q", "--allow-empty", "-m", "seed")
				checkout = filepath.Join(t.TempDir(), "feature")
				git(t, root, "worktree", "add", "-q", "-b", "feature", checkout)
				codeFile(t, checkout, "source", line+"\n")
				id = stringOf(f.result("board.open", map[string]any{"root": root})["board"])
				opening = stringOf(f.result("board.get", map[string]any{"board": id})["opening"])
				caller = idOf(f.result("object.create", map[string]any{
					"board": id, "type": "terminal", "props": map[string]any{"cwd": checkout},
				}))
				lookup := f.router.codeCounterpart
				f.router.codeCounterpart = func(root, cwd string) (string, bool) {
					lookups++
					if lookups == 1 {
						close(entered)
						<-release
					}
					return lookup(root, cwd)
				}
			} else {
				codeFile(t, root, "source", line+"\n")
				read := f.router.readLiveCode
				f.router.readLiveCode = func(ctx context.Context, props map[string]any, root string, ref *measure.RefSource) *measure.CodeSnapshot {
					snapshot := read(ctx, props, root, ref)
					close(entered)
					<-release
					return snapshot
				}
			}
			params := map[string]any{"board": id, "opening": opening, "path": "./source", "line": 1.0}
			if tc.method != "code.validate_location" {
				params = map[string]any{
					"board": id, "opening": opening, "type": "code", "requireLocation": true,
					"props": map[string]any{"path": "source", "range": map[string]any{"start": 1.0, "end": 1.0}},
				}
				if tc.checkout {
					params["caller"] = caller
				}
				if tc.fit {
					params["size"] = "fit"
				}
				if tc.method == "object.batch" {
					params = map[string]any{"board": id, "ops": []any{
						fitOp("object.create", params),
						fitOp("object.update", map[string]any{"id": "$0", "size": "fit"}),
					}}
				}
			}
			request := func(c *conn, method string, params map[string]any) <-chan map[string]any {
				reply := make(chan map[string]any, 1)
				go func() {
					reply <- asMap(f.router.HandleConn(map[string]any{"id": method, "method": method, "params": params}, c))
					close(reply)
				}()
				return reply
			}
			await := func(reply <-chan map[string]any, what string) map[string]any {
				t.Helper()
				select {
				case got := <-reply:
					return got
				case <-time.After(time.Second):
					t.Fatalf("%s waited for blocked work", what)
					return nil
				}
			}
			c := &conn{}
			reply := request(c, tc.method, params)
			defer func() {
				c.close()
				unblock()
				await(reply, "source request cleanup")
			}()
			waitFor(t, entered, "the gated source or checkout lookup")
			if got := await(request(&conn{}, "board.get", map[string]any{"board": other}), "unrelated board.get"); got["ok"] != true || asMap(got["result"])["board"] != other {
				t.Fatalf("unrelated board.get: %v", got)
			}
			if tc.reopen {
				f.result("board.close", map[string]any{"board": id})
				f.result("board.open", map[string]any{"root": root})
			} else if tc.moveCaller {
				f.result("object.update", map[string]any{"board": id, "id": caller, "props": map[string]any{"cwd": root}})
			} else if !tc.checkout {
				if err := os.Remove(filepath.Join(root, "source")); err != nil {
					t.Fatal(err)
				}
			}

			job := make(chan struct{})
			defer close(job)
			f.router.reg.Mu.Lock()
			f.router.queueSession(func() { <-job })
			f.router.reg.Mu.Unlock()
			unblock()
			got := await(reply, tc.method)
			if tc.checkout && lookups != 1 {
				t.Fatalf("checkout looked up %d times, want 1", lookups)
			}
			if tc.reopen || tc.moveCaller {
				if code, _ := errorOf(got); code != api.CodeConflict {
					t.Fatalf("request for the old board or caller did not conflict: %v", got)
				}
				board := f.result("board.get", map[string]any{"board": id})
				objects := board["objects"].([]any)
				if (tc.reopen && board["opening"] == opening) || (!tc.checkout && len(objects) != 0) ||
					(tc.checkout && (len(objects) != 1 || asMap(objects[0])["id"] != caller)) {
					t.Fatalf("request affected the board after its opening or caller changed: %v", board)
				}
				return
			}
			if got["ok"] != true {
				t.Fatalf("did not use the prepared source after it disappeared: %v", got)
			}
			if tc.method != "code.validate_location" {
				result := asMap(got["result"])
				if tc.method == "object.batch" {
					result = asMap(result["results"].([]any)[0])
				}
				if tc.checkout {
					o := asMap(f.result("object.get", map[string]any{"board": id, "id": idOf(result)})["object"])
					if props := propsOf(o); props["path"] != filepath.Join(checkout, "source") || props["anchor"] != line {
						t.Fatalf("did not use the caller's checkout source: %v", o)
					}
					return
				}
				o := f.board.Objects()[idOf(result)]
				if o.Props["anchor"] != line || o.Frame.W <= 640 {
					t.Fatalf("did not size and anchor from the prepared source: %+v", o)
				}
			}
		})
	}
}

func TestCancelledCodeLocationReadKeepsItsSlot(t *testing.T) {
	t.Run("source", func(t *testing.T) { testCancelledCodeLocationReadKeepsItsSlot(t, false) })
	t.Run("checkout", func(t *testing.T) { testCancelledCodeLocationReadKeepsItsSlot(t, true) })
}

func testCancelledCodeLocationReadKeepsItsSlot(t *testing.T, checkout bool) {
	f := newFixture(t)
	root, id, opening := f.board.Root(), f.board.ID(), f.board.Opening()
	codeFile(t, root, "source", "line\n")
	var caller string
	if checkout {
		caller = idOf(f.result("object.create", map[string]any{
			"type": "terminal", "props": map[string]any{"cwd": root},
		}))
	}
	synctest.Test(t, func(t *testing.T) {
		f.router.codeLocationSlots = make(chan struct{}, 1)
		entered, release := make(chan struct{}), make(chan struct{})
		unblock := sync.OnceFunc(func() { close(release) })
		defer unblock()
		if checkout {
			lookup := f.router.codeCounterpart
			f.router.codeCounterpart = func(root, cwd string) (string, bool) {
				close(entered)
				<-release
				return lookup(root, cwd)
			}
		} else {
			read := f.router.readLiveCode
			f.router.readLiveCode = func(ctx context.Context, props map[string]any, root string, ref *measure.RefSource) *measure.CodeSnapshot {
				if props["path"] == "./source" {
					close(entered)
					<-release
				}
				return read(ctx, props, root, ref)
			}
		}
		call := func(c *conn, path string) <-chan map[string]any {
			reply := make(chan map[string]any, 1)
			method := "code.validate_location"
			params := map[string]any{"board": id, "opening": opening, "path": path, "line": 1.0}
			if checkout && path == "./source" {
				method = "object.create"
				params = map[string]any{
					"board": id, "opening": opening, "type": "code", "requireLocation": true, "caller": caller,
					"props": map[string]any{"path": path, "range": map[string]any{"start": 1.0, "end": 1.0}},
				}
			}
			go func() {
				reply <- asMap(f.router.HandleConn(map[string]any{
					"id": path, "method": method, "params": params,
				}, c))
			}()
			return reply
		}
		c := &conn{}
		first := call(c, "./source")
		waitFor(t, entered, "the source read to enter")
		c.close()
		select {
		case got := <-first:
			if code, _ := errorOf(got); code != api.CodeTimeout {
				t.Fatalf("cancelled source read: %v", got)
			}
		case <-time.After(time.Second):
			t.Fatal("cancellation waited for the syscall to return")
		}
		second := call(&conn{}, "source")
		synctest.Wait()
		select {
		case got := <-second:
			t.Fatalf("another read was admitted before the cancelled syscall returned: %v", got)
		default:
		}
		unblock()
		select {
		case got := <-second:
			if got["ok"] != true {
				t.Fatalf("slot was not reusable after the syscall returned: %v", got)
			}
		case <-time.After(time.Second):
			t.Fatal("the returning worker did not release its slot")
		}
	})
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
	missing := []string{"missing.go"}
	if createTestFIFO(t, filepath.Join(f.board.Root(), "fifo.go")) {
		missing = append(missing, "fifo.go")
	}
	for _, path := range missing {
		id := codeTile(f, map[string]any{"path": path})
		if code, _ := errorOf(f.call("code.preview", map[string]any{"id": id})); code != "not_found" {
			t.Errorf("path %q: %s", path, code)
		}
	}
	wrong := idOf(f.result("object.create", note(0, map[string]any{"markdown": "not code"})))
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
	hasFIFO := createTestFIFO(t, filepath.Join(root, "fifo.go"))
	if err := os.Mkdir(filepath.Join(root, "directory"), 0o700); err != nil {
		t.Fatal(err)
	}
	codeFile(t, root, "large.go", "visible\n"+strings.Repeat("x", 1<<20))

	for _, tc := range []struct{ path, code string }{
		{outside, "refused"}, {"../outside.go", "refused"}, {"escape.go", "refused"},
		{"alias.go", "refused"}, {"fifo.go", "refused"}, {"directory", "refused"},
		{"large.go", "unreadable"},
	} {
		if tc.path == "fifo.go" && !hasFIFO {
			continue
		}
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
