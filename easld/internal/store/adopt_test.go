package store

import (
	"bytes"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"maps"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"
	"unicode/utf16"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

var adoptedAt = time.Date(2026, 10, 1, 12, 0, 0, 0, time.UTC)

// repository is dir made a git repository with a commit, its subdirectory `sub` holding a.go;
// its common git directory.
func repository(t *testing.T, dir string) string {
	t.Helper()
	if err := os.MkdirAll(filepath.Join(dir, "sub"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "sub", "a.go"), []byte("package a\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	for _, args := range [][]string{{"init", "-q"}, {"add", "."}, {"commit", "-q", "-m", "init"}} {
		cmd := exec.Command("git", append([]string{"-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"}, args...)...)
		cmd.Dir = dir
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
	}
	return Containing(dir).CommonDir
}

func adoptedObject(id string, kind model.ObjectType, x float64, props map[string]any) model.Object {
	return model.Object{ID: id, Type: kind, Frame: model.Frame{X: x, Y: 0, W: 200, H: 100}, Z: 1, Rev: 1, CreatedBy: model.Actor{Kind: "user"},
		CreatedAt: adoptedAt, UpdatedAt: adoptedAt, Props: props}
}

// stored writes snap into the store at dir.
func stored(t *testing.T, dir string, snap *Snapshot) {
	t.Helper()
	format := Format
	snap.Format = &format
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, snap.ID+".json"), encoded(t, snap), 0o644); err != nil {
		t.Fatal(err)
	}
}

func readStored(t *testing.T, s *Store, id string) *Snapshot {
	t.Helper()
	snap, err := s.Read(id)
	if err != nil || snap == nil {
		t.Fatalf("board %s: %v (%v)", id, snap, err)
	}
	return snap
}

// opened loads board id of the repository at commonDir from s at adoptedAt, as a board that opens
// loads: its load committed.
func opened(t *testing.T, s *Store, id, commonDir string) {
	t.Helper()
	l, err := s.Loading(id, commonDir, adoptedAt)
	if err != nil {
		t.Fatal(err)
	}
	if err := l.Commit(); err != nil {
		t.Fatal(err)
	}
}

func codeMention(id, path string) model.Mention {
	return model.Mention{ID: id, Target: map[string]any{"kind": "code", "object": "obj_code", "path": path,
		"lines": map[string]any{"start": float64(1), "end": float64(1)}}, Label: "a.go", StagedAt: adoptedAt}
}

// A subfolder's board taken into its repository's: the terminals' unacknowledged messages come
// along after the repository board's own (their mentions re-rooted as the tray's are), and so do
// renamed terminals' old names, the repository board's kept where both have one. Its notes and
// HTML tiles without a root keep resolving against the subfolder, and its diagrams' files (the
// symbol's, the aim's, every node's, and the paths in node ids, wherever an id is: expanded
// nodes, the root, edges, an arrow's bound end) are written as the repository board's diagram
// builds write them: relative to the repository, whether the old board had them relative or
// absolute, when they lie in it.
func TestASubfoldersBoardKeepsItsMessagesAliasesNoteRootsAndDiagramPaths(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := repository(t, repo)
	sub := filepath.Join(repo, "sub")
	inside := filepath.Join(sub, "b.go")
	ours := Message{ID: "msg_ours", Text: "first", When: "next-turn", Mentions: []model.Mention{}, QueuedAt: adoptedAt}
	theirs := Message{ID: "msg_theirs", Text: "second", From: "obj_term", When: "now", Mentions: []model.Mention{codeMention("men_1", "a.go")}, QueuedAt: adoptedAt}
	stored(t, boards, &Snapshot{ID: RepoID(commonDir), Root: Standardized(repo), Revision: 3,
		Objects: []model.Object{adoptedObject("obj_there", model.Terminal, 0, map[string]any{})},
		Aliases: map[string]string{"old": "obj_there", "kept": "obj_there"}, Messages: map[string][]Message{"obj_term": {ours}},
		RelaunchedAgents: []string{"obj_there"},
		Repo:             &RepoRecord{CommonDir: commonDir, Worktrees: []WorktreeRecord{}}})
	stored(t, boards, &Snapshot{ID: PathID(sub), Root: Standardized(sub), Revision: 2, Objects: []model.Object{
		adoptedObject("obj_term", model.Terminal, 0, map[string]any{}),
		adoptedObject("obj_note", model.Note, 300, map[string]any{"markdown": "![x](x.png)"}),
		adoptedObject("obj_html", model.HTML, 600, map[string]any{"html": "<a href=b.html>b</a>"}),
		adoptedObject("obj_diagram", model.Diagram, 900, map[string]any{"path": "a.go", "expanded": []any{"a.go#main", "plain", inside + "#helper"}, "graph": map[string]any{
			"aim": map[string]any{"kind": "calls", "path": "a.go", "direction": "both"}, "root": "a.go#main",
			"nodes": []any{map[string]any{"id": "a.go#main", "path": "a.go", "kept": true}, map[string]any{"id": "/elsewhere/b.go#g#h", "path": "/elsewhere/b.go"},
				map[string]any{"id": inside + "#helper", "path": inside}},
			"edges": []any{map[string]any{"from": "a.go#main", "to": "/elsewhere/b.go#g#h"}, map[string]any{"from": "a.go#main", "to": inside + "#helper"}}}}),
		adoptedObject("obj_arrow", model.Arrow, 0, map[string]any{"from": map[string]any{"object": "obj_diagram", "node": "a.go#main"},
			"to": map[string]any{"object": "obj_diagram", "node": inside + "#helper"}}),
	}, Aliases: map[string]string{"old": "obj_term", "worker": "obj_term"}, Messages: map[string][]Message{"obj_term": {theirs}},
		RelaunchedAgents: []string{"obj_term", "obj_term"}})

	s := New(boards, time.Hour, nil)
	opened(t, s, RepoID(commonDir), commonDir)
	got := readStored(t, s, RepoID(commonDir))
	if !slices.Equal(got.RelaunchedAgents, []string{"obj_term", "obj_there"}) {
		t.Fatalf("adoption lost the pending relaunch union: %v", got.RelaunchedAgents)
	}
	if want := map[string]string{"old": "obj_there", "kept": "obj_there", "worker": "obj_term"}; !reflect.DeepEqual(got.Aliases, want) {
		t.Errorf("aliases %v, want %v", got.Aliases, want)
	}
	moved := theirs
	moved.Mentions = []model.Mention{codeMention("men_1", "sub/a.go")}
	if want := map[string][]Message{"obj_term": {ours, moved}}; !reflect.DeepEqual(got.Messages, want) {
		t.Errorf("messages %+v, want %+v", got.Messages, want)
	}
	objects := map[string]model.Object{}
	for _, o := range got.Objects {
		objects[o.ID] = o
	}
	for _, id := range []string{"obj_note", "obj_html"} {
		if root := objects[id].Props["root"]; root != "sub" {
			t.Errorf("%s root %v, want sub", id, root)
		}
	}
	diagram := objects["obj_diagram"].Props
	want := map[string]any{"path": "sub/a.go", "expanded": []any{"sub/a.go#main", "plain", "sub/b.go#helper"}, "graph": map[string]any{
		"aim": map[string]any{"kind": "calls", "path": "sub/a.go", "direction": "both"}, "root": "sub/a.go#main",
		"nodes": []any{map[string]any{"id": "sub/a.go#main", "path": "sub/a.go", "kept": true}, map[string]any{"id": "/elsewhere/b.go#g#h", "path": "/elsewhere/b.go"},
			map[string]any{"id": "sub/b.go#helper", "path": "sub/b.go"}},
		"edges": []any{map[string]any{"from": "sub/a.go#main", "to": "/elsewhere/b.go#g#h"}, map[string]any{"from": "sub/a.go#main", "to": "sub/b.go#helper"}}}}
	if !reflect.DeepEqual(diagram, want) {
		t.Errorf("diagram %v\nwant %v", diagram, want)
	}
	if arrow := objects["obj_arrow"].Props; arrow["from"].(map[string]any)["node"] != "sub/a.go#main" ||
		!reflect.DeepEqual(arrow["to"], map[string]any{"object": "obj_diagram", "node": "sub/b.go#helper"}) {
		t.Errorf("arrow %v", arrow)
	}
}

// A board of the repository's top level, adopted, leaves its notes without a root: the board's
// root is theirs still.
func TestTheTopLevelsBoardsNotesKeepNoRoot(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := repository(t, repo)
	stored(t, boards, &Snapshot{ID: PathID(repo), Root: Standardized(repo), Revision: 1, Objects: []model.Object{
		adoptedObject("obj_note", model.Note, 0, map[string]any{"markdown": "x"}),
	}})
	s := New(boards, time.Hour, nil)
	opened(t, s, RepoID(commonDir), commonDir)
	got := readStored(t, s, RepoID(commonDir))
	if len(got.Objects) != 1 || got.Objects[0].Props["root"] != nil {
		t.Errorf("objects %+v", got.Objects)
	}
}

func TestAdoptedVideoReadsOriginalFileURIAndRelativeSource(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := repository(t, repo)
	sub := filepath.Join(repo, "sub")
	box := func(kind string, body []byte) []byte {
		value := make([]byte, len(body)+8)
		binary.BigEndian.PutUint32(value, uint32(len(value)))
		copy(value[4:], kind)
		copy(value[8:], body)
		return value
	}
	movie := func(width, height uint32) []byte {
		header := make([]byte, 84)
		binary.BigEndian.PutUint32(header[40:], 1<<16)
		binary.BigEndian.PutUint32(header[56:], 1<<16)
		binary.BigEndian.PutUint32(header[72:], 1<<30)
		binary.BigEndian.PutUint32(header[76:], width<<16)
		binary.BigEndian.PutUint32(header[80:], height<<16)
		handler := make([]byte, 12)
		copy(handler[8:], "vide")
		return box("moov", box("trak", append(box("tkhd", header), box("mdia", box("hdlr", handler))...)))
	}
	write := func(path string, data []byte) {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, data, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	uri := (&url.URL{Scheme: "file", Path: filepath.Join(sub, "clip space.mp4")}).String()
	clip := "FILE:" + uri[5:]
	write(filepath.Join(sub, "clip space.mp4"), movie(640, 360))
	write(filepath.Join(sub, clip), movie(90, 160))
	write(filepath.Join(sub, "relative.mp4"), movie(800, 600))
	write(filepath.Join(sub, "~", "clip.mp4"), movie(90, 160))
	stored(t, boards, &Snapshot{ID: PathID(sub), Root: Standardized(sub), Revision: 1, Objects: []model.Object{
		adoptedObject("obj_uri", model.Video, 0, map[string]any{"path": clip}),
		adoptedObject("obj_relative", model.Video, 300, map[string]any{"path": "relative.mp4"}),
		adoptedObject("obj_refused", model.Video, 600, map[string]any{"path": "~/clip.mp4"}),
	}})
	s := New(boards, time.Hour, nil)
	opened(t, s, RepoID(commonDir), commonDir)
	got := readStored(t, s, RepoID(commonDir))
	if len(got.Objects) != 3 {
		t.Fatalf("adopted objects: %+v", got.Objects)
	}
	for _, object := range got.Objects {
		w, h, err := measure.VideoNaturalSize(object.Props["path"].(string), got.Root)
		if object.ID == "obj_refused" {
			if err == nil {
				t.Fatalf("adoption made a refused source readable: %v x %v", w, h)
			}
			continue
		}
		wantW, wantH := 640.0, 360.0
		if object.ID == "obj_relative" {
			wantW, wantH = 800, 600
		}
		if err != nil || w != wantW || h != wantH {
			t.Fatalf("%s reads %v x %v, %v; want %v x %v", object.ID, w, h, err, wantW, wantH)
		}
	}
}

// conflicting is repo made a repository whose stored board already holds the objects of repo's
// stored folder board (so the folder board conflicts); repo's common git directory.
func conflicting(t *testing.T, repo, boards string) string {
	t.Helper()
	commonDir := repository(t, repo)
	same := []model.Object{adoptedObject("obj_same", model.Note, 0, map[string]any{})}
	stored(t, boards, &Snapshot{ID: RepoID(commonDir), Root: Standardized(repo), Revision: 1, Objects: same,
		Repo: &RepoRecord{CommonDir: commonDir, Worktrees: []WorktreeRecord{}}})
	stored(t, boards, &Snapshot{ID: PathID(repo), Root: Standardized(repo), Revision: 1, Objects: same})
	return commonDir
}

type unresolvedBoard struct {
	Board, Root string
	Objects     int
}

// ledgerRuns is each run of the store's ledger, as the boards it left unresolved.
func ledgerRuns(t *testing.T, boards string) [][]unresolvedBoard {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(boards, BackupFolder, LedgerFile))
	var ledger struct {
		Runs []struct {
			Unresolved []unresolvedBoard `json:"unresolved"`
		} `json:"runs"`
	}
	if err != nil || json.Unmarshal(data, &ledger) != nil {
		t.Fatalf("ledger %s: %v", data, err)
	}
	runs := [][]unresolvedBoard{}
	for _, run := range ledger.Runs {
		runs = append(runs, run.Unresolved)
	}
	return runs
}

// A load that takes in nothing (its folder board's objects clash with the repository board's)
// leaves both boards' files as they are. The folder board is reported once, unresolved, as the
// app's run reports it: not by every load after.
func TestAConflictingFolderBoardIsReportedOnceNotAtEveryLoad(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := conflicting(t, repo, boards)
	repoFile := filepath.Join(boards, RepoID(commonDir)+".json")
	before, err := os.ReadFile(repoFile)
	if err != nil {
		t.Fatal(err)
	}
	for range 3 {
		opened(t, New(boards, time.Hour, nil), RepoID(commonDir), commonDir)
	}
	want := [][]unresolvedBoard{{{Board: PathID(repo), Root: Standardized(repo), Objects: 1}}}
	if runs := ledgerRuns(t, boards); !reflect.DeepEqual(runs, want) {
		t.Errorf("the ledger's runs left %v unresolved, want %v", runs, want)
	}
	if _, err := os.Stat(filepath.Join(boards, PathID(repo)+".json")); err != nil {
		t.Errorf("the conflicting board's file moved: %v", err)
	}
	if after, _ := os.ReadFile(repoFile); string(after) != string(before) {
		t.Errorf("the repository board was rewritten:\n%s\nwas\n%s", after, before)
	}
}

// Two repositories' conflicting folder boards, in a store the app has migrated: each
// repository's load leaves both unresolved, so launches that load both add nothing after the
// first.
func TestTwoRepositoriesConflictingFolderBoardsAreReportedOnce(t *testing.T) {
	dir := t.TempDir()
	first, second, boards := filepath.Join(dir, "first"), filepath.Join(dir, "second"), filepath.Join(dir, "boards")
	firstCommon, secondCommon := conflicting(t, first, boards), conflicting(t, second, boards)
	ledger := filepath.Join(boards, BackupFolder, LedgerFile)
	if err := os.MkdirAll(filepath.Dir(ledger), 0o755); err != nil {
		t.Fatal(err)
	}
	ran := `{"runs":[{"dryRun":false,"nonGit":[],"ranAt":"2026-10-01T12:00:00Z","repos":[],"unresolved":[]}]}`
	if err := os.WriteFile(ledger, []byte(ran), 0o644); err != nil {
		t.Fatal(err)
	}
	launch := func() {
		s := New(boards, time.Hour, nil)
		opened(t, s, RepoID(firstCommon), firstCommon)
		opened(t, s, RepoID(secondCommon), secondCommon)
	}
	launch()
	runs := len(ledgerRuns(t, boards))
	launch()
	launch()
	got := ledgerRuns(t, boards)
	if len(got) != runs {
		t.Errorf("%d runs, want the %d of the first launch", len(got), runs)
	}
	want := []string{PathID(first), PathID(second)}
	slices.Sort(want)
	last := []string{}
	for _, u := range got[len(got)-1] {
		last = append(last, u.Board)
	}
	if !slices.Equal(last, want) {
		t.Errorf("the last run left %v unresolved, want %v", last, want)
	}
}

// adoptedDiagramProps is a graph with a node of path and an external file's node, both
// expanded and connected by an edge. An adoption must map all their identities together.
func adoptedDiagramProps(path, external string) map[string]any {
	node, other := path+"#run", external+"#helper"
	return map[string]any{"kind": "calls", "path": path, "symbol": "run", "expanded": []any{node, other},
		"graph": map[string]any{"aim": map[string]any{"kind": "calls", "path": path}, "root": node,
			"nodes": []any{map[string]any{"id": node, "path": path}, map[string]any{"id": other, "path": external}},
			"edges": []any{map[string]any{"from": node, "to": other}}}}
}

// Diagram paths and ids are relative to the destination board root, also when the source is
// a nested linked checkout or a symlink spelling of a file. External files stay absolute.
func TestAnAdoptedDiagramKeepsItsIdentitiesRelativeToItsDestinationRoot(t *testing.T) {
	for _, aliased := range []bool{false, true} {
		name := "nested linked checkout"
		if aliased {
			name = "symlink alias"
		}
		t.Run(name, func(t *testing.T) {
			dir := t.TempDir()
			repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
			commonDir := repository(t, repo)
			source, path, expected := repo, "sub/a.go", "sub/a.go"
			if aliased {
				alias := filepath.Join(dir, "repo-alias")
				if err := os.Symlink(repo, alias); err != nil {
					t.Fatal(err)
				}
				path = alias + "/sub/./a.go"
			} else {
				source = filepath.Join(repo, ".worktrees", "topic")
				cmd := exec.Command("git", "worktree", "add", "-q", "-b", "topic", source)
				cmd.Dir = repo
				if out, err := cmd.CombinedOutput(); err != nil {
					t.Fatalf("git worktree add: %v\n%s", err, out)
				}
				expected = ".worktrees/topic/sub/a.go"
			}
			external := filepath.Join(dir, "external", "b.go")
			stored(t, boards, &Snapshot{ID: PathID(source), Root: Standardized(source), Revision: 1, Objects: []model.Object{
				adoptedObject("obj_diagram", model.Diagram, 0, adoptedDiagramProps(path, external)),
				adoptedObject("obj_arrow", model.Arrow, 300, map[string]any{"from": map[string]any{"object": "obj_diagram", "node": path + "#run"},
					"to": map[string]any{"object": "obj_diagram", "node": external + "#helper"}}),
			}})
			s := New(boards, time.Hour, nil)
			opened(t, s, RepoID(commonDir), commonDir)
			got := readStored(t, s, RepoID(commonDir))
			if realPath(got.Root) != realPath(repo) {
				t.Fatalf("board root %s, want %s", got.Root, repo)
			}
			objects := map[string]model.Object{}
			for _, o := range got.Objects {
				objects[o.ID] = o
			}
			if want := adoptedDiagramProps(expected, external); !reflect.DeepEqual(objects["obj_diagram"].Props, want) {
				t.Errorf("diagram %v\nwant %v", objects["obj_diagram"].Props, want)
			}
			wantArrow := map[string]any{"from": map[string]any{"object": "obj_diagram", "node": expected + "#run"},
				"to": map[string]any{"object": "obj_diagram", "node": external + "#helper"}}
			if !reflect.DeepEqual(objects["obj_arrow"].Props, wantArrow) {
				t.Errorf("arrow %v, want %v", objects["obj_arrow"].Props, wantArrow)
			}
		})
	}
}

func TestBranchlessRegionFallbackKeepsDetachedAndHistoricalWorktrees(t *testing.T) {
	dir := t.TempDir()
	repo, worktree := filepath.Join(dir, "repo"), filepath.Join(dir, "topic")
	commonDir := repository(t, repo)
	runGit := func(args ...string) {
		t.Helper()
		cmd := exec.Command("git", args...)
		cmd.Dir = repo
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
	}
	runGit("worktree", "add", "-q", "-b", "topic", worktree)
	path := Normalized(worktree)
	topic, old := "topic", "old"
	objects := map[string]model.Object{
		"obj_path": adoptedObject("obj_path", model.Group, 0, map[string]any{}),
		"obj_old":  adoptedObject("obj_old", model.Group, 0, map[string]any{}),
	}
	r := RepoRecord{CommonDir: commonDir, Worktrees: []WorktreeRecord{
		{Path: path, Region: "obj_path"},
		{Path: path, Branch: &topic},
		{Path: path, Branch: &old, Region: "obj_old"},
	}}
	list := r.WorktreeList(objects)
	var live, historical []WorktreeInfo
	for _, row := range list {
		if row.Path != path {
			continue
		}
		if row.Live {
			live = append(live, row)
		} else {
			historical = append(historical, row)
		}
	}
	if len(live) != 1 || !sameBranch(live[0].Branch, &topic) || live[0].Region != "obj_path" || len(historical) != 1 || !sameBranch(historical[0].Branch, &old) {
		t.Fatalf("live %v, historical %v", live, historical)
	}
	r.Worktrees[1].Region = "obj_missing"
	if got := r.Region(&topic, path, objects); got != "obj_path" {
		t.Fatalf("missing branch group prevented path fallback: %s", got)
	}
	r.Worktrees[1].Region = "obj_old"
	if got := r.Region(&topic, path, objects); got != "obj_old" {
		t.Fatalf("known branch region lost precedence: %s", got)
	}
	if got := r.Region(nil, path, objects); got != "obj_path" {
		t.Fatalf("detached HEAD lost its path region: %s", got)
	}
	runGit("worktree", "remove", "--force", worktree)
	var archived []WorktreeInfo
	for _, row := range r.WorktreeList(objects) {
		if row.Path == path {
			archived = append(archived, row)
			if row.Live {
				t.Fatalf("deleted worktree is live: %v", row)
			}
		}
	}
	if len(archived) != 3 {
		t.Fatalf("deleted worktree lost history: %v", archived)
	}
}

func TestAdoptionPreservesMalformedUnresolvedLedgerEntriesAcrossLoads(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := repository(t, repo)
	oldID := PathID(repo)
	note := adoptedObject("obj_kept", model.Note, 10, map[string]any{"markdown": "kept"})
	stored(t, boards, &Snapshot{ID: oldID, Root: Standardized(repo), Revision: 1, Objects: []model.Object{note}})
	malformed := []any{"unexpected ledger entry", nil, float64(42), false, []any{"nested"}, map[string]any{}, map[string]any{"board": float64(7)}}
	carried := map[string]any{"board": "brd_other", "root": "/not-existing", "objects": float64(1)}
	resolved := map[string]any{"board": oldID, "root": Standardized(repo), "objects": float64(1)}
	first := map[string]any{"ranAt": "2026-10-01T12:00:00Z", "dryRun": false, "repos": []any{}, "nonGit": []any{},
		"unresolved": append(append([]any{}, malformed...), carried, resolved), "kept": "first run"}
	original := map[string]any{"runs": []any{first}, "kept": "ledger root"}
	data, err := json.Marshal(original)
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(boards, BackupFolder, LedgerFile)
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, data, 0o644); err != nil {
		t.Fatal(err)
	}
	var firstLedger []byte
	for range 3 {
		s := New(boards, time.Hour, nil)
		opened(t, s, RepoID(commonDir), commonDir)
		got := readStored(t, s, RepoID(commonDir))
		if len(got.Objects) != 1 || got.Objects[0].ID != note.ID || got.Objects[0].Frame != note.Frame || got.Repo == nil || !slices.Equal(got.Repo.Merged, []string{oldID}) {
			t.Fatalf("the folder's board was not adopted intact: %+v", got)
		}
		current, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		var ledger map[string]any
		if err := json.Unmarshal(current, &ledger); err != nil {
			t.Fatal(err)
		}
		runs := ledger["runs"].([]any)
		if len(runs) != 2 || ledger["kept"] != "ledger root" || !reflect.DeepEqual(runs[0], first) {
			t.Fatalf("the prior ledger changed: %s", current)
		}
		if want := append(append([]any{}, malformed...), carried); !reflect.DeepEqual(runs[1].(map[string]any)["unresolved"], want) {
			t.Fatalf("malformed/unrelated entries were not preserved: %s", current)
		}
		if firstLedger != nil && !slices.Equal(firstLedger, current) {
			t.Fatal("another load appended a migration run")
		}
		firstLedger = current
	}
}

