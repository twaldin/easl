package mention

import (
	"slices"
	"strings"
	"unicode"

	"github.com/twaldin/easl/easld/internal/measure"
)

// AnchoredFence is NoteMarkdown.AnchoredFence: an excerpt or proposal fence; fences with the
// same info string resolve once.
type AnchoredFence struct {
	Key   string
	Fence measure.Fence
	Body  []string
	Lines []int // opening fence lines, 1-based
}

// AnchoredFences is NoteMarkdown.anchoredFences(in: parse(markdown)).
func AnchoredFences(markdown string) []AnchoredFence {
	var out []AnchoredFence
	index := map[string]int{}
	for _, block := range parseMarkdown(markdown).codeBlocks() {
		key := measure.TrimWS(block.info)
		fence := measure.ParseFenceInfo(key)
		if fence.Mode() == measure.FenceFree {
			continue
		}
		if i, ok := index[key]; ok {
			if block.line > 0 {
				out[i].Lines = append(out[i].Lines, block.line)
			}
			continue
		}
		index[key] = len(out)
		f := AnchoredFence{Key: key, Fence: fence, Body: measure.NoteLines(block.code)}
		if block.line > 0 {
			f.Lines = []int{block.line}
		}
		out = append(out, f)
	}
	return out
}

func resolveFences(fences []AnchoredFence, reading measure.LinkReading) map[string]measure.Excerpt {
	results := map[string]measure.Excerpt{}
	for _, f := range fences {
		results[f.Key] = reading.NoteExcerpt(f.Fence, f.Body)
	}
	return results
}

// NoteFences is `object.get`'s `fences` for a note (NoteMarkdown.status): each anchored fence as
// written with how it resolves now, read as reading says (measure.ReadingFor).
func NoteFences(markdown string, reading measure.LinkReading) []any {
	fences := AnchoredFences(markdown)
	excerpts := resolveFences(fences, reading)
	out := make([]any, 0, len(fences))
	for _, f := range fences {
		lines := make([]any, len(f.Lines))
		for i, l := range f.Lines {
			lines[i] = float64(l)
		}
		entry := fenceStatus(f.Key, f.Fence, excerpts[f.Key])
		entry["markdownLines"] = lines
		out = append(out, entry)
	}
	return out
}

func fenceStatus(info string, fence measure.Fence, excerpt measure.Excerpt) map[string]any {
	entry := excerpt.StatusJSON()
	entry["info"], entry["propose"] = info, fence.Mode() == measure.FencePropose
	if fence.Symbol != nil {
		entry["symbol"] = *fence.Symbol
	}
	if fence.Commit != nil {
		entry["commit"] = *fence.Commit
	}
	if excerpt.Path != "" {
		entry["path"] = excerpt.Path
	} else if fence.Path != nil {
		entry["path"] = *fence.Path
	}
	return entry
}

const (
	// excerptRows is how many lines of a file one fence shows (NoteRenderer.maxRows), and
	// excerptColumns how much of a line: a tile cuts it long before.
	excerptRows    = 400
	excerptColumns = 512
	// maxExcerpts is how many fences of a note are read. The others show the text they hold.
	maxExcerpts = 100
	// maxCaptured is how many bytes of code are kept for one note to find its fences' ranges by.
	maxCaptured = 256 << 10
)

// NoteExcerpts is what the fences of a note that quote a file show now, for the app that draws
// the note: each as NoteFences reports it, in the note's order, with its info string as written
// there, the lines or the diff it shows, how many more there are, and the file to watch. captured
// is what each showed when it first read exactly the range it names, by info string: more of it
// than the first line in `anchor=` to find it by once it moved. The second result is that now, as
// far as maxCaptured has room for it.
func NoteExcerpts(markdown string, reading measure.LinkReading, captured map[string][]string) ([]any, map[string][]string) {
	out := []any{}
	kept, room := map[string][]string{}, maxCaptured
	d := parseMarkdown(markdown)
	for _, block := range d.codeBlocks() {
		key := measure.TrimWS(block.info)
		fence := measure.ParseFenceInfo(key)
		if fence.Mode() == measure.FenceFree {
			continue
		}
		if len(out) == maxExcerpts {
			break
		}
		excerpt := reading.TrackedExcerpt(fence, captured[key], measure.NoteLines(block.code))
		text, known := captured[key]
		if !known && excerpt.State() == "live" && len(excerpt.Lines) <= excerptRows {
			text = excerpt.Lines
		}
		size := 0
		for _, line := range text {
			size += len(line)
		}
		if _, ok := kept[key]; !ok && text != nil && size <= room {
			room -= size
			if !known {
				// Its own copy: the lines are parts of the whole file.
				text = slices.Clone(text)
				for i, line := range text {
					text[i] = strings.Clone(line)
				}
			}
			kept[key] = text
		}
		entry := fenceStatus(measure.TrimWS(string(d.source[block.infoStart:block.infoEnd])), fence, excerpt)
		if file := reading.LiveFile(fence, excerpt); file != "" {
			entry["file"] = file
		}
		rows := make([]any, 0, min(max(len(excerpt.Lines), len(excerpt.Diff)), excerptRows))
		total := len(excerpt.Lines)
		if excerpt.HasDiff {
			total = len(excerpt.Diff)
			for _, line := range excerpt.Diff[:min(total, excerptRows)] {
				mark := "+"
				if line.Same() {
					mark = " "
				} else if line.Old >= 0 {
					mark = "-"
				}
				rows = append(rows, mark+firstColumns(line.Text))
			}
			entry["diff"] = rows
		} else {
			for _, line := range excerpt.Lines[:min(total, excerptRows)] {
				rows = append(rows, firstColumns(line))
			}
			entry["lines"] = rows
		}
		if total > excerptRows {
			entry["more"] = float64(total - excerptRows)
		}
		out = append(out, entry)
	}
	return out, kept
}

