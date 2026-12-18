package router

import (
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/session"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

func TestBoardFileEasldCantReadIsNeverOverwritten(t *testing.T) {
	for _, tc := range []struct{ name, payload, reason string }{
		{"newer", `{"format":99,"id":%q,"root":%q,"revision":7,"objects":[]}`, "newer"},
		{"unknown type", `{"format":3,"id":%q,"root":%q,"revision":7,"objects":[{"id":"obj_x","type":"hologram"}]}`, "hologram"},
		{"newer with unknown type", `{"format":99,"id":%q,"root":%q,"revision":7,"objects":[{"id":"obj_x","type":"hologram"}]}`, "hologram"},
		{"truncated", `{"format":3,"id":%q,"root":%q,"revision":`, "unexpected end"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newFixture(t)
			root := t.TempDir()
			id := store.PathID(root)
			path := f.router.reg.Store.Path(id)
			payload := fmt.Sprintf(tc.payload, id, root)
			writeRecoveryFixture(t, path, payload)
			list := f.result("board.list", map[string]any{})
			if _, ok := list["refused"]; ok {
				t.Fatal("a scan reported a startup refusal")
			}
			if _, err := f.router.reg.Store.Read(id); err == nil {
				t.Fatal("the unreadable file was read as a board")
			}
			f.router.reg.Store.Snapshots()
			assertCopyCount(t, path, 0)

			copy := recoveryName(path, payload)
			var created os.FileInfo
			for i, data := range []string{payload, payload, payload + "\n", payload} {
				writeRecoveryFixture(t, path, data)
				assertOpenRefusal(t, f, root, path, tc.reason, "Recovery copy: "+recoveryName(path, data))
				assertRecoveryBytes(t, recoveryName(path, data), data)
				assertRecoveryBytes(t, path, data)
				if data == payload {
					info, err := os.Stat(copy)
					if err != nil {
						t.Fatal(err)
					}
					if i == 0 {
						created = info
					} else if !os.SameFile(info, created) {
						t.Fatal("retry replaced the existing recovery copy")
					}
				}
			}
			if code, _ := errorOf(f.call("board.close", map[string]any{"board": id, "endSessions": false})); code != "not_found" {
				t.Fatalf("the unreadable board could be closed: %s", code)
			}
			f.router.reg.Flush()
			assertCopyCount(t, path, 2)
			assertRecoveryBytes(t, path, payload)
			assertRecoveryBytes(t, copy, payload)
			assertRecoveryBytes(t, recoveryName(path, payload+"\n"), payload+"\n")
		})
	}
}

func TestRecoveryCopyDoesNotFollowOrReplaceAFile(t *testing.T) {
	for _, kind := range []string{"regular", "hard link", "symlink", "FIFO", "source symlink", "source FIFO"} {
		t.Run(kind, func(t *testing.T) {
			f := newFixture(t)
			root := t.TempDir()
			path := f.router.reg.Store.Path(store.PathID(root))
			const payload = `{"objects":[`
			copy := recoveryName(path, payload)
			occupied := copy
			if strings.HasPrefix(kind, "source ") {
				occupied = path
			} else {
				writeRecoveryFixture(t, path, payload)
			}
			target := filepath.Join(t.TempDir(), "outside-store")
			other := strings.Repeat("x", len(payload))
			writeRecoveryFixture(t, target, payload)
			switch kind {
			case "regular":
				writeRecoveryFixture(t, occupied, other)
			case "hard link":
				if err := os.Link(path, copy); err != nil {
					t.Fatal(err)
				}
			case "symlink", "source symlink":
				if err := os.Symlink(target, occupied); err != nil {
					t.Fatal(err)
				}
			default:
				if err := syscall.Mkfifo(occupied, 0o600); err != nil {
					t.Fatal(err)
				}
			}
			before, err := os.Lstat(occupied)
			if err != nil {
				t.Fatal(err)
			}
			assertOpenRefusal(t, f, root, path, "left as it is", "Recovery copy failed: ")
			after, err := os.Lstat(occupied)
			if err != nil || !os.SameFile(before, after) {
				t.Fatalf("%s was replaced: %v", occupied, err)
			}
			if kind == "regular" {
				assertRecoveryBytes(t, occupied, other)
			}
			if occupied == path {
				assertCopyCount(t, path, 0)
			} else {
				assertCopyCount(t, path, 1)
				assertRecoveryBytes(t, path, payload)
			}
			assertRecoveryBytes(t, target, payload)
		})
	}
}