// A ledger that doesn't decode, or holds no runs, is no ledger easld can append to: the load's
// commit fails, not counted as loaded, and the ledger, the folder board's file and the
// repository's (none) are left as they are, rather than the ledger written anew without what it
// held.
func TestALedgerThatIsntOneFailsTheCommitAndIsLeftAsItIs(t *testing.T) {
	for name, held := range map[string]string{"truncated": `{"runs":[{"ranAt":`, "no runs": `{"kept":"the app's"}`} {
		t.Run(name, func(t *testing.T) {
			dir := t.TempDir()
			repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
			commonDir := repository(t, repo)
			folderID := PathID(repo)
			stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(repo), Revision: 1,
				Objects: []model.Object{adoptedObject("obj_kept", model.Note, 0, map[string]any{"markdown": "kept"})}})
			ledger := filepath.Join(boards, BackupFolder, LedgerFile)
			if err := os.MkdirAll(filepath.Dir(ledger), 0o755); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(ledger, []byte(held), 0o644); err != nil {
				t.Fatal(err)
			}
			s := New(boards, time.Hour, nil)
			l, err := s.Loading(RepoID(commonDir), commonDir, adoptedAt)
			if err != nil {
				t.Fatal(err)
			}
			if err := l.Commit(); err == nil {
				t.Fatal("committed over the ledger")
			}
			if data, err := os.ReadFile(ledger); err != nil || string(data) != held {
				t.Errorf("the ledger is now %q (%v), was %q", data, err, held)
			}
			if entries, err := os.ReadDir(filepath.Dir(ledger)); err != nil || len(entries) != 1 {
				t.Errorf("the backup folder holds %v (%v), not the ledger alone", entries, err)
			}
			if _, err := os.Stat(s.Path(folderID)); err != nil {
				t.Errorf("the folder board's file moved: %v", err)
			}
			if _, err := os.Stat(s.Path(RepoID(commonDir))); !os.IsNotExist(err) {
				t.Errorf("the repository board was written: %v", err)
			}
			if s.loaded[RepoID(commonDir)] {
				t.Error("the failed commit counted as loaded")
			}
		})
	}
}

// failRename fails with EBUSY, as a mount point does, every rename or link (a move to the backup
// folder) that fails names, until the test ends or *busy is false.
func failRename(t *testing.T, busy *bool, fails func(from, to string) bool) {
	t.Helper()
	failing := func(op string, do func(from, to string) error) func(from, to string) error {
		return func(from, to string) error {
			if *busy && fails(from, to) {
				return &os.LinkError{Op: op, Old: from, New: to, Err: syscall.EBUSY}
			}
			return do(from, to)
		}
	}
	rename, link = failing("rename", os.Rename), failing("link", os.Link)
	t.Cleanup(func() { rename, link = os.Rename, os.Link })
}

// temporaries is every save's temporary file under boards.
func temporaries(t *testing.T, boards string) []string {
	t.Helper()
	var found []string
	err := filepath.WalkDir(boards, func(path string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if _, staged := stagedBase(d.Name()); staged {
			found = append(found, path)
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	return found
}

// earlierRun is a ledger with a run of the app's that left a board unresolved.
const earlierRun = `{"runs":[{"dryRun":false,"nonGit":[],"ranAt":"2026-09-01T12:00:00Z","repos":[],` +
	`"unresolved":[{"board":"brd_gone","objects":2,"root":"/gone"}]}]}`

// The review of the folder boards a repository's board takes in failed the ledger's rename (EBUSY)
// once the repository board was saved with a folder board whose note took the key of the board's
// own: three openings that failed each took the folder board in again as alreadyMerged and
// rewrote the board, its revision 5 then 6, 7 and 8, and the opening that went on recorded
// alreadyMerged alone, its key renames, region and offset lost. Once the board is written the run
// waits beside the ledger: openings that fail on the ledger or a move, in this easld or the next,
// leave the board and its revision as they are, and the one that goes on, in this easld or the
// next, moves the folder board and records the run as it was.
func TestARunThatFailsOnceItsBoardIsWrittenIsFinishedAsItWas(t *testing.T) {
	for _, failing := range []string{"ledger", "move"} {
		for _, fresh := range []bool{false, true} {
			t.Run(fmt.Sprintf("%s, finished by a new easld %v", failing, fresh), func(t *testing.T) {
				dir := t.TempDir()
				repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
				commonDir := repository(t, repo)
				sub := filepath.Join(repo, "sub")
				repoID, folderID := RepoID(commonDir), PathID(sub)
				stored(t, boards, &Snapshot{ID: repoID, Root: Standardized(repo), Revision: 5,
					Objects: []model.Object{adoptedObject("obj_repo", model.Note, 0, map[string]any{"markdown": "repo", "key": "duplicate"})},
					Repo:    &RepoRecord{CommonDir: commonDir, Worktrees: []WorktreeRecord{}}})
				stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(sub), Revision: 1,
					Objects: []model.Object{adoptedObject("obj_folder", model.Note, 0, map[string]any{"markdown": "folder", "key": "duplicate"})}})
				repoFile, folderFile := filepath.Join(boards, repoID+".json"), filepath.Join(boards, folderID+".json")
				// The folder board was saved last: its note keeps the key.
				if err := os.Chtimes(repoFile, adoptedAt, adoptedAt); err != nil {
					t.Fatal(err)
				}
				if err := os.Chtimes(folderFile, adoptedAt.Add(time.Hour), adoptedAt.Add(time.Hour)); err != nil {
					t.Fatal(err)
				}
				ledger := filepath.Join(boards, BackupFolder, LedgerFile)
				if err := os.MkdirAll(filepath.Dir(ledger), 0o755); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(ledger, []byte(earlierRun), 0o644); err != nil {
					t.Fatal(err)
				}
				busy := true
				failRename(t, &busy, func(from, to string) bool {
					return failing == "ledger" && to == ledger || failing == "move" && from == folderFile
				})

				s := New(boards, time.Hour, nil)
				var saved []byte
				for attempt := range 3 {
					if attempt == 2 {
						s = New(boards, time.Hour, nil)
					}
					l, err := s.Loading(repoID, commonDir, adoptedAt)
					if err != nil {
						t.Fatal(err)
					}
					if err := l.Commit(); !errors.Is(err, syscall.EBUSY) {
						t.Fatalf("opening %d: %v, want EBUSY", attempt, err)
					}
					if s.loaded[repoID] {
						t.Errorf("failed opening %d counted as loaded", attempt)
					}
					data, err := os.ReadFile(repoFile)
					if err != nil {
						t.Fatal(err)
					}
					if saved == nil {
						saved = data
					} else if !bytes.Equal(data, saved) {
						t.Errorf("failed opening %d rewrote the board, now at revision %d", attempt, readStored(t, s, repoID).Revision)
					}
					if data, err := os.ReadFile(ledger); err != nil || string(data) != earlierRun {
						t.Errorf("failed opening %d wrote the ledger (%v)", attempt, err)
					}
					if left := temporaries(t, boards); len(left) != 0 {
						t.Errorf("failed opening %d left %v", attempt, left)
					}
				}
				if got := readStored(t, s, repoID); got.Revision != 6 {
					t.Errorf("revision %d after the failed openings, want the 5 it had and one", got.Revision)
				}

				busy = false
				if fresh {
					s = New(boards, time.Hour, nil)
				}
				opened(t, s, repoID, commonDir)
				if data, _ := os.ReadFile(repoFile); !bytes.Equal(data, saved) {
					t.Errorf("finishing the run rewrote the board, now at revision %d", readStored(t, s, repoID).Revision)
				}
				keys, region := map[string]any{}, ""
				for _, o := range readStored(t, s, repoID).Objects {
					keys[o.ID] = o.Props["key"]
					if o.Type == model.Group {
						region = o.ID
					}
				}
				if want := map[string]any{"obj_repo": "duplicate@repo", "obj_folder": "duplicate", region: "worktree:repo"}; region == "" || !reflect.DeepEqual(keys, want) {
					t.Errorf("keys %v, want %v", keys, want)
				}
				if _, err := os.Stat(folderFile); !os.IsNotExist(err) {
					t.Errorf("the folder board's file is still in the store: %v", err)
				}
				if _, err := os.Stat(filepath.Join(boards, BackupFolder, folderID+".json")); err != nil {
					t.Errorf("the folder board's file isn't backed up: %v", err)
				}
				if _, err := os.Stat(s.pendingPath(repoID)); !os.IsNotExist(err) {
					t.Errorf("the finished run is still pending: %v", err)
				}
				if left := temporaries(t, boards); len(left) != 0 {
					t.Errorf("left %v", left)
				}

				var earlier, now struct {
					Runs []map[string]any `json:"runs"`
				}
				data, err := os.ReadFile(ledger)
				if err != nil {
					t.Fatal(err)
				}
				if err := json.Unmarshal([]byte(earlierRun), &earlier); err != nil {
					t.Fatal(err)
				}
				if err := json.Unmarshal(data, &now); err != nil {
					t.Fatal(err)
				}
				if len(now.Runs) != 2 || !reflect.DeepEqual(now.Runs[0], earlier.Runs[0]) {
					t.Fatalf("ledger runs %v, want the earlier run and one more", now.Runs)
				}
				run := now.Runs[1]
				repoRun := run["repos"].([]any)[0].(map[string]any)
				renames := []any{map[string]any{"object": "obj_repo", "board": repoID, "from": "duplicate", "to": "duplicate@repo"}}
				if run["ranAt"] != model.FileTime(adoptedAt) || !reflect.DeepEqual(run["unresolved"], earlier.Runs[0]["unresolved"]) ||
					!reflect.DeepEqual(repoRun["keyRenames"], renames) || repoRun["objectsBefore"] != 1.0 || repoRun["objectsAfter"] != 3.0 {
					t.Errorf("run %v", run)
				}
				legacy := repoRun["legacy"].([]any)
				entry := legacy[0].(map[string]any)
				if offset, _ := entry["offset"].([]any); len(legacy) != 1 || entry["board"] != folderID || entry["status"] != "merged" ||
					entry["region"] != region || len(offset) != 2 || entry["objectsAfter"] != 2.0 {
					t.Errorf("legacy %v, want the folder board merged into region %s", legacy, region)
				}

				board, _ := os.ReadFile(repoFile)
				opened(t, New(boards, time.Hour, nil), repoID, commonDir)
				if again, _ := os.ReadFile(ledger); !bytes.Equal(again, data) {
					t.Errorf("a later opening appended to the ledger:\n%s", again)
				}
				if again, _ := os.ReadFile(repoFile); !bytes.Equal(again, board) {
					t.Errorf("a later opening rewrote the board, now at revision %d", readStored(t, s, repoID).Revision)
				}
			})
		}
	}
}

// A repository board easld can't write fails the opening with the store as it was: the run that
// waited beside the ledger is gone, as is every temporary file, and the next opening takes the
// folder board in.
func TestARepositoryBoardThatCantBeWrittenLeavesNoPendingRun(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := repository(t, repo)
	repoID, folderID := RepoID(commonDir), PathID(repo)
	stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(repo), Revision: 1,
		Objects: []model.Object{adoptedObject("obj_kept", model.Note, 0, map[string]any{"markdown": "kept"})}})
	busy := true
	failRename(t, &busy, func(_, to string) bool { return to == filepath.Join(boards, repoID+".json") })

	s := New(boards, time.Hour, nil)
	l, err := s.Loading(repoID, commonDir, adoptedAt)
	if err != nil {
		t.Fatal(err)
	}
	if err := l.Commit(); !errors.Is(err, syscall.EBUSY) {
		t.Fatalf("%v, want EBUSY", err)
	}
	if entries, err := os.ReadDir(filepath.Join(boards, BackupFolder)); err != nil || len(entries) != 0 {
		t.Errorf("the backup folder holds %v (%v)", entries, err)
	}
	if _, err := os.Stat(s.Path(repoID)); !os.IsNotExist(err) {
		t.Errorf("the repository board was written: %v", err)
	}
	if _, err := os.Stat(s.Path(folderID)); err != nil {
		t.Errorf("the folder board's file moved: %v", err)
	}
	if left := temporaries(t, boards); len(left) != 0 || s.loaded[repoID] {
		t.Errorf("left %v, loaded %v", left, s.loaded[repoID])
	}

	busy = false
	opened(t, s, repoID, commonDir)
	if got := readStored(t, s, repoID); len(got.Objects) != 1 || got.Repo == nil || !slices.Equal(got.Repo.Merged, []string{folderID}) {
		t.Errorf("the folder board wasn't taken in: %+v", got)
	}
	if runs := ledgerRuns(t, boards); len(runs) != 1 {
		t.Errorf("ledger runs %v, want one", runs)
	}
}

// A pending run whose board doesn't list the boards it took in (its opening failed before it
// wrote the board, and the run outlived it) is dropped: the next opening takes those boards in
// anew and records its own run alone.
func TestAPendingRunWhoseBoardNeverListedItsBoardsIsDropped(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := repository(t, repo)
	repoID, folderID := RepoID(commonDir), PathID(repo)
	stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(repo), Revision: 1,
		Objects: []model.Object{adoptedObject("obj_kept", model.Note, 0, map[string]any{"markdown": "kept"})}})
	stale := MigrationRun{RanAt: adoptedAt.Add(-time.Hour), Repos: []RepoReport{{Board: repoID, Root: CanonicalRoot(commonDir), CommonDir: commonDir,
		ObjectsAfter: 1, Legacy: []LegacyReport{{Board: folderID, Root: Standardized(repo), Label: filepath.Base(repo), Anchor: anchorMain,
			Worktree: Standardized(repo), WorktreeLive: true, Status: "merged", ObjectsBefore: 1, ObjectsAfter: 1}}}}}
	s := New(boards, time.Hour, nil)
	folder, _, stamp, err := readRegular(s.Path(folderID))
	if err != nil {
		t.Fatal(err)
	}
	sum := sha256.Sum256(folder)
	data, err := pendingFile(repoID, stale.json(), 0, []backupMove{{Board: folderID, Source: folderID + ".json", Dev: stamp.dev, Ino: stamp.ino,
		Ctime: stamp.ctime, SHA256: hex.EncodeToString(sum[:]), Target: folderID + ".json"}})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(boards, BackupFolder), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(s.pendingPath(repoID), data, 0o644); err != nil {
		t.Fatal(err)
	}

	opened(t, s, repoID, commonDir)
	if got := readStored(t, s, repoID); len(got.Objects) != 1 || got.Repo == nil || !slices.Equal(got.Repo.Merged, []string{folderID}) {
		t.Errorf("the folder board wasn't taken in: %+v", got)
	}
	ledger, err := os.ReadFile(filepath.Join(boards, BackupFolder, LedgerFile))
	if err != nil {
		t.Fatal(err)
	}
	var runs struct {
		Runs []struct {
			RanAt string `json:"ranAt"`
		} `json:"runs"`
	}
	if err := json.Unmarshal(ledger, &runs); err != nil || len(runs.Runs) != 1 || runs.Runs[0].RanAt != model.FileTime(adoptedAt) {
		t.Errorf("ledger %s (%v), want this opening's run alone", ledger, err)
	}
	if _, err := os.Stat(s.pendingPath(repoID)); !os.IsNotExist(err) {
		t.Errorf("the stale run is still pending: %v", err)
	}
}

// identity is the device and inode of the file at path, not followed if it is a symbolic link.
func identity(t *testing.T, path string) [2]uint64 {
	t.Helper()
	info, err := os.Lstat(path)
	if err != nil {
		t.Fatal(err)
	}
	st, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		t.Fatalf("%s has no device and inode", path)
	}
	return [2]uint64{uint64(st.Dev), uint64(st.Ino)}
}

// interrupted is a store whose repository board took a folder board in (its subfolder's, or a
// linked worktree's: interruptAt), the ledger holding earlierRun, and whose opening failed with
// EBUSY once the board was written, on the ledger's rename or the folder board's move (interrupt):
// its run is pending. A test sets busy false for the store to take the rest.
type interrupted struct {
	s                                     *Store
	repo, folder                          string
	boards, commonDir, repoID, folderID   string
	repoFile, folderFile, ledger, pending string
	busy                                  bool
}

func interrupt(t *testing.T, failing string) *interrupted {
	t.Helper()
	return interruptAt(t, failing, false)
}

// interruptAt is interrupt, the folder board's folder (r.folder) the repository's linked worktree
// `side`, on branch side, beside it, when linked, else the main checkout's subfolder `sub`.
func interruptAt(t *testing.T, failing string, linked bool) *interrupted {
	t.Helper()
	dir := t.TempDir()
	repo := filepath.Join(dir, "repo")
	commonDir := repository(t, repo)
	folder := filepath.Join(repo, "sub")
	if linked {
		folder = filepath.Join(dir, "side")
		if out, err := exec.Command("git", "-C", repo, "worktree", "add", "-q", "-b", "side", folder).CombinedOutput(); err != nil {
			t.Fatalf("git worktree add: %v\n%s", err, out)
		}
	}
	r := &interrupted{repo: repo, folder: folder, boards: filepath.Join(dir, "boards"), commonDir: commonDir, repoID: RepoID(commonDir),
		folderID: PathID(folder), busy: true}
	r.repoFile, r.folderFile = filepath.Join(r.boards, r.repoID+".json"), filepath.Join(r.boards, r.folderID+".json")
	r.ledger = filepath.Join(r.boards, BackupFolder, LedgerFile)
	stored(t, r.boards, &Snapshot{ID: r.folderID, Root: Standardized(folder), Revision: 1,
		Objects: []model.Object{adoptedObject("obj_folder", model.Note, 0, map[string]any{"markdown": "folder"})}})
	if err := os.MkdirAll(filepath.Dir(r.ledger), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(r.ledger, []byte(earlierRun), 0o644); err != nil {
		t.Fatal(err)
	}
	failRename(t, &r.busy, func(from, to string) bool {
		return failing == "ledger" && to == r.ledger || failing == "move" && from == r.folderFile
	})
	r.s = New(r.boards, time.Hour, nil)
	r.pending = r.s.pendingPath(r.repoID)
	if err := r.commit(); !errors.Is(err, syscall.EBUSY) {
		t.Fatalf("%v, want EBUSY", err)
	}
	return r
}

// commit is the repository board's load committed: Loading's error, else Commit's.
func (r *interrupted) commit() error {
	l, err := r.s.Loading(r.repoID, r.commonDir, adoptedAt)
	if err != nil {
		return err
	}
	return l.Commit()
}

// recorded: the run is done. The folder board's file is backed up, the ledger holds earlierRun and
// the folder board's merge into the repository board, and nothing is pending or left staged.
func (r *interrupted) recorded(t *testing.T) {
	t.Helper()
	if _, err := os.Stat(r.folderFile); !os.IsNotExist(err) {
		t.Errorf("the folder board's file is still in the store: %v", err)
	}
	if _, err := os.Stat(filepath.Join(r.boards, BackupFolder, r.folderID+".json")); err != nil {
		t.Errorf("the folder board's file isn't backed up: %v", err)
	}
	if _, err := os.Stat(r.pending); !os.IsNotExist(err) {
		t.Errorf("the run is still pending: %v", err)
	}
	if left := temporaries(t, r.boards); len(left) != 0 {
		t.Errorf("left %v", left)
	}
	data, err := os.ReadFile(r.ledger)
	var ledger struct {
		Runs []map[string]any `json:"runs"`
	}
	if err != nil || json.Unmarshal(data, &ledger) != nil || len(ledger.Runs) != 2 {
		t.Fatalf("ledger %s (%v), want the earlier run and one more", data, err)
	}
	repo := ledger.Runs[1]["repos"].([]any)[0].(map[string]any)
	entry := repo["legacy"].([]any)[0].(map[string]any)
	if repo["board"] != r.repoID || entry["board"] != r.folderID || entry["status"] != "merged" {
		t.Errorf("run %v, want the folder board merged into %s", ledger.Runs[1], r.repoID)
	}
}

// backups is the files of board id in boards' backup folder, by name, and what each holds.
func backups(t *testing.T, boards, id string) map[string]string {
	t.Helper()
	files, err := filepath.Glob(filepath.Join(boards, BackupFolder, id+"*.json"))
	if err != nil {
		t.Fatal(err)
	}
	held := map[string]string{}
	for _, file := range files {
		data, err := os.ReadFile(file)
		if err != nil {
			t.Fatal(err)
		}
		held[filepath.Base(file)] = string(data)
	}
	return held
}

// The review of the folder boards a repository's board takes in failed the ledger's rename
// (EBUSY) once a linked worktree's folder board had moved to the backup folder; the worktree was
// removed and its directory made again outside git, where a standalone board was opened and given
// a note. The repository board's next opening moved that board's file to the backup folder,
// wiping the standalone board, and a second in the same second wrote the next standalone board's
// file over that backup, its note lost. A pending run moves only the file it read, by its bytes,
// to its own backup: the standalone board's file stays, however often the opening is tried
// again, in this easld or the next, and the worktree board's backup stays as it was.
func TestARecoveryLeavesTheBoardMadeWhereItsFolderBoardWas(t *testing.T) {
	dir := t.TempDir()
	repo, boards, side := filepath.Join(dir, "repo"), filepath.Join(dir, "boards"), filepath.Join(dir, "side")
	commonDir := repository(t, repo)
	git := func(args ...string) {
		t.Helper()
		if out, err := exec.Command("git", append([]string{"-C", repo}, args...)...).CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
	}
	git("worktree", "add", "-q", "-b", "side", side)
	repoID, sideID := RepoID(commonDir), PathID(side)
	sideFile := filepath.Join(boards, sideID+".json")
	board := func(object string) []byte {
		t.Helper()
		stored(t, boards, &Snapshot{ID: sideID, Root: Standardized(side), Revision: 1,
			Objects: []model.Object{adoptedObject(object, model.Note, 0, map[string]any{"markdown": object})}})
		data, err := os.ReadFile(sideFile)
		if err != nil {
			t.Fatal(err)
		}
		return data
	}
	worktreeBoard := board("obj_worktree")
	ledger := filepath.Join(boards, BackupFolder, LedgerFile)
	if err := os.MkdirAll(filepath.Dir(ledger), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(ledger, []byte(earlierRun), 0o644); err != nil {
		t.Fatal(err)
	}
	busy := true
	failRename(t, &busy, func(_, to string) bool { return to == ledger })
	s := New(boards, time.Hour, nil)
	commit := func() error {
		l, err := s.Loading(repoID, commonDir, adoptedAt)
		if err != nil {
			return err
		}
		return l.Commit()
	}
	if err := commit(); !errors.Is(err, syscall.EBUSY) {
		t.Fatalf("%v, want EBUSY", err)
	}
	backedUp := map[string]string{sideID + ".json": string(worktreeBoard)}
	if got := backups(t, boards, sideID); !reflect.DeepEqual(got, backedUp) {
		t.Fatalf("backups %v, want the worktree's board alone", got)
	}
	git("worktree", "remove", side)
	if err := os.Mkdir(side, 0o755); err != nil {
		t.Fatal(err)
	}

	var standalone []byte
	for try, fresh := range []bool{false, true} {
		// Every try is in the same second (adoptedAt).
		standalone = board(fmt.Sprintf("obj_standalone_%d", try))
		if fresh {
			s = New(boards, time.Hour, nil)
		}
		if err := commit(); !errors.Is(err, syscall.EBUSY) {
			t.Fatalf("try %d: %v, want EBUSY", try, err)
		}
		if data, err := os.ReadFile(sideFile); err != nil || !bytes.Equal(data, standalone) {
			t.Fatalf("try %d moved the standalone board (%v)", try, err)
		}
		if got := backups(t, boards, sideID); !reflect.DeepEqual(got, backedUp) {
			t.Fatalf("try %d: backups %v, want the worktree's board alone", try, got)
		}
	}
	busy = false
	if err := commit(); err != nil {
		t.Fatal(err)
	}
	if data, err := os.ReadFile(sideFile); err != nil || !bytes.Equal(data, standalone) {
		t.Errorf("finishing the run moved the standalone board (%v)", err)
	}
	if got := backups(t, boards, sideID); !reflect.DeepEqual(got, backedUp) {
		t.Errorf("backups %v, want the worktree's board alone", got)
	}
	if runs := ledgerRuns(t, boards); len(runs) != 2 {
		t.Errorf("ledger runs %v, want the earlier run and the merge's", runs)
	}
	if _, err := os.Stat(s.pendingPath(repoID)); !os.IsNotExist(err) {
		t.Errorf("the finished run is still pending: %v", err)
	}
}

// A folder board's file that comes back once its board was taken in is backed up again
// (alreadyMerged): the app names the second backup after the second it is made in, and a third in
// that second took the same name, the second backup written over. No backup is written over
// another.
func TestBackupsOfABoardInOneSecondNeverOverwriteEachOther(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := repository(t, repo)
	folderID := PathID(repo)
	var files []string
	for i := range 3 {
		stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(repo), Revision: 1,
			Objects: []model.Object{adoptedObject(fmt.Sprintf("obj_%d", i), model.Note, 0, map[string]any{"markdown": fmt.Sprint(i)})}})
		data, err := os.ReadFile(filepath.Join(boards, folderID+".json"))
		if err != nil {
			t.Fatal(err)
		}
		files = append(files, string(data))
		// Every opening is in the same second (adoptedAt).
		opened(t, New(boards, time.Hour, nil), RepoID(commonDir), commonDir)
	}
	var kept []string
	for _, data := range backups(t, boards, folderID) {
		kept = append(kept, data)
	}
	slices.Sort(kept)
	slices.Sort(files)
	if !slices.Equal(kept, files) {
		t.Errorf("the backups hold %d files, want each of the %d the store held", len(kept), len(files))
	}
}

