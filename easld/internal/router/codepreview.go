package router

import (
	"context"
	"errors"
	"log"
	"math"
	"os"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
)

const codePreviewTimeout = 2 * time.Second

type codePreviewRead struct {
	requestID any
	object    string
	root      string
	opening   string
	rev       int
	props     map[string]any
	start     int
	count     int
}

func (r *Router) validateCodeLocation(p map[string]any, from Conn, work *requestWork) (any, error) {
	board, err := str(p, "board")
	if err != nil || board == "" {
		return nil, invalid("board must be a nonempty board id")
	}
	opening, err := str(p, "opening")
	if err != nil || opening == "" {
		return nil, invalid("opening must be a nonempty string")
	}
	path, err := str(p, "path")
	if err != nil {
		return nil, err
	}
	span, err := requestedCodeSpan(p)
	if err != nil {
		return nil, err
	}
	b, err := r.boardOf(p)
	if err != nil {
		return nil, err
	}
	root := b.Root()
	props := map[string]any{"path": path}
	ctx, cancel := r.codeSourceContext(from, work.started)
	defer cancel()
	var got codeLocationResult
	r.unlockedCodeRead(work, func() {
		got = r.runCodeLocation(ctx, true, func(ctx context.Context) codeLocationResult {
			path, err := r.readLiveCode(ctx, props, root, nil).Location(span.End)
			verdict := codeLocationVerdict{path: path, err: err}
			if err == nil {
				candidates := r.codeLocationCandidates(ctx, b, span)
				verdict.matches = candidates.match(ctx, root, path)
				verdict.revision = candidates.revision
			}
			return codeLocationResult{location: verdict}
		})
	})
	if got.err != nil {
		return nil, got.err
	}
	if ctx.Err() != nil {
		return nil, codeSourceTimedOut()
	}
	current, err := r.boardOf(p)
	if err != nil {
		return nil, err
	}
	if current != b || current.Root() != root {
		return nil, fail(api.CodeConflict, "board %s changed while resolving code source: retry", board)
	}
	if got.location.err != nil {
		return nil, codePreviewFailure(got.location.err)
	}
	if got.location.revision != current.Revision() {
		return nil, fail(api.CodeConflict, "board %s changed while checking code tiles: retry", board)
	}
	if got.location.matches == nil {
		got.location.matches = map[string]int{}
	}
	return map[string]any{"path": got.location.path, "matches": got.location.matches}, nil
}

// A missing line means the entire file. Otherwise the bounds are inclusive.
func requestedCodeSpan(p map[string]any) (model.LineRange, error) {
	var span model.LineRange
	start, hasStart := p["line"]
	end, hasEnd := p["endLine"]
	if !hasStart && !hasEnd {
		return span, nil
	}
	first, ok := model.Int(start)
	if !ok || first < 1 {
		return span, invalid("line must be a positive integer")
	}
	last := first
	if hasEnd {
		last, ok = model.Int(end)
		if !ok || last < first {
			return span, invalid("endLine must be an integer at or after line")
		}
	}
	return model.LineRange{Start: first, End: last}, nil
}

type codeLocationCandidate struct {
	id     string
	rev    int
	source measure.CodeSourceKey
}

type codeLocationCandidates struct {
	tiles    []codeLocationCandidate
	revision int
}

func (r *Router) codeLocationCandidates(ctx context.Context, b *board.Board, span model.LineRange) codeLocationCandidates {
	r.reg.Mu.Lock()
	defer r.reg.Mu.Unlock()
	candidates := codeLocationCandidates{revision: b.Revision()}
	for id, o := range b.Objects() {
		if ctx.Err() != nil {
			break
		}
		if o.Type != model.Code || !(o.Frame.W > 0 && o.Frame.H > 0) {
			continue
		}
		if saved := o.Props["range"]; saved != nil {
			if rng, ok := model.LineRangeFromJSON(saved); !ok || span.Start == 0 || rng != span {
				continue
			}
		} else if span.Start != span.End {
			// Whole-file tiles also serve legacy single-line jumps, not explicit excerpts.
			continue
		}
		if source := measure.CodeSourceOf(o.Props); !source.Git() {
			candidates.tiles = append(candidates.tiles, codeLocationCandidate{id, o.Rev, source})
		}
	}
	return candidates
}

