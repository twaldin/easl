package router

import (
	"reflect"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
)

// clicked is a page's Submit of fields after the user's click, as a viewer passes it on.
func clicked(page, id string, fields map[string]any) map[string]any {
	return map[string]any{"id": page, "submit": map[string]any{"id": id, "fields": fields}, "gesture": true}
}

// state is the props.state of a page.
func (f *fixture) state(page string) map[string]any {
	f.t.Helper()
	return asMap(asMap(asMap(f.result("object.get", map[string]any{"id": page})["object"])["props"])["state"])
}

func (f *fixture) refusal(method string, params map[string]any) string {
	f.t.Helper()
	code, message := errorOf(f.call(method, params))
	return code + ": " + message
}

func TestAClickedSubmitWakesTheAgentThatMadeThePage(t *testing.T) {
	f := newFixture(t)
	host, page := f.pageHost(3, map[string]any{"html": "<button>Submit</button>", "state": map[string]any{"choice": "b", "order": []any{2.0, 0.5, map[string]any{"a": true}}, "cards": []any{1.0}}})
	agent := &conn{}
	defer agent.close()
	f.on(agent, "agent.inbox", wake(host, map[string]any{"waitMs": 5000.0}))

	sent := f.result("page.send", clicked(page, "sub_first1", map[string]any{"choice": "b", "order": []any{2.0, 0.5, map[string]any{"a": true}}, "note": nil}))
	if sent["terminal"] != host || sent["reason"] != nil {
		t.Fatalf("reply: %v", sent)
	}
	state := asMap(asMap(asMap(sent["object"])["props"])["state"])
	submitted := asMap(state["submitted"])
	want := map[string]any{"choice": "b", "order": []any{2.0, 0.5, map[string]any{"a": true}}, "note": nil}
	if state["choice"] != nil || state["order"] != nil || submitted["id"] != "sub_first1" || !reflect.DeepEqual(submitted["fields"], want) || !reflect.DeepEqual(state["cards"], []any{1.0}) {
		t.Fatalf("state: %v", state)
	}
	replies := agent.messages()
	if len(replies) != 1 {
		t.Fatalf("the click did not wake the agent: %v", replies)
	}
	if notice := messagesOf(t, replies[0]); len(notice) != 1 || notice[0]["id"] != sent["message"] || notice[0]["text"] != "" {
		t.Fatalf("notice: %v", notice)
	}
	read := messagesOf(t, f.on(&conn{}, "agent.inbox", data(host, nil)))
	if len(read) != 1 || read[0]["text"] != `{"fields":{"choice":"b","note":null,"order":[2,0.5,{"a":true}]},"submit":"sub_first1"}` || read[0]["untrustedLabel"] == nil {
		t.Fatalf("data: %v", read)
	}
}

func TestASubmitThatIsRefusedLeavesTheDraftsAndTheQueue(t *testing.T) {
	f := newFixture(t)
	drafts := map[string]any{"choice": "b", "long": strings.Repeat("x", 64*1024)}
	host, page := f.pageHost(3, map[string]any{"html": "<button>Submit</button>", "state": drafts})
	good := map[string]any{"choice": "b"}
	unclicked := clicked(page, "sub_first1", good)
	delete(unclicked, "gesture")
	both := clicked(page, "sub_first1", good)
	both["payload"] = "x"
	for _, tc := range []struct {
		name, want string
		params     map[string]any
	}{
		{"no click", "refused: Submit requires a fresh native click or key", unclicked},
		{"another draft than the page shows", "conflict: choice has changed since the page showed it", clicked(page, "sub_first1", map[string]any{"choice": "a"})},
		{"too large", "too_large: message too large (", clicked(page, "sub_first1", map[string]any{"long": drafts["long"]})},
		{"an owned key", "invalid_params: submitted and applied", clicked(page, "sub_first1", map[string]any{"applied": nil})},
		{"nothing", "invalid_params: submit takes", clicked(page, "sub_first1", map[string]any{})},
		{"no id", "invalid_params: submit takes", clicked(page, "x", good)},
		{"both", "invalid_params: page.send takes either", both},
		{"neither", "invalid_params: page.send takes either", map[string]any{"id": page, "gesture": true}},
		{"no page", "invalid_params: page.send requires an HTML tile", clicked(host, "sub_first1", good)},
	} {
		if got := f.refusal("page.send", tc.params); !strings.HasPrefix(got, tc.want) {
			t.Errorf("%s: %s", tc.name, got)
		}
	}
	for range 8 {
		f.sent(page, "x", true)
	}
	if got := f.refusal("page.send", clicked(page, "sub_first1", good)); !strings.HasPrefix(got, "refused: this page already sent 8 messages") {
		t.Errorf("too many: %s", got)
	}
	if len(f.board.HTMLMessages(host)) != 8 || !reflect.DeepEqual(f.state(page), drafts) {
		t.Fatalf("a refusal left %d messages and %v", len(f.board.HTMLMessages(host)), f.state(page)["submitted"])
	}
}

