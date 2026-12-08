package mention

import (
	"bytes"
	"context"
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
)

func TestCodeScanMatchesFullText(t *testing.T) {
	const budget = codeChunkSize
	check := func(t *testing.T, text string, windows []codeWindow) {
		t.Helper()
		got, ok := scanCode(t.Context(), strings.NewReader(text), windows, budget)
		if ok != utf8.ValidString(text) {
			t.Fatalf("accepted %d-byte input: %v, want %v", len(text), ok, !ok)
		}
		if !ok {
			return
		}
		want := measure.SideLines(text)
		if got.count != len(want) {
			t.Fatalf("got %d lines, want %d", got.count, len(want))
		}
		for _, window := range windows {
			for n := window.first; n <= min(window.last, len(want)); n++ {
				line := want[n-1]
				expected := codeLine{text: line}
				if len(line) > budget {
					expected = codeLine{wide: len(line)}
				}
				actual := got.line(n)
				if actual != expected {
					t.Fatalf("line %d: got len=%d wide=%d, want len=%d wide=%d", n, len(actual.text), actual.wide, len(expected.text), expected.wide)
				}
			}
		}
	}
	for _, text := range []string{
		"", "\n", "\r\n", "\r", "one\r\ntwo\rthree\n\x00four\r", "one\r\n\r\n",
		strings.Repeat("x", codeChunkSize-1) + "\r\nnext\n",
		strings.Repeat("x", codeChunkSize) + "\r\nnext\r",
		strings.Repeat("x", codeChunkSize-1) + "\nnext\r",
		strings.Repeat("x", codeChunkSize+1) + "\r\nnext\r",
		strings.Repeat("x", 2*codeChunkSize) + "\r\nnext\r",
		strings.Repeat("x", 2*codeChunkSize) + "\r",
	} {
		check(t, text, []codeWindow{{1, 10}})
	}
	for _, r := range []string{"é", "€", "🙂"} {
		for i := 1; i < len(r); i++ {
			prefix := strings.Repeat("x", codeChunkSize-i)
			check(t, prefix+r+"\x00\r\nnext\r", []codeWindow{{1, 1}, {2, 2}})
			check(t, prefix+r[:i], []codeWindow{{1, 1}})
			check(t, prefix+r[:i]+"\x00\nnext", []codeWindow{{2, 2}})
		}
	}

	rng := rand.New(rand.NewPCG(36, 287))
	separators := []string{"\n", "\r\n", "\r", "\x00", ""}
	for i := range 128 {
		t.Run(fmt.Sprint(i), func(t *testing.T) {
			var text strings.Builder
			for range 40 {
				for range rng.IntN(40) {
					text.WriteRune(rune(rng.IntN(utf8.MaxRune + 1)))
				}
				text.WriteString(separators[rng.IntN(len(separators))])
			}
			if i%4 == 0 {
				text.WriteByte(0xff)
			}
			check(t, text.String(), []codeWindow{{1, 2}, {5, 9}, {13, 17}, {200, 201}})
		})
	}
}

func TestCodeScanKeepsOuterWindow(t *testing.T) {
	text := strings.Repeat("\n", 19) + "end of outer window"
	windows := mergeCodeWindows([]codeWindow{{10, 20}, {12, 14}})
	got, ok := scanCode(t.Context(), strings.NewReader(text), windows, 4096)
	if !ok || got.line(20).text != "end of outer window" {
		t.Fatalf("scan ok=%v, line 20=%q, want the end of the outer window", ok, got.line(20).text)
	}
}

func TestCodeScanCancellationDiscardsPartialExcerpt(t *testing.T) {
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	r := &cancelCodeReader{Reader: strings.NewReader("first\n" + strings.Repeat("x", 2*codeChunkSize)), cancel: cancel}
	if _, ok := scanCode(ctx, r, []codeWindow{{1, 1}}, 256); ok {
		t.Fatal("returned a partial excerpt after cancellation")
	}
}

type cancelCodeReader struct {
	*strings.Reader
	cancel context.CancelFunc
}

func (r *cancelCodeReader) Read(p []byte) (int, error) {
	n, err := r.Reader.Read(p)
	r.cancel()
	return n, err
}

func TestCodeMentionStreamingCap(t *testing.T) {
	b := newBoard(t)
	path := filepath.Join(b.root, "capped.txt")
	writeFile(t, b.root, "capped.txt", strings.Repeat("hello\n", maxExcerptLines))
	mentions := []model.Mention{{Target: map[string]any{
		"kind": "code", "path": "capped.txt", "object": "obj", "lines": lines(1, maxExcerptLines),
	}}}
	for _, size := range []int64{measure.MaxReadBytes, measure.MaxReadBytes + 1} {
		if err := os.Truncate(path, size); err != nil {
			t.Fatal(err)
		}
		body, overflow := budgetedCodeContext(t, b, mentions, 256<<10)
		if size == measure.MaxReadBytes {
			if overflow || !strings.Contains(body, "  > 12   hello\n") {
				t.Fatalf("file at the cap: overflow=%v, excerpt=%q", overflow, body)
			}
		} else if overflow || !strings.Contains(body, "(file unreadable: "+path+")") {
			t.Fatalf("oversized file: overflow=%v, excerpt=%q", overflow, body)
		}
	}
}

