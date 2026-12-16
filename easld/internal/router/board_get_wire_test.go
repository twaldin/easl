package router

import (
	"encoding/json"
	"math"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/session"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// wireObjects is a board of every shape of object board.get summarizes or leaves be: long and
// short notes, HTML pages with and without submissions, code with history, a parent, an actor
// that updated, an expiry, props missing.
func wireObjects() []model.Object {
	at := time.Date(2026, 5, 6, 7, 8, 9, 123_000_000, time.UTC)
	until := time.Date(2099, 1, 2, 3, 4, 5, 600_000_000, time.UTC)
	update := model.Actor{Kind: "agent", Tile: "obj_term"}
	long := strings.Repeat("é/\"quoted\" line\n", 60)
	objects := []model.Object{
		{ID: "obj_a", Type: model.Note, Props: map[string]any{"markdown": "short"}},
		{ID: "obj_b", Type: model.Note, Props: map[string]any{"markdown": long, "title": "long"}},
		{ID: "obj_c", Type: model.HTML, Props: map[string]any{"html": "<p>x</p>", "state": map[string]any{"submitted": map[string]any{"id": "s1"}, "applied": "s0", "k": 1.0}}},
		{ID: "obj_d", Type: model.HTML, Props: map[string]any{"html": "<p>y</p>"}},
		{ID: "obj_e", Type: model.Code, Props: map[string]any{"path": "a.go", "history": []any{map[string]any{"range": []any{1.0, 2.0}}}}},
		{ID: "obj_f", Type: model.Shape, Parent: "obj_a", UpdatedBy: &update, Expires: &until, Props: map[string]any{"kind": "rect", "list": []any{[]any{1.5, nil}}}},
		{ID: "obj_g", Type: model.Shape, Props: nil},
		{ID: "obj_h", Type: model.Shape, Props: map[string]any{}},
	}
	for i := range objects {
		o := &objects[i]
		o.Frame = model.Frame{X: float64(i) * 100.25, Y: -float64(i), W: 200, H: 1e-5 * float64(i+1)}
		o.Z, o.Rev = float64(i), 1+i%3
		o.CreatedBy, o.CreatedAt, o.UpdatedAt, o.ContentUpdatedAt = model.Actor{Kind: "user"}, at, at.Add(time.Duration(i)*time.Second), at
	}
	return objects
}

// The manifest board.get writes is the bytes Encode gives the objects as event and object.get
// replies carry them (APIJSON of each, summarized), in every layout of an encoding, as every
// reply was before it was written without building them.
func TestBoardGetManifestIsTheObjectsAsTheAPICarriesThem(t *testing.T) {
	r, bd := openArrowBoard(t, wireObjects())
	reply := r.HandleConn(map[string]any{"id": "r", "method": "board.get", "params": map[string]any{"board": bd.ID()}}, &conn{}).(map[string]any)
	if reply["ok"] != true {
		t.Fatal(reply["error"])
	}
	manifest := reply["result"].(map[string]any)["objects"]

	var stored []model.Object
	for _, o := range bd.Objects() {
		stored = append(stored, o)
	}
	store.SortObjects(stored)
	var want []any
	for _, o := range bd.Reported(stored) {
		want = append(want, objectJSON(board.Summarized(o)))
	}
	for _, mode := range []struct{ pretty, slashes bool }{{false, true}, {true, true}, {false, false}, {true, false}} {
		expected, err := swiftjson.Encode(want, mode.pretty, mode.slashes)
		if err != nil {
			t.Fatal(err)
		}
		got, err := swiftjson.Encode(manifest, mode.pretty, mode.slashes)
		if err != nil {
			t.Fatal(err)
		}
		if string(got) != string(expected) {
			t.Fatalf("%+v manifest:\n%s\nwant:\n%s", mode, got, expected)
		}
	}
	if len(want) != len(wireObjects()) {
		t.Fatalf("%d objects listed", len(want))
	}
}

func TestBoardGetReportsTerminalHomeOnlyWhenAuthoritative(t *testing.T) {
	f := newFixture(t)
	home := filepath.Join(t.TempDir(), `terminal home with "quotes"`)
	f.router.Sessions = session.New("", filepath.Join(home, "zmx"))
	read := func(params map[string]any) map[string]any {
		t.Helper()
		reply := f.router.HandleConn(map[string]any{"id": "manifest", "method": "board.get", "params": params}, f.conn)
		data, err := swiftjson.Encode(reply, false, true)
		if err != nil {
			t.Fatal(err)
		}
		var decoded struct {
			OK     bool           `json:"ok"`
			Result map[string]any `json:"result"`
		}
		if err := json.Unmarshal(data, &decoded); err != nil || !decoded.OK {
			t.Fatalf("board.get: %s (%v)", data, err)
		}
		return decoded.Result
	}
	if value, present := read(map[string]any{"board": f.board.ID()})["terminalHome"]; present {
		t.Fatalf("non-owning daemon reported terminalHome: %v", value)
	}
	f.router.Owns = &session.Owner{Socket: filepath.Join(t.TempDir(), "easl.sock"), Home: home}
	owned, _ := f.openBoard("owned")
	for _, params := range []map[string]any{
		{"board": owned},
		{"board": owned, "since": 0.0, "branch": "branch"},
	} {
		if got := read(params)["terminalHome"]; got != home {
			t.Fatalf("terminalHome %q, want %q", got, home)
		}
	}
	f.router.Owns = &session.Owner{Home: "relative"}
	invalid, _ := f.openBoard("invalid")
	if value, present := read(map[string]any{"board": invalid})["terminalHome"]; present {
		t.Fatalf("invalid owner home was reported: %v", value)
	}
}

// A NaN or infinity in an object is board.get's error reply, whichever part of the object holds
// it and wherever it sorts, as the reply's encoding gave it before.
func TestBoardGetFailsOnANonFiniteNumber(t *testing.T) {
	for _, c := range []struct {
		name    string
		corrupt func(*model.Object)
		message string
	}{
		{"frame", func(o *model.Object) { o.Frame.W = math.Inf(1) }, "Unable to encode Double.infinity directly in JSON."},
		{"z", func(o *model.Object) { o.Z = math.Inf(-1) }, "Unable to encode -Double.infinity directly in JSON."},
		{"props", func(o *model.Object) { o.Props = map[string]any{"deep": []any{map[string]any{"n": math.NaN()}}} }, "Unable to encode Double.nan directly in JSON."},
	} {
		t.Run(c.name, func(t *testing.T) {
			f := newFixture(t)
			id := idOf(f.result("object.create", map[string]any{"type": "shape", "props": map[string]any{"kind": "rect"}}))
			o := f.board.Objects()[id]
			c.corrupt(&o)
			f.board.Objects()[id] = o
			code, message := errorOf(f.call("board.get", map[string]any{}))
			if code != "invalid_params" || message != c.message {
				t.Fatalf("%s: %s", code, message)
			}
		})
	}
}

// What board.get answered is bytes: changing the board's props after, in place or by an update,
// leaves it as it was, and reads racing writes share nothing with them (run with -race).
func TestBoardGetReplyDoesNotShareTheBoardsProps(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", map[string]any{"type": "shape", "props": map[string]any{
		"kind": "rect", "nested": map[string]any{"points": []any{1.0, 2.0}},
	}}))
	reply := f.router.HandleConn(map[string]any{"id": "r", "method": "board.get", "params": map[string]any{}}, f.conn)
	before, err := swiftjson.Encode(reply, false, true)
	if err != nil {
		t.Fatal(err)
	}
	nested := f.board.Objects()[id].Props["nested"].(map[string]any)
	nested["points"].([]any)[0] = 1000.0
	nested["added"] = true
	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"nested": map[string]any{"points": []any{9.0}}}})
	after, err := swiftjson.Encode(reply, false, true)
	if err != nil {
		t.Fatal(err)
	}
	if string(before) != string(after) || !strings.Contains(string(after), `"points":[1,2]`) {
		t.Fatalf("the reply followed the board:\nbefore %s\nafter  %s", before, after)
	}
}

