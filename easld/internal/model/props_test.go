package model

import (
	"slices"
	"strings"
	"testing"
)

// The props a write must keep a nonblank string are the schema's required content props of
// exactly the four content types.
func TestRequiredWriteContentIsTheContentPropOfNotesHTMLImagesAndVideos(t *testing.T) {
	want := map[ObjectType]string{Note: "markdown", HTML: "html", Image: "path", Video: "path"}
	for _, typ := range ObjectTypes {
		if got := typ.RequiredWriteContent(); got != want[typ] {
			t.Errorf("%s: RequiredWriteContent %q, want %q", typ, got, want[typ])
		}
	}
}

// A viewer's write keeps unknown props and names each, in key order, as the Mac app does.
func TestUnknownPropWarningsNameEachUnknownKeyWithTheTypesProps(t *testing.T) {
	got := Shape.UnknownPropWarnings(map[string]any{"kind": "rect", "mystery": true, "colour": nil})
	list := "(kept, but nothing reads it; shape props: color, fill, key, kind, points, text, textSize)"
	want := []string{`unknown prop "colour" for shape ` + list, `unknown prop "mystery" for shape ` + list}
	if !slices.Equal(got, want) {
		t.Errorf("warnings %q, want %q", got, want)
	}
	if got := Note.UnknownPropWarnings(map[string]any{"markdown": "x", "key": "k"}); got != nil {
		t.Errorf("known props warned: %q", got)
	}
}

func TestPropWriteProblem(t *testing.T) {
	for _, c := range []struct {
		name        string
		typ         ObjectType
		patch, base map[string]any
		want        string // "" for none, else the exact problem
	}{
		{"known props", Shape, map[string]any{"kind": "rect", "color": nil}, nil, ""},
		{"note text means markdown", Note, map[string]any{"text": "hi"}, nil,
			"props.text is unknown for note; did you mean `markdown`? (note props: key, markdown, ref, refSha, root, title, zoom)"},
		{"image src means path", Image, map[string]any{"src": "a.png"}, nil,
			"props.src is unknown for image; did you mean `path`? (image props: caption, key, path, title)"},
		{"nested expiresIn is top-level", Question, map[string]any{"question": "q", "expiresIn": "2h"}, nil,
			"props.expiresIn is unknown for question; did you mean top-level `expiresIn`? Pass it beside props, not inside them."},
		{"typo names the nearest prop", Shape, map[string]any{"kind": "rect", "colour": "red"}, nil,
			"props.colour is unknown for shape; did you mean `color`? (shape props: color, fill, key, kind, points, text, textSize)"},
		{"nearest tie goes to the first prop in key order", Question, map[string]any{"kee": true}, nil,
			"props.kee is unknown for question; did you mean `keep`? (question props: answer, archiveAfter, archived, askConfidence, asker, context, correct, expiresAt, keep, key, options, question, recommended, status, zoom)"},
		{"nothing near: only the list", Note, map[string]any{"markdown": "m", "x": 1.0}, nil,
			"props.x is unknown for note (note props: key, markdown, ref, refSha, root, title, zoom)"},
		{"a null unknown key fails too", Group, map[string]any{"bogus": nil}, map[string]any{"members": []any{}},
			"props.bogus is unknown for group (group props: color, flow, key, members, padding, title)"},
		{"first unknown in key order", Terminal, map[string]any{"zzz": 1.0, "aaa": 1.0, "Cwd": "/"}, nil,
			"props.Cwd is unknown for terminal; did you mean `cwd`? (terminal props: agent, branch, command, cwd, follow, host, key, lifecycle, name, title, worktree, zmxSession, zoom)"},
		{"unknown keys stored before aren't checked", Note, map[string]any{"title": "t"}, map[string]any{"markdown": "m", "legacy": 1.0}, ""},
		{"unknown reported before missing content", Note, map[string]any{"text": "hi"}, map[string]any{"markdown": ""},
			"props.text is unknown for note; did you mean `markdown`? (note props: key, markdown, ref, refSha, root, title, zoom)"},

		{"create without content", Note, map[string]any{"title": "t"}, nil, "props.markdown is required for note: a nonblank string"},
		{"create with content", Video, map[string]any{"path": "a.mp4", "loop": true}, nil, ""},
		{"empty content", HTML, map[string]any{"html": ""}, nil, "props.html must be a nonblank string for html, not blank"},
		{"whitespace content", Note, map[string]any{"markdown": " \n\t"}, map[string]any{"markdown": "m"}, "props.markdown must be a nonblank string for note, not blank"},
		{"null content deletes it", Image, map[string]any{"path": nil}, map[string]any{"path": "a.png"}, "props.path must be a nonblank string for image, not null"},
		{"number content", Video, map[string]any{"path": 3.0}, nil, "props.path must be a nonblank string for video, not a number"},
		{"object content", Note, map[string]any{"markdown": map[string]any{}}, nil, "props.markdown must be a nonblank string for note, not an object"},
		{"update keeps the stored content", Image, map[string]any{"caption": "c"}, map[string]any{"path": "a.png"}, ""},
		{"update over blank stored content", Note, map[string]any{"title": "t"}, map[string]any{"markdown": "  "},
			"props.markdown is required for note: a nonblank string (the object's own is missing or blank)"},
		{"update over non-string stored content", HTML, map[string]any{}, map[string]any{"html": 1.0},
			"props.html is required for html: a nonblank string (the object's own is missing or blank)"},
		{"update replacing blank stored content", Note, map[string]any{"markdown": "m"}, map[string]any{"markdown": ""}, ""},
		{"other types need no content", Terminal, map[string]any{}, nil, ""},
		{"code's required path isn't content", Code, map[string]any{"range": nil}, nil, ""},
	} {
		if got := c.typ.PropWriteProblem(c.patch, c.base); got != c.want {
			t.Errorf("%s: problem %q, want %q", c.name, got, c.want)
		}
	}
}

// Every type's props are known, sorted for KnownProps and its lookups, and include `key`.
func TestKnownPropsAreSortedWithKey(t *testing.T) {
	for _, typ := range ObjectTypes {
		known := typ.KnownProps()
		if !slices.IsSorted(known) || !slices.Contains(known, "key") {
			t.Errorf("%s: known props %s", typ, strings.Join(known, ", "))
		}
	}
}
