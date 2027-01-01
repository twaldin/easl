package measure

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/twaldin/easl/easld/internal/api"
)

const (
	changesPreviewByteLimit = 1 << 20
	ChangesPreviewLineLimit = 50_000
	changesUntrackedLimit   = 64
	changesGitTimeout       = 3 * time.Second
)

// Preview subprocesses must not occupy slots used by calls holding the board lock.
var changesPreviewGitSlots = make(chan struct{}, 2)

type ChangesPreviewError struct {
	Kind    string
	Message string
}

func (e *ChangesPreviewError) Error() string { return e.Message }

// ReadChangesPreview reads a window of the bounded unified diff for a changes tile.
func ReadChangesPreview(ctx context.Context, props map[string]any, boardRoot string, offset, limit int) (api.ChangesPreview, error) {
	ctx = context.WithValue(ctx, gitSlotsKey{}, changesPreviewGitSlots)
	git := changesGit{ctx: ctx, remaining: changesPreviewByteLimit}
	window := changesWindow{view: api.ChangesPreview{Lines: []string{}}, offset: offset, limit: limit}
	err := git.read(props, boardRoot, &window)
	if ctx.Err() != nil {
		return api.ChangesPreview{}, ctx.Err()
	}
	if changesGitError(err, "outputTooLarge") {
		window.view.Truncated = true
	} else if err != nil {
		return api.ChangesPreview{}, err
	}
	window.view.Offset = min(offset, max(0, window.view.TotalLines-1))
	if window.view.TotalLines != 0 && len(window.view.Lines) == 0 {
		window.appendLine(window.last, window.lastPath, window.lastLine)
	}
	if len(window.view.Targets) != 0 {
		window.view.Worktree = new(window.root)
		tree, _ := os.OpenRoot(window.root)
		if tree != nil {
			defer tree.Close()
		}
		for i := range window.view.Targets {
			target := &window.view.Targets[i]
			target.Missing = true
			if tree != nil {
				info, err := tree.Lstat(target.Path)
				target.Missing = err != nil || !info.Mode().IsRegular()
			}
		}
	}
	return window.view, nil
}

type changesGit struct {
	ctx       context.Context
	remaining int
}

func (g *changesGit) run(w *Worktree, allowed []int, args ...string) ([]byte, error) {
	if g.remaining == 0 {
		return nil, &GitError{Kind: "outputTooLarge"}
	}
	cmd := []string{"--git-dir=" + w.GitDir, "--work-tree=" + w.Toplevel, "--literal-pathspecs", "-c", "core.fsmonitor=false"}
	out, err := RunGitContext(g.ctx, append(cmd, args...), w.Toplevel, allowed, g.remaining, changesGitTimeout)
	g.remaining -= len(out)
	return out, err
}

// A quiet rev-parse exits 1 for a revision that doesn't name a commit, rather than a Git failure.
func (g *changesGit) commit(revision string, w *Worktree) (string, error) {
	out, err := g.run(w, nil, "rev-parse", "--verify", "--quiet", "--end-of-options", revision+"^{commit}")
	if git, ok := err.(*GitError); ok && git.Kind == "failed" && git.Status == 1 {
		return "", nil
	}
	return strings.TrimSpace(string(out)), err
}

func (g *changesGit) requireCommit(revision string, w *Worktree) (string, error) {
	sha, err := g.commit(revision, w)
	if err == nil && sha == "" {
		err = &ChangesPreviewError{api.CodeNotFound, fmt.Sprintf("unknown commit %q", revision)}
	}
	return sha, err
}