func TestBoardGetRacesWritesWithoutSharing(t *testing.T) {
	f := newFixture(t)
	var ids []string
	for i := range 6 {
		ids = append(ids, idOf(f.result("object.create", map[string]any{"type": "shape", "props": map[string]any{
			"kind": "rect", "nested": map[string]any{"n": float64(i), "list": []any{1.0, 2.0}},
		}})))
	}
	var wg sync.WaitGroup
	for reader := range 4 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for range 40 {
				reply := f.router.HandleConn(map[string]any{"id": "r", "method": "board.get", "params": map[string]any{}}, &conn{})
				if _, err := swiftjson.Encode(reply, false, true); err != nil {
					t.Errorf("reader %d: %v", reader, err)
					return
				}
			}
		}()
	}
	for writer, id := range ids[:3] {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for i := range 40 {
				reply := f.router.HandleConn(map[string]any{"id": "w", "method": "object.update", "params": map[string]any{
					"id": id, "props": map[string]any{"nested": map[string]any{"n": float64(i), "list": []any{float64(writer), float64(i)}}},
				}}, &conn{}).(map[string]any)
				if reply["ok"] != true {
					t.Errorf("writer %d: %v", writer, reply["error"])
					return
				}
			}
		}()
	}
	wg.Wait()
	got := f.result("board.get", map[string]any{})["objects"].([]any)
	last := map[string]any{}
	for _, raw := range got {
		o := raw.(map[string]any)
		last[o["id"].(string)] = o["props"].(map[string]any)["nested"]
	}
	for writer, id := range ids[:3] {
		want := map[string]any{"n": 39.0, "list": []any{float64(writer), 39.0}}
		if !reflect.DeepEqual(last[id], want) {
			t.Errorf("%s: %v, want %v", id, last[id], want)
		}
	}
}
