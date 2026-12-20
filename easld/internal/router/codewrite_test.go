package router

import (
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
)

func rangedRefFixture(t *testing.T) (*fixture, string) {
	t.Helper()
	f := newFixture(t)
	root := f.board.Root()
	git(t, root, "init", "-qb", "main")
	codeFile(t, root, "sample.go", "one\ntwo\nselected\nlast\n")
	codeFile(t, root, "wide.go", strings.Repeat("z", 1<<20+1))
	git(t, root, "add", ".")
	git(t, root, "commit", "-qm", "sources")
	git(t, root, "branch", "tile-ref")
	cmd := exec.CommandContext(t.Context(), "git", "rev-parse", "HEAD")
	cmd.Dir = root
	sha, err := cmd.Output()
	if err != nil {
		t.Fatal(err)
	}
	codeFile(t, root, "sample.go", "working tree\n")
	return f, strings.TrimSpace(string(sha))
}

func rangedRefCreate() map[string]any {
	return map[string]any{
		"type": "code", "props": map[string]any{
			"path": "sample.go", "ref": "tile-ref", "anchor": "selected",
			"range": map[string]any{"start": 1.0, "end": 1.0},
		},
		"frame": map[string]any{"x": 0.0, "y": 0.0, "w": 300.0, "h": 200.0},
	}
}