func TestCodeScanAllocationIsBounded(t *testing.T) {
	t.Parallel()
	file, err := os.CreateTemp(t.TempDir(), "sparse-code")
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	if _, err := file.WriteString("first\n"); err != nil {
		t.Fatal(err)
	}
	if _, err := file.WriteAt([]byte("\nlast"), 16<<20); err != nil {
		t.Fatal(err)
	}
	windows := []codeWindow{{1, 3}}
	measured := testing.Benchmark(func(b *testing.B) {
		for b.Loop() {
			if _, err := file.Seek(0, 0); err != nil {
				b.Fatal(err)
			}
			got, ok := scanCode(b.Context(), file, windows, 256<<10)
			if !ok || got.count != 3 || got.line(1).text != "first" || got.line(2).wide != (16<<20)-6 || got.line(3).text != "last" {
				b.Fatal("did not read both ends and count the wide line")
			}
		}
	})
	if measured.N == 0 || measured.AllocedBytesPerOp() >= 2<<20 {
		t.Fatalf("16 MiB scan: got %s, want successful scan with <2 MiB allocated per operation", measured.MemString())
	}
}

func TestCodeMentionsScanFileOnce(t *testing.T) {
	b := newBoard(t)
	writeFile(t, b.root, "source.txt", "first\n"+strings.Repeat("\n", 28)+"last\n")
	batch := make(codeBatch)
	plan := func(line, index int) func() Resolved {
		m := model.Mention{Target: map[string]any{
			"kind": "code", "path": "source.txt", "object": "obj", "lines": lines(line, line),
		}}
		return planMention(m, index, b, "", batch)
	}
	first, last := plan(1, 1), plan(30, 2)

	contains(t, first().Summary, "  > 1    first")
	writeFile(t, b.root, "source.txt", "replacement\n")
	contains(t, last().Summary, "  > 30   last")
}

func TestCodeMentionsShareWindowsAcrossPromptAndGroup(t *testing.T) {
	b := newBoard(t)
	var data bytes.Buffer
	for i := 1; i <= 46; i++ {
		fmt.Fprintf(&data, "row-%02d\x00\r", i)
		if i != 46 {
			data.WriteByte('\n')
		}
	}
	writeFile(t, b.root, "source.txt", data.String())
	a := b.create(model.Code, map[string]any{"path": "source.txt", "range": lines(22, 22)}, frame(0, 0, 100, 100))
	z := b.create(model.Code, map[string]any{"path": "source.txt", "range": lines(46, 49)}, frame(100, 0, 100, 100))
	m := b.stage(t, map[string]any{"kind": "code", "object": z.ID, "path": filepath.Join(b.root, "source.txt"), "lines": lines(46, 46)})
	n := b.stage(t, map[string]any{"kind": "code", "object": a.ID, "path": "source.txt", "lines": lines(1, 1)})
	g := b.stage(t, map[string]any{"kind": "group", "objects": []any{a.ID, z.ID}})
	mentions := []model.Mention{m, n, g}
	got, overflow := budgetedCodeContext(t, b, mentions, 4096)
	want := Context(mentions, b, "", "msg", 1)
	if overflow || got != want {
		t.Fatalf("budgeted context differs (overflow=%v)\ngot:\n%s\nwant:\n%s", overflow, got, want)
	}
	contains(t, got, "  > 46   row-46\x00\r\n[2] code")
	contains(t, got, "  > 1    row-01\x00\n")
	contains(t, got, "      > 22   row-22\x00\n")
	contains(t, got, "      > 46   row-46\x00\r\n        …")

	writeFile(t, b.root, "source.txt", strings.Repeat(strings.Repeat("x", 70)+"\n", 46))
	for _, single := range []model.Mention{m, n} {
		if got, overflow := budgetedCodeContext(t, b, []model.Mention{single}, 550); overflow || got == "" {
			t.Fatalf("single excerpt should fit: overflow=%v, context=%q", overflow, got)
		}
	}
	if got, overflow := budgetedCodeContext(t, b, []model.Mention{m, n}, 550); !overflow || got != "" {
		t.Fatalf("both excerpts should overflow their shared budget: overflow=%v, context=%q", overflow, got)
	}
}

func budgetedCodeContext(t *testing.T, b *testBoard, mentions []model.Mention, budget int) (string, bool) {
	t.Helper()
	reads := NewReads(budget)
	Context(mentions, Reading(b, reads), "", "msg", 1)
	reads.Fetch(t.Context())
	out := Context(mentions, Reading(b, reads), "", "msg", 1)
	return out, reads.Overflowed()
}
