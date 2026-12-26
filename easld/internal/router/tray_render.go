package router

import (
	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/mention"
)

// stagedTextBytes is the most text tray.render gives, as much as a viewer pastes at once.
const stagedTextBytes = 1 << 20

// renderStaged is tray.render, for Easl Desktop, which keeps its staged mentions itself: the
// `<canvas-mentions>` text `caller` (a terminal, "" for none) would get of them from tray.drain,
// for a terminal nothing drains the tray for. Files and git objects are read with the registry's
// lock let go. A mention of an object that is gone says so.
func (r *Router) renderStaged(p map[string]any, from Conn, work *requestWork) (any, error) {
	b, err := r.boardOf(p)
	if err != nil {
		return nil, err
	}
	staged, err := parseStaged(p["staged"])
	if err != nil {
		return nil, err
	}
	caller, _ := optStr(p, "caller")
	reads, revision := mention.NewReads(stagedTextBytes), b.Revision()
	body := mention.Context(staged, mention.Reading(b, reads), caller, "", revision)
	if !reads.Complete() {
		ctx, cancel := r.codeSourceContext(from, work.started)
		defer cancel()
		r.unlockedCodeRead(work, func() { reads.Fetch(ctx) })
		if !reads.Complete() || ctx.Err() != nil {
			return nil, fail(api.CodeTimeout, "reading what the mentions name timed out or was cancelled")
		}
		body = mention.Context(staged, mention.Reading(b, reads), caller, "", revision)
	}
	if reads.Overflowed() {
		return nil, fail(api.CodeRefused, "the mentions take more than %d bytes as text", stagedTextBytes)
	}
	return map[string]any{"context": mention.Wrap(b, "", "", body)}, nil
}