// An opening that stopped between linking a folder board's file into the backup folder and
// unlinking it from the store left one file under both names: the next opening, in this easld or
// the next, only unlinks it from the store, and backs nothing up again.
func TestARunThatLinkedItsFileIntoTheBackupFolderOnlyUnlinksIt(t *testing.T) {
	for _, fresh := range []bool{false, true} {
		t.Run(fmt.Sprintf("finished by a new easld %v", fresh), func(t *testing.T) {
			r := interrupt(t, "move")
			r.busy = false
			stopLinked(t, r)
			if fresh {
				r.s = New(r.boards, time.Hour, nil)
			}
			if err := r.commit(); err != nil {
				t.Fatal(err)
			}
			r.recorded(t)
			if got := backups(t, r.boards, r.folderID); len(got) != 1 {
				t.Errorf("backups %v, want the one", got)
			}
		})
	}
}

// stopLinked is r's next opening stopped once it has linked the folder board's file into the
// backup folder, before it unlinks it from the store: one file under both names, the run pending.
func stopLinked(t *testing.T, r *interrupted) {
	t.Helper()
	linking := link
	link = func(from, to string) error {
		if err := os.Link(from, to); err != nil {
			return err
		}
		return &os.LinkError{Op: "link", Old: from, New: to, Err: syscall.EIO}
	}
	err := r.commit()
	link = linking
	if !errors.Is(err, syscall.EIO) {
		t.Fatalf("%v, want EIO", err)
	}
	in, err := os.Lstat(r.folderFile)
	if err != nil {
		t.Fatalf("the try unlinked the file from the store: %v", err)
	}
	if linked, err := os.Lstat(filepath.Join(r.boards, BackupFolder, r.folderID+".json")); err != nil || !os.SameFile(in, linked) {
		t.Fatalf("the try didn't link the file into the backup folder (%v)", err)
	}
	if _, err := os.Stat(r.pending); err != nil {
		t.Fatalf("the run isn't pending: %v", err)
	}
}

// The review of the folder boards a repository's board takes in failed the ledger's rename (EBUSY)
// once a linked worktree's board had moved to the backup folder; the worktree was removed and its
// directory made again outside git, and its board restored where its file was, as a hard link to
// its backup. The next opening took the link for one a try had made and not unlinked, and
// unlinked it: the standalone board was gone. One file under both names says which file is there,
// not who linked it: while the board's folder is still the repository's, its board is the
// repository board's, and the name goes; once the folder has left the repository, the name stays,
// with the backup, whoever linked it, a try that stopped too.
func TestABoardRestoredAsALinkToItsBackupStaysOnceItsFolderLeftTheRepository(t *testing.T) {
	for _, c := range []struct {
		name           string
		byATry, leaves bool
	}{
		{"restored, its folder still the repository's", false, false},
		{"restored, its folder made again outside git", false, true},
		{"linked by a try that stopped, its folder made again outside git", true, true},
	} {
		t.Run(c.name, func(t *testing.T) {
			var r *interrupted
			if c.byATry {
				r = interruptAt(t, "move", true)
				r.busy = false
				stopLinked(t, r)
			} else {
				r = interruptAt(t, "ledger", true)
			}
			backup := filepath.Join(r.boards, BackupFolder, r.folderID+".json")
			board, err := os.ReadFile(backup)
			if err != nil {
				t.Fatal(err)
			}
			if c.leaves {
				if out, err := exec.Command("git", "-C", r.repo, "worktree", "remove", r.folder).CombinedOutput(); err != nil {
					t.Fatalf("git worktree remove: %v\n%s", err, out)
				}
				if err := os.Mkdir(r.folder, 0o755); err != nil {
					t.Fatal(err)
				}
			}
			if !c.byATry {
				if err := os.Link(backup, r.folderFile); err != nil {
					t.Fatal(err)
				}
			}
			r.busy = false
			if err := r.commit(); err != nil {
				t.Fatal(err)
			}
			if !c.leaves {
				r.recorded(t)
			} else {
				in, err := os.Lstat(r.folderFile)
				if err != nil {
					t.Fatalf("the board's file left the store: %v", err)
				}
				if backedUp, err := os.Lstat(backup); err != nil || !os.SameFile(in, backedUp) {
					t.Errorf("the backup isn't the board's file (%v)", err)
				}
				if data, err := os.ReadFile(r.folderFile); err != nil || !bytes.Equal(data, board) {
					t.Errorf("the board's file holds %s (%v)", data, err)
				}
				if _, err := os.Stat(r.pending); !os.IsNotExist(err) {
					t.Errorf("the finished run is still pending: %v", err)
				}
				if runs := ledgerRuns(t, r.boards); len(runs) != 2 {
					t.Errorf("ledger runs %v, want the earlier run and the merge's", runs)
				}
			}
			if got := backups(t, r.boards, r.folderID); len(got) != 1 {
				t.Errorf("backups %v, want the one", got)
			}
		})
	}
}

// The review of the folder boards a repository's board takes in edited the pending run an opening
// left once the ledger's rename failed (EBUSY): with its repository's `legacy` null, the next
// opening went on, removed it and recorded no run; with its repository's `board` another board's,
// it recorded the run as that board's. A pending run that isn't one easld wrote for the board fails
// the opening, in this easld or the next, the pending run and the store as they were, and once it
// is as easld wrote it the next opening finishes it.
func TestAPendingRunThatIsntOneEasldWroteFailsTheOpeningAndIsKept(t *testing.T) {
	repo := func(p map[string]any) map[string]any {
		return p["run"].(map[string]any)["repos"].([]any)[0].(map[string]any)
	}
	move := func(p map[string]any) map[string]any { return p["moves"].([]any)[0].(map[string]any) }
	for name, edit := range map[string]func(r *interrupted, p map[string]any){
		"legacy null":            func(_ *interrupted, p map[string]any) { repo(p)["legacy"] = nil },
		"another board's run":    func(_ *interrupted, p map[string]any) { repo(p)["board"] = PathID("/another") },
		"another board's":        func(_ *interrupted, p map[string]any) { p["board"] = PathID("/another") },
		"another repository's":   func(_ *interrupted, p map[string]any) { repo(p)["commonDir"] = "/another/.git" },
		"no moves":               func(_ *interrupted, p map[string]any) { p["moves"] = nil },
		"a move of another file": func(r *interrupted, p map[string]any) { move(p)["source"] = r.repoFile },
		"a move of the repository board's own file": func(r *interrupted, p map[string]any) {
			move(p)["source"] = filepath.Base(r.repoFile)
		},
		"a move of a file in another folder": func(r *interrupted, p map[string]any) {
			move(p)["source"] = filepath.Join("..", filepath.Base(r.folderFile))
		},
		"a move of a file that isn't a board's": func(r *interrupted, p map[string]any) {
			move(p)["source"] = filepath.Base(r.folderFile) + ".bak"
		},
		"a move out of the backups":  func(r *interrupted, p map[string]any) { move(p)["target"] = r.folderFile + ".bak" },
		"a move with no SHA-256":     func(_ *interrupted, p map[string]any) { move(p)["sha256"] = "" },
		"more than easld writes":     func(_ *interrupted, p map[string]any) { repo(p)["kept"] = true },
		"a run that isn't one":       func(_ *interrupted, p map[string]any) { p["run"].(map[string]any)["ranAt"] = nil },
		"a legacy board without one": func(_ *interrupted, p map[string]any) { repo(p)["legacy"].([]any)[0].(map[string]any)["board"] = "" },
	} {
		t.Run(name, func(t *testing.T) {
			r := interrupt(t, "ledger")
			original, err := os.ReadFile(r.pending)
			if err != nil {
				t.Fatal(err)
			}
			var p map[string]any
			if err := json.Unmarshal(original, &p); err != nil {
				t.Fatal(err)
			}
			edit(r, p)
			edited, err := json.Marshal(p)
			if err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(r.pending, edited, 0o644); err != nil {
				t.Fatal(err)
			}
			board, err := os.ReadFile(r.repoFile)
			if err != nil {
				t.Fatal(err)
			}
			r.busy = false
			for _, fresh := range []bool{false, true} {
				if fresh {
					r.s = New(r.boards, time.Hour, nil)
				}
				if err := r.commit(); err == nil {
					t.Fatalf("opened with the pending run %s", edited)
				}
				if data, err := os.ReadFile(r.pending); err != nil || !bytes.Equal(data, edited) {
					t.Errorf("the pending run is now %s (%v)", data, err)
				}
				if data, err := os.ReadFile(r.ledger); err != nil || string(data) != earlierRun {
					t.Errorf("the ledger is now %s (%v)", data, err)
				}
				if data, err := os.ReadFile(r.repoFile); err != nil || !bytes.Equal(data, board) {
					t.Errorf("the board was rewritten (%v)", err)
				}
				if left := temporaries(t, r.boards); len(left) != 0 || r.s.loaded[r.repoID] {
					t.Errorf("left %v, loaded %v", left, r.s.loaded[r.repoID])
				}
			}
			if err := os.WriteFile(r.pending, original, 0o644); err != nil {
				t.Fatal(err)
			}
			if err := r.commit(); err != nil {
				t.Fatal(err)
			}
			r.recorded(t)
		})
	}
}

// The review of the folder boards a repository's board takes in failed the folder board's move
// (EBUSY) once the board was written, then left the ledger where easld couldn't read it: the next
// opening failed on the ledger, but only once it had moved the folder board's file to the backup
// folder. An opening that finishes a pending run reads the ledger, and stages it, before it moves
// anything: a ledger easld can't read or that isn't one fails it, every file as it was.
func TestARecoveryThatCantReadTheLedgerMovesNothing(t *testing.T) {
	for name, block := range map[string]func(t *testing.T, ledger string) (mend func()){
		"unreadable": func(t *testing.T, ledger string) func() {
			if os.Geteuid() == 0 {
				t.Skip("file modes don't stop root")
			}
			if err := os.Chmod(ledger, 0); err != nil {
				t.Fatal(err)
			}
			return func() { os.Chmod(ledger, 0o644) }
		},
		"not a ledger": func(t *testing.T, ledger string) func() {
			if err := os.WriteFile(ledger, []byte(`{"kept":"the app's"}`), 0o644); err != nil {
				t.Fatal(err)
			}
			return func() { os.WriteFile(ledger, []byte(earlierRun), 0o644) }
		},
	} {
		t.Run(name, func(t *testing.T) {
			r := interrupt(t, "move")
			r.busy = false
			var held [][]byte
			for _, file := range []string{r.folderFile, r.repoFile, r.pending} {
				data, err := os.ReadFile(file)
				if err != nil {
					t.Fatal(err)
				}
				held = append(held, data)
			}
			mend := block(t, r.ledger)
			t.Cleanup(mend)
			if err := r.commit(); err == nil {
				t.Fatal("finished the run without its ledger")
			}
			mend()
			for i, file := range []string{r.folderFile, r.repoFile, r.pending} {
				if data, err := os.ReadFile(file); err != nil || !bytes.Equal(data, held[i]) {
					t.Errorf("%s changed (%v)", file, err)
				}
			}
			if got := backups(t, r.boards, r.folderID); len(got) != 0 {
				t.Errorf("backed up %v", got)
			}
			if data, err := os.ReadFile(r.ledger); err != nil || string(data) != earlierRun {
				t.Errorf("the ledger is now %s (%v)", data, err)
			}
			if left := temporaries(t, r.boards); len(left) != 0 || r.s.loaded[r.repoID] {
				t.Errorf("left %v, loaded %v", left, r.s.loaded[r.repoID])
			}
			if err := r.commit(); err != nil {
				t.Fatal(err)
			}
			r.recorded(t)
		})
	}
}

func TestRerootKeepsAuthoredIDsAndBoundArrows(t *testing.T) {
	knowledge := map[string]any{"nodes": []any{map[string]any{
		"id": "claim#one", "name": "A", "level": 0.0, "detail": "Keep me", "status": "weak",
		"sources": []any{map[string]any{"message": "m"}},
	}}, "edges": []any{}}
	diagram := adoptedObject("obj_graph", model.Diagram, 0, map[string]any{"kind": "graph", "knowledge": knowledge})
	arrow := adoptedObject("obj_arrow", model.Arrow, 0, map[string]any{
		"from": map[string]any{"object": diagram.ID, "node": "claim#one"},
		"to":   map[string]any{"x": 100.0, "y": 100.0},
	})
	r := rerooter{oldRoot: "/old/sub", top: "/old", live: true, anchor: anchorMain,
		destinationRoot: "/new", knowledgeDiagrams: map[string]bool{diagram.ID: true}}
	if got := r.reroot(diagram.Clone()); !reflect.DeepEqual(got.Props, diagram.Props) {
		t.Errorf("authored graph rerooted: %v", got.Props)
	}
	if got := r.reroot(arrow.Clone()); !reflect.DeepEqual(got.Props, arrow.Props) {
		t.Errorf("authored binding rerooted: %v", got.Props)
	}
}

// The review of the folder boards a repository's board takes in found another file at the
// backup's name an opening chose for a linked worktree's board: the board's file went to the
// next name, the opening failed on the ledger's rename (EBUSY), and its pending run still named
// the first. Once the worktree was removed and the board's bytes written again where it was, as a
// standalone board's, the next opening backed that file up too, the standalone board gone; once
// an opening stopped between linking the file to the next name and unlinking it from the store,
// the next backed it up a second time. A pending run names the backup a file goes to before it
// goes there, whichever name it takes: the board made where it was stays, a file linked there is
// only unlinked, and no file is backed up twice.
func TestAFileBackedUpUnderTheNextNameIsFinishedThere(t *testing.T) {
	for _, then := range []string{"its bytes written again where it was", "linked there, not yet unlinked"} {
		t.Run(then, func(t *testing.T) {
			dir := t.TempDir()
			repo, boards, side := filepath.Join(dir, "repo"), filepath.Join(dir, "boards"), filepath.Join(dir, "side")
			commonDir := repository(t, repo)
			git := func(args ...string) {
				t.Helper()
				if out, err := exec.Command("git", append([]string{"-C", repo}, args...)...).CombinedOutput(); err != nil {
					t.Fatalf("git %v: %v\n%s", args, err, out)
				}
			}
			git("worktree", "add", "-q", "-b", "side", side)
			repoID, sideID := RepoID(commonDir), PathID(side)
			sideFile := filepath.Join(boards, sideID+".json")
			stored(t, boards, &Snapshot{ID: sideID, Root: Standardized(side), Revision: 1,
				Objects: []model.Object{adoptedObject("obj_side", model.Note, 0, map[string]any{"markdown": "side"})}})
			board, err := os.ReadFile(sideFile)
			if err != nil {
				t.Fatal(err)
			}
			ledger := filepath.Join(boards, BackupFolder, LedgerFile)
			if err := os.MkdirAll(filepath.Dir(ledger), 0o755); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(ledger, []byte(earlierRun), 0o644); err != nil {
				t.Fatal(err)
			}
			busy := true
			failRename(t, &busy, func(_, to string) bool { return to == ledger })
			l, err := New(boards, time.Hour, nil).Loading(repoID, commonDir, adoptedAt)
			if err != nil {
				t.Fatal(err)
			}
			// Another file takes the name the opening chose before the opening moves the board's file.
			if err := os.WriteFile(filepath.Join(boards, BackupFolder, sideID+".json"), []byte("another file"), 0o644); err != nil {
				t.Fatal(err)
			}
			if err := l.Commit(); !errors.Is(err, syscall.EBUSY) {
				t.Fatalf("%v, want EBUSY", err)
			}
			backedUp, next := backups(t, boards, sideID), ""
			for name, data := range backedUp {
				if data == string(board) {
					next = name
				}
			}
			if _, err := os.Stat(sideFile); len(backedUp) != 2 || next == "" || backedUp[sideID+".json"] != "another file" || !os.IsNotExist(err) {
				t.Fatalf("backups %v (the board's file in the store: %v), want the other file and the board's", backedUp, err)
			}
			standalone := then == "its bytes written again where it was"
			if standalone {
				git("worktree", "remove", side)
				if err := os.Mkdir(side, 0o755); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(sideFile, board, 0o644); err != nil {
					t.Fatal(err)
				}
			} else if err := os.Link(filepath.Join(boards, BackupFolder, next), sideFile); err != nil {
				t.Fatal(err)
			}

			busy = false
			// The opening that finishes the run, then one after it.
			for opening := range 2 {
				l, err := New(boards, time.Hour, nil).Loading(repoID, commonDir, adoptedAt)
				if err == nil {
					err = l.Commit()
				}
				if err != nil {
					t.Fatalf("opening %d: %v", opening, err)
				}
				if got := backups(t, boards, sideID); !reflect.DeepEqual(got, backedUp) {
					t.Errorf("opening %d: backups %v, want %v", opening, got, backedUp)
				}
				data, err := os.ReadFile(sideFile)
				if standalone && (err != nil || !bytes.Equal(data, board)) {
					t.Errorf("opening %d moved the standalone board (%v)", opening, err)
				}
				if !standalone && !os.IsNotExist(err) {
					t.Errorf("opening %d left the board's file in the store (%v)", opening, err)
				}
			}
			if runs := ledgerRuns(t, boards); len(runs) != 2 {
				t.Errorf("ledger runs %v, want the earlier run and the merge's", runs)
			}
			if _, err := os.Stat(New(boards, time.Hour, nil).pendingPath(repoID)); !os.IsNotExist(err) {
				t.Errorf("the finished run is still pending: %v", err)
			}
			if left := temporaries(t, boards); len(left) != 0 {
				t.Errorf("left %v", left)
			}
		})
	}
}

// The review of the folder boards a repository's board takes in left `{"runs":[null]}` as the
// ledger once an opening failed on the folder board's move (EBUSY): the next opening took it for a
// ledger, moved the folder board's file, wrote the ledger anew and removed the pending run. Every
// run of a ledger is a run's report as the app decodes one: a ledger holding anything else fails
// the opening before anything is written or moved, in this easld and the next, the store as it
// was, and once the ledger is one again, the next opening finishes the run.
func TestALedgerHoldingARunThatIsntOneMovesNothing(t *testing.T) {
	edited := func(edit func(runs []any) []any) string {
		t.Helper()
		var ledger map[string]any
		if err := json.Unmarshal([]byte(earlierRun), &ledger); err != nil {
			t.Fatal(err)
		}
		ledger["runs"] = edit(ledger["runs"].([]any))
		data, err := json.Marshal(ledger)
		if err != nil {
			t.Fatal(err)
		}
		return string(data)
	}
	run := func(edit func(run map[string]any)) string {
		return edited(func(runs []any) []any { edit(runs[0].(map[string]any)); return runs })
	}
	// repo is a run of the app's for a repository, a legacy board's optionals null, edited.
	repo := func(edit func(repo, legacy map[string]any)) string {
		return run(func(run map[string]any) {
			legacy := map[string]any{"board": "brd_y", "root": "/y", "label": "y", "branch": nil, "anchor": "worktree", "worktree": "/y",
				"worktreeLive": false, "temporary": false, "status": "merged", "objectsBefore": 1, "objectsAfter": 2, "region": nil,
				"offset": []any{0.0, 0.0}, "unanchored": []any{}}
			r := map[string]any{"board": "brd_x", "root": "/x", "commonDir": "/x/.git", "objectsBefore": 0, "objectsAfter": 2,
				"legacy": []any{legacy}, "keyRenames": []any{map[string]any{"object": "obj_a", "board": "brd_y", "from": "k", "to": "k@y"}}}
			edit(r, legacy)
			run["repos"] = []any{r}
		})
	}
	// A ledger of such a run is one: every opening below goes on with it.
	accepted := repo(func(_, _ map[string]any) {})
	for name, held := range map[string]string{
		"a null run":                     `{"runs":[null]}`,
		"a number for a run":             `{"runs":[42]}`,
		"an empty run":                   `{"runs":[{}]}`,
		"a null run after a run":         edited(func(runs []any) []any { return append(runs, nil) }),
		"a run without its date":         run(func(r map[string]any) { delete(r, "ranAt") }),
		"a date without its time":        run(func(r map[string]any) { r["ranAt"] = "2026-09-01" }),
		"a date to the millisecond":      run(func(r map[string]any) { r["ranAt"] = "2026-09-01T12:00:00.000Z" }),
		"a dry run that isn't a boolean": run(func(r map[string]any) { r["dryRun"] = "false" }),
		"null repositories":              run(func(r map[string]any) { r["repos"] = nil }),
		"a null repository":              run(func(r map[string]any) { r["repos"] = []any{nil} }),
		"a null board that isn't git":    run(func(r map[string]any) { r["nonGit"] = []any{nil} }),
		"null unresolved boards":         run(func(r map[string]any) { r["unresolved"] = nil }),
		"a repository without legacy":    repo(func(r, _ map[string]any) { delete(r, "legacy") }),
		"a count of half an object":      repo(func(r, _ map[string]any) { r["objectsAfter"] = 1.5 }),
		"a key rename without its key":   repo(func(r, _ map[string]any) { r["keyRenames"] = []any{map[string]any{"object": "obj_a"}} }),
		"a null legacy board":            repo(func(r, _ map[string]any) { r["legacy"] = []any{nil} }),
		"a legacy board without status":  repo(func(_, l map[string]any) { delete(l, "status") }),
		"a legacy board's branch number": repo(func(_, l map[string]any) { l["branch"] = 1 }),
		"a legacy board's offset string": repo(func(_, l map[string]any) { l["offset"] = "0,0" }),
	} {
		t.Run(name, func(t *testing.T) { refusesLedger(t, held, accepted) })
	}
}

