package measure

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/twaldin/easl/easld/internal/api"
)

func changesFile(t *testing.T, root, name, data string) {
	t.Helper()
	path := filepath.Join(root, name)
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(data), 0o600); err != nil {
		t.Fatal(err)
	}
}

func changesRepo(t *testing.T) string {
	t.Helper()
	t.Setenv("GIT_CONFIG_GLOBAL", os.DevNull)
	t.Setenv("GIT_CONFIG_NOSYSTEM", "1")
	root := t.TempDir()
	git(t, root, "init", "-q", "-b", "main")
	changesFile(t, root, "sub/tracked", "old\n")
	changesFile(t, root, "top", "original\n")
	git(t, root, "add", ".")
	git(t, root, "commit", "-qm", "initial")
	return root
}

func changesRead(t *testing.T, root string, props map[string]any, offset, limit int) api.ChangesPreview {
	t.Helper()
	got, err := ReadChangesPreview(t.Context(), props, root, offset, limit)
	if err != nil {
		t.Fatal(err)
	}
	return got
}

func TestChangesPreviewDeletionOnlyHunkJumpsToNewBoundary(t *testing.T) {
	for _, tc := range []struct {
		header string
		body   string
		want   []int
	}{
		{"@@ -4 +3,0 @@", "-removed\n", []int{3}},
		{"@@ -7,2 +6,0 @@", "-removed\n-last line at EOF\n\\ No newline at end of file\n", []int{6, 6}},
	} {
		t.Run(tc.header, func(t *testing.T) {
			window := changesWindow{offset: 5, limit: 3}
			patch := "diff --git a/a.go b/a.go\nindex 1111111..2222222 100644\n--- a/a.go\n+++ b/a.go\n" + tc.header + "\n" + tc.body
			window.add([]byte(patch))
			got := window.view.Targets
			if len(got) != 1 || got[0].Path != "a.go" || got[0].FirstRow != 0 || !slices.Equal(got[0].LineNumbers, tc.want) {
				t.Fatalf("deletion targets = %+v, want a.go:%v", got, tc.want)
			}
		})
	}
}

func TestChangesPreviewWorktreeAndPaths(t *testing.T) {
	root := changesRepo(t)
	if got := changesRead(t, root, nil, 99, 400); got.TotalLines != 0 || got.Offset != 0 || got.Lines == nil || len(got.Lines) != 0 || got.Truncated {
		t.Fatalf("clean preview: %+v", got)
	}
	changesFile(t, root, "sub/tracked", "staged\n")
	git(t, root, "add", "sub/tracked")
	changesFile(t, root, "sub/tracked", "staged\nand unstaged\n")
	changesFile(t, root, "sub/z-new", "later\n")
	changesFile(t, root, "sub/a-new", "earlier\n")
	changesFile(t, root, "top", "modified outside the board directory\n")
	got := changesRead(t, filepath.Join(root, "sub"), nil, 0, 400)
	for _, line := range []string{"diff --git a/sub/tracked b/sub/tracked", "-old", "+staged", "+and unstaged", "+earlier", "+later"} {
		if !slices.Contains(got.Lines, line) {
			t.Fatalf("missing %q in %v", line, got.Lines)
		}
	}
	if slices.Index(got.Lines, "+earlier") > slices.Index(got.Lines, "+later") || strings.Contains(strings.Join(got.Lines, "\n"), "outside the board") || got.Truncated {
		t.Fatalf("scope/order: %+v", got)
	}
	want := []string{"@@ -0,0 +1 @@", "+later"}
	got = changesRead(t, root, map[string]any{"paths": []any{filepath.Join(root, "sub/z-new")}}, 5, 2)
	if got.Offset != 5 || got.TotalLines != 7 || !slices.Equal(got.Lines, want) || got.Truncated {
		t.Fatalf("window: %+v", got)
	}
	got = changesRead(t, root, map[string]any{"paths": []string{"sub/z-new"}}, 10_000, 5)
	if got.Offset != got.TotalLines-1 || !slices.Equal(got.Lines, []string{"+later"}) || got.Truncated {
		t.Fatalf("clamped: %+v", got)
	}
	changesFile(t, root, "sub/[a].txt", "literal bracket name\n")
	changesFile(t, root, "sub/a.txt", "not the literal bracket name\n")
	got = changesRead(t, root, map[string]any{"paths": []string{"sub/[a].txt"}}, 0, 400)
	if !slices.Contains(got.Lines, "+literal bracket name") || slices.Contains(got.Lines, "+not the literal bracket name") {
		t.Fatalf("pathspec was not literal: %+v", got)
	}
}