func TestOpenRefusesUnreadableRepositoryAdoption(t *testing.T) {
	for _, kind := range []string{"truncated source", "newer source", "unknown source", "unreadable destination"} {
		t.Run(kind, func(t *testing.T) {
			f := newFixture(t)
			root, folder := f.board.Root(), f.board.ID()
			note, original := saveRecoveryNote(t, f)
			folderFile := f.router.reg.Store.Path(folder)
			git(t, root, "init", "-q", "-b", "main")
			repo, _ := store.Identify(root)
			repoFile := f.router.reg.Store.Path(repo)
			path, payload, reason := folderFile, `{"objects":[`, "can't be read"
			switch kind {
			case "newer source":
				payload = fmt.Sprintf(`{"format":99,"id":%q,"root":%q,"revision":7,"objects":[]}`, folder, root)
				reason = "newer"
			case "unknown source":
				payload = strings.Replace(original, `"note"`, `"hologram"`, 1)
				reason = "hologram"
			case "unreadable destination":
				path, reason = repoFile, "can't be read"
			}
			writeRecoveryFixture(t, path, payload)

			reg := board.NewRegistry(f.router.reg.Store.Dir, time.Hour, "")
			again := &fixture{t: t, router: New(reg), conn: &conn{}}
			copy := recoveryName(path, payload)
			assertOpenRefusal(t, again, root, path, reason, "Recovery copy: "+copy)
			if code, _ := errorOf(again.call("board.get", map[string]any{"board": repo})); code != "not_found" {
				t.Fatalf("the repository board was opened: %s", code)
			}
			assertRecoveryBytes(t, path, payload)
			assertRecoveryBytes(t, copy, payload)
			if path == folderFile {
				if _, err := os.Lstat(repoFile); !os.IsNotExist(err) {
					t.Fatalf("repository file appeared while the source was unreadable: %v", err)
				}
				writeRecoveryFixture(t, folderFile, original)
			} else {
				assertRecoveryBytes(t, folderFile, original)
				if err := os.Remove(repoFile); err != nil {
					t.Fatal(err)
				}
			}
			if _, err := os.Lstat(filepath.Join(reg.Store.Dir, store.BackupFolder)); !os.IsNotExist(err) {
				t.Fatalf("migration changed the store while the input was unreadable: %v", err)
			}
			opened := again.result("board.open", map[string]any{"root": root})["board"].(string)
			assertRecoveryNote(t, again, opened, note)
			assertRecoveryBytes(t, copy, payload)
		})
	}
}

func TestRestoreRefusalRemainsListedUntilTheBoardOpens(t *testing.T) {
	for _, adoption := range []bool{false, true} {
		t.Run(fmt.Sprintf("adoption=%t", adoption), func(t *testing.T) {
			f := newFixture(t)
			f.router.Owns = &session.Owner{}
			f.router.Reopens = filepath.Join(t.TempDir(), "open-boards.json")
			root := t.TempDir()
			id := f.result("board.open", map[string]any{"root": root})["board"].(string)
			f.board, _ = f.router.reg.Board(id)
			note, original := saveRecoveryNote(t, f)
			path := f.router.reg.Store.Path(id)
			if adoption {
				git(t, root, "init", "-q", "-b", "main")
			}
			const payload = `{"root":`
			writeRecoveryFixture(t, path, payload)
			copy := recoveryName(path, payload)
			again, errs := restart(t, f)
			if len(errs) != 1 || !strings.Contains(errs[0].Error(), path) || !strings.HasSuffix(errs[0].Error(), "\nRecovery copy: "+copy) {
				t.Fatalf("restore returned %v, want the refusal and recovery copy", errs)
			}
			assertRecoveryBytes(t, copy, payload)
			assertRecoveryBytes(t, path, payload)
			want := []store.Reopened{{Root: root, Board: id}}
			if entries, err := store.ReadReopened(f.router.Reopens); err != nil || !slices.Equal(entries, want) {
				t.Fatalf("restore list = %v (%v), want %v", entries, err, want)
			}
			list := again.result("board.list", map[string]any{})
			data, err := swiftjson.Encode(list, false, true)
			if err != nil {
				t.Fatal(err)
			}
			var reply struct {
				Boards  []json.RawMessage
				Refused []map[string]string
			}
			if err := json.Unmarshal(data, &reply); err != nil {
				t.Fatal(err)
			}
			if len(reply.Boards) != 0 || len(reply.Refused) != 1 || reply.Refused[0]["root"] != root || reply.Refused[0]["message"] != errs[0].Error() {
				t.Fatalf("board.list = %s, want only the restore refusal", data)
			}
			writeRecoveryFixture(t, path, original)
			opened := again.result("board.open", map[string]any{"root": root})["board"].(string)
			assertRecoveryNote(t, again, opened, note)
			if list := again.result("board.list", map[string]any{}); list["refused"] != nil {
				t.Fatalf("board.list kept the refusal after a successful open: %v", list)
			}
			assertRecoveryBytes(t, copy, payload)
		})
	}
}

