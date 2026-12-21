package router

import (
	"context"
	"errors"
	"fmt"
	"maps"
	"math"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"time"
	"unicode"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/mention"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/question"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// write is object.create/update/upsert as ApiRouter.handle runs them: an upsert resolved to its
// create or update, paths taken into the caller's checkout, refs resolved, note ranges
// anchored, a duplicate changes tile reused, `size: "fit"` measured, overlaps reported, and a
// code tile's range re-anchored; from the write on, one API write (sent) replying to request rid.
func (r *Router) write(rid any, method string, p map[string]any, from Conn, work *requestWork) (any, error) {
	var err error
	p, err = normalizedExpiry(p, time.Now())
	if err != nil {
		return nil, err
	}
	upsert := method == "object.upsert"
	params := p
	if upsert {
		method, params, err = r.upserted(p, keyPlan{})
		if err != nil {
			return nil, err
		}
	}
	_, viewer := p["viewer"]
	if !viewer && (upsert || method == "object.create") {
		if typ, ok := model.ParseObjectType(stringOf(p["type"])); ok {
			if err := checkAgentProps(typ, params, nil, true); err != nil {
				return nil, err
			}
		}
	}
	authored := params
	params, err = r.inCallersCheckout(method, params, nil)
	if err != nil {
		return nil, err
	}
	var code codeWrite
	var snapshot *measure.CodeSnapshot
	var handled bool
	if method == "object.update" || params["type"] == string(model.Code) {
		b, lookup := r.writeBoard(method, params)
		if lookup == nil {
			was := b.Objects()[stringOf(params["id"])]
			if !viewer && !upsert && method == "object.update" && was.Type != "" {
				if err := checkAgentProps(was.Type, authored, was.Props, false); err != nil {
					return nil, err
				}
			}
			code = codeWrite{work: work, from: from}
			checkout := params
			params, snapshot, handled, err = r.prepareCodeWrite(&code, b, method, params, was, was, nil, func() error {
				current, err := r.writeBoard(method, authored)
				if err != nil || current != b {
					return board.Conflict("write target changed while resolving code source: retry")
				}
				if err := checkCodeWriteObject(b, was); err != nil {
					return err
				}
				if upsert {
					m, now, err := r.upserted(p, keyPlan{})
					if err != nil || m != method || now["id"] != authored["id"] || now["board"] != authored["board"] {
						return board.Conflict("upsert key changed while resolving code source: retry")
					}
				}
				if !strictCodeCreate(method, authored) {
					now, err := r.inCallersCheckout(method, authored, nil)
					if err != nil || !model.Equal(now["props"], checkout["props"]) {
						return board.Conflict("caller checkout changed while resolving code source: retry")
					}
				}
				return nil
			})
			if err != nil {
				return nil, err
			}
		}
	}
	if !handled {
		if params, err = r.referenced(method, params, nil); err != nil {
			return nil, err
		}
	}
	if params, err = r.anchored(method, params, nil); err != nil {
		return nil, err
	}
	if method == "object.create" {
		if params["type"] == string(model.HTML) && params["size"] == "fit" {
			b, err := r.boardOf(params)
			if err != nil {
				return nil, err
			}
			params = copyParams(params)
			params["board"] = b.ID()
		}
		if _, keyed := board.Key(asMap(params["props"])); !keyed {
			reused, err := r.reusableChanges(params)
			if err != nil {
				return nil, err
			}
			if reused != nil {
				size, err := r.fitSize("object.update", reused, nil, nil, nil)
				if err != nil {
					return nil, err
				}
				fitted, err := r.fitted("object.update", reused, size)
				if err != nil {
					return nil, err
				}
				fitted, moved, err := r.separateIf("object.update", reused, fitted, false, size)
				if err != nil {
					return nil, err
				}
				return r.sent(rid, "object.update", fitted, from, nil, func(result map[string]any) map[string]any {
					result["reused"] = true
					if moved {
						result["placement"] = "moved"
					}
					if size == nil {
						return result
					}
					return withApproximate(r.withOverlaps(reused, result, nil), size)
				})
			}
		}
	}
	size, err := r.fitSize(method, params, nil, nil, snapshot)
	if err != nil {
		return nil, err
	}
	var covered map[string]bool
	if _, framed := params["frame"]; method == "object.update" && size == nil && framed {
		if id, ok := params["id"].(string); ok {
			if b, err := r.objectBoard(params, id); err == nil {
				covered = map[string]bool{}
				for _, o := range b.Overlaps(id) {
					covered[o] = true
				}
			}
		}
	}
	if !upsert && method == "object.create" {
		if paths := questionImagePaths(params); len(paths) > 0 {
			b, err := r.boardOf(params)
			if err != nil {
				return nil, err
			}
			pinned := copyParams(params)
			pinned["board"] = b.ID()
			pinned["opening"] = b.Opening()
			return questionImagePrep{id: rid, method: method, params: pinned, from: from, root: b.Root(), paths: paths, size: size}, nil
		}
	}
	fitted, err := r.fitted(method, params, size)
	if err != nil {
		return nil, err
	}
	fitted, moved, err := r.separateIf(method, params, fitted, upsert, size)
	if err != nil {
		return nil, err
	}
	writeParams := fitted
	finish := func(result map[string]any) map[string]any {
		if moved {
			result["placement"] = "moved"
		}
		if size != nil || covered != nil {
			result = r.withOverlaps(writeParams, result, covered)
		}
		if upsert {
			result["created"] = method == "object.create"
		}
		// On the board the write went to, which an upsert's params name once it resolved them.
		r.reanchorCode(writeParams, asMap(result["object"])["id"])
		return withApproximate(result, size)
	}
	return r.sent(rid, method, fitted, from, code.sources, finish)
}

type questionImagePrep struct {
	id     any
	method string
	params map[string]any
	from   Conn
	root   string
	paths  []string
	size   *fit
}

func questionImagePaths(params map[string]any) []string {
	if params["type"] != string(model.Question) {
		return nil
	}
	var paths []string
	for _, context := range question.Read(asMap(params["props"])).Context {
		if context.Kind != "path" || context.Lines != nil || !measure.ImageContextPath(context.Value) {
			continue
		}
		paths = append(paths, context.Value)
	}
	return paths
}

func imagePathWarning(path string) string {
	return fmt.Sprintf("%q: image path refused by host. If the image is outside the board root, copy it into that folder on the host and use the copy's absolute path.", path)
}

var classifyQuestionImages = refusedImageWarnings

func refusedImageWarnings(root string, paths []string) []string {
	var warnings []string
	for _, path := range paths {
		if measure.BoardImagePathRefused(root, path) {
			warnings = append(warnings, imagePathWarning(path))
		}
	}
	return warnings
}

func appendImageWarnings(result map[string]any, warnings []string) map[string]any {
	if len(warnings) == 0 {
		return result
	}
	list, _ := result["warnings"].([]any)
	for _, warning := range warnings {
		list = append(list, warning)
	}
	result["warnings"] = list
	return result
}

func (r *Router) commitQuestionImages(prep questionImagePrep, warnings []string) (any, uint64, uint64) {
	r.reg.Mu.Lock()
	defer r.reg.Mu.Unlock()
	before := r.queuedSessions()
	fitted, err := r.fitted(prep.method, prep.params, prep.size)
	if err != nil {
		return failureReply(prep.id, err), before, r.queuedSessions()
	}
	params, moved, err := r.separateIf(prep.method, prep.params, fitted, false, prep.size)
	if err != nil {
		return failureReply(prep.id, err), before, r.queuedSessions()
	}
	result, err := r.sent(prep.id, prep.method, params, prep.from, nil, func(result map[string]any) map[string]any {
		if moved {
			result["placement"] = "moved"
		}
		if prep.size != nil {
			result = r.withOverlaps(params, result, nil)
		}
		r.reanchorCode(params, asMap(result["object"])["id"])
		return appendImageWarnings(withApproximate(result, prep.size), warnings)
	})
	after := r.queuedSessions()
	if err != nil {
		return failureReply(prep.id, err), before, after
	}
	if nf, bad := nonFinite(result); bad {
		return errorReply(prep.id, &Failure{api.CodeInvalidParams, nf.Debug()}), before, after
	}
	return okReply(prep.id, result), before, after
}

// sent runs method, an object.create or object.update with params, and finish, what the result
// is given after it (its code tile re-anchored among it), as one API write on its board
// (Board.Sending): it changes nothing should it leave an object or the board too long for
// object.get or board.get to send, or its reply to request rid too long to send.
func (r *Router) sent(rid any, method string, params map[string]any, from Conn, sources measure.CodeSources, finish func(map[string]any) map[string]any) (any, error) {
	b, err := r.writeBoard(method, params)
	if err != nil {
		return nil, err
	}
	var result map[string]any
	err = b.Sending(func() error {
		if len(sources) != 0 {
			b.WithCodeSources(sources)
		}
		res, err := r.dispatch(nil, method, params, from)
		if err != nil {
			return err
		}
		result = finish(res.(map[string]any))
		return nil
	}, func(exact bool) int {
		if exact {
			return lineLen(okReply(rid, result))
		}
		rest, n := carried(b, result)
		return lineLen(okReply(rid, rest)) + n
	})
	if err != nil {
		return nil, err
	}
	return result, nil
}

// writeBoard is the board an object.create or object.update with params p writes to, found as
// the write finds it.
func (r *Router) writeBoard(method string, p map[string]any) (*board.Board, error) {
	if method != "object.update" {
		return r.boardOf(p)
	}
	id, err := str(p, "id")
	if err != nil {
		return nil, err
	}
	return r.objectBoard(p, id)
}

// carried is a write's result without the object it carries, in place of whose `null` the
// object, as b wrote it (Board.WrittenLen), adds at most n bytes; result as it is when the
// object's length isn't known.
func carried(b *board.Board, result map[string]any) (rest map[string]any, n int) {
	object, ok := result["object"].(map[string]any)
	if !ok {
		return result, 0
	}
	id, _ := object["id"].(string)
	rev, _ := object["rev"].(float64)
	length := b.WrittenLen(id, int(rev))
	if length < 0 {
		return result, 0
	}
	rest = maps.Clone(result)
	rest["object"] = nil
	return rest, length - len("null")
}

// lineLen is the line easld sends of reply, its newline included.
func lineLen(reply any) int {
	data, err := swiftjson.Encode(reply, false, true)
	if err != nil {
		return 0
	}
	return len(data) + 1
}

// replyLine is the length of the reply line to request rid that *result is once a write has run,
// for its check (Board.Sending).
func replyLine(rid any, result *map[string]any) func(exact bool) int {
	return func(bool) int { return lineLen(okReply(rid, *result)) }
}

// replyFits refuses a reply to request rid carrying result that easld couldn't send from b, as
// it refuses any write's (Board.Sending, with a write that changes nothing): for an answer whose
// result is known before anything is done.
func replyFits(b *board.Board, rid any, result map[string]any) error {
	return b.Sending(func() error { return nil }, replyLine(rid, &result))
}

// reanchorCode is the code tile's write-back after it loads its file (CodeTile.reanchor): its
// range re-found by content and the first line it is anchored by, as bookkeeping. p are the
// params of the write, which name its board or leave it to the object.
func (r *Router) reanchorCode(p map[string]any, id any) {
	s, ok := id.(string)
	if !ok {
		return
	}
	b, err := r.objectBoard(p, s)
	if err != nil || b.Objects()[s].Type != model.Code {
		return
	}
	if rng, anchor, changed := b.CodeSource(b.Objects()[s].Props).Reanchor(b.Objects()[s].Props, b.Root()); changed {
		_ = b.Reanchor(s, rng, anchor)
	}
}

// withApproximate adds `approximate: true` to a write's result when its fit rests on the glyph
// table.
func withApproximate(result map[string]any, size *fit) map[string]any {
	if size != nil && size.approximate {
		result["approximate"] = true
	}
	return result
}

func requestedGroup(b *board.Board, p map[string]any) (string, error) {
	value, present := p["group"]
	if !present {
		return "", nil
	}
	id, ok := value.(string)
	if !ok || id == "" {
		return "", invalid("group must name a group on this board")
	}
	o, err := b.Object(id)
	if err != nil || o.Type != model.Group {
		return "", invalid("group must name a group on this board")
	}
	return id, nil
}

// writeInGroup is object.create's or object.update's write of an object, which must leave it and
// its board sendable (Board.Sending), and with group, the object's joining it.
func writeInGroup(b *board.Board, group, caller string, write func() (model.Object, error)) (model.Object, error) {
	var o model.Object
	err := b.Sending(func() error {
		if group == "" {
			var err error
			o, err = write()
			return err
		}
		return b.Atomically(func() error {
			var err error
			o, err = write()
			if err != nil {
				return err
			}
			g, err := b.Object(group)
			if err != nil {
				return err
			}
			members := strings_(g.Props["members"])
			for _, id := range members {
				if id == o.ID {
					return nil
				}
			}
			values := make([]any, 0, len(members)+1)
			for _, id := range members {
				values = append(values, id)
			}
			values = append(values, o.ID)
			_, err = b.Update(group, nil, nil, nil, map[string]any{"members": values}, caller, "")
			return err
		})
	}, nil)
	return o, err
}

func (r *Router) create(p map[string]any, from Conn, reservedID string) (any, error) {
	b, err := r.boardOf(p)
	if err != nil {
		return nil, err
	}
	edit, err := board.ParseViewerEdit(p)
	if err != nil {
		return nil, err
	}
	expiry, err := expiryOf(p)
	if err != nil {
		return nil, err
	}
	typeName, err := str(p, "type")
	if err != nil {
		return nil, err
	}
	typ, ok := model.ParseObjectType(typeName)
	if !ok {
		return nil, invalid("unknown object type")
	}
	if err := checkTerminalExpiry(typ, nil, expiry, boolParam(p, "allowTerminalExpiry")); err != nil {
		return nil, err
	}
	props, ok := p["props"].(map[string]any)
	if !ok {
		return nil, invalid("props must be an object")
	}
	if err := checkProps(p); err != nil {
		return nil, err
	}
	requireLocation := boolParam(p, "requireLocation")
	if requireLocation && typ != model.Code {
		return nil, invalid("requireLocation requires a code object")
	}
	if typ == model.Code {
		source := b.CodeSource(props)
		if requireLocation {
			span, spanErr := strictCodeSpan(props)
			if spanErr != nil {
				return nil, spanErr
			}
			_, err = source.Location(span.End)
		} else {
			err = source.CheckRange(props, b.Root())
		}
		if err != nil {
			return nil, codePreviewFailure(err)
		}
	}
	if typ == model.Video {
		if problem := measure.VideoProblem(props); problem != "" {
			return nil, invalid("%s", problem)
		}
	}
	caller := r.callerOf(p)
	group, err := requestedGroup(b, p)
	if err != nil {
		return nil, err
	}
	near := caller
	if group != "" {
		near = group
	}
	var frame *model.Frame
	if value, present := p["frame"]; present {
		m := asMap(value)
		_, hasX := m["x"].(float64)
		_, hasY := m["y"].(float64)
		w, hasW := m["w"].(float64)
		h, hasH := m["h"].(float64)
		if !hasX && !hasY && hasW && hasH {
			f := b.Place(w, h, near, nil, group == "")
			frame = &f
		} else {
			f, err := parseFrame(value, nil)
			if err != nil {
				return nil, err
			}
			frame = &f
		}
	}
	if typ == model.Note || typ == model.HTML {
		if root, ok := props["root"].(string); ok && root != "" {
			if err := b.CheckLinkRoot(root); err != nil {
				return nil, err
			}
		}
	}
	if err := b.CheckKey(props, ""); err != nil {
		return nil, err
	}
	if typ == model.Diagram {
		if problem, bad := diagramProblem(props); bad {
			return nil, invalid("%s", problem)
		}
		if diagramKindOf(props) == "graph" {
			graph, problem := graphOf(props)
			if problem != "" {
				return nil, invalid("%s", problem)
			}
			props = cloneProps(props)
			props["knowledge"] = graph
		}
	}
	if typ == model.Question {
		if props, err = b.QuestionToCreate(props, caller); err != nil {
			return nil, err
		}
	}
	if frame == nil && group != "" {
		f := b.PlaceNew(typ, props, group, false)
		frame = &f
	}
	if typ == model.Browser {
		props, err = r.withDrawing(b, props, from)
		if err != nil {
			return nil, err
		}
	}
	parent, _ := optStr(p, "parent")
	var o model.Object
	if err := b.AsViewerEdit(edit, func() error {
		var err error
		o, err = writeInGroup(b, group, caller, func() (model.Object, error) {
			return b.CreateWithID(reservedID, typ, props, frame, parent, caller, expiry...)
		})
		return err
	}); err != nil {
		return nil, err
	}
	return withWarnings(map[string]any{"object": objectJSON(b.ReportedOne(o))}, typ.UnknownPropWarnings(props)), nil
}

func (r *Router) update(p map[string]any) (any, error) {
	id, err := str(p, "id")
	if err != nil {
		return nil, err
	}
	b, err := r.objectBoard(p, id)
	if err != nil {
		return nil, err
	}
	if err := checkProps(p); err != nil {
		return nil, err
	}
	edit, err := board.ParseViewerEdit(p)
	if err != nil {
		return nil, err
	}
	expiry, err := expiryOf(p)
	if err != nil {
		return nil, err
	}
	var z *float64
	if value, present := p["z"]; present {
		n, ok := value.(float64)
		if !ok || math.IsNaN(n) || math.IsInf(n, 0) {
			return nil, invalid("z must be a finite number")
		}
		z = &n
	}
	current, err := b.Object(id)
	if err != nil {
		return nil, err
	}
	if err := checkTerminalExpiry(current.Type, current.Expires, expiry, boolParam(p, "allowTerminalExpiry")); err != nil {
		return nil, err
	}
	group, err := requestedGroup(b, p)
	if err != nil {
		return nil, err
	}
	var frame *model.Frame
	if value, present := p["frame"]; present {
		f, err := parseFrame(value, &current.Frame)
		if err != nil {
			return nil, err
		}
		frame = &f
	}
	props := asMap(p["props"])
	if current.Type == model.Video && props != nil {
		if problem := measure.VideoProblem(model.Merge(current.Props, props).(map[string]any)); problem != "" {
			return nil, invalid("%s", problem)
		}
	}
	if props != nil && current.Type == model.Browser {
		if err := validateDrawing(props["drawingMachine"]); err != nil {
			return nil, err
		}
	}
	if root, ok := props["root"].(string); ok && root != "" && (current.Type == model.Note || current.Type == model.HTML) {
		if err := b.CheckLinkRoot(root); err != nil {
			return nil, err
		}
	}
	if props != nil && current.Type == model.Diagram {
		merged := model.Merge(current.Props, props).(map[string]any)
		if problem, bad := diagramProblem(merged); bad {
			return nil, invalid("%s", problem)
		}
		if diagramKindOf(merged) == "graph" && (props["knowledge"] != nil || props["kind"] != nil) {
			graph, problem := graphOf(merged)
			if problem != "" {
				return nil, invalid("%s", problem)
			}
			props = cloneProps(props)
			props["knowledge"] = graph
			p = cloneProps(p)
			p["props"] = props
		}
	}
	var rev *int
	if n, ok := intParam(p, "rev"); ok {
		rev = &n
	}
	given, hasProps := p["props"]
	caller := r.callerOf(p)
	written, frame, err := b.QuestionUpdate(id, given, hasProps, frame, caller, time.Now())
	if err != nil {
		return nil, err
	}
	var o model.Object
	if err := b.AsViewerEdit(edit, func() error {
		var err error
		o, err = writeInGroup(b, group, caller, func() (model.Object, error) {
			if current.Type == model.Group {
				if edit != nil && frame != nil && !hasProps && z == nil && group == "" && len(expiry) == 0 &&
					frame.W == current.Frame.W && frame.H == current.Frame.H && (frame.X != current.Frame.X || frame.Y != current.Frame.Y) {
					return b.MoveGroup(current, rev, *frame, caller)
				}
				frame = nil
			}
			return b.Update(id, rev, frame, z, written, caller, "", expiry...)
		})
		return err
	}); err != nil {
		return nil, err
	}
	return withWarnings(map[string]any{"object": objectJSON(b.ReportedOne(o))}, o.Type.UnknownPropWarnings(props)), nil
}

// parseFrame is a `frame` param: all of x, y, w, h, or (onto base) any of them.
func parseFrame(value any, base *model.Frame) (model.Frame, error) {
	m, ok := value.(map[string]any)
	if !ok {
		return model.Frame{}, invalid("frame must be an object with x, y, w, h")
	}
	side := func(key string, current *float64) (float64, error) {
		if given, present := m[key]; present && given != nil {
			n, ok := given.(float64)
			if !ok {
				return 0, invalid("frame.%s must be a number", key)
			}
			return n, nil
		}
		if current == nil {
			return 0, invalid("frame needs x, y, w, and h (missing %s); w and h alone place it automatically; with size: \"fit\", x and y (and w) are enough", key)
		}
		return *current, nil
	}
	var bx, by, bw, bh *float64
	if base != nil {
		bx, by, bw, bh = &base.X, &base.Y, &base.W, &base.H
	}
	x, err := side("x", bx)
	if err != nil {
		return model.Frame{}, err
	}
	y, err := side("y", by)
	if err != nil {
		return model.Frame{}, err
	}
	w, err := side("w", bw)
	if err != nil {
		return model.Frame{}, err
	}
	h, err := side("h", bh)
	if err != nil {
		return model.Frame{}, err
	}
	return model.Frame{X: x, Y: y, W: w, H: h}, nil
}

// checkProps rejects a retired `props.scale` (ObjectZoom.retiredProblem).
func checkProps(p map[string]any) error {
	if _, ok := asMap(p["props"])["scale"]; ok {
		return invalid("props.scale is gone: a tile's content zoom is props.zoom (the frame keeps its size; 1.5 is 150%%), a text shape's font size props.textSize")
	}
	return nil
}

func checkAgentProps(typ model.ObjectType, p, base map[string]any, createOrUpsert bool) error {
	if err := checkProps(p); err != nil {
		return err
	}
	props, ok := p["props"].(map[string]any)
	if createOrUpsert {
		if !ok {
			return invalid("props must be an object")
		}
		base = nil
	}
	if problem := typ.PropWriteProblem(props, base); problem != "" {
		return invalid("%s", problem)
	}
	return nil
}

// diagramProblem is DiagramSpec.problem.
func diagramProblem(props map[string]any) (string, bool) {
	kind := "calls"
	if value, ok := props["kind"]; ok {
		given, isString := value.(string)
		if !isString || (given != "calls" && given != "graph") {
			return "diagram kind must be one of calls, graph", true
		}
		kind = given
	}
	if d, ok := props["direction"]; ok && d != "incoming" && d != "outgoing" && d != "both" {
		return "direction must be one of incoming, outgoing, both", true
	}
	if v, ok := props["depth"]; ok {
		n, isNum := board.TruncInt(v)
		if !isNum || n < 1 || n > 4 {
			return "depth must be an integer from 1 to 4", true
		}
	}
	if v, ok := props["line"]; ok {
		n, isNum := board.TruncInt(v)
		if !isNum || n < 1 {
			return "line is 1-based: an integer of at least 1", true
		}
	}
	if v, ok := props["expanded"]; ok {
		list, isList := v.([]any)
		allStrings := isList
		for _, x := range list {
			if _, s := x.(string); !s {
				allStrings = false
			}
		}
		if !allStrings {
			return "expanded is an array of node ids", true
		}
	}
	if kind == "graph" {
		if _, problem := graphOf(props); problem != "" {
			return problem, true
		}
		return "", false
	}
	symbol, _ := props["symbol"].(string)
	path, _ := props["path"].(string)
	line := 0
	if n, ok := board.TruncInt(props["line"]); ok && n >= 1 {
		line = n
	}
	if symbol == "" && path == "" {
		return "a calls diagram needs props.symbol (e.g. \"SocketServer.start\"), or props.path with a line or symbol", true
	}
	if symbol == "" && line == 0 {
		in := path
		if in == "" {
			in = "the file"
		}
		return "a calls diagram needs props.symbol or props.line to name its root function in " + in, true
	}
	return "", false
}

// withOverlaps adds `overlaps`, the objects the result's object now covers, when it covers any
// beyond before. p are the params of the write that made the result.
func (r *Router) withOverlaps(p, result map[string]any, before map[string]bool) map[string]any {
	id, ok := asMap(result["object"])["id"].(string)
	if !ok {
		return result
	}
	b, err := r.objectBoard(p, id)
	if err != nil {
		return result
	}
	covered := b.Overlaps(id)
	beyond := false
	for _, c := range covered {
		if !before[c] {
			beyond = true
		}
	}
	if !beyond {
		return result
	}
	list := make([]any, len(covered))
	for i, c := range covered {
		list[i] = c
	}
	out := map[string]any{}
	for k, v := range result {
		out[k] = v
	}
	out["overlaps"] = list
	return out
}

// --- object.get / find ---

// objectGet reads object `id` on the board heldBoard names: p's `board` alone when given (not
// another open board holding a copy at the same id), else the open board holding it.
func (r *Router) objectGet(p map[string]any) (any, error) {
	id, err := str(p, "id")
	if err != nil {
		return nil, err
	}
	b, err := r.heldBoard(p, id)
	if err != nil {
		return nil, err
	}
	o, err := b.Object(id)
	if err != nil {
		return nil, err
	}
	result := map[string]any{"object": objectJSON(b.ReportedOne(o))}
	as := "raw"
	if s, ok := optStr(p, "as"); ok {
		as = s
	}
	switch as {
	case "graph":
		result["graph"] = graph(o, b)
	case "raw":
	case "image":
		return nil, invalid("object.get no longer renders images: use view.render with target %s", id)
	default:
		return nil, invalid("unknown as: %s", as)
	}
	return result, nil
}

// get is object.get with what some tiles add: a note's `fences`, a code tile's `rangeStatus`.
// A browser's page report, a terminal's last command (app closures) and a changes tile's
// `changes` (git diff, ChangeSet) aren't there.
func (r *Router) get(p map[string]any) (any, error) {
	res, err := r.dispatch(nil, "object.get", p, nil)
	if err != nil {
		return nil, err
	}
	result := res.(map[string]any)
	id, _ := optStr(p, "id")
	// What is added describes the object read, on the board objectGet read it on.
	b, err := r.heldBoard(p, id)
	if err != nil {
		return result, nil
	}
	o := b.Objects()[id]
	switch o.Type {
	case model.Note:
		markdown, _ := o.Props["markdown"].(string)
		reading := measure.ReadingFor(context.Background(), o.Props, b.Root())
		if reading.Ref != nil {
			// Bookkeeping, as an API write (Board.Sending): one easld couldn't send is left unwritten,
			// and the read goes on.
			_ = b.Sending(func() error {
				b.RecordRefSha(id, reading.Ref.Ref, reading.Ref.SHA)
				return nil
			}, nil)
		}
		result["fences"] = mention.NoteFences(markdown, reading)
	case model.Code:
		status, ok := measure.CodeRangeStatus(o.Props, b.Root())
		if !ok {
			return result, nil
		}
		current, err := r.dispatch(nil, "object.get", p, nil)
		if err != nil {
			return nil, err
		}
		out := current.(map[string]any)
		out["rangeStatus"] = status
		return out, nil
	}
	return result, nil
}

// find is object.find: `key` → the object holding it, as `object.get` returns it; `keyPrefix` →
// every object whose key starts with it, summarized as `board.get` lists them; `type` → every
// object of that type (with `status`, whose `props.status` is that: open questions), summarized
// likewise, oldest first.
func (r *Router) find(p map[string]any) (any, error) {
	b, err := r.boardOf(p)
	if err != nil {
		return nil, err
	}
	key, hasKey := optStr(p, "key")
	prefix, hasPrefix := optStr(p, "keyPrefix")
	typeName, hasType := optStr(p, "type")
	given := 0
	for _, has := range []bool{hasKey, hasPrefix, hasType} {
		if has {
			given++
		}
	}
	if given != 1 {
		return nil, invalid("object.find takes one of key, keyPrefix, or type")
	}
	status, hasStatus := optStr(p, "status")
	if hasStatus && !hasType {
		return nil, invalid("object.find takes status only with type (e.g. type question, status open)")
	}
	if hasKey {
		o, ok, err := b.Holder(key)
		if err != nil {
			return nil, err
		}
		if !ok {
			return nil, board.NotFound("no object on board %s has key \"%s\"", b.ID(), key)
		}
		params := map[string]any{"id": o.ID, "board": b.ID()}
		if view, present := p["as"]; present {
			params["as"] = view
		}
		return r.get(params)
	}
	if hasPrefix {
		objects := []any{}
		for _, o := range b.Reported(b.ObjectsWithKeyPrefix(prefix)) {
			objects = append(objects, objectJSON(board.Summarized(o)))
		}
		return map[string]any{"objects": objects}, nil
	}
	typ, ok := model.ParseObjectType(typeName)
	if !ok {
		return nil, invalid("unknown object type")
	}
	var found []model.Object
	for _, o := range b.Objects() {
		if o.Type != typ {
			continue
		}
		if s, isString := o.Props["status"].(string); hasStatus && !(isString && s == status) {
			continue
		}
		found = append(found, o)
	}
	sort.Slice(found, func(i, j int) bool {
		if !found[i].CreatedAt.Equal(found[j].CreatedAt) {
			return found[i].CreatedAt.Before(found[j].CreatedAt)
		}
		return found[i].ID < found[j].ID
	})
	objects := []any{}
	for _, o := range b.Reported(found) {
		objects = append(objects, objectJSON(board.Summarized(o)))
	}
	return map[string]any{"objects": objects}, nil
}

// graph is object.get `as: graph` (DrawingGraph.swift): what the object encloses, what
// encloses it, what it overlaps, its arrows, and the arrows drawn inside it.
func graph(o model.Object, b *board.Board) map[string]any {
	objects := b.Objects()
	ids := make([]string, 0, len(objects))
	for id := range objects {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	var encloses, enclosedBy, overlaps []any
	inside, containers := map[string]bool{}, map[string]bool{}
	visible := !o.Hidden() && (o.Type != model.Group || (o.Frame.W > 0 && o.Frame.H > 0))
	for _, id := range ids {
		x := objects[id]
		if !visible || x.Hidden() || x.ID == o.ID || x.Type == model.Arrow || (x.Type == model.Group && (x.Frame.W <= 0 || x.Frame.H <= 0)) {
			continue
		}
		if o.Frame.Contains(x.Frame) {
			encloses = append(encloses, id)
			inside[id] = true
		}
		if x.Frame.Contains(o.Frame) {
			enclosedBy = append(enclosedBy, id)
			containers[id] = true
		}
		if x.Frame.Intersects(o.Frame) && !inside[id] && !containers[id] {
			overlaps = append(overlaps, id)
		}
	}
	var out, in, drawn []any
	region := route.RectOf(o.Frame)
	within := func(bnd route.Binding) bool {
		if !visible {
			return false
		}
		if bnd.IsPoint() {
			return region.Contains(bnd.Point)
		}
		return inside[bnd.Object]
	}
	for _, id := range ids {
		a := objects[id]
		if a.Type != model.Arrow {
			continue
		}
		relation, hasRelation := a.Props["relation"]
		if !hasRelation {
			relation = nil
		}
		from, _ := asMap(a.Props["from"])["object"].(string)
		to, _ := asMap(a.Props["to"])["object"].(string)
		if from == o.ID && to != "" {
			out = append(out, map[string]any{"arrow": a.ID, "to": to, "relation": relation})
		}
		if to == o.ID && from != "" {
			in = append(in, map[string]any{"arrow": a.ID, "from": from, "relation": relation})
		}
		if a.ID == o.ID {
			continue
		}
		if spec, ok := route.ParseArrow(a.Props); ok && within(spec.From) && within(spec.To) {
			entry := map[string]any{"arrow": a.ID, "from": spec.From.JSON(), "to": spec.To.JSON(), "relation": nil, "label": nil}
			if spec.Relation != nil {
				entry["relation"] = *spec.Relation
			}
			if spec.Label != nil {
				entry["label"] = *spec.Label
			}
			drawn = append(drawn, entry)
		}
	}
	g := map[string]any{
		"encloses": orEmptyList(encloses), "enclosedBy": orEmptyList(enclosedBy), "overlaps": orEmptyList(overlaps),
		"arrowsOut": orEmptyList(out), "arrowsIn": orEmptyList(in), "arrows": orEmptyList(drawn),
	}
	if o.Type == model.Arrow {
		if spec, ok := route.ParseArrow(o.Props); ok {
			g["from"] = spec.From.JSON()
			g["to"] = spec.To.JSON()
		}
	}
	return g
}

func orEmptyList(list []any) []any {
	if list == nil {
		return []any{}
	}
	return list
}

// --- upsert ---

// keyPlan is what the ops of a batch before an upsert do to keys.
type keyPlan struct {
	given   map[string]plannedHolder
	dropped map[string]bool
}

type plannedHolder struct {
	id  string
	typ model.ObjectType
}

func (k *keyPlan) drop(id string) {
	if k.dropped == nil {
		k.dropped = map[string]bool{}
	}
	k.dropped[id] = true
	for key, h := range k.given {
		if h.id == id {
			delete(k.given, key)
		}
	}
}

// upserted is object.upsert's params as the create or update they are now.
func (r *Router) upserted(p map[string]any, plan keyPlan) (string, map[string]any, error) {
	key, err := str(p, "key")
	if err != nil {
		return "", nil, err
	}
	if key == "" {
		return "", nil, invalid("key must not be empty")
	}
	typeName, err := str(p, "type")
	if err != nil {
		return "", nil, err
	}
	typ, ok := model.ParseObjectType(typeName)
	if !ok {
		return "", nil, invalid("unknown object type")
	}
	props, ok := p["props"].(map[string]any)
	if !ok {
		return "", nil, invalid("props must be an object")
	}
	if given, present := props["key"]; present && given != key {
		return "", nil, invalid("props.key, when given, must be key")
	}
	b, err := r.boardOf(p)
	if err != nil {
		return "", nil, err
	}
	holder, found := plan.given[key]
	if !found {
		o, ok, err := b.Holder(key)
		if err != nil {
			return "", nil, err
		}
		if ok && !plan.dropped[o.ID] {
			holder, found = plannedHolder{o.ID, o.Type}, true
		}
	}
	params := map[string]any{}
	for k, v := range p {
		if k != "key" {
			params[k] = v
		}
	}
	if !found {
		params["board"] = b.ID()
		params["props"] = model.Merge(props, map[string]any{"key": key})
		return "object.create", params, nil
	}
	if holder.typ != typ {
		return "", nil, board.Conflict("key \"%s\" is held by %s, a %s, not a %s", key, holder.id, holder.typ, typ)
	}
	delete(params, "type")
	// The update goes to the holder on this board, not another open board's object of its ID.
	params["board"] = b.ID()
	params["id"] = holder.id
	return "object.update", params, nil
}

// --- changes tiles ---

type changesSpec struct {
	root, base, head, ref string
	paths                 []string
}

func parseChangesSpec(props map[string]any) changesSpec {
	nonEmpty := func(k string) string { s, _ := props[k].(string); return s }
	s := changesSpec{root: nonEmpty("root"), head: nonEmpty("head"), ref: nonEmpty("ref"), base: nonEmpty("base")}
	if s.base == "" {
		if s.head != "" || s.ref != "" {
			s.base = "merge-base"
		} else {
			s.base = "HEAD"
		}
	}
	s.paths = []string{}
	if list, ok := props["paths"].([]any); ok {
		for _, x := range list {
			if p, ok := x.(string); ok && p != "" {
				s.paths = append(s.paths, p)
			}
		}
	}
	return s
}

// directory is ChangesSpec.directory(boardRoot:).
func (s changesSpec) directory(boardRoot string) string {
	if s.ref != "" && s.root == "" {
		own := measure.WorktreeContaining(boardRoot)
		if own == nil {
			return boardRoot
		}
		found := measure.LiveWorktree(s.ref, own)
		if found == nil || found.GitDir == own.GitDir {
			return boardRoot
		}
		return found.Toplevel
	}
	if s.root == "" {
		return boardRoot
	}
	if strings.HasPrefix(s.root, "/") {
		return store.Standardized(s.root)
	}
	return store.Standardized(filepath.Join(boardRoot, s.root))
}

// reusableChanges is the update that hands an agent back the changes tile it already made for
// the same review, nil for anything else.
func (r *Router) reusableChanges(p map[string]any) (map[string]any, error) {
	props, ok := p["props"].(map[string]any)
	if p["type"] != string(model.Changes) || !ok {
		return nil, nil
	}
	b, err := r.boardOf(p)
	if err != nil {
		return nil, err
	}
	caller := r.callerOf(p)
	if caller == "" {
		return nil, nil
	}
	spec := parseChangesSpec(props)
	root := spec.directory(b.Root())
	var existing *model.Object
	for _, o := range b.Objects() {
		if o.Type != model.Changes || o.CreatedBy.Kind != "agent" || o.CreatedBy.Tile != caller {
			continue
		}
		other := parseChangesSpec(o.Props)
		if other.base != spec.base || other.head != spec.head || other.ref != spec.ref || strings.Join(other.paths, "\x00") != strings.Join(spec.paths, "\x00") || len(other.paths) != len(spec.paths) {
			continue
		}
		if other.directory(b.Root()) != root {
			continue
		}
		if existing == nil || o.Z > existing.Z {
			c := o
			existing = &c
		}
	}
	if existing == nil {
		return nil, nil
	}
	update := map[string]any{"id": existing.ID, "board": b.ID(), "caller": caller}
	given := map[string]any{}
	for k, v := range props {
		switch k {
		case "root", "base", "head", "ref", "paths":
		default:
			given[k] = v
		}
	}
	if len(given) > 0 {
		update["props"] = given
	}
	if f, ok := p["frame"]; ok {
		update["frame"] = f
	}
	if s, ok := p["size"]; ok {
		update["size"] = s
	}
	for _, k := range []string{"viewer", "step", "expires", "group", "overlap"} {
		if v, ok := p[k]; ok {
			update[k] = v
		}
	}
	return update, nil
}

// --- paths, refs, anchors ---

// reference is "$n" → n, the index of an earlier batch op: Swift's `Int(text.dropFirst())`, an
// optional sign and decimal digits that fit an Int ("$-1" is a reference naming no op; one
// that overflows is just a string).
func reference(text string) (int, bool) {
	if !strings.HasPrefix(text, "$") {
		return 0, false
	}
	n, err := strconv.Atoi(text[1:])
	if err != nil {
		return 0, false
	}
	return n, true
}

func (r *Router) inCallersCheckout(method string, p map[string]any, pending map[int]map[string]any) (map[string]any, error) {
	if strictCodeCreate(method, p) {
		// The strict source worker resolves the caller's checkout along with the file.
		return p, nil
	}
	props, ok := p["props"].(map[string]any)
	caller := r.callerOf(p)
	if !ok || caller == "" {
		return p, nil
	}
	params := copyParams(p)
	switch method {
	case "object.create":
		typ, ok := model.ParseObjectType(stringOf(p["type"]))
		if !ok {
			return p, nil
		}
		b, err := r.boardOf(p)
		if err != nil {
			return nil, err
		}
		params["props"] = b.InCallersCheckout(props, typ, caller, nil)
	case "object.update":
		id, ok := p["id"].(string)
		if !ok {
			return p, nil
		}
		if index, isRef := reference(id); isRef {
			created, ok := pending[index]
			typ, ok2 := model.ParseObjectType(stringOf(created["type"]))
			if !ok || !ok2 {
				return p, nil
			}
			b, err := r.boardOf(created)
			if err != nil {
				return nil, err
			}
			existing := asMap(created["props"])
			if existing == nil {
				existing = map[string]any{}
			}
			params["props"] = b.InCallersCheckout(props, typ, caller, existing)
		} else {
			b, err := r.objectBoard(p, id)
			if err != nil {
				return p, nil
			}
			o := b.Objects()[id]
			params["props"] = b.InCallersCheckout(props, o.Type, caller, o.Props)
		}
	default:
		return p, nil
	}
	return params, nil
}

func stringOf(v any) string { s, _ := v.(string); return s }

func copyParams(p map[string]any) map[string]any {
	out := make(map[string]any, len(p))
	for k, v := range p {
		out[k] = v
	}
	return out
}

// referenced resolves a create's or update's `ref` on a code, note, HTML or changes tile now:
// `refSha` records the SHA, a ref that resolves to nothing fails, clearing the ref clears refSha.
func (r *Router) referenced(method string, p map[string]any, pending map[int]map[string]any) (map[string]any, error) {
	props, ok := p["props"].(map[string]any)
	if !ok {
		return p, nil
	}
	if _, present := props["ref"]; !present {
		return p, nil
	}
	var b *board.Board
	var typ model.ObjectType
	var existing map[string]any
	if method == "object.create" {
		var err error
		if b, err = r.boardOf(p); err != nil {
			return nil, err
		}
		typ, _ = model.ParseObjectType(stringOf(p["type"]))
		existing = map[string]any{}
	} else {
		id, err := str(p, "id")
		if err != nil {
			return nil, err
		}
		if index, isRef := reference(id); isRef {
			created, ok := pending[index]
			if !ok {
				return p, nil
			}
			if b, err = r.boardOf(created); err != nil {
				return nil, err
			}
			typ, _ = model.ParseObjectType(stringOf(created["type"]))
			existing = asMap(created["props"])
		} else {
			if b, err = r.objectBoard(p, id); err != nil {
				return nil, err
			}
			o, err := b.Object(id)
			if err != nil {
				return nil, err
			}
			typ, existing = o.Type, o.Props
		}
	}
	if typ != model.Code && typ != model.Note && typ != model.HTML && typ != model.Changes {
		return p, nil
	}
	fields, err := writtenRefProps(props, existing, typ, b.Root(), func(ref, known string) (*measure.RefSource, error) {
		return measure.ResolveRef(ref, known, b.Root())
	})
	if err != nil {
		return nil, err
	}
	if fields == nil {
		return p, nil
	}
	params := copyParams(p)
	params["props"] = fields
	return params, nil
}

func writtenRefProps(props, existing map[string]any, typ model.ObjectType, root string, resolve func(ref, known string) (*measure.RefSource, error)) (map[string]any, error) {
	value := props["ref"]
	fields := copyParams(props)
	ref, isString := value.(string)
	if !isString || ref == "" {
		if value != nil && !(isString && ref == "") {
			return nil, invalid("ref must be a branch or other ref name")
		}
		fields["refSha"] = nil
		return fields, nil
	}
	if existing == nil {
		existing = map[string]any{}
	}
	merged := model.Merge(existing, props).(map[string]any)
	if typ == model.Code {
		if pinned, ok := merged["pinnedCommit"].(string); ok && pinned != "" {
			return nil, nil
		}
	}
	known, _ := props["refSha"].(string)
	if existing["ref"] == ref {
		known, _ = merged["refSha"].(string)
	}
	source, err := resolve(ref, known)
	if err != nil {
		var failure *measure.RefFailure
		if errors.As(err, &failure) {
			switch failure.Kind {
			case "notRevision":
				return nil, invalid("%s", measure.DescribeRefFailure(err, ref))
			case "notRepository":
				return nil, invalid("ref needs a board in a git repository")
			}
		}
		if typ != model.Changes {
			return nil, fail(api.CodeNotFound, "%s", measure.DescribeRefFailure(err, ref))
		}
		return nil, fail(api.CodeNotFound, "%s", missingCommit(ref, existingAncestor(root)))
	}
	fields["refSha"] = source.SHA
	return fields, nil
}

func existingAncestor(dir string) string {
	current := store.Standardized(dir)
	for current != "/" && !store.IsDirectory(current) {
		current = filepath.Dir(current)
	}
	return current
}

// missingCommit is ChangeSet.missing: the `git fetch` after which ref names a commit here.
func missingCommit(ref, toplevel string) string {
	var remotes []string
	if out, err := measure.RunGit([]string{"remote"}, toplevel, nil, 0, 0); err == nil {
		for _, line := range strings.Split(string(out), "\n") {
			if line != "" {
				remotes = append(remotes, line)
			}
		}
	}
	return "no commit " + ref + " here; fetch it: " + fetchCommand(ref, remotes)
}

func fetchCommand(ref string, remotes []string) string {
	remote := "origin"
	if !contains(remotes, "origin") && len(remotes) > 0 {
		remote = remotes[0]
	}
	if strings.HasPrefix(ref, "pull/") || strings.HasPrefix(ref, "refs/pull/") {
		name := strings.TrimPrefix(ref, "refs/")
		return "git fetch " + remote + " " + name + ":refs/" + name
	}
	if strings.HasPrefix(ref, "refs/heads/") {
		branch := strings.TrimPrefix(ref, "refs/heads/")
		return "git fetch " + remote + " " + branch + ":refs/heads/" + branch
	}
	tracking := strings.TrimPrefix(ref, "refs/remotes/")
	if slash := strings.Index(tracking, "/"); slash >= 0 && contains(remotes, tracking[:slash]) {
		return "git fetch " + tracking[:slash] + " " + tracking[slash+1:]
	}
	if n := len([]rune(ref)); n >= 7 && n <= 40 && strings.IndexFunc(ref, func(c rune) bool { return !unicode.Is(unicode.ASCII_Hex_Digit, c) }) < 0 {
		return "git fetch " + remote + " " + ref
	}
	return "git fetch " + remote + " " + ref + ":refs/heads/" + ref
}

func contains(list []string, s string) bool {
	for _, x := range list {
		if x == s {
			return true
		}
	}
	return false
}

// anchored is params with a note's markdown anchored the way its tile writes it back
// (NoteMarkdown.anchoringRanges(_:reading:within:captured:)), so the result's rev is the one the next update needs.
func (r *Router) anchored(method string, p map[string]any, pending map[int]map[string]any) (map[string]any, error) {
	props, ok := p["props"].(map[string]any)
	if !ok {
		return p, nil
	}
	markdown, ok := props["markdown"].(string)
	if !ok {
		return p, nil
	}
	var b *board.Board
	var merged map[string]any
	if method == "object.create" {
		if p["type"] != string(model.Note) {
			return p, nil
		}
		var err error
		if b, err = r.boardOf(p); err != nil {
			return nil, err
		}
		merged = props
	} else {
		id, err := str(p, "id")
		if err != nil {
			return nil, err
		}
		if index, isRef := reference(id); isRef {
			created, ok := pending[index]
			if !ok || created["type"] != string(model.Note) {
				return p, nil
			}
			if b, err = r.boardOf(created); err != nil {
				return nil, err
			}
			base := asMap(created["props"])
			if base == nil {
				base = map[string]any{}
			}
			merged = model.Merge(base, props).(map[string]any)
		} else {
			found, err := r.objectBoard(p, id)
			if err != nil {
				return p, nil
			}
			note := found.Objects()[id]
			if note.Type != model.Note {
				return p, nil
			}
			b = found
			merged = model.Merge(note.Props, props).(map[string]any)
		}
	}
	reading := measure.ReadingFor(context.Background(), merged, b.Root())
	text := mention.AnchoringRanges(markdown, reading)
	if text == markdown {
		return p, nil
	}
	params := copyParams(p)
	fields := copyParams(props)
	fields["markdown"] = text
	params["props"] = fields
	return params, nil
}

// pathRoot is the directory a create's or update's paths resolve against: a note's or HTML
// tile's link root, else the board root.
func pathRoot(b *board.Board, typ model.ObjectType, props map[string]any) string {
	if typ == model.Note || typ == model.HTML {
		return b.LinkRoot(props)
	}
	return b.Root()
}

// fit is a measured frame size; approximate when the glyph table measured its text.
type fit struct {
	board.Size
	approximate bool
}

// newFit is a measured size as a fit. One past the float range (a width laid out at a small
// zoom overflows) is no size a board file holds, so it is refused before anything is placed or
// written.
func newFit(w, h float64, approximate bool) (*fit, error) {
	for _, v := range [...]float64{w, h} {
		if math.IsNaN(v) || math.IsInf(v, 0) {
			return nil, invalid("a fit of %v by %v is past what a board file holds: give a smaller width", w, h)
		}
	}
	return &fit{board.Size{W: w, H: h}, approximate}, nil
}

// fitSize is the measured size an object.create/update with `size: "fit"` gets, or a note or
// image created without a frame height; nil otherwise. guard is the batch plan's inputs; a
// single write guards only this fit (board identity, and the object's rev when one was read).
func (r *Router) fitSize(method string, p map[string]any, state *batchState, guard *fitGuard, source *measure.CodeSnapshot) (*fit, error) {
	frame := asMap(p["frame"])
	_, hasH := frame["h"]
	fitsNote := method == "object.create" && (p["type"] == string(model.Note) || p["type"] == string(model.Image)) && !hasH
	size, present := p["size"]
	if !present {
		if !fitsNote {
			return nil, nil
		}
		size = "fit"
	}
	if size != "fit" {
		return nil, invalid("size must be \"fit\"")
	}
	var width *float64
	if w, ok := frame["w"].(float64); ok {
		width = &w
	}
	caller := stringOf(p["caller"])
	if method == "object.create" {
		typeName, err := str(p, "type")
		if err != nil {
			return nil, err
		}
		typ, ok := model.ParseObjectType(typeName)
		if !ok {
			return nil, invalid("unknown object type")
		}
		props := asMap(p["props"])
		if props == nil {
			props = map[string]any{}
		}
		b, err := r.boardOf(p)
		if err != nil {
			return nil, err
		}
		g := guard
		if typ == model.HTML && g == nil {
			g = newFitGuard(b)
		} else if g != nil {
			g.keep(b)
		}
		w, h, approximate, err := r.measuredSize(typ, props, width, b, caller, g, source)
		if err != nil {
			return nil, err
		}
		return newFit(w, h, approximate)
	}
	id, err := str(p, "id")
	if err != nil {
		return nil, err
	}
	if _, isRef := reference(id); state == nil && isRef {
		return nil, invalid("%s must name an earlier create op", id)
	}
	var typ model.ObjectType
	var props map[string]any
	var baseWidth *float64
	var b *board.Board
	if state != nil {
		o, err := state.object(id)
		if err != nil {
			return nil, err
		}
		b, typ, props = state.live, o.Type, o.Props
		w := o.Frame.W
		baseWidth = &w
	} else {
		b, err = r.objectBoard(p, id)
		if err != nil {
			return nil, err
		}
		o, err := b.Object(id)
		if err != nil {
			return nil, err
		}
		typ, props = o.Type, o.Props
		w := o.Frame.W
		baseWidth = &w
	}
	if patch, ok := p["props"].(map[string]any); ok {
		props = model.MergeProps(typ, props, patch)
	}
	if width == nil && typ != model.Code && typ != model.Image && typ != model.Video {
		width = baseWidth
	}
	g := guard
	if typ == model.HTML && g == nil {
		g = newFitGuard(b)
	}
	g.note(b, id)
	w, h, approximate, err := r.measuredSize(typ, props, width, b, caller, g, source)
	if err != nil {
		return nil, err
	}
	return newFit(w, h, approximate)
}

// fitted resolves `size: "fit"` into a whole frame: the measured size at the given (or
// placed) origin; an update without an origin re-fits clear of what it didn't cover.
func (r *Router) fitted(method string, p map[string]any, size *fit) (map[string]any, error) {
	if size == nil {
		return p, nil
	}
	params := copyParams(p)
	delete(params, "size")
	frame := asMap(p["frame"])
	fx, hasX := frame["x"].(float64)
	fy, hasY := frame["y"].(float64)
	var x, y float64
	if method == "object.update" {
		id, err := str(p, "id")
		if err != nil {
			return nil, err
		}
		b, err := r.objectBoard(p, id)
		if err != nil {
			return nil, err
		}
		if !hasX && !hasY {
			f, err := b.RefitFrame(id, size.W, size.H)
			if err != nil {
				return nil, err
			}
			params["frame"] = f.JSON()
			return params, nil
		}
		current, err := b.Object(id)
		if err != nil {
			return nil, err
		}
		x, y = current.Frame.X, current.Frame.Y
		if hasX {
			x = fx
		}
		if hasY {
			y = fy
		}
	} else if hasX && hasY {
		x, y = fx, fy
	} else {
		b, err := r.boardOf(p)
		if err != nil {
			return nil, err
		}
		near := r.callerOf(p)
		group, err := requestedGroup(b, p)
		if err != nil {
			return nil, err
		}
		if group != "" {
			near = group
		}
		placed := b.Place(size.W, size.H, near, nil, group == "")
		x, y = placed.X, placed.Y
	}
	params["frame"] = model.Frame{X: x, Y: y, W: size.W, H: size.H}.JSON()
	return params, nil
}