func (c codeLocationCandidates) match(ctx context.Context, root, path string) map[string]int {
	if len(c.tiles) == 0 {
		return nil
	}
	match := measure.LiveCodeMatcher(ctx, root, path)
	var matches map[string]int
	for _, o := range c.tiles {
		if ctx.Err() != nil {
			return nil
		}
		if match(o.source) {
			if matches == nil {
				matches = make(map[string]int)
			}
			matches[o.id] = o.rev
		}
	}
	return matches
}

func codeSourceTimedOut() error {
	return fail(api.CodeTimeout, "code source lookup timed out or was cancelled")
}

type codeLocationResult struct {
	snapshot *measure.CodeSnapshot
	rebased  map[string]any
	location codeLocationVerdict
	err      error
}

type codeLocationVerdict struct {
	path     string
	matches  map[string]int // saved object ID to the revision whose source was authorized
	revision int
	err      error
}

func (r *Router) snapshotLiveCode(ctx context.Context, props map[string]any, root string, ref *measure.RefSource) (*measure.CodeSnapshot, error) {
	got := r.runCodeLocation(ctx, ref == nil, func(ctx context.Context) codeLocationResult {
		return codeLocationResult{snapshot: r.readLiveCode(ctx, props, root, ref)}
	})
	return got.snapshot, got.err
}

func (r *Router) runCodeLocation(ctx context.Context, shortDeadline bool, read func(context.Context) codeLocationResult) codeLocationResult {
	if shortDeadline {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, codePreviewTimeout)
		defer cancel()
	}
	select {
	case r.codeLocationSlots <- struct{}{}:
	case <-ctx.Done():
		return codeLocationResult{err: codeSourceTimedOut()}
	}
	if ctx.Err() != nil {
		<-r.codeLocationSlots
		return codeLocationResult{err: codeSourceTimedOut()}
	}
	done := make(chan codeLocationResult, 1)
	go func() {
		var got codeLocationResult
		defer func() {
			if recover() != nil {
				got.err = fail(api.CodeInternal, "code source worker panicked")
			}
			// A cancelled request can't reclaim a slot from a blocked syscall.
			<-r.codeLocationSlots
			done <- got
		}()
		got = read(ctx)
	}()
	select {
	case got := <-done:
		if ctx.Err() == nil {
			return got
		}
	case <-ctx.Done():
	}
	return codeLocationResult{err: codeSourceTimedOut()}
}

func (r *Router) codePreview(p map[string]any) (any, error) {
	id, err := str(p, "id")
	if err != nil {
		return nil, err
	}
	start, count := 0, 200
	if raw, present := p["startLine"]; present {
		n, ok := raw.(float64)
		if !ok || !positiveInteger(n) {
			return nil, invalid("startLine must be a positive integer")
		}
		start = int(min(n, measure.CodePreviewLineLimit))
	}
	if raw, present := p["maxLines"]; present {
		n, ok := raw.(float64)
		if !ok || !positiveInteger(n) || n > 400 {
			return nil, invalid("maxLines must be an integer from 1 through 400")
		}
		count = int(n)
	}
	if opening, present := p["opening"]; present && opening == "" {
		return nil, invalid("opening must not be empty")
	}
	b, err := r.objectBoard(p, id)
	if err != nil {
		return nil, err
	}
	o, err := b.Object(id)
	if err != nil {
		return nil, err
	}
	if o.Type != model.Code {
		return nil, invalid("code.preview requires a code object")
	}
	if raw, present := p["rev"]; present {
		n, ok := raw.(float64)
		if !ok || !positiveInteger(n) {
			return nil, invalid("rev must be a positive integer")
		}
		if n != float64(o.Rev) {
			return nil, fail(api.CodeConflict, "code %s changed since revision %v", id, n)
		}
	}
	if path, ok := o.Props["path"].(string); !ok || path == "" {
		return nil, invalid("code path is required")
	}
	props := make(map[string]any, 8)
	for _, key := range [...]string{"path", "root", "ref", "refSha", "pinnedCommit", "followOf", "anchor"} {
		if value, ok := o.Props[key].(string); ok {
			props[key] = value
		}
	}
	if span := asMap(o.Props["range"]); span != nil {
		props["range"] = map[string]any{"start": span["start"], "end": span["end"]}
	}
	return codePreviewRead{object: id, root: b.Root(), opening: b.Opening(), rev: o.Rev, props: props, start: start, count: count}, nil
}

