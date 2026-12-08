package mention

import (
	"cmp"
	"context"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/question"
)

// Resolved is MentionContext.Resolved: one mention as the context gives it.
type Resolved struct {
	ID, Ref, Label, Summary string
}

// JSON is how `tray.drain` returns it.
func (r Resolved) JSON() map[string]any {
	return map[string]any{"id": r.ID, "ref": r.Ref, "label": r.Label, "summary": r.Summary}
}

const (
	maxExcerptLines   = 12
	contextLines      = 3
	maxNoteLines      = 80
	maxNoteCharacters = 4000
	terminalHead      = 10
	terminalTail      = 30
	maxGroupLines     = 120
	groupExcerptLines = 6
	groupLineChars    = 200
	maxGroupArrows    = 40
	maxStackLines     = 8
)

// Resolve is MentionContext.resolve: the mention numbered index at its objects' current
// revision. caller is the terminal the context goes to ("" for none): a mention of it says
// `(your terminal)`.
func Resolve(m model.Mention, index int, b BoardView, caller string) Resolved {
	return planMention(m, index, b, caller, make(codeBatch))()
}

// ResolveAll resolves mentions in order, sharing live file reads across their excerpts.
func ResolveAll(mentions []model.Mention, index int, b BoardView, caller string) []Resolved {
	if len(mentions) == 0 {
		return nil
	}
	batch := make(codeBatch)
	plans := make([]func() Resolved, len(mentions))
	for i, m := range mentions {
		plans[i] = planMention(m, index+i, b, caller, batch)
	}
	resolved := make([]Resolved, len(mentions))
	for i, render := range plans {
		resolved[i] = render()
	}
	return resolved
}

func planMention(m model.Mention, index int, b BoardView, caller string, batch codeBatch) func() Resolved {
	t, err := DecodeTarget(m.Target)
	if err != nil {
		return func() Resolved { return Resolved{ID: m.ID, Ref: "canvas:" + m.ID, Label: m.Label} }
	}
	edited := ""
	if m.Edited {
		edited = " (edited)"
	}
	var detail func() []string
	switch t.Kind {
	case "code":
		render := planCodeExcerpt(t.Path, t.Side, t.Commit, &t.Lines, maxExcerptLines, b, batch)
		detail = func() []string { return render("") }
	case "group":
		detail = planGroup(t.Objects, t.Name, index, edited, b, caller, batch)
	}
	return func() Resolved { return resolve(m, t, index, edited, b, caller, detail) }
}

func resolve(m model.Mention, t Target, index int, edited string, b BoardView, caller string, detail func() []string) Resolved {
	objects := b.Objects()
	n := "[" + itoa(index) + "]"
	var lines []string
	switch t.Kind {
	case "code":
		symbol, diff := "", ""
		if t.Symbol != nil {
			symbol = " (symbol " + *t.Symbol + ")"
		}
		if t.Diff != nil {
			diff = " · " + *t.Diff
		}
		lines = append(lines, fmt.Sprintf("%s code %s:%d-%d%s · tile %s%s%s%s", n, t.Path, t.Lines.Start, t.Lines.End, symbol, t.Object,
			provenance(t.Object, t.Side, t.Commit, t.Diff != nil, b), diff, edited))
		lines = append(lines, detail()...)
	case "dom":
		textPart, pointPart := "", ""
		if t.DOMText != nil {
			textPart = " \"" + clip(*t.DOMText, 80) + "\""
		}
		if t.Point != nil {
			pointPart = fmt.Sprintf(" · pixel (%d, %d) of %d×%d, from its top-left", t.Point.X, t.Point.Y, t.Point.W, t.Point.H)
		}
		kind := "browser"
		if o, ok := objects[t.Object]; ok {
			kind = string(o.Type)
		}
		lines = append(lines, fmt.Sprintf("%s dom %s · %s%s%s · %s tile %s%s", n, t.URL, t.Selector, textPart, pointPart, kind, t.Object, edited))
	case "terminal":
		name := terminalName(t.Object, b, caller)
		switch t.Part {
		case "selection":
			lines = append(lines, n+" terminal tile "+t.Object+name+" · selected text"+edited)
		case "rows":
			lines = append(lines, n+" terminal tile "+t.Object+name+" · screen rows around the click (> marks it)"+edited)
		case "command":
			parts := []string{"command output"}
			if t.Command != nil {
				if t.Command.Command != nil {
					parts[0] = "command `" + clip(*t.Command.Command, 120) + "`"
				}
				if t.Command.Exit != nil {
					parts = append(parts, "exit "+itoa(*t.Command.Exit))
				}
				if t.Command.DurationMs != nil {
					parts = append(parts, Duration(*t.Command.DurationMs))
				}
			}
			// The block's index (`read it: …`) is the app's terminal log's to say; without it, none.
			lines = append(lines, n+" "+strings.Join(parts, " · ")+" · output of terminal tile "+t.Object+name+edited)
		}
		var text []string
		if t.Part == "rows" {
			text = measure.SplitLF(t.Text)
		} else {
			text = terminalExcerptLines(t.Text)
		}
		lines = append(lines, terminalLines(text)...)
	case "group":
		lines = append(lines, detail()...)
	case "image":
		file := measure.ImageFile(t.Path, b.Root())
		extent := " (file unreadable)"
		if size := imageSize(file, b); size.ok {
			extent = fmt.Sprintf(" of %d×%d", int(size.width), int(size.height))
		}
		lines = append(lines, fmt.Sprintf("%s image %s · pixel (%d, %d)%s, from its top-left · tile %s%s", n, t.Path, t.X, t.Y, extent, t.Object, edited))
	case "note":
		lines = append(lines, noteItemLines(t.Item, t.Object, index, edited, b)...)
	case "console":
		lines = append(lines, consoleLines(t.Entry, t.Object, t.URL, index, edited, b)...)
	case "object":
		object, ok := objects[t.Object]
		if !ok {
			lines = append(lines, n+" object "+t.Object+" (deleted)")
			break
		}
		lines = append(lines, n+" "+describe(object, b, caller, nil)+edited)
		if markdown, ok := str(object.Props, "markdown"); ok && object.Type == model.Note {
			lines = append(lines, noteLines(markdown, t.Object, maxNoteLines, maxNoteCharacters, "    ", b)...)
		}
		if object.Type == model.Question && !past(b, question.MentionBytes(object.Props)) {
			lines = append(lines, question.MentionLines(object.Props)...)
		}
		// A terminal's screen and the page elements under a shape are the app's to read.
	}
	rev := ""
	if ids := t.ObjectIDs(); len(ids) > 0 {
		if o, ok := objects[ids[0]]; ok {
			rev = "@rev" + itoa(o.Rev)
		}
	}
	summary := ""
	if !past(b, linesBytes(lines)) {
		summary = strings.Join(lines, "\n")
	}
	return Resolved{ID: m.ID, Ref: "canvas:" + m.ID + rev, Label: m.Label, Summary: summary}
}

// Render is MentionContext.render: the `<canvas-mentions>` block around resolved mentions.
// targets are the mentions' targets; from and header ("" for none) name another agent's
// attachments (agent.prompt `mentions`).
func Render(resolved []Resolved, b BoardView, targets []map[string]any, from, header string) string {
	if len(resolved) == 0 {
		return ""
	}
	return Wrap(b, from, header, body(resolved, b, targets))
}

