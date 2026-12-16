package router

import (
	"context"
	"errors"
	"log"
	"os"
	"slices"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
)

const changesPreviewTimeout = 4 * time.Second

type changesPreviewRead struct {
	requestID     any
	object        string
	root          string
	opening       string
	rev           int
	props         map[string]any
	offset, limit int
}

func (r *Router) changesPreview(p map[string]any) (any, error) {
	id, err := str(p, "id")
	if err != nil {
		return nil, err
	}
	offset, limit := 0, 200
	if raw, present := p["offset"]; present {
		n, ok := raw.(float64)
		if !ok || (n != 0 && !positiveInteger(n)) {
			return nil, invalid("offset must be a non-negative integer")
		}
		offset = int(min(n, measure.ChangesPreviewLineLimit))
	}
	if raw, present := p["limit"]; present {
		n, ok := raw.(float64)
		if !ok || !positiveInteger(n) || n > 400 {
			return nil, invalid("limit must be an integer from 1 through 400")
		}
		limit = int(n)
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
	if o.Type != model.Changes {
		return nil, invalid("changes.preview requires a changes object")
	}
	if raw, present := p["rev"]; present {
		n, ok := raw.(float64)
		if !ok || !positiveInteger(n) {
			return nil, invalid("rev must be a positive integer")
		}
		if n != float64(o.Rev) {
			return nil, fail(api.CodeConflict, "changes %s changed since revision %v", id, n)
		}
	}
	props := make(map[string]any, 6)
	for _, key := range [...]string{"root", "base", "head", "ref", "refSha"} {
		if value, ok := o.Props[key].(string); ok {
			props[key] = value
		}
	}
	switch paths := o.Props["paths"].(type) {
	case []any:
		props["paths"] = slices.Clone(paths)
	case []string:
		props["paths"] = slices.Clone(paths)
	}
	return changesPreviewRead{object: id, root: b.Root(), opening: b.Opening(), rev: o.Rev, props: props, offset: offset, limit: limit}, nil
}

func (r *Router) replyChangesPreview(c Conn, read changesPreviewRead) any {
	conn := c.Context()
	wait, cancelWait := context.WithTimeout(conn, changesPreviewTimeout)
	timedOut := func() any {
		if conn.Err() != nil {
			return nil
		}
		return failureReply(read.requestID, fail(api.CodeTimeout, "changes preview timed out"))
	}
	select {
	case r.changesPreviewSlots <- struct{}{}:
	case <-wait.Done():
		cancelWait()
		return timedOut()
	}
	waitErr := wait.Err()
	cancelWait()
	if waitErr != nil {
		<-r.changesPreviewSlots
		return timedOut()
	}
	ctx, cancel := context.WithTimeout(conn, changesPreviewTimeout)
	defer cancel()
	type outcome struct {
		view api.ChangesPreview
		err  error
	}
	done := make(chan outcome)
	go func() {
		var got outcome
		defer func() {
			if recover() != nil {
				got.err = fail(api.CodeInternal, "changes preview worker panicked")
			}
			select {
			case done <- got:
				// The caller holds the slot through synchronous reply encoding.
			case <-ctx.Done():
				// A canceled read still owns its slot until the worker exits.
				<-r.changesPreviewSlots
			}
		}()
		started := time.Now()
		got.view, got.err = r.readChangesPreview(ctx, read.props, read.root, read.offset, read.limit)
		if got.err != nil {
			got.err = changesPreviewFailure(got.err)
		}
		if os.Getenv("EASL_DEV_HOST_READ_TRACE") == "1" {
			log.Printf("changes.preview object=%s offset=%d limit=%d totalLines=%d output=%d duration=%s", read.object, read.offset, read.limit, got.view.TotalLines, len(got.view.Lines), time.Since(started))
		}
	}()
	select {
	case got := <-done:
		defer func() { <-r.changesPreviewSlots }()
		if ctx.Err() != nil {
			return timedOut()
		}
		if got.err != nil {
			return failureReply(read.requestID, got.err)
		}
		got.view.ID, got.view.Opening, got.view.Rev = read.object, read.opening, read.rev
		c.Send(okReply(read.requestID, got.view))
		return nil
	case <-ctx.Done():
		return timedOut()
	}
}

func changesPreviewFailure(err error) error {
	var source *measure.ChangesPreviewError
	if errors.As(err, &source) {
		return fail(source.Kind, "%s", source.Message)
	}
	var git *measure.GitError
	if errors.Is(err, context.DeadlineExceeded) || (errors.As(err, &git) && git.Kind == "timedOut") {
		return fail(api.CodeTimeout, "changes preview timed out")
	}
	return fail(api.CodeUnreadable, "changes diff could not be read")
}
