package measure

import (
	"bytes"
	"context"
	"errors"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/model"
)

const (
	codePreviewByteLimit = 1 << 20
	CodePreviewLineLimit = 50_000
	codePreviewRuneLimit = 512
)

// Preview subprocesses must not occupy slots used by calls holding the board lock.
var codePreviewGitSlots = make(chan struct{}, 2)

// ReadCodePreview reads only the authorized prefix, then resolves and displays a window of it.
// An omitted start is represented by zero.
func ReadCodePreview(ctx context.Context, props map[string]any, boardRoot string, start, count int) (api.CodePreview, error) {
	ctx = context.WithValue(ctx, gitSlotsKey{}, codePreviewGitSlots)
	data, truncated, err := readCodeSource(ctx, props, boardRoot, false)
	if err != nil {
		return api.CodePreview{}, err
	}
	return codePreviewWindow(props, data, truncated, start, count), nil
}

func readCodeSource(ctx context.Context, props map[string]any, boardRoot string, complete bool) ([]byte, bool, error) {
	source, err := codePreviewSource(ctx, props, boardRoot)
	if err != nil {
		return nil, false, err
	}
	if err := ctx.Err(); err != nil {
		return nil, false, err
	}
	if complete && source.blob == "" {
		if err := checkCompleteCodeSource(ctx, source); err != nil {
			return nil, false, err
		}
	}
	var data []byte
	var truncated bool
	if source.blob == "" {
		data, err = readRegular(source.path, codePreviewByteLimit+1)
		if len(data) > codePreviewByteLimit {
			data, truncated = data[:codePreviewByteLimit], true
		}
	} else {
		data, err = RunGitContext(ctx, []string{"cat-file", "blob", source.blob}, source.path, nil, codePreviewByteLimit, sourceTimeout)
		var git *GitError
		if errors.As(err, &git) && git.Kind == "outputTooLarge" {
			truncated, err = true, nil
		}
	}
	if err != nil {
		return nil, false, err
	}
	if err := ctx.Err(); err != nil {
		return nil, false, err
	}
	if truncated && complete {
		return nil, false, &SourceError{Kind: "tooLarge"}
	}
	return data, truncated, nil
}

func codePreviewSource(ctx context.Context, props map[string]any, boardRoot string) (noteFileSource, error) {
	path, _ := props["path"].(string)
	if refusedInput(path) {
		return noteFileSource{}, &SourceError{Kind: "refused"}
	}
	pin, _ := props["pinnedCommit"].(string)
	if pin != "" && RefOf(props) != "" {
		props = maps.Clone(props)
		delete(props, "ref")
	}
	reading := ReadingFor(ctx, props, boardRoot)
	if reading.FailedRef != "" {
		return noteFileSource{}, &SourceError{Kind: "unknownCommit", Commit: reading.FailedRef}
	}
	fence := Fence{Path: &path, Commit: reading.Commit()}
	if pin != "" {
		fence.Commit = &pin
	}
	path, areas, err := reading.noteRequest(fence)
	if err != nil {
		return noteFileSource{}, err
	}
	if reading.Ref != nil && filepath.IsAbs(path) {
		// A ref may remap an absolute path only from an area this board already grants.
		area := writtenAreaOf(areas, path)
		if area == nil || fence.Commit == nil && RealPath(path) != filepath.Join(area.Real, area.relative(path)) {
			return noteFileSource{}, &SourceError{Kind: "refused"}
		}
		path = reading.Ref.URLFor(path)
	}
	return authorizeNoteFile(ctx, path, fence.Commit, reading.Root, areas, false)
}

// CheckCodeRange checks a ranged create before the board can measure or write it.
func CheckCodeRange(ctx context.Context, props map[string]any, boardRoot string) error {
	if props["range"] == nil {
		return nil
	}
	source, err := codePreviewSource(ctx, props, boardRoot)
	if err == nil {
		err = checkCompleteCodeSource(ctx, source)
	}
	var failure *SourceError
	if errors.As(err, &failure) {
		switch failure.Kind {
		case "noSuchFile", "unknownCommit", "notAtCommit":
			return nil // A missing source may become available without rewriting the tile.
		}
	}
	return err
}