// Wrap is Render's block on b around its body: the opening line, from (""for none) naming
// whose, and header, when not "".
func Wrap(b BoardView, from, header, body string) string {
	open := BlockOpen(b, from)
	if header == "" {
		return open + "\n" + body
	}
	return open + "\n" + header + "\n" + body
}

// body is Render's block past its opening line and header: the resolved mentions and how to
// read more. Through Reading, a body past the budget overflows and is not built.
func body(resolved []Resolved, b BoardView, targets []map[string]any) string {
	out := make([]string, 0, len(resolved)+3)
	for _, r := range resolved {
		out = append(out, r.Summary)
	}
	objects := b.Objects()
	anyTerminal, anyOther := false, false
	for _, target := range targets {
		isTerminal := false
		switch target["kind"] {
		case "terminal":
			isTerminal = true
		case "object":
			id, _ := target["object"].(string)
			o, ok := objects[id]
			isTerminal = ok && o.Type == model.Terminal
		}
		if isTerminal {
			anyTerminal = true
		} else {
			anyOther = true
		}
	}
	if anyOther || len(targets) == 0 {
		out = append(out, "Read more with the easl SDK or CLI: easl get <id> --as graph; look with easl render <id>")
	}
	if anyTerminal {
		out = append(out, "Read more of a terminal: easl agent.read --target <id> (--block -1: its last command's output, -2 the one before)")
	}
	out = append(out, "</canvas-mentions>")
	if past(b, linesBytes(out)) {
		return ""
	}
	return strings.Join(out, "\n")
}

// BlockOpen is the opening line of Render's block on b, from (""for none) naming whose.
func BlockOpen(b BoardView, from string) string {
	open := "<canvas-mentions board=\"" + b.ID() + "\" root=\"" + b.Root() + "\""
	if from != "" {
		open += " from=\"" + from + "\""
	}
	return open + ">"
}

func terminalLines(lines []string) []string {
	trimmed := trimTerminal(lines, terminalHead, terminalTail)
	out := make([]string, len(trimmed))
	for i, l := range trimmed {
		out[i] = "    " + l
	}
	return out
}

func terminalName(id string, b BoardView, caller string) string {
	if id == caller {
		return " (your terminal)"
	}
	o, ok := b.Objects()[id]
	if !ok {
		return ""
	}
	return " \"" + clip(title(o, b), 60) + "\""
}

// provenance is MentionContext.provenance: where a code mention's lines come from.
func provenance(object string, side, commit *string, explicit bool, b BoardView) string {
	old := side != nil && *side == "old"
	if commit == nil {
		if old {
			return " · old side of diff"
		}
		return ""
	}
	sha := measure.CharPrefix(*commit, 7)
	if side == nil {
		return " · at " + sha
	}
	kind := ""
	if tile, ok := b.Objects()[object]; ok {
		switch tile.Type {
		case model.Code:
			var prop *string
			if s, ok := str(tile.Props, "diffBase"); ok {
				prop = &s
			}
			kind = diffBaseName(prop) + " "
		case model.Changes:
			base := changesBase(tile.Props)
			kind = diffBaseName(&base) + " "
		}
	}
	which := ""
	switch {
	case old && explicit:
		which = ", old side (base)"
	case old:
		which = ", old side"
	case explicit:
		which = ", new side (working tree)"
	}
	return " · diff vs " + kind + sha + which
}

// excerpt is MentionContext.excerpt: the mentioned lines marked `>`, with up to contextLines
// unmarked lines around them while the whole fits in limit lines. Through a Reads with a budget
// it stops at the first line past it (charge).
func excerpt(text codeRead, r model.LineRange, limit int, indent string, b BoardView) []string {
	count := text.count
	start, end := max(1, r.Start), min(count, r.End)
	if start > end {
		return []string{fmt.Sprintf("%s    (range %d-%d is outside the file)", indent, r.Start, r.End)}
	}
	pad := min(contextLines, max(0, limit-(end-start+1))/2)
	from := max(1, start-pad)
	to := min(count, end+pad, from+limit-1)
	var lines []string
	for number := from; number <= to; number++ {
		marker := "    "
		if number >= start && number <= end {
			marker = "  > "
		}
		label := itoa(number)
		if len(label) < 5 {
			label += strings.Repeat(" ", 5-len(label))
		} else {
			label = label[:5]
		}
		line := text.line(number)
		if !charge(b, len(indent)+len(marker)+len(label)+max(len(line.text), line.wide)) {
			return lines
		}
		lines = append(lines, indent+marker+label+line.text)
	}
	if r.End > to {
		lines = append(lines, indent+"    …")
	}
	return lines
}

// absolutePath is Board.absoluteURL(path).path.
func absolutePath(path, root string) string {
	if strings.HasPrefix(path, "/") {
		return path
	}
	return strings.TrimSuffix(root, "/") + "/" + path
}

func planCodeExcerpt(path string, side, commit *string, r *model.LineRange, limit int, b BoardView, batch codeBatch) func(string) []string {
	k := readKey{kind: readCode}
	var window codeWindow
	budget := measure.MaxReadBytes
	if commit != nil && (side == nil || *side != "new") {
		k.path, k.root, k.commit, k.pinned = path, b.Root(), *commit, true
	} else {
		k.path = absolutePath(path, b.Root())
		if v, ok := b.(reading); ok && v.reads.budget > 0 {
			budget = v.reads.budget
		}
		start := 1
		if r != nil {
			start = max(1, r.Start)
		}
		// EOF may shorten the range and make room for context before its start.
		window = codeWindow{max(1, start-contextLines), min(start, measure.MaxReadBytes) + limit - 1}
	}
	source := batch.add(k, window)
	k.line, k.end = window.first, window.last
	return func(indent string) []string {
		// A deferred fetch still needs the shared scan after this render returns.
		if v, ok := b.(reading); !ok || v.reads.direct != nil {
			defer source.release()
		}
		got := read(b, k, func(ctx context.Context) codeRead { return source.read(ctx, k, budget) })
		return codeExcerpt(got, r, limit, indent, b)
	}
}

// codeExcerpt formats the lines selected from Swift MentionContext.codeText's file or failure.
func codeExcerpt(got codeRead, r *model.LineRange, limit int, indent string, b BoardView) []string {
	if got.count == 0 {
		return []string{indent + got.failure}
	}
	if r == nil {
		return excerpt(got, model.LineRange{Start: 1, End: got.count}, limit, indent, b)
	}
	return excerpt(got, *r, limit, indent, b)
}

// imageSize is an image file's natural size (measure.ImageNaturalSize), read through Reads.
func imageSize(file string, b BoardView) imageRead {
	return read(b, readKey{kind: readImage, path: file}, func(context.Context) imageRead {
		w, h, ok, _ := measure.ImageNaturalSize(file)
		return imageRead{w, h, ok}
	})
}

// liveRoot is measure.LiveRoot (git worktrees), read through Reads.
func liveRoot(ref string, b BoardView) liveRead {
	root := b.Root()
	return read(b, readKey{kind: readLive, path: ref, root: root}, func(context.Context) liveRead {
		path, ok := measure.LiveRoot(ref, root)
		return liveRead{path, ok}
	})
}