// refusesLedger: a store whose opening failed on the folder board's move (interrupt), its ledger
// then held: its next openings fail, in this easld and the next, every file as it was and nothing
// backed up; once the ledger is accepted, the next opening finishes the run.
func refusesLedger(t *testing.T, held, accepted string) {
	t.Helper()
	r := interrupt(t, "move")
	r.busy = false
	if err := os.WriteFile(r.ledger, []byte(held), 0o644); err != nil {
		t.Fatal(err)
	}
	files := []string{r.folderFile, r.repoFile, r.pending, r.ledger}
	var kept [][]byte
	for _, file := range files {
		data, err := os.ReadFile(file)
		if err != nil {
			t.Fatal(err)
		}
		kept = append(kept, data)
	}
	for _, fresh := range []bool{false, true} {
		if fresh {
			r.s = New(r.boards, time.Hour, nil)
		}
		if err := r.commit(); err == nil {
			t.Fatalf("finished the run with the ledger %s", held)
		}
		for i, file := range files {
			if data, err := os.ReadFile(file); err != nil || !bytes.Equal(data, kept[i]) {
				t.Errorf("%s changed (%v)", file, err)
			}
		}
		if got := backups(t, r.boards, r.folderID); len(got) != 0 {
			t.Errorf("backed up %v", got)
		}
		if left := temporaries(t, r.boards); len(left) != 0 || r.s.loaded[r.repoID] {
			t.Errorf("left %v, loaded %v", left, r.s.loaded[r.repoID])
		}
	}
	if err := os.WriteFile(r.ledger, []byte(accepted), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := r.commit(); err != nil {
		t.Fatal(err)
	}
	r.recorded(t)
}

// The review of the folder boards a repository's board takes in edited the pending run an opening
// left once the folder board's move failed (EBUSY): with its backup named
// `<board>-not-a-timestamp.json`, the next opening moved the folder board's file there; with its
// legacy board's root another directory's, it recorded that root; and with its legacy board's id
// an id no directory has, it dropped the run as stale. Later, a backup numbered 1, which easld
// never names one (its numbers start at 2), and a region or an offset given a board of no objects,
// which no merge gives one, were taken for runs easld wrote. A pending run that names a backup by
// a name easld never gives, a legacy board whose id isn't one or isn't its root's, or a merged
// board moved where a merge doesn't move it, or not moved where it does, fails the opening before
// anything decides it stale, in this easld and the next, the pending run and the store as they
// were; once it is as easld wrote it, the next opening finishes it.
func TestAnImpossiblePendingRunFailsTheOpeningAndIsKept(t *testing.T) {
	repo := func(p map[string]any) map[string]any {
		return p["run"].(map[string]any)["repos"].([]any)[0].(map[string]any)
	}
	legacy := func(p map[string]any) map[string]any { return repo(p)["legacy"].([]any)[0].(map[string]any) }
	move := func(p map[string]any) map[string]any { return p["moves"].([]any)[0].(map[string]any) }
	// renamed is a file's path or name with the name changed.
	renamed := func(file any, name string) string { return filepath.Join(filepath.Dir(file.(string)), name) }
	// backup is the folder board's backup named name, `<id>` the folder board's id and `<repo>` the
	// repository board's.
	backup := func(name string) func(*interrupted, map[string]any) {
		return func(r *interrupted, p map[string]any) {
			m := move(p)
			m["target"] = renamed(m["target"], strings.NewReplacer("<id>", r.folderID, "<repo>", r.repoID).Replace(name))
		}
	}
	// board is the folder board named id throughout the run, its root as it was.
	board := func(id string) func(*interrupted, map[string]any) {
		return func(_ *interrupted, p map[string]any) {
			legacy(p)["board"] = id
			m := move(p)
			m["board"], m["source"], m["target"] = id, renamed(m["source"], id+".json"), renamed(m["target"], id+".json")
		}
	}
	for name, edit := range map[string]func(r *interrupted, p map[string]any){
		"a backup's seconds not a number":      backup("<id>-not-a-timestamp.json"),
		"a backup's seconds with a zero first": backup("<id>-01.json"),
		"a backup's seconds negative":          backup("<id>--1.json"),
		"a backup's seconds signed":            backup("<id>-+1.json"),
		"a backup's seconds missing":           backup("<id>-.json"),
		"a backup numbered 0":                  backup("<id>-1-0.json"),
		"a backup numbered 1":                  backup("<id>-1-1.json"),
		"a backup's number with a zero first":  backup("<id>-1-02.json"),
		"a backup's number missing":            backup("<id>--1-.json"),
		"a backup numbered twice":              backup("<id>-1-2-3.json"),
		"a backup that isn't a board's file":   backup("<id>.json.bak"),
		"a backup named for another board":     backup("<repo>.json"),
		"a legacy root another folder's":       func(_ *interrupted, p map[string]any) { legacy(p)["root"] = "/elsewhere" },
		"a legacy root that isn't absolute":    func(_ *interrupted, p map[string]any) { legacy(p)["root"] = "repo/sub" },
		"a legacy board id no board has":       board("brd_not-a-board-id!"),
		"another folder's legacy board":        board(PathID("/elsewhere")),
		"a negative count of runs":             func(_ *interrupted, p map[string]any) { p["runsBefore"] = -1 },
		"a count of half a run":                func(_ *interrupted, p map[string]any) { p["runsBefore"] = 0.5 },
		// The folder board, of an object, is the first of the main checkout's, merged into no board.
		"a region given a board of no objects": func(_ *interrupted, p map[string]any) {
			l := legacy(p)
			l["objectsBefore"], l["objectsAfter"], l["region"], l["offset"] = 0, 1, "obj_region", []any{0, 0}
		},
		"an offset given a board of no objects": func(_ *interrupted, p map[string]any) {
			l := legacy(p)
			l["objectsBefore"], l["objectsAfter"], l["offset"] = 0, 0, []any{0, 0}
			repo(p)["objectsAfter"] = 0
		},
		"an offset given the board placed first": func(_ *interrupted, p map[string]any) { legacy(p)["offset"] = []any{10, 20} },
		"no offset for a board a merge moves":    func(_ *interrupted, p map[string]any) { legacy(p)["anchor"] = "worktree" },
	} {
		t.Run(name, func(t *testing.T) {
			r := interrupt(t, "move")
			original, err := os.ReadFile(r.pending)
			if err != nil {
				t.Fatal(err)
			}
			var p map[string]any
			if err := json.Unmarshal(original, &p); err != nil {
				t.Fatal(err)
			}
			edit(r, p)
			edited, err := json.Marshal(p)
			if err != nil {
				t.Fatal(err)
			}
			refusesPending(t, r, original, edited)
		})
	}
}

// The review of the folder boards a repository's board takes in named a member of the pending run
// an opening left twice: easld never writes one so, yet a decoder keeps the last of them alone. A
// pending run in which an object names a member twice fails the opening, in this easld and the
// next, the pending run and the store as they were; once it is as easld wrote it, the next opening
// finishes it.
func TestAPendingRunNamingAMemberTwiceFailsTheOpeningAndIsKept(t *testing.T) {
	for name, twice := range map[string][2]string{
		"its count of runs": {`"runsBefore" :`, `"runsBefore" : 7, "runsBefore" :`},
		"a move's backup":   {`"target" :`, `"target" : "elsewhere.json", "target" :`},
	} {
		t.Run(name, func(t *testing.T) {
			r := interrupt(t, "move")
			original, err := os.ReadFile(r.pending)
			if err != nil {
				t.Fatal(err)
			}
			if !bytes.Contains(original, []byte(twice[0])) {
				t.Fatalf("the pending run %s names no %s", original, twice[0])
			}
			refusesPending(t, r, original, bytes.Replace(original, []byte(twice[0]), []byte(twice[1]), 1))
		})
	}
}

// refusesPending: a store whose opening failed on the folder board's move (interrupt), its pending
// run, original, then edited: its next openings fail, in this easld and the next, every file as it
// was and nothing backed up; once the pending run is original again, the next opening finishes it.
func refusesPending(t *testing.T, r *interrupted, original, edited []byte) {
	t.Helper()
	if err := os.WriteFile(r.pending, edited, 0o644); err != nil {
		t.Fatal(err)
	}
	files := []string{r.pending, r.folderFile, r.repoFile, r.ledger}
	var kept [][]byte
	for _, file := range files {
		data, err := os.ReadFile(file)
		if err != nil {
			t.Fatal(err)
		}
		kept = append(kept, data)
	}
	r.busy = false
	for _, fresh := range []bool{false, true} {
		if fresh {
			r.s = New(r.boards, time.Hour, nil)
		}
		if err := r.commit(); err == nil {
			t.Fatalf("opened with the pending run %s", edited)
		}
		for i, file := range files {
			if data, err := os.ReadFile(file); err != nil || !bytes.Equal(data, kept[i]) {
				t.Errorf("%s changed (%v)", file, err)
			}
		}
		if entries, err := os.ReadDir(filepath.Join(r.boards, BackupFolder)); err != nil || len(entries) != 2 {
			t.Errorf("the backup folder holds %v (%v), want the ledger and the pending run", entries, err)
		}
		if left := temporaries(t, r.boards); len(left) != 0 || r.s.loaded[r.repoID] {
			t.Errorf("left %v, loaded %v", left, r.s.loaded[r.repoID])
		}
	}
	if err := os.WriteFile(r.pending, original, 0o644); err != nil {
		t.Fatal(err)
	}
	if err := r.commit(); err != nil {
		t.Fatal(err)
	}
	r.recorded(t)
}

// The review of the folder boards a repository's board takes in made three openings in one
// second each back up a folder board's file that came back (alreadyMerged): three backups, but
// two runs in the ledger, the third taken for the second, which it was like in every field; a run
// finished once the ledger's rename had failed was taken for the earlier one like it too. Every
// run is recorded: a run is taken for one the ledger holds only once its pending file has
// outlived the ledger's write, and then the ledger holds it once.
func TestEveryRunOfOneSecondIsRecordedOnce(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := repository(t, repo)
	repoID, folderID := RepoID(commonDir), PathID(repo)
	ledger := filepath.Join(boards, BackupFolder, LedgerFile)
	pending := New(boards, time.Hour, nil).pendingPath(repoID)
	// busy fails the ledger's rename (EBUSY); journal is the pending run as the rename found it.
	busy, journal := false, []byte(nil)
	rename = func(from, to string) error {
		if to == ledger {
			if busy {
				return &os.LinkError{Op: "rename", Old: from, New: to, Err: syscall.EBUSY}
			}
			journal, _ = os.ReadFile(pending)
		}
		return os.Rename(from, to)
	}
	t.Cleanup(func() { rename = os.Rename })
	var files []string
	back := func(i int) {
		t.Helper()
		stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(repo), Revision: 1,
			Objects: []model.Object{adoptedObject(fmt.Sprintf("obj_%d", i), model.Note, 0, map[string]any{"markdown": fmt.Sprint(i)})}})
		data, err := os.ReadFile(filepath.Join(boards, folderID+".json"))
		if err != nil {
			t.Fatal(err)
		}
		files = append(files, string(data))
	}
	// Every opening is in the same second (adoptedAt).
	for i := range 3 {
		back(i)
		opened(t, New(boards, time.Hour, nil), repoID, commonDir)
	}
	if runs := ledgerRuns(t, boards); len(runs) != 3 {
		t.Fatalf("%d runs in the ledger, want the 3 openings'", len(runs))
	}

	// A fourth fails on the ledger's rename; the next opening finishes its run.
	back(3)
	busy = true
	l, err := New(boards, time.Hour, nil).Loading(repoID, commonDir, adoptedAt)
	if err != nil {
		t.Fatal(err)
	}
	if err := l.Commit(); !errors.Is(err, syscall.EBUSY) {
		t.Fatalf("%v, want EBUSY", err)
	}
	busy = false
	opened(t, New(boards, time.Hour, nil), repoID, commonDir)
	if runs := ledgerRuns(t, boards); len(runs) != 4 {
		t.Fatalf("%d runs in the ledger, want the 4 openings'", len(runs))
	}
	recorded, err := os.ReadFile(ledger)
	if err != nil {
		t.Fatal(err)
	}

	// That opening stopped once the ledger was in place, before its pending run went: the next
	// opening finishes the run and records nothing again.
	if journal == nil {
		t.Fatal("the run wasn't pending as the ledger was put in place")
	}
	if err := os.WriteFile(pending, journal, 0o644); err != nil {
		t.Fatal(err)
	}
	opened(t, New(boards, time.Hour, nil), repoID, commonDir)
	if data, err := os.ReadFile(ledger); err != nil || !bytes.Equal(data, recorded) {
		t.Errorf("the ledger is now %s (%v), want the 4 runs it held", data, err)
	}
	if _, err := os.Stat(pending); !os.IsNotExist(err) {
		t.Errorf("the finished run is still pending: %v", err)
	}
	var kept []string
	for _, data := range backups(t, boards, folderID) {
		kept = append(kept, data)
	}
	slices.Sort(kept)
	slices.Sort(files)
	if !slices.Equal(kept, files) {
		t.Errorf("the backups hold %d files, want each of the %d the store held", len(kept), len(files))
	}
}

// The review of the folder boards a repository's board takes in started easld again with --home
// a symbolic link to the home whose opening had failed on the ledger's rename (EBUSY): the
// pending run named the files it moves by the home's first spelling, and every opening failed
// until easld ran with that spelling again. A pending run names its files by their names in the
// store, and the store that opens finishes it, however its folder is spelled.
func TestAPendingRunIsFinishedWhateverSpellingOfItsStoreOpens(t *testing.T) {
	for _, through := range []string{"the link", "the folder"} {
		t.Run("finished through "+through, func(t *testing.T) {
			dir := t.TempDir()
			repo := filepath.Join(dir, "repo")
			commonDir := repository(t, repo)
			sub := filepath.Join(repo, "sub")
			r := &interrupted{boards: filepath.Join(dir, "boards"), commonDir: commonDir, repoID: RepoID(commonDir), folderID: PathID(sub)}
			r.repoFile, r.folderFile = filepath.Join(r.boards, r.repoID+".json"), filepath.Join(r.boards, r.folderID+".json")
			r.ledger = filepath.Join(r.boards, BackupFolder, LedgerFile)
			stored(t, r.boards, &Snapshot{ID: r.folderID, Root: Standardized(sub), Revision: 1,
				Objects: []model.Object{adoptedObject("obj_folder", model.Note, 0, map[string]any{"markdown": "folder"})}})
			if err := os.MkdirAll(filepath.Dir(r.ledger), 0o755); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(r.ledger, []byte(earlierRun), 0o644); err != nil {
				t.Fatal(err)
			}
			alias := filepath.Join(dir, "home-link")
			if err := os.Symlink(r.boards, alias); err != nil {
				t.Fatal(err)
			}
			first, then := alias, r.boards
			if through == "the link" {
				first, then = r.boards, alias
			}
			r.pending = New(r.boards, time.Hour, nil).pendingPath(r.repoID)
			busy := true
			failRename(t, &busy, func(_, to string) bool { return filepath.Base(to) == LedgerFile })
			for i, store := range []string{first, then} {
				r.s = New(store, time.Hour, nil)
				err := r.commit()
				if i == 0 && !errors.Is(err, syscall.EBUSY) {
					t.Fatalf("%v, want EBUSY", err)
				}
				if i == 1 && err != nil {
					t.Fatal(err)
				}
				busy = false
			}
			r.recorded(t)
		})
	}
}

// contents is what each of files holds; nil for one that isn't there.
func contents(t *testing.T, files []string) [][]byte {
	t.Helper()
	held := make([][]byte, len(files))
	for i, file := range files {
		data, err := os.ReadFile(file)
		if err != nil && !errors.Is(err, fs.ErrNotExist) {
			t.Fatal(err)
		}
		held[i] = data
	}
	return held
}

// restore puts each of files back as held (contents), leaving one that holds it already as it is
// (the same file): written, or removed when it wasn't there.
func restore(t *testing.T, files []string, held [][]byte) {
	t.Helper()
	for i, data := range contents(t, files) {
		if bytes.Equal(data, held[i]) && (data == nil) == (held[i] == nil) {
			continue
		}
		err := os.Remove(files[i])
		if held[i] != nil {
			err = os.WriteFile(files[i], held[i], 0o644)
		}
		if err != nil && !errors.Is(err, fs.ErrNotExist) {
			t.Fatal(err)
		}
	}
}

// The review of the folder boards a repository's board takes in found another file at the backup's
// name an opening chose for a linked worktree's board, and failed the link of the board's file to
// the next name once the opening had written that name to its pending run; easld stopped, the
// worktree was removed and the board's bytes saved again where its file was, the standalone board
// of the directory made again outside git. The next opening moved that file to the backup folder,
// its bytes the ones the run read, and the standalone board opened empty. The pending run names the
// file it read by its device, inode and ctime as well as its bytes: a file made at its name since
// stays, in this easld and the next, its bytes the same or not, whether it was saved as a new file
// renamed over the one read or written once that was removed (when it may take its inode).
func TestAFileMadeWhereTheFileReadWasStaysThoughItHoldsTheSameBytes(t *testing.T) {
	for _, made := range []string{"saved over it", "written once it was removed"} {
		t.Run(made, func(t *testing.T) {
			dir := t.TempDir()
			repo, boards, side := filepath.Join(dir, "repo"), filepath.Join(dir, "boards"), filepath.Join(dir, "side")
			commonDir := repository(t, repo)
			git := func(args ...string) {
				t.Helper()
				if out, err := exec.Command("git", append([]string{"-C", repo}, args...)...).CombinedOutput(); err != nil {
					t.Fatalf("git %v: %v\n%s", args, err, out)
				}
			}
			git("worktree", "add", "-q", "-b", "side", side)
			repoID, sideID := RepoID(commonDir), PathID(side)
			sideFile := filepath.Join(boards, sideID+".json")
			stored(t, boards, &Snapshot{ID: sideID, Root: Standardized(side), Revision: 1,
				Objects: []model.Object{adoptedObject("obj_side", model.Note, 0, map[string]any{"markdown": "side"})}})
			board, err := os.ReadFile(sideFile)
			if err != nil {
				t.Fatal(err)
			}
			read := identity(t, sideFile)
			ledger := filepath.Join(boards, BackupFolder, LedgerFile)
			if err := os.MkdirAll(filepath.Dir(ledger), 0o755); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(ledger, []byte(earlierRun), 0o644); err != nil {
				t.Fatal(err)
			}
			taken := filepath.Join(boards, BackupFolder, sideID+".json")
			if err := os.WriteFile(taken, []byte("another file"), 0o644); err != nil {
				t.Fatal(err)
			}
			// The board's file is linked to the name another file has, then fails to link to the next.
			busy := true
			failRename(t, &busy, func(from, to string) bool { return from == sideFile && to != taken })
			l, err := New(boards, time.Hour, nil).Loading(repoID, commonDir, adoptedAt)
			if err != nil {
				t.Fatal(err)
			}
			if err := l.Commit(); !errors.Is(err, syscall.EBUSY) {
				t.Fatalf("%v, want EBUSY", err)
			}
			pending := New(boards, time.Hour, nil).pendingPath(repoID)
			if data, err := os.ReadFile(pending); err != nil || !bytes.Contains(data, fmt.Appendf(nil, `"%s-%d.json"`, sideID, adoptedAt.Unix())) {
				t.Fatalf("the pending run doesn't name the next backup (%v):\n%s", err, data)
			}
			backedUp := map[string]string{sideID + ".json": "another file"}
			if got := backups(t, boards, sideID); !reflect.DeepEqual(got, backedUp) {
				t.Fatalf("backups %v, want the other file alone", got)
			}

			git("worktree", "remove", side)
			if err := os.Mkdir(side, 0o755); err != nil {
				t.Fatal(err)
			}
			// The standalone board's file, its bytes the ones the run read, where the board's was.
			if made == "saved over it" {
				// As a save writes a file: a new file renamed over it.
				if err := writeAtomic(sideFile, board); err != nil {
					t.Fatal(err)
				}
				if identity(t, sideFile) == read {
					t.Fatalf("the file saved is the file read, %v", read)
				}
			} else {
				// Past a tick of the clock that stamps a file's changes, so that the new file's ctime
				// isn't the old one's, whether or not it takes its inode.
				time.Sleep(50 * time.Millisecond)
				if err := os.Remove(sideFile); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(sideFile, board, 0o644); err != nil {
					t.Fatal(err)
				}
			}
			now := identity(t, sideFile)
			busy = false
			for opening := range 2 {
				s := New(boards, time.Hour, nil)
				l, err := s.Loading(repoID, commonDir, adoptedAt)
				if err == nil {
					err = l.Commit()
				}
				if err != nil {
					t.Fatalf("opening %d: %v", opening, err)
				}
				if data, err := os.ReadFile(sideFile); err != nil || !bytes.Equal(data, board) || identity(t, sideFile) != now {
					t.Fatalf("opening %d moved the standalone board's file (%v)", opening, err)
				}
				if got := backups(t, boards, sideID); !reflect.DeepEqual(got, backedUp) {
					t.Errorf("opening %d: backups %v, want the other file alone", opening, got)
				}
				if got := readStored(t, s, sideID); len(got.Objects) != 1 || got.Objects[0].ID != "obj_side" {
					t.Errorf("opening %d: the standalone board holds %v", opening, got.Objects)
				}
			}
			if runs := ledgerRuns(t, boards); len(runs) != 2 {
				t.Errorf("ledger runs %v, want the earlier run and the merge's", runs)
			}
			if _, err := os.Stat(pending); !os.IsNotExist(err) {
				t.Errorf("the finished run is still pending: %v", err)
			}
		})
	}
}

// The review of the folder boards a repository's board takes in made every fsync of
// pre-repo-migration fail (EIO) once an opening had failed on the folder board's move: the next
// opening linked the file into the backup folder and failed on the sync, and the one after took
// the link for done and unlinked the file from the store, the link never synced. Every try syncs
// the backup folder once the file is linked there, whichever try linked it, and the file leaves
// the store only once that sync succeeds, in this easld or the next.
func TestAFileLeavesTheStoreOnlyOnceItsLinkIsSynced(t *testing.T) {
	r := interrupt(t, "move")
	backupsDir := filepath.Join(r.boards, BackupFolder)
	target := filepath.Join(backupsDir, r.folderID+".json")
	failing := true
	fsync = func(f *os.File) error {
		if _, err := os.Stat(target); failing && f.Name() == backupsDir && err == nil {
			return &os.PathError{Op: "sync", Path: f.Name(), Err: syscall.EIO}
		}
		return f.Sync()
	}
	t.Cleanup(func() { fsync = (*os.File).Sync })
	r.busy = false
	for try := range 3 {
		if try == 2 {
			r.s = New(r.boards, time.Hour, nil)
		}
		if err := r.commit(); !errors.Is(err, syscall.EIO) {
			t.Fatalf("try %d: %v, want EIO", try, err)
		}
		in, err := os.Lstat(r.folderFile)
		if err != nil {
			t.Fatalf("try %d unlinked the file from the store: %v", try, err)
		}
		if linked, err := os.Lstat(target); err != nil || !os.SameFile(in, linked) {
			t.Errorf("try %d: the backup isn't the file linked (%v)", try, err)
		}
		if data, err := os.ReadFile(r.ledger); err != nil || string(data) != earlierRun {
			t.Errorf("try %d wrote the ledger (%v)", try, err)
		}
		if _, err := os.Stat(r.pending); err != nil || r.s.loaded[r.repoID] {
			t.Errorf("try %d: the run isn't pending (%v), loaded %v", try, err, r.s.loaded[r.repoID])
		}
	}
	failing = false
	if err := r.commit(); err != nil {
		t.Fatal(err)
	}
	r.recorded(t)
}

