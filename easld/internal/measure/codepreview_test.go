package measure

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"
)

func TestCodePreviewReadsLiveWorktreesAndPinnedBlobs(t *testing.T) {
	parent, repo, board := gitBoard(t)
	write(t, board, "a.go", "committed", "target")
	write(t, repo, "outside.go", "outside")
	long := strings.Repeat("x", codePreviewByteLimit+1)
	write(t, board, "long.txt", long)
	if err := os.Symlink("../outside.go", filepath.Join(board, "link.go")); err != nil {
		t.Fatal(err)
	}
	git(t, repo, "add", ".")
	git(t, repo, "commit", "-qm", "sources")
	sha := git(t, repo, "rev-parse", "HEAD")
	git(t, repo, "branch", "objects")
	wt := filepath.Join(parent, "worktree")
	git(t, repo, "worktree", "add", "-qb", "feature", wt)
	write(t, board, "a.go", "main")
	write(t, filepath.Join(wt, "board"), "a.go", "worktree")

	for _, test := range []struct {
		name  string
		props map[string]any
		lines []string
	}{
		{"live", map[string]any{"path": "a.go", "ref": "feature"}, []string{"worktree"}},
		{"absolute-remap", map[string]any{"path": filepath.Join(board, "a.go"), "ref": "feature"}, []string{"worktree"}},
		{"ref-objects", map[string]any{"path": "a.go", "ref": "objects"}, []string{"committed", "target"}},
		{"last-known-sha", map[string]any{"path": "a.go", "ref": "deleted", "refSha": sha}, []string{"committed", "target"}},
		{"explicit-pin", map[string]any{"path": "a.go", "ref": "feature", "pinnedCommit": sha}, []string{"committed", "target"}},
	} {
		t.Run(test.name, func(t *testing.T) {
			got, err := ReadCodePreview(t.Context(), test.props, board, 0, 200)
			if err != nil || !reflect.DeepEqual(got.Lines, test.lines) {
				t.Fatalf("lines=%q err=%v, want %q", got.Lines, err, test.lines)
			}
		})
	}
	for _, props := range []map[string]any{
		{"path": "link.go", "pinnedCommit": sha},
		{"path": "../outside.go", "ref": "objects"},
		{"path": filepath.Join(repo, "outside.go"), "ref": "feature"},
		{"path": "outside.go", "root": repo},
	} {
		got, err := ReadCodePreview(t.Context(), props, board, 0, 200)
		var source *SourceError
		if !errors.As(err, &source) || source.Kind != "refused" || len(got.Lines) != 0 {
			t.Errorf("%v returned %q, %v; want a refusal", props, got.Lines, err)
		}
	}
	got, err := ReadCodePreview(t.Context(), map[string]any{"path": "long.txt", "pinnedCommit": sha}, board, 0, 200)
	if err != nil || !got.Truncated || got.TruncatedLine == nil || !*got.TruncatedLine || !reflect.DeepEqual(got.Lines, []string{long[:512]}) {
		t.Fatalf("bounded blob: %+v, %v", got, err)
	}
}

func TestCodePreviewPinnedRegularBlobDoesNotReadLiveSymlink(t *testing.T) {
	_, repo, board := gitBoard(t)
	write(t, board, "a.go", "safe")
	write(t, repo, "outside.go", "outside")
	git(t, repo, "add", ".")
	git(t, repo, "commit", "-qm", "sources")
	path := filepath.Join(board, "a.go")
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("../outside.go", path); err != nil {
		t.Fatal(err)
	}
	got, err := ReadCodePreview(t.Context(), map[string]any{"path": "a.go", "pinnedCommit": "HEAD"}, board, 0, 1)
	if err != nil || !reflect.DeepEqual(got.Lines, []string{"safe"}) {
		t.Fatalf("pin followed live symlink: %q, %v", got.Lines, err)
	}
}

func TestCodePreviewGitAdmissionIsIndependentOfLegacyGit(t *testing.T) {
	_, repo, board := gitBoard(t)
	write(t, board, "a.go", "pinned")
	git(t, repo, "add", ".")
	git(t, repo, "commit", "-qm", "sources")
	for range cap(gitSlots) {
		gitSlots <- struct{}{}
	}
	defer func() {
		for range cap(gitSlots) {
			<-gitSlots
		}
	}()
	ctx, cancel := context.WithTimeout(t.Context(), 2*time.Second)
	defer cancel()
	got, err := ReadCodePreview(ctx, map[string]any{"path": "a.go", "pinnedCommit": "HEAD"}, board, 0, 1)
	if err != nil || !reflect.DeepEqual(got.Lines, []string{"pinned"}) {
		t.Fatalf("preview blocked on a legacy Git slot: %q, %v", got.Lines, err)
	}
}