func (g *changesGit) read(props map[string]any, boardRoot string, window *changesWindow) error {
	head, _ := props["head"].(string)
	ref, _ := props["ref"].(string)
	root, _ := props["root"].(string)
	base, _ := props["base"].(string)
	switch {
	case head != "" && ref != "":
		return &ChangesPreviewError{api.CodeInvalidParams, "give head or ref, not both"}
	case ref != "" && root != "":
		return &ChangesPreviewError{api.CodeInvalidParams, "give ref or root, not both"}
	case head != "" && !IsRevision(head):
		return &ChangesPreviewError{api.CodeInvalidParams, "invalid head revision"}
	case ref != "" && !IsRevision(ref):
		return &ChangesPreviewError{api.CodeInvalidParams, "invalid ref revision"}
	case base != "" && !IsRevision(base):
		return &ChangesPreviewError{api.CodeInvalidParams, "invalid base revision"}
	}
	if base == "" {
		base = "HEAD"
		if head != "" || ref != "" {
			base = "merge-base"
		}
	}
	boardRoot = RealPath(boardRoot)
	board := WorktreeContaining(boardRoot)
	if board == nil {
		return &ChangesPreviewError{api.CodeNotFound, "not in a git repository"}
	}
	w, dir := board, boardRoot
	var reviewedHead, headSHA string
	if ref != "" {
		known, _ := props["refSha"].(string)
		target, err := resolveRefTarget(ref, known, board, g.commit)
		if err != nil {
			var failure *RefFailure
			if errors.As(err, &failure) {
				return &ChangesPreviewError{api.CodeNotFound, DescribeRefFailure(err, ref)}
			}
			return err
		}
		if target.live != nil {
			w, dir, reviewedHead = target.live, target.live.Toplevel, target.sha
			if place, ok := board.RelativePath(boardRoot); ok {
				dir = filepath.Join(dir, place)
			}
		} else {
			headSHA = target.sha
		}
	} else if root != "" {
		dir = RealPath(changesAbsolute(boardRoot, root))
		w = WorktreeContaining(dir)
		if w == nil || w.CommonDir != board.CommonDir {
			return &ChangesPreviewError{api.CodeRefused, "root is not a worktree of the board's repository"}
		}
	}
	w.Toplevel = RealPath(w.Toplevel)
	window.root = w.Toplevel
	specs, err := changesPathspecs(props["paths"], dir, w.Toplevel)
	if err != nil {
		return err
	}
	// Without a live worktree, HEAD means the ref's own commit.
	if ref != "" && headSHA != "" && (base == "HEAD" || base == "head") {
		return nil
	}
	if reviewedHead == "" {
		reviewedHead, err = g.requireCommit("HEAD", w)
		if err != nil {
			return err
		}
	}
	if head != "" {
		headSHA, err = g.requireCommit(head, w)
		if err != nil {
			return err
		}
	}
	baseSHA := reviewedHead
	switch base {
	case "HEAD", "head":
	case "merge-base":
		branch := w.DefaultBranch()
		if branch == "" {
			return &ChangesPreviewError{api.CodeNotFound, "repository has no default branch"}
		}
		baseSHA, err = g.requireCommit(branch, w)
	default:
		baseSHA, err = g.requireCommit(base, w)
	}
	if err != nil {
		return err
	}
	if headSHA != "" || base == "merge-base" {
		tip := reviewedHead
		if headSHA != "" {
			tip = headSHA
		}
		if tip != baseSHA {
			out, err := g.run(w, nil, "merge-base", baseSHA, tip)
			if git, ok := err.(*GitError); ok && git.Kind == "failed" && git.Status == 1 {
				return &ChangesPreviewError{api.CodeNotFound, "the revisions have no merge base"}
			}
			if err != nil {
				return err
			}
			baseSHA = strings.TrimSpace(string(out))
		}
	}
	args := []string{"-c", "diff.noprefix=false", "-c", "diff.mnemonicPrefix=false", "-c", "diff.relative=false", "-c", "diff.suppressBlankEmpty=false"}
	if headSHA == "" {
		// Working-tree diffs can run configured clean/process filters even with --no-textconv.
		keys, err := g.run(w, []int{0, 1}, "config", "--null", "--name-only", "--get-regexp", `^filter\..*\.(clean|process|required)$`)
		if err != nil {
			return err
		}
		for key := range strings.SplitSeq(string(keys), "\x00") {
			if key == "" {
				continue
			}
			if strings.ContainsRune(key, '=') {
				return errors.New("cannot disable a Git filter whose name contains '='")
			}
			value := ""
			if strings.HasSuffix(key, ".required") {
				value = "false"
			}
			args = append(args, "-c", key+"="+value)
		}
	}
	args = append(args, "diff", "--no-ext-diff", "--no-textconv", "--color=never", "--no-relative", "-M", "-U3", "--src-prefix=a/", "--dst-prefix=b/", "--submodule=short", "--ignore-submodules=dirty")
	// Navigation uses the standard unified diff markers even with user-configured indicators.
	args = append(args, "--output-indicator-new=+", "--output-indicator-old=-", "--output-indicator-context= ")
	diff := append(args, baseSHA)
	if headSHA != "" {
		diff = append(diff, headSHA)
	}
	err = g.patch(w, window, nil, append(append(diff, "--"), specs...)...)
	if err != nil || headSHA != "" || window.view.Truncated {
		return err
	}
	others, err := g.run(w, nil, append([]string{"ls-files", "-z", "--others", "--exclude-standard", "--"}, specs...)...)
	if err != nil {
		return err
	}
	return g.untracked(w, window, args, others)
}