func TestTheSamePageInTwoViewersSendsOnce(t *testing.T) {
	f := newFixture(t)
	host, page := f.pageHost(3, map[string]any{"html": "<p>quiz</p>", "state": map[string]any{"choice": "b"}})
	fields := map[string]any{"choice": "b"}
	f.result("page.send", clicked(page, "sub_viewer1", fields))
	// The other viewer still showed the draft when its user clicked.
	if got := f.refusal("page.send", clicked(page, "sub_viewer2", fields)); !strings.HasPrefix(got, "conflict: ") {
		t.Fatalf("a second submission of one draft: %s", got)
	}
	if id := asMap(f.state(page)["submitted"])["id"]; id != "sub_viewer1" || len(f.board.HTMLMessages(host)) != 1 {
		t.Fatalf("submitted %v, %d messages", id, len(f.board.HTMLMessages(host)))
	}
	load := map[string]any{"id": page, "payload": map[string]any{"loaded": true}}
	first, second := f.result("page.send", load), f.result("page.send", load)
	if first["message"] == nil || first["message"] != second["message"] || len(f.board.HTMLMessages(host)) != 2 {
		t.Fatalf("what a page sends as it loads: %v, then %v", first, second)
	}
}

func TestASubmitToAnAgentThatEndedIsRefusedAndToOneThatPollsIsRecorded(t *testing.T) {
	f := newFixture(t)
	draft := map[string]any{"choice": "b"}
	for name, end := range map[string]func(host string){
		"left": func(host string) { f.result("agent.release", map[string]any{"tile": host, "kind": "omp"}) },
		"killed": func(host string) {
			f.result("agent.report", map[string]any{"tile": host, "kind": "omp", "state": "idle", "protocol": 3.0, "pid": float64(1 << 30)})
		},
		"killed at work": func(host string) {
			f.result("agent.report", map[string]any{"tile": host, "kind": "omp", "state": "working", "protocol": 3.0, "pid": float64(1 << 30)})
		},
	} {
		host, page := f.pageHost(3, map[string]any{"html": "<p>quiz</p>", "state": draft})
		end(host)
		got := f.refusal("page.send", clicked(page, "sub_first1", draft))
		if !strings.HasPrefix(got, "unavailable: the agent in terminal "+host) || !reflect.DeepEqual(f.state(page), draft) {
			t.Errorf("%s: %s, state %v", name, got, f.state(page))
		}
	}
	poller := f.namedTerminal("", "")
	host, _ := f.pageHost(3, map[string]any{"html": "<p>quiz</p>"})
	other, _ := f.openBoard("other")
	for _, tc := range []struct{ creator, board, reason string }{
		{poller, f.board.ID(), "takes no messages"},
		{host, other, "is on another board"},
	} {
		page := idOf(f.result("object.create", map[string]any{"board": tc.board, "type": string(model.HTML), "props": map[string]any{"html": "<p>quiz</p>", "state": draft}, "caller": tc.creator}))
		sent := f.result("page.send", clicked(page, "sub_first1", draft))
		if reason, _ := sent["reason"].(string); sent["message"] != nil || !strings.Contains(reason, tc.reason) {
			t.Errorf("%s: %v", tc.reason, sent)
		}
		if asMap(f.state(page)["submitted"])["id"] != "sub_first1" {
			t.Errorf("%s: the agent finds %v", tc.reason, f.state(page))
		}
	}
}

func TestUndoingASubmitBringsBackTheDraftAndRecallsNoMessage(t *testing.T) {
	f := newFixture(t)
	draft := map[string]any{"choice": "b"}
	host, page := f.pageHost(3, map[string]any{"html": "<p>quiz</p>", "state": draft})
	f.result("page.send", clicked(page, "sub_first1", draft))
	window := map[string]any{"board": f.board.ID(), "viewer": "vw_window01"}
	f.result("board.undo", window)
	if state := f.state(page); !reflect.DeepEqual(state, draft) || len(f.board.HTMLMessages(host)) != 1 {
		t.Fatalf("undone: %v, %d messages", state, len(f.board.HTMLMessages(host)))
	}
	f.result("board.redo", window)
	if state := f.state(page); state["choice"] != nil || asMap(state["submitted"])["id"] != "sub_first1" || len(f.board.HTMLMessages(host)) != 1 {
		t.Fatalf("redone: %v, %d messages", state, len(f.board.HTMLMessages(host)))
	}
}
