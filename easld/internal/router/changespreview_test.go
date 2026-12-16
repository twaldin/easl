package router

import (
	"context"
	"slices"
	"testing"
	"testing/synctest"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/measure"
)

func TestChangesPreviewGuards(t *testing.T) {
	f := newFixture(t)
	frame := map[string]any{"x": 0.0, "y": 0.0, "w": 300.0, "h": 200.0}
	id := idOf(f.result("object.create", map[string]any{"type": "changes", "props": map[string]any{}, "frame": frame}))
	other := codeTile(f, map[string]any{"path": "other.go"})
	board := f.result("board.get", nil)
	f.router.readChangesPreview = func(_ context.Context, _ map[string]any, _ string, offset, limit int) (api.ChangesPreview, error) {
		if offset != 0 || limit != 200 {
			t.Errorf("defaults: offset=%d limit=%d", offset, limit)
		}
		return api.ChangesPreview{TotalLines: 1, Lines: []string{"+diff"}}, nil
	}
	c := &conn{}
	if reply := f.on(c, "changes.preview", map[string]any{"id": id, "board": board["board"], "opening": board["opening"], "rev": 1.0}); reply != nil {
		t.Fatalf("guarded read: %v", reply)
	}
	replies := c.messages()
	if len(replies) != 1 || replies[0]["ok"] != true {
		t.Fatalf("guarded read replies: %v", replies)
	}
	got := replies[0]["result"].(api.ChangesPreview)
	if got.ID != id || got.Opening != board["opening"] || got.Rev != 1 || !slices.Equal(got.Lines, []string{"+diff"}) {
		t.Fatalf("guarded snapshot: %+v", got)
	}
	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"title": "new revision"}})
	for _, tc := range []struct {
		params map[string]any
		want   string
	}{
		{map[string]any{"id": id, "rev": 1.0}, api.CodeConflict},
		{map[string]any{"id": id, "board": board["board"], "opening": "stale"}, api.CodeConflict},
		{map[string]any{"id": id, "board": board["board"], "opening": ""}, api.CodeInvalidParams},
		{map[string]any{"id": id, "opening": board["opening"]}, api.CodeInvalidParams},
		{map[string]any{"id": id, "rev": 0.0}, api.CodeInvalidParams},
		{map[string]any{"id": id, "rev": 1.25}, api.CodeInvalidParams},
		{map[string]any{"id": id, "offset": -1.0}, api.CodeInvalidParams},
		{map[string]any{"id": id, "offset": 0.25}, api.CodeInvalidParams},
		{map[string]any{"id": id, "limit": 401.0}, api.CodeInvalidParams},
		{map[string]any{"id": id, "limit": 0.0}, api.CodeInvalidParams},
		{map[string]any{"id": other}, api.CodeInvalidParams},
	} {
		if code, _ := errorOf(f.call("changes.preview", tc.params)); code != tc.want {
			t.Fatalf("changes.preview %v: got %s, want %s", tc.params, code, tc.want)
		}
	}
}

func TestChangesPreviewAdmissionAndTimeout(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		r := &Router{
			changesPreviewSlots: make(chan struct{}, 2),
			readChangesPreview: func(ctx context.Context, _ map[string]any, _ string, offset, _ int) (api.ChangesPreview, error) {
				switch offset {
				case 1:
					<-ctx.Done()
					panic("worker still owns the slot after the timeout")
				case 2:
					panic("worker panicked before the deadline")
				case 3:
					return api.ChangesPreview{}, &measure.GitError{Kind: "timedOut"}
				default:
					time.Sleep(3 * time.Second)
					return api.ChangesPreview{Lines: []string{"loaded"}}, ctx.Err()
				}
			},
		}
		check := func(offset int, want string) {
			t.Helper()
			reply := r.replyChangesPreview(&conn{}, changesPreviewRead{offset: offset})
			if got, ok := reply.(map[string]any); !ok {
				t.Fatalf("want %s, got %v", want, reply)
			} else if code, _ := errorOf(got); code != want {
				t.Fatalf("want %s, got %v", want, reply)
			}
		}
		for range 2 {
			r.changesPreviewSlots <- struct{}{}
		}
		check(0, api.CodeTimeout)
		canceled, cancel := context.WithCancel(t.Context())
		cancel()
		if got := r.replyChangesPreview(&conn{ctx: canceled}, changesPreviewRead{}); got != nil {
			t.Fatalf("disconnected request sent a reply: %v", got)
		}
		<-r.changesPreviewSlots
		check(1, api.CodeTimeout)
		check(2, api.CodeInternal)
		check(3, api.CodeTimeout)
		<-r.changesPreviewSlots
		for range 2 {
			r.changesPreviewSlots <- struct{}{}
		}
		go func() {
			time.Sleep(2 * time.Second)
			<-r.changesPreviewSlots
			<-r.changesPreviewSlots
		}()
		c := &conn{}
		if got := r.replyChangesPreview(c, changesPreviewRead{}); got != nil || len(c.messages()) != 1 || c.messages()[0]["ok"] != true {
			t.Fatalf("queued read did not get the full read deadline or a slot leaked: %v, %v", got, c.messages())
		}
	})
}