// pathLabel is measure.PathLabel (an absolute path's worktree, from its `.git`), read through
// Reads.
func pathLabel(path string, b BoardView) string {
	if !strings.HasPrefix(path, "/") {
		return path
	}
	return read(b, readKey{kind: readPathLabel, path: path}, func(context.Context) string { return measure.PathLabel(path) })
}

// read is fetch's value for k. Through Reading it reads nothing: it serves what the Reads
// hold and notes what they lack (the zero T until then).
func read[T any](b BoardView, k readKey, fetch func(context.Context) T) T {
	v, ok := b.(reading)
	if !ok {
		return fetch(context.Background())
	}
	if got, have := v.reads.have[k]; have {
		return got.(T)
	}
	if got, made := v.reads.lack(k, func(ctx context.Context) any { return fetch(ctx) }); made {
		return got.(T)
	}
	var zero T
	return zero
}

// Reads are mention reads (files, git objects, image headers, live worktrees) made ahead,
// outside a lock, for a render under it through Reading: render, Fetch what it lacked with the
// lock let go, then render again until Complete. With a budget, a render stops at oversized
// excerpts (Overflowed).
type Reads struct {
	have    map[readKey]any
	missing map[readKey]func(context.Context) any
	budget  int
	spent   int
	over    bool
	// direct: a Context render with the lock let go makes each read it lacks at once.
	direct context.Context
}

type readKind int

const (
	readCode readKind = iota
	readImage
	readLive
	readPathLabel
	readTitle
	readNoteLines
	readNoteBody
	readNoteItem
	readContext
	readLabels
)

type readKey struct {
	kind               readKind
	path, root, commit string
	pinned             bool
	line, end          int
}

// noteRead is a scan of a note's markdown, with the markdown it scanned.
type noteRead struct {
	markdown string
	value    any
}

type codeRead struct {
	count   int
	lines   []string         // pinned text, in full
	window  map[int]codeLine // live text, only at requested line numbers
	failure string
}

func (c codeRead) line(number int) codeLine {
	if c.lines != nil {
		return codeLine{text: c.lines[number-1]}
	}
	return c.window[number]
}

type imageRead struct {
	width, height float64
	ok            bool
}

type liveRead struct {
	path string
	ok   bool
}

// NewReads is an empty Reads; budget, when positive, is the most bytes of code lines a render
// through it takes.
func NewReads(budget int) *Reads {
	return &Reads{have: map[readKey]any{}, missing: map[readKey]func(context.Context) any{}, budget: budget}
}

// Complete: no render through Reading lacked a read since the last Fetch.
func (r *Reads) Complete() bool { return len(r.missing) == 0 }

// Overflowed: the last render through Reading stopped at the budget.
func (r *Reads) Overflowed() bool { return r.over }

// Fetch makes the reads the renders lacked, until ctx ends (a git read it runs is killed, and
// those left stay lacking). It touches no board.
func (r *Reads) Fetch(ctx context.Context) {
	for k, fetch := range r.missing {
		if ctx.Err() != nil {
			return
		}
		r.have[k] = fetch(ctx)
		delete(r.missing, k)
	}
}

// lack notes fetch as the read k lacks, or, direct, makes it now (made).
func (r *Reads) lack(k readKey, fetch func(context.Context) any) (got any, made bool) {
	if r.direct != nil {
		got = fetch(r.direct)
		r.have[k] = got
		return got, true
	}
	r.missing[k] = fetch
	return nil, false
}

// LiveRoot is measure.LiveRoot through r (have false until a Fetch made it); a nil r reads now.
func (r *Reads) LiveRoot(ref, root string) (path string, ok, have bool) {
	if r == nil {
		path, ok = measure.LiveRoot(ref, root)
		return path, ok, true
	}
	k := readKey{kind: readLive, path: ref, root: root}
	got, have := r.have[k]
	if !have {
		got, have = r.lack(k, func(context.Context) any {
			path, ok := measure.LiveRoot(ref, root)
			return liveRead{path, ok}
		})
	}
	if !have {
		return "", false, false
	}
	live := got.(liveRead)
	return live.path, live.ok, true
}

type reading struct {
	BoardView
	reads *Reads
}

// Reading is b with its mention reads served from reads, for one render (its budget afresh).
func Reading(b BoardView, reads *Reads) BoardView {
	reads.ResetBudget()
	return reading{b, reads}
}

// Context is the body of the mention block on b of a message's mentions to caller (numbered
// from 1): Render's lines past its opening line and header (Wrap puts them around it). Through
// Reading nothing of it is resolved, split, scanned or built under the lock: the render notes
// it lacking, and a Fetch renders it with the lock let go from the objects it reads as they are
// now (freeze), the reads it lacks made at once; a render after takes it while b stays at
// revision, Overflowed once the body passes the budget. message names the message, its
// mentions the same while it keeps its id.
func Context(mentions []model.Mention, b BoardView, caller, message string, revision int) string {
	v, ok := b.(reading)
	if !ok {
		return contextBody(mentions, b, caller)
	}
	k := readKey{kind: readContext, path: message, root: b.Root(), commit: b.ID() + "\x00" + caller, line: revision}
	if got, have := v.reads.have[k]; have {
		c := got.(contextRead)
		v.reads.over = v.reads.over || c.over
		return c.body
	}
	if _, noted := v.reads.missing[k]; !noted {
		targets := make([]map[string]any, len(mentions))
		for i, m := range mentions {
			targets[i] = m.Target
		}
		reads, at := v.reads, freeze(v.BoardView, targets)
		reads.missing[k] = func(ctx context.Context) any {
			own := &Reads{have: reads.have, budget: reads.budget, direct: ctx}
			body := contextBody(mentions, reading{at, own}, caller)
			if own.over {
				return contextRead{over: true}
			}
			return contextRead{body: body}
		}
	}
	return ""
}

// contextRead is a Context render's body, "" when it overflowed.
type contextRead struct {
	body string
	over bool
}

func contextBody(mentions []model.Mention, b BoardView, caller string) string {
	resolved := ResolveAll(mentions, 1, b, caller)
	targets := make([]map[string]any, len(mentions))
	for i, m := range mentions {
		targets[i] = m.Target
	}
	return body(resolved, b, targets)
}

// Labels are Label of each of targets on b. Through Reading none is made under the lock: as
// Context, a Fetch makes them with the lock let go, and a render after takes them while b stays
// at revision (until then they are ""). key names the targets, the same while it does.
func Labels(targets []map[string]any, b BoardView, key string, revision int) []string {
	if len(targets) == 0 {
		return nil
	}
	v, ok := b.(reading)
	if !ok {
		return labels(targets, b)
	}
	k := readKey{kind: readLabels, path: key, root: b.Root(), commit: b.ID(), line: revision}
	if got, have := v.reads.have[k]; have {
		return got.([]string)
	}
	if _, noted := v.reads.missing[k]; !noted {
		reads, at := v.reads, frozenLabels(v.BoardView, targets)
		reads.missing[k] = func(ctx context.Context) any {
			return labels(targets, reading{at, &Reads{have: reads.have, budget: reads.budget, direct: ctx}})
		}
	}
	return make([]string, len(targets))
}

