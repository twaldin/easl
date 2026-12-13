package board

import (
	"encoding/json"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

func gitIn(t *testing.T, dir string, args ...string) {
	t.Helper()
	cmd := exec.Command("git", append([]string{"-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"}, args...)...)
	cmd.Dir = dir
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("git %v: %v\n%s", args, err, out)
	}
}

// becomeRepository makes dir a git repository with a commit.
func becomeRepository(t *testing.T, dir string) string {
	t.Helper()
	if err := os.MkdirAll(filepath.Join(dir, "src"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "src", "a.go"), []byte("package a\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	gitIn(t, dir, "init", "-q")
	gitIn(t, dir, "add", ".")
	gitIn(t, dir, "commit", "-q", "-m", "init")
	return store.Containing(dir).CommonDir
}

var folderFrames = map[string]model.Frame{
	"obj_note": {X: 0, Y: 0, W: 200, H: 100},
	"obj_code": {X: 300, Y: 0, W: 400, H: 300},
	"obj_box":  {X: 0, Y: 200, W: 160, H: 100},
}

// writeFolderBoard stores the board of folder dir (outside git): a note, a code tile with a
// relative path, a shape.
func writeFolderBoard(t *testing.T, boards, dir string) string {
	t.Helper()
	at := time.Date(2026, 10, 1, 12, 0, 0, 0, time.UTC)
	object := func(id string, kind model.ObjectType, z float64, props map[string]any) model.Object {
		return model.Object{ID: id, Type: kind, Frame: folderFrames[id], Z: z, Rev: 1, CreatedBy: model.Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at, Props: props}
	}
	format := store.Format
	snap := &store.Snapshot{Format: &format, ID: store.PathID(dir), Root: store.Standardized(dir), Revision: 7, Objects: []model.Object{
		object("obj_note", model.Note, 1, map[string]any{"markdown": "kept"}),
		object("obj_code", model.Code, 2, map[string]any{"path": "src/a.go"}),
		object("obj_box", model.Shape, 3, map[string]any{"shape": "rect"}),
	}}
	data, err := snap.Encode()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(boards, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(boards, snap.ID+".json"), data, 0o644); err != nil {
		t.Fatal(err)
	}
	return snap.ID
}

// ledgerRuns is the runs of the store's migration ledger.
func ledgerRuns(t *testing.T, boards string) []map[string]any {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(boards, store.BackupFolder, store.LedgerFile))
	if err != nil {
		t.Fatalf("no ledger: %v", err)
	}
	var ledger struct {
		Runs []map[string]any `json:"runs"`
	}
	if err := json.Unmarshal(data, &ledger); err != nil {
		t.Fatalf("ledger %s: %v", data, err)
	}
	return ledger.Runs
}

// checkAdopted: the repository board holds the folder board's objects as they were, lists it as
// merged; its file is backed up; the ledger's last run says so.
func checkAdopted(t *testing.T, b *Board, boards, folderID, commonDir string, objectsBefore int) {
	t.Helper()
	if b.ID() != store.RepoID(commonDir) {
		t.Fatalf("opened %s, want the repository's board %s", b.ID(), store.RepoID(commonDir))
	}
	for id, frame := range folderFrames {
		o, ok := b.Objects()[id]
		if !ok {
			t.Fatalf("%s isn't on the repository board: %v", id, b.Objects())
		}
		if o.Frame != frame {
			t.Errorf("%s at %v, want %v", id, o.Frame, frame)
		}
	}
	if path := b.Objects()["obj_code"].Props["path"]; path != "src/a.go" {
		t.Errorf("code path %v, want src/a.go", path)
	}
	if len(b.Objects()) != len(folderFrames) {
		t.Errorf("objects %v: the folder board is the main checkout's, placed as it was", b.Objects())
	}
	if b.Repo == nil || !slices.Equal(b.Repo.Merged, []string{folderID}) {
		t.Errorf("repo %+v, want merged [%s]", b.Repo, folderID)
	}
	if _, err := os.Stat(filepath.Join(boards, folderID+".json")); !os.IsNotExist(err) {
		t.Errorf("the folder board's file is still in the store: %v", err)
	}
	if _, err := os.Stat(filepath.Join(boards, store.BackupFolder, folderID+".json")); err != nil {
		t.Errorf("the folder board's file isn't backed up: %v", err)
	}
	runs := ledgerRuns(t, boards)
	if len(runs) != 1 {
		t.Fatalf("ledger runs %v, want one", runs)
	}
	run := runs[0]
	if _, ok := run["ranAt"].(string); !ok || run["dryRun"] != false || len(run["nonGit"].([]any)) != 0 || len(run["unresolved"].([]any)) != 0 {
		t.Errorf("run %v", run)
	}
	repos := run["repos"].([]any)
	repo := repos[0].(map[string]any)
	if len(repos) != 1 || repo["board"] != b.ID() || repo["commonDir"] != commonDir || repo["objectsBefore"] != float64(objectsBefore) ||
		repo["objectsAfter"] != float64(len(folderFrames)) || len(repo["keyRenames"].([]any)) != 0 {
		t.Errorf("repos %v", repos)
	}
	legacy := repo["legacy"].([]any)
	entry := legacy[0].(map[string]any)
	if len(legacy) != 1 || entry["board"] != folderID || entry["status"] != "merged" || entry["anchor"] != "main" ||
		entry["objectsBefore"] != float64(3) || entry["objectsAfter"] != float64(3) || entry["region"] != nil || entry["worktreeLive"] != true {
		t.Errorf("legacy %v", legacy)
	}
}

func TestAFolderBoardIsTakenInWhenTheFolderBecomesARepository(t *testing.T) {
	dir := t.TempDir()
	boards, folder := filepath.Join(dir, "boards"), filepath.Join(dir, "folder")
	if err := os.MkdirAll(folder, 0o755); err != nil {
		t.Fatal(err)
	}
	folderID := writeFolderBoard(t, boards, folder)
	commonDir := becomeRepository(t, folder)

	reg := NewRegistry(boards, time.Hour, "")
	b, err := reg.Open(folder)
	if err != nil {
		t.Fatal(err)
	}
	checkAdopted(t, b, boards, folderID, commonDir, 0)

	again := NewRegistry(boards, time.Hour, "")
	b, err = again.Open(folder)
	if err != nil {
		t.Fatal(err)
	}
	if len(b.Objects()) != len(folderFrames) || !slices.Equal(b.Repo.Merged, []string{folderID}) {
		t.Errorf("reopened: %v, merged %v", b.Objects(), b.Repo.Merged)
	}
	if runs := ledgerRuns(t, boards); len(runs) != 1 {
		t.Errorf("reopening ran again: %v", runs)
	}
}

func TestAFolderBoardIsTakenIntoTheRepositoryBoardStored(t *testing.T) {
	dir := t.TempDir()
	boards, folder := filepath.Join(dir, "boards"), filepath.Join(dir, "folder")
	if err := os.MkdirAll(folder, 0o755); err != nil {
		t.Fatal(err)
	}
	folderID := writeFolderBoard(t, boards, folder)
	commonDir := becomeRepository(t, folder)
	format := store.Format
	empty := &store.Snapshot{Format: &format, ID: store.RepoID(commonDir), Root: store.Standardized(folder), Revision: 2, Objects: []model.Object{},
		Repo: &store.RepoRecord{CommonDir: commonDir, Worktrees: []store.WorktreeRecord{}}}
	data, err := empty.Encode()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(boards, empty.ID+".json"), data, 0o644); err != nil {
		t.Fatal(err)
	}

	b, err := NewRegistry(boards, time.Hour, "").Open(folder)
	if err != nil {
		t.Fatal(err)
	}
	checkAdopted(t, b, boards, folderID, commonDir, 0)
	if b.Revision() != 8 {
		t.Errorf("revision %d, want the folder board's 7 and one", b.Revision())
	}
}

