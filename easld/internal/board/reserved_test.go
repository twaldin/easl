package board

import (
	"fmt"
	"math"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

// created is an object b makes as an API write (Sending), failing t when it is refused.
func created(t *testing.T, b *Board, typ model.ObjectType, props map[string]any, f *model.Frame, expiry ...Expiry) model.Object {
	t.Helper()
	var o model.Object
	if err := api(b, func() (err error) {
		o, err = b.Create(typ, props, f, "", "", expiry...)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	return o
}

// The review of the answer path made a code tile follow one terminal, put it in 56 groups, then
// had it follow another, due to expire: the update was taken at the 17,730-byte line board.get
// read at, as only a change of expiry measured again what depended on the tile, and when the
// terminal was due its expiry, which deletes the tile with it and refits the 56 groups, needed
// 19,146 bytes and was held. A follow tile that follows another terminal measures again what
// depends on it, the groups around it, the arrows bound to it and the terminals it follows and
// followed, to the byte: a retarget the line has no room for is refused, and the terminal expires
// within it.
func TestAFollowTileFollowingAnExpiringTerminalIsMeasuredAgain(t *testing.T) {
	due := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	build := func(b *Board) (old, term, follow model.Object) {
		old = created(t, b, model.Terminal, map[string]any{"name": "first", "follow": true}, frame(0, 0, 220, 140))
		term = created(t, b, model.Terminal, map[string]any{"name": "other", "follow": true}, frame(0, 300, 220, 140), Expiry{At: &due})
		follow = created(t, b, model.Code, map[string]any{"path": "a.go", "followOf": old.ID}, frame(0, 1600, 220, 140))
		kept := created(t, b, model.Note, map[string]any{"markdown": "kept"}, frame(0, 600, 220, 140))
		created(t, b, model.Arrow, map[string]any{"from": map[string]any{"object": kept.ID}, "to": map[string]any{"object": follow.ID}}, nil)
		for i := range 24 {
			created(t, b, model.Group, map[string]any{"title": fmt.Sprint("around ", i), "members": []any{kept.ID, follow.ID}}, nil)
		}
		return old, term, follow
	}
	retarget := func(b *Board, follow model.Object, of string) error {
		return api(b, func() error {
			_, err := b.Update(follow.ID, nil, nil, nil, map[string]any{"followOf": of}, "", "")
			return err
		})
	}
	twin := clockedAt("/r")
	twin.MaxLine = math.MaxInt
	old, term, follow := build(twin)
	limit, _ := twin.boardGetExact(twin.routedFrames())
	for _, of := range []string{term.ID, old.ID, term.ID} {
		if err := retarget(twin, follow, of); err != nil {
			t.Fatal(err)
		}
		twin.boardGetLen()
		measuredMeansSent(t, twin, "following "+of)
	}
	// A follow tile that expires itself stops the terminal it follows following once it goes: the
	// terminal it follows now, and not the one it followed, is measured so.
	ending := created(t, twin, model.Code, map[string]any{"path": "b.go", "followOf": old.ID}, frame(300, 1600, 220, 140), Expiry{At: &due})
	for _, of := range []string{term.ID, old.ID} {
		if err := retarget(twin, ending, of); err != nil {
			t.Fatal(err)
		}
		twin.boardGetLen()
		measuredMeansSent(t, twin, "an expiring follow tile following "+of)
	}
	b := clockedAt("/r")
	b.MaxLine = limit
	_, term, follow = build(b)
	requireTooLarge(t, retarget(b, follow, term.ID), "the follow tile following an expiring terminal")
	if got := b.objects[follow.ID].Props["followOf"]; got == term.ID {
		t.Fatal("the refused retarget left the tile following the expiring terminal")
	}
	at := due.Add(345678901)
	b.Clock = func() time.Time { return at }
	if deleted := b.ExpireObjects(at); len(deleted) != 1 || deleted[0] != term.ID || len(b.settleHeld) != 0 {
		t.Fatalf("expired %v, held %v", deleted, b.settleHeld)
	}
	if line, _ := boardGetLine(t, b); line > limit {
		t.Fatalf("the terminal's expiry left board.get a %d-byte line, past the %d", line, limit)
	}
}

// The review of the answer path queued six composer prompts, each with a mention of a note due
// to expire and one of a note kept, at the 1,981-byte line their board was measured to come to at
// most: the expiry of the one note took back one mention of each prompt, a receipt each, and left
// the other queued, to go back in a receipt of its own, so the board would have come to 2,510
// bytes and the expiry was held. What a prompt's mentions may go back in is measured as a receipt
// for each object easld may delete that they name, beside the one the rest go back in: at the
// line the prompts are measured to come to, the note expires, and the rest go back, within it.
func TestComposerMentionsGoingBackOneObjectAtATimeAreMeasured(t *testing.T) {
	due := time.Date(2027, 2, 3, 4, 5, 6, 0, time.UTC)
	queued := due.Add(-time.Minute)
	build := func(b *Board) (ending model.Object) {
		term := created(t, b, model.Terminal, map[string]any{"name": "worker"}, frame(0, 0, 200, 120))
		kept := created(t, b, model.Note, map[string]any{"markdown": "keep"}, frame(0, 500, 200, 120))
		ending = created(t, b, model.Note, map[string]any{"markdown": "temporary"}, frame(0, 800, 200, 120), Expiry{At: &due})
		for i := range 6 {
			var mentions []model.Mention
			for j, id := range []string{ending.ID, kept.ID} {
				mentions = append(mentions, model.Mention{ID: fmt.Sprintf("men_source_%d_%d", i, j), Label: "tile", Target: map[string]any{"kind": "object", "object": id}, StagedAt: queued})
			}
			if err := api(b, func() error {
				b.QueueComposerPrompt(fmt.Sprint("look ", i), term.ID, mentions, false, "vw_viewer001", queued)
				return nil
			}); err != nil {
				t.Fatalf("prompt %d at the %d-byte line it was measured at: %v", i, b.MaxLine, err)
			}
		}
		return ending
	}
	twin := clockedAt("/r")
	build(twin)
	limit, _ := twin.boardGetExact(twin.routedFrames())
	b := clockedAt("/r")
	b.MaxLine = limit
	ending := build(b)
	events := recorder(b)
	at := due.Add(time.Second)
	b.Clock = func() time.Time { return at }
	if deleted := b.ExpireObjects(at); len(deleted) != 1 || deleted[0] != ending.ID || len(b.settleHeld) != 0 {
		t.Fatalf("at the %d-byte line: expired %v, held %v", limit, deleted, b.settleHeld)
	}
	if line, _ := boardGetLine(t, b); line > limit {
		t.Fatalf("the expiry left board.get a %d-byte line, past the %d", line, limit)
	}
	if most, _ := b.boardGetExact(b.routedFrames()); most > limit {
		t.Fatalf("the mentions left are measured to come to %d bytes, past the %d", most, limit)
	}
	b.ExpireComposerPrompts(queued.Add(composerLifetime + time.Second))
	if len(b.ComposerQueues()) != 0 || len(b.composerHeld) != 0 {
		t.Fatalf("the mentions left are still queued %v, held %v", b.ComposerQueues(), b.composerHeld)
	}
	if line, _ := boardGetLine(t, b); line > limit {
		t.Fatalf("the mentions going back left board.get a %d-byte line, past the %d", line, limit)
	}
	requireSent(t, b, events, 0)
}

// The review of the answer path closed a board at the line it read at, its groups given a legacy
// `name`, and, apart, two groups listing each other: its close was taken, and the board opened
// again 4 and 6 bytes past the line, as its file loads `name` as `title` and refits groups around
// groups eight times over. A close measures the board as its file loads it, and is refused when
// that would read past the line.
func TestACloseMeasuresTheBoardAsItsFileLoadsIt(t *testing.T) {
	for _, shape := range []string{"named groups", "groups around each other"} {
		t.Run(shape, func(t *testing.T) {
			dir := t.TempDir()
			root := filepath.Join(dir, "root")
			if err := os.Mkdir(root, 0o755); err != nil {
				t.Fatal(err)
			}
			reg := NewRegistry(filepath.Join(dir, "boards"), time.Hour, "")
			reg.Mu.Lock()
			defer reg.Mu.Unlock()
			b, err := reg.Open(root)
			if err != nil {
				t.Fatal(err)
			}
			at := time.Date(2027, 1, 1, 0, 0, 0, 0, time.UTC)
			b.Clock = func() time.Time { return at }
			kept := created(t, b, model.Note, map[string]any{"markdown": "kept"}, frame(0, 0, 200, 126))
			switch shape {
			case "named groups":
				for range 4 {
					created(t, b, model.Group, map[string]any{"name": "set", "members": []any{kept.ID}}, nil)
				}
			case "groups around each other":
				inner := created(t, b, model.Group, map[string]any{"members": []any{kept.ID}}, nil)
				outer := created(t, b, model.Group, map[string]any{"members": []any{inner.ID}}, nil)
				if err := api(b, func() error {
					_, err := b.Update(inner.ID, nil, nil, nil, map[string]any{"members": []any{kept.ID, outer.ID}}, "", "")
					return err
				}); err != nil {
					t.Fatal(err)
				}
			}
			limit, _ := boardGetLine(t, b)
			b.MaxLine = limit
			requireTooLarge(t, reg.Close(b.ID(), nil, nil), "the close of a board that opens again past the line")
			if _, open := reg.Board(b.ID()); !open {
				t.Fatal("the refused close closed the board")
			}
			if line, _ := boardGetLine(t, b); line != limit {
				t.Fatalf("the refused close left board.get a %d-byte line, was %d", line, limit)
			}
			b.MaxLine = 0
			if err := reg.Close(b.ID(), nil, nil); err != nil {
				t.Fatal(err)
			}
			again, err := reg.Open(root)
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = reg.Close(again.ID(), nil, nil) }()
			if line, _ := boardGetLine(t, again); line <= limit {
				t.Fatalf("the board opened again at %d bytes, which the %d-byte line would have held", line, limit)
			}
		})
	}
}

// A board file that an older easld or the app wrote, its groups given a legacy `name` and two of
// them listing each other, held to the line it reads at as the file holds it: its opening, which
// loads `name` as `title` and refits the groups, leaves it as the file holds it rather than past
// the line, its file untouched, and with room loads it so.
func TestABoardFileOpensAsFarAsItsLineAllows(t *testing.T) {
	dir := t.TempDir()
	root := filepath.Join(dir, "root")
	if err := os.Mkdir(root, 0o755); err != nil {
		t.Fatal(err)
	}
	id := store.PathID(root)
	format := store.Format
	at := time.Date(2026, 12, 1, 0, 0, 0, 0, time.UTC)
	object := func(id string, typ model.ObjectType, f model.Frame, props map[string]any) model.Object {
		return model.Object{ID: id, Type: typ, Rev: 1, Frame: f, CreatedAt: at, UpdatedAt: at, CreatedBy: model.Actor{Kind: "user"}, Props: props}
	}
	snap := &store.Snapshot{Format: &format, ID: id, Root: root, Revision: 7, Objects: []model.Object{
		object("obj_kept", model.Note, model.Frame{W: 200, H: 126}, map[string]any{"markdown": "kept"}),
		object("obj_named0", model.Group, model.Frame{W: 1, H: 1}, map[string]any{"name": "set", "members": []any{"obj_kept"}}),
		object("obj_named1", model.Group, model.Frame{W: 1, H: 1}, map[string]any{"name": "set", "members": []any{"obj_kept"}}),
		object("obj_ring0", model.Group, model.Frame{W: 1, H: 1}, map[string]any{"members": []any{"obj_kept", "obj_ring1"}}),
		object("obj_ring1", model.Group, model.Frame{W: 1, H: 1}, map[string]any{"members": []any{"obj_ring0"}}),
	}}
	reg := NewRegistry(filepath.Join(dir, "boards"), time.Hour, "")
	if err := reg.Store.Write(snap); err != nil {
		t.Fatal(err)
	}
	file, err := os.ReadFile(reg.Store.Path(id))
	if err != nil {
		t.Fatal(err)
	}
	stored := fromSnapshot(snap)
	stored.opening = strings.Repeat("O", 26)
	limit, _ := boardGetLine(t, stored)
	loaded := FromSnapshot(snap)
	loaded.opening = stored.opening
	if line, _ := boardGetLine(t, loaded); line <= limit {
		t.Fatalf("the file loads at %d bytes, within the %d it holds", line, limit)
	}
	reg.MaxLine = limit
	reg.Mu.Lock()
	defer reg.Mu.Unlock()
	b, err := reg.Open(root)
	if err != nil {
		t.Fatal(err)
	}
	if line, _ := boardGetLine(t, b); line > limit {
		t.Fatalf("the board opened at a %d-byte board.get, past the %d-byte line", line, limit)
	}
	if now, _ := os.ReadFile(reg.Store.Path(id)); string(now) != string(file) {
		t.Fatal("opening the board wrote its file")
	}
	reg.MaxLine, b.MaxLine = 0, 0
	if err := reg.Close(id, nil, nil); err != nil {
		t.Fatal(err)
	}
	again, err := reg.Open(root)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reg.Close(id, nil, nil) }()
	for _, g := range []string{"obj_named0", "obj_named1"} {
		if props := again.objects[g].Props; props["title"] != "set" || props["name"] != nil {
			t.Fatalf("%s opened with room as %v", g, props)
		}
	}
	if again.objects["obj_ring0"].Frame == (model.Frame{W: 1, H: 1}) {
		t.Fatal("the groups opened with room weren't refit")
	}
}

// The review of the answer path had a code tile that expires follow another code tile, whose
// object.get, with its history, was the longest line easld sent of the board: at its expiry
// nothing was deleted, as its deletion wrote `follow: false` on the tile it followed, 43 bytes
// past the line, and only a terminal's room is kept for that. Only a terminal stops following its
// follow tile: the tile expires within the line, made so or as a board file holds it, and leaves
// the tile it followed as it was.
func TestAFollowTileOfAnotherTileExpiresLeavingThatTileAsItWas(t *testing.T) {
	due := time.Date(2036, 3, 4, 5, 6, 7, 0, time.UTC)
	history := make([]any, 40)
	for i := range history {
		history[i] = map[string]any{"path": fmt.Sprintf("src/file%02d.go", i), "action": "edit"}
	}
	chain := func(t *testing.T, b *Board) (parent, leaf model.Object) {
		parent = created(t, b, model.Code, map[string]any{"path": "a.go", "history": history}, frame(0, 0, 400, 300))
		leaf = created(t, b, model.Code, map[string]any{"path": "b.go", "followOf": parent.ID}, frame(0, 400, 400, 300), Expiry{At: &due})
		return parent, leaf
	}
	expires := func(t *testing.T, b *Board, parent, leaf string) {
		t.Helper()
		before := b.objects[parent]
		limit, _ := b.boardGetExact(b.routedFrames())
		if n := b.objectGetLen(before); n > limit {
			limit = n
		} else {
			t.Fatalf("the followed tile's object.get, %d bytes, isn't the longest line, %d", n, limit)
		}
		b.MaxLine = limit
		at := due.Add(time.Second)
		b.Clock = func() time.Time { return at }
		if deleted := b.ExpireObjects(at); len(deleted) != 1 || deleted[0] != leaf || len(b.settleHeld) != 0 {
			t.Fatalf("at the %d-byte line: expired %v, held %v", limit, deleted, b.settleHeld)
		}
		if after := b.objects[parent]; after.Rev != before.Rev || !model.Equal(after.Props, before.Props) {
			t.Fatalf("the followed tile went from rev %d %v to rev %d %v", before.Rev, before.Props["follow"], after.Rev, after.Props["follow"])
		}
	}
	t.Run("made so", func(t *testing.T) {
		b := clockedAt(t.TempDir())
		parent, leaf := chain(t, b)
		expires(t, b, parent.ID, leaf.ID)
	})
	t.Run("as a board file holds it", func(t *testing.T) {
		dir := t.TempDir()
		root := filepath.Join(dir, "root")
		if err := os.Mkdir(root, 0o755); err != nil {
			t.Fatal(err)
		}
		id := store.PathID(root)
		maker := New(id, root)
		parent, leaf := chain(t, maker)
		reg := NewRegistry(filepath.Join(dir, "boards"), time.Hour, "")
		if err := reg.Store.Write(maker.Snapshot()); err != nil {
			t.Fatal(err)
		}
		reg.Mu.Lock()
		defer reg.Mu.Unlock()
		b, err := reg.Open(root)
		if err != nil {
			t.Fatal(err)
		}
		defer func() { b.MaxLine = 0; _ = reg.Close(id, nil, nil) }()
		expires(t, b, parent.ID, leaf.ID)
	})
}

// The review of the answer path stored boards that read within the line as their files held
// them, but not as easld loads them: four answers whose correctness easld derives as it reads
// them grew board.get from 1,685 to 1,749 bytes, and four tiles saved in the first format, whose
// frames leave out their title bars, from 1,144 to 1,148; both opened, and a terminal saved
// working opened without its `restored` mark. What easld can't open a board without (fromSnapshot)
// is measured as it opens: a board it couldn't send so isn't opened, its file left as it is, even
// the anchors it would scrub, and opens as it loads once the line has room.
func TestABoardOpensOnlyAsEasldCanSendItAsItLoads(t *testing.T) {
	at := time.Date(2026, 12, 1, 0, 0, 0, 0, time.UTC)
	object := func(id string, typ model.ObjectType, f model.Frame, props map[string]any) model.Object {
		return model.Object{ID: id, Type: typ, Rev: 1, Z: 1, Frame: f, CreatedAt: at, UpdatedAt: at, CreatedBy: model.Actor{Kind: "user"}, Props: props}
	}
	working := func() model.Object {
		return object("obj_term", model.Terminal, model.Frame{X: 600, W: 400, H: 300}, map[string]any{"lifecycle": map[string]any{"state": "working", "seen": false}})
	}
	restored := func(t *testing.T, b *Board) {
		t.Helper()
		if lc, _ := b.objects["obj_term"].Props["lifecycle"].(map[string]any); lc["restored"] != true {
			t.Fatalf("the terminal opened as %v", lc)
		}
	}
	first, current := 1, store.Format
	var asks, tiles []model.Object
	for i := range 4 {
		props := askProps(map[string]any{"status": "answered", "answer": map[string]any{"option": "a"}, "correct": "a", "keep": true})
		asks = append(asks, object(fmt.Sprint("obj_ask", i), model.Question, model.Frame{Y: 400 * float64(i), W: 300, H: 200}, props))
		tiles = append(tiles, object(fmt.Sprint("obj_tile", i), model.Note, model.Frame{Y: 400 * float64(i), W: 200, H: 74}, map[string]any{"markdown": "tile"}))
	}
	for _, c := range []struct {
		name    string
		format  *int
		objects []model.Object
		loaded  func(t *testing.T, b *Board)
	}{
		{"answers read anew", &current, asks, func(t *testing.T, b *Board) {
			for _, ask := range asks {
				if answer, _ := b.objects[ask.ID].Props["answer"].(map[string]any); answer["correct"] != true {
					t.Fatalf("%s opened answered %v", ask.ID, answer)
				}
			}
		}},
		{"tiles saved in the first format", &first, tiles, func(t *testing.T, b *Board) {
			for _, tile := range tiles {
				if h := b.objects[tile.ID].Frame.H; h != 74+TileTitleHeight {
					t.Fatalf("%s opened %v high", tile.ID, h)
				}
			}
		}},
		{"a terminal saved working", &current, []model.Object{working()}, restored},
		{"anchors it would scrub", &current, []model.Object{working(), object("obj_code", model.Code, model.Frame{Y: 400, W: 400, H: 300}, map[string]any{"path": "../outside.rs", "anchor": "x"})}, func(t *testing.T, b *Board) {
			restored(t, b)
			if _, anchored := b.objects["obj_code"].Props["anchor"]; anchored {
				t.Fatal("the code tile opened with the anchor easld scrubs")
			}
		}},
	} {
		t.Run(c.name, func(t *testing.T) {
			dir := t.TempDir()
			root := filepath.Join(dir, "root")
			if err := os.Mkdir(root, 0o755); err != nil {
				t.Fatal(err)
			}
			id := store.PathID(root)
			snap := func() *store.Snapshot {
				return &store.Snapshot{Format: c.format, ID: id, Root: root, Revision: 3, Objects: c.objects}
			}
			// The line the board opens at, in a twin of its store with no line.
			twin := NewRegistry(filepath.Join(dir, "twin"), time.Hour, "")
			if err := twin.Store.Write(snap()); err != nil {
				t.Fatal(err)
			}
			twin.Mu.Lock()
			opened, err := twin.Open(root)
			if err != nil {
				t.Fatal(err)
			}
			line, _ := boardGetLine(t, opened)
			_ = twin.Close(id, nil, nil)
			twin.Mu.Unlock()

			reg := NewRegistry(filepath.Join(dir, "boards"), time.Hour, "")
			if err := reg.Store.Write(snap()); err != nil {
				t.Fatal(err)
			}
			file, err := os.ReadFile(reg.Store.Path(id))
			if err != nil {
				t.Fatal(err)
			}
			reg.Mu.Lock()
			defer reg.Mu.Unlock()
			reg.MaxLine = line - 1
			_, err = reg.Open(root)
			requireTooLarge(t, err, "the opening of a board past the line as it loads")
			if now, _ := os.ReadFile(reg.Store.Path(id)); string(now) != string(file) {
				t.Fatal("the refused opening wrote the board's file")
			}
			if _, open := reg.Board(id); open {
				t.Fatal("the refused opening left the board open")
			}
			reg.MaxLine = line
			b, err := reg.Open(root)
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = reg.Close(id, nil, nil) }()
			if n, _ := boardGetLine(t, b); n > line {
				t.Fatalf("the board opened at a %d-byte board.get, past the %d-byte line", n, line)
			}
			c.loaded(t, b)
		})
	}
}