// The review of the folder boards a repository's board takes in put, once an opening had failed on
// the folder board's move (EBUSY), a symbolic link to the folder board's file at the name its
// pending run backs the file up to: the next opening took the link for the file linked there,
// unlinked the file from the store and recorded the run, its backup a link to nothing. A symbolic
// link is never a backup: the file goes to the first name no file has, and the link stays as it
// was.
func TestASymbolicLinkAtABackupsNameIsNoBackup(t *testing.T) {
	r := interrupt(t, "move")
	board, err := os.ReadFile(r.folderFile)
	if err != nil {
		t.Fatal(err)
	}
	backupsDir := filepath.Join(r.boards, BackupFolder)
	link, to := filepath.Join(backupsDir, r.folderID+".json"), filepath.Join("..", r.folderID+".json")
	if err := os.Symlink(to, link); err != nil {
		t.Fatal(err)
	}
	r.busy = false
	if err := r.commit(); err != nil {
		t.Fatal(err)
	}
	if got, err := os.Readlink(link); err != nil || got != to {
		t.Errorf("the link is now %q (%v), want %q", got, err, to)
	}
	if _, err := os.Lstat(r.folderFile); !os.IsNotExist(err) {
		t.Errorf("the folder board's file is still in the store: %v", err)
	}
	next := filepath.Join(backupsDir, fmt.Sprintf("%s-%d.json", r.folderID, adoptedAt.Unix()))
	if info, err := os.Lstat(next); err != nil || !info.Mode().IsRegular() {
		t.Fatalf("the folder board's file isn't backed up at the next name: %v", err)
	}
	if data, err := os.ReadFile(next); err != nil || !bytes.Equal(data, board) {
		t.Errorf("the backup holds %s (%v)", data, err)
	}
	if _, err := os.Stat(r.pending); !os.IsNotExist(err) {
		t.Errorf("the finished run is still pending: %v", err)
	}
	if runs := ledgerRuns(t, r.boards); len(runs) != 2 {
		t.Errorf("ledger runs %v, want the earlier run and the merge's", runs)
	}
}

// The review of the folder boards a repository's board takes in made a folder board's file in the
// store a relative symbolic link to the board's bytes: the opening took the board in and moved the
// link to the backup folder, where it points at nothing. A folder board behind a symbolic link
// isn't taken in, nor moved by a pending run whose file it has become since: the link and the
// file it points at stay where they are.
func TestAFolderBoardBehindASymbolicLinkStaysWhereItIs(t *testing.T) {
	// behind is the file at path moved into the folder real beside it, path a relative link to it.
	behind := func(t *testing.T, path string) (to, real string) {
		t.Helper()
		to = filepath.Join("real", filepath.Base(path))
		real = filepath.Join(filepath.Dir(path), to)
		if err := os.MkdirAll(filepath.Dir(real), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.Rename(path, real); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink(to, path); err != nil {
			t.Fatal(err)
		}
		return to, real
	}
	// kept: the link at path still points at to, the file it points at still holds board, and no
	// backup of board id was made.
	kept := func(t *testing.T, boards, id, path, to, real string, board []byte) {
		t.Helper()
		if got, err := os.Readlink(path); err != nil || got != to {
			t.Errorf("the link is now %q (%v), want %q", got, err, to)
		}
		if data, err := os.ReadFile(real); err != nil || !bytes.Equal(data, board) {
			t.Errorf("the board's file holds %s (%v)", data, err)
		}
		if found, err := filepath.Glob(filepath.Join(boards, BackupFolder, id+"*.json")); err != nil || len(found) != 0 {
			t.Errorf("backed up %v (%v)", found, err)
		}
	}
	t.Run("as its board is taken in", func(t *testing.T) {
		dir := t.TempDir()
		repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
		commonDir := repository(t, repo)
		repoID, folderID := RepoID(commonDir), PathID(repo)
		stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(repo), Revision: 1,
			Objects: []model.Object{adoptedObject("obj_kept", model.Note, 0, map[string]any{"markdown": "kept"})}})
		path := filepath.Join(boards, folderID+".json")
		board, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		to, real := behind(t, path)
		s := New(boards, time.Hour, nil)
		opened(t, s, repoID, commonDir)
		kept(t, boards, folderID, path, to, real, board)
		if got, err := s.Read(repoID); err != nil || got != nil && got.Repo != nil && slices.Contains(got.Repo.Merged, folderID) {
			t.Errorf("the folder board was taken in (%v)", err)
		}
	})
	t.Run("once its run is pending", func(t *testing.T) {
		r := interrupt(t, "move")
		board, err := os.ReadFile(r.folderFile)
		if err != nil {
			t.Fatal(err)
		}
		to, real := behind(t, r.folderFile)
		r.busy = false
		if err := r.commit(); err != nil {
			t.Fatal(err)
		}
		kept(t, r.boards, r.folderID, r.folderFile, to, real, board)
		if _, err := os.Stat(r.pending); !os.IsNotExist(err) {
			t.Errorf("the finished run is still pending: %v", err)
		}
		if runs := ledgerRuns(t, r.boards); len(runs) != 2 {
			t.Errorf("ledger runs %v, want the earlier run and the merge's", runs)
		}
	})
}

// The review of the folder boards a repository's board takes in edited the pending run an opening
// left once the folder board's move failed (EBUSY): counting 50 runs of the ledger before it, of a
// ledger of one run or none, a negative count of the repository board's objects, another
// repository's root, a board outside git or a worktree that wasn't live, it was taken for a run to
// finish, or, its board not listing the boards it took in, for a stale run to drop. A pending run
// that no opening could have written fails the opening before anything decides it stale, in this
// easld and the next, the pending run and the store as they were; once it is as easld wrote it,
// the next opening finishes it.
func TestAPendingRunNoOpeningWroteFailsTheOpeningAndIsKept(t *testing.T) {
	run := func(p map[string]any) map[string]any { return p["run"].(map[string]any) }
	repo := func(p map[string]any) map[string]any { return run(p)["repos"].([]any)[0].(map[string]any) }
	legacy := func(p map[string]any) map[string]any { return repo(p)["legacy"].([]any)[0].(map[string]any) }
	move := func(p map[string]any) map[string]any { return p["moves"].([]any)[0].(map[string]any) }
	count := func(m map[string]any, key string, by float64) { m[key] = m[key].(float64) + by }
	remove := func(t *testing.T, file string) {
		t.Helper()
		if err := os.Remove(file); err != nil {
			t.Fatal(err)
		}
	}
	for name, edit := range map[string]func(t *testing.T, r *interrupted, p map[string]any){
		"runs before it past the ledger's": func(_ *testing.T, _ *interrupted, p map[string]any) { p["runsBefore"] = 50 },
		"runs before it past a ledger of none": func(t *testing.T, r *interrupted, p map[string]any) {
			p["runsBefore"] = 50
			remove(t, r.ledger)
		},
		"a stale run's runs before it past the ledger's": func(t *testing.T, r *interrupted, p map[string]any) {
			p["runsBefore"] = 50
			// Its board, gone, doesn't list the boards it took in.
			remove(t, r.repoFile)
		},
		"a negative count of the repository's objects": func(_ *testing.T, _ *interrupted, p map[string]any) {
			count(repo(p), "objectsAfter", -1-repo(p)["objectsBefore"].(float64))
			repo(p)["objectsBefore"] = -1
		},
		"the repository's objects not those it merged": func(_ *testing.T, _ *interrupted, p map[string]any) { count(repo(p), "objectsAfter", 1) },
		"a merged board's objects not those it had": func(_ *testing.T, _ *interrupted, p map[string]any) {
			count(legacy(p), "objectsAfter", 3)
			count(repo(p), "objectsAfter", 3)
		},
		"another repository's root":         func(_ *testing.T, _ *interrupted, p map[string]any) { repo(p)["root"] = "/elsewhere" },
		"a board outside git":               func(_ *testing.T, _ *interrupted, p map[string]any) { run(p)["nonGit"] = []any{PathID("/elsewhere")} },
		"a worktree that isn't live":        func(_ *testing.T, _ *interrupted, p map[string]any) { legacy(p)["worktreeLive"] = false },
		"a worktree labelled after another": func(_ *testing.T, _ *interrupted, p map[string]any) { legacy(p)["label"] = "elsewhere" },
		"a worktree that isn't a path": func(_ *testing.T, _ *interrupted, p map[string]any) {
			legacy(p)["worktree"], legacy(p)["label"] = "repo", "repo"
		},
		"a move of no inode":        func(_ *testing.T, _ *interrupted, p map[string]any) { delete(move(p), "ino") },
		"a move changed at no time": func(_ *testing.T, _ *interrupted, p map[string]any) { delete(move(p), "ctime") },
		"an inode written as a double": func(_ *testing.T, _ *interrupted, p map[string]any) {
			move(p)["ino"] = json.Number(fmt.Sprintf("%.1f", move(p)["ino"]))
		},
	} {
		t.Run(name, func(t *testing.T) {
			r := interrupt(t, "move")
			files := []string{r.pending, r.folderFile, r.repoFile, r.ledger}
			original := contents(t, files)
			var p map[string]any
			if err := json.Unmarshal(original[0], &p); err != nil {
				t.Fatal(err)
			}
			edit(t, r, p)
			edited, err := json.Marshal(p)
			if err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(r.pending, edited, 0o644); err != nil {
				t.Fatal(err)
			}
			kept := contents(t, files)
			r.busy = false
			for _, fresh := range []bool{false, true} {
				if fresh {
					r.s = New(r.boards, time.Hour, nil)
				}
				if err := r.commit(); err == nil {
					t.Fatalf("opened with the pending run %s", edited)
				}
				for i, data := range contents(t, files) {
					if !bytes.Equal(data, kept[i]) || (data == nil) != (kept[i] == nil) {
						t.Errorf("%s changed", files[i])
					}
				}
				if got := backups(t, r.boards, r.folderID); len(got) != 0 {
					t.Errorf("backed up %v", got)
				}
				if left := temporaries(t, r.boards); len(left) != 0 || r.s.loaded[r.repoID] {
					t.Errorf("left %v, loaded %v", left, r.s.loaded[r.repoID])
				}
			}
			restore(t, files, original)
			if err := r.commit(); err != nil {
				t.Fatal(err)
			}
			r.recorded(t)
		})
	}
}

// The review of the folder boards a repository's board takes in made a repository board's pending
// run a symbolic link to nothing: the next opening took it for no pending run, took the folder
// board in and wrote its own pending run over the link; and a link to a pending run was finished,
// then removed. A pending run that isn't a regular file fails the opening, in this easld and the
// next, the link and the store as they were; once it is a file again, the next opening goes on.
func TestAPendingRunThatIsASymbolicLinkFailsTheOpeningAndIsKept(t *testing.T) {
	t.Run("to nothing", func(t *testing.T) {
		dir := t.TempDir()
		repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
		commonDir := repository(t, repo)
		repoID, folderID := RepoID(commonDir), PathID(repo)
		stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(repo), Revision: 1,
			Objects: []model.Object{adoptedObject("obj_kept", model.Note, 0, map[string]any{"markdown": "kept"})}})
		s := New(boards, time.Hour, nil)
		if err := os.MkdirAll(filepath.Join(boards, BackupFolder), 0o755); err != nil {
			t.Fatal(err)
		}
		link, nowhere := s.pendingPath(repoID), filepath.Join(dir, "nowhere.json")
		if err := os.Symlink(nowhere, link); err != nil {
			t.Fatal(err)
		}
		files := []string{s.Path(folderID), s.Path(repoID), filepath.Join(boards, BackupFolder, LedgerFile), nowhere}
		kept := contents(t, files)
		for _, fresh := range []bool{false, true} {
			if fresh {
				s = New(boards, time.Hour, nil)
			}
			l, err := s.Loading(repoID, commonDir, adoptedAt)
			if err == nil {
				err = l.Commit()
			}
			if err == nil {
				t.Fatal("opened with its pending run a link to nothing")
			}
			if got, err := os.Readlink(link); err != nil || got != nowhere {
				t.Errorf("the link is now %q (%v)", got, err)
			}
			if now := contents(t, files); !reflect.DeepEqual(now, kept) {
				t.Errorf("the store changed")
			}
		}
		if err := os.Remove(link); err != nil {
			t.Fatal(err)
		}
		opened(t, s, repoID, commonDir)
		if got := readStored(t, s, repoID); got.Repo == nil || !slices.Equal(got.Repo.Merged, []string{folderID}) {
			t.Errorf("the folder board wasn't taken in: %+v", got.Repo)
		}
	})
	t.Run("to a pending run", func(t *testing.T) {
		r := interrupt(t, "move")
		elsewhere := filepath.Join(filepath.Dir(r.boards), "elsewhere.pending.json")
		if err := os.Rename(r.pending, elsewhere); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink(elsewhere, r.pending); err != nil {
			t.Fatal(err)
		}
		files := []string{r.folderFile, r.repoFile, r.ledger, elsewhere}
		kept := contents(t, files)
		r.busy = false
		for _, fresh := range []bool{false, true} {
			if fresh {
				r.s = New(r.boards, time.Hour, nil)
			}
			if err := r.commit(); err == nil {
				t.Fatal("opened with its pending run a link")
			}
			if got, err := os.Readlink(r.pending); err != nil || got != elsewhere {
				t.Errorf("the link is now %q (%v)", got, err)
			}
			if now := contents(t, files); !reflect.DeepEqual(now, kept) {
				t.Errorf("the store changed")
			}
			if got := backups(t, r.boards, r.folderID); len(got) != 0 {
				t.Errorf("backed up %v", got)
			}
		}
		if err := os.Remove(r.pending); err != nil {
			t.Fatal(err)
		}
		if err := os.Rename(elsewhere, r.pending); err != nil {
			t.Fatal(err)
		}
		if err := r.commit(); err != nil {
			t.Fatal(err)
		}
		r.recorded(t)
	})
}

// The review of the folder boards a repository's board takes in wrote, before an opening finished
// a pending run, a ledger whose earlier run was dated `2026-09-01T00:00:00,1Z`, a comma before a
// fraction of a second, or with an offset of `+24:60`: neither is a date the app's decoder reads,
// yet the opening moved the folder board's file and wrote the ledger anew. A run's date is RFC
// 3339's date-time to the second, its offset within a day: any other fails the opening, every file
// as it was; a date with an offset within a day doesn't.
func TestALedgerRunDatedAsNoDecoderReadsMovesNothing(t *testing.T) {
	dated := func(at string) string {
		return strings.Replace(earlierRun, `"2026-09-01T12:00:00Z"`, fmt.Sprintf("%q", at), 1)
	}
	accepted := dated("2026-09-01T12:00:00-23:59")
	for _, at := range []string{
		"2026-09-01T00:00:00,1Z", "2026-09-01T12:00:00+24:60", "2026-09-01T12:00:00+24:00", "2026-09-01T12:00:00+00:60",
		"2026-09-01T12:00:00.1Z", "2026-09-01T12:00:00,1+01:00", "2026-09-01 12:00:00Z", "2026-09-01t12:00:00Z", "2026-09-01T12:00:00z",
		"2026-02-30T12:00:00Z", "2026-09-01T24:00:00Z", "2026-09-01T12:00:60Z", "+2026-09-01T12:00:00Z", "2026-09-01T12:00:00+0100",
	} {
		t.Run(at, func(t *testing.T) { refusesLedger(t, dated(at), accepted) })
	}
}

// The review of the folder boards a repository's board takes in found an opening that appended its
// run to the ledger rewrite what the ledger held: `9007199254740993` in a run's unresolved boards
// became `9007199254740992`, as a double holds it. Every run the ledger held, each key of it easld
// doesn't name, and each unresolved board the last run carries over is written as the ledger held
// it, to the byte, whatever number it holds.
func TestAppendingARunKeepsWhatTheLedgerHeldToTheByte(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := repository(t, repo)
	repoID, folderID := RepoID(commonDir), PathID(repo)
	stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(repo), Revision: 1,
		Objects: []model.Object{adoptedObject("obj_kept", model.Note, 0, map[string]any{"markdown": "kept"})}})
	held := `{
  "app" : {"count" : 9007199254740993, "ratio" : 1.0},
  "runs" : [
    {"dryRun":false,"kept":{"at":18446744073709551617,"by":"the app"},"nonGit":[],"ranAt":"2026-09-01T12:00:00Z","repos":[],"unresolved":[{"board":"brd_gone","objects":9007199254740993,"root":"/gone","seen":1e2}]},
    {
      "dryRun" : false,
      "kept" : 12345678901234567890,
      "nonGit" : [],
      "ranAt" : "2026-09-02T12:00:00+02:00",
      "repos" : [{"board":"brd_x","commonDir":"/x/.git","keyRenames":[],"legacy":[{"anchor":"worktree","board":"brd_y","extra":-0,"label":"y","objectsAfter":2,"objectsBefore":1,"root":"/y","status":"merged","temporary":false,"unanchored":[],"worktreeLive":true}],"objectsAfter":2,"objectsBefore":0,"root":"/x"}],
      "unresolved" : [
        {"board" : "brd_later", "note" : "\u00e9\/", "objects" : 1.0},
        {"board" : "brd_gone", "objects" : 9007199254740993, "root" : "/gone"},
        7
      ]
    }
  ]
}`
	ledger := filepath.Join(boards, BackupFolder, LedgerFile)
	if err := os.MkdirAll(filepath.Dir(ledger), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(ledger, []byte(held), 0o644); err != nil {
		t.Fatal(err)
	}
	opened(t, New(boards, time.Hour, nil), repoID, commonDir)
	data, err := os.ReadFile(ledger)
	if err != nil {
		t.Fatal(err)
	}
	var before, after map[string]json.RawMessage
	if err := json.Unmarshal([]byte(held), &before); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(data, &after); err != nil {
		t.Fatalf("ledger %s: %v", data, err)
	}
	if !bytes.Equal(after["app"], before["app"]) {
		t.Errorf("the ledger's key easld doesn't name is now %s, was %s", after["app"], before["app"])
	}
	var earlier, runs []json.RawMessage
	if err := json.Unmarshal(before["runs"], &earlier); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(after["runs"], &runs); err != nil || len(runs) != len(earlier)+1 {
		t.Fatalf("ledger runs %s (%v), want the %d it held and one more", after["runs"], err, len(earlier))
	}
	for i := range earlier {
		if !bytes.Equal(runs[i], earlier[i]) {
			t.Errorf("run %d is now\n%s\nwas\n%s", i, runs[i], earlier[i])
		}
	}
	var last, was map[string]json.RawMessage
	if err := json.Unmarshal(runs[len(runs)-1], &last); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(earlier[len(earlier)-1], &was); err != nil {
		t.Fatal(err)
	}
	var carried, left []json.RawMessage
	if err := json.Unmarshal(last["unresolved"], &carried); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(was["unresolved"], &left); err != nil {
		t.Fatal(err)
	}
	// Sorted by board, an entry naming none first.
	if want := []json.RawMessage{left[2], left[1], left[0]}; !reflect.DeepEqual(carried, want) {
		t.Errorf("the run carries over %s, want %s", carried, want)
	}
	if got := readStored(t, New(boards, time.Hour, nil), repoID); got.Repo == nil || !slices.Equal(got.Repo.Merged, []string{folderID}) {
		t.Errorf("the folder board wasn't taken in: %+v", got.Repo)
	}
}

// The review of the folder boards a repository's board takes in held a ledger naming a key easld
// doesn't name twice: an opening appended its run and wrote the ledger back with the second
// alone, the first lost. A ledger that names a key twice, which easld can't write back as it held
// it, fails the opening before anything moves, in this easld and the next, every file as it was;
// once each key is named once, the next opening finishes the run.
func TestALedgerNamingAKeyTwiceMovesNothing(t *testing.T) {
	for name, held := range map[string]string{
		"a key easld doesn't name": strings.Replace(earlierRun, `{"runs":`, `{"note":"first","note":"second","runs":`, 1),
		"its runs":                 strings.Replace(earlierRun, `{"runs":`, `{"runs":[],"runs":`, 1),
	} {
		t.Run(name, func(t *testing.T) { refusesLedger(t, held, earlierRun) })
	}
}

// The review of the folder boards a repository's board takes in made the ledger a symbolic link to
// a ledger elsewhere: an opening that finished a run wrote the ledger over the link, the ledger
// elsewhere left with one run and the store's with two. It made pre-repo-migration a symbolic
// link to a folder elsewhere: an opening moved the folder board's file and wrote the ledger into
// it. easld takes the ledger and the backup folder only as they are in the store: a ledger that is
// a symbolic link fails an opening that would read or write it, and a backup folder that is one
// fails the opening, in this easld and the next, the link, what it points at and the store as they
// were; once each is a file and a folder again, the next opening goes on.
func TestALedgerOrBackupFolderBehindASymbolicLinkMovesNothing(t *testing.T) {
	// refused: r's next openings, in this easld and the next, fail, link still pointing at to and
	// files as they were, nothing backed up; then mend makes the store as easld takes it.
	refused := func(t *testing.T, r *interrupted, link, to string, files []string, mend func()) {
		t.Helper()
		kept := contents(t, files)
		r.busy = false
		for _, fresh := range []bool{false, true} {
			if fresh {
				r.s = New(r.boards, time.Hour, nil)
			}
			if err := r.commit(); err == nil {
				t.Fatalf("finished the run through %s", link)
			}
			if got, err := os.Readlink(link); err != nil || got != to {
				t.Errorf("the link is now %q (%v), want %q", got, err, to)
			}
			if now := contents(t, files); !reflect.DeepEqual(now, kept) {
				t.Errorf("the store changed")
			}
			if got := backups(t, r.boards, r.folderID); len(got) != 0 {
				t.Errorf("backed up %v", got)
			}
			if left := temporaries(t, filepath.Dir(r.boards)); len(left) != 0 || r.s.loaded[r.repoID] {
				t.Errorf("left %v, loaded %v", left, r.s.loaded[r.repoID])
			}
		}
		mend()
		if err := r.commit(); err != nil {
			t.Fatal(err)
		}
		r.recorded(t)
	}
	// moved is the file at path moved to elsewhere, path a symbolic link to it; and what puts it
	// back.
	moved := func(t *testing.T, path, elsewhere string) func() {
		t.Helper()
		if err := os.Rename(path, elsewhere); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink(elsewhere, path); err != nil {
			t.Fatal(err)
		}
		return func() {
			if err := os.Remove(path); err != nil {
				t.Fatal(err)
			}
			if err := os.Rename(elsewhere, path); err != nil {
				t.Fatal(err)
			}
		}
	}
	t.Run("the ledger", func(t *testing.T) {
		r := interrupt(t, "move")
		elsewhere := filepath.Join(filepath.Dir(r.boards), "elsewhere.json")
		mend := moved(t, r.ledger, elsewhere)
		refused(t, r, r.ledger, elsewhere, []string{r.folderFile, r.repoFile, r.pending, elsewhere}, mend)
	})
	t.Run("the backup folder, its run pending", func(t *testing.T) {
		r := interrupt(t, "move")
		backupsDir, elsewhere := filepath.Join(r.boards, BackupFolder), filepath.Join(filepath.Dir(r.boards), "elsewhere")
		mend := moved(t, backupsDir, elsewhere)
		refused(t, r, backupsDir, elsewhere, []string{r.folderFile, r.repoFile, filepath.Join(elsewhere, r.repoID+pendingSuffix),
			filepath.Join(elsewhere, LedgerFile)}, mend)
	})
	t.Run("the backup folder, as a board is taken in", func(t *testing.T) {
		dir := t.TempDir()
		repo, boards, elsewhere := filepath.Join(dir, "repo"), filepath.Join(dir, "boards"), filepath.Join(dir, "elsewhere")
		commonDir := repository(t, repo)
		repoID, folderID := RepoID(commonDir), PathID(repo)
		stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(repo), Revision: 1,
			Objects: []model.Object{adoptedObject("obj_kept", model.Note, 0, map[string]any{"markdown": "kept"})}})
		if err := os.MkdirAll(elsewhere, 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(elsewhere, LedgerFile), []byte(earlierRun), 0o644); err != nil {
			t.Fatal(err)
		}
		backupsDir := filepath.Join(boards, BackupFolder)
		if err := os.Symlink(elsewhere, backupsDir); err != nil {
			t.Fatal(err)
		}
		files := []string{filepath.Join(boards, folderID+".json"), filepath.Join(boards, repoID+".json"), filepath.Join(elsewhere, LedgerFile)}
		kept := contents(t, files)
		for try := range 2 {
			s := New(boards, time.Hour, nil)
			l, err := s.Loading(repoID, commonDir, adoptedAt)
			if err == nil {
				err = l.Commit()
			}
			if err == nil {
				t.Fatalf("try %d took the folder board in through %s", try, backupsDir)
			}
			if got, err := os.Readlink(backupsDir); err != nil || got != elsewhere {
				t.Errorf("the link is now %q (%v)", got, err)
			}
			if now := contents(t, files); !reflect.DeepEqual(now, kept) {
				t.Errorf("try %d changed the store", try)
			}
			if entries, err := os.ReadDir(elsewhere); err != nil || len(entries) != 1 {
				t.Errorf("the folder the link points at holds %v (%v), want the ledger alone", entries, err)
			}
		}
		if err := os.Remove(backupsDir); err != nil {
			t.Fatal(err)
		}
		if err := os.Rename(elsewhere, backupsDir); err != nil {
			t.Fatal(err)
		}
		s := New(boards, time.Hour, nil)
		opened(t, s, repoID, commonDir)
		if got := readStored(t, s, repoID); got.Repo == nil || !slices.Equal(got.Repo.Merged, []string{folderID}) {
			t.Errorf("the folder board wasn't taken in: %+v", got.Repo)
		}
	})
}