func TestChangesPreviewHeadRefAndLinkedWorktree(t *testing.T) {
	root := changesRepo(t)
	git(t, root, "switch", "-qc", "feature")
	changesFile(t, root, "sub/tracked", "committed on feature\n")
	git(t, root, "commit", "-qam", "feature work")
	featureSHA := git(t, root, "rev-parse", "HEAD")
	git(t, root, "switch", "-q", "main")
	changesFile(t, root, "top", "committed on main\n")
	git(t, root, "commit", "-qam", "main work")
	want := []string{"-old", "+committed on feature"}
	for _, props := range []map[string]any{
		{"head": "feature"}, {"head": "feature", "base": "head"}, {"head": featureSHA, "base": "main"}, {"ref": "feature"},
	} {
		got := changesRead(t, root, props, 5, 400)
		if !slices.Equal(got.Lines, want) {
			t.Fatalf("commits preview for %v: %+v", props, got)
		}
	}
	for _, base := range []string{"HEAD", "head"} {
		got := changesRead(t, root, map[string]any{"ref": "feature", "base": base}, 0, 400)
		if got.TotalLines != 0 || len(got.Lines) != 0 || got.Truncated {
			t.Fatalf("non-live ref against %s: %+v", base, got)
		}
	}
	linked := filepath.Join(t.TempDir(), "feature")
	git(t, root, "worktree", "add", "-q", linked, "feature")
	changesFile(t, linked, "sub/tracked", "working tree on feature\n")
	changesFile(t, linked, "top", "outside the linked subdirectory\n")
	got := changesRead(t, filepath.Join(root, "sub"), map[string]any{"ref": "feature"}, 5, 400)
	if !slices.Equal(got.Lines, []string{"-old", "+working tree on feature"}) {
		t.Fatalf("ref live in linked worktree, scoped to board's directory: %+v", got)
	}
	if got.Worktree == nil || *got.Worktree != RealPath(linked) || len(got.Targets) != 1 || got.Targets[0].Path != "sub/tracked" {
		t.Fatalf("row targets must name the resolved worktree and repository-relative file: %+v", got)
	}
	got = changesRead(t, filepath.Join(root, "sub"), map[string]any{"ref": "feature", "base": "HEAD"}, 5, 400)
	if !slices.Equal(got.Lines, []string{"-committed on feature", "+working tree on feature"}) {
		t.Fatalf("live ref against HEAD includes working tree changes: %+v", got)
	}
	got = changesRead(t, root, map[string]any{"root": filepath.Join(linked, "sub")}, 5, 400)
	if !slices.Equal(got.Lines, []string{"-committed on feature", "+working tree on feature"}) {
		t.Fatalf("explicit linked root uses its HEAD: %+v", got)
	}
	for _, args := range [][]string{{"worktree", "remove", "--force", linked}, {"branch", "-D", "feature"}} {
		git(t, root, args...)
	}
	got = changesRead(t, root, map[string]any{"ref": "feature", "refSha": featureSHA}, 5, 400)
	if !slices.Equal(got.Lines, want) {
		t.Fatalf("deleted branch fallback: %+v", got)
	}
}

func TestChangesPreviewHeadUsesRoot(t *testing.T) {
	root := changesRepo(t)
	linked := filepath.Join(t.TempDir(), "feature")
	git(t, root, "worktree", "add", "-qb", "feature", linked)
	changesFile(t, linked, "sub/tracked", "committed under sub\n")
	changesFile(t, linked, "top", "committed outside sub\n")
	git(t, linked, "commit", "-qam", "feature work")

	want := []string{"-old", "+committed under sub"}
	got := changesRead(t, root, map[string]any{"head": "feature", "root": "sub"}, 5, 400)
	if !slices.Equal(got.Lines, want) {
		t.Fatalf("head scoped to the relative root: %+v", got)
	}
	got = changesRead(t, root, map[string]any{
		"head": "HEAD", "root": filepath.Join(linked, "sub"), "paths": []string{"tracked"},
	}, 5, 400)
	if !slices.Equal(got.Lines, want) {
		t.Fatalf("head and relative path resolved in the linked root: %+v", got)
	}
}

