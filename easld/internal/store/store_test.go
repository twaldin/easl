package store

import (
	"encoding/json"
	"errors"
	"math"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// swiftBoard is a board file as BoardStore.encoder writes it (sortedKeys, ISO 8601 dates,
// escaped slashes), with every optional part present.
const swiftBoard = `{"aliases":{"reviewer":"obj_01J00000000000000TRM"},"attention":[{"earlierTurn":true,"message":"look at this","object":"obj_01J0000000000000NOTE","raisedAt":"2026-10-01T10:00:00Z","raisedBy":"obj_01J00000000000000TRM"}],"finalAnswers":{"obj_01J00000000000000TRM":"done: see src\/a.ts"},"format":2,"id":"brd_0123456789abcdef0123","lifecycleSeq":{"obj_01J00000000000000TRM|omp":42},"messages":{"obj_01J00000000000000TRM":[{"from":"obj_01J00000000000000TRM","id":"msg_01J000000000000001","mentions":[{"edited":false,"id":"men_01J000000000000002","label":"note Plan","stagedAt":"2026-10-01T09:41:00Z","target":{"kind":"code","lines":{"end":7,"start":5},"object":"obj_01J0000000000000NOTE","path":"src\/app.ts"}}],"queuedAt":"2026-10-01T09:42:00Z","text":"Check the key in src\/a.ts.","when":"now"},{"id":"msg_01J000000000000002","label":"machine-watch","mentions":[],"queuedAt":"2026-10-01T09:43:00Z","text":"Nightly failed.","when":"next-turn"}]},"objects":[{"createdAt":"2026-10-01T09:00:00Z","createdBy":{"kind":"user"},"frame":{"h":266,"w":280,"x":0,"y":0},"id":"obj_01J0000000000000NOTE","props":{"key":"REL-1","markdown":"# Plan\n\nShip the parser.","zoom":1.5},"rev":3,"type":"note","updatedAt":"2026-10-01T09:30:00Z","updatedBy":{"kind":"agent","tile":"obj_01J00000000000000TRM"},"z":1},{"createdAt":"2026-10-01T09:01:00Z","createdBy":{"kind":"agent","tile":"obj_01J00000000000000TRM"},"frame":{"h":620,"w":1000,"x":400.5,"y":-20},"id":"obj_01J00000000000000TRM","parent":"obj_01J0000000000000NOTE","props":{"agent":{"kind":"omp","sessionId":"s1"},"cwd":"\/tmp\/x","lifecycle":{"restored":true,"seen":false,"state":"working"},"unknown":[1,null,{"a":"b"}]},"rev":7,"type":"terminal","updatedAt":"2026-10-01T09:31:00Z","z":2}],"promptTarget":{"chosen":"obj_01J00000000000000TRM","focusOrder":["obj_01J00000000000000TRM"]},"repo":{"commonDir":"\/repo\/.git","merged":["brd_legacy"],"worktrees":[{"branch":"feature\/x","path":"\/repo-wt","region":"obj_01J0000000000000NOTE"},{"path":"\/repo-detached"}]},"revision":12,"root":"\/repo","tray":[{"edited":true,"id":"men_01J000000000000001","label":"note Plan","stagedAt":"2026-10-01T09:40:00Z","target":{"kind":"code","lines":{"end":7,"start":5},"object":"obj_01J0000000000000NOTE","path":"src\/app.ts"}}],"turnErrors":{"obj_01J00000000000000TRM":"overloaded_error"}}`

func TestSwiftBoardFileRoundTripsByteForByte(t *testing.T) {
	snap, err := DecodeSnapshot([]byte(swiftBoard))
	if err != nil {
		t.Fatal(err)
	}
	if got := string(encoded(t, snap)); got != swiftBoard {
		t.Fatalf("re-encoded board differs:\n got %s\nwant %s", got, swiftBoard)
	}
}

// Swift writes a Double decimally up to 2^53 and exponentially past it (swiftjson's tests have
// the encoder's own output), so a board with far-away or fractional large coordinates is
// written back as the app wrote it.
func TestLargeNumbersRoundTripAsSwiftWritesThem(t *testing.T) {
	file := strings.Replace(swiftBoard, `"frame":{"h":266,"w":280,"x":0,"y":0}`, `"frame":{"h":266,"w":280,"x":1234567.5,"y":9.1e+15}`, 1)
	snap, err := DecodeSnapshot([]byte(file))
	if err != nil {
		t.Fatal(err)
	}
	if got := string(encoded(t, snap)); got != file {
		t.Fatalf("re-encoded board differs:\n got %s\nwant %s", got, file)
	}
}

// Keys a newer app writes (top-level, and on objects) survive easld rewriting the board.
func TestUnknownKeysSurviveARewrite(t *testing.T) {
	file := strings.Replace(swiftBoard, `"id":"obj_01J0000000000000NOTE","props"`, `"id":"obj_01J0000000000000NOTE","locked":{"by":"tim"},"props"`, 1)
	file = strings.TrimSuffix(file, "}") + `,"zones":[{"name":"src\/ui","x":1234567.5}]}`
	snap, err := DecodeSnapshot([]byte(file))
	if err != nil {
		t.Fatal(err)
	}
	s := New(t.TempDir(), time.Hour, &sync.Mutex{})
	if err := s.Write(snap); err != nil {
		t.Fatal(err)
	}
	again, err := s.Read(snap.ID)
	if err != nil {
		t.Fatal(err)
	}
	if got := string(encoded(t, again)); got != file {
		t.Fatalf("rewritten board differs:\n got %s\nwant %s", got, file)
	}
}

func TestReadRefusesBoardsItCantRead(t *testing.T) {
	s := New(t.TempDir(), time.Hour, &sync.Mutex{})
	if snap, err := s.Read("brd_none"); snap != nil || err != nil {
		t.Fatalf("no file: %v %v", snap, err)
	}
	newer := strings.Replace(swiftBoard, `"format":2`, `"format":4`, 1)
	for name, content := range map[string]string{"newer": newer, "truncated": swiftBoard[:200], "directory": ""} {
		path := s.Path("brd_" + name)
		if name == "directory" {
			if err := os.Mkdir(path, 0o755); err != nil {
				t.Fatal(err)
			}
		} else if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
		snap, err := s.Read("brd_" + name)
		var unreadable *Unreadable
		if snap != nil || !errors.As(err, &unreadable) || unreadable.Path != path {
			t.Errorf("%s: %v %v", name, snap, err)
		}
		if name == "newer" && unreadable != nil && unreadable.Format != 4 {
			t.Errorf("newer: format %d", unreadable.Format)
		}
	}
}

// savedID is a board id as easld gives one (HashedID): `brd_` and 20 lowercase hex digits.
const savedID = "brd_0123456789abcdef0123"

// A crash between writing a save's temporary file and renaming it leaves the file behind;
// opening the store removes such files and nothing else. Saves leave board files 0666 less the
// umask, as Foundation's atomic write does.
func TestStoreFilesAsTheAppLeavesThem(t *testing.T) {
	dir := t.TempDir()
	names := map[string]bool{"." + savedID + ".json.tmp-0a1b2c3d4e5f": false, savedID + ".json": true, "." + savedID + ".json": true,
		"notes.json.tmp-1": true, ".DS_Store": true}
	for name := range names {
		if err := os.WriteFile(filepath.Join(dir, name), []byte("{}"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	old := syscall.Umask(0o022)
	defer syscall.Umask(old)
	s := New(dir, time.Hour, &sync.Mutex{})
	for name, kept := range names {
		if _, err := os.Stat(filepath.Join(dir, name)); (err == nil) != kept {
			t.Errorf("%s: kept %v, want %v", name, err == nil, kept)
		}
	}
	if err := s.Write(&Snapshot{ID: "brd_y", Root: "/y", Revision: 1}); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(s.Path("brd_y"))
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode().Perm() != 0o644 {
		t.Fatalf("board file mode %v", info.Mode())
	}
}

// The review of easld's store found that opening it removed `.migration.json.tmp-manual-copy`
// from pre-repo-migration, a file no save makes. Opening the store removes, in the store and in
// pre-repo-migration, a file only of the name a save there gives its temporary file: a dot, the
// name of a file it writes there (a board's in the store; the ledger or a pending run in
// pre-repo-migration), `.tmp-` and 12 lowercase hex digits; and no folder.
func TestOpeningTheStoreRemovesOnlyTheTemporaryFilesItsSavesMake(t *testing.T) {
	dir := t.TempDir()
	backups := BackupFolder + "/"
	names := map[string]bool{
		"." + savedID + ".json.tmp-0a1b2c3d4e5f":                      false,
		"." + savedID + ".json.tmp-manual-copy":                       true,
		"." + savedID + ".json.tmp-0A1B2C3D4E5F":                      true,
		"." + savedID + ".json.tmp-0a1b2c3d4e5":                       true,
		"." + savedID + ".json.tmp-0a1b2c3d4e5f0":                     true,
		"." + savedID + ".json.tmp-0a1b2c3d4e5f.bak":                  true,
		".json.tmp-0a1b2c3d4e5f":                                      true,
		savedID + ".json.tmp-0a1b2c3d4e5f":                            true,
		backups + ".migration.json.tmp-0a1b2c3d4e5f":                  false,
		backups + "." + savedID + ".pending.json.tmp-0a1b2c3d4e5f":    false,
		backups + ".migration.json.tmp-manual-copy":                   true,
		backups + ".migration.json.tmp-0a1b2c3d4e5":                   true,
		backups + ".migration.json.tmp-0a1b2c3d4e5g":                  true,
		backups + ".migration.json.tmp-0a1b2c3d4e5f-1":                true,
		backups + ".pending.json.tmp-0a1b2c3d4e5f":                    true,
		backups + "." + savedID + ".json.tmp-0a1b2c3d4e5f":            true,
		backups + "." + savedID + ".pending.json.tmp-0a1b2c3d4e5f.gz": true,
	}
	if err := os.MkdirAll(filepath.Join(dir, BackupFolder), 0o755); err != nil {
		t.Fatal(err)
	}
	for name := range names {
		if err := os.WriteFile(filepath.Join(dir, name), []byte("{}"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	folder := ".brd_dddddddddddddddddddd.json.tmp-0a1b2c3d4e5f"
	if err := os.Mkdir(filepath.Join(dir, folder), 0o755); err != nil {
		t.Fatal(err)
	}
	names[folder] = true
	New(dir, time.Hour, &sync.Mutex{})
	for name, kept := range names {
		if _, err := os.Stat(filepath.Join(dir, name)); (err == nil) != kept {
			t.Errorf("%s: kept %v, want %v", name, err == nil, kept)
		}
	}
}

// The review of easld's store found that opening it removed `.manual-notes.json.tmp-0123456789ab`
// from the store and `.manual-notes.pending.json.tmp-0123456789ab` from pre-repo-migration: any
// name was taken for a board's id. Opening the store removes the temporary file of a board's file
// or of a pending run only when its id is one easld gives a board: `brd_` and 20 lowercase hex
// digits.
func TestOpeningTheStoreKeepsTemporaryFilesOfNoBoardEasldGives(t *testing.T) {
	dir := t.TempDir()
	backups := BackupFolder + "/"
	names := map[string]bool{
		".manual-notes.json.tmp-0123456789ab":                               true,
		backups + ".manual-notes.pending.json.tmp-0123456789ab":             true,
		".brd_x.json.tmp-0123456789ab":                                      true,
		".brd_.json.tmp-0123456789ab":                                       true,
		".brd_0123456789ABCDEF0123.json.tmp-0123456789ab":                   true,
		".brd_0123456789abcdef012.json.tmp-0123456789ab":                    true,
		".brd_0123456789abcdef01234.json.tmp-0123456789ab":                  true,
		".brd-0123456789abcdef0123.json.tmp-0123456789ab":                   true,
		".obj_0123456789abcdef0123.json.tmp-0123456789ab":                   true,
		backups + ".brd_x.pending.json.tmp-0123456789ab":                    true,
		backups + ".brd_0123456789abcdef012g.pending.json.tmp-0123456789ab": true,
		"." + savedID + ".json.tmp-0123456789ab":                            false,
		backups + "." + savedID + ".pending.json.tmp-0123456789ab":          false,
	}
	if err := os.MkdirAll(filepath.Join(dir, BackupFolder), 0o755); err != nil {
		t.Fatal(err)
	}
	for name := range names {
		if err := os.WriteFile(filepath.Join(dir, name), []byte("{}"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	New(dir, time.Hour, &sync.Mutex{})
	for name, kept := range names {
		if _, err := os.Stat(filepath.Join(dir, name)); (err == nil) != kept {
			t.Errorf("%s: kept %v, want %v", name, err == nil, kept)
		}
	}
}

// The review of easld's store made pre-repo-migration a symbolic link to a folder elsewhere:
// opening the store removed the temporary files a save of the ledger or of a pending run would
// leave there, in that folder. Opening the store looks in pre-repo-migration only when it is a
// folder of the store's: wherever a symbolic link there points, nothing in it is removed.
func TestOpeningTheStoreRemovesNothingBehindABackupFolderThatIsALink(t *testing.T) {
	dir := t.TempDir()
	store, elsewhere := filepath.Join(dir, "boards"), filepath.Join(dir, "elsewhere")
	for _, folder := range []string{store, elsewhere} {
		if err := os.MkdirAll(folder, 0o755); err != nil {
			t.Fatal(err)
		}
	}
	names := []string{".migration.json.tmp-0a1b2c3d4e5f", "." + savedID + ".pending.json.tmp-0a1b2c3d4e5f"}
	for _, name := range names {
		if err := os.WriteFile(filepath.Join(elsewhere, name), []byte("{}"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.Symlink(elsewhere, filepath.Join(store, BackupFolder)); err != nil {
		t.Fatal(err)
	}
	New(store, time.Hour, &sync.Mutex{})
	for _, name := range names {
		if _, err := os.Lstat(filepath.Join(elsewhere, name)); err != nil {
			t.Errorf("%s was removed: %v", name, err)
		}
	}
}

func TestOlderBoardFileKeepsWhatItLacks(t *testing.T) {
	// Format 1, no tray, no optional parts: written back without inventing them.
	const old = `{"id":"brd_old","objects":[],"revision":0,"root":"\/old"}`
	snap, err := DecodeSnapshot([]byte(old))
	if err != nil {
		t.Fatal(err)
	}
	if snap.Format != nil || snap.HasTray || snap.Repo != nil || snap.PromptTarget != nil {
		t.Fatalf("optional parts appeared: %+v", snap)
	}
	if got := string(encoded(t, snap)); got != old {
		t.Fatalf("got %s want %s", got, old)
	}
}

func TestUnreadableBoardFileIsRejectedWhole(t *testing.T) {
	for name, text := range map[string]string{
		"unknown type":    `{"id":"b","objects":[{"createdAt":"2026-10-01T09:00:00Z","createdBy":{"kind":"user"},"frame":{"h":1,"w":1,"x":0,"y":0},"id":"o","props":{},"rev":1,"type":"spaceship","updatedAt":"2026-10-01T09:00:00Z","z":1}],"revision":0,"root":"\/r"}`,
		"missing rev":     `{"id":"b","objects":[{"createdAt":"2026-10-01T09:00:00Z","createdBy":{"kind":"user"},"frame":{"h":1,"w":1,"x":0,"y":0},"id":"o","props":{},"type":"note","updatedAt":"2026-10-01T09:00:00Z","z":1}],"revision":0,"root":"\/r"}`,
		"bad date":        `{"id":"b","objects":[{"createdAt":"yesterday","createdBy":{"kind":"user"},"frame":{"h":1,"w":1,"x":0,"y":0},"id":"o","props":{},"rev":1,"type":"note","updatedAt":"2026-10-01T09:00:00Z","z":1}],"revision":0,"root":"\/r"}`,
		"agent sans tile": `{"id":"b","objects":[{"createdAt":"2026-10-01T09:00:00Z","createdBy":{"kind":"agent"},"frame":{"h":1,"w":1,"x":0,"y":0},"id":"o","props":{},"rev":1,"type":"note","updatedAt":"2026-10-01T09:00:00Z","z":1}],"revision":0,"root":"\/r"}`,
		"no revision":     `{"id":"b","objects":[],"root":"\/r"}`,
	} {
		if _, err := DecodeSnapshot([]byte(text)); err == nil {
			t.Errorf("%s: decoded", name)
		}
	}
}

func TestAtlasObjectsSurviveAStoreRoundTrip(t *testing.T) {
	data, err := os.ReadFile("../../../Tests/Fixtures/atlas-board.json")
	if err != nil {
		t.Fatal(err)
	}
	var atlas struct {
		Objects []map[string]any `json:"objects"`
	}
	if err := json.Unmarshal(data, &atlas); err != nil {
		t.Fatal(err)
	}
	objects := make([]any, len(atlas.Objects))
	for i, o := range atlas.Objects {
		o["rev"] = float64(1)
		o["createdBy"] = map[string]any{"kind": "user"}
		o["createdAt"] = "2026-10-01T09:00:00Z"
		o["updatedAt"] = "2026-10-01T09:00:00Z"
		objects[i] = o
	}
	file := map[string]any{"id": "brd_atlas", "root": "/atlas", "revision": float64(len(objects)), "objects": objects, "format": float64(2), "tray": []any{}}
	encoded, err := swiftjson.Encode(file, false, true)
	if err != nil {
		t.Fatal(err)
	}
	snap, err := DecodeSnapshot(encoded)
	if err != nil {
		t.Fatal(err)
	}
	if len(snap.Objects) != len(atlas.Objects) {
		t.Fatalf("%d objects, want %d", len(snap.Objects), len(atlas.Objects))
	}
	dir := t.TempDir()
	s := New(dir, time.Hour, &sync.Mutex{})
	if err := s.Write(snap); err != nil {
		t.Fatal(err)
	}
	again, err := s.Read("brd_atlas")
	if err != nil || again == nil {
		t.Fatalf("not readable: %v", err)
	}
	if !reflect.DeepEqual(again.JSON(), snap.JSON()) {
		t.Fatal("snapshot changed through the store")
	}
	if again, _ := again.Encode(); string(again) != string(encoded) {
		t.Fatal("bytes changed through the store")
	}
}

// Changes within the debounce coalesce into one write, of the last, which Flush makes at once;
// left alone, a save is written once its debounce is up. Neither depends on how fast the test
// runs: the debounce that must not pass is an hour, and the one that must is waited for.
func TestDebouncedSaveWritesOnceAndFlushWritesPending(t *testing.T) {
	dir := t.TempDir()
	var mu sync.Mutex
	revision, snapshots := 0, 0 // guarded by mu, which snap is called under
	snap := func() *Snapshot { snapshots++; return &Snapshot{ID: "brd_x", Root: "/x", Revision: revision} }
	setRevision := func(n int) { mu.Lock(); revision = n; mu.Unlock() }
	s := New(dir, time.Hour, &mu)
	for n := 1; n <= 3; n++ {
		setRevision(n)
		s.ScheduleSave("brd_x", snap)
	}
	if _, err := os.Stat(filepath.Join(dir, "brd_x.json")); err == nil {
		t.Fatal("saved before the debounce")
	}
	s.Flush()
	mu.Lock()
	taken := snapshots
	mu.Unlock()
	if got, err := s.Read("brd_x"); err != nil || got == nil || got.Revision != 3 || taken != 1 {
		t.Fatalf("flushed: %+v %v, %d snapshots", got, err, taken)
	}

	quick := New(dir, 10*time.Millisecond, &mu)
	setRevision(9)
	quick.ScheduleSave("brd_x", snap)
	for deadline := time.Now().Add(10 * time.Second); ; time.Sleep(5 * time.Millisecond) {
		if got, _ := quick.Read("brd_x"); got != nil && got.Revision == 9 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("the debounced save wasn't written within 10 s")
		}
	}
}

// Shutdown flushes: a debounced save already under way when Flush is called is on disk by the
// time Flush returns.
func TestFlushWaitsForASaveUnderWay(t *testing.T) {
	dir := t.TempDir()
	s := New(dir, time.Millisecond, &sync.Mutex{})
	started, release := make(chan struct{}), make(chan struct{})
	s.ScheduleSave("brd_x", func() *Snapshot {
		close(started)
		<-release
		return &Snapshot{ID: "brd_x", Root: "/x", Revision: 4}
	})
	<-started
	flushed := make(chan struct{})
	go func() { s.Flush(); close(flushed) }()
	select {
	case <-flushed:
		t.Fatal("Flush returned while a save was under way")
	case <-time.After(50 * time.Millisecond):
	}
	close(release)
	<-flushed
	if got, err := s.Read("brd_x"); err != nil || got == nil || got.Revision != 4 {
		t.Fatalf("after Flush: %+v %v", got, err)
	}
}

// Saves of one board land in the order their snapshots were taken: a save that lost the race
// to a newer one doesn't replace it.
func TestOlderSnapshotNeverReplacesNewer(t *testing.T) {
	s := New(t.TempDir(), time.Hour, &sync.Mutex{})
	older, newer := s.taken.Add(1), s.taken.Add(1)
	if err := s.save(&Snapshot{ID: "brd_x", Root: "/x", Revision: 2}, newer); err != nil {
		t.Fatal(err)
	}
	if err := s.save(&Snapshot{ID: "brd_x", Root: "/x", Revision: 1}, older); err != nil {
		t.Fatal(err)
	}
	if got, _ := s.Read("brd_x"); got.Revision != 2 {
		t.Fatalf("revision %d on disk", got.Revision)
	}
}

// A number JSON can't hold (a frame pushed to infinity) fails the save and the export, as
// JSONEncoder throws, and leaves the files that were there.
func TestNonFiniteBoardKeepsTheFileItHad(t *testing.T) {
	dir := t.TempDir()
	s := New(dir, time.Hour, &sync.Mutex{})
	good, err := DecodeSnapshot([]byte(swiftBoard))
	if err != nil {
		t.Fatal(err)
	}
	if err := s.Write(good); err != nil {
		t.Fatal(err)
	}
	exported := filepath.Join(dir, "export", "board.json")
	if err := Export(*good, exported); err != nil {
		t.Fatal(err)
	}
	before, _ := os.ReadFile(s.Path(good.ID))
	beforeExport, _ := os.ReadFile(exported)
	bad, _ := DecodeSnapshot([]byte(swiftBoard))
	bad.Objects[0].Frame.X = math.Inf(1)
	var nf swiftjson.NonFinite
	if err := s.Write(bad); !errors.As(err, &nf) {
		t.Fatalf("Write: %v", err)
	}
	if err := Export(*bad, exported); err == nil || err.Error() != "The data couldn’t be written because it isn’t in the correct format." {
		t.Fatalf("Export: %v", err)
	}
	after, _ := os.ReadFile(s.Path(good.ID))
	afterExport, _ := os.ReadFile(exported)
	if string(after) != string(before) || string(afterExport) != string(beforeExport) {
		t.Fatal("a failed save replaced the file")
	}
}

func encoded(t *testing.T, snap *Snapshot) []byte {
	t.Helper()
	data, err := snap.Encode()
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func TestBoardIDsAreTheSwiftHashes(t *testing.T) {
	// BoardStore.hashedID: brd_ + 20 hex digits of SHA-256 of the identity, so the app's board
	// files are found under the same names.
	if HashedID("abc") != "brd_ba7816bf8f01cfea4141" {
		t.Fatalf("got %s", HashedID("abc"))
	}
	if RepoID("/r/.git") != HashedID("/r/.git") || PathID("/tmp/../tmp/x") != HashedID("/tmp/x") {
		t.Fatal("ids aren't the hashed identity")
	}
}

func TestExportIsPrettyAndPersonalStateFree(t *testing.T) {
	snap, err := DecodeSnapshot([]byte(swiftBoard))
	if err != nil {
		t.Fatal(err)
	}
	out := filepath.Join(t.TempDir(), ".easl", "board.json")
	if err := Export(*snap, out); err != nil {
		t.Fatal(err)
	}
	data, _ := os.ReadFile(out)
	var back map[string]any
	if err := json.Unmarshal(data, &back); err != nil {
		t.Fatal(err)
	}
	for _, k := range []string{"tray", "attention", "finalAnswers", "turnErrors", "lifecycleSeq", "repo", "messages"} {
		if _, ok := back[k]; ok {
			t.Errorf("export kept %s", k)
		}
	}
	text := string(data)
	if text[len(text)-1] != '\n' || !contains(text, "\"format\" : 2") || !contains(text, "\"cwd\" : \"/tmp/x\"") {
		t.Fatalf("not Swift's prettyPrinted shape:\n%s", text)
	}
}

func contains(s, sub string) bool {
	for i := 0; i+len(sub) <= len(s); i++ {
		if s[i:i+len(sub)] == sub {
			return true
		}
	}
	return false
}