func checkCompleteCodeSource(ctx context.Context, source noteFileSource) error {
	var size int64
	if source.blob == "" {
		if RealPath(source.path) != source.path {
			return &SourceError{Kind: "refused"}
		}
		info, err := os.Lstat(source.path)
		if errors.Is(err, fs.ErrNotExist) {
			return &SourceError{Kind: "noSuchFile"}
		}
		if err != nil {
			return &SourceError{Kind: "unreadable"}
		}
		if !info.Mode().IsRegular() {
			return &SourceError{Kind: "refused"}
		}
		size = info.Size()
	} else {
		out, err := RunGitContext(ctx, []string{"cat-file", "-s", source.blob}, source.path, nil, 32, sourceTimeout)
		if err != nil {
			return err
		}
		size, err = strconv.ParseInt(strings.TrimSpace(string(out)), 10, 64)
		if err != nil {
			return &SourceError{Kind: "unreadable"}
		}
	}
	if size > codePreviewByteLimit {
		return &SourceError{Kind: "tooLarge"}
	}
	return nil
}

func codePreviewWindow(props map[string]any, data []byte, truncated bool, start, count int) api.CodePreview {
	view := api.CodePreview{StartLine: 1, Lines: []string{}, Truncated: truncated}
	if bytes.IndexByte(data, 0) >= 0 {
		view.Binary = true
		return view
	}
	partial := truncated && len(data) > 0 && data[len(data)-1] != '\n'
	total := bytes.Count(data, []byte{'\n'})
	if len(data) > 0 && data[len(data)-1] != '\n' {
		total++
	}
	if total > CodePreviewLineLimit {
		end := 0
		for range CodePreviewLineLimit {
			end += bytes.IndexByte(data[end:], '\n') + 1
		}
		data, total = data[:end], CodePreviewLineLimit
		view.Truncated, partial = true, false
	}
	view.TotalLines = total
	highlight, state := codePreviewHighlight(props, data, total, partial)
	view.RangeState = state
	if highlight != nil {
		view.HighlightStart, view.HighlightEnd = &highlight.Start, &highlight.End
	}
	if total == 0 {
		return view
	}
	if start == 0 {
		start = 1
		if highlight != nil {
			start = max(1, highlight.Start-3)
		}
	}
	view.StartLine = min(start, total)
	for line := 1; line < view.StartLine; line++ {
		data = data[bytes.IndexByte(data, '\n')+1:]
	}
	count = min(count, total-view.StartLine+1)
	var shortened bool
	for i := range count {
		raw, rest, newline := bytes.Cut(data, []byte{'\n'})
		data = rest
		if newline {
			raw = bytes.TrimSuffix(raw, []byte{'\r'})
		} else if partial && view.StartLine+i == total {
			shortened = true
		}
		scan := min(len(raw), codePreviewRuneLimit*utf8.UTFMax)
		shortened = shortened || scan < len(raw)
		text := DecodeUTF8(raw[:scan])
		if offset, cut := previewRuneLimit(text); cut {
			text, shortened = text[:offset], true
		}
		view.Lines = append(view.Lines, text)
	}
	if shortened {
		view.TruncatedLine = new(true)
	}
	return view
}

func previewRuneLimit(text string) (int, bool) {
	limit := codePreviewRuneLimit
	for offset := range text {
		if limit == 0 {
			return offset, true
		}
		limit--
	}
	return 0, false
}

func codePreviewHighlight(props map[string]any, data []byte, total int, partial bool) (*model.LineRange, *string) {
	fence, tracks := CodeAnchorFence(props)
	if !tracks {
		fence, _ = codeRangeFence(props)
	}
	if fence.Lines == nil {
		return nil, nil
	}
	if tracks && fence.Anchor != nil && fence.Lines.Start >= 1 {
		source := SideLines(DecodeUTF8(data))
		if partial {
			source = source[:len(source)-1]
		}
		// Bound the written range's length before ResolveAnchor adds it to a relocated start.
		fence.Lines.End = fence.Lines.Start + min(fence.Lines.End-fence.Lines.Start, total)
		result := ResolveAnchor(fence, source, nil, nil)
		switch result.Status.Kind {
		case "exact":
			return result.Range, new("live")
		case "relocated":
			return result.Range, new("moved")
		default:
			return nil, new("stale")
		}
	}
	if fence.Lines.Start < 1 || fence.Lines.Start > total {
		if tracks {
			return nil, new("stale")
		}
		return nil, nil
	}
	fence.Lines.End = min(total, fence.Lines.End)
	if tracks {
		return fence.Lines, new("live")
	}
	return fence.Lines, nil
}