func TestAFolderBoardOpenInTheRegistryStays(t *testing.T) {
	dir := t.TempDir()
	boards, folder := filepath.Join(dir, "boards"), filepath.Join(dir, "folder")
	if err := os.MkdirAll(folder, 0o755); err != nil {
		t.Fatal(err)
	}
	folderID := writeFolderBoard(t, boards, folder)
	reg := NewRegistry(boards, time.Hour, "")
	before, err := reg.Open(folder)
	if err != nil || before.ID() != folderID {
		t.Fatalf("opened %v (%v), want the folder's board", before, err)
	}
	becomeRepository(t, folder)

	b, err := reg.Open(folder)
	if err != nil {
		t.Fatal(err)
	}
	if b.ID() == folderID || len(b.Objects()) != 0 || (b.Repo != nil && b.Repo.Merged != nil) {
		t.Errorf("the repository board took in the open folder board: %s %v %+v", b.ID(), b.Objects(), b.Repo)
	}
	if _, err := os.Stat(filepath.Join(boards, folderID+".json")); err != nil {
		t.Errorf("the open folder board's file moved: %v", err)
	}
	if _, err := os.Stat(filepath.Join(boards, store.BackupFolder)); !os.IsNotExist(err) {
		t.Errorf("a migration ran: %v", err)
	}
}