func labels(targets []map[string]any, b BoardView) []string {
	out := make([]string, len(targets))
	for i, target := range targets {
		out[i] = Label(target, b)
	}
	return out
}

// frozen is the objects of a board a render reads, as they were: a map of its own, each
// object's props shared, as a board replaces an object's props whole (a copy written) and
// never writes them in place.
type frozen struct {
	id, root string
	objects  map[string]model.Object
}

func (f *frozen) ID() string                       { return f.id }
func (f *frozen) Root() string                     { return f.root }
func (f *frozen) Objects() map[string]model.Object { return f.objects }

// freeze is what Resolve and Render read of b for targets, as it is now: the objects they
// name; the objects described (an object mentioned, a group's members, nested groups' too) with
// the arrows on them and those arrows' ends; for each shape described, the objects its frame
// meets (what it encloses and lies on), the arrows on them and the arrows with no end on an
// object that start or end in it; for a group, every group with its members (the group the
// members make is looked for). Arrows and groups are found through b's Index, the objects met
// in one walk of b for all its shapes.
func freeze(b BoardView, targets []map[string]any) *frozen {
	objects, index := b.Objects(), indexOf(b)
	f := &frozen{id: b.ID(), root: b.Root(), objects: map[string]model.Object{}}
	// copied copies the object id names alone; add copies it, an arrow with the objects its own
	// ends are on (its line names them), not theirs.
	copied := func(id string) (model.Object, bool) {
		o, ok := objects[id]
		if ok {
			f.objects[id] = o
		}
		return o, ok
	}
	endsCopied := map[string]bool{}
	add := func(id string) (model.Object, bool) {
		o, ok := copied(id)
		if ok && o.Type == model.Arrow && !endsCopied[id] {
			endsCopied[id] = true
			from, to := arrowEnds(o)
			copied(from)
			copied(to)
		}
		return o, ok
	}
	var described []model.Object
	isDescribed, expanded := map[string]bool{}, map[string]bool{}
	describe := func(o model.Object) {
		if !isDescribed[o.ID] {
			isDescribed[o.ID] = true
			described = append(described, o)
		}
	}
	var walk func(ids []string)
	walk = func(ids []string) {
		for _, id := range ids {
			o, ok := add(id)
			if !ok {
				continue
			}
			describe(o)
			if o.Type == model.Group && !expanded[id] {
				expanded[id] = true
				if members, ok := groupMembers(o.Props); ok {
					walk(members)
				}
			}
		}
	}
	groups := false
	for _, target := range targets {
		t, err := DecodeTarget(target)
		if err != nil {
			continue
		}
		switch t.Kind {
		case "group":
			groups = true
			walk(t.Objects)
		case "object":
			if o, ok := add(t.Object); ok {
				describe(o)
			}
		default:
			for _, id := range t.ObjectIDs() {
				add(id)
			}
		}
	}
	if groups {
		for group := range index.groups {
			if o, ok := add(group); ok {
				members, _ := groupMembers(o.Props)
				for _, id := range members {
					add(id)
				}
			}
		}
	}
	arrowsOn := func(id string) {
		for arrow := range index.arrowsOn[id] {
			add(arrow)
		}
	}
	var shapes []model.Frame
	for _, o := range described {
		arrowsOn(o.ID)
		if o.Type == model.Shape {
			shapes = append(shapes, o.Frame)
		}
	}
	if len(shapes) == 0 {
		return f
	}
	tree := newFrameTree(shapes)
	for id, frame := range index.frames {
		if tree.meets(frame) {
			add(id)
			arrowsOn(id)
		}
	}
	for arrow, ends := range index.loose {
		if ends.from && tree.contains(ends.fromX, ends.fromY) || ends.to && tree.contains(ends.toX, ends.toY) {
			add(arrow)
		}
	}
	return f
}

// pointEnd is the point an arrow's end key is at, as parseBinding reads one: exactly two
// numbers.
func pointEnd(arrow model.Object, key string) (x, y float64, ok bool) {
	e, _ := arrow.Props[key].(map[string]any)
	list, _ := e["point"].([]any)
	n := 0
	for _, v := range list {
		if f, isNumber := v.(float64); isNumber {
			switch n {
			case 0:
				x = f
			case 1:
				y = f
			}
			n++
		}
	}
	return x, y, n == 2
}

// frameTree is a bounding-volume tree over frames: each node bounds its frames (their extents,
// whichever way a frame's width and height run), split in two along whichever of their centres
// and edges spreads widest, so a frame or point is tried against the frames near it alone,
// however they lie.
type frameTree struct {
	bounds    extent
	frames    []model.Frame // a leaf's
	low, high *frameTree
}

// extent is the area a frame covers, its edges in order however its width and height run.
type extent struct{ minX, minY, maxX, maxY float64 }

func extentOf(f model.Frame) extent {
	return extent{min(f.X, f.MaxX()), min(f.Y, f.MaxY()), max(f.X, f.MaxX()), max(f.Y, f.MaxY())}
}

// meets: e and o share a point, edges included.
func (e extent) meets(o extent) bool {
	return max(e.minX, o.minX) <= min(e.maxX, o.maxX) && max(e.minY, o.minY) <= min(e.maxY, o.maxY)
}

const frameTreeLeaf = 4

// newFrameTree is the tree over frames, a copy of them sorted in place as it splits.
func newFrameTree(frames []model.Frame) *frameTree {
	return buildFrameTree(slices.Clone(frames))
}

// frameKeys are what a node's frames may be split along: their centres, then their edges.
var frameKeys = []func(extent) float64{
	func(e extent) float64 { return e.minX + e.maxX },
	func(e extent) float64 { return e.minY + e.maxY },
	func(e extent) float64 { return e.minX },
	func(e extent) float64 { return e.maxX },
	func(e extent) float64 { return e.minY },
	func(e extent) float64 { return e.maxY },
}

func buildFrameTree(frames []model.Frame) *frameTree {
	t := &frameTree{bounds: extent{math.Inf(1), math.Inf(1), math.Inf(-1), math.Inf(-1)}}
	for _, f := range frames {
		e := extentOf(f)
		t.bounds = extent{min(t.bounds.minX, e.minX), min(t.bounds.minY, e.minY), max(t.bounds.maxX, e.maxX), max(t.bounds.maxY, e.maxY)}
	}
	if len(frames) <= frameTreeLeaf {
		t.frames = frames
		return t
	}
	// The key the frames spread widest along; centres first, so that frames all centred alike
	// still part by their edges.
	best, widest := frameKeys[0], -1.0
	for _, key := range frameKeys {
		lo, hi := math.Inf(1), math.Inf(-1)
		for _, f := range frames {
			v := key(extentOf(f))
			lo, hi = min(lo, v), max(hi, v)
		}
		if hi-lo > widest {
			best, widest = key, hi-lo
		}
	}
	slices.SortFunc(frames, func(a, b model.Frame) int { return cmp.Compare(best(extentOf(a)), best(extentOf(b))) })
	half := len(frames) / 2
	t.low, t.high = buildFrameTree(frames[:half]), buildFrameTree(frames[half:])
	return t
}

