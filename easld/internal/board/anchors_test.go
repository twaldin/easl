package board

import (
	"bytes"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

func legacyAnchorSnapshot(root, id string, objects ...model.Object) *store.Snapshot {
	format := store.Format
	at := time.Date(2026, 10, 1, 12, 0, 0, 0, time.UTC)
	for i := range objects {
		objects[i].Rev = 7
		objects[i].CreatedAt, objects[i].UpdatedAt = at, at
		objects[i].CreatedBy = model.Actor{Kind: "user"}
		objects[i].Frame = model.Frame{X: float64(i * 300), W: 200, H: 100}
	}
	return &store.Snapshot{Format: &format, ID: id, Root: root, Revision: 19, Objects: objects,
		Unknown: map[string]any{"futureState": map[string]any{"kept": "yes"}}}
}

func TestRegistryLoadScrubsPersistedAnchorsBeforeOpening(t *testing.T) {
	root := t.TempDir()
	if err := os.WriteFile(filepath.Join(root, "inside.rs"), []byte("inside anchor\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	const markdown = "Authored prose anchor=\"keep prose\"\r\n\r\n> - ~~~rs file=../outside.rs#L1 anchor=\"LEAKED_NOTE_ANCHOR_7a91\"  \r\n>   authored body anchor=\"keep body\"\r\n>   ~~~\r\n\r\n```rs file=inside.rs#L1 anchor=\"inside anchor\"\r\n```\r\n\r\n```rs file=missing.rs#L1 anchor=\"missing anchor\"\r\n```\r\n"
	const clean = "Authored prose anchor=\"keep prose\"\r\n\r\n> - ~~~rs file=../outside.rs#L1   \r\n>   authored body anchor=\"keep body\"\r\n>   ~~~\r\n\r\n```rs file=inside.rs#L1 anchor=\"inside anchor\"\r\n```\r\n\r\n```rs file=missing.rs#L1 anchor=\"missing anchor\"\r\n```\r\n"
	reg := NewRegistry(t.TempDir(), time.Hour, "")
	id := store.PathID(root)
	snap := legacyAnchorSnapshot(root, id,
		model.Object{ID: "obj_note", Type: model.Note, Props: map[string]any{"markdown": markdown, "caption": "authored caption"}},
		model.Object{ID: "obj_code", Type: model.Code, Props: map[string]any{"path": "../outside.rs", "anchor": "LEAKED_CODE_ANCHOR_7a91", "range": model.LineRange{Start: 1, End: 1}.JSON(), "caption": "keep caption"}},
		model.Object{ID: "obj_inside", Type: model.Code, Props: map[string]any{"path": "inside.rs", "anchor": "inside anchor"}},
		model.Object{ID: "obj_missing", Type: model.Code, Props: map[string]any{"path": "missing.rs", "anchor": "missing anchor"}},
	)
	if err := reg.Store.Write(snap); err != nil {
		t.Fatal(err)
	}
	snap.Objects[0].Props["markdown"] = clean
	delete(snap.Objects[1].Props, "anchor")
	opened := false
	reg.Opened = func(b *Board, _ string) {
		opened = true
		if b.objects["obj_note"].Props["markdown"] != clean || b.objects["obj_code"].Props["anchor"] != nil {
			t.Error("opened callback observed persisted legacy anchors")
		}
	}
	reg.Mu.Lock()
	b, err := reg.Open(root)
	reg.Mu.Unlock()
	if err != nil {
		t.Fatal(err)
	}
	if !opened || b.Revision() != 19 {
		t.Fatalf("open = %v, revision = %d", opened, b.Revision())
	}
	for _, expected := range snap.Objects {
		if got := b.objects[expected.ID]; !reflect.DeepEqual(got.FileJSON(), expected.FileJSON()) {
			t.Errorf("loaded %s = %#v, want %#v", expected.ID, got.FileJSON(), expected.FileJSON())
		}
	}
	if len(b.history.open) != 0 || len(b.history.openUpdates) != 0 {
		t.Fatalf("normalization recorded history: %+v", b.history)
	}
	entries := b.Activity.Entries()
	if len(entries) != 1 || entries[0].Kind != KindRestart || entries[0].Rev != 19 {
		t.Fatalf("normalization recorded activity: %+v", entries)
	}
	disk, err := reg.Store.Read(id)
	if err != nil || disk == nil {
		t.Fatalf("read normalized board: %v", err)
	}
	if !reflect.DeepEqual(disk.JSON(), snap.JSON()) {
		t.Fatalf("disk state changed beyond anchors: %#v, want %#v", disk.JSON(), snap.JSON())
	}
	data, err := os.ReadFile(reg.Store.Path(id))
	if err != nil {
		t.Fatal(err)
	}
	if bytes.Contains(data, []byte("LEAKED_")) {
		t.Fatalf("disk retained legacy anchor: %s", data)
	}
	fixed := time.Unix(1234567890, 0)
	if err := os.Chtimes(reg.Store.Path(id), fixed, fixed); err != nil {
		t.Fatal(err)
	}
	before, err := os.Stat(reg.Store.Path(id))
	if err != nil {
		t.Fatal(err)
	}
	again := NewRegistry(reg.Store.Dir, time.Hour, "")
	again.Mu.Lock()
	reloaded, err := again.Open(root)
	again.Mu.Unlock()
	if err != nil {
		t.Fatal(err)
	}
	after, err := os.Stat(reg.Store.Path(id))
	if err != nil {
		t.Fatal(err)
	}
	if !os.SameFile(before, after) || !after.ModTime().Equal(before.ModTime()) || reloaded.Revision() != 19 {
		t.Fatal("a second load rewrote normalized metadata or changed its revision")
	}
}

// committing has each opening run before before its load commits, and after after it (nil for
// nothing), as another process may change the store as an opening writes it.
func committing(t *testing.T, before, after func()) {
	t.Helper()
	commit = func(l *store.Load) error {
		if before != nil {
			before()
		}
		err := l.Commit()
		if after != nil {
			after()
		}
		return err
	}
	t.Cleanup(func() { commit = (*store.Load).Commit })
}

// opening is reg.Open(root), under the registry's lock.
func opening(reg *Registry, root string) (*Board, error) {
	reg.Mu.Lock()
	defer reg.Mu.Unlock()
	return reg.Open(root)
}

// The review of the anchors an opening scrubs failed their save with a store easld could read but
// not write (mode 0555), which doesn't stop a test run with the privilege to write any folder, and
// saved them over a board restored at the board's own file once the opening had read it. The save
// fails here as nothing stops: the board is restored as the opening commits. The opening, which
// writes the board's own file over only the file it read, fails, no board open, the restored board
// left as it is, and the next opening opens that.
func TestRegistryLoadPropagatesAnchorNormalizationSaveFailure(t *testing.T) {
	root := t.TempDir()
	reg := NewRegistry(t.TempDir(), time.Hour, "")
	id := store.PathID(root)
	snap := legacyAnchorSnapshot(root, id, model.Object{ID: "obj_code", Type: model.Code, Props: map[string]any{"path": "../outside.rs", "anchor": "legacy"}})
	data, err := snap.Encode()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(reg.Store.Path(id), data, 0o644); err != nil {
		t.Fatal(err)
	}
	restored := legacyAnchorSnapshot(root, id, model.Object{ID: "obj_code", Type: model.Code, Props: map[string]any{"path": "restored.rs"}})
	restored.Revision = 20
	restoredData, err := restored.Encode()
	if err != nil {
		t.Fatal(err)
	}
	committing(t, func() {
		if err := os.WriteFile(reg.Store.Path(id), restoredData, 0o644); err != nil {
			t.Error(err)
		}
	}, nil)
	b, err := opening(reg, root)
	if b != nil || err == nil || !strings.Contains(err.Error(), "changed since the opening read it") || len(reg.Boards()) != 0 {
		t.Fatalf("failed normalization save published a board: %v, %v, %v", b, err, reg.Boards())
	}
	after, readErr := os.ReadFile(reg.Store.Path(id))
	if readErr != nil || !bytes.Equal(after, restoredData) {
		t.Fatalf("failed normalization wrote over the board restored: %q, %v", after, readErr)
	}
	commit = (*store.Load).Commit
	b, err = opening(reg, root)
	if err != nil || b.Revision() != 20 || b.objects["obj_code"].Props["path"] != "restored.rs" {
		t.Fatalf("the next opening opened %v (%v), want the board restored", b, err)
	}
}

// The review of the anchors an opening scrubs found a repository board, at revision 7 in
// renamed.json with an anchor to scrub, written twice to its own file as it opened: linked into
// place as the file held it, then renamed over with its anchors scrubbed, over revision 9 restored
// there in between. The opening writes the board's own file once, its anchors scrubbed, as its load
// commits: a board restored there before is left as it is, the opening refused, and one restored
// once it is written is never written over by the opening.
func TestAnOpeningWritesTheAnchorsItScrubsOnce(t *testing.T) {
	setup := func(t *testing.T) (reg *Registry, repo, own, renamed string, held, restored []byte) {
		dir := t.TempDir()
		repo = filepath.Join(dir, "repo")
		commonDir := becomeRepository(t, repo)
		id := store.RepoID(commonDir)
		reg = NewRegistry(filepath.Join(dir, "boards"), time.Hour, "")
		board := func(revision int, props map[string]any) []byte {
			snap := legacyAnchorSnapshot(store.CanonicalRoot(commonDir), id, model.Object{ID: "obj_code", Type: model.Code, Props: props})
			snap.Revision = revision
			snap.Repo = &store.RepoRecord{CommonDir: commonDir, Worktrees: []store.WorktreeRecord{}}
			data, err := snap.Encode()
			if err != nil {
				t.Fatal(err)
			}
			return data
		}
		held = board(7, map[string]any{"path": "../outside.rs", "anchor": "LEAKED"})
		restored = board(9, map[string]any{"path": "restored.rs"})
		if err := os.MkdirAll(reg.Store.Dir, 0o755); err != nil {
			t.Fatal(err)
		}
		own, renamed = reg.Store.Path(id), filepath.Join(reg.Store.Dir, "renamed.json")
		if err := os.WriteFile(renamed, held, 0o644); err != nil {
			t.Fatal(err)
		}
		return reg, repo, own, renamed, held, restored
	}
	restore := func(t *testing.T, own string, restored []byte) {
		if err := os.WriteFile(own, restored, 0o644); err != nil {
			t.Error(err)
		}
	}
	t.Run("restored once it is written", func(t *testing.T) {
		reg, repo, own, renamed, held, restored := setup(t)
		var written []byte
		committing(t, nil, func() {
			written, _ = os.ReadFile(own)
			restore(t, own, restored)
		})
		b, err := opening(reg, repo)
		if err != nil {
			t.Fatal(err)
		}
		if b.Revision() != 7 || b.objects["obj_code"].Props["anchor"] != nil {
			t.Errorf("opened at revision %d with %v", b.Revision(), b.objects["obj_code"].Props)
		}
		if bytes.Contains(written, []byte("LEAKED")) || !bytes.Contains(written, []byte(`"revision":7`)) {
			t.Errorf("the opening wrote %s, want the board at revision 7, its anchor scrubbed", written)
		}
		if data, err := os.ReadFile(own); err != nil || !bytes.Equal(data, restored) {
			t.Errorf("its own file holds %s (%v), want revision 9 as it was restored", data, err)
		}
		if data, err := os.ReadFile(renamed); err != nil || !bytes.Equal(data, held) {
			t.Errorf("renamed.json holds %s (%v), want it as it was", data, err)
		}
	})
	t.Run("restored before it is written", func(t *testing.T) {
		reg, repo, own, renamed, held, restored := setup(t)
		committing(t, func() { restore(t, own, restored) }, nil)
		if b, err := opening(reg, repo); b != nil || err == nil || !strings.Contains(err.Error(), "own file") || len(reg.Boards()) != 0 {
			t.Fatalf("opened %v (%v), want the opening refused", b, err)
		}
		if data, err := os.ReadFile(own); err != nil || !bytes.Equal(data, restored) {
			t.Errorf("its own file holds %s (%v), want revision 9 as it was restored", data, err)
		}
		if data, err := os.ReadFile(renamed); err != nil || !bytes.Equal(data, held) {
			t.Errorf("renamed.json holds %s (%v), want it as it was", data, err)
		}
	})
}

// The review of the asks an opening archives found them saved over a board restored at the
// board's own file once the opening had read it. They are saved as the opening's load commits,
// over only the file it read: the board restored is left as it is, the opening refused.
func TestAnAskArchivedAsItsBoardOpensIsSavedOverOnlyTheBoardRead(t *testing.T) {
	root := t.TempDir()
	reg := NewRegistry(t.TempDir(), time.Hour, "")
	id := store.PathID(root)
	at := time.Date(2026, 10, 1, 12, 0, 0, 0, time.UTC)
	ask := model.Object{ID: "obj_ask", Type: model.Question, Rev: 1, Frame: model.Frame{W: 300, H: 200}, CreatedBy: model.Actor{Kind: "user"},
		CreatedAt: at, UpdatedAt: at, Props: askProps(map[string]any{"status": "answered", "answer": map[string]any{"option": "a"}})}
	format := store.Format
	snap := &store.Snapshot{Format: &format, ID: id, Root: root, Revision: 3, Objects: []model.Object{ask}}
	if err := reg.Store.Write(snap); err != nil {
		t.Fatal(err)
	}
	snap.Revision, snap.Objects = 9, nil
	restored, err := snap.Encode()
	if err != nil {
		t.Fatal(err)
	}
	committing(t, func() {
		if err := os.WriteFile(reg.Store.Path(id), restored, 0o644); err != nil {
			t.Error(err)
		}
	}, nil)
	if b, err := opening(reg, root); b != nil || err == nil || !strings.Contains(err.Error(), "changed since the opening read it") {
		t.Fatalf("opened %v (%v), want the opening refused", b, err)
	}
	if data, err := os.ReadFile(reg.Store.Path(id)); err != nil || !bytes.Equal(data, restored) {
		t.Fatalf("its own file holds %s (%v), want revision 9 as it was restored", data, err)
	}
}

// The review of the anchors an opening scrubs counted a folder's board loaded once its load
// committed, before the anchors were saved: their save failed, the opening refused, and once the
// folder's parent became a repository its board opened empty, the folder's board left behind. A
// board counts as loaded only once its opening has written all it writes; one that fails to (its
// own file, here, a folder as the opening commits, which no file is renamed over) is taken into
// the repository board as one never opened.
func TestAFolderBoardWhoseOpeningFailedToWriteItIsTakenIn(t *testing.T) {
	dir := t.TempDir()
	parent := filepath.Join(dir, "parent")
	folder := filepath.Join(parent, "folder")
	if err := os.MkdirAll(folder, 0o755); err != nil {
		t.Fatal(err)
	}
	reg := NewRegistry(filepath.Join(dir, "boards"), time.Hour, "")
	id := store.PathID(folder)
	snap := legacyAnchorSnapshot(store.Standardized(folder), id, model.Object{ID: "obj_code", Type: model.Code, Props: map[string]any{"path": "../outside.rs", "anchor": "legacy"}})
	data, err := snap.Encode()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(reg.Store.Dir, 0o755); err != nil {
		t.Fatal(err)
	}
	own := reg.Store.Path(id)
	if err := os.WriteFile(own, data, 0o644); err != nil {
		t.Fatal(err)
	}
	committing(t, func() {
		if err := os.Remove(own); err != nil {
			t.Error(err)
		}
		if err := os.Mkdir(own, 0o755); err != nil {
			t.Error(err)
		}
	}, nil)
	if b, err := opening(reg, folder); b != nil || err == nil || len(reg.Boards()) != 0 {
		t.Fatalf("opened %v (%v), want the opening refused", b, err)
	}
	commit = (*store.Load).Commit
	if err := os.Remove(own); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(own, data, 0o644); err != nil {
		t.Fatal(err)
	}
	commonDir := becomeRepository(t, parent)
	b, err := opening(reg, parent)
	if err != nil {
		t.Fatal(err)
	}
	if _, ok := b.objects["obj_code"]; !ok || b.Repo == nil || !slices.Equal(b.Repo.Merged, []string{id}) || b.ID() != store.RepoID(commonDir) {
		t.Fatalf("the repository board opened with %v, merged %+v, want the folder's board taken in", b.Objects(), b.Repo)
	}
	if _, err := os.Stat(own); !os.IsNotExist(err) {
		t.Errorf("the folder's board is still in the store: %v", err)
	}
}

func TestSnapshotAnchorScrubTreatsEveryCodeAnchorAsMetadata(t *testing.T) {
	root := t.TempDir()
	if err := os.WriteFile(filepath.Join(root, "inside.rs"), []byte("inside anchor\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("../outside.rs", filepath.Join(root, "escape.rs")); err != nil {
		t.Fatal(err)
	}
	for _, test := range []struct {
		name  string
		props map[string]any
		scrub bool
	}{
		{"explicit anchor without range", map[string]any{"path": "../outside.rs", "anchor": "explicit metadata"}, true},
		{"follow anchor", map[string]any{"path": "../outside.rs", "followOf": "obj_source", "anchor": "follow metadata"}, true},
		{"pinned outside path", map[string]any{"path": "../outside.rs", "pinnedCommit": "HEAD", "anchor": "pinned metadata"}, true},
		{"invalid pin outside path", map[string]any{"path": "../outside.rs", "pinnedCommit": "-invalid", "anchor": "pinned metadata"}, true},
		{"empty path", map[string]any{"path": "", "anchor": "invalid metadata"}, true},
		{"symlink escape", map[string]any{"path": "escape.rs", "anchor": "symlink metadata"}, true},
		{"code ignores note root override", map[string]any{"path": "inside.rs", "root": "..", "anchor": "inside metadata"}, false},
		{"allowed explicit anchor", map[string]any{"path": "inside.rs", "anchor": "authored metadata"}, false},
		{"missing inside file", map[string]any{"path": "missing.rs", "anchor": "missing metadata"}, false},
		{"unresolved ref", map[string]any{"path": "inside.rs", "ref": "gone", "anchor": "unresolved metadata"}, false},
		{"failed pin", map[string]any{"path": "inside.rs", "pinnedCommit": "unknown", "anchor": "unresolved metadata"}, false},
	} {
		t.Run(test.name, func(t *testing.T) {
			object := model.Object{ID: "obj_code", Type: model.Code, Props: test.props}
			expected := object.Clone()
			if test.scrub {
				delete(expected.Props, "anchor")
			}
			snap := &store.Snapshot{Root: root, Objects: []model.Object{object}}
			if changed := scrubSnapshotAnchors(snap); changed != test.scrub {
				t.Fatalf("changed = %v, want %v", changed, test.scrub)
			}
			if !reflect.DeepEqual(snap.Objects[0], expected) {
				t.Fatalf("scrubbed object = %#v, want %#v", snap.Objects[0], expected)
			}
			if scrubSnapshotAnchors(snap) {
				t.Fatal("a second scrub changed normalized metadata")
			}
		})
	}
}