// The review of the folder boards a repository's board takes in stopped an opening on the folder
// board's move (EBUSY), the store holding no ledger, then put a legacy per-branch board back in
// the store: two new easlds opened the repository board, the pending run, the folder board's file
// and the store as they were, the run never finished nor recorded. easld finishes a run by writing
// the ledger, which would tell the app its launch migration had run: in a store the app hasn't
// migrated, a pending run fails the opening, in each easld, every file as it was; once the legacy
// board is gone, the next opening finishes it.
func TestAPendingRunInAStoreTheAppHasntMigratedFailsTheOpening(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := repository(t, repo)
	sub := filepath.Join(repo, "sub")
	repoID, folderID, legacyID := RepoID(commonDir), PathID(sub), HashedID(commonDir+"\nmain")
	folderFile, legacyFile := filepath.Join(boards, folderID+".json"), filepath.Join(boards, legacyID+".json")
	stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(sub), Revision: 1,
		Objects: []model.Object{adoptedObject("obj_folder", model.Note, 0, map[string]any{"markdown": "folder"})}})
	busy := true
	failRename(t, &busy, func(from, _ string) bool { return from == folderFile })
	s := New(boards, time.Hour, nil)
	commit := func() error {
		l, err := s.Loading(repoID, commonDir, adoptedAt)
		if err != nil {
			return err
		}
		return l.Commit()
	}
	if err := commit(); !errors.Is(err, syscall.EBUSY) {
		t.Fatalf("%v, want EBUSY", err)
	}
	stored(t, boards, &Snapshot{ID: legacyID, Root: Standardized(repo), Revision: 1,
		Objects: []model.Object{adoptedObject("obj_legacy", model.Note, 0, map[string]any{"markdown": "legacy"})}})
	busy = false
	pending, ledger := s.pendingPath(repoID), filepath.Join(boards, BackupFolder, LedgerFile)
	files := []string{pending, folderFile, s.Path(repoID), legacyFile, ledger}
	kept := contents(t, files)
	if kept[0] == nil || kept[2] == nil || kept[4] != nil {
		t.Fatal("the opening that stopped left no pending run and board, or a ledger")
	}
	for try := range 2 {
		s = New(boards, time.Hour, nil)
		if err := commit(); err == nil {
			t.Fatalf("try %d opened the repository board, its pending run passed over", try)
		}
		if now := contents(t, files); !reflect.DeepEqual(now, kept) {
			t.Errorf("try %d changed the store", try)
		}
		if got := backups(t, boards, folderID); len(got) != 0 || s.loaded[repoID] {
			t.Errorf("try %d backed up %v, loaded %v", try, got, s.loaded[repoID])
		}
	}
	if err := os.Remove(legacyFile); err != nil {
		t.Fatal(err)
	}
	s = New(boards, time.Hour, nil)
	if err := commit(); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(folderFile); !os.IsNotExist(err) {
		t.Errorf("the folder board's file is still in the store: %v", err)
	}
	if got := backups(t, boards, folderID); len(got) != 1 {
		t.Errorf("backups %v, want the folder board's", got)
	}
	if _, err := os.Stat(pending); !os.IsNotExist(err) {
		t.Errorf("the finished run is still pending: %v", err)
	}
	if runs := ledgerRuns(t, boards); len(runs) != 1 {
		t.Errorf("ledger runs %v, want the merge's", runs)
	}
}

// The review of the folder boards a repository's board takes in watched the file a board file in
// the store links to: the repository board's opening opened and read it, as it read every board
// file in the store through any link before it told a link from a file, and a FIFO there would
// hold the opening until something wrote to it. The store's board files are opened only when they
// are regular files, never through a symbolic link: a FIFO, or a link to one, holds no opening,
// is never opened and is no board easld takes in. As the app reads through a link, easld can't
// tell such a file from a legacy per-branch board: with no ledger, it leaves the store to the
// app, as it does one that holds a legacy board.
func TestTheStoresScanOpensOnlyRegularFiles(t *testing.T) {
	for _, ledger := range []bool{true, false} {
		t.Run(fmt.Sprintf("a ledger %v", ledger), func(t *testing.T) {
			dir := t.TempDir()
			repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
			commonDir := repository(t, repo)
			repoID, folderID := RepoID(commonDir), PathID(repo)
			stored(t, boards, &Snapshot{ID: folderID, Root: Standardized(repo), Revision: 1,
				Objects: []model.Object{adoptedObject("obj_kept", model.Note, 0, map[string]any{"markdown": "kept"})}})
			if ledger {
				if err := os.MkdirAll(filepath.Join(boards, BackupFolder), 0o755); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(filepath.Join(boards, BackupFolder, LedgerFile), []byte(earlierRun), 0o644); err != nil {
					t.Fatal(err)
				}
			}
			fifo, behind, linked := filepath.Join(boards, "fifo.json"), filepath.Join(dir, "behind.json"), filepath.Join(boards, "linked.json")
			for _, path := range []string{fifo, behind} {
				if err := syscall.Mkfifo(path, 0o644); err != nil {
					t.Fatal(err)
				}
			}
			if err := os.Symlink(behind, linked); err != nil {
				t.Fatal(err)
			}
			s := New(boards, time.Hour, nil)
			done := make(chan error, 1)
			go func() {
				l, err := s.Loading(repoID, commonDir, adoptedAt)
				if err == nil {
					err = l.Commit()
				}
				done <- err
			}()
			select {
			case err := <-done:
				if err != nil {
					t.Fatal(err)
				}
			case <-time.After(10 * time.Second):
				// Let the opening go: each FIFO is opened for writing, and closed, until it returns.
				for waiting := true; waiting; {
					for _, path := range []string{fifo, behind} {
						if f, err := os.OpenFile(path, os.O_WRONLY|syscall.O_NONBLOCK, 0); err == nil {
							f.Close()
						}
					}
					select {
					case <-done:
						waiting = false
					case <-time.After(10 * time.Millisecond):
					}
				}
				t.Fatal("the opening waited on a FIFO in the store")
			}
			// Nothing has either FIFO open to read: opened for writing without waiting, it finds no
			// reader.
			for _, path := range []string{fifo, behind} {
				f, err := os.OpenFile(path, os.O_WRONLY|syscall.O_NONBLOCK, 0)
				if err == nil {
					f.Close()
				}
				if !errors.Is(err, syscall.ENXIO) {
					t.Errorf("%s has a reader (%v)", path, err)
				}
			}
			if info, err := os.Lstat(fifo); err != nil || info.Mode().Type() != fs.ModeNamedPipe {
				t.Errorf("the FIFO is now %v (%v)", info, err)
			}
			if got, err := os.Readlink(linked); err != nil || got != behind {
				t.Errorf("the link is now %q (%v)", got, err)
			}
			_, err := os.Stat(filepath.Join(boards, folderID+".json"))
			if ledger {
				if got := readStored(t, s, repoID); got.Repo == nil || !slices.Equal(got.Repo.Merged, []string{folderID}) {
					t.Errorf("the folder board wasn't taken in: %+v", got.Repo)
				}
				if !os.IsNotExist(err) {
					t.Errorf("the folder board's file is still in the store: %v", err)
				}
				return
			}
			if got, readErr := s.Read(repoID); err != nil || got != nil || readErr != nil {
				t.Errorf("the folder board was taken in into %v (%v, %v)", got, err, readErr)
			}
			if _, err := os.Lstat(filepath.Join(boards, BackupFolder, LedgerFile)); !os.IsNotExist(err) {
				t.Errorf("wrote a ledger: %v", err)
			}
		})
	}
}

// unmigrated is a repository whose opening stopped once its board was written, before the folder
// board left the store and the ledger was made: a pending run in a store with no ledger, and the
// files a later opening mustn't touch while the app's launch migration may still take a board in.
type unmigrated struct {
	s                                   *Store
	boards, commonDir, repoID, folderID string
	legacyID, pending, folderFile       string
	legacyFile, ledger, repoFile        string
	snapshot                            *Snapshot
	busy                                bool
	elsewhereID, elsewhereDir           string
}

func newUnmigrated(t *testing.T, stopped bool) *unmigrated {
	t.Helper()
	dir := t.TempDir()
	repo, other := filepath.Join(dir, "repo"), filepath.Join(dir, "other")
	u := &unmigrated{boards: filepath.Join(dir, "boards"), commonDir: repository(t, repo), busy: true}
	u.elsewhereDir = repository(t, other)
	u.elsewhereID = RepoID(u.elsewhereDir)
	sub := filepath.Join(repo, "sub")
	u.repoID, u.folderID, u.legacyID = RepoID(u.commonDir), PathID(sub), HashedID(u.commonDir+"\nmain")
	u.folderFile, u.legacyFile = filepath.Join(u.boards, u.folderID+".json"), filepath.Join(u.boards, u.legacyID+".json")
	u.repoFile, u.ledger = filepath.Join(u.boards, u.repoID+".json"), filepath.Join(u.boards, BackupFolder, LedgerFile)
	stored(t, u.boards, &Snapshot{ID: u.folderID, Root: Standardized(sub), Revision: 1,
		Objects: []model.Object{adoptedObject("obj_folder", model.Note, 0, map[string]any{"markdown": "folder"})}})
	u.snapshot = &Snapshot{ID: u.legacyID, Root: Standardized(repo), Revision: 1,
		Objects: []model.Object{adoptedObject("obj_legacy", model.Note, 0, map[string]any{"markdown": "legacy"})}}
	if stopped {
		failRename(t, &u.busy, func(from, _ string) bool { return from == u.folderFile })
		u.s = New(u.boards, time.Hour, nil)
		u.pending = u.s.pendingPath(u.repoID)
		if err := u.commit(); !errors.Is(err, syscall.EBUSY) {
			t.Fatalf("%v, want EBUSY", err)
		}
		u.busy = false
	}
	return u
}

func (u *unmigrated) commit() error {
	l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
	if err != nil {
		return err
	}
	return l.Commit()
}

// files are the store's files an opening that is refused leaves as they are.
func (u *unmigrated) files() []string {
	return []string{u.pending, u.folderFile, u.repoFile, u.legacyFile, u.ledger}
}

// refused: the opening fails, the files as they were, nothing backed up, no ledger made.
func (u *unmigrated) refused(t *testing.T, what string, kept [][]byte) {
	t.Helper()
	if err := u.commit(); err == nil {
		t.Fatalf("%s: opened the repository board", what)
	}
	if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
		t.Errorf("%s: changed the store", what)
	}
	if got := backups(t, u.boards, u.folderID); len(got) != 0 || u.s.loaded[u.repoID] {
		t.Errorf("%s: backed up %v, loaded %v", what, got, u.s.loaded[u.repoID])
	}
}

// finished: the opening goes on and takes the run to its end, the folder board backed up.
func (u *unmigrated) finished(t *testing.T, what string) {
	t.Helper()
	if err := u.commit(); err != nil {
		t.Fatalf("%s: %v", what, err)
	}
	if _, err := os.Stat(u.folderFile); !os.IsNotExist(err) {
		t.Errorf("%s: the folder board's file is still in the store: %v", what, err)
	}
	if got := backups(t, u.boards, u.folderID); len(got) != 1 {
		t.Errorf("%s: backups %v, want the folder board's", what, got)
	}
	if _, err := os.Stat(u.pending); u.pending != "" && !os.IsNotExist(err) {
		t.Errorf("%s: the finished run is still pending: %v", what, err)
	}
	if runs := ledgerRuns(t, u.boards); len(runs) != 1 {
		t.Errorf("%s: ledger runs %v, want the merge's", what, runs)
	}
}

// The review of the folder boards a repository's board takes in found the legacy boards of a store
// once, the first time a board of the store loaded, and trusted that scan for as long as easld
// ran: a pending run still refused for a legacy board gone from the store, and one restored after
// the scan was let finish, writing the ledger that tells the app its launch migration has run,
// its folder board moved, the legacy board never merged. Before the first ledger is written, in
// finishing a pending run or in taking a board in, the store is looked at as it is on disk then.
func TestTheFirstLedgerIsWrittenOnlyToAStoreThatHoldsNoLegacyBoardNow(t *testing.T) {
	t.Run("a legacy board removed since the scan lets the same easld finish the run", func(t *testing.T) {
		u := newUnmigrated(t, true)
		stored(t, u.boards, u.snapshot)
		u.s = New(u.boards, time.Hour, nil)
		kept := contents(t, u.files())
		u.refused(t, "legacy board stored", kept)
		if err := os.Remove(u.legacyFile); err != nil {
			t.Fatal(err)
		}
		u.finished(t, "legacy board removed")
	})
	t.Run("a legacy board restored since the scan stops the same easld", func(t *testing.T) {
		u := newUnmigrated(t, true)
		stored(t, u.boards, u.snapshot)
		kept := contents(t, u.files())
		// u.s scanned the store, empty of legacy boards, as its opening stopped.
		u.refused(t, "legacy board restored", kept)
		if err := os.Remove(u.legacyFile); err != nil {
			t.Fatal(err)
		}
		u.finished(t, "legacy board removed again")
	})
	t.Run("a scan another repository's opening made", func(t *testing.T) {
		u := newUnmigrated(t, true)
		u.s = New(u.boards, time.Hour, nil)
		opened(t, u.s, u.elsewhereID, u.elsewhereDir)
		stored(t, u.boards, u.snapshot)
		kept := contents(t, u.files())
		u.refused(t, "legacy board restored", kept)
		for _, file := range []string{u.pending, u.folderFile, u.repoFile} {
			if kept[slices.Index(u.files(), file)] == nil {
				t.Errorf("%s isn't kept", file)
			}
		}
	})
	t.Run("a board taken in for the first time, a legacy board restored since the scan", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		opened(t, u.s, u.elsewhereID, u.elsewhereDir)
		stored(t, u.boards, u.snapshot)
		kept := contents(t, u.files())
		if err := u.commit(); err != nil {
			t.Fatal(err)
		}
		if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
			t.Error("took the folder board in, or wrote a ledger, for the app to migrate the store first")
		}
		if got, err := u.s.Read(u.repoID); got != nil || err != nil {
			t.Errorf("the folder board was taken in into %+v (%v)", got, err)
		}
	})
	t.Run("a board taken in for the first time, a legacy board removed since the scan", func(t *testing.T) {
		u := newUnmigrated(t, false)
		stored(t, u.boards, u.snapshot)
		u.s = New(u.boards, time.Hour, nil)
		opened(t, u.s, u.elsewhereID, u.elsewhereDir)
		if err := os.Remove(u.legacyFile); err != nil {
			t.Fatal(err)
		}
		u.finished(t, "legacy board removed")
	})
}

// moved is a repository's linked worktree board whose folder leaves the repository (git worktree
// remove, the directory made again outside git) as an opening that goes on with its run backs the
// board's file up: the standalone board there keeps its name in the store.
func TestAFolderThatLeavesTheRepositoryBeforeItsFileIsUnlinkedKeepsItsName(t *testing.T) {
	leave := func(t *testing.T, r *interrupted) {
		t.Helper()
		if out, err := exec.Command("git", "-C", r.repo, "worktree", "remove", r.folder).CombinedOutput(); err != nil {
			t.Fatalf("git worktree remove: %v\n%s", err, out)
		}
		if err := os.Mkdir(r.folder, 0o755); err != nil {
			t.Fatal(err)
		}
	}
	for _, c := range []struct {
		name   string
		byATry bool
		// when the folder leaves: before the first link, or as the backup folder is synced.
		syncing bool
	}{
		{"before the file is linked", false, false},
		{"as the backup folder is synced, the file linked by this try", false, true},
		{"as the backup folder is synced, the file linked by an earlier try", true, true},
	} {
		t.Run(c.name, func(t *testing.T) {
			r := interruptAt(t, "move", true)
			r.busy = false
			board, err := os.ReadFile(r.folderFile)
			if err != nil {
				t.Fatal(err)
			}
			if c.byATry {
				stopLinked(t, r)
			}
			if c.syncing {
				backupsDir := filepath.Join(r.boards, BackupFolder)
				fsync = func(f *os.File) error {
					if f.Name() == backupsDir {
						fsync = (*os.File).Sync
						leave(t, r)
					}
					return f.Sync()
				}
				t.Cleanup(func() { fsync = (*os.File).Sync })
			} else {
				leave(t, r)
			}
			if err := r.commit(); err != nil {
				t.Fatal(err)
			}
			in, err := os.Lstat(r.folderFile)
			if err != nil {
				t.Fatalf("the board's file left the store: %v", err)
			}
			backup := filepath.Join(r.boards, BackupFolder, r.folderID+".json")
			if backedUp, err := os.Lstat(backup); err != nil || !os.SameFile(in, backedUp) {
				t.Errorf("the backup isn't the board's file (%v)", err)
			}
			if data, err := os.ReadFile(r.folderFile); err != nil || !bytes.Equal(data, board) {
				t.Errorf("the board's file holds %s (%v)", data, err)
			}
			if _, err := os.Stat(r.pending); !os.IsNotExist(err) {
				t.Errorf("the finished run is still pending: %v", err)
			}
			if runs := ledgerRuns(t, r.boards); len(runs) != 2 {
				t.Errorf("ledger runs %v, want the earlier run and the merge's", runs)
			}
		})
	}
}

// The review of the folder boards a repository's board takes in found a ledger's key that isn't
// text, a byte 0xff or a surrogate escape with no partner, read by a decoder as U+FFFD and written
// back as that, a different key, once the run's file had moved. A ledger naming such a key fails
// the opening before anything is staged or moved, in this easld and the next; once the ledger
// holds only keys that are text, the next opening finishes the run.
func TestALedgerKeyThatIsntTextMovesNothing(t *testing.T) {
	for name, key := range map[string]string{
		"a byte that isn't UTF-8":              "ext\xff",
		"a lone high surrogate":                `ext\uD800`,
		"a lone low surrogate":                 `\uDC00ext`,
		"a high surrogate before another unit": `\uD800\u0041`,
		"a low half before a high one":         `\uDC00\uD800`,
		"a high surrogate last":                `ext\uD83D`,
	} {
		t.Run(name, func(t *testing.T) {
			held := strings.Replace(earlierRun, `{"runs"`, `{"`+key+`":{"a":1,"a":2,"n":9007199254740993},"runs"`, 1)
			refusesLedger(t, held, earlierRun)
		})
	}
	t.Run("keys that are text are written back as they were", func(t *testing.T) {
		held := strings.Replace(earlierRun, `{"runs"`, "{\"ext\xe2\x82\xac \\uFFFD \\uD83D\\uDE00 \\\\uD800 \\u00e9\" : { \"a\":1,\"a\":2 , \"n\":9007199254740993 },\"runs\"", 1)
		r := interrupt(t, "move")
		r.busy = false
		if err := os.WriteFile(r.ledger, []byte(held), 0o644); err != nil {
			t.Fatal(err)
		}
		if err := r.commit(); err != nil {
			t.Fatal(err)
		}
		r.recorded(t)
		data, err := os.ReadFile(r.ledger)
		if err != nil {
			t.Fatal(err)
		}
		var ledger map[string]json.RawMessage
		if err := json.Unmarshal(data, &ledger); err != nil {
			t.Fatal(err)
		}
		const key = "ext\u20ac \uFFFD \U0001F600 \\uD800 \u00e9"
		if got := ledger[key]; string(got) != `{ "a":1,"a":2 , "n":9007199254740993 }` {
			t.Errorf("the key %q holds %s in %s", key, got, data)
		}
	})
}