func TestRestoreRefusalClearsOnFreshRepositoryOpen(t *testing.T) {
	for _, kind := range []string{"folder file", "repository file via symlink"} {
		t.Run(kind, func(t *testing.T) {
			f := newFixture(t)
			f.router.Owns = &session.Owner{}
			f.router.Reopens = filepath.Join(t.TempDir(), "open-boards.json")
			root := t.TempDir()
			folder := f.result("board.open", map[string]any{"root": root})["board"].(string)
			f.board, _ = f.router.reg.Board(folder)
			saveRecoveryNote(t, f)
			git(t, root, "init", "-q", "-b", "main")
			repo, _ := store.Identify(root)
			path, reopenRoot := f.router.reg.Store.Path(folder), root
			if kind == "repository file via symlink" {
				// With the folder file gone, Restore checks the repository file for adoption.
				if err := os.Remove(path); err != nil {
					t.Fatal(err)
				}
				path = f.router.reg.Store.Path(repo)
				reopenRoot = filepath.Join(t.TempDir(), "alias")
				if err := os.Symlink(root, reopenRoot); err != nil {
					t.Fatal(err)
				}
			}
			const payload = `{"root":`
			writeRecoveryFixture(t, path, payload)
			copy := recoveryName(path, payload)
			again, errs := restart(t, f)
			if len(errs) != 1 || !strings.HasSuffix(errs[0].Error(), "\nRecovery copy: "+copy) {
				t.Fatalf("restore returned %v, want the refusal and recovery copy", errs)
			}

			again.result("board.open", map[string]any{"root": t.TempDir()})
			list := again.result("board.list", map[string]any{})
			if refused, _ := list["refused"].([]restoreRefusal); len(refused) != 1 || refused[0].Root != root {
				t.Fatalf("board.list after an unrelated open = %v, want refusal for %s", list, root)
			}
			if err := os.Remove(path); err != nil {
				t.Fatal(err)
			}
			if got := again.result("board.open", map[string]any{"root": reopenRoot})["board"]; got != repo {
				t.Fatalf("opened %v, want repository board %s", got, repo)
			}
			list = again.result("board.list", map[string]any{})
			if list["refused"] != nil || !slices.ContainsFunc(list["boards"].([]any), func(raw any) bool {
				row := raw.(map[string]any)
				return row["board"] == repo && row["open"] == true
			}) {
				t.Fatalf("board.list = %v, want open repository board %s and no refusals", list, repo)
			}
			assertRecoveryBytes(t, copy, payload)
		})
	}
}

func TestRestoreRefusalSurvivesOpeningFolderAlias(t *testing.T) {
	for _, kind := range []string{"folder", "repository"} {
		t.Run(kind, func(t *testing.T) {
			f := newFixture(t)
			f.router.Owns = &session.Owner{}
			f.router.Reopens = filepath.Join(t.TempDir(), "open-boards.json")
			root := t.TempDir()
			folder := f.result("board.open", map[string]any{"root": root})["board"].(string)
			f.board, _ = f.router.reg.Board(folder)
			saveRecoveryNote(t, f)

			alias := filepath.Join(t.TempDir(), "alias")
			if err := os.Symlink(root, alias); err != nil {
				t.Fatal(err)
			}
			want := store.PathID(alias)
			if kind == "repository" {
				git(t, root, "init", "-q", "-b", "main")
				want, _ = store.Identify(root)
			}
			path := f.router.reg.Store.Path(folder)
			const payload = `{"root":`
			writeRecoveryFixture(t, path, payload)
			again, errs := restart(t, f)
			if len(errs) != 1 || !strings.Contains(errs[0].Error(), path) {
				t.Fatalf("restore returned %v, want refusal for %s", errs, path)
			}

			params := map[string]any{"root": alias}
			if got := again.result("board.open", params)["board"]; got != want {
				t.Fatalf("opened %v via alias, want %s", got, want)
			}
			assertListedRestoreRefusal(t, again, root, errs[0].Error())
			copy := recoveryName(path, payload)
			assertOpenRefusal(t, again, root, path, "can't be read", "Recovery copy: "+copy)
			assertRecoveryBytes(t, path, payload)

			if kind == "repository" {
				if err := os.Remove(path); err != nil {
					t.Fatal(err)
				}
				if got := again.result("board.open", params)["board"]; got != want {
					t.Fatalf("reopened %v via alias, want repository board %s", got, want)
				}
				if list := again.result("board.list", nil); list["refused"] != nil {
					t.Fatalf("board.list kept the refusal after removing the corrupt folder file: %v", list)
				}
				assertRecoveryBytes(t, copy, payload)
			}
		})
	}
}

