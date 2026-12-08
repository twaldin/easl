package mention

import (
	"bytes"
	"context"
	"io"
	"slices"
	"unicode/utf8"

	"github.com/twaldin/easl/easld/internal/measure"
)

const codeChunkSize = 256 << 10

type codeWindow struct{ first, last int }

type codeLine struct {
	text string
	wide int // byte count when the line cannot fit in the render budget
}

// A batch registers windows before rendering; the first read of a file serves all of them.
type codeBatch map[readKey]*codeFile

type codeFile struct {
	windows   []codeWindow
	result    *codeRead
	remaining int
}

func (b codeBatch) add(k readKey, window codeWindow) *codeFile {
	file := b[k]
	if file == nil {
		file = &codeFile{}
		b[k] = file
	}
	file.remaining++
	if !k.pinned {
		file.windows = append(file.windows, window)
	}
	return file
}

func (f *codeFile) read(ctx context.Context, k readKey, budget int) codeRead {
	if f.result != nil {
		return *f.result
	}
	out := codeLines(ctx, k, f.windows, budget)
	if f.remaining > 1 {
		cached := out
		f.result = &cached
	}
	return out
}

func (f *codeFile) release() {
	f.remaining--
	if f.remaining == 0 {
		f.result = nil
	}
}

// codeLines follows Swift MentionContext.codeText: use the pinned blob when named, otherwise
// the live UTF-8 file, and report when that source is unreadable.
func codeLines(ctx context.Context, k readKey, windows []codeWindow, budget int) codeRead {
	if k.pinned {
		file := absolutePath(k.path, k.root)
		if text, ok := textAtCommit(ctx, file, k.commit); ok {
			lines := measure.SideLines(text)
			return codeRead{count: len(lines), lines: lines}
		}
		return codeRead{failure: "    (" + k.path + " is not readable at " + measure.CharPrefix(k.commit, 7) + ")"}
	}
	if file, err := measure.OpenRegular(k.path); err == nil {
		defer file.Close()
		if got, ok := scanCode(ctx, file, mergeCodeWindows(windows), budget); ok {
			return got
		}
	}
	return codeRead{failure: "    (file unreadable: " + k.path + ")"}
}

func mergeCodeWindows(windows []codeWindow) []codeWindow {
	slices.SortFunc(windows, func(a, b codeWindow) int { return a.first - b.first })
	merged := windows[:0]
	for _, w := range windows {
		if n := len(merged); n > 0 && w.first <= merged[n-1].last+1 {
			merged[n-1].last = max(merged[n-1].last, w.last)
		} else {
			merged = append(merged, w)
		}
	}
	return merged
}

// scanCode validates and counts the whole file, retaining only lines in the sorted, merged
// windows. A partial line outside a window needs no buffering at all.
func scanCode(ctx context.Context, r io.Reader, windows []codeWindow, budget int) (codeRead, bool) {
	src := &io.LimitedReader{R: r, N: measure.MaxReadBytes + 1}
	buf := make([]byte, codeChunkSize+utf8.UTFMax-1)
	var out codeRead
	var prefix []byte
	var carry, width int
	var pending, lastCR bool
	line := 1
	save := func(tail []byte, crlf bool) {
		n := width + len(tail)
		if crlf {
			n--
			if len(tail) != 0 {
				tail = tail[:len(tail)-1]
			} else if len(prefix) != 0 {
				prefix = prefix[:len(prefix)-1]
			}
		}
		if n == 0 {
			return
		}
		var got codeLine
		if n > budget {
			got.wide = n
		} else if width == 0 {
			got.text = string(tail)
		} else {
			got.text = string(append(prefix, tail...))
		}
		if out.window == nil {
			out.window = make(map[int]codeLine)
		}
		out.window[line] = got
	}
	for ctx.Err() == nil {
		n, err := io.ReadFull(src, buf[carry:carry+codeChunkSize])
		eof := err == io.EOF || err == io.ErrUnexpectedEOF
		if src.N == 0 || err != nil && !eof {
			return codeRead{}, false
		}
		data := buf[:carry+n]
		end := len(data)
		if !eof {
			// Only an incomplete rune can cross a chunk boundary.
			for i := end - utf8.UTFMax + 1; i < end; i++ {
				if !utf8.FullRune(data[i:]) {
					end = i
					break
				}
			}
		}
		if !utf8.Valid(data[:end]) {
			return codeRead{}, false
		}
		for chunk := data[:end]; len(chunk) > 0; {
			if len(windows) == 0 || line < windows[0].first {
				count := bytes.Count(chunk, []byte{'\n'})
				if len(windows) == 0 || line+count < windows[0].first {
					line += count
					pending = chunk[len(chunk)-1] != '\n'
					break
				}
				for line < windows[0].first {
					chunk = chunk[bytes.IndexByte(chunk, '\n')+1:]
					line++
				}
				pending = false
				if len(chunk) == 0 {
					break
				}
			}
			i := bytes.IndexByte(chunk, '\n')
			if i < 0 {
				width += len(chunk)
				if width <= budget+1 { // a trailing CR may still be removed
					prefix = append(prefix, chunk...)
				}
				pending, lastCR = true, chunk[len(chunk)-1] == '\r'
				break
			}
			crlf := i > 0 && chunk[i-1] == '\r' || i == 0 && lastCR
			save(chunk[:i], crlf)
			if line == windows[0].last {
				windows = windows[1:]
			}
			line++
			chunk = chunk[i+1:]
			prefix, width = prefix[:0], 0
			pending, lastCR = false, false
		}
		if eof {
			out.count = line - 1
			if pending {
				out.count++
				if len(windows) > 0 && line >= windows[0].first {
					save(nil, false)
				}
			}
			return out, ctx.Err() == nil
		}
		carry = copy(buf, data[end:])
	}
	return codeRead{}, false
}