// The review of the folder boards a repository's board takes in found the second before 1970 named
// a backup `<id>--1.json`, and, once another file took the name, `<id>--1-2.json`, which a pending
// run is refused for (a backup's seconds have no sign): the run, once interrupted, was never
// finished. The seconds before 1970 are 0 in a backup's name, which a pending run accepts.
func TestABackupNamedBeforeTheEpochIsOneAPendingRunAccepts(t *testing.T) {
	const id = "brd_x"
	for _, at := range []time.Time{time.Unix(-1, 0), time.Unix(-86400*365, 0), time.Unix(0, 0), adoptedAt} {
		for n := range 5 {
			if name := backupName(id, at, n); !isBackupName(name, id) {
				t.Errorf("at %v, backup %d is %q, which no pending run accepts", at, n, name)
			}
		}
	}
	dir := t.TempDir()
	repo, boards, side := filepath.Join(dir, "repo"), filepath.Join(dir, "boards"), filepath.Join(dir, "side")
	commonDir := repository(t, repo)
	if out, err := exec.Command("git", "-C", repo, "worktree", "add", "-q", "-b", "side", side).CombinedOutput(); err != nil {
		t.Fatalf("git worktree add: %v\n%s", err, out)
	}
	repoID, sideID := RepoID(commonDir), PathID(side)
	stored(t, boards, &Snapshot{ID: sideID, Root: Standardized(side), Revision: 1,
		Objects: []model.Object{adoptedObject("obj_side", model.Note, 0, map[string]any{"markdown": "side"})}})
	board, err := os.ReadFile(filepath.Join(boards, sideID+".json"))
	if err != nil {
		t.Fatal(err)
	}
	ledger := filepath.Join(boards, BackupFolder, LedgerFile)
	if err := os.MkdirAll(filepath.Dir(ledger), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(ledger, []byte(earlierRun), 0o644); err != nil {
		t.Fatal(err)
	}
	busy := true
	failRename(t, &busy, func(_, to string) bool { return to == ledger })
	before := time.Unix(-1, 0)
	l, err := New(boards, time.Hour, nil).Loading(repoID, commonDir, before)
	if err != nil {
		t.Fatal(err)
	}
	// Files take the names it would try first, so that its file goes to its third.
	taken := []string{backupName(sideID, before, 0), backupName(sideID, before, 1)}
	for _, name := range taken {
		if err := os.WriteFile(filepath.Join(boards, BackupFolder, name), []byte("another file"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	if err := l.Commit(); !errors.Is(err, syscall.EBUSY) {
		t.Fatalf("%v, want EBUSY", err)
	}
	third := backupName(sideID, before, 2)
	if data, err := os.ReadFile(filepath.Join(boards, BackupFolder, third)); err != nil || !bytes.Equal(data, board) {
		t.Fatalf("the file isn't backed up as %s (%v)", third, err)
	}
	busy = false
	l, err = New(boards, time.Hour, nil).Loading(repoID, commonDir, before)
	if err == nil {
		err = l.Commit()
	}
	if err != nil {
		t.Fatalf("the interrupted run can't be finished: %v", err)
	}
	if _, err := os.Stat(filepath.Join(boards, sideID+".json")); !os.IsNotExist(err) {
		t.Errorf("the file is still in the store: %v", err)
	}
	if got := backups(t, boards, sideID); len(got) != 3 {
		t.Errorf("backups %v, want the two other files and the board's", got)
	}
	if runs := ledgerRuns(t, boards); len(runs) != 2 {
		t.Errorf("ledger runs %v, want the earlier run and the merge's", runs)
	}
}

// The review of the folder boards a repository's board takes in found the repository board's own
// file a FIFO: opening the board waited for a writer, however carefully the scan of the store
// passed over one. A board file is read only if it is a regular file (readBoardFile), a symbolic
// link to a regular file still followed as it always was: a FIFO, or a link to one, fails the
// opening as a board easld can't read, and is neither waited on nor listed.
func TestTheRepositoryBoardsOwnFileIsReadOnlyIfItIsARegularFile(t *testing.T) {
	for _, kind := range []string{"a FIFO", "a symbolic link to a FIFO", "a symbolic link to a board"} {
		t.Run(kind, func(t *testing.T) {
			dir := t.TempDir()
			repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
			commonDir := repository(t, repo)
			repoID := RepoID(commonDir)
			file, behind := filepath.Join(boards, repoID+".json"), filepath.Join(dir, "behind.json")
			if err := os.MkdirAll(boards, 0o755); err != nil {
				t.Fatal(err)
			}
			switch kind {
			case "a FIFO":
				if err := syscall.Mkfifo(file, 0o644); err != nil {
					t.Fatal(err)
				}
			case "a symbolic link to a FIFO":
				if err := syscall.Mkfifo(behind, 0o644); err != nil {
					t.Fatal(err)
				}
				if err := os.Symlink(behind, file); err != nil {
					t.Fatal(err)
				}
			default:
				stored(t, dir, &Snapshot{ID: repoID, Root: CanonicalRoot(commonDir), Revision: 3})
				if err := os.Rename(filepath.Join(dir, repoID+".json"), behind); err != nil {
					t.Fatal(err)
				}
				if err := os.Symlink(behind, file); err != nil {
					t.Fatal(err)
				}
			}
			s := New(boards, time.Hour, nil)
			type result struct {
				snap *Snapshot
				err  error
			}
			done := make(chan result, 1)
			go func() {
				l, err := s.Loading(repoID, commonDir, adoptedAt)
				if err != nil {
					done <- result{nil, err}
					return
				}
				s.List()
				s.Snapshots()
				done <- result{l.Snapshot, l.Commit()}
			}()
			var got result
			select {
			case got = <-done:
			case <-time.After(10 * time.Second):
				// Let the opening go: each FIFO is opened for writing, and closed, until it returns.
				for waiting := true; waiting; {
					for _, path := range []string{file, behind} {
						if f, err := os.OpenFile(path, os.O_WRONLY|syscall.O_NONBLOCK, 0); err == nil {
							f.Close()
						}
					}
					select {
					case <-done:
						waiting = false
					case <-time.After(10 * time.Millisecond):
					}
				}
				t.Fatal("the opening waited on a FIFO")
			}
			if kind == "a symbolic link to a board" {
				if got.err != nil || got.snap == nil || got.snap.Revision != 3 {
					t.Errorf("the board behind the link opened as %+v (%v)", got.snap, got.err)
				}
				return
			}
			var unreadable *Unreadable
			if !errors.As(got.err, &unreadable) || !errors.Is(unreadable.Err, errNotRegular) {
				t.Errorf("opened as %+v (%v), want a board easld can't read", got.snap, got.err)
			}
		})
	}
}

// The review of the folder boards a repository's board takes in put a legacy board back in a
// store with no ledger once an opening had scanned the store, as it read again the folder board
// it took in: the opening took the scan it had just made for the store as it was, moved the
// folder board's file and wrote the first ledger, which tells the app its launch migration has
// run. Whether the store holds such a board is asked of the disk, by a scan of its own, before the
// first ledger is written: as the opening loads, when it then takes nothing in; as it commits,
// before anything is written or moved, when it fails, the store as it was; and once the files
// have moved, just before the ledger goes in place, when it fails with the run pending. Once the
// legacy board is gone, the next opening takes the board in, or finishes its run.
func TestALegacyBoardRestoredBeforeTheFirstLedgerStopsIt(t *testing.T) {
	// none: nothing taken in, written or made: the folder board's file as it was, no repository
	// board, no backup folder.
	none := func(t *testing.T, u *unmigrated, folder []byte) {
		t.Helper()
		if data, err := os.ReadFile(u.folderFile); err != nil || !bytes.Equal(data, folder) {
			t.Errorf("the folder board's file holds %s (%v)", data, err)
		}
		for _, file := range []string{u.repoFile, filepath.Join(u.boards, BackupFolder)} {
			if _, err := os.Lstat(file); !os.IsNotExist(err) {
				t.Errorf("%s was made (%v)", file, err)
			}
		}
	}
	removeLegacy := func(t *testing.T, u *unmigrated) {
		t.Helper()
		if err := os.Remove(u.legacyFile); err != nil {
			t.Fatal(err)
		}
	}
	t.Run("restored as the opening reads the board it takes in, once it has scanned the store", func(t *testing.T) {
		u := newUnmigrated(t, false)
		folder := contents(t, []string{u.folderFile})[0]
		opens := 0
		openFile = func(name string, flag int, perm fs.FileMode) (*os.File, error) {
			// The opening's scan of the store opens the folder board's file first; its merge, second.
			if name == u.folderFile {
				if opens++; opens == 2 {
					stored(t, u.boards, u.snapshot)
				}
			}
			return os.OpenFile(name, flag, perm)
		}
		t.Cleanup(func() { openFile = os.OpenFile })
		u.s = New(u.boards, time.Hour, nil)
		if err := u.commit(); err != nil {
			t.Fatal(err)
		}
		if opens < 2 {
			t.Fatalf("the folder board's file was opened %d times", opens)
		}
		none(t, u, folder)
		openFile = os.OpenFile
		removeLegacy(t, u)
		u.s = New(u.boards, time.Hour, nil)
		u.finished(t, "legacy board removed")
	})
	t.Run("restored between the opening's load and its commit", func(t *testing.T) {
		u := newUnmigrated(t, false)
		folder := contents(t, []string{u.folderFile})[0]
		u.s = New(u.boards, time.Hour, nil)
		l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
		if err != nil {
			t.Fatal(err)
		}
		if !l.Adopted {
			t.Fatal("the opening takes the folder board in")
		}
		stored(t, u.boards, u.snapshot)
		if err := l.Commit(); err == nil {
			t.Fatal("wrote the first ledger to a store holding a legacy board")
		}
		none(t, u, folder)
		if u.s.loaded[u.repoID] {
			t.Error("the board counts as loaded")
		}
		removeLegacy(t, u)
		u.finished(t, "legacy board removed")
	})
	t.Run("restored between the load and the commit of a pending run", func(t *testing.T) {
		u := newUnmigrated(t, true)
		u.s = New(u.boards, time.Hour, nil)
		files := []string{u.pending, u.folderFile, u.repoFile, u.ledger}
		kept := contents(t, files)
		l, err := u.s.Loading(u.repoID, u.commonDir, adoptedAt)
		if err != nil {
			t.Fatal(err)
		}
		stored(t, u.boards, u.snapshot)
		if err := l.Commit(); err == nil {
			t.Fatal("finished the run with the first ledger in a store holding a legacy board")
		}
		if now := contents(t, files); !reflect.DeepEqual(now, kept) {
			t.Error("changed the store")
		}
		if got := backups(t, u.boards, u.folderID); len(got) != 0 || u.s.loaded[u.repoID] {
			t.Errorf("backed up %v, loaded %v", got, u.s.loaded[u.repoID])
		}
		removeLegacy(t, u)
		u.finished(t, "legacy board removed")
	})
	t.Run("restored as the files move, before the first ledger goes in place", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		u.pending = u.s.pendingPath(u.repoID)
		backupsDir := filepath.Join(u.boards, BackupFolder)
		fsync = func(f *os.File) error {
			// The backup folder is synced once the folder board's file is linked into it.
			if _, err := os.Lstat(filepath.Join(backupsDir, u.folderID+".json")); err == nil && f.Name() == backupsDir {
				fsync = (*os.File).Sync
				stored(t, u.boards, u.snapshot)
			}
			return f.Sync()
		}
		t.Cleanup(func() { fsync = (*os.File).Sync })
		if err := u.commit(); err == nil {
			t.Fatal("wrote the first ledger to a store holding a legacy board")
		}
		if _, err := os.Lstat(u.ledger); !os.IsNotExist(err) {
			t.Errorf("wrote the first ledger (%v)", err)
		}
		if _, err := os.Stat(u.pending); err != nil {
			t.Errorf("the run isn't pending: %v", err)
		}
		if got := readStored(t, u.s, u.repoID); got.Repo == nil || !slices.Equal(got.Repo.Merged, []string{u.folderID}) {
			t.Errorf("the repository board doesn't list the folder board as merged: %+v", got.Repo)
		}
		if left := temporaries(t, u.boards); len(left) != 0 || u.s.loaded[u.repoID] {
			t.Errorf("left %v, loaded %v", left, u.s.loaded[u.repoID])
		}
		// The pending run waits while the legacy board is there, in this easld and the next.
		kept := contents(t, u.files())
		for _, fresh := range []bool{false, true} {
			if fresh {
				u.s = New(u.boards, time.Hour, nil)
			}
			if err := u.commit(); err == nil {
				t.Fatal("finished the run with the first ledger in a store holding a legacy board")
			}
			if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
				t.Error("changed the store")
			}
		}
		removeLegacy(t, u)
		u.finished(t, "legacy board removed")
	})
}

// The review of the folder boards a repository's board takes in read a folder board's file on ext4
// last changed at 1969-12-31 23:59:59 UTC, its change time -1000000000 ns, which the opening wrote
// to its pending run as it was: once the opening was interrupted, every opening after refused the
// run, its own easld's too, for a change time that wasn't positive. A file's device, inode and
// change time are any value of their types (a change time before 1970 negative, 0 one too): a
// pending run holding them is taken as easld wrote it, and one missing any of them, or holding
// null or anything but an integer as easld writes it, fails the opening, the pending run and the
// store as they were, until it is as easld wrote it.
func TestAPendingRunTakesAnyStampAFileHas(t *testing.T) {
	// stamped is the pending run data with its move's key (ctime, dev or ino) written as to, or
	// without it when to is "".
	stamped := func(t *testing.T, data []byte, key, to string) []byte {
		t.Helper()
		field := regexp.MustCompile(`\n *"` + key + `" : -?[0-9]+,`)
		loc := field.FindIndex(data)
		if loc == nil || len(field.FindAllIndex(data, -1)) != 1 {
			t.Fatalf("the pending run %s doesn't name one %s", data, key)
		}
		if to == "" {
			return slices.Concat(data[:loc[0]], data[loc[1]:])
		}
		return slices.Concat(data[:loc[0]], []byte("\n      \""+key+"\" : "+to+","), data[loc[1]:])
	}
	for _, c := range []struct{ key, to string }{
		{"ctime", "-1000000000"}, {"ctime", "-1"}, {"ctime", "0"}, {"ctime", "-9223372036854775808"}, {"ctime", "9223372036854775807"},
		{"dev", "0"}, {"dev", "18446744073709551615"}, {"ino", "0"}, {"ino", "18446744073709551615"},
	} {
		t.Run(c.key+" "+c.to, func(t *testing.T) {
			r := interrupt(t, "move")
			data, err := os.ReadFile(r.pending)
			if err != nil {
				t.Fatal(err)
			}
			edited := stamped(t, data, c.key, c.to)
			p, err := parsePending(edited, r.repoID, r.commonDir)
			if err != nil {
				t.Fatalf("the pending run isn't taken: %v", err)
			}
			m := p.moves[0]
			if got := map[string]string{"ctime": strconv.FormatInt(m.Ctime, 10), "dev": strconv.FormatUint(m.Dev, 10),
				"ino": strconv.FormatUint(m.Ino, 10)}[c.key]; got != c.to {
				t.Errorf("the run's move holds %s %s, want %s", c.key, got, c.to)
			}
			if err := os.WriteFile(r.pending, edited, 0o644); err != nil {
				t.Fatal(err)
			}
			r.busy = false
			r.s = New(r.boards, time.Hour, nil)
			if err := r.commit(); err != nil {
				t.Fatalf("a new easld refused the run: %v", err)
			}
			if _, err := os.Stat(r.pending); !os.IsNotExist(err) {
				t.Errorf("the finished run is still pending: %v", err)
			}
			if runs := ledgerRuns(t, r.boards); len(runs) != 2 {
				t.Errorf("ledger runs %v, want the earlier run and the merge's", runs)
			}
		})
	}
	for _, c := range []struct{ name, key, to string }{
		{"no change time", "ctime", ""},
		{"a null change time", "ctime", "null"},
		{"a change time written as text", "ctime", `"-1000000000"`},
		{"a change time of a fraction", "ctime", "-0.5"},
		{"a change time with an exponent", "ctime", "-1e9"},
		{"a change time written -0", "ctime", "-0"},
		{"a change time past an int64", "ctime", "-9223372036854775809"},
		{"a change time that is a boolean", "ctime", "false"},
		{"no device", "dev", ""},
		{"a null device", "dev", "null"},
		{"a negative device", "dev", "-1"},
		{"a device past a uint64", "dev", "18446744073709551616"},
		{"no inode", "ino", ""},
		{"a null inode", "ino", "null"},
		{"a negative inode", "ino", "-1"},
		{"an inode written 1.0", "ino", "1.0"},
	} {
		t.Run(c.name, func(t *testing.T) {
			r := interrupt(t, "move")
			original, err := os.ReadFile(r.pending)
			if err != nil {
				t.Fatal(err)
			}
			refusesPending(t, r, original, stamped(t, original, c.key, c.to))
		})
	}
}

// The review of the folder boards a repository's board takes in held a ledger with the key
// `"\uD83D\uDE00"`: an opening that appended its run wrote it back `"😀"`, the key the same, its
// bytes not. Each key of the ledger is written back spelled as the ledger spelled it, to the byte,
// as its value is, `runs` too; two spellings of one key are one key named twice, which fails the
// opening before anything moves.
func TestALedgerKeepsEachKeySpelledAsItWasWritten(t *testing.T) {
	runs := strings.TrimSuffix(strings.TrimPrefix(earlierRun, `{"runs":`), "}")
	// spelled is a key of a ledger, as written, and its value; value "" is runs'.
	type spelled struct{ lit, value string }
	for name, keys := range map[string][]spelled{
		"keys easld doesn't name": {{`"\uD83D\uDE00"`, `{"n" : 9007199254740993}`}, {`"a\u0062"`, `[1,2]`}, {`"\/x"`, `"y"`},
			{`"caf\u00e9"`, `true`}, {`"plain"`, `0`}, {`"runs"`, ""}},
		"its runs": {{`"r\u0075ns"`, ""}, {`"\ud83d\ude00"`, `1`}},
	} {
		t.Run(name, func(t *testing.T) {
			held, members := []string{}, map[string]any{}
			for _, k := range keys {
				var key string
				if err := json.Unmarshal([]byte(k.lit), &key); err != nil {
					t.Fatal(err)
				}
				value := k.value
				if value == "" {
					value = runs
				}
				held = append(held, k.lit+":"+value)
				members[key] = swiftjson.Raw(value)
			}
			r := interrupt(t, "move")
			r.busy = false
			if err := os.WriteFile(r.ledger, []byte("{"+strings.Join(held, ",")+"}"), 0o644); err != nil {
				t.Fatal(err)
			}
			if err := r.commit(); err != nil {
				t.Fatal(err)
			}
			r.recorded(t)
			data, err := os.ReadFile(r.ledger)
			if err != nil {
				t.Fatal(err)
			}
			var written map[string]json.RawMessage
			if err := json.Unmarshal(data, &written); err != nil {
				t.Fatal(err)
			}
			// The ledger as the app writes it, its runs as easld wrote them, but each key as it was
			// spelled.
			members["runs"] = swiftjson.Raw(written["runs"])
			want, err := swiftjson.Encode(members, true, false)
			if err != nil {
				t.Fatal(err)
			}
			for _, k := range keys {
				var key string
				if err := json.Unmarshal([]byte(k.lit), &key); err != nil {
					t.Fatal(err)
				}
				encoded, err := swiftjson.Encode(key, false, false)
				if err != nil {
					t.Fatal(err)
				}
				want = bytes.Replace(want, []byte("\n  "+string(encoded)+" : "), []byte("\n  "+k.lit+" : "), 1)
			}
			if !bytes.Equal(data, want) {
				t.Errorf("the ledger is\n%s\nwant\n%s", data, want)
			}
		})
	}
	for name, held := range map[string]string{
		"a key escaped and not":    `{"\uD83D\uDE00":1,"😀":2,"runs":` + runs + `}`,
		"a key escaped two ways":   `{"a\u0062":1,"\u0061b":2,"runs":` + runs + `}`,
		"its runs escaped and not": `{"r\u0075ns":[],"runs":` + runs + `}`,
	} {
		t.Run(name, func(t *testing.T) { refusesLedger(t, held, earlierRun) })
	}
}

// inUnicode is text in UTF-16 (a unit of 2 bytes) or UTF-32 (4), in order, its byte order mark
// first if bom.
func inUnicode(text []byte, unit int, order binary.AppendByteOrder, bom bool) []byte {
	var out []byte
	put := func(r rune) {
		if unit == 4 {
			out = order.AppendUint32(out, uint32(r))
			return
		}
		for _, u := range utf16.AppendRune(nil, r) {
			out = order.AppendUint16(out, u)
		}
	}
	if bom {
		put('\uFEFF')
	}
	for _, r := range string(text) {
		put(r)
	}
	return out
}

// withBOM is text, UTF-8, after its byte order mark.
func withBOM(text []byte) []byte { return slices.Concat([]byte{0xEF, 0xBB, 0xBF}, text) }

// withMember is the JSON object data with member m first, or last.
func withMember(data []byte, m string, last bool) []byte {
	data = bytes.TrimSpace(data)
	if last {
		return slices.Concat(data[:len(data)-1], []byte(","+m+"}"))
	}
	return slices.Concat([]byte("{"+m+","), data[1:])
}

// withTrailingComma is the JSON object data with a comma after its last member or, given key,
// after the last element of its member named key, a list of some.
func withTrailingComma(t *testing.T, data []byte, key string) []byte {
	t.Helper()
	data = bytes.TrimSpace(data)
	end := len(data) - 1
	if key != "" {
		d := json.NewDecoder(bytes.NewReader(data))
		if _, err := d.Token(); err != nil {
			t.Fatal(err)
		}
		for name := any(nil); name != key; {
			var value json.RawMessage
			var err error
			if name, err = d.Token(); err == nil {
				err = d.Decode(&value)
			}
			if err != nil {
				t.Fatalf("%s has no %s: %v", data, key, err)
			}
			end = int(d.InputOffset()) - 1
		}
		if data[end] != ']' || data[end-1] == '[' {
			t.Fatalf("%s's %s is no list of some", data, key)
		}
	}
	return slices.Concat(data[:end], []byte(","), data[end:])
}

// The review of the folder boards a repository's board takes in restored a legacy board in a store
// with no ledger, once another repository's opening had scanned it, saved as the app's JSONDecoder
// reads it but easld didn't: with a byte order mark, in UTF-16, or beside a `REPO` member, which
// easld took for its `repo`; and, once easld read those, with a comma after its last member or
// the last of its objects, or beside a member holding `"\q"`, which JSONDecoder reads as JSON
// though RFC 8259 doesn't. The opening of the repository holding a folder board moved that board
// and wrote the first ledger, which tells the app its launch migration has run: the legacy board
// was never merged. easld reads a board file as the app does, in each encoding JSONDecoder reads,
// as its scan reads JSON, each member named exactly so, and one that names its id, root or repo
// twice, which decoders read either way, as one it can't tell: each stops the first ledger, every
// file as it was; one it can't tell, which may hold the repository board, stops the opening of a
// repository board with no file of its own too. A file the app reads as no board doesn't: one in
// UTF-16 that is no board, and a legacy board JSONDecoder doesn't read, Foundation 6.1.3's: in
// UTF-32 little-endian after its own byte order mark, which Foundation takes for UTF-16's (a later
// review found easld read it, and withheld the folder board and the ledger for a board the app
// can't read), or in UTF-16 or UTF-32 holding a code unit that is no character's.
func TestALegacyBoardStopsTheFirstLedgerHoweverTheAppReadsIt(t *testing.T) {
	type spelling func(t *testing.T, u *unmigrated, data []byte) []byte
	spellings := map[string]spelling{
		"UTF-8 with its byte order mark": func(_ *testing.T, _ *unmigrated, data []byte) []byte { return withBOM(data) },
		"beside a REPO member": func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			return withMember(data, `"REPO":"archived"`, false)
		},
		"beside a Repo member": func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			return withMember(data, `"Repo":{"commonDir":"/elsewhere/.git"}`, true)
		},
		"beside an ID member naming a folder board": func(_ *testing.T, u *unmigrated, data []byte) []byte {
			return withMember(data, `"ID":"`+PathID(u.snapshot.Root)+`"`, true)
		},
		"naming its repo twice, null first": func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			return withMember(withMember(data, `"repo":null`, false), `"repo":{"commonDir":"/elsewhere/.git","worktrees":[]}`, true)
		},
		"naming its id twice": func(_ *testing.T, u *unmigrated, data []byte) []byte {
			return withMember(data, `"id":"`+PathID(u.snapshot.Root)+`"`, true)
		},
		"naming its repo twice, escaped once": func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			return withMember(withMember(data, `"repo":null`, false), `"r\u0065po":{"commonDir":"/elsewhere/.git","worktrees":[]}`, true)
		},
		"after a string holding a repo member's text": func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			return withMember(data, `"note":"\\\",\"repo\":{\"commonDir\":\"/elsewhere/.git\"},\"x\":[\"}]"`, false)
		},
	}
	// JSON JSONDecoder reads though RFC 8259 doesn't: a comma after a last member or element, and,
	// in a member nothing decodes, any escape, a control character, bytes that aren't UTF-8, any
	// run of a number's characters.
	lenient := map[string]spelling{
		"with a comma after its last member": func(t *testing.T, _ *unmigrated, data []byte) []byte {
			return withTrailingComma(t, data, "")
		},
		"with a comma after the last of its objects": func(t *testing.T, _ *unmigrated, data []byte) []byte {
			return withTrailingComma(t, data, "objects")
		},
		`beside a member holding "\q"`: func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			return withMember(data, `"note":"\q"`, true)
		},
	}
	for name, spell := range map[string]string{
		`"\u12XX"`: `"\u12XX"`,
		// The four bytes after \u are its escape's, the backslash among them: the quote after
		// them ends the string.
		`"\uaaa\"`:                               `"\uaaa\"`,
		"a control character":                    "\"a\x01b\"",
		"bytes that aren't UTF-8":                "\"\xff\xfe\"",
		"the number 1e+":                         `1e+`,
		"the number --01.e":                      `--01.e`,
		`a member named "\q" holding [1,]`:       `{"\q":[1,]}`,
		"lists nested 512 deep, the board's too": strings.Repeat("[", 511) + strings.Repeat("]", 511),
	} {
		spellings["beside a member holding "+name] = func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			return withMember(data, `"note":`+spell, true)
		}
	}
	encodings := map[string]func([]byte) []byte{"UTF-8 with its byte order mark": withBOM}
	for _, unit := range []int{2, 4} {
		for order, endian := range map[string]binary.AppendByteOrder{"little": binary.LittleEndian, "big": binary.BigEndian} {
			for _, bom := range []bool{false, true} {
				if unit == 4 && order == "little" && bom {
					// Foundation reads this as no board (unread, below).
					continue
				}
				encodings[fmt.Sprintf("UTF-%d %s-endian, its byte order mark %v", 8*unit, order, bom)] = func(text []byte) []byte {
					return inUnicode(text, unit, endian, bom)
				}
			}
		}
	}
	for name, encode := range encodings {
		spellings[name] = func(_ *testing.T, _ *unmigrated, data []byte) []byte { return encode(data) }
		for lenientName, spell := range lenient {
			spellings[lenientName+", in "+name] = func(t *testing.T, u *unmigrated, data []byte) []byte { return encode(spell(t, u, data)) }
		}
	}
	maps.Copy(spellings, lenient)
	// legacy is u with its legacy board stored, spelled, in a store another repository's opening
	// scanned with no legacy board in it.
	legacy := func(t *testing.T, spell spelling) *unmigrated {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		opened(t, u.s, u.elsewhereID, u.elsewhereDir)
		stored(t, u.boards, u.snapshot)
		data, err := os.ReadFile(u.legacyFile)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(u.legacyFile, spell(t, u, data), 0o644); err != nil {
			t.Fatal(err)
		}
		return u
	}
	for name, spell := range spellings {
		t.Run(name, func(t *testing.T) {
			u := legacy(t, spell)
			kept := contents(t, u.files())
			if err := u.commit(); strings.HasPrefix(name, "naming its ") {
				if !holding("can't tell whether " + filepath.Base(u.legacyFile))(err) {
					t.Fatalf("%v, not the refusal of a file easld can't tell", err)
				}
			} else if err != nil {
				t.Fatal(err)
			}
			if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
				t.Error("took the folder board in, or wrote a ledger, for the app to migrate the store first")
			}
			if got, err := u.s.Read(u.repoID); got != nil || err != nil {
				t.Errorf("the folder board was taken in into %+v (%v)", got, err)
			}
		})
	}
	t.Run("a file in UTF-16 that is no board", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		opened(t, u.s, u.elsewhereID, u.elsewhereDir)
		if err := os.WriteFile(filepath.Join(u.boards, "notes.json"), inUnicode([]byte(`{"notes":"kept"}`), 2, binary.LittleEndian, true), 0o644); err != nil {
			t.Fatal(err)
		}
		u.finished(t, "a file that is no board")
	})
	// JSONDecoder reads none of these, nor so the app's launch migration either.
	unread := map[string]spelling{
		"with two commas after its last member": func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			data = bytes.TrimSpace(data)
			return slices.Concat(data[:len(data)-1], []byte(",,}"))
		},
		"with a comma before its first member": func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			return slices.Concat([]byte("{,"), bytes.TrimSpace(data)[1:])
		},
		"beside a member holding lists nested 513 deep, the board's too": func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			return withMember(data, `"note":`+strings.Repeat("[", 512)+strings.Repeat("]", 512), true)
		},
		"its id holding bytes that aren't UTF-8": func(_ *testing.T, u *unmigrated, data []byte) []byte {
			return bytes.Replace(data, []byte(`"`+u.legacyID+`"`), []byte(`"`+u.legacyID+"\xff\""), 1)
		},
		`its id escaping "\uDC00"`: func(_ *testing.T, u *unmigrated, data []byte) []byte {
			return bytes.Replace(data, []byte(`"`+u.legacyID+`"`), []byte(`"`+u.legacyID+`\uDC00"`), 1)
		},
	}
	for name, key := range map[string]string{
		`"\q"`:                        `"\q"`,
		`"\uD800"`:                    `"\uD800"`,
		"in bytes that aren't UTF-8":  "\"\xff\"",
		"holding a control character": "\"a\x01\"",
	} {
		unread["beside a member named "+name] = func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			return withMember(data, key+`:1`, true)
		}
	}
	// Foundation 6.1.3 takes UTF-32 little-endian's own byte order mark, `FF FE 00 00`, for
	// UTF-16 little-endian's and a NUL, which no JSON text starts with; and reads no file in UTF-16
	// or UTF-32 holding a code unit that is no character's, a member nothing decodes holding it too.
	inUTF32LE := func(spell spelling) spelling {
		return func(t *testing.T, u *unmigrated, data []byte) []byte {
			return inUnicode(spell(t, u, data), 4, binary.LittleEndian, true)
		}
	}
	unread["in UTF-32 little-endian after its byte order mark"] = inUTF32LE(func(_ *testing.T, _ *unmigrated, data []byte) []byte { return data })
	for lenientName, spell := range lenient {
		unread[lenientName+", in UTF-32 little-endian after its byte order mark"] = inUTF32LE(spell)
	}
	for name, e := range map[string]struct {
		size    int
		snowman []byte // U+2603, which a member nothing decodes holds, in the encoding
		noChar  []byte // a unit that is no character's, put in its place
	}{
		"in UTF-16 holding a surrogate with no partner": {2, []byte{0x03, 0x26}, []byte{0x00, 0xD8}},
		"in UTF-16 holding a trailing surrogate first":  {2, []byte{0x03, 0x26}, []byte{0x00, 0xDC}},
		"in UTF-32 holding a unit past U+10FFFF":        {4, []byte{0x03, 0x26, 0, 0}, []byte{0, 0, 0x11, 0}},
		"in UTF-32 holding a surrogate":                 {4, []byte{0x03, 0x26, 0, 0}, []byte{0x00, 0xD8, 0, 0}},
	} {
		unread[name] = func(_ *testing.T, _ *unmigrated, data []byte) []byte {
			return bytes.Replace(inUnicode(withMember(data, `"note":"☃"`, true), e.size, binary.LittleEndian, false), e.snowman, e.noChar, 1)
		}
	}
	for name, spell := range unread {
		t.Run("a legacy board "+name+" is no board", func(t *testing.T) {
			u := legacy(t, spell)
			u.finished(t, name)
		})
	}
}

