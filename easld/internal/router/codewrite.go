package router

import (
	"context"
	"path/filepath"
	"strings"
	"time"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

type codeRefResult struct {
	source *measure.RefSource
	err    error
}

// codeWrite is local to one object write or batch on one board.
type codeWrite struct {
	work     *requestWork
	from     Conn
	sources  measure.CodeSources
	refs     map[[2]string]codeRefResult
	prepared bool
}

func (w *codeWrite) resolve(ctx context.Context, ref, sha, root string) (*measure.RefSource, error) {
	key := [2]string{ref, sha}
	if got, ok := w.refs[key]; ok {
		return got.source, got.err
	}
	source, err := measure.ResolveRefContext(ctx, ref, sha, root)
	if w.refs == nil {
		w.refs = make(map[[2]string]codeRefResult)
	}
	got := codeRefResult{source, err}
	w.refs[key] = got
	if source != nil {
		w.refs[[2]string{ref, source.SHA}] = got
	}
	return source, err
}

type codeCheckoutCaller struct {
	id        string
	createdAt time.Time
	cwd       string
}

func strictCodeCreate(method string, p map[string]any) bool {
	return method == "object.create" && p["type"] == string(model.Code) && boolParam(p, "requireLocation")
}

func (r *Router) codeCheckoutCaller(b *board.Board, p map[string]any) codeCheckoutCaller {
	id := r.callerOf(p)
	if o := b.Objects()[id]; id != "" && o.Type == model.Terminal {
		return codeCheckoutCaller{id: id, createdAt: o.CreatedAt, cwd: b.WorkingDirectory(id)}
	}
	return codeCheckoutCaller{}
}

func (r *Router) readCodeInCallerCheckout(ctx context.Context, sources measure.CodeSources, props map[string]any, root, cwd, path string) codeLocationResult {
	return r.runCodeLocation(ctx, true, func(ctx context.Context) codeLocationResult {
		checkout, ok := r.codeCounterpart(root, cwd)
		if ctx.Err() != nil {
			return codeLocationResult{}
		}
		var got codeLocationResult
		if ok {
			props = copyParams(props)
			props["path"] = store.Standardized(filepath.Join(checkout, path))
			got.rebased = props
		}
		got.snapshot = sources[measure.CodeSourceOf(props)]
		if got.snapshot == nil {
			got.snapshot = r.readLiveCode(ctx, props, root, nil)
		}
		return got
	})
}

func (r *Router) readCodeWrite(ctx context.Context, w *codeWrite, props map[string]any, root string, strict bool) (*measure.CodeSnapshot, error) {
	key := measure.CodeSourceOf(props)
	if got := w.sources[key]; got != nil {
		return got, nil
	}
	var ref *measure.RefSource
	var refErr error
	if name := measure.RefOf(props); name != "" && stringOf(props["pinnedCommit"]) == "" {
		ref, refErr = w.resolve(ctx, name, stringOf(props["refSha"]), root)
	}
	var got *measure.CodeSnapshot
	if strict && (!key.Git() || ref != nil && ref.Commit == nil) {
		var err error
		got, err = r.snapshotLiveCode(ctx, props, root, ref)
		if err != nil {
			return nil, err
		}
	} else {
		got = measure.SnapshotCodeRange(ctx, props, root, ref, refErr)
	}
	w.rememberSource(key, got)
	return got, nil
}

func (w *codeWrite) rememberSource(key measure.CodeSourceKey, got *measure.CodeSnapshot) {
	if w.sources == nil {
		w.sources = make(measure.CodeSources)
	}
	w.sources[key] = got
}

func (r *Router) codeSourceContext(from Conn, started time.Time) (context.Context, func()) {
	parent := r.stopping
	if from != nil {
		parent = from.Context()
	}
	ctx, cancel := measure.CodeWriteContext(parent, started)
	stop := context.AfterFunc(r.stopping, cancel)
	return ctx, func() {
		stop()
		cancel()
	}
}

func (r *Router) unlockedCodeRead(work *requestWork, read func()) {
	r.reg.Mu.Unlock()
	defer func() {
		r.reg.Mu.Lock()
		// Preparation has not queued any jobs. Those queued while unlocked belong to other requests.
		work.sessions = r.queuedSessions()
	}()
	read()
}

// prepareCodeWrite runs before any transaction starts. original is the pre-transaction
// object (if any); prior is the effective object after the earlier ops of a batch.
func (r *Router) prepareCodeWrite(w *codeWrite, b *board.Board, method string, p map[string]any, prior, original model.Object, substitute func(map[string]any) map[string]any, recheck func() error) (map[string]any, *measure.CodeSnapshot, bool, error) {
	props := asMap(p["props"])
	effective := props
	if method == "object.update" {
		if prior.Type != model.Code {
			return p, nil, false, nil
		}
		effective = prior.Props
		if props != nil {
			effective = model.MergeProps(model.Code, effective, props)
		}
	} else if p["type"] != string(model.Code) {
		return p, nil, false, nil
	}
	strict := strictCodeCreate(method, p)
	if strict {
		if props == nil {
			return nil, nil, false, invalid("props must be an object")
		}
		if props["range"] == nil {
			return nil, nil, false, invalid("requireLocation requires a valid code range")
		}
		if err := inOpening(b, p); err != nil {
			return nil, nil, false, err
		}
	}
	handled := effective["range"] != nil && measure.CodeSourceOf(effective).Git()
	_, tracks := measure.CodeAnchorFence(effective)
	read := strict || handled && (method == "object.create" || p["size"] == "fit" || tracks)
	_, oldTracks := measure.CodeAnchorFence(original.Props)
	readOriginal := b.MaxLine > 0 && oldTracks && measure.CodeSourceOf(original.Props).Git()
	_, writesRef := props["ref"]
	resolve := handled && writesRef && (read || stringOf(effective["pinnedCommit"]) == "")
	if !read && !readOriginal && !resolve {
		// A later fit in the same batch can use the earlier strict create's source.
		if p["size"] == "fit" && len(w.sources) != 0 {
			return p, w.sources[measure.CodeSourceOf(effective)], false, nil
		}
		return p, nil, false, nil
	}
	w.prepared = true
	root, opening := b.Root(), b.Opening()
	path := stringOf(props["path"])
	// Match the ordinary Code checkout rewrite: leave absolute, tilde and Git paths alone.
	inCheckout := strict && path != "" && !strings.HasPrefix(path, "/") && !strings.HasPrefix(path, "~") && !measure.CodeSourceOf(props).Git()
	var caller codeCheckoutCaller
	if inCheckout {
		caller = r.codeCheckoutCaller(b, p)
	}
	ctx, cancel := r.codeSourceContext(w.from, w.work.started)
	defer cancel()
	var snapshot *measure.CodeSnapshot
	var prepErr error
	r.unlockedCodeRead(w.work, func() {
		if resolve {
			fields, err := writtenRefProps(props, prior.Props, model.Code, root, func(ref, sha string) (*measure.RefSource, error) {
				return w.resolve(ctx, ref, sha, root)
			})
			if err != nil {
				prepErr = err
				return
			}
			if fields != nil {
				p = copyParams(p)
				p["props"] = fields
				effective = fields
				if method == "object.update" {
					effective = model.MergeProps(model.Code, prior.Props, fields)
				}
			}
		}
		if read {
			if substitute != nil {
				patch := substitute(asMap(p["props"]))
				if method != "object.update" {
					effective = patch
				} else if patch != nil {
					effective = model.MergeProps(model.Code, prior.Props, patch)
				}
			}
			if caller.id != "" {
				// A batch may substitute a $n path, but only if checkout rebasing leaves it relative.
				got := r.readCodeInCallerCheckout(ctx, w.sources, effective, root, caller.cwd, path)
				if got.err != nil {
					prepErr = got.err
					return
				}
				if got.rebased != nil {
					effective = got.rebased
					if substitute != nil {
						props = copyParams(props)
						props["path"] = effective["path"]
					} else {
						props = effective
					}
					p = copyParams(p)
					p["props"] = props
				}
				snapshot = got.snapshot
				w.rememberSource(measure.CodeSourceOf(effective), snapshot)
			} else {
				snapshot, prepErr = r.readCodeWrite(ctx, w, effective, root, strict)
			}
			if prepErr != nil {
				return
			}
		}
		if readOriginal {
			_, prepErr = r.readCodeWrite(ctx, w, original.Props, root, false)
		}
	})
	if err := ctx.Err(); err != nil {
		return nil, nil, false, codeSourceTimedOut()
	}
	if current, ok := r.reg.Board(b.ID()); !ok || current != b || b.Opening() != opening || b.Root() != root {
		return nil, nil, false, board.Conflict("board %s changed while resolving code source: retry", b.ID())
	}
	if _, err := r.availableBoard(b); err != nil {
		return nil, nil, false, err
	}
	if inCheckout && r.codeCheckoutCaller(b, p) != caller {
		return nil, nil, false, board.Conflict("caller checkout changed while resolving code source: retry")
	}
	if err := recheck(); err != nil {
		return nil, nil, false, err
	}
	return p, snapshot, resolve, prepErr
}

func checkCodeWriteObject(b *board.Board, was model.Object) error {
	if was.ID != "" {
		now, ok := b.Objects()[was.ID]
		if !ok || now.Type != was.Type || now.CreatedAt != was.CreatedAt || now.Rev != was.Rev || !model.Equal(now.Props, was.Props) {
			return board.Conflict("object %s changed while resolving code source: retry", was.ID)
		}
	}
	return nil
}