// meets: frame's extent meets one of the tree's frames' (a superset of the frames it
// intersects, holds or lies in; the render says which).
func (t *frameTree) meets(frame model.Frame) bool {
	e := extentOf(frame)
	return t.meetsExtent(e)
}

func (t *frameTree) meetsExtent(e extent) bool {
	if !t.bounds.meets(e) {
		return false
	}
	if t.low == nil {
		for _, f := range t.frames {
			if extentOf(f).meets(e) {
				return true
			}
		}
		return false
	}
	return t.low.meetsExtent(e) || t.high.meetsExtent(e)
}

// contains: one of the tree's frames holds the point as the render takes it
// (rectContainsPoint: its right and bottom edges, and any frame of no extent, hold none); a
// node is passed over when its extent, right and bottom edges left out likewise, misses it.
func (t *frameTree) contains(x, y float64) bool {
	if x < t.bounds.minX || x >= t.bounds.maxX || y < t.bounds.minY || y >= t.bounds.maxY {
		return false
	}
	if t.low == nil {
		for _, f := range t.frames {
			if rectContainsPoint(f, x, y) {
				return true
			}
		}
		return false
	}
	return t.low.contains(x, y) || t.high.contains(x, y)
}

// frozenLabels is what Label reads of b for targets, as it is now: the objects they name.
func frozenLabels(b BoardView, targets []map[string]any) *frozen {
	objects := b.Objects()
	f := &frozen{id: b.ID(), root: b.Root(), objects: map[string]model.Object{}}
	for _, target := range targets {
		for _, id := range model.MentionObjects(target) {
			if o, ok := objects[id]; ok {
				f.objects[id] = o
			}
		}
	}
	return f
}

// ResetBudget starts a render afresh: nothing spent, not Overflowed.
func (r *Reads) ResetBudget() { r.spent, r.over = 0, false }

// past: n bytes a render through b writes are past its budget, so it overflowed and they are
// not written: what passes an inbox batch is never built.
func past(b BoardView, n int) bool {
	v, ok := b.(reading)
	if !ok || v.reads.budget <= 0 || n <= v.reads.budget {
		return false
	}
	v.reads.over = true
	return true
}

// linesBytes is how many bytes lines take joined by line breaks.
func linesBytes(lines []string) int {
	n := len(lines)
	for _, l := range lines {
		n += len(l)
	}
	return n
}

// charge takes n bytes of a render's code lines from b's budget; false, the render overflowed,
// once they pass it.
func charge(b BoardView, n int) bool {
	v, ok := b.(reading)
	if !ok || v.reads.budget <= 0 {
		return true
	}
	v.reads.spent += n
	v.reads.over = v.reads.over || v.reads.spent > v.reads.budget
	return !v.reads.over
}

// textAtCommit is GitDiffEngine.text(of:at:): file as of commit (`git cat-file blob`).
func textAtCommit(ctx context.Context, file, commit string) (string, bool) {
	directory := filepath.Dir(measure.StandardPath(file))
	for {
		if info, err := os.Stat(directory); (err == nil && info.IsDir()) || directory == "/" {
			break
		}
		directory = filepath.Dir(directory)
	}
	out, err := measure.RunGitContext(ctx, []string{"rev-parse", "--path-format=absolute", "--show-toplevel", "--git-dir", "--git-common-dir"}, directory, nil, 0, 0)
	if err != nil {
		return "", false
	}
	lines := measure.SplitLFOmittingEmpty(string(out))
	if len(lines) != 3 {
		return "", false
	}
	toplevel := strings.TrimSuffix(lines[0], "/") + "/"
	real := measure.RealPath(file)
	relative := real
	if strings.HasPrefix(real, toplevel) {
		relative = real[len(toplevel):]
	}
	data, err := measure.RunGitContext(ctx, []string{"cat-file", "blob", "--end-of-options", commit + ":" + relative}, lines[0], nil, 4<<20, 0)
	if err != nil {
		return "", false
	}
	return strings.ToValidUTF8(string(data), "\uFFFD"), true
}

// noteScan is scan(markdown), k's scan of a note's markdown. A note over inlineTitleBytes is
// scanned through Reads, outside the registry's lock, once for as long as its markdown stays
// the same (compared by its string, which an unchanged note shares).
func noteScan[T any](b BoardView, k readKey, markdown string, scan func(string) T) T {
	v, ok := b.(reading)
	if !ok || len(markdown) <= inlineTitleBytes {
		return scan(markdown)
	}
	if got, have := v.reads.have[k]; have && got.(noteRead).markdown == markdown {
		return got.(noteRead).value.(T)
	}
	if got, made := v.reads.lack(k, func(context.Context) any { return noteRead{markdown, scan(markdown)} }); made {
		return got.(noteRead).value.(T)
	}
	var zero T
	return zero
}

type noteHead struct {
	lines []string
	total int
}

// noteLines is MentionContext.noteLines: a whole note up to limit lines and characters.
func noteLines(markdown, id string, limit, characters int, indent string, b BoardView) []string {
	head := noteScan(b, readKey{kind: readNoteLines, path: id, line: limit}, markdown, func(markdown string) noteHead {
		source, total := measure.NoteLinesHead(markdown, limit)
		return noteHead{source, total}
	})
	return noteHeadLines(head.lines, head.total, id, characters, indent)
}

// noteHeadLines is noteLines of a note whose first lines are source (at most limit) and that
// has total lines.
func noteHeadLines(source []string, total int, id string, characters int, indent string) []string {
	var lines []string
	count := 0
	for _, line := range source {
		// Counted only past what is left: a line that cannot fit is not counted through.
		n := measure.CharCountUpTo(line, characters-count+1)
		if count+n > characters {
			break
		}
		lines = append(lines, indent+line)
		count += n + 1
	}
	if total > len(lines) {
		lines = append(lines, fmt.Sprintf("%s… %d more lines (easl get %s)", indent, total-len(lines), id))
	}
	return lines
}

// noteBody is the first limit lines and the line count of a group member note's body: its
// nonblank lines, the first left out when skipTitle, joined with LF and read again as lines
// (NoteLines), as MentionContext.memberDetail reads it, without splitting all of the note. Only
// a note's last line can end in CR, so the join splits where the lines did; that CR goes, and a
// last line it leaves empty goes too, as NoteLines drops an empty line after a final LF.
func noteBody(markdown string, skipTitle bool, limit int) ([]string, int) {
	var head []string
	total, first, lastEmpty := 0, true, false
	measure.EachNoteLine(markdown, func(line string) bool {
		if first {
			first = false
			if skipTitle {
				return true
			}
		}
		if measure.TrimWS(line) == "" {
			return true
		}
		line = strings.TrimSuffix(line, "\r")
		if total < limit {
			head = append(head, line)
		}
		total++
		lastEmpty = line == ""
		return true
	})
	switch {
	case total == 0:
		return []string{""}, 1
	case total > 1 && lastEmpty:
		total--
		head = head[:min(len(head), total)]
	}
	return head, total
}