func TestChangesPreviewSourceErrors(t *testing.T) {
	root, other := changesRepo(t), changesRepo(t)
	outside := filepath.Join(other, "top")
	if err := os.Symlink(outside, filepath.Join(root, "escape")); err != nil {
		t.Fatal(err)
	}
	unborn := t.TempDir()
	git(t, unborn, "init", "-q", "-b", "main")
	for _, tc := range []struct {
		name, dir string
		props     map[string]any
		want      string
	}{
		{"outside", root, map[string]any{"paths": []string{outside}}, api.CodeRefused},
		{"symlink escaping", root, map[string]any{"paths": []string{"escape"}}, api.CodeRefused},
		{"other repository", root, map[string]any{"root": other}, api.CodeRefused},
		{"head with other repository", root, map[string]any{"head": "main", "root": other}, api.CodeRefused},
		{"unknown head", root, map[string]any{"head": "missing"}, api.CodeNotFound},
		{"unknown base", root, map[string]any{"base": "unknown"}, api.CodeNotFound},
		{"unknown ref", root, map[string]any{"ref": "unknown"}, api.CodeNotFound},
		{"bad base text", root, map[string]any{"base": "--other"}, api.CodeInvalidParams},
		{"bad ref text", root, map[string]any{"ref": "not a revision"}, api.CodeInvalidParams},
		{"head and ref", root, map[string]any{"head": "main", "ref": "main"}, api.CodeInvalidParams},
		{"ref and root", root, map[string]any{"ref": "main", "root": root}, api.CodeInvalidParams},
		{"no repository", t.TempDir(), nil, api.CodeNotFound},
		{"no commits", unborn, nil, api.CodeNotFound},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := ReadChangesPreview(t.Context(), tc.props, tc.dir, 0, 200)
			if typed, ok := err.(*ChangesPreviewError); !ok || typed.Kind != tc.want {
				t.Fatalf("got %v, want %s", err, tc.want)
			}
		})
	}
}

func TestChangesPreviewBoundsAndDecodesDiff(t *testing.T) {
	root := changesRepo(t)
	changesFile(t, root, "sub/tracked", "\ttrim\r\n\xff\n"+strings.Repeat("😀", 530)+"\n")
	changesFile(t, root, "binary", "before\x00after")
	got := changesRead(t, root, nil, 0, 400)
	for _, line := range []string{"+\ttrim", "+\uFFFD", "+" + strings.Repeat("😀", 511), "Binary files /dev/null and b/binary differ"} {
		if !slices.Contains(got.Lines, line) {
			t.Fatalf("missing expected decoded line (runes %d); result had %d lines", utf8.RuneCountInString(line), got.TotalLines)
		}
	}
	if got.TruncatedLine == nil || !*got.TruncatedLine || got.Truncated {
		t.Fatalf("line bounds: %+v", got)
	}
	for _, line := range got.Lines {
		if strings.ContainsAny(line, "\x00\n") || utf8.RuneCountInString(line) > 512 {
			t.Fatalf("invalid line: %q", line)
		}
	}
	// Force Git to emit NULs in a text diff, rather than only testing its binary detection.
	changesFile(t, root, ".gitattributes", "sub/tracked text diff\n")
	changesFile(t, root, "sub/tracked", "before\x00after\n")
	got = changesRead(t, root, map[string]any{"paths": []string{"sub/tracked"}}, 0, 400)
	if !slices.Contains(got.Lines, "+before\uFFFDafter") {
		t.Fatalf("forced-text patch leaked or dropped NUL: %+v", got)
	}
	changesFile(t, root, "sub/tracked", "first complete line\n"+strings.Repeat("x", changesPreviewByteLimit)+"\n")
	got = changesRead(t, root, map[string]any{"paths": []string{"sub/tracked"}}, ChangesPreviewLineLimit, 400)
	if !got.Truncated || got.TruncatedLine != nil || !slices.Equal(got.Lines, []string{"+first complete line"}) || got.Offset != got.TotalLines-1 {
		t.Fatalf("only complete lines should survive the byte cap: %+v", got)
	}
	changesFile(t, root, "sub/tracked", strings.Repeat("x\n", ChangesPreviewLineLimit))
	got = changesRead(t, root, map[string]any{"paths": []string{"sub/tracked"}}, ChangesPreviewLineLimit, 400)
	if !got.Truncated || got.TotalLines != ChangesPreviewLineLimit || got.Offset != ChangesPreviewLineLimit-1 || !slices.Equal(got.Lines, []string{"+x"}) {
		t.Fatalf("line cap: %+v", got)
	}
}

