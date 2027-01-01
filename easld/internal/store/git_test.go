package store

import (
	"os"
	"path/filepath"
	"testing"
)

func TestRealPathKeepsMissingComponents(t *testing.T) {
	dir := t.TempDir()
	resolved, err := filepath.EvalSymlinks(dir)
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(dir, "deleted", "nested", "file.go")
	want := filepath.ToSlash(filepath.Join(resolved, "deleted", "nested", "file.go"))
	if got := realPath(path); got != want {
		t.Fatalf("realPath(%q) = %q, want %q", path, got, want)
	}
}

func TestCommonDirOfAcceptsAbsolutePath(t *testing.T) {
	gitDir, common := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(gitDir, "commondir"), []byte(common+"\n"), 0600); err != nil {
		t.Fatal(err)
	}
	if got, want := commonDirOf(gitDir), Standardized(common); got != want {
		t.Fatalf("commonDirOf(%q) = %q, want %q", gitDir, got, want)
	}
}