// noteItemLines is MentionContext.noteItemLines: a note block as the note reads now.
func noteItemLines(item NoteItem, id string, index int, edited string, b BoardView) []string {
	note, ok := b.Objects()[id]
	if !ok {
		return []string{fmt.Sprintf("[%d] note %s (deleted)", index, id)}
	}
	markdown, _ := str(note.Props, "markdown")
	type itemRead struct {
		found, unchanged, isFound bool
		item                      NoteItem
	}
	got := noteScan(b, readKey{kind: readNoteItem, path: id, root: item.Text, line: item.Lines.Start}, markdown, func(markdown string) itemRead {
		found, unchanged, isFound := FindNoteItem(item.Text, item.Lines.Start, markdown)
		return itemRead{item: found, unchanged: unchanged, isFound: isFound}
	})
	found, unchanged, isFound := got.item, got.unchanged, got.isFound
	current := item
	if isFound {
		current = found
	}
	where := fmt.Sprintf("lines %d-%d", current.Lines.Start, current.Lines.End)
	if current.Lines.Start == current.Lines.End {
		where = fmt.Sprintf("line %d", current.Lines.Start)
	}
	path := ""
	if len(current.Headings) > 0 {
		path = " · in " + strings.Join(current.Headings, " › ")
	}
	lines := []string{fmt.Sprintf("[%d] note %s \"%s\" · %s, markdown %s%s%s", index, id, clip(title(note, b), 60), current.Noun(), where, path, edited)}
	switch {
	case !isFound:
		lines = append(lines, "    (no longer in the note; as it read when mentioned:)")
	case !unchanged:
		lines = append(lines, "    (changed since it was mentioned; as it reads now:)")
	}
	for _, l := range measure.NoteLines(current.Text) {
		lines = append(lines, "    "+l)
	}
	if omitted := current.OmittedLines(); omitted > 0 {
		lines = append(lines, fmt.Sprintf("    … %d more lines (easl get %s)", omitted, id))
	}
	return lines
}

// consoleLines is MentionContext.consoleLines: a page's message, error or failed request.
func consoleLines(entry PageLogEntry, id, url string, index int, edited string, b BoardView) []string {
	tile := ""
	if o, ok := b.Objects()[id]; ok {
		tile = " \"" + clip(title(o, b), 60) + "\""
	}
	when := ""
	if c := entry.ClockTime(); c != nil {
		when = " · at " + *c
	}
	lines := []string{fmt.Sprintf("[%d] page %s · browser tile %s%s · page %s%s%s", index, entry.Noun(), id, tile, url, when, edited)}
	text := measure.SplitLF(entry.Text)
	for _, l := range text[:min(len(text), maxExcerptLines)] {
		lines = append(lines, "    "+l)
	}
	if entry.Source != nil {
		lines = append(lines, "    source: "+*entry.Source)
	}
	frames := entry.Frames()
	if len(frames) > 0 {
		lines = append(lines, "    stack:")
	}
	for _, f := range frames[:min(len(frames), maxStackLines)] {
		lines = append(lines, "      "+f)
	}
	if len(frames) > maxStackLines {
		lines = append(lines, fmt.Sprintf("      … %d more frames", len(frames)-maxStackLines))
	}
	return lines
}

// MARK: Drawings

type binding struct {
	object   string
	isObject bool
	lines    *model.LineRange
	selector *string
	node     *string
	x, y     float64
}

func parseBinding(v any) (binding, bool) {
	m, _ := v.(map[string]any)
	if id, ok := m["object"].(string); ok {
		b := binding{object: id, isObject: true}
		if l, ok := m["lines"]; ok {
			if r, err := DecodeLineRange(l); err == nil {
				b.lines = &r
			}
		}
		if s, ok := m["selector"].(string); ok {
			b.selector = &s
		}
		if s, ok := m["node"].(string); ok {
			b.node = &s
		}
		return b, true
	}
	list, _ := m["point"].([]any)
	var values []float64
	for _, v := range list {
		if f, ok := v.(float64); ok {
			values = append(values, f)
		}
	}
	if len(values) == 2 {
		return binding{x: values[0], y: values[1]}, true
	}
	return binding{}, false
}

type arrowSpec struct {
	from, to binding
	relation *string
	label    *string
}

func parseArrow(props map[string]any) (arrowSpec, bool) {
	from, ok1 := parseBinding(props["from"])
	to, ok2 := parseBinding(props["to"])
	if !ok1 || !ok2 {
		return arrowSpec{}, false
	}
	spec := arrowSpec{from: from, to: to}
	if s, ok := props["relation"].(string); ok {
		spec.relation = &s
	}
	if s, ok := props["label"].(string); ok {
		spec.label = &s
	}
	return spec, true
}

func relationText(relation *string) string {
	if relation == nil {
		return ""
	}
	return " (" + *relation + ")"
}

// endName is MentionContext.endName.
func endName(b binding) string {
	if !b.isObject {
		return fmt.Sprintf("(%.0f, %.0f)", b.x, b.y)
	}
	switch {
	case b.lines != nil:
		return fmt.Sprintf("%s:%d-%d", b.object, b.lines.Start, b.lines.End)
	case b.node != nil:
		return b.object + " node " + *b.node
	case b.selector != nil:
		return b.object + " " + *b.selector
	}
	return b.object
}

// groupMembers is GroupSpec.members; ok false without a members array.
func groupMembers(props map[string]any) ([]string, bool) {
	list, ok := props["members"].([]any)
	if !ok {
		return nil, false
	}
	var out []string
	for _, v := range list {
		if s, ok := v.(string); ok {
			out = append(out, s)
		}
	}
	return out, true
}

// enclosed is Board.enclosed(by:): objects other than arrows lying wholly inside object.
func enclosed(object model.Object, b BoardView) []model.Object {
	if object.Hidden() || (object.Type == model.Group && (object.Frame.W <= 0 || object.Frame.H <= 0)) {
		return nil
	}
	var out []model.Object
	for _, o := range sortedObjects(b) {
		if !o.Hidden() && (o.Type != model.Group || (o.Frame.W > 0 && o.Frame.H > 0)) && o.ID != object.ID && o.Type != model.Arrow && object.Frame.Contains(o.Frame) {
			out = append(out, o)
		}
	}
	return out
}

func rectContainsPoint(f model.Frame, x, y float64) bool {
	return x >= f.X && x < f.MaxX() && y >= f.Y && y < f.MaxY()
}

// arrowsEnclosed is Board.arrows(enclosedBy:): arrows with both ends inside object.
func arrowsEnclosed(object model.Object, b BoardView) []arrowSpec {
	if object.Hidden() {
		return nil
	}
	inside := map[string]bool{}
	for _, o := range enclosed(object, b) {
		inside[o.ID] = true
	}
	within := func(e binding) bool {
		if e.isObject {
			return inside[e.object]
		}
		return rectContainsPoint(object.Frame, e.x, e.y)
	}
	var out []arrowSpec
	for _, o := range sortedObjects(b) {
		if o.Type != model.Arrow || o.ID == object.ID {
			continue
		}
		if spec, ok := parseArrow(o.Props); ok && within(spec.from) && within(spec.to) {
			out = append(out, spec)
		}
	}
	return out
}