func firstColumns(line string) string {
	count := 0
	for at := range line {
		if count == excerptColumns {
			return line[:at]
		}
		count++
	}
	return line
}

func needsAnchor(f AnchoredFence) bool {
	return f.Fence.Lines != nil && f.Fence.Anchor == nil && f.Fence.Symbol == nil && f.Fence.Commit == nil
}

// AnchoringRanges is NoteMarkdown.anchoringRanges(_:reading:within:captured:): markdown with
// each unanchored line-range fence anchored at its resolved first line, as the note tile writes
// them back. The board areas, not the link root, decide which files may be read.
func AnchoringRanges(markdown string, reading measure.LinkReading) string {
	var fences []AnchoredFence
	for _, f := range AnchoredFences(markdown) {
		if needsAnchor(f) {
			fences = append(fences, f)
		}
	}
	if len(fences) == 0 {
		return markdown
	}
	results := resolveFences(fences, reading)
	text := markdown
	for _, f := range fences {
		excerpt, ok := results[f.Key]
		if !ok || excerpt.Status.Kind != "exact" || len(excerpt.Lines) == 0 {
			continue
		}
		if anchored, ok := anchoring(text, f.Lines, excerpt.Lines[0]); ok {
			text = anchored
		}
	}
	return text
}

// ScrubRefusedAnchors removes only metadata tokens from policy-refused opening fences.
// The AST identifies fences; decoded token boundaries map back to the original bytes.
func ScrubRefusedAnchors(markdown string, reading measure.LinkReading) string {
	d := parseMarkdown(markdown)
	var out strings.Builder
	end := 0
	for _, block := range d.codeBlocks() {
		anchors := measure.FenceAnchorRanges(block.info)
		if len(anchors) == 0 {
			continue
		}
		fence := measure.ParseFenceInfo(block.info)
		if fence.Mode() == measure.FenceFree || !reading.RefusesFence(fence) {
			continue
		}
		var offsets []int
		decodeInlineMapped(d.source[block.infoStart:block.infoEnd], &offsets)
		for _, anchor := range anchors {
			start := block.infoStart + offsets[anchor.Start]
			stop := block.infoStart + offsets[anchor.End]
			out.WriteString(markdown[end:start])
			end = stop
		}
	}
	if end == 0 {
		return markdown
	}
	out.WriteString(markdown[end:])
	return out.String()
}

// anchoring is NoteMarkdown.anchoring: ` anchor="…"` appended to the opening fence lines.
func anchoring(markdown string, fenceLines []int, anchor string) (string, bool) {
	text := measure.TrimWS(anchor)
	if text == "" || len(fenceLines) == 0 || strings.ContainsFunc(text, isNewlineRune) {
		return "", false
	}
	lines := strings.Split(markdown, "\n")
	attribute := " anchor=" + escapeForCommonMark(quoted(text))
	for _, number := range fenceLines {
		if number < 1 || number > len(lines) {
			return "", false
		}
		marker, ok := fenceMarker(lines[number-1])
		if !ok {
			return "", false
		}
		if marker == '`' && strings.Contains(text, "`") {
			return "", false
		}
		line := lines[number-1]
		carriageReturn := strings.HasSuffix(line, "\r")
		line = strings.TrimSuffix(line, "\r")
		line = strings.TrimRightFunc(line, func(r rune) bool { return unicode.IsSpace(r) || r == 0x2028 || r == 0x2029 })
		if carriageReturn {
			lines[number-1] = line + attribute + "\r"
		} else {
			lines[number-1] = line + attribute
		}
	}
	return strings.Join(lines, "\n"), true
}

func isNewlineRune(r rune) bool {
	switch r {
	case '\n', '\r', '\v', '\f', 0x85, 0x2028, 0x2029:
		return true
	}
	return false
}

func fenceMarker(line string) (byte, bool) {
	for _, marker := range []byte{'`', '~'} {
		at := strings.Index(line, strings.Repeat(string(marker), 3))
		if at < 0 {
			continue
		}
		ok := true
		for _, r := range line[:at] {
			if !(unicode.IsSpace(r) || r == '>' || r == '-' || r == '*' || r == '+' || r == '.' || unicode.IsNumber(r)) {
				ok = false
			}
		}
		if ok {
			return marker, true
		}
	}
	return 0, false
}

func quoted(text string) string {
	escaped := strings.ReplaceAll(text, "\\", "\\\\")
	if strings.Contains(text, "\"") && !strings.Contains(text, "'") {
		return "'" + escaped + "'"
	}
	return "\"" + strings.ReplaceAll(escaped, "\"", "\\\"") + "\""
}

func escapeForCommonMark(info string) string {
	return strings.ReplaceAll(strings.ReplaceAll(info, "\\", "\\\\"), "&", "\\&")
}