// The review of the folder boards a repository's board takes in saved a folder board, a note on
// it, in UTF-8 after its byte order mark, in UTF-16 or in UTF-32, which the app's JSONDecoder
// reads, the note and all: the repository's opening found the board, as the app does, but decoded
// the file's bytes as UTF-8, and the board opened without the note, the folder board's file left
// in the store with neither backup nor ledger. easld decodes a folder board as the app reads it,
// in its encoding and with a comma after the last member or element too, and takes it in: its
// backup holds the file's own bytes, and the ledger records it merged. A folder board the app reads
// but easld can't decode, one beside a member holding `"\q"`, fails the opening, every file as it
// was; one in a newer format than easld reads is left as it is.
func TestAFolderBoardIsTakenInAsTheAppReadsIt(t *testing.T) {
	spellings := map[string]func(t *testing.T, data []byte) []byte{
		"UTF-8 with its byte order mark": func(_ *testing.T, data []byte) []byte { return withBOM(data) },
		"with a comma after its last member": func(t *testing.T, data []byte) []byte {
			return withTrailingComma(t, data, "")
		},
		"with a comma after the last of its objects": func(t *testing.T, data []byte) []byte {
			return withTrailingComma(t, data, "objects")
		},
		"with a comma after the last of its objects, UTF-8 with its byte order mark": func(t *testing.T, data []byte) []byte {
			return withBOM(withTrailingComma(t, data, "objects"))
		},
		"with a comma after its last member, in UTF-16 little-endian after its byte order mark": func(t *testing.T, data []byte) []byte {
			return inUnicode(withTrailingComma(t, data, ""), 2, binary.LittleEndian, true)
		},
		"with a comma after the last of its objects, in UTF-32 big-endian": func(t *testing.T, data []byte) []byte {
			return inUnicode(withTrailingComma(t, data, "objects"), 4, binary.BigEndian, false)
		},
	}
	// Each encoding JSONDecoder reads but UTF-32 little-endian after its byte order mark, which
	// it takes for UTF-16's (jsonUTF8).
	for _, e := range []struct {
		unit  int
		order string
		bom   bool
	}{{2, "little", true}, {2, "little", false}, {2, "big", true}, {2, "big", false}, {4, "little", false}, {4, "big", true}, {4, "big", false}} {
		endian := map[string]binary.AppendByteOrder{"little": binary.LittleEndian, "big": binary.BigEndian}[e.order]
		spellings[fmt.Sprintf("UTF-%d %s-endian, its byte order mark %v", 8*e.unit, e.order, e.bom)] = func(_ *testing.T, data []byte) []byte {
			return inUnicode(data, e.unit, endian, e.bom)
		}
	}
	// spelled is u, its folder board's file spelled.
	spelled := func(t *testing.T, spell func(*testing.T, []byte) []byte) (*unmigrated, []byte) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		data, err := os.ReadFile(u.folderFile)
		if err != nil {
			t.Fatal(err)
		}
		data = spell(t, data)
		if err := os.WriteFile(u.folderFile, data, 0o644); err != nil {
			t.Fatal(err)
		}
		return u, data
	}
	for name, spell := range spellings {
		t.Run(name, func(t *testing.T) {
			u, data := spelled(t, spell)
			u.finished(t, name)
			if got := backups(t, u.boards, u.folderID); !reflect.DeepEqual(got, map[string]string{u.folderID + ".json": string(data)}) {
				t.Errorf("backups %q, want the folder board's file as it was", got)
			}
			got := readStored(t, u.s, u.repoID)
			if len(got.Objects) != 1 || got.Objects[0].ID != "obj_folder" || got.Objects[0].Props["markdown"] != "folder" ||
				got.Repo == nil || !slices.Equal(got.Repo.Merged, []string{u.folderID}) {
				t.Errorf("the repository board holds %+v, merged %+v, want the folder board's note", got.Objects, got.Repo)
			}
			ledger, err := os.ReadFile(u.ledger)
			var runs struct {
				Runs []struct {
					Repos []struct {
						Legacy []struct{ Board, Status string }
					}
				}
			}
			if err != nil || json.Unmarshal(ledger, &runs) != nil || len(runs.Runs) != 1 || len(runs.Runs[0].Repos) != 1 ||
				!reflect.DeepEqual(runs.Runs[0].Repos[0].Legacy, []struct{ Board, Status string }{{u.folderID, "merged"}}) {
				t.Errorf("ledger %s (%v), want the folder board merged", ledger, err)
			}
		})
	}
	t.Run(`beside a member holding "\q"`, func(t *testing.T) {
		u, _ := spelled(t, func(_ *testing.T, data []byte) []byte { return withMember(data, `"note":"\q"`, true) })
		kept := contents(t, u.files())
		var unreadable *Unreadable
		if err := u.commit(); !errors.As(err, &unreadable) || unreadable.Path != u.folderFile {
			t.Fatalf("%v, want the folder board unreadable", err)
		}
		if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
			t.Error("changed the store")
		}
		if got := backups(t, u.boards, u.folderID); len(got) != 0 || u.s.loaded[u.repoID] {
			t.Errorf("backed up %v, loaded %v", got, u.s.loaded[u.repoID])
		}
	})
	t.Run("in a newer format, holding what easld can't decode", func(t *testing.T) {
		u, _ := spelled(t, func(t *testing.T, data []byte) []byte {
			var board map[string]any
			if err := json.Unmarshal(data, &board); err != nil {
				t.Fatal(err)
			}
			board["format"] = Format + 1
			board["objects"].([]any)[0].(map[string]any)["type"] = "hologram"
			data, err := json.Marshal(board)
			if err != nil {
				t.Fatal(err)
			}
			return data
		})
		kept := contents(t, u.files())
		if err := u.commit(); err != nil {
			t.Fatal(err)
		}
		if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
			t.Error("took the folder board in, or wrote a ledger")
		}
	})
}

// The review of the folder boards a repository's board takes in wrote, in place of the branch of an
// interrupted run's legacy board in its pending run, an unpaired surrogate (`"\uD800"`), or a byte
// that isn't UTF-8 (0xff): both decoders read it as U+FFFD, and the opening finished the run, the
// ledger holding U+FFFD for the branch and the pending run gone. A pending run any string of which
// isn't text fails the opening, in this easld and the next, the pending run and the store as they
// were; once it is as easld wrote it, the next opening finishes it. Text escaped otherwise than
// easld writes it is the run as easld wrote it.
func TestAPendingRunHoldingWhatIsntTextFailsTheOpeningAndIsKept(t *testing.T) {
	const branch = `"branch" : "main"`
	pending := func(t *testing.T, r *interrupted) []byte {
		t.Helper()
		data, err := os.ReadFile(r.pending)
		if err != nil {
			t.Fatal(err)
		}
		if bytes.Count(data, []byte(branch)) != 1 {
			t.Fatalf("the pending run %s doesn't name one branch main", data)
		}
		return data
	}
	for name, to := range map[string]string{
		"an unpaired high surrogate":       `"\uD800"`,
		"an unpaired low surrogate":        `"\uDC00"`,
		"a high surrogate before another":  `"\uD800\uD800"`,
		"a high surrogate before a letter": `"ma\uD800in"`,
		"the halves of a pair reversed":    `"\uDE00\uD83D"`,
		"a byte that starts no UTF-8":      "\"\xff\"",
		"a sequence cut short":             "\"ma\xc3\"",
		"an overlong encoding":             "\"\xc0\xaf\"",
		"a surrogate in UTF-8":             "\"\xed\xa0\x80\"",
		"past U+10FFFF":                    "\"\xf4\x90\x80\x80\"",
	} {
		t.Run(name, func(t *testing.T) {
			r := interrupt(t, "move")
			original := pending(t, r)
			refusesPending(t, r, original, bytes.Replace(original, []byte(branch), []byte(`"branch" : `+to), 1))
		})
	}
	t.Run("text escaped otherwise", func(t *testing.T) {
		r := interrupt(t, "move")
		edited := bytes.Replace(pending(t, r), []byte(branch), []byte(`"branch" : "m\u0061in"`), 1)
		if err := os.WriteFile(r.pending, edited, 0o644); err != nil {
			t.Fatal(err)
		}
		r.busy = false
		if err := r.commit(); err != nil {
			t.Fatal(err)
		}
		r.recorded(t)
		if data, err := os.ReadFile(r.ledger); err != nil || !bytes.Contains(data, []byte(branch)) {
			t.Errorf("the ledger %s doesn't hold the branch main (%v)", data, err)
		}
	})
}

// The review of the folder boards a repository's board takes in restored a legacy board in a store
// with no ledger as an opening whose folder board conflicted committed, once it had looked for one
// and before its ledger went in place: the opening failed saying what its run wrote and moved
// stayed, its pending run with it, though a run of conflicts alone writes no pending run, nor the
// board, and moves nothing. It fails saying it left none, every file as it was, no pending run,
// ledger or staged ledger made; once the legacy board is gone, the next opening records the run.
func TestARunOfConflictsAloneStoppedBeforeTheFirstLedgerLeavesNoPendingRun(t *testing.T) {
	dir := t.TempDir()
	repo, boards := filepath.Join(dir, "repo"), filepath.Join(dir, "boards")
	commonDir := conflicting(t, repo, boards)
	repoID, folderID := RepoID(commonDir), PathID(repo)
	legacy := &Snapshot{ID: HashedID(commonDir + "\nmain"), Root: Standardized(repo), Revision: 1,
		Objects: []model.Object{adoptedObject("obj_legacy", model.Note, 0, map[string]any{"markdown": "legacy"})}}
	files := []string{filepath.Join(boards, repoID+".json"), filepath.Join(boards, folderID+".json")}
	kept := contents(t, files)
	s := New(boards, time.Hour, nil)
	l, err := s.Loading(repoID, commonDir, adoptedAt)
	if err != nil {
		t.Fatal(err)
	}
	// The commit's first look for a legacy board, once it has listed the store, opens the folder
	// board's file: the legacy board is restored then, for its look just before the ledger goes in
	// place to find.
	restored := false
	openFile = func(name string, flag int, perm fs.FileMode) (*os.File, error) {
		if name == files[1] && !restored {
			restored = true
			stored(t, boards, legacy)
		}
		return os.OpenFile(name, flag, perm)
	}
	t.Cleanup(func() { openFile = os.OpenFile })
	err = l.Commit()
	openFile = os.OpenFile
	if err == nil || !restored {
		t.Fatalf("wrote the first ledger to a store holding a legacy board (restored %v)", restored)
	}
	if msg := err.Error(); strings.Contains(msg, "its pending run with it") || !strings.Contains(msg, "left no pending run") {
		t.Errorf("the opening failed with %q, not that it left no pending run", msg)
	}
	for _, file := range []string{s.pendingPath(repoID), filepath.Join(boards, BackupFolder, LedgerFile)} {
		if _, err := os.Lstat(file); !os.IsNotExist(err) {
			t.Errorf("%s was made (%v)", file, err)
		}
	}
	if now := contents(t, files); !reflect.DeepEqual(now, kept) {
		t.Error("changed the boards' files")
	}
	if left := temporaries(t, boards); len(left) != 0 || s.loaded[repoID] {
		t.Errorf("left %v, loaded %v", left, s.loaded[repoID])
	}
	if err := os.Remove(filepath.Join(boards, legacy.ID+".json")); err != nil {
		t.Fatal(err)
	}
	opened(t, s, repoID, commonDir)
	if runs := ledgerRuns(t, boards); len(runs) != 1 || len(runs[0]) != 1 || runs[0][0].Board != folderID {
		t.Errorf("ledger runs %v, want the folder board's conflict", runs)
	}
}

// The review of the folder boards a repository's board takes in finished a pending run on fuse2fs
// mounted without use_ino, which numbers a name, not a file: the folder board's file, linked into
// the backup folder, wasn't reported as the file linked, and the opening went on and recorded the
// run, the file left in the store under both names. A backup that isn't reported as the file it
// links, or one that holds its bytes and isn't, fails the opening, in this easld and the next, both
// names and the run pending as they are, the ledger as it was; once the file system reports the
// link as the file, the next opening finishes the run.
func TestABackupNotReportedAsTheFileItLinksStopsTheRun(t *testing.T) {
	r := interrupt(t, "move")
	board, err := os.ReadFile(r.folderFile)
	if err != nil {
		t.Fatal(err)
	}
	target := filepath.Join(r.boards, BackupFolder, r.folderID+".json")
	// A link such a file system reports as another file holding its bytes, the file linked changed.
	link = func(from, to string) error {
		if err := os.Link(from, to); err != nil {
			return err
		}
		if err := os.Remove(to); err != nil {
			return err
		}
		return os.WriteFile(to, board, 0o644)
	}
	t.Cleanup(func() { link = os.Link })
	r.busy = false
	for try := range 3 {
		if try == 2 {
			r.s = New(r.boards, time.Hour, nil)
		}
		if err := r.commit(); err == nil {
			t.Fatalf("try %d recorded the run, the folder board's file left under both names", try)
		}
		if data, err := os.ReadFile(r.folderFile); err != nil || !bytes.Equal(data, board) {
			t.Fatalf("try %d moved the folder board's file (%v)", try, err)
		}
		if got := backups(t, r.boards, r.folderID); !reflect.DeepEqual(got, map[string]string{r.folderID + ".json": string(board)}) {
			t.Errorf("try %d: backups %v, want the one", try, got)
		}
		if data, err := os.ReadFile(r.ledger); err != nil || string(data) != earlierRun {
			t.Errorf("try %d wrote the ledger (%v)", try, err)
		}
		if _, err := os.Stat(r.pending); err != nil || r.s.loaded[r.repoID] {
			t.Errorf("try %d: the run isn't pending (%v), loaded %v", try, err, r.s.loaded[r.repoID])
		}
	}
	// The file system reports the link as the file now (use_ino).
	link = os.Link
	if err := os.Remove(target); err != nil {
		t.Fatal(err)
	}
	if err := os.Link(r.folderFile, target); err != nil {
		t.Fatal(err)
	}
	if err := r.commit(); err != nil {
		t.Fatal(err)
	}
	r.recorded(t)
}

// The review of the folder boards a repository's board takes in remounted with use_ino a fuse2fs
// store a try had linked the folder board's file into the backup folder of, without it: the file
// system numbered the file otherwise than the run had read it, and the opening took it for a file
// made where the file read was, recorded the run and left it in the store under both names. A file
// holding the bytes read, of another inode, that is the file at the backup's name too is the one a
// try linked: the opening unlinks it from the store and records the run. One whose backup holds its
// bytes but isn't reported as that file can't be told from the try's link: the opening fails, in
// this easld and the next, both names, the ledger and the run as they were.
func TestAFileNumberedAnewSinceItsRunReadItIsTheOneLinked(t *testing.T) {
	// renumbered is r's pending run naming its move's file by another inode than the file's.
	renumbered := func(t *testing.T, r *interrupted) []byte {
		t.Helper()
		data, err := os.ReadFile(r.pending)
		if err != nil {
			t.Fatal(err)
		}
		ino := regexp.MustCompile(`"ino" : ([0-9]+)`)
		held := ino.FindSubmatch(data)
		if held == nil || len(ino.FindAll(data, -1)) != 1 {
			t.Fatalf("the pending run %s doesn't name one inode", data)
		}
		n, err := strconv.ParseUint(string(held[1]), 10, 64)
		if err != nil {
			t.Fatal(err)
		}
		data = ino.ReplaceAll(data, fmt.Appendf(nil, `"ino" : %d`, n+1))
		if err := os.WriteFile(r.pending, data, 0o644); err != nil {
			t.Fatal(err)
		}
		return data
	}
	t.Run("linked at the backup's name", func(t *testing.T) {
		r := interrupt(t, "move")
		r.busy = false
		stopLinked(t, r)
		renumbered(t, r)
		if err := r.commit(); err != nil {
			t.Fatal(err)
		}
		r.recorded(t)
		if got := backups(t, r.boards, r.folderID); len(got) != 1 {
			t.Errorf("backups %v, want the one", got)
		}
	})
	t.Run("its bytes at the backup's name", func(t *testing.T) {
		r := interrupt(t, "move")
		r.busy = false
		board, err := os.ReadFile(r.folderFile)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(r.boards, BackupFolder, r.folderID+".json"), board, 0o644); err != nil {
			t.Fatal(err)
		}
		pending := renumbered(t, r)
		for _, fresh := range []bool{false, true} {
			if fresh {
				r.s = New(r.boards, time.Hour, nil)
			}
			if err := r.commit(); err == nil {
				t.Fatal("recorded the run, the folder board's file left under both names")
			}
			if data, err := os.ReadFile(r.folderFile); err != nil || !bytes.Equal(data, board) {
				t.Fatalf("moved the folder board's file (%v)", err)
			}
			if got := backups(t, r.boards, r.folderID); !reflect.DeepEqual(got, map[string]string{r.folderID + ".json": string(board)}) {
				t.Errorf("backups %v, want the one", got)
			}
			if data, err := os.ReadFile(r.ledger); err != nil || string(data) != earlierRun {
				t.Errorf("wrote the ledger (%v)", err)
			}
			if data, err := os.ReadFile(r.pending); err != nil || !bytes.Equal(data, pending) || r.s.loaded[r.repoID] {
				t.Errorf("the pending run is now %s (%v), loaded %v", data, err, r.s.loaded[r.repoID])
			}
		}
	})
}
