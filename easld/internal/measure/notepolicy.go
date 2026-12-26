package measure

import (
	"context"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"unicode/utf8"
)

// pathRefused is the stale reason for a note fence the board file policy will not read.
// It reuses the existing stale status so object.get grows no new state.
const pathRefused = "path refused"

// NoteExcerpt is a note fence read under the board file policy (HostNotes.noteFile).
// Code tile display keeps ExcerptFor: its local reads are intentionally broader.
func (r LinkReading) NoteExcerpt(fence Fence, body []string) Excerpt {
	return r.TrackedExcerpt(fence, nil, body)
}

// TrackedExcerpt is NoteExcerpt for a fence whose range last read captured (nil: unknown).
func (r LinkReading) TrackedExcerpt(fence Fence, captured, body []string) Excerpt {
	fence = r.Fence(fence)
	path, text, err := r.noteSource(fence)
	if err != nil {
		if errors.Is(err, errSymbolMissing) {
			symbol := ""
			if fence.Symbol != nil {
				symbol = *fence.Symbol
			}
			return Excerpt{Lines: orEmpty(captured), Status: stale("symbol " + symbol + " not found in the workspace")}
		}
		return excerptFailure(path, fence.Commit, captured, err)
	}
	return interpretExcerpt(fence, path, text, captured, body)
}

// LiveFile is the file on disk that excerpt shows some of, there or not: "" for one read at a
// commit, and for one the board file policy does not read.
func (r LinkReading) LiveFile(fence Fence, excerpt Excerpt) string {
	if excerpt.Path == "" || r.Fence(fence).Commit != nil || excerpt.Status.Reason == pathRefused {
		return ""
	}
	if filepath.IsAbs(excerpt.Path) {
		return excerpt.Path
	}
	return filepath.Join(r.Root, excerpt.Path)
}

// RefusesFence distinguishes policy refusal from missing files and other read failures.
func (r LinkReading) RefusesFence(fence Fence) bool {
	fence = r.Fence(fence)
	areas := boardAreas(r.Board)
	if areaOf(areas, r.Root) == nil {
		return true
	}
	path, err := r.notePath(fence, areas)
	if err == nil {
		if refusedInput(path) {
			return true
		}
		if !filepath.IsAbs(path) {
			path = filepath.Join(r.Root, path)
		}
		if writtenAreaOf(areas, path) == nil {
			return true
		}
	}
	if err == nil {
		var file noteFileSource
		file, err = authorizeNoteFile(context.Background(), path, fence.Commit, r.Root, areas, true)
		if err == nil && file.blob == "" {
			fd, openErr := openNoFollow(file.path)
			if openErr != nil {
				err = classifyOpenErr(openErr)
			} else {
				syscall.Close(fd)
			}
		}
	}
	var source *SourceError
	return errors.As(err, &source) && source.Kind == "refused"
}

func (r LinkReading) noteSource(fence Fence) (string, string, error) {
	path, areas, err := r.noteRequest(fence)
	if err != nil {
		return path, "", err
	}
	text, err := readNoteFile(path, fence.Commit, r.Root, areas)
	return path, text, err
}

func (r LinkReading) noteRequest(fence Fence) (string, []boardArea, error) {
	areas := boardAreas(r.Board)
	if areaOf(areas, r.Root) == nil {
		return fencePath(fence), nil, &SourceError{Kind: "refused"}
	}
	if fence.Commit != nil && *fence.Commit != "" && !IsRevision(*fence.Commit) {
		return fencePath(fence), nil, &SourceError{Kind: "invalidRevision", Commit: *fence.Commit}
	}
	path, err := r.notePath(fence, areas)
	if err != nil {
		return fencePath(fence), nil, err
	}
	return path, areas, nil
}

func fencePath(fence Fence) string {
	if fence.Path != nil {
		return *fence.Path
	}
	return ""
}

var errSymbolMissing = errors.New("symbol missing")

func (r LinkReading) notePath(fence Fence, areas []boardArea) (string, error) {
	if fence.Path != nil {
		return *fence.Path, nil
	}
	if fence.Symbol == nil {
		return "", errSymbolMissing
	}
	return noteLocate(*fence.Symbol, r.Root, areas)
}

// noteLocate is locateSymbol for a note: candidates are read only through the board policy.
// Without a file that declares the symbol, the error says so, or that a hit was outside that policy
// or else too large to read.
func noteLocate(symbol, root string, areas []boardArea) (string, error) {
	pattern, ok := symbolGrepPattern(symbol)
	if !ok {
		return "", errSymbolMissing
	}
	data, err := RunGit([]string{"grep", "-l", "-I", "-E", "-e", pattern}, root, []int{0, 1}, sourceMaxOutput, sourceTimeout)
	if err != nil || !utf8.Valid(data) {
		return "", errSymbolMissing
	}
	missing := errSymbolMissing
	for _, candidate := range SplitLFOmittingEmpty(string(data)) {
		text, err := readNoteFile(candidate, nil, root, areas)
		if err != nil {
			var se *SourceError
			if errors.As(err, &se) && (se.Kind == "refused" || se.Kind == "tooLarge" && missing == errSymbolMissing) {
				missing = err
			}
			continue
		}
		if SymbolRange(symbol, NoteLines(text)) != nil {
			return candidate, nil
		}
	}
	return "", missing
}