func (g *changesGit) untracked(w *Worktree, window *changesWindow, args []string, others []byte) error {
	// ls-files emits untracked paths in byte order, with directories of embedded repos ending in '/'.
	added := 0
	for name := range bytes.SplitSeq(others, []byte{0}) {
		if len(name) == 0 || name[len(name)-1] == '/' {
			continue
		}
		path := string(name)
		absolute := filepath.Join(w.Toplevel, path)
		if _, err := changesPathspec(w.Toplevel, filepath.Dir(absolute)); err != nil {
			return err
		}
		st, err := os.Lstat(absolute)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return err
		}
		if !st.Mode().IsRegular() && st.Mode()&os.ModeSymlink == 0 {
			continue
		}
		if added == changesUntrackedLimit {
			window.view.Truncated = true
			break
		}
		added++
		if path == "-" {
			path = "./-" // A lone dash means stdin even after -- in a no-index diff.
		}
		if err := g.patch(w, window, []int{0, 1}, append(args, "--no-index", "--", "/dev/null", path)...); err != nil {
			return err
		}
		if window.view.Truncated {
			break
		}
	}
	return nil
}

func (g *changesGit) patch(w *Worktree, window *changesWindow, allowed []int, args ...string) error {
	out, err := g.run(w, allowed, args...)
	if changesGitError(err, "outputTooLarge") {
		window.add(out[:bytes.LastIndexByte(out, '\n')+1])
	} else if err == nil {
		window.add(out)
	}
	return err
}

func changesGitError(err error, kind string) bool {
	e, ok := err.(*GitError)
	return ok && e.Kind == kind
}

func changesAbsolute(dir, path string) string {
	if filepath.IsAbs(path) {
		return path
	}
	return filepath.Join(dir, path)
}

func changesPathspec(top, absolute string) (string, error) {
	rel, err := filepath.Rel(top, RealPath(absolute))
	if err != nil || rel == ".." || strings.HasPrefix(rel, ".."+string(filepath.Separator)) {
		return "", &ChangesPreviewError{api.CodeRefused, fmt.Sprintf("%q is outside the repository", absolute)}
	}
	return filepath.ToSlash(rel), nil
}

func changesPathspecs(raw any, dir, top string) ([]string, error) {
	var specs []string
	var err error
	add := func(path string) {
		if path != "" && err == nil {
			var spec string
			spec, err = changesPathspec(top, changesAbsolute(dir, path))
			specs = append(specs, spec)
		}
	}
	switch paths := raw.(type) {
	case []string:
		for _, path := range paths {
			add(path)
		}
	case []any:
		for _, path := range paths {
			text, _ := path.(string)
			add(text)
		}
	}
	if len(specs) == 0 {
		add(dir)
	}
	return specs, err
}

type changesWindow struct {
	view          api.ChangesPreview
	offset, limit int
	root          string
	last          []byte
	lastPath      string
	lastLine      int
}

type changesPatch struct {
	oldPath, newPath string
	deleted          bool
	oldLeft, newLeft int
	next, end        int
}