func TestAFolderBoardTakenIntoARepositoryBoardWithObjectsIsARegion(t *testing.T) {
	dir := t.TempDir()
	boards, folder := filepath.Join(dir, "boards"), filepath.Join(dir, "folder")
	if err := os.MkdirAll(folder, 0o755); err != nil {
		t.Fatal(err)
	}
	folderID := writeFolderBoard(t, boards, folder)
	commonDir := becomeRepository(t, folder)
	format := store.Format
	at := time.Date(2026, 10, 2, 12, 0, 0, 0, time.UTC)
	existing := &store.Snapshot{Format: &format, ID: store.RepoID(commonDir), Root: store.Standardized(folder), Revision: 2,
		Objects: []model.Object{{ID: "obj_there", Type: model.Shape, Frame: model.Frame{X: 0, Y: 0, W: 100, H: 100}, Z: 5, Rev: 1,
			CreatedBy: model.Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at, Props: map[string]any{"shape": "rect"}}},
		Repo: &store.RepoRecord{CommonDir: commonDir, Worktrees: []store.WorktreeRecord{}}}
	data, err := existing.Encode()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(boards, existing.ID+".json"), data, 0o644); err != nil {
		t.Fatal(err)
	}

	b, err := NewRegistry(boards, time.Hour, "").Open(folder)
	if err != nil {
		t.Fatal(err)
	}
	// Right of what is there by the gap, top-aligned, inside a region titled with the worktree.
	dx, dy := 100+200+24.0, 24+32.0
	for id, frame := range folderFrames {
		o := b.Objects()[id]
		if want := (model.Frame{X: frame.X + dx, Y: frame.Y + dy, W: frame.W, H: frame.H}); o.Frame != want {
			t.Errorf("%s at %v, want %v", id, o.Frame, want)
		}
		if o.Z <= 5 {
			t.Errorf("%s at z %v, not above what was there", id, o.Z)
		}
	}
	if path := b.Objects()["obj_code"].Props["path"]; path != "src/a.go" {
		t.Errorf("code path %v", path)
	}
	var region model.Object
	for _, o := range b.Objects() {
		if o.Type == model.Group {
			region = o
		}
	}
	if region.Props["key"] != "worktree:folder" || region.Props["title"] != "folder" || len(region.Props["members"].([]any)) != 3 {
		t.Fatalf("region %+v", region)
	}
	if b.Repo == nil || !slices.Equal(b.Repo.Merged, []string{folderID}) || len(b.Repo.Worktrees) != 1 || b.Repo.Worktrees[0].Region != region.ID {
		t.Errorf("repo %+v", b.Repo)
	}
	entry := ledgerRuns(t, boards)[0]["repos"].([]any)[0].(map[string]any)["legacy"].([]any)[0].(map[string]any)
	if entry["status"] != "merged" || entry["anchor"] != "main" || entry["region"] != region.ID || entry["objectsAfter"] != float64(4) ||
		!slices.Equal(entry["offset"].([]any), []any{dx, dy}) {
		t.Errorf("ledger entry %v", entry)
	}
}

