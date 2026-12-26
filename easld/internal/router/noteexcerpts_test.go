package router

import (
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"github.com/twaldin/easl/easld/internal/api"
)

func excerpts(f *fixture, id string) []map[string]any {
	f.t.Helper()
	params := map[string]any{"board": f.board.ID(), "opening": f.board.Opening(), "id": id}
	var out []map[string]any
	for _, fence := range f.result("note.excerpts", params)["fences"].([]any) {
		out = append(out, asMap(fence))
	}
	return out
}

func noteTile(f *fixture, markdown string) string {
	f.t.Helper()
	return idOf(f.result("object.create", map[string]any{
		"type": "note", "props": map[string]any{"markdown": markdown},
		"frame": map[string]any{"x": 0.0, "y": 0.0, "w": 300.0, "h": 200.0},
	}))
}

func TestNoteExcerptsFollowTheirCodeAndSayWhenItIsGone(t *testing.T) {
	f := newFixture(t)
	root := f.board.Root()
	codeFile(t, root, "a.go", "package a\n\nfunc run() {\n\tone()\n\ttwo()\n}\n")
	id := noteTile(f, "# Plan\n\n```go file=a.go#L3-6\nstored\n```\n\n```go file=a.go#L4-5 propose\n\tone()\n\tthree()\n```\n\n```go\nfree()\n```\n")
	before := f.board.Objects()[id].Rev

	got := excerpts(f, id)
	if len(got) != 2 {
		t.Fatalf("fences: %v", got)
	}
	if got[0]["state"] != "live" || got[0]["path"] != "a.go" || got[0]["file"] != filepath.Join(root, "a.go") ||
		!reflect.DeepEqual(got[0]["lines"], []any{"func run() {", "\tone()", "\ttwo()", "}"}) {
		t.Errorf("excerpt: %v", got[0])
	}
	if !strings.HasPrefix(got[0]["info"].(string), "go file=a.go#L3-6") || got[1]["propose"] != true ||
		!reflect.DeepEqual(got[1]["diff"], []any{" \tone()", "-\ttwo()", "+\tthree()"}) {
		t.Errorf("proposal: %v", got[1])
	}

	// The first line, which `anchor=` holds, changes too.
	codeFile(t, root, "a.go", "package a\n\nimport \"x\"\n\nfunc run(x int) {\n\tone()\n\ttwo()\n}\n")
	got = excerpts(f, id)
	if got[0]["state"] != "relocated" || !reflect.DeepEqual(got[0]["range"], map[string]any{"start": 5.0, "end": 8.0}) ||
		!reflect.DeepEqual(got[0]["written"], map[string]any{"start": 3.0, "end": 6.0}) {
		t.Errorf("moved: %v", got[0])
	}

	codeFile(t, root, "a.go", "package a\n")
	got = excerpts(f, id)
	if got[0]["state"] != "stale" || got[0]["file"] == nil || got[0]["range"] != nil ||
		!reflect.DeepEqual(got[0]["lines"], []any{"func run() {", "\tone()", "\ttwo()", "}"}) {
		t.Errorf("gone: %v", got[0])
	}
	if err := os.Remove(filepath.Join(root, "a.go")); err != nil {
		t.Fatal(err)
	}
	if got = excerpts(f, id); got[0]["state"] != "missing" || got[0]["file"] == nil {
		t.Errorf("no file: %v", got[0])
	}
	if rev := f.board.Objects()[id].Rev; rev != before {
		t.Errorf("reading the note wrote it: rev %v", rev)
	}
}

func TestNoteExcerptsReadOnlyWhatTheBoardMay(t *testing.T) {
	f := newFixture(t)
	outside := filepath.Join(t.TempDir(), "private.go")
	if err := os.WriteFile(outside, []byte("secret\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	codeFile(t, f.board.Root(), "long.go", strings.Repeat(strings.Repeat("x", 600)+"\n", 402))
	got := excerpts(f, noteTile(f, "```go file="+outside+"#L1\n```\n\n```go file=long.go\n```\n"))
	if got[0]["state"] != "stale" || got[0]["file"] != nil || len(got[0]["lines"].([]any)) != 0 {
		t.Errorf("outside the board: %v", got[0])
	}
	if lines := got[1]["lines"].([]any); len(lines) != 400 || len(lines[0].(string)) != 512 || got[1]["more"] != 2.0 {
		t.Errorf("long file: %d lines, %v more", len(lines), got[1]["more"])
	}
	code := codeTile(f, map[string]any{"path": "long.go"})
	if code, _ := errorOf(f.call("note.excerpts", map[string]any{"id": code})); code != api.CodeInvalidParams {
		t.Errorf("a code tile: %s", code)
	}
}

func TestTwoProposalsForOneRangeKeepTheirOwnDiffs(t *testing.T) {
	f := newFixture(t)
	codeFile(t, f.board.Root(), "a.go", "one\ntwo\n")
	fence := func(body string) string { return "```go file=a.go#L2 anchor=\"two\" propose\n" + body + "\n```\n\n" }
	got := excerpts(f, noteTile(f, fence("2")+fence("II")))
	if len(got) != 2 || !reflect.DeepEqual(got[0]["diff"], []any{"-two", "+2"}) || !reflect.DeepEqual(got[1]["diff"], []any{"-two", "+II"}) {
		t.Errorf("%v", got)
	}
}