func readNoteFile(path string, commit *string, root string, areas []boardArea) (string, error) {
	source, err := authorizeNoteFile(context.Background(), path, commit, root, areas, true)
	if err != nil {
		return "", err
	}
	var data []byte
	if source.blob == "" {
		// Opening the resolved path with no-follow also refuses a directory swapped
		// for a symlink after authorization.
		data, err = readRegular(source.path, codePreviewByteLimit+1)
	} else {
		data, err = RunGit([]string{"show", "--end-of-options", source.blob}, source.path, nil, codePreviewByteLimit, sourceTimeout)
		if changesGitError(err, "outputTooLarge") {
			return "", &SourceError{Kind: "tooLarge"}
		}
		if err != nil {
			return "", &SourceError{Kind: "notAtCommit", Commit: *commit}
		}
	}
	if len(data) > codePreviewByteLimit {
		return "", &SourceError{Kind: "tooLarge"}
	}
	if err != nil {
		return "", err
	}
	if !utf8.Valid(data) {
		return "", &SourceError{Kind: "unreadable"}
	}
	return string(data), nil
}

type noteFileSource struct {
	path string // resolved live file, or the git directory for blob
	blob string // empty for a live file
}

func authorizeNoteFile(ctx context.Context, path string, commit *string, root string, areas []boardArea, followLinks bool) (noteFileSource, error) {
	if refusedInput(path) {
		return noteFileSource{}, &SourceError{Kind: "refused"}
	}
	requested := path
	if !filepath.IsAbs(path) {
		requested = filepath.Join(root, path)
	}
	requested = StandardPath(requested)
	if commit != nil && *commit != "" {
		if !IsRevision(*commit) {
			return noteFileSource{}, &SourceError{Kind: "invalidRevision", Commit: *commit}
		}
		area := writtenAreaOf(areas, requested)
		if area == nil {
			return noteFileSource{}, &SourceError{Kind: "refused"}
		}
		return authorizePinned(ctx, requested, *commit, area)
	}
	area := areaOf(areas, requested)
	if area == nil {
		return noteFileSource{}, &SourceError{Kind: "refused"}
	}
	if !followLinks {
		// Canonicalize the authorized area, not paths inside it. The descriptor walk
		// must still see and refuse those symlinks, even if their targets are in bounds.
		return noteFileSource{path: filepath.Join(area.Real, area.relative(requested))}, nil
	}
	resolved := RealPath(requested)
	if !pathInside(area.Real, resolved) {
		return noteFileSource{}, &SourceError{Kind: "refused"}
	}
	return noteFileSource{path: resolved}, nil
}

func refusedInput(path string) bool {
	return path == "" || strings.ContainsRune(path, 0) || strings.ContainsAny(path, "\n\r") || strings.HasPrefix(path, "~")
}

func authorizePinned(ctx context.Context, requested, commit string, area *boardArea) (noteFileSource, error) {
	sha, ok := revCommit(ctx, commit, area.Real)
	if !ok {
		return noteFileSource{}, &SourceError{Kind: "unknownCommit", Commit: commit}
	}
	rel := area.relative(requested)
	if rel == ".." || strings.HasPrefix(rel, "../") || filepath.IsAbs(rel) || strings.ContainsAny(rel, "\n\r") {
		return noteFileSource{}, &SourceError{Kind: "refused"}
	}
	if rel == "." {
		return noteFileSource{}, &SourceError{Kind: "notAtCommit", Commit: commit}
	}
	rel = filepath.ToSlash(rel)
	entry, err := RunGitContext(ctx, []string{"--literal-pathspecs", "ls-tree", "-z", sha, "--", rel}, area.Real, nil, 1<<20, sourceTimeout)
	if err != nil || len(entry) == 0 {
		return noteFileSource{}, &SourceError{Kind: "notAtCommit", Commit: commit}
	}
	record := strings.TrimRight(string(entry), "\x00")
	if strings.HasPrefix(record, "120000 ") {
		return noteFileSource{}, &SourceError{Kind: "refused"}
	}
	if !strings.HasPrefix(record, "100644 ") && !strings.HasPrefix(record, "100755 ") {
		return noteFileSource{}, &SourceError{Kind: "notAtCommit", Commit: commit}
	}
	header, _, _ := strings.Cut(record, "\t")
	fields := strings.Fields(header)
	if len(fields) != 3 || fields[1] != "blob" {
		return noteFileSource{}, &SourceError{Kind: "notAtCommit", Commit: commit}
	}
	return noteFileSource{path: area.Real, blob: fields[2]}, nil
}