func TestAStoreTheAppHasntMigratedKeepsItsFolderBoards(t *testing.T) {
	dir := t.TempDir()
	boards, folder := filepath.Join(dir, "boards"), filepath.Join(dir, "folder")
	if err := os.MkdirAll(folder, 0o755); err != nil {
		t.Fatal(err)
	}
	folderID := writeFolderBoard(t, boards, folder)
	commonDir := becomeRepository(t, folder)
	// A legacy per-branch board, as the app kept them before boards were per repository.
	legacyID := store.HashedID(commonDir + "\nmain")
	legacy := fmt.Sprintf(`{"format":2,"id":%q,"root":%q,"revision":1,"objects":[]}`, legacyID, store.Standardized(folder))
	if err := os.WriteFile(filepath.Join(boards, legacyID+".json"), []byte(legacy), 0o644); err != nil {
		t.Fatal(err)
	}

	b, err := NewRegistry(boards, time.Hour, "").Open(folder)
	if err != nil {
		t.Fatal(err)
	}
	if len(b.Objects()) != 0 || b.Repo.Merged != nil {
		t.Errorf("took in a board of a store the app hasn't migrated: %v %+v", b.Objects(), b.Repo)
	}
	if _, err := os.Stat(filepath.Join(boards, folderID+".json")); err != nil {
		t.Errorf("the folder board's file moved: %v", err)
	}
	if _, err := os.Stat(filepath.Join(boards, store.BackupFolder)); !os.IsNotExist(err) {
		t.Errorf("a ledger was written: %v", err)
	}

	// Once the app's migration has run (its ledger is there), the folder board is taken in.
	if err := os.MkdirAll(filepath.Join(boards, store.BackupFolder), 0o755); err != nil {
		t.Fatal(err)
	}
	ran := `{"runs":[{"dryRun":false,"nonGit":[],"ranAt":"2026-10-01T12:00:00Z","repos":[],"unresolved":[]}]}`
	if err := os.WriteFile(filepath.Join(boards, store.BackupFolder, store.LedgerFile), []byte(ran), 0o644); err != nil {
		t.Fatal(err)
	}
	b, err = NewRegistry(boards, time.Hour, "").Open(folder)
	if err != nil {
		t.Fatal(err)
	}
	if len(b.Objects()) != len(folderFrames) || !slices.Equal(b.Repo.Merged, []string{folderID}) {
		t.Errorf("after the app's migration: %v %+v", b.Objects(), b.Repo)
	}
	if runs := ledgerRuns(t, boards); len(runs) != 2 {
		t.Errorf("ledger runs %v, want the app's and easld's", runs)
	}
}

// The review of the answer path stored a repository's board and the board of a folder that became
// part of it, each within a 1,142-byte line, that merged into a 2,277-byte board: board.open
// refused the repository's board with too_large, "nothing was changed", but the merge had already
// written it, its file grown from 1,039 to 2,309 bytes, moved the folder board's file to the
// backups and appended to the migration ledger. A repository's board is measured with the folder
// boards it takes in before anything is written: refused, its file, the folder board's and the
// ledger are left as they are, and once the line has room it opens with them taken in.
func TestARefusedRepositoryBoardLeavesTheFolderBoardsItWouldTakeInAsTheyAre(t *testing.T) {
	dir := t.TempDir()
	boards, folder := filepath.Join(dir, "boards"), filepath.Join(dir, "folder")
	if err := os.MkdirAll(folder, 0o755); err != nil {
		t.Fatal(err)
	}
	folderID := writeFolderBoard(t, boards, folder)
	commonDir := becomeRepository(t, folder)
	format := store.Format
	at := time.Date(2026, 10, 2, 12, 0, 0, 0, time.UTC)
	existing := &store.Snapshot{Format: &format, ID: store.RepoID(commonDir), Root: store.Standardized(folder), Revision: 2,
		Objects: []model.Object{{ID: "obj_there", Type: model.Note, Frame: model.Frame{W: 200, H: 126}, Z: 5, Rev: 1,
			CreatedBy: model.Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at, Props: map[string]any{"markdown": strings.Repeat("there ", 60)}}},
		Repo: &store.RepoRecord{CommonDir: commonDir, Worktrees: []store.WorktreeRecord{}}}
	data, err := existing.Encode()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(boards, existing.ID+".json"), data, 0o644); err != nil {
		t.Fatal(err)
	}
	ledger := filepath.Join(boards, store.BackupFolder, store.LedgerFile)
	if err := os.MkdirAll(filepath.Dir(ledger), 0o755); err != nil {
		t.Fatal(err)
	}
	ran := `{"runs":[{"dryRun":false,"nonGit":[],"ranAt":"2026-09-01T12:00:00Z","repos":[],"unresolved":[]}]}`
	if err := os.WriteFile(ledger, []byte(ran), 0o644); err != nil {
		t.Fatal(err)
	}
	files := []string{filepath.Join(boards, existing.ID+".json"), filepath.Join(boards, folderID+".json"), ledger}
	held := map[string]string{}
	for _, file := range files {
		data, err := os.ReadFile(file)
		if err != nil {
			t.Fatal(err)
		}
		held[file] = string(data)
	}
	reg := NewRegistry(boards, time.Hour, "")
	// The line each board opens within on its own.
	limit := 0
	for _, id := range []string{existing.ID, folderID} {
		snap, err := reg.Store.Read(id)
		if err != nil {
			t.Fatal(err)
		}
		alone := fromSnapshot(snap)
		alone.opening = strings.Repeat("O", 26)
		line, _ := boardGetLine(t, alone)
		limit = max(limit, line)
	}

	reg.Mu.Lock()
	defer reg.Mu.Unlock()
	reg.MaxLine = limit
	_, err = reg.Open(folder)
	requireTooLarge(t, err, "the repository's board with the folder board it takes in")
	for _, file := range files {
		if data, err := os.ReadFile(file); err != nil || string(data) != held[file] {
			t.Fatalf("the refused opening changed %s: %v", file, err)
		}
	}
	if entries, err := os.ReadDir(filepath.Dir(ledger)); err != nil || len(entries) != 1 {
		t.Fatalf("the refused opening backed up %v (%v)", entries, err)
	}
	if _, open := reg.Board(existing.ID); open {
		t.Fatal("the refused opening left the board open")
	}

	reg.MaxLine = 0
	b, err := reg.Open(folder)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reg.Close(b.ID(), nil, nil) }()
	if line, _ := boardGetLine(t, b); line <= limit {
		t.Fatalf("the boards opened together at a %d-byte board.get, within the %d-byte line", line, limit)
	}
	if _, there := b.Objects()["obj_there"]; !there || !slices.Equal(b.Repo.Merged, []string{folderID}) {
		t.Fatalf("opened with room: %v %+v", b.Objects(), b.Repo)
	}
	for id := range folderFrames {
		if _, ok := b.Objects()[id]; !ok {
			t.Fatalf("%s wasn't taken in once the line had room", id)
		}
	}
	if _, err := os.Stat(filepath.Join(boards, store.BackupFolder, folderID+".json")); err != nil {
		t.Errorf("the folder board's file isn't backed up: %v", err)
	}
	if runs := ledgerRuns(t, boards); len(runs) != 2 {
		t.Errorf("ledger runs %v, want the earlier and this one", runs)
	}
}