func positiveInteger(n float64) bool { return n >= 1 && !math.IsInf(n, 0) && n == math.Trunc(n) }

func (r *Router) replyCodePreview(c Conn, read codePreviewRead) any {
	conn := c.Context()
	wait, cancelWait := context.WithTimeout(conn, codePreviewTimeout)
	timedOut := func() any {
		if conn.Err() != nil {
			return nil
		}
		return failureReply(read.requestID, fail(api.CodeTimeout, "code preview timed out"))
	}
	select {
	case r.codePreviewSlots <- struct{}{}:
	case <-wait.Done():
		cancelWait()
		return timedOut()
	}
	waitErr := wait.Err()
	cancelWait()
	if waitErr != nil {
		<-r.codePreviewSlots
		return timedOut()
	}
	ctx, cancel := context.WithTimeout(conn, codePreviewTimeout)
	defer cancel()
	type outcome struct {
		view api.CodePreview
		err  error
	}
	done := make(chan outcome)
	go func() {
		var got outcome
		defer func() {
			if recover() != nil {
				got.err = fail(api.CodeInternal, "code preview worker panicked")
			}
			select {
			case done <- got:
				// The caller holds the slot through synchronous reply encoding.
			case <-ctx.Done():
				// File syscalls may outlast cancellation; only the worker can release this slot.
				<-r.codePreviewSlots
			}
		}()
		started := time.Now()
		var err error
		got.view, err = r.readCodePreview(ctx, read.props, read.root, read.start, read.count)
		if err != nil {
			got.err = codePreviewFailure(err)
		}
		if os.Getenv("EASL_DEV_HOST_READ_TRACE") == "1" {
			view := &got.view
			log.Printf("code.preview object=%s startLine=%d maxLines=%d totalLines=%d output=%d duration=%s", read.object, view.StartLine, read.count, view.TotalLines, len(view.Lines), time.Since(started))
		}
	}()
	select {
	case got := <-done:
		defer func() { <-r.codePreviewSlots }()
		if ctx.Err() != nil {
			return timedOut()
		}
		if got.err != nil {
			return failureReply(read.requestID, got.err)
		}
		got.view.Opening, got.view.Rev = read.opening, read.rev
		c.Send(okReply(read.requestID, got.view))
		return nil
	case <-ctx.Done():
		return timedOut()
	}
}

func codePreviewFailure(err error) error {
	var failure *measure.Failure
	if errors.As(err, &failure) {
		return failure
	}
	var source *measure.SourceError
	if errors.As(err, &source) {
		switch source.Kind {
		case "noSuchFile", "unknownCommit", "notAtCommit":
			return fail(api.CodeNotFound, "code source not found")
		case "refused":
			return fail(api.CodeRefused, "code source outside the allowed paths or not a regular file")
		case "tooLarge":
			return fail(api.CodeUnreadable, "code source exceeds the 1 MiB range limit")
		case "invalidRevision":
			return invalid("invalid code source revision")
		}
	}
	return fail(api.CodeUnreadable, "code source could not be read")
}
