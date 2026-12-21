package router

import (
	"reflect"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

func requirePropRejection(t *testing.T, reply map[string]any, fragments ...string) {
	t.Helper()
	code, message := errorOf(reply)
	if code != "invalid_params" {
		t.Fatalf("expected invalid_params, got %v", reply)
	}
	for _, fragment := range fragments {
		if !strings.Contains(message, fragment) {
			t.Errorf("diagnostic %q does not contain %q", message, fragment)
		}
	}
}

func TestAgentPropTyposFailOnCreateUpdateAndUpsert(t *testing.T) {
	for _, tc := range []struct {
		kind, required string
		bad            map[string]any
		key, hint      string
	}{
		{"note", "markdown", map[string]any{"text": "the note body"}, "props.text", "did you mean `markdown`?"},
		{"image", "path", map[string]any{"src": "image.png"}, "props.src", "did you mean `path`?"},
		{"note", "markdown", map[string]any{"markdown": "content", "expiresIn": "2h"}, "props.expiresIn", "top-level `expiresIn`"},
		{"note", "markdown", map[string]any{"markdown": "content", "markdwon": nil}, "props.markdwon", "did you mean `markdown`?"},
	} {
		t.Run(tc.key, func(t *testing.T) {
			f := newFixture(t)
			caller := f.terminal()
			frame := model.Frame{W: 200, H: 120}.JSON()
			id := idOf(f.result("object.upsert", map[string]any{
				"type": tc.kind, "key": "existing", "frame": frame, "props": map[string]any{tc.required: "valid"},
			}))
			before := f.result("board.get", nil)
			requirePropRejection(t, f.call("object.create", map[string]any{
				"type": tc.kind, "props": tc.bad, "caller": caller,
			}), tc.key, tc.hint)
			requirePropRejection(t, f.call("object.update", map[string]any{"id": id, "props": tc.bad}), tc.key, tc.hint)
			for _, key := range []string{"new", "existing"} {
				requirePropRejection(t, f.call("object.upsert", map[string]any{
					"type": tc.kind, "key": key, "props": tc.bad,
				}), tc.key, tc.hint)
			}
			if after := f.result("board.get", nil); !reflect.DeepEqual(after, before) {
				t.Fatalf("rejected writes changed the board: before %v, after %v", before, after)
			}
		})
	}
}

func TestAgentContentRequiredAndUpdateUsesStoredContent(t *testing.T) {
	for _, tc := range []struct{ kind, field, content string }{
		{"note", "markdown", "# Note"}, {"image", "path", "photo.png"},
		{"video", "path", "clip.mp4"}, {"html", "html", "<p>Page</p>"},
	} {
		t.Run(tc.kind, func(t *testing.T) {
			f := newFixture(t)
			frame := model.Frame{W: 200, H: 120}.JSON()
			id := idOf(f.result("object.upsert", map[string]any{
				"key": "existing", "type": tc.kind, "frame": frame, "props": map[string]any{tc.field: tc.content},
			}))
			f.result("object.update", map[string]any{"id": id, "frame": map[string]any{"x": 30.0}})
			updated := f.result("object.update", map[string]any{"id": id, "props": map[string]any{"title": "renamed"}})
			if got := propsOf(asMap(updated["object"])); got[tc.field] != tc.content || got["title"] != "renamed" {
				t.Fatalf("unrelated patch changed the content: %v", got)
			}
			before := f.result("board.get", nil)
			field := "props." + tc.field
			for _, props := range []map[string]any{{}, {tc.field: nil}, {tc.field: ""}, {tc.field: " \n\t"}, {tc.field: true}} {
				requirePropRejection(t, f.call("object.create", map[string]any{
					"type": tc.kind, "props": props, "frame": frame,
				}), field)
				for _, key := range []string{"new", "existing"} {
					requirePropRejection(t, f.call("object.upsert", map[string]any{
						"key": key, "type": tc.kind, "props": props,
					}), field)
				}
				if len(props) != 0 {
					requirePropRejection(t, f.call("object.update", map[string]any{"id": id, "props": props}), field)
				}
			}
			if after := f.result("board.get", nil); !reflect.DeepEqual(after, before) {
				t.Fatalf("rejected content changed the board: before %v, after %v", before, after)
			}
		})
	}
}

func TestAgentBatchRejectsBadPropsWithoutPartialWritesOrEvents(t *testing.T) {
	f := newFixture(t)
	id := idOf(f.result("object.create", note(0, map[string]any{"markdown": "original"})))
	before := f.result("board.get", nil)
	watcher := &conn{}
	f.on(watcher, "events.subscribe", map[string]any{"board": f.board.ID(), "events": []any{"object.created", "object.updated", "object.deleted"}})
	heard := len(watcher.messages())
	for _, tc := range []struct {
		method string
		params map[string]any
		field  string
	}{
		{"object.create", note(900, map[string]any{"text": "bad"}), "props.text"},
		{"object.update", map[string]any{"id": "$1", "props": map[string]any{"src": "wrong.png"}}, "props.src"},
		{"object.update", map[string]any{"id": "$1", "props": map[string]any{"path": nil}}, "props.path"},
		{"object.upsert", map[string]any{"key": "pending", "type": "image", "props": map[string]any{"title": "no path"}}, "props.path"},
		{"object.upsert", map[string]any{"key": "pending", "type": "image", "props": map[string]any{"expiresIn": "2h"}}, "props.expiresIn"},
	} {
		reply := f.call("object.batch", map[string]any{"ops": []any{
			batchOp("object.update", map[string]any{"id": id, "props": map[string]any{"markdown": "uncommitted"}}),
			batchOp("object.upsert", map[string]any{
				"key": "pending", "type": "image", "props": map[string]any{"path": "valid.png"}, "frame": model.Frame{X: 600, W: 200, H: 100}.JSON(),
			}),
			batchOp(tc.method, tc.params),
		}})
		requirePropRejection(t, reply, "op 2 ("+tc.method+"):", tc.field)
		if after := f.result("board.get", nil); !reflect.DeepEqual(after, before) {
			t.Fatalf("bad %s committed a prefix: before %v, after %v", tc.field, before, after)
		}
		if messages := watcher.messages(); len(messages) != heard {
			t.Fatalf("rejected batch published events: %v", messages[heard:])
		}
	}
}

func TestLegacyTilePropsLoadUnchangedAndCanBeRepairedInBatch(t *testing.T) {
	f := newFixture(t)
	legacy := map[string]any{"text": "old body", "expiresIn": "2h"}
	obj, err := f.board.Create(model.Note, legacy, &model.Frame{W: 200, H: 120}, "", "")
	if err != nil {
		t.Fatal(err)
	}
	image, err := f.board.Create(model.Image, map[string]any{"src": "old.png"}, &model.Frame{X: 400, W: 200, H: 120}, "", "")
	if err != nil {
		t.Fatal(err)
	}
	f.result("board.close", map[string]any{"board": f.board.ID()})
	f.result("board.open", map[string]any{"root": f.board.Root()})
	get := func(id string) map[string]any {
		return asMap(f.result("object.get", map[string]any{"id": id})["object"])
	}
	if got := get(obj.ID); !reflect.DeepEqual(got["props"], legacy) || got["expires"] != nil {
		t.Fatalf("opening the legacy board changed the note: %v", got)
	}
	if got := propsOf(get(image.ID)); !reflect.DeepEqual(got, map[string]any{"src": "old.png"}) {
		t.Fatalf("opening the legacy board changed the image: %v", got)
	}
	requirePropRejection(t, f.call("object.update", map[string]any{
		"id": obj.ID, "props": map[string]any{"title": "still missing content"},
	}), "props.markdown")
	f.result("object.batch", map[string]any{"ops": []any{
		batchOp("object.update", map[string]any{"id": obj.ID, "props": map[string]any{"markdown": "repaired"}}),
		batchOp("object.update", map[string]any{"id": "$0", "props": map[string]any{"title": "renamed"}, "expiresIn": "2h"}),
		batchOp("object.update", map[string]any{"id": image.ID, "props": map[string]any{"path": "new.png"}}),
	}})
	if got := get(obj.ID); !reflect.DeepEqual(got["props"], map[string]any{
		"text": "old body", "expiresIn": "2h", "markdown": "repaired", "title": "renamed",
	}) || got["expires"] == nil {
		t.Fatalf("repair did not preserve legacy props and set top-level expires: %v", got)
	}
	if got := propsOf(get(image.ID)); got["src"] != "old.png" || got["path"] != "new.png" {
		t.Fatalf("image repair lost legacy props: %v", got)
	}
}

func TestViewerPropWritesRemainLenient(t *testing.T) {
	f := newFixture(t)
	create := note(0, map[string]any{"text": "legacy text"})
	create["viewer"], create["step"] = testViewer, 1.0
	created := f.result("object.create", create)
	if _, ok := created["warnings"]; !ok || propsOf(asMap(created["object"]))["text"] != "legacy text" {
		t.Fatalf("viewer create no longer keeps and warns for unknown props: %v", created)
	}
	updated := f.result("object.update", map[string]any{
		"id": idOf(created), "viewer": testViewer, "step": 2.0, "props": map[string]any{"text": "edited"},
	})
	if propsOf(asMap(updated["object"]))["text"] != "edited" {
		t.Fatalf("viewer update was not lenient: %v", updated)
	}
	got := f.result("object.batch", scopedBatch(f.result("board.get", nil), 3,
		batchOp("object.create", map[string]any{
			"type": "image", "props": map[string]any{"src": "legacy.png"}, "frame": model.Frame{X: 400, W: 200, H: 120}.JSON(),
		}),
	))
	if result := asMap(got["results"].([]any)[0]); propsOf(asMap(result["object"]))["src"] != "legacy.png" || result["warnings"] == nil {
		t.Fatalf("scoped viewer batch was not lenient: %v", got)
	}
}