func observeCodeGit(t *testing.T, gate bool) (log, entered, release string) {
	t.Helper()
	gitPath, err := exec.LookPath("git")
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	log, entered, release = filepath.Join(dir, "calls"), filepath.Join(dir, "entered"), filepath.Join(dir, "release")
	script := `#!/bin/sh
printf '%s\n' "$*" >> "$EASL_TEST_CODE_CALLS"
if [ "$EASL_TEST_CODE_GATE" = yes ] && [ "$4" = rev-parse ] && [ "$8" = 'tile-ref^{commit}' ]; then
    : > "$EASL_TEST_CODE_ENTERED"
    while [ ! -e "$EASL_TEST_CODE_RELEASE" ]; do sleep 0.01; done
fi
exec "$EASL_TEST_CODE_GIT" "$@"
`
	if err := os.WriteFile(filepath.Join(dir, "git"), []byte(script), 0o700); err != nil {
		t.Fatal(err)
	}
	t.Setenv("EASL_TEST_CODE_GIT", gitPath)
	t.Setenv("EASL_TEST_CODE_CALLS", log)
	t.Setenv("EASL_TEST_CODE_ENTERED", entered)
	t.Setenv("EASL_TEST_CODE_RELEASE", release)
	if gate {
		t.Setenv("EASL_TEST_CODE_GATE", "yes")
	} else {
		t.Setenv("EASL_TEST_CODE_GATE", "no")
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	return log, entered, release
}

func assertOneRangedGitRead(t *testing.T, log string) {
	t.Helper()
	data, err := os.ReadFile(log)
	if err != nil {
		t.Fatal(err)
	}
	var commands []string
	for _, line := range strings.Split(strings.TrimSpace(string(data)), "\n") {
		if args := strings.Fields(line); len(args) >= 4 {
			commands = append(commands, args[3])
		}
	}
	want := []string{"rev-parse", "rev-parse", "--literal-pathspecs", "cat-file"}
	if !reflect.DeepEqual(commands, want) || strings.Count(string(data), "tile-ref^{commit}") != 1 || !strings.Contains(string(data), "cat-file blob ") {
		t.Fatalf("want one ref resolution, commit check, tree lookup and bounded blob read; git ran:\n%s", data)
	}
}

func assertRangedRefAnchor(t *testing.T, f *fixture, id, sha string) {
	t.Helper()
	props := f.board.Objects()[id].Props
	if props["refSha"] != sha || asMap(props["range"])["start"] != 3.0 || props["anchor"] != "selected" {
		t.Fatalf("did not use the Git snapshot for refSha and reanchor: %v", props)
	}
}

func TestFramedRangedCodeCreateUsesOneGitSnapshot(t *testing.T) {
	f, sha := rangedRefFixture(t)
	log, _, _ := observeCodeGit(t, false)
	id := idOf(f.result("object.create", rangedRefCreate()))
	assertOneRangedGitRead(t, log)
	assertRangedRefAnchor(t, f, id, sha)
}

func TestRangedCodeWriteDeadlineIncludesTimeBeforeGit(t *testing.T) {
	f, _ := rangedRefFixture(t)
	log, _, _ := observeCodeGit(t, false)
	req := map[string]any{"id": "old", "method": "object.create", "params": rangedRefCreate()}
	f.router.reg.Mu.Lock()
	reply := asMap(f.router.handle(req, &conn{}, false, &requestWork{started: time.Now().Add(-time.Minute)}))
	f.router.reg.Mu.Unlock()
	if code, _ := errorOf(reply); code != api.CodeTimeout || len(f.board.Objects()) != 0 {
		t.Fatalf("expired ranged write was not refused before commit: %v", reply)
	}
	if _, err := os.Stat(log); !os.IsNotExist(err) {
		t.Fatalf("an expired write started Git: log stat = %v", err)
	}
}

func TestRangedCodeCreateKeepsDeletedRefFallbackAndMissingFile(t *testing.T) {
	f, sha := rangedRefFixture(t)
	git(t, f.board.Root(), "branch", "-D", "tile-ref")
	params := rangedRefCreate()
	props := asMap(params["props"])
	props["refSha"] = sha
	id := idOf(f.result("object.create", params))
	assertRangedRefAnchor(t, f, id, sha)
	props["path"] = "missing.go"
	missing := idOf(f.result("object.create", params))
	got := f.result("object.get", map[string]any{"id": missing})
	if asMap(got["rangeStatus"])["state"] != "missing" {
		t.Fatalf("missing history path did not remain a valid tile: %v", got)
	}
}

func TestRangedCodeBatchAndUpdateReuseGitSnapshot(t *testing.T) {
	f, sha := rangedRefFixture(t)
	log, _, _ := observeCodeGit(t, false)
	batch := f.result("object.batch", map[string]any{"ops": []any{
		fitOp("object.create", rangedRefCreate()),
		fitOp("object.update", map[string]any{"id": "$0", "size": "fit", "props": map[string]any{"caption": "fitted"}}),
	}})
	results := batch["results"].([]any)
	id := idOf(asMap(results[0]))
	assertOneRangedGitRead(t, log)
	assertRangedRefAnchor(t, f, id, sha)
	o := f.board.Objects()[id]
	if len(f.board.Objects()) != 1 || batch["revision"] != 1.0 || o.Props["caption"] != "fitted" || o.Frame.H >= 200 {
		t.Fatalf("batch did not fit and update atomically: %+v", o)
	}
	codeFile(t, filepath.Dir(log), filepath.Base(log), "")
	f.result("object.update", map[string]any{"id": id, "props": map[string]any{"caption": "updated"}})
	assertOneRangedGitRead(t, log)
	assertRangedRefAnchor(t, f, id, sha)
}

func TestRangedCodeBatchRollsBackWhenGitBlobIsTooLarge(t *testing.T) {
	f, _ := rangedRefFixture(t)
	id := idOf(f.result("object.create", rangedRefCreate()))
	large := rangedRefCreate()
	asMap(large["props"])["path"] = "wide.go"
	reply := f.call("object.batch", map[string]any{"ops": []any{
		fitOp("object.update", map[string]any{"id": id, "props": map[string]any{"caption": "must not be kept"}}),
		fitOp("object.create", large),
	}})
	code, msg := errorOf(reply)
	if code != api.CodeUnreadable || !strings.Contains(msg, "op 1") || !strings.Contains(msg, "1 MiB") {
		t.Fatalf("want labelled refusal of oversized blob: %v", reply)
	}
	if len(f.board.Objects()) != 1 || f.board.Objects()[id].Props["caption"] != nil {
		t.Fatalf("failed batch kept a partial write: %v", f.board.Objects())
	}
}

func TestSlowRangedCodeGitDoesNotBlockOtherBoardRPC(t *testing.T) {
	for _, upsert := range []bool{false, true} {
		name := "create"
		if upsert {
			name = "revalidate-upsert"
		}
		t.Run(name, func(t *testing.T) {
			f, sha := rangedRefFixture(t)
			other := f.result("board.open", map[string]any{"root": t.TempDir()})["board"]
			_, entered, release := observeCodeGit(t, true)
			params := rangedRefCreate()
			params["board"] = f.board.ID()
			method := "object.create"
			if upsert {
				method = "object.upsert"
				params["key"] = "sample"
			}
			c := &conn{}
			write := make(chan map[string]any, 1)
			finished := make(chan struct{})
			go func() {
				defer close(finished)
				write <- asMap(f.router.HandleConn(map[string]any{"id": "write", "method": method, "params": params}, c))
			}()
			defer func() {
				c.close()
				_ = os.WriteFile(release, nil, 0o600)
				waitFor(t, finished, "the Git write to stop")
			}()
			until := time.After(2 * time.Second)
			tick := time.NewTicker(5 * time.Millisecond)
			defer tick.Stop()
			for {
				if _, err := os.Stat(entered); err == nil {
					break
				}
				select {
				case <-tick.C:
				case <-until:
					t.Fatal("write did not reach the gated Git subprocess")
				}
			}
			read := make(chan map[string]any, 1)
			go func() {
				read <- asMap(f.router.HandleConn(map[string]any{
					"id": "read", "method": "board.get", "params": map[string]any{"board": other},
				}, &conn{}))
			}()
			select {
			case reply := <-read:
				if reply["ok"] != true {
					t.Fatalf("unrelated board read: %v", reply)
				}
			case <-time.After(time.Second):
				t.Fatal("unrelated board read waited for the blocked Git lookup")
			}
			var holder string
			if upsert {
				holder = idOf(f.result("object.create", map[string]any{
					"type": "code", "board": f.board.ID(), "props": map[string]any{"key": "sample", "path": "sample.go"},
				}))
			}
			codeFile(t, filepath.Dir(release), filepath.Base(release), "")
			select {
			case reply := <-write:
				if upsert {
					code, _ := errorOf(reply)
					if code != api.CodeConflict || len(f.board.Objects()) != 1 || f.board.Objects()[holder].Props["ref"] != nil {
						t.Fatalf("the stale upsert plan touched the new holder: %v, objects %v", reply, f.board.Objects())
					}
				} else {
					if reply["ok"] != true {
						t.Fatalf("write failed after releasing Git: %v", reply)
					}
					assertRangedRefAnchor(t, f, idOf(asMap(reply["result"])), sha)
				}
			case <-time.After(2 * time.Second):
				t.Fatal("write did not finish after releasing Git")
			}
		})
	}
}