// The review of the answer path stored a folder board in the first format, whose note's object.get
// was 4,450 bytes as its file held it, and opened its repository's board at a 4,450-byte line: the
// merge saved the board in the current format, so it opened as one whose objects easld needn't
// measure, and the note, its frame migrated, read 4,464 bytes. A repository's board that takes in
// folder boards is measured as a board easld rewrote as it loaded it, each object.get too.
func TestARepositoryBoardTakingInAFirstFormatFolderBoardMeasuresItsObjects(t *testing.T) {
	dir := t.TempDir()
	boards, folder := filepath.Join(dir, "boards"), filepath.Join(dir, "folder")
	if err := os.MkdirAll(boards, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(folder, 0o755); err != nil {
		t.Fatal(err)
	}
	at := time.Date(2026, 10, 1, 12, 0, 0, 0, time.UTC)
	note := model.Object{ID: "obj_long", Type: model.Note, Frame: model.Frame{W: 400, H: 74}, Z: 1, Rev: 1, CreatedBy: model.Actor{Kind: "user"},
		CreatedAt: at, UpdatedAt: at, Props: map[string]any{"markdown": strings.Repeat("a long note. ", 300)}}
	first, current := 1, store.Format
	snap := &store.Snapshot{Format: &first, ID: store.PathID(folder), Root: store.Standardized(folder), Revision: 3, Objects: []model.Object{note}}
	data, err := snap.Encode()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(boards, snap.ID+".json"), data, 0o644); err != nil {
		t.Fatal(err)
	}
	becomeRepository(t, folder)
	// The note's object.get as the folder board's file holds it.
	held := fromSnapshot(&store.Snapshot{Format: &current, ID: snap.ID, Root: snap.Root, Objects: []model.Object{note}})
	_, limit := held.objectGetExact(note, held.objectGetLen(note))

	reg := NewRegistry(boards, time.Hour, "")
	reg.Mu.Lock()
	defer reg.Mu.Unlock()
	reg.MaxLine = limit
	_, err = reg.Open(folder)
	requireTooLarge(t, err, "the repository's board with the first-format note it takes in")
	if !strings.Contains(err.Error(), "object.get of obj_long") {
		t.Fatalf("refused for %v, not the note's object.get", err)
	}

	reg.MaxLine = 0
	b, err := reg.Open(folder)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reg.Close(b.ID(), nil, nil) }()
	if line, _ := boardGetLine(t, b); line > limit {
		t.Fatalf("board.get, a %d-byte line, is past the %d-byte line too", line, limit)
	}
	o := b.Objects()[note.ID]
	if _, now := b.objectGetExact(o, b.objectGetLen(o)); o.Frame.H != 74+TileTitleHeight || now <= limit {
		t.Fatalf("the note opened %v high, its object.get %d bytes against the %d it was held at", o.Frame.H, now, limit)
	}
}

