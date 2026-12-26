package board

import (
	"math"
	"os"
	"path/filepath"
	"testing"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/weblink"
)

// Ported from LinkTests.swift: reusing the browser tile that already shows an address.

func browser(b *Board, url, profile string) model.Object {
	props := map[string]any{"url": url}
	if profile != "" {
		props["profile"] = profile
	}
	o, _ := b.Create(model.Browser, props, frame(2000, 0, 600, 400), "", "")
	return o
}

func link(t *testing.T, b *Board, text, source, profile string) (model.Object, bool) {
	t.Helper()
	url, ok := weblink.Parse(text)
	if !ok {
		t.Fatalf("%s is no web link", text)
	}
	var props map[string]any
	if profile != "" {
		props = map[string]any{"profile": profile}
	}
	return b.OpenLink(url, source, source, props)
}

func browsers(b *Board) int {
	n := 0
	for _, o := range b.Objects() {
		if o.Type == model.Browser {
			n++
		}
	}
	return n
}

func TestATileShowingTheSameAddressIsReusedHoweverItIsSpelled(t *testing.T) {
	b := New("brd_links", t.TempDir())
	shown := browser(b, "http://example.com/docs", "")
	for _, spelling := range []string{"http://example.com/docs", "HTTP://Example.COM/docs", "http://example.com:80/docs"} {
		if o, existing := link(t, b, spelling, "", ""); !existing || o.ID != shown.ID {
			t.Errorf("%s: opened %s (existing %v), want %s", spelling, o.ID, existing, shown.ID)
		}
	}
	root := browser(b, "https://example.com:8443/", "")
	if o, _ := link(t, b, "https://EXAMPLE.com:8443", "", ""); o.ID != root.ID {
		t.Errorf("an empty path is /: opened %s, want %s", o.ID, root.ID)
	}
	if _, existing := link(t, b, "https://example.com", "", ""); existing {
		t.Error("a default port is not 8443")
	}
	if n := browsers(b); n != 3 {
		t.Errorf("%d browser tiles, want 3", n)
	}
}

func TestADifferentPathQueryOrFragmentIsAnotherPage(t *testing.T) {
	b := New("brd_links", t.TempDir())
	shown := browser(b, "https://app.example.com/page?tab=1", "")
	for _, other := range []string{"https://app.example.com/page", "https://app.example.com/page?tab=2", "https://app.example.com/page?tab=1#top", "http://app.example.com/page?tab=1"} {
		if o, existing := link(t, b, other, "", ""); existing || o.ID == shown.ID {
			t.Errorf("%s reused %s", other, o.ID)
		}
	}
	if n := browsers(b); n != 5 {
		t.Errorf("%d browser tiles, want 5", n)
	}
	if _, existing := link(t, b, "https://app.example.com/page?tab=1#top", "", ""); !existing {
		t.Error("a fragment is part of the address")
	}
}

func TestOnlyBrowserTilesCountAndOtherProfilesAreOtherPages(t *testing.T) {
	b := New("brd_links", t.TempDir())
	b.Create(model.Note, map[string]any{"markdown": "http://example.com/"}, frame(0, 0, 300, 200), "", "")
	b.Create(model.HTML, map[string]any{"url": "http://example.com/", "html": ""}, frame(0, 300, 300, 200), "", "")
	if o, existing := link(t, b, "http://example.com/", "", ""); existing || o.Type != model.Browser {
		t.Errorf("a note and an HTML tile mentioning it don't show it: opened %s %s (existing %v)", o.Type, o.ID, existing)
	}

	work := browser(b, "https://github.com/", "work")
	if _, existing := link(t, b, "https://github.com/", "", ""); existing {
		t.Error("the default profile is not 'work'")
	}
	if o, _ := link(t, b, "https://github.com/", "", "work"); o.ID != work.ID {
		t.Errorf("profile work opened %s, want %s", o.ID, work.ID)
	}
	if _, existing := link(t, b, "https://github.com/", "", "personal"); existing {
		t.Error("profile personal reused another profile's tile")
	}
}

func TestANewTileOpensBesideItsSourceCreditedToTheCaller(t *testing.T) {
	b := New("brd_links", t.TempDir())
	terminal, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 600, 400), "", "")
	o, existing := link(t, b, "https://example.com/new", terminal.ID, "")
	if existing {
		t.Fatal("reused a tile on an empty board")
	}
	if o.Props["url"] != "https://example.com/new" {
		t.Errorf("url %v", o.Props["url"])
	}
	if o.CreatedBy != model.ActorFor(terminal.ID) {
		t.Errorf("created by %v, want the terminal", o.CreatedBy)
	}
	f := o.Frame
	if !(f.X >= 600 || f.Y >= 400 || f.X+f.W <= 0 || f.Y+f.H <= 0) {
		t.Errorf("frame %v over the terminal, not beside it", f)
	}
	if !(math.Abs(f.X-600) < 200 || math.Abs(f.Y-400) < 200) {
		t.Errorf("frame %v not close to the terminal", f)
	}
}