func intersection(a, b model.Frame) (model.Frame, bool) {
	x0, y0 := max(a.X, b.X), max(a.Y, b.Y)
	x1, y1 := min(a.MaxX(), b.MaxX()), min(a.MaxY(), b.MaxY())
	if x1 < x0 || y1 < y0 {
		return model.Frame{}, false
	}
	return model.Frame{X: x0, Y: y0, W: x1 - x0, H: y1 - y0}, true
}

// host is MentionContext.host(of:): what a drawn shape lies on, and the part over it.
func host(object model.Object, b BoardView) (model.Object, model.Frame, bool, bool) {
	if object.Type != model.Shape {
		return model.Object{}, model.Frame{}, false, false
	}
	region := object.Frame
	var under []model.Object
	for _, o := range sortedObjects(b) {
		if !o.Hidden() && o.Type != model.Arrow && o.Type != model.Group && o.ID != object.ID && o.Z < object.Z {
			under = append(under, o)
		}
	}
	topmost := func(match func(model.Object) bool) (model.Object, bool) {
		var best model.Object
		found := false
		for _, o := range under {
			if match(o) && (!found || o.Z > best.Z) {
				best, found = o, true
			}
		}
		return best, found
	}
	if h, ok := topmost(func(o model.Object) bool { return o.Frame.Contains(region) }); ok {
		return h, region, false, true
	}
	area := region.W * region.H
	if area <= 0 {
		return model.Object{}, model.Frame{}, false, false
	}
	h, ok := topmost(func(o model.Object) bool {
		part, ok := intersection(o.Frame, region)
		return ok && part.W*part.H > area/2
	})
	if !ok {
		return model.Object{}, model.Frame{}, false, false
	}
	part, _ := intersection(h.Frame, region)
	return h, part, true, true
}

// describe is MentionContext.describe: one line with an object's spatial relations; omitting
// are arrows said elsewhere.
func describe(object model.Object, b BoardView, caller string, omitting map[string]bool) string {
	parts := []string{string(object.Type) + " " + object.ID}
	title := title(object, b)
	if title != "" {
		if object.Type == model.Shape {
			parts = append(parts, "\""+strings.ReplaceAll(title, "\n", "\\n")+"\"")
		} else {
			parts = append(parts, "\""+clip(title, 60)+"\"")
		}
	}
	if object.Type == model.Terminal && object.ID == caller {
		parts = append(parts, "(your terminal)")
	}
	if object.Type == model.Shape {
		if object.CreatedBy.Kind == "agent" {
			parts = append(parts, "(by agent)")
		} else {
			parts = append(parts, "(drawn by user)")
		}
		var inside []string
		for _, o := range enclosed(object, b) {
			inside = append(inside, o.ID)
		}
		if len(inside) > 0 {
			parts = append(parts, "· encloses "+strings.Join(inside, ", "))
		}
		for _, spec := range arrowsEnclosed(object, b) {
			parts = append(parts, "· inner arrow "+endName(spec.from)+" → "+endName(spec.to)+relationText(spec.relation))
		}
		if h, region, partly, ok := host(object, b); ok {
			zoom := measure.ObjectZoom(h)
			title := 0.0
			if h.Type.IsTile() {
				title = measure.TitleHeight
			}
			prefix := ""
			if partly {
				prefix = "partly "
			}
			parts = append(parts, fmt.Sprintf("· %sover %s %s at (%.0f, %.0f) %.0f×%.0f", prefix, h.Type, h.ID,
				(region.X-h.Frame.X)/zoom, (region.Y-h.Frame.Y-title)/zoom, region.W/zoom, region.H/zoom))
		}
	}
	for _, arrow := range sortedObjects(b) {
		if arrow.Type != model.Arrow || omitting[arrow.ID] {
			continue
		}
		relation := ""
		if r, ok := str(arrow.Props, "relation"); ok {
			relation = " (" + r + ")"
		}
		from, _ := arrow.Props["from"].(map[string]any)
		to, _ := arrow.Props["to"].(map[string]any)
		fromID, fromOK := from["object"].(string)
		toID, toOK := to["object"].(string)
		if fromOK && fromID == object.ID && toOK {
			parts = append(parts, "· arrow → "+toID+relation)
		} else if toOK && toID == object.ID && fromOK {
			parts = append(parts, "· arrow ← "+fromID+relation)
		}
	}
	if object.Type == model.Arrow {
		if spec, ok := parseArrow(object.Props); ok {
			parts = append(parts, "· "+endName(spec.from)+" → "+endName(spec.to)+relationText(spec.relation))
		}
	}
	return strings.Join(parts, " ")
}

// groupTarget is GroupMention.target: a group's members still on the board; ok false for
// anything but a group with members.
func groupTarget(id string, b BoardView) ([]string, bool) {
	objects := b.Objects()
	o, ok := objects[id]
	if !ok || o.Type != model.Group {
		return nil, false
	}
	members, ok := groupMembers(o.Props)
	if !ok {
		return nil, false
	}
	var present []string
	for _, m := range members {
		if _, ok := objects[m]; ok {
			present = append(present, m)
		}
	}
	return present, len(present) > 0
}