// storeFiles is every file under boards, by path, with its contents.
func storeFiles(t *testing.T, boards string) map[string]string {
	t.Helper()
	files := map[string]string{}
	err := filepath.WalkDir(boards, func(path string, d fs.DirEntry, err error) error {
		if err != nil || d.IsDir() {
			return err
		}
		data, err := os.ReadFile(path)
		files[path] = string(data)
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	return files
}

// The review of the folder boards a repository's board takes in stored the repository's board
// with a note at z 1.7e308 and a folder board with one at -1.7e308: stacked above the other, the
// folder board's note went past the largest double, so the merged board couldn't be saved, and
// board.open opened the repository's board without it and counted it loaded: the folder board,
// its z fixed, was never taken in. A merge easld can't save fails the opening, every file left as
// it is, and the same registry takes the folder board in once it can be saved.
func TestARepositoryBoardThatCantBeSavedWithTheFolderBoardsItTakesInIsntOpened(t *testing.T) {
	dir := t.TempDir()
	boards, folder := filepath.Join(dir, "boards"), filepath.Join(dir, "folder")
	if err := os.MkdirAll(boards, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(folder, 0o755); err != nil {
		t.Fatal(err)
	}
	at := time.Date(2026, 10, 1, 12, 0, 0, 0, time.UTC)
	format := store.Format
	save := func(snap *store.Snapshot) {
		data, err := snap.Encode()
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(boards, snap.ID+".json"), data, 0o644); err != nil {
			t.Fatal(err)
		}
	}
	snapshot := func(id, root string, z float64, repo *store.RepoRecord) *store.Snapshot {
		note := model.Object{ID: "obj_" + id, Type: model.Note, Frame: model.Frame{W: 200, H: 100}, Z: z, Rev: 1,
			CreatedBy: model.Actor{Kind: "user"}, CreatedAt: at, UpdatedAt: at, Props: map[string]any{"markdown": id}}
		return &store.Snapshot{Format: &format, ID: id, Root: root, Revision: 3, Objects: []model.Object{note}, Repo: repo}
	}
	folderID := store.PathID(folder)
	save(snapshot(folderID, store.Standardized(folder), -1.7e308, nil))
	commonDir := becomeRepository(t, folder)
	repoID := store.RepoID(commonDir)
	save(snapshot(repoID, store.Standardized(folder), 1.7e308, &store.RepoRecord{CommonDir: commonDir, Worktrees: []store.WorktreeRecord{}}))
	held := storeFiles(t, boards)

	reg := NewRegistry(boards, time.Hour, "")
	reg.Mu.Lock()
	defer reg.Mu.Unlock()
	if b, err := reg.Open(folder); err == nil {
		t.Fatalf("opened %s with %v, not the folder board it takes in", b.ID(), b.Objects())
	}
	if now := storeFiles(t, boards); !reflect.DeepEqual(now, held) {
		t.Fatalf("the failed opening changed the store:\n%v\nwas\n%v", now, held)
	}
	if _, open := reg.Board(repoID); open {
		t.Fatal("the failed opening left the board open")
	}

	save(snapshot(folderID, store.Standardized(folder), 1, nil))
	b, err := reg.Open(folder)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reg.Close(b.ID(), nil, nil) }()
	if _, ok := b.Objects()["obj_"+folderID]; !ok || !slices.Equal(b.Repo.Merged, []string{folderID}) {
		t.Fatalf("the folder board wasn't taken in once it could be saved: %v %+v", b.Objects(), b.Repo)
	}
	if _, err := os.Stat(filepath.Join(boards, store.BackupFolder, folderID+".json")); err != nil {
		t.Errorf("the folder board's file isn't backed up: %v", err)
	}
	if runs := ledgerRuns(t, boards); len(runs) != 1 {
		t.Errorf("ledger runs %v, want one", runs)
	}
}

// earlierLedger is a ledger with a run of the app's that left a board unresolved.
const earlierLedger = `{"runs":[{"dryRun":false,"nonGit":[],"ranAt":"2026-09-01T12:00:00Z","repos":[],` +
	`"unresolved":[{"board":"brd_gone","objects":2,"root":"/gone"}]}]}`

// openBlocked stores a folder board, makes its folder a repository, writes earlierLedger and
// prepares the store further (when prepare isn't nil); with block applied, opening the folder must
// fail and leave every file as it was; with mend applied, the same registry must take the folder
// board in, earlierLedger's run kept.
func openBlocked(t *testing.T, prepare func(boards, folder, commonDir string), block, mend func(boards string)) {
	t.Helper()
	if os.Geteuid() == 0 {
		t.Skip("file modes don't stop root")
	}
	dir := t.TempDir()
	boards, folder := filepath.Join(dir, "boards"), filepath.Join(dir, "folder")
	if err := os.MkdirAll(folder, 0o755); err != nil {
		t.Fatal(err)
	}
	folderID := writeFolderBoard(t, boards, folder)
	commonDir := becomeRepository(t, folder)
	if err := os.MkdirAll(filepath.Join(boards, store.BackupFolder), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(boards, store.BackupFolder, store.LedgerFile), []byte(earlierLedger), 0o644); err != nil {
		t.Fatal(err)
	}
	if prepare != nil {
		prepare(boards, folder, commonDir)
	}
	held := storeFiles(t, boards)
	block(boards)
	t.Cleanup(func() { mend(boards) })

	reg := NewRegistry(boards, time.Hour, "")
	if b, err := reg.Open(folder); err == nil {
		t.Fatalf("opened %s with %v", b.ID(), b.Objects())
	}
	if _, open := reg.Board(store.RepoID(commonDir)); open {
		t.Fatal("the failed opening left the board open")
	}
	mend(boards)
	if now := storeFiles(t, boards); !reflect.DeepEqual(now, held) {
		t.Fatalf("the failed opening changed the store:\n%v\nwas\n%v", now, held)
	}

	b, err := reg.Open(folder)
	if err != nil {
		t.Fatal(err)
	}
	if len(b.Objects()) != len(folderFrames) || !slices.Equal(b.Repo.Merged, []string{folderID}) {
		t.Fatalf("the folder board wasn't taken in once the store could take it: %v %+v", b.Objects(), b.Repo)
	}
	if _, err := os.Stat(filepath.Join(boards, folderID+".json")); !os.IsNotExist(err) {
		t.Errorf("the folder board's file is still in the store: %v", err)
	}
	if _, err := os.Stat(filepath.Join(boards, store.BackupFolder, folderID+".json")); err != nil {
		t.Errorf("the folder board's file isn't backed up: %v", err)
	}
	var earlier struct {
		Runs []map[string]any `json:"runs"`
	}
	if err := json.Unmarshal([]byte(earlierLedger), &earlier); err != nil {
		t.Fatal(err)
	}
	runs := ledgerRuns(t, boards)
	if len(runs) != 2 || !reflect.DeepEqual(runs[0], earlier.Runs[0]) || !reflect.DeepEqual(runs[1]["unresolved"], earlier.Runs[0]["unresolved"]) {
		t.Fatalf("ledger runs %v, want the earlier run kept and its unresolved board carried over", runs)
	}
}

// The review of the folder boards a repository's board takes in left the migration ledger, with an
// earlier run and a board it left unresolved, where easld couldn't read it (mode 000): board.open
// took the folder board in and wrote the ledger anew with its own run alone, the earlier run and
// the unresolved board gone. A ledger easld can't read fails the opening, nothing written or
// moved, and once it can be read the same registry takes the folder board in, the ledger kept.
func TestALedgerEasldCantReadFailsTheOpeningAndKeepsItsRuns(t *testing.T) {
	chmod := func(mode os.FileMode) func(string) {
		return func(boards string) {
			if err := os.Chmod(filepath.Join(boards, store.BackupFolder, store.LedgerFile), mode); err != nil {
				t.Fatal(err)
			}
		}
	}
	openBlocked(t, nil, chmod(0o000), chmod(0o644))
}

// The review of the folder boards a repository's board takes in made the backup folder read-only
// (mode 0500): board.open opened the repository's board with the folder board in it, though its
// file couldn't move nor the ledger be written. A backup folder easld can't write fails the
// opening before anything is written, and once it can the same registry takes the folder board
// in, its file backed up and the ledger's earlier run kept.
func TestABackupFolderEasldCantWriteFailsTheOpening(t *testing.T) {
	chmod := func(mode os.FileMode) func(string) {
		return func(boards string) {
			if err := os.Chmod(filepath.Join(boards, store.BackupFolder), mode); err != nil {
				t.Fatal(err)
			}
		}
	}
	openBlocked(t, nil, chmod(0o500), chmod(0o755))
}

// The review of the folder boards a repository's board takes in kept a legacy per-branch board,
// and the ledger in a backup folder easld couldn't search (mode 0400): easld took the ledger for
// missing, so the store for one the app hadn't migrated, and opened the repository's board
// without the folder board, counted as loaded, so that even once the folder could be searched,
// closing and opening the board again didn't take it in. A ledger easld can't look for fails the
// opening, and once it can the same registry takes the folder board in.
func TestALedgerEasldCantLookForFailsTheOpening(t *testing.T) {
	legacy := func(boards, folder, commonDir string) {
		id := store.HashedID(commonDir + "\nmain")
		board := fmt.Sprintf(`{"format":2,"id":%q,"root":%q,"revision":1,"objects":[]}`, id, store.Standardized(folder))
		if err := os.WriteFile(filepath.Join(boards, id+".json"), []byte(board), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	chmod := func(mode os.FileMode) func(string) {
		return func(boards string) {
			if err := os.Chmod(filepath.Join(boards, store.BackupFolder), mode); err != nil {
				t.Fatal(err)
			}
		}
	}
	openBlocked(t, legacy, chmod(0o400), chmod(0o755))
}

// A folder board easld can't read (mode 000) may be one the repository's board takes in, or a
// legacy board that leaves the store to the app: the opening fails, rather than opening the board
// without it, counted as loaded, and once easld can read it the same registry takes it in.
func TestAFolderBoardEasldCantReadFailsTheOpening(t *testing.T) {
	chmod := func(mode os.FileMode) func(string) {
		return func(boards string) {
			files, err := filepath.Glob(filepath.Join(boards, "*.json"))
			if err != nil {
				t.Fatal(err)
			}
			for _, file := range files {
				if err := os.Chmod(file, mode); err != nil {
					t.Fatal(err)
				}
			}
		}
	}
	openBlocked(t, nil, chmod(0o000), chmod(0o644))
}

// The review of the folder boards a repository's board takes in held the folder boards of two
// repositories in a store easld couldn't list (mode 0300): the first repository's board opened
// without its folder board, and the store, read as holding none, stayed so for the second's first
// opening, even once it could be listed. A store easld can't list fails the opening and is listed
// again by the next: each repository's board then takes its folder board in.
func TestABoardStoreEasldCantListFailsTheOpeningAndIsListedAgain(t *testing.T) {
	if os.Geteuid() == 0 {
		t.Skip("file modes don't stop root")
	}
	dir := t.TempDir()
	boards := filepath.Join(dir, "boards")
	folders := []string{filepath.Join(dir, "first"), filepath.Join(dir, "second")}
	for _, folder := range folders {
		if err := os.MkdirAll(folder, 0o755); err != nil {
			t.Fatal(err)
		}
		writeFolderBoard(t, boards, folder)
		becomeRepository(t, folder)
	}
	held := storeFiles(t, boards)
	if err := os.Chmod(boards, 0o300); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.Chmod(boards, 0o755) })

	reg := NewRegistry(boards, time.Hour, "")
	if b, err := reg.Open(folders[0]); err == nil {
		t.Fatalf("opened %s with %v", b.ID(), b.Objects())
	}
	if err := os.Chmod(boards, 0o755); err != nil {
		t.Fatal(err)
	}
	if now := storeFiles(t, boards); !reflect.DeepEqual(now, held) {
		t.Fatalf("the failed opening changed the store:\n%v\nwas\n%v", now, held)
	}
	for _, folder := range []string{folders[1], folders[0]} {
		b, err := reg.Open(folder)
		if err != nil {
			t.Fatal(err)
		}
		folderID := store.PathID(folder)
		if len(b.Objects()) != len(folderFrames) || !slices.Equal(b.Repo.Merged, []string{folderID}) {
			t.Errorf("%s's board didn't take its folder board in: %v %+v", folder, b.Objects(), b.Repo)
		}
		if _, err := os.Stat(filepath.Join(boards, store.BackupFolder, folderID+".json")); err != nil {
			t.Errorf("%s's folder board isn't backed up: %v", folder, err)
		}
	}
}