// Read the unshortened patch. A content row can look exactly like a file header.
func (p *changesPatch) advance(raw []byte) int {
	if p.oldLeft > 0 || p.newLeft > 0 {
		if len(raw) == 0 {
			return 0
		}
		switch raw[0] {
		case '-':
			p.oldLeft--
			return max(1, min(p.next, p.end))
		case '+', ' ':
			if raw[0] == ' ' {
				p.oldLeft--
			}
			line := p.next
			p.next++
			p.newLeft--
			return line
		case '\\':
			return 0 // Git's no-newline marker consumes neither side.
		}
	}
	switch {
	case bytes.HasPrefix(raw, []byte("diff --git ")):
		*p = changesPatch{}
	case bytes.HasPrefix(raw, []byte("--- ")):
		p.oldPath = changesHeaderPath(raw[4:], "a/")
	case bytes.HasPrefix(raw, []byte("+++ ")):
		p.deleted = bytes.Equal(raw[4:], []byte("/dev/null"))
		p.newPath = changesHeaderPath(raw[4:], "b/")
	case bytes.HasPrefix(raw, []byte("@@ ")):
		// @@ -start[,count] +start[,count] @@ optional heading
		old, rest, _ := bytes.Cut(raw[3:], []byte{' '})
		right, _, _ := bytes.Cut(rest, []byte{' '})
		_, p.oldLeft = changesHunkRange(old, '-')
		p.next, p.newLeft = changesHunkRange(right, '+')
		p.end = p.next + max(0, p.newLeft-1)
	}
	return 0
}

func changesHunkRange(raw []byte, sign byte) (start, count int) {
	if len(raw) < 2 || raw[0] != sign {
		return 0, 0
	}
	first, length, explicit := bytes.Cut(raw[1:], []byte{','})
	start, _ = strconv.Atoi(string(first))
	if !explicit {
		return start, 1
	}
	count, _ = strconv.Atoi(string(length))
	return start, count
}

func changesHeaderPath(raw []byte, prefix string) string {
	text := string(bytes.TrimSuffix(raw, []byte{'\t'}))
	if strings.HasPrefix(text, `"`) {
		text, _ = strconv.Unquote(text)
	}
	name, ok := strings.CutPrefix(text, prefix)
	if !ok || !utf8.ValidString(name) || refusedInput(name) || !filepath.IsLocal(name) {
		return ""
	}
	return filepath.ToSlash(filepath.Clean(name))
}

func (p *changesPatch) path() string {
	if p.deleted {
		return p.oldPath
	}
	return p.newPath
}

func (w *changesWindow) add(data []byte) {
	var patch changesPatch
	for len(data) != 0 {
		if w.view.TotalLines == ChangesPreviewLineLimit {
			w.view.Truncated = true
			return
		}
		raw, rest, newline := bytes.Cut(data, []byte{'\n'})
		data = rest
		if newline {
			raw = bytes.TrimSuffix(raw, []byte{'\r'})
		}
		if len(w.view.Lines) < w.limit {
			line := patch.advance(raw)
			if w.view.TotalLines < w.offset {
				w.last, w.lastPath, w.lastLine = raw, patch.path(), line
			} else {
				w.appendLine(raw, patch.path(), line)
				w.last = nil
			}
		}
		w.view.TotalLines++
	}
}

func (w *changesWindow) appendLine(raw []byte, path string, line int) {
	if path != "" && line > 0 {
		row := len(w.view.Lines)
		targets := w.view.Targets
		if len(targets) == 0 || targets[len(targets)-1].Path != path {
			targets = append(targets, api.ChangesFileTargets{Path: path, FirstRow: row})
			w.view.Targets = targets
		}
		target := &targets[len(targets)-1]
		target.LineNumbers = append(target.LineNumbers, make([]int, row-target.FirstRow-len(target.LineNumbers))...)
		target.LineNumbers = append(target.LineNumbers, line)
	}
	scan := min(len(raw), codePreviewRuneLimit*utf8.UTFMax)
	text := DecodeUTF8(raw[:scan])
	end, cut := previewRuneLimit(text)
	if cut {
		text = text[:end]
	}
	if cut || scan < len(raw) {
		w.view.TruncatedLine = new(true)
	}
	w.view.Lines = append(w.view.Lines, strings.ReplaceAll(text, "\x00", "\uFFFD"))
}