// planGroup is MentionContext.groupLines: each member (nested groups' members under it) with
// a cut of its content, then the arrows among them. Plan the shown members' file reads first.
func planGroup(ids []string, name *string, index int, edited string, b BoardView, caller string, batch codeBatch) func() []string {
	objects := b.Objects()
	var group *model.Object
	for _, o := range sortedObjects(b) {
		if o.Type != model.Group {
			continue
		}
		if members, ok := groupTarget(o.ID, b); ok && equalLines(members, ids) {
			group = &o
			break
		}
	}
	head := fmt.Sprintf("[%d] group ", index)
	if name != nil {
		head += "\"" + *name + "\" "
	}
	head += fmt.Sprintf("of %d objects", len(ids))
	if group != nil {
		head += " · group " + group.ID
	}
	type entry struct {
		object model.Object
		depth  int
		code   func(string) (string, []string)
	}
	var entries []entry
	seen := map[string]bool{}
	var walk func(ids []string, depth int)
	walk = func(ids []string, depth int) {
		for _, id := range ids {
			if seen[id] {
				continue
			}
			seen[id] = true
			o, ok := objects[id]
			if !ok {
				continue
			}
			entries = append(entries, entry{object: o, depth: depth})
			if o.Type == model.Group {
				if members, ok := groupMembers(o.Props); ok {
					walk(members, depth+1)
				}
			}
		}
	}
	walk(ids, 0)
	order := map[string]int{}
	for i, e := range entries {
		if _, ok := order[e.object.ID]; !ok {
			order[e.object.ID] = i
		}
	}
	type arrowEntry struct {
		arrow model.Object
		spec  arrowSpec
	}
	const far = int(^uint(0) >> 1)
	position := func(e binding) int {
		if e.isObject {
			if i, ok := order[e.object]; ok {
				return i
			}
		}
		return far
	}
	var arrows []arrowEntry
	for _, o := range sortedObjects(b) {
		if o.Type != model.Arrow {
			continue
		}
		spec, ok := parseArrow(o.Props)
		if !ok {
			continue
		}
		_, member := order[o.ID]
		if member || (position(spec.from) != far && position(spec.to) != far) {
			arrows = append(arrows, arrowEntry{o, spec})
		}
	}
	sort.SliceStable(arrows, func(i, j int) bool {
		a, c := arrows[i], arrows[j]
		if position(a.spec.from) != position(c.spec.from) {
			return position(a.spec.from) < position(c.spec.from)
		}
		if position(a.spec.to) != position(c.spec.to) {
			return position(a.spec.to) < position(c.spec.to)
		}
		return a.arrow.ID < c.arrow.ID
	})
	arrowIDs := map[string]bool{}
	for _, a := range arrows {
		arrowIDs[a.arrow.ID] = true
	}
	var arrowLines []string
	for _, a := range arrows[:min(len(arrows), maxGroupArrows)] {
		arrowLines = append(arrowLines, "      "+arrowLine(a.arrow, a.spec, b))
	}
	if len(arrows) > maxGroupArrows {
		arrowLines = append(arrowLines, fmt.Sprintf("      … %d more arrows", len(arrows)-maxGroupArrows))
	}
	budget := max(maxGroupLines-len(arrowLines)-1, maxGroupLines/2)
	var listed []entry
	for _, e := range entries {
		if !arrowIDs[e.object.ID] {
			listed = append(listed, e)
		}
	}
	shown := listed[:min(len(listed), budget)]
	for i := range shown {
		if shown[i].object.Type == model.Code {
			shown[i].code = planCodeMember(shown[i].object, b, batch)
		}
	}
	return func() []string {
		lines := []string{head + edited}
		room := budget - len(shown)
		cutTexts := 0
		for _, e := range shown {
			indent := "    " + strings.Repeat("  ", e.depth)
			var suffix string
			var detail []string
			if e.code != nil {
				suffix, detail = e.code(indent)
			} else {
				suffix, detail = memberDetail(e.object, indent, b)
			}
			lines = append(lines, indent+"- "+describe(e.object, b, caller, arrowIDs)+suffix)
			if len(detail) <= room {
				for _, d := range detail {
					lines = append(lines, clip(d, groupLineChars))
				}
				room -= len(detail)
			} else {
				cutTexts++
			}
		}
		cutMembers := len(listed) - len(shown)
		if len(arrowLines) > 0 {
			lines = append(lines, "    arrows among them:")
			lines = append(lines, arrowLines...)
		}
		var cut []string
		if cutTexts > 0 {
			cut = append(cut, fmt.Sprintf("the text of %d member%s", cutTexts, plural(cutTexts)))
		}
		if cutMembers > 0 {
			cut = append(cut, fmt.Sprintf("%d more member%s", cutMembers, plural(cutMembers)))
		}
		if len(cut) > 0 {
			more := "easl get <id>"
			if group != nil {
				more = "easl get " + group.ID + " --as graph"
			}
			lines = append(lines, "    (left out to keep this short: "+strings.Join(cut, " and ")+"; read them with "+more+")")
		}
		return lines
	}
}

func plural(n int) string {
	if n == 1 {
		return ""
	}
	return "s"
}

// arrowLine is MentionContext.arrowLine: `from "title" → to "title" · "label" (relation) · arrow id`.
func arrowLine(arrow model.Object, spec arrowSpec, b BoardView) string {
	end := func(e binding) string {
		name := ""
		if e.isObject {
			if o, ok := b.Objects()[e.object]; ok {
				name = title(o, b)
			}
		}
		if name == "" {
			return endName(e)
		}
		return endName(e) + " \"" + clip(name, 40) + "\""
	}
	label := ""
	if spec.label != nil && *spec.label != "" {
		label = " · \"" + clip(*spec.label, 60) + "\""
	}
	return end(spec.from) + " → " + end(spec.to) + label + relationText(spec.relation) + " · arrow " + arrow.ID
}

func planCodeMember(object model.Object, b BoardView, batch codeBatch) func(string) (string, []string) {
	if path, r, commit, ok := codeMentionOf(object, b); ok {
		render := planCodeExcerpt(path, nil, commit, &r, groupExcerptLines, b, batch)
		return func(indent string) (string, []string) {
			suffix := fmt.Sprintf(" · lines %d-%d%s", r.Start, r.End, provenance(object.ID, nil, commit, false, b))
			return suffix, render(indent)
		}
	}
	path, ok := nonEmpty(object.Props, "path")
	if !ok {
		return nil
	}
	var commit *string
	if c, ok := nonEmpty(object.Props, "pinnedCommit"); ok {
		commit = &c
	}
	render := planCodeExcerpt(path, nil, commit, nil, groupExcerptLines, b, batch)
	return func(indent string) (string, []string) { return "", render(indent) }
}

// memberDetail is MentionContext.memberDetail: what a group mention adds to a member's line
// (suffix) and under it.
func memberDetail(object model.Object, indent string, b BoardView) (string, []string) {
	switch object.Type {
	case model.Note:
		markdown, ok := str(object.Props, "markdown")
		if !ok {
			return "", nil
		}
		type bodyRead struct {
			first                  string
			titled, untitled       []string
			titledN, untitledTotal int
		}
		got := noteScan(b, readKey{kind: readNoteBody, path: object.ID}, markdown, func(markdown string) bodyRead {
			first, _ := measure.NoteLinesHead(markdown, 1)
			titled, titledN := noteBody(markdown, true, groupExcerptLines)
			untitled, untitledTotal := noteBody(markdown, false, groupExcerptLines)
			return bodyRead{first[0], titled, untitled, titledN, untitledTotal}
		})
		head, total := got.untitled, got.untitledTotal
		if lineTitle(got.first, b) == title(object, b) {
			head, total = got.titled, got.titledN
		}
		return "", noteHeadLines(head, total, object.ID, groupExcerptLines*groupLineChars, indent+"  ")
	case model.Browser:
		u, ok := nonEmpty(object.Props, "url")
		if !ok || u == title(object, b) {
			return "", nil
		}
		return " · " + u, nil
	case model.Group:
		members, _ := groupMembers(object.Props)
		return fmt.Sprintf(" of %d objects", len(members)), nil
	}
	// A shape's page elements are the app's to read.
	return "", nil
}

// codeMentionOf is what HandoffMention(object:).target(on:) gives a code tile with a range: a
// code mention of its file's lines at its pinned commit, or its ref's.
func codeMentionOf(tile model.Object, b BoardView) (string, model.LineRange, *string, bool) {
	raw, ok := tile.Props["range"]
	if !ok {
		return "", model.LineRange{}, nil, false
	}
	r, err := DecodeLineRange(raw)
	path, isString := str(tile.Props, "path")
	if err != nil || !isString {
		return "", model.LineRange{}, nil, false
	}
	var commit *string
	if c, ok := nonEmpty(tile.Props, "pinnedCommit"); ok {
		commit = &c
	}
	if commit == nil {
		if ref := measure.RefOf(tile.Props); ref != "" {
			if live := liveRoot(ref, b); live.ok {
				if !strings.HasPrefix(path, "/") {
					path = filepath.Join(live.path, path)
				}
				path = measure.RelativeToRoot(path, b.Root())
			} else if sha, ok := str(tile.Props, "refSha"); ok {
				commit = &sha
			} else {
				commit = &ref
			}
		}
	}
	return path, r, commit, true
}