// Several tiles showing one address: the one nearest the source, then the lowest id.
func TestTheNearestOfSeveralTilesShowingTheAddressIsReused(t *testing.T) {
	b := New("brd_links", t.TempDir())
	terminal, _ := b.Create(model.Terminal, map[string]any{}, frame(0, 0, 600, 400), "", "")
	b.Create(model.Browser, map[string]any{"url": "https://example.com/"}, frame(5000, 0, 600, 400), "", "")
	near, _ := b.Create(model.Browser, map[string]any{"url": "https://example.com/"}, frame(700, 0, 600, 400), "", "")
	if o, _ := link(t, b, "https://example.com", terminal.ID, ""); o.ID != near.ID {
		t.Errorf("reused %s, want the nearer %s", o.ID, near.ID)
	}
	mirror, _ := b.Create(model.Browser, map[string]any{"url": "https://example.com/"}, frame(-700, 0, 600, 400), "", "")
	want := min(near.ID, mirror.ID)
	if o, _ := link(t, b, "https://example.com", terminal.ID, ""); o.ID != want {
		t.Errorf("of two as near, reused %s, want the lower id %s", o.ID, want)
	}
}

func file(t *testing.T, path string) string {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	return path
}

// Ported from TerminalReferenceTests' referencePage and referenceVideo cases.
func TestAFileOpensRenderedOnlyFromWhereThatIsSafe(t *testing.T) {
	// The test's own directory is no temp directory of the board's.
	base := t.TempDir()
	t.Setenv("TMPDIR", filepath.Join(base, "tmp"))
	root, home := filepath.Join(base, "root"), filepath.Join(base, "home")
	t.Setenv("HOME", home)
	b := New("brd_links", root)
	outside := file(t, filepath.Join(home, "Downloads/page.html"))
	inTemp := file(t, filepath.Join(base, "tmp/page.html"))
	for path, want := range map[string]model.ObjectType{
		"site/Index.HTML": model.Browser, "a b.pdf": model.Browser, "demo.mp4": model.Video, "shot.png": model.Image,
		"main.go": model.Code, "node_modules/x/page.html": model.Code,
	} {
		if got := b.OpensAs(file(t, filepath.Join(root, path)), nil); got != want {
			t.Errorf("%s opens as %s, want %s", path, got, want)
		}
		if got := b.OpensAs(filepath.Join(root, path), &model.LineRange{Start: 1, End: 1}); got != model.Code {
			t.Errorf("%s with a line opens as %s", path, got)
		}
	}
	opensLinkAsCode := func(link, target string) {
		t.Helper()
		if err := os.Symlink(target, filepath.Join(root, link)); err != nil {
			t.Fatal(err)
		}
		if got := b.OpensAs(filepath.Join(root, link), nil); got != model.Code {
			t.Errorf("%s -> %s opens as %s", link, target, got)
		}
	}
	opensLinkAsCode("report.pdf", filepath.Join(root, "site/Index.HTML"))
	// The temp directories include /tmp, where the test runs on most machines.
	if base := RealPath(base); !insideAny(base, "/tmp", "/var/tmp") {
		opensLinkAsCode("out.html", outside)
		if got := b.OpensAs(outside, nil); got != model.Code {
			t.Errorf("a page outside the board opens as %s", got)
		}
		if got := New("brd_home", home).OpensAs(outside, nil); got != model.Code {
			t.Errorf("a page of a home-rooted board opens as %s", got)
		}
	}
	if got := b.OpensAs(inTemp, nil); got != model.Browser {
		t.Errorf("a page in the temp directory opens as %s", got)
	}
	if got := b.OpensAs(file(t, filepath.Join(home, "clip.mov")), nil); got != model.Code {
		t.Errorf("a video outside the board opens as %s", got)
	}
}

func insideAny(path string, dirs ...string) bool {
	for _, dir := range dirs {
		if rel, err := filepath.Rel(RealPath(dir), path); err == nil && filepath.IsLocal(rel) {
			return true
		}
	}
	return false
}

func TestAFileThatATileShowsIsNotOpenedTwice(t *testing.T) {
	root := t.TempDir()
	b := New("brd_links", root)
	page, clip, code := file(t, filepath.Join(root, "a b.html")), file(t, filepath.Join(root, "demo.mp4")), file(t, filepath.Join(root, "main.go"))
	open := func(path string, lines *model.LineRange, props map[string]any) (model.Object, bool) {
		return b.OpenFile(b.OpensAs(path, lines), path, lines, "", "", props)
	}
	here := map[string]any{"drawingMachine": map[string]any{"id": "mch_here", "host": "here"}}
	first, existing := open(page, nil, here)
	if existing || first.Type != model.Browser || first.Props["url"] != "file://"+RealPath(root)+"/a%20b.html" {
		t.Fatalf("page: %v (existing %v)", first, existing)
	}
	if _, err := b.Update(first.ID, nil, nil, nil, map[string]any{"url": first.Props["url"].(string) + "#top"}, "", ""); err != nil {
		t.Fatal(err)
	}
	if again, existing := open(page, nil, here); !existing || again.ID != first.ID {
		t.Errorf("the page at an anchor was opened again as %s", again.ID)
	}
	if _, existing := open(page, nil, map[string]any{"drawingMachine": map[string]any{"id": "mch_there", "host": "there"}}); existing {
		t.Error("another machine's page was taken for this one's")
	}
	video, _ := open(clip, nil, nil)
	if video.Type != model.Video || video.Props["path"] != "demo.mp4" {
		t.Fatalf("video: %v", video)
	}
	if again, existing := open(clip, nil, nil); !existing || again.ID != video.ID {
		t.Error("the video was opened twice")
	}
	whole, _ := open(code, nil, nil)
	lines := &model.LineRange{Start: 2, End: 3}
	part, existing := open(code, lines, nil)
	if existing || part.ID == whole.ID || part.Props["path"] != "main.go" {
		t.Errorf("lines of a file: %v (existing %v)", part, existing)
	}
	if again, existing := open(code, lines, nil); !existing || again.ID != part.ID {
		t.Error("the same lines were opened twice")
	}
}