func TestRestoreRefusalSurvivesRepositoryReplacement(t *testing.T) {
	f := newFixture(t)
	f.router.Owns = &session.Owner{}
	f.router.Reopens = filepath.Join(t.TempDir(), "open-boards.json")
	root := t.TempDir()
	git(t, root, "init", "-q", "-b", "main", "--separate-git-dir", filepath.Join(t.TempDir(), "git"))
	params := map[string]any{"root": root}
	oldRepo := f.result("board.open", params)["board"].(string)
	f.board, _ = f.router.reg.Board(oldRepo)
	saveRecoveryNote(t, f)
	path := f.router.reg.Store.Path(oldRepo)
	const payload = `{"root":`
	writeRecoveryFixture(t, path, payload)
	again, errs := restart(t, f)
	if len(errs) != 1 || !strings.Contains(errs[0].Error(), path) {
		t.Fatalf("restore returned %v, want refusal for %s", errs, path)
	}

	if err := os.Remove(filepath.Join(root, ".git")); err != nil {
		t.Fatal(err)
	}
	git(t, root, "init", "-q", "-b", "main")
	newRepo := store.RepoID(store.Normalized(filepath.Join(root, ".git")))
	if got := again.result("board.open", params)["board"]; got != newRepo {
		t.Fatalf("opened %v, want replacement repository board %s", got, newRepo)
	}
	assertListedRestoreRefusal(t, again, root, errs[0].Error())
	assertRecoveryBytes(t, path, payload)
}

func assertListedRestoreRefusal(t *testing.T, f *fixture, root, message string) {
	t.Helper()
	list := f.result("board.list", nil)
	if refused, _ := list["refused"].([]restoreRefusal); len(refused) != 1 || refused[0].Root != root || refused[0].Message != message {
		t.Fatalf("board.list = %v, want refusal for %s: %s", list, root, message)
	}
}

func recoveryName(path, payload string) string {
	return fmt.Sprintf("%s.unreadable-%x", path, sha256.Sum256([]byte(payload)))
}

func assertOpenRefusal(t *testing.T, f *fixture, root, path, reason, recovery string) {
	t.Helper()
	code, message := errorOf(f.call("board.open", map[string]any{"root": root}))
	if code != "unavailable" || !strings.Contains(message, path) || !strings.Contains(message, reason) || !strings.Contains(message, "\n"+recovery) {
		t.Fatalf("board.open answered %s: %s; want %s, %s, and %s", code, message, path, reason, recovery)
	}
}

func writeRecoveryFixture(t *testing.T, path, data string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(data), 0o600); err != nil {
		t.Fatal(err)
	}
}

func assertRecoveryBytes(t *testing.T, path, want string) {
	t.Helper()
	if data, err := os.ReadFile(path); err != nil || string(data) != want {
		t.Fatalf("%s contains %q (%v), want %q", path, data, err, want)
	}
}

func assertCopyCount(t *testing.T, path string, count int) {
	t.Helper()
	if files, err := filepath.Glob(path + ".unreadable-*"); err != nil || len(files) != count {
		t.Fatalf("%s has recovery copies %v (%v), want %d", path, files, err, count)
	}
}

func saveRecoveryNote(t *testing.T, f *fixture) (string, string) {
	t.Helper()
	params := note(0, map[string]any{"markdown": "Readable before and after repair"})
	params["board"] = f.board.ID()
	id := idOf(f.result("object.create", params))
	f.router.reg.Flush()
	valid, err := os.ReadFile(f.router.reg.Store.Path(f.board.ID()))
	if err != nil {
		t.Fatal(err)
	}
	return id, string(valid)
}

func assertRecoveryNote(t *testing.T, f *fixture, board, id string) {
	t.Helper()
	got := f.result("object.get", map[string]any{"board": board, "id": id})["object"].(map[string]any)
	if got["props"].(map[string]any)["markdown"] != "Readable before and after repair" {
		t.Fatalf("board opened with the wrong note: %v", got)
	}
}