type boardArea struct {
	Lex  string
	Real string
}

func (a boardArea) relative(path string) string {
	prefix := a.Real
	if pathInside(a.Lex, path) {
		prefix = a.Lex
	}
	rel, _ := filepath.Rel(prefix, path)
	return rel
}

// boardAreas is HostFiles.boardAreas: the board root, plus that same subdirectory in each
// registered worktree, and only when the counterpart resolves to that place.
func boardAreas(boardRoot string) []boardArea {
	lex := cleanAbs(boardRoot)
	if lex == "" {
		return nil
	}
	areas := []boardArea{{Lex: lex, Real: RealPath(lex)}}
	here := WorktreeContaining(areas[0].Real)
	if here == nil {
		return areas
	}
	place, err := filepath.Rel(RealPath(here.Toplevel), areas[0].Real)
	if err != nil || place == ".." || strings.HasPrefix(place, "../") || filepath.IsAbs(place) {
		return areas
	}
	if place == "." {
		place = ""
	}
	for _, w := range here.Siblings() {
		entryReal := RealPath(w.Toplevel)
		if entryReal == "" {
			continue
		}
		canonical := filepath.Join(entryReal, place)
		aliases := []string{
			filepath.Join(w.Toplevel, place),
			cleanAbs(filepath.Join(lex, relPath(areas[0].Real, canonical))),
		}
		for _, alias := range aliases {
			alias = StandardPath(alias)
			if alias == "" || RealPath(alias) != canonical || areaLex(areas, alias) {
				continue
			}
			areas = append(areas, boardArea{Lex: alias, Real: canonical})
		}
	}
	return areas
}

func relPath(base, target string) string {
	rel, err := filepath.Rel(base, target)
	if err != nil {
		return target
	}
	return rel
}

func areaLex(areas []boardArea, lex string) bool {
	for _, a := range areas {
		if a.Lex == lex {
			return true
		}
	}
	return false
}

func cleanAbs(path string) string {
	path = StandardPath(path)
	if path == "" || filepath.IsAbs(path) {
		return path
	}
	abs, err := filepath.Abs(path)
	if err != nil {
		return path
	}
	return abs
}

// areaOf is a live path in an area: lexical membership, and the resolved path inside the
// area's real directory. writtenAreaOf is lexical only, for a pinned blob.
func areaOf(areas []boardArea, path string) *boardArea {
	path = StandardPath(path)
	resolved := RealPath(path)
	for i := range areas {
		a := &areas[i]
		if (pathInside(a.Lex, path) || pathInside(a.Real, path)) && pathInside(a.Real, resolved) {
			return a
		}
	}
	return nil
}

func writtenAreaOf(areas []boardArea, path string) *boardArea {
	path = StandardPath(path)
	for i := range areas {
		a := &areas[i]
		if pathInside(a.Lex, path) || pathInside(a.Real, path) {
			return a
		}
	}
	return nil
}

func pathInside(dir, path string) bool {
	dir = StandardPath(dir)
	path = StandardPath(path)
	if dir == "" || path == "" {
		return false
	}
	if dir == "/" {
		return strings.HasPrefix(path, "/")
	}
	return path == dir || strings.HasPrefix(path, dir+"/")
}

// readRegular reads a regular file by opening each component from the filesystem root
// without following symlinks. A directory replaced by a symlink after a realpath check
// cannot redirect the read.
func readRegular(path string, limit int64) ([]byte, error) {
	fd, err := openNoFollow(path)
	if err != nil {
		return nil, classifyOpenErr(err)
	}
	f := os.NewFile(uintptr(fd), path)
	defer f.Close()
	var st syscall.Stat_t
	if err := syscall.Fstat(fd, &st); err != nil {
		return nil, &SourceError{Kind: "unreadable"}
	}
	if st.Mode&syscall.S_IFMT != syscall.S_IFREG {
		return nil, &SourceError{Kind: "noSuchFile"}
	}
	var reader io.Reader = f
	if limit > 0 {
		reader = io.LimitReader(f, limit)
	}
	data, err := io.ReadAll(reader)
	if err != nil {
		return nil, &SourceError{Kind: "unreadable"}
	}
	return data, nil
}

func classifyOpenErr(err error) error {
	if errors.Is(err, syscall.ENOENT) {
		return &SourceError{Kind: "noSuchFile"}
	}
	if errors.Is(err, syscall.ELOOP) || errors.Is(err, syscall.ENOTDIR) {
		return &SourceError{Kind: "refused"}
	}
	return &SourceError{Kind: "unreadable"}
}
