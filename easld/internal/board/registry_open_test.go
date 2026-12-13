package board

import (
	"bytes"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

func linkedOpening(t *testing.T) (*Registry, string, *store.Snapshot) {
	t.Helper()
	dir := t.TempDir()
	repo, checkout := filepath.Join(dir, "repo"), filepath.Join(dir, "topic")
	commonDir := becomeRepository(t, repo)
	gitIn(t, repo, "worktree", "add", "-q", "-b", "topic", checkout)
	snap := legacyAnchorSnapshot(store.CanonicalRoot(commonDir), store.RepoID(commonDir))
	snap.Repo = &store.RepoRecord{CommonDir: commonDir, Worktrees: []store.WorktreeRecord{}}
	return NewRegistry(filepath.Join(dir, "boards"), time.Hour, ""), checkout, snap
}

func checkOpeningWorktree(t *testing.T, snap *store.Snapshot, checkout string) {
	t.Helper()
	if snap.Repo == nil || len(snap.Repo.Worktrees) != 1 {
		t.Errorf("saved repository = %+v, want the linked worktree", snap.Repo)
		return
	}
	w := snap.Repo.Worktrees[0]
	if w.Path != store.Normalized(checkout) || w.Branch == nil || *w.Branch != "topic" {
		t.Errorf("saved worktree = %+v, want %s on topic", w, checkout)
	}
}

func TestLinkedOpeningLeavesARestoreAloneAfterScrubbingAndArchiving(t *testing.T) {
	reg, checkout, snap := linkedOpening(t)
	held := legacyAnchorSnapshot(snap.Root, snap.ID,
		model.Object{ID: "obj_code", Type: model.Code, Props: map[string]any{"path": "../outside.rs", "anchor": "legacy"}},
		model.Object{ID: "obj_ask", Type: model.Question, Props: askProps(map[string]any{"status": "answered", "answer": map[string]any{"option": "a"}})},
	)
	held.Revision, held.Repo = 7, snap.Repo
	if err := reg.Store.Write(held); err != nil {
		t.Fatal(err)
	}
	snap.Revision = 9
	restored, err := snap.Encode()
	if err != nil {
		t.Fatal(err)
	}
	var written *store.Snapshot
	committing(t, nil, func() {
		written, err = reg.Store.Read(snap.ID)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(reg.Store.Path(snap.ID), restored, 0o644); err != nil {
			t.Fatal(err)
		}
	})
	if b, err := opening(reg, checkout); err != nil || b.Revision() != 7 {
		t.Fatalf("opened %v (%v), want revision 7", b, err)
	}
	reg.Flush()
	if written == nil || written.Revision != 7 || len(written.Objects) != 2 {
		t.Fatalf("opening wrote %+v, want both tiles at revision 7", written)
	}
	for _, o := range written.Objects {
		switch o.ID {
		case "obj_code":
			if _, ok := o.Props["anchor"]; ok {
				t.Errorf("opening saved the code anchor: %v", o.Props)
			}
		case "obj_ask":
			if o.Props["archived"] != true {
				t.Errorf("opening didn't archive the due ask: %v", o.Props)
			}
		default:
			t.Errorf("opening saved an unexpected object: %v", o)
		}
	}
	checkOpeningWorktree(t, written, checkout)
	if data, err := os.ReadFile(reg.Store.Path(snap.ID)); err != nil || !bytes.Equal(data, restored) {
		got, _ := reg.Store.Read(snap.ID)
		if err == nil && got != nil {
			t.Fatalf("draining the debounce left revision %d on disk, want the restored revision 9 unchanged", got.Revision)
		}
		t.Fatalf("restored board unreadable after draining the debounce: %v", err)
	}
}

func TestFreshLinkedOpeningWritesThroughCommit(t *testing.T) {
	t.Run("creates its file", func(t *testing.T) {
		reg, checkout, snap := linkedOpening(t)
		if _, err := opening(reg, checkout); err != nil {
			t.Fatal(err)
		}
		saved, err := reg.Store.Read(snap.ID)
		reg.Flush()
		if err != nil || saved == nil {
			t.Fatalf("opening left no board on disk: %v", err)
		}
		checkOpeningWorktree(t, saved, checkout)
	})
	t.Run("refuses a restore", func(t *testing.T) {
		reg, checkout, snap := linkedOpening(t)
		snap.Revision = 9
		restored, err := snap.Encode()
		if err != nil {
			t.Fatal(err)
		}
		committing(t, func() {
			if err := os.MkdirAll(reg.Store.Dir, 0o755); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(reg.Store.Path(snap.ID), restored, 0o644); err != nil {
				t.Fatal(err)
			}
		}, nil)
		b, openErr := opening(reg, checkout)
		reg.Flush()
		if b != nil || openErr == nil || len(reg.Boards()) != 0 {
			t.Errorf("opened=%t, open boards=%d, err=%v; want refusal after the restore", b != nil, len(reg.Boards()), openErr)
		}
		if data, err := os.ReadFile(reg.Store.Path(snap.ID)); err != nil || !bytes.Equal(data, restored) {
			t.Errorf("opening changed the restored board: %s (%v)", data, err)
		}
	})
}

func TestAnOpenBoardSavesANewLinkedCheckout(t *testing.T) {
	reg, checkout, snap := linkedOpening(t)
	b, err := opening(reg, snap.Root)
	if err != nil {
		t.Fatal(err)
	}
	if reopened, err := opening(reg, checkout); err != nil || reopened != b {
		t.Fatalf("opening the linked checkout didn't find the open board: %v", err)
	}
	reg.Flush()
	saved, err := reg.Store.Read(snap.ID)
	if err != nil || saved == nil {
		t.Fatalf("the linked checkout wasn't saved: %v", err)
	}
	checkOpeningWorktree(t, saved, checkout)
}

func TestAClosedFolderBoardIsTakenInAfterAFailedNormalizationReopen(t *testing.T) {
	folder, boards := t.TempDir(), t.TempDir()
	reg := NewRegistry(boards, time.Hour, "")
	id := store.PathID(folder)
	legacy := legacyAnchorSnapshot(store.Standardized(folder), id,
		model.Object{ID: "obj_code", Type: model.Code, Props: map[string]any{"path": "../outside.rs", "anchor": "legacy"}},
	)
	if err := reg.Store.Write(legacy); err != nil {
		t.Fatal(err)
	}
	if _, err := opening(reg, folder); err != nil {
		t.Fatal(err)
	}
	reg.Mu.Lock()
	err := reg.Close(id, nil, nil)
	reg.Mu.Unlock()
	if err != nil {
		t.Fatal(err)
	}
	if err := reg.Store.Write(legacy); err != nil {
		t.Fatal(err)
	}
	committing(t, func() {
		legacy.Revision++
		if err := reg.Store.Write(legacy); err != nil {
			t.Fatal(err)
		}
	}, nil)
	if b, err := opening(reg, folder); b != nil || err == nil || !strings.Contains(err.Error(), "changed since the opening read it") || len(reg.Boards()) != 0 {
		t.Fatalf("folder reopened as %v (%v), want its normalization refused", b, err)
	}
	commit = (*store.Load).Commit
	commonDir := becomeRepository(t, folder)
	b, err := opening(reg, folder)
	if err != nil || b.ID() != store.RepoID(commonDir) {
		t.Fatalf("opened %v (%v), want the repository board", b, err)
	}
	if _, ok := b.Objects()["obj_code"]; !ok || b.Repo == nil || !slices.Equal(b.Repo.Merged, []string{id}) {
		t.Fatalf("the repository board opened with %v, repo %+v, want the closed folder board taken in", b.Objects(), b.Repo)
	}
	if _, err := os.Stat(reg.Store.Path(id)); !os.IsNotExist(err) {
		t.Errorf("the adopted folder board's file stayed in the store: %v", err)
	}
}