func TestChangesPreviewTargetsPastFirstWindowInQuotedPath(t *testing.T) {
	root := changesRepo(t)
	name := "sub/café notes.txt"
	var before, after strings.Builder
	for i := 1; i <= 239; i++ {
		fmt.Fprintf(&before, "old line %d\n", i)
	}
	before.WriteString("-- a/looks-like-a-header\n")
	after.WriteString("++ /dev/null\n")
	for i := 2; i <= 240; i++ {
		fmt.Fprintf(&after, "new line %d\n", i)
	}
	changesFile(t, root, name, before.String())
	git(t, root, "add", ".")
	git(t, root, "commit", "-qm", "quoted name")
	changesFile(t, root, name, after.String())

	got := changesRead(t, filepath.Join(root, "sub"), nil, 244, 3)
	if !slices.Equal(got.Lines, []string{"--- a/looks-like-a-header", "+++ /dev/null", "+new line 2"}) {
		t.Fatalf("different rows in clipped hunk: %q", got.Lines)
	}
	if got.Worktree == nil || *got.Worktree != RealPath(root) || len(got.Targets) != 1 {
		t.Fatalf("clipped hunk lost its worktree or file: %+v", got)
	}
	target := got.Targets[0]
	if target.Path != name || target.FirstRow != 0 || target.Missing || !slices.Equal(target.LineNumbers, []int{1, 1, 2}) {
		t.Fatalf("clipped hunk targets: %+v", target)
	}
}

func TestChangesPreviewTargetsRenamedAndDeletedFiles(t *testing.T) {
	root := changesRepo(t)
	name, renamed := "sub/tracked", "sub/renamed with spaces"
	current := strings.Repeat("unchanged line\n", 9)
	changesFile(t, root, name, current+"removed\n")
	git(t, root, "commit", "-qam", "content to trim")
	git(t, root, "mv", name, renamed)
	changesFile(t, root, renamed, current)

	got := changesRead(t, root, nil, 50_000, 3)
	if !slices.Equal(got.Lines, []string{"-removed"}) || len(got.Targets) != 1 {
		t.Fatalf("clamped window should keep the last removed row's target: %+v", got)
	}
	if target := got.Targets[0]; target.Path != renamed || target.FirstRow != 0 || target.Missing || !slices.Equal(target.LineNumbers, []int{9}) {
		t.Fatalf("removed EOF line should open the nearest line at the new path: %+v", target)
	}

	if err := os.Remove(filepath.Join(root, renamed)); err != nil {
		t.Fatal(err)
	}
	got = changesRead(t, root, nil, 50_000, 3)
	if !slices.Equal(got.Lines, []string{"-removed"}) || len(got.Targets) != 1 || !got.Targets[0].Missing {
		t.Fatalf("removed file should have an unavailable target: %+v", got)
	}
}

func TestChangesPreviewUntrackedBudget(t *testing.T) {
	root := changesRepo(t)
	for i := byte(0); i <= changesUntrackedLimit; i++ {
		changesFile(t, root, "new/"+string([]byte{'a' + i/26, 'a' + i%26}), "body\n")
	}
	got := changesRead(t, root, nil, ChangesPreviewLineLimit, 200)
	if !got.Truncated || got.TotalLines != changesUntrackedLimit*7 || !slices.Equal(got.Lines, []string{"+body"}) {
		t.Fatalf("untracked file cap: %+v", got)
	}
}

func TestChangesPreviewSharesByteBudgetAcrossPatches(t *testing.T) {
	root := changesRepo(t)
	changesFile(t, root, "sub/tracked", strings.Repeat(strings.Repeat("a", 2000)+"\n", 300))
	changesFile(t, root, "untracked", strings.Repeat(strings.Repeat("b", 2000)+"\n", 300))
	got := changesRead(t, root, nil, ChangesPreviewLineLimit, 200)
	if !got.Truncated || got.TotalLines <= 310 || got.TotalLines >= 600 || !slices.Equal(got.Lines, []string{"+" + strings.Repeat("b", 511)}) {
		t.Fatalf("tracked and untracked patches should share the scan budget: %+v", got)
	}
}

func TestChangesPreviewIgnoresDiffCommandsAndPresentationConfig(t *testing.T) {
	root := changesRepo(t)
	changesFile(t, root, ".gitattributes", "sub/tracked filter=local diff=local\n")
	changesFile(t, root, "sub/tracked", "new\n")
	before := changesRead(t, root, nil, 0, 400)
	for key, val := range map[string]string{
		"diff.external":         "exit 42",
		"diff.local.textconv":   "exit 42",
		"color.ui":              "always",
		"diff.noprefix":         "true",
		"diff.mnemonicPrefix":   "true",
		"diff.relative":         "true",
		"filter.local.clean":    "exit 42",
		"filter.local.process":  "exit 42",
		"filter.local.required": "true",
	} {
		git(t, root, "config", key, val)
	}
	after := changesRead(t, root, nil, 0, 400)
	if !slices.Equal(after.Lines, before.Lines) {
		t.Fatalf("local configuration changed the patch:\n before %q\n after %q", before.Lines, after.Lines)
	}
}
