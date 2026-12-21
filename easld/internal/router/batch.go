package router

import (
	"errors"
	"math"
	"sort"
	"strings"
	"time"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
)

var batchMethods = []string{"layout.grid", "layout.place", "layout.stack", "layout.translate", "object.create", "object.delete", "object.update", "object.upsert"}

type upsertPlan struct {
	key, holder string
}

// batchInput is the unpublished measurement input after the planned prefix.
// Layout changes origins, not HTML widths; placement stays in the commit pass.
type batchInput struct {
	object  model.Object
	deleted bool
}

type batchState struct {
	live   *board.Board
	inputs map[string]batchInput
}

func (s *batchState) object(id string) (model.Object, error) {
	if input, found := s.inputs[id]; found {
		if input.deleted {
			return model.Object{}, board.NotFound("object %s", id)
		}
		return input.object, nil
	}
	if _, isRef := reference(id); isRef {
		return model.Object{}, invalid("%s must name an earlier create or upsert op", id)
	}
	o, err := s.live.Object(id)
	if err != nil {
		return o, err
	}
	s.inputs[id] = batchInput{object: o}
	return o, nil
}

func (s *batchState) advance(method string, p map[string]any, size *fit, index int) error {
	var id string
	var o model.Object
	switch method {
	case "object.create":
		id = "$" + itoa(index)
		typ, ok := model.ParseObjectType(stringOf(p["type"]))
		if !ok {
			return invalid("unknown object type")
		}
		w, h := board.DefaultSize(typ)
		o = model.Object{ID: id, Type: typ, Props: asMap(p["props"]), Frame: model.Frame{W: w, H: h}}
	case "object.update", "object.delete":
		var err error
		id, err = str(p, "id")
		if err != nil {
			return err
		}
		o, err = s.object(id)
		if err != nil {
			return err
		}
		if method == "object.delete" {
			s.inputs[id] = batchInput{deleted: true}
			return nil
		}
		if props, present := p["props"]; present {
			o.Props = model.MergeProps(o.Type, o.Props, asMap(props))
		}
	default:
		return nil
	}
	if size != nil {
		o.Frame.W, o.Frame.H = size.W, size.H
	} else if value, present := p["frame"]; present {
		frame := asMap(value)
		_, hasX := frame["x"].(float64)
		_, hasY := frame["y"].(float64)
		w, hasW := frame["w"].(float64)
		h, hasH := frame["h"].(float64)
		if method == "object.create" && !hasX && !hasY && hasW && hasH {
			o.Frame.W, o.Frame.H = w, h
		} else {
			var base *model.Frame
			if method == "object.update" {
				base = &o.Frame
			}
			f, err := parseFrame(value, base)
			if err != nil {
				return err
			}
			if o.Type != model.Group {
				o.Frame = f
			}
		}
	}
	s.inputs[id] = batchInput{object: o}
	return nil
}

type batchEdit struct {
	viewer   *board.ViewerEdit
	revision float64
}

func parseBatchEdit(p map[string]any) (batchEdit, error) {
	_, opening := p["opening"]
	_, viewer := p["viewer"]
	_, step := p["step"]
	_, revision := p["rev"]
	if !opening && !viewer && !step && !revision {
		return batchEdit{}, nil
	}
	if _, named := p["board"].(string); !named || !opening || !viewer || !step || !revision {
		return batchEdit{}, invalid("a scoped batch needs board, opening, viewer, step, and rev")
	}
	edit, err := board.ParseViewerEdit(p)
	if err != nil {
		return batchEdit{}, err
	}
	rev, ok := num(p, "rev")
	if !ok || rev < 0 || rev != math.Trunc(rev) || math.IsInf(rev, 1) {
		return batchEdit{}, invalid("rev must be a non-negative integer")
	}
	return batchEdit{viewer: edit, revision: rev}, nil
}

func (e batchEdit) checkRevision(b *board.Board) error {
	if rev := b.Revision(); float64(rev) != e.revision {
		return board.Conflict("board %s has revision %d, not %g: read it again", b.ID(), rev, e.revision)
	}
	return nil
}

// batch is object.batch: every op applies or none does, as one board revision, and as one API
// write (Board.Sending) replying to request rid: refused, with nothing changed, should it leave
// an object or the board too long for object.get or board.get to send, or its reply too long to
// send. Fits measure sequential planned state; `$n` names the object returned by op n.
func (r *Router) batch(rid any, p map[string]any, from Conn, work *requestWork) (any, error) {
	ops, ok := p["ops"].([]any)
	if !ok || len(ops) == 0 {
		return nil, invalid("ops must be a non-empty array")
	}
	edit, err := parseBatchEdit(p)
	if err != nil {
		return nil, err
	}
	scoped := edit.viewer != nil
	var objectRefs bool
	if value, given := p["objectRefs"]; given {
		var ok bool
		if objectRefs, ok = value.(bool); !ok {
			return nil, invalid("objectRefs must be a boolean")
		}
		if !scoped {
			return nil, invalid("objectRefs requires a scoped batch")
		}
	}
	b, err := r.boardOf(p)
	if err != nil {
		return nil, err
	}
	if scoped {
		if err := edit.checkRevision(b); err != nil {
			return nil, err
		}
	}
	// The params that name the batch's board, for an object an op wrote.
	scope := map[string]any{"board": b.ID()}
	now := time.Now()
	// Every op names the batch's board, so that what it names is that board's object, and not
	// another open board's of the same ID.
	prepared := func(raw any) map[string]any {
		params := copyParams(asMap(raw))
		params["board"] = b.ID()
		if _, has := params["caller"]; !has {
			if c, ok := p["caller"]; ok {
				params["caller"] = c
			}
		}
		return params
	}
	code := codeWrite{work: work, from: from}
	root, opening, revision := b.Root(), b.Opening(), b.Revision()
	var codeInputs map[string]model.Object
	var readObjects map[string]model.Object
	var reservedIDs map[int]string
	checkCodePlan := func() error {
		current, ok := r.reg.Board(b.ID())
		if !ok || current != b || b.Opening() != opening || b.Root() != root || b.Revision() != revision {
			return board.Conflict("board %s changed while preparing code sources for the batch: retry", b.ID())
		}
		for _, o := range readObjects {
			if err := checkCodeWriteObject(b, o); err != nil {
				return err
			}
		}
		_, err := r.availableBoard(b)
		return err
	}
	pending := map[int]map[string]any{}
	var held *fitGuard
	var sizes []*fit
	plan := keyPlan{given: map[string]plannedHolder{}}
	propsPlan := batchPropPlan{ids: map[int]string{}, objects: map[string]model.Object{}}
	upserts := map[int]upsertPlan{}
	updating := map[int]string{}
	createOnly, hasNonGroup := scoped, false
	codeProps := func(props map[string]any) map[string]any {
		if objectRefs {
			return props
		}
		var out map[string]any
		for _, key := range []string{"path", "root", "ref", "refSha", "pinnedCommit"} {
			n, isRef := reference(stringOf(props[key]))
			if !isRef || pending[n] == nil {
				continue
			}
			if reservedIDs == nil {
				reservedIDs = map[int]string{}
			}
			if reservedIDs[n] == "" {
				reservedIDs[n] = model.NewID("obj")
			}
			if out == nil {
				out = copyParams(props)
			}
			out[key] = reservedIDs[n]
		}
		if out == nil {
			return props
		}
		return out
	}
	names := make([]string, len(ops))
	var state *batchState
	for i, op := range ops {
		names[i], _ = asMap(op)["method"].(string)
		if objectRefs && names[i] != "object.create" {
			return nil, labelled(invalid("objectRefs requires only object.create ops"), i, names[i])
		}
		createOnly = createOnly && names[i] == "object.create"
		params := asMap(asMap(op)["params"])
		hasNonGroup = hasNonGroup || params["type"] != string(model.Group)
		_, sized := params["size"]
		_, hasH := asMap(params["frame"])["h"]
		creates := names[i] == "object.create" || names[i] == "object.upsert"
		defaultFit := creates && (params["type"] == string(model.Note) || params["type"] == string(model.Image)) && !hasH
		if state == nil && (sized || defaultFit) {
			state = &batchState{live: b, inputs: map[string]batchInput{}}
			held = newFitGuard(b)
		}
	}
	// Without an opt-in, group-only batches keep their general $n substitution.
	objectRefs = createOnly && (objectRefs || hasNonGroup)
	resolvedOps := make([]map[string]any, len(ops))
	hasPlacement := false
	for index, op := range ops {
		method := names[index]
		if !contains(batchMethods, method) {
			return nil, invalid("op %d: method must be one of %s", index, strings.Join(batchMethods, ", "))
		}
		var params map[string]any
		if createOnly {
			if asMap(asMap(op)["params"])["type"] == string(model.Terminal) {
				return nil, labelled(invalid("a scoped batch cannot create terminals"), index, method)
			}
		} else if scoped {
			switch method {
			case "layout.translate", "object.delete":
			case "object.create":
				if asMap(asMap(op)["params"])["type"] != string(model.Group) {
					return nil, labelled(invalid("a scoped batch can only create groups"), index, method)
				}
			default:
				return nil, labelled(invalid("a scoped batch only accepts layout.translate, object.delete, and object.create of groups"), index, method)
			}
		}
		err := func() error {
			opParams, present := asMap(op)["params"]
			if !present || opParams == nil {
				opParams = map[string]any{}
			}
			if err := checkParams(method, opParams); err != nil {
				return err
			}
			for _, k := range []string{"viewer", "step"} {
				if _, given := asMap(opParams)[k]; given {
					return invalid("viewer and step mark a remote window's own edit; they aren't allowed inside object.batch")
				}
			}
			replaced := opParams
			if !objectRefs {
				replaced, _ = replacingReferences(opParams, func(n int, _ string) (any, bool, error) {
					if id, ok := updating[n]; ok {
						return id, true, nil
					}
					return nil, false, nil
				})
			}
			raw := prepared(replaced)
			if objectRefs {
				if err := scopedCreateReferences(raw, index, len(ops), &reservedIDs); err != nil {
					return err
				}
			}
			raw, err := normalizedExpiry(raw, now)
			if err != nil {
				return err
			}
			if method == "object.upsert" {
				key, err := str(raw, "key")
				if err != nil {
					return err
				}
				m, resolved, err := r.upserted(raw, plan)
				if err != nil {
					return err
				}
				method, raw = m, resolved
				holder, ok := raw["id"].(string)
				if !ok {
					holder = "$" + itoa(index)
				}
				upserts[index] = upsertPlan{key, holder}
				if method == "object.update" {
					updating[index] = holder
				}
			}
			if !scoped {
				if err := propsPlan.check(b, index, method, raw, names[index] == "object.upsert"); err != nil {
					return err
				}
			}
			var prior, original model.Object
			if method == "object.update" {
				id := stringOf(raw["id"])
				if n, isRef := reference(id); isRef {
					id = "$" + itoa(n)
				}
				original = b.Objects()[id]
				prior = original
				if planned, ok := codeInputs[id]; ok {
					prior = planned
				}
				if original.Type == model.Code {
					if readObjects == nil {
						readObjects = map[string]model.Object{}
					}
					if _, noted := readObjects[id]; !noted {
						readObjects[id] = original
					}
				}
			}
			var x map[string]any
			if prior.Type == model.Code {
				x = raw
				if props := asMap(raw["props"]); props != nil && r.callerOf(raw) != "" {
					x = copyParams(raw)
					x["props"] = b.InCallersCheckout(props, model.Code, r.callerOf(raw), prior.Props)
				}
			} else if x, err = r.inCallersCheckout(method, raw, pending); err != nil {
				return err
			}
			x, snapshot, handled, err := r.prepareCodeWrite(&code, b, method, x, prior, original, codeProps, checkCodePlan)
			if err != nil {
				return err
			}
			if !handled {
				if x, err = r.referenced(method, x, pending); err != nil {
					return err
				}
			}
			if x, err = r.anchored(method, x, pending); err != nil {
				return err
			}
			if (method == "object.create" && x["type"] == string(model.Code)) || prior.Type == model.Code {
				if codeInputs == nil {
					codeInputs = map[string]model.Object{}
				}
				id := stringOf(x["id"])
				props := codeProps(asMap(x["props"]))
				if method == "object.create" {
					id = "$" + itoa(index)
				} else {
					if n, isRef := reference(id); isRef {
						id = "$" + itoa(n)
					}
					if props != nil {
						props = model.MergeProps(model.Code, prior.Props, props)
					} else {
						props = prior.Props
					}
				}
				codeInputs[id] = model.Object{ID: id, Type: model.Code, Props: props}
			}
			params = x
			if _, err := overlapAllow(params); err != nil {
				return err
			}
			resolvedOps[index] = map[string]any{"method": method, "params": params}
			if method == "object.update" {
				if id, ok := params["id"].(string); ok {
					held.note(b, id)
				}
			}
			size, err := r.fitSize(method, params, state, held, snapshot)
			if err != nil {
				return err
			}
			sizes = append(sizes, size)
			if state != nil {
				if err := state.advance(method, params, size, index); err != nil {
					return err
				}
			}
			return nil
		}()
		if err != nil {
			return nil, labelled(err, index, names[index])
		}
		method = resolvedOps[index]["method"].(string)
		// Later $n resolution substitutes object IDs, not frame coordinates.
		hasPlacement = hasPlacement || recordsPlacement(method, params)
		switch method {
		case "object.create":
			pending[index] = params
			if key, ok := board.Key(asMap(params["props"])); ok {
				if typ, ok := model.ParseObjectType(stringOf(params["type"])); ok {
					plan.given[key] = plannedHolder{"$" + itoa(index), typ}
				}
			}
		case "object.update":
			id, ok := params["id"].(string)
			if state != nil {
				if n, isRef := reference(id); isRef {
					if created, exists := pending[n]; exists {
						o := state.inputs[id].object
						updated := copyParams(created)
						updated["props"] = o.Props
						pending[n] = updated
					}
				}
			}
			value, has := asMap(params["props"])["key"]
			if !ok || !has {
				break
			}
			var typ model.ObjectType
			found := false
			if n, isRef := reference(id); isRef {
				if created, ok := pending[n]; ok {
					typ, found = model.ParseObjectType(stringOf(created["type"]))
				}
			} else if o, ok := b.Objects()[id]; ok {
				typ, found = o.Type, true
			}
			plan.drop(id)
			if key, ok := value.(string); ok && key != "" && found {
				plan.given[key] = plannedHolder{id, typ}
			}
		case "object.delete":
			if id, ok := params["id"].(string); ok {
				plan.drop(id)
			}
		}
	}
	if code.prepared {
		if err := checkCodePlan(); err != nil {
			return nil, err
		}
	}
	var pre overlapsBefore
	send := b.Sending
	if !scoped {
		if err := checkBatchTerminalExpiry(b, resolvedOps, names); err != nil {
			return nil, err
		}
		if hasPlacement {
			pre = overlapsBeforeBatch(b.Objects())
		}
	} else {
		send = b.SendingOrRollback
	}
	var results []map[string]any
	var reply map[string]any
	err = send(func() error {
		if len(code.sources) != 0 {
			b.WithCodeSources(code.sources)
		}
		if scoped {
			// A fit can release the registry lock. Check the opening and revision at commit.
			if current, ok := r.reg.Board(stringOf(p["board"])); !ok || current != b {
				return board.Conflict("board %s closed or reopened while the batch was prepared: read it again", b.ID())
			}
			if err := edit.checkRevision(b); err != nil {
				return err
			}
		}
		if err := b.AsViewerEdit(edit.viewer, func() error {
			var err error
			results, err = r.batchOps(b, resolvedOps, upserts, names, sizes, pre, prepared, from, scoped, objectRefs, reservedIDs)
			return err
		}); err != nil {
			return err
		}
		reply = r.batchReply(b, scope, results, sizes)
		return nil
	}, func(exact bool) int {
		if exact {
			return lineLen(okReply(rid, reply))
		}
		list := make([]any, len(results))
		n := 0
		for i, res := range results {
			rest, more := carried(b, res)
			list[i], n = rest, n+more
		}
		return lineLen(okReply(rid, map[string]any{"results": list, "revision": reply["revision"]})) + n
	})
	if err != nil {
		return nil, err
	}
	return reply, nil
}

// batchOps applies a batch's resolved ops to b as one step (Board.Atomically): each op's result.
func (r *Router) batchOps(b *board.Board, resolvedOps []map[string]any, upserts map[int]upsertPlan, names []string, sizes []*fit, pre overlapsBefore, prepared func(any) map[string]any, from Conn, scoped, objectRefs bool, reservedIDs map[int]string) ([]map[string]any, error) {
	var results []map[string]any
	err := b.Atomically(func() error {
		var last map[string]geomOp
		if !scoped {
			last = map[string]geomOp{}
		}
		for index, op := range resolvedOps {
			method := op["method"].(string)
			err := func() error {
				params := asMap(op["params"])
				if !objectRefs {
					resolved, err := r.resolve(params, results, index)
					if err != nil {
						return err
					}
					params = prepared(resolved)
				}
				if u, ok := upserts[index]; ok {
					planned := ""
					if u.holder != "$"+itoa(index) {
						v, err := r.resolve(u.holder, results, index)
						if err != nil {
							return err
						}
						planned, _ = v.(string)
					}
					holder := ""
					o, found, err := b.Holder(u.key)
					if err != nil {
						return err
					}
					if found {
						holder = o.ID
					}
					if holder != planned {
						now, then := holder, planned
						if now == "" {
							now = "nothing"
						}
						if then == "" {
							then = "nothing"
						}
						return board.Conflict("key \"%s\" is held by %s now, not %s as when the batch was planned; send it again", u.key, now, then)
					}
				}
				var named []string
				for _, k := range []string{"id", "near"} {
					if s, ok := params[k].(string); ok {
						named = append(named, s)
					}
				}
				named = append(named, strings_(params["ids"])...)
				if cells, ok := params["cells"].([]any); ok {
					for _, c := range cells {
						if s, ok := asMap(c)["id"].(string); ok {
							named = append(named, s)
						}
					}
				}
				for _, id := range named {
					if _, ok := b.Objects()[id]; !ok {
						return board.NotFound("object %s on board %s", id, b.ID())
					}
				}
				if scoped && method == "object.delete" && b.Objects()[stringOf(params["id"])].Type == model.Terminal {
					return invalid("a scoped batch cannot delete terminals")
				}
				fitted, err := r.fitted(method, params, sizes[index])
				if err != nil {
					return err
				}
				var res any
				if id := reservedIDs[index]; id != "" {
					res, err = r.create(fitted, from, id)
				} else {
					res, err = r.dispatch(nil, method, fitted, from)
				}
				if err != nil {
					return err
				}
				result := res.(map[string]any)
				if _, ok := upserts[index]; ok {
					result["created"] = method == "object.create"
				}
				results = append(results, result)
				if scoped {
					return nil
				}
				if frames, ok := result["frames"].(map[string]any); ok {
					for id := range frames {
						last[id] = geomOp{index: index, hold: true}
						if b.Objects()[id].Type == model.Group {
							for _, member := range route.LeafMembers(id, b.Objects()) {
								last[member] = geomOp{index: index, hold: true}
							}
						}
					}
				}
				if recordsPlacement(method, params) {
					if id, ok := asMap(result["object"])["id"].(string); ok {
						allow, _ := overlapAllow(params)
						last[id] = geomOp{index: index, allow: allow, caller: r.callerOf(params), group: stringOf(params["group"])}
					}
				}
				return nil
			}()
			if err != nil {
				return labelled(err, index, names[index])
			}
		}
		if scoped {
			return nil
		}
		return r.settleOverlaps(b, results, last, pre)
	})
	return results, err
}

// batchReply is a batch's reply once its ops are applied: each op's result, an object's overlaps
// and its fit's approximation added, an arrow's frame as it routes; and then each code tile it
// wrote re-anchored.
func (r *Router) batchReply(b *board.Board, scope map[string]any, results []map[string]any, sizes []*fit) map[string]any {
	for i := range results {
		if sizes[i] != nil {
			results[i] = withApproximate(r.withOverlaps(scope, results[i], nil), sizes[i])
		}
	}
	var arrows []model.Object
	for _, res := range results {
		obj := asMap(res["object"])
		if obj["type"] != string(model.Arrow) {
			continue
		}
		if id, ok := obj["id"].(string); ok {
			if o, ok := b.Objects()[id]; ok {
				arrows = append(arrows, o)
			}
		}
	}
	if len(arrows) > 0 {
		frames := map[string]model.Frame{}
		for _, o := range b.Reported(arrows) {
			if _, seen := frames[o.ID]; !seen {
				frames[o.ID] = o.Frame
			}
		}
		for i, res := range results {
			obj := asMap(res["object"])
			id, _ := obj["id"].(string)
			f, ok := frames[id]
			if obj == nil || !ok {
				continue
			}
			updated := copyParams(obj)
			updated["frame"] = f.JSON()
			out := copyParams(res)
			out["object"] = updated
			results[i] = out
		}
	}
	list := make([]any, len(results))
	for i, res := range results {
		list[i] = res
	}
	revision := float64(b.Revision())
	for _, res := range results {
		r.reanchorCode(scope, asMap(res["object"])["id"])
	}
	return map[string]any{"results": list, "revision": revision}
}

// A validated prefix needs only the object's kind and the prop map containing
// its current required content. Other fields do not affect prop validation.
// Missing targets and other non-prop errors are handled by the usual batch
// execution and rollback paths.
type batchPropPlan struct {
	ids     map[int]string
	objects map[string]model.Object
}

func (s *batchPropPlan) check(b *board.Board, index int, method string, p map[string]any, upsert bool) error {
	var id string
	var obj model.Object
	switch method {
	case "object.create":
		var ok bool
		obj.Type, ok = model.ParseObjectType(stringOf(p["type"]))
		if !ok {
			return nil
		}
		id = "$" + itoa(index)
	case "object.update", "object.delete":
		id = stringOf(p["id"])
		if n, isRef := reference(id); isRef {
			target, ok := s.ids[n]
			if !ok {
				return nil
			}
			id = target
		}
		var planned bool
		if obj, planned = s.objects[id]; !planned {
			obj = b.Objects()[id]
		}
		if obj.Type == "" {
			return nil
		}
		if method == "object.delete" {
			s.objects[id] = model.Object{}
			return nil
		}
	default:
		return nil
	}

	if err := checkAgentProps(obj.Type, p, obj.Props, upsert || method == "object.create"); err != nil {
		return err
	}
	if patch := asMap(p["props"]); patch != nil {
		if _, given := patch[obj.Type.RequiredWriteContent()]; given {
			obj.Props = patch
		}
	}
	s.ids[index], s.objects[id] = id, obj
	return nil
}

func checkBatchTerminalExpiry(b *board.Board, ops []map[string]any, names []string) error {
	type terminalState struct {
		exists bool
		expiry *time.Time
	}
	targets := map[int]string{}
	terminals := map[string]terminalState{}
	for index, op := range ops {
		p := asMap(op["params"])
		var id string
		var current terminalState
		switch op["method"] {
		case "object.create":
			if p["type"] != string(model.Terminal) {
				continue
			}
			id = "$" + itoa(index)
			current.exists = true
			targets[index] = id
		case "object.update", "object.delete":
			id = stringOf(p["id"])
			if ref, ok := reference(id); ok {
				id = targets[ref]
			}
			var planned bool
			if current, planned = terminals[id]; !planned {
				o := b.Objects()[id]
				current = terminalState{o.Type == model.Terminal, o.Expires}
			}
			if !current.exists {
				continue
			}
			if op["method"] == "object.delete" {
				terminals[id] = terminalState{}
				continue
			}
			targets[index] = id
			if _, ok := p["expires"]; !ok {
				continue
			}
		default:
			continue
		}
		expiry, err := expiryOf(p)
		if err == nil {
			err = checkTerminalExpiry(model.Terminal, current.expiry, expiry, boolParam(p, "allowTerminalExpiry"))
		}
		if err != nil {
			return labelled(err, index, names[index])
		}
		if len(expiry) > 0 {
			current.expiry = expiry[0].At
		}
		terminals[id] = current
	}
	return nil
}

// labelled names the op a failure came from, with the code it would have had on its own; a
// client's failure (bounded) is cut to the line all the same, label and all.
func labelled(err error, index int, method string) error {
	f := asFailure(err)
	op := &Failure{f.Code, "op " + itoa(index) + " (" + method + "): " + f.Message}
	var relayed *bounded
	if errors.As(err, &relayed) {
		return &bounded{op, relayed.line}
	}
	return op
}

// Typed references leave strings such as a note reading "$0" alone.
// Group membership needs objects already created to fit the group.
func scopedCreateReferences(params map[string]any, index, count int, ids *map[int]string) error {
	resolve := func(value any, limit int) (any, error) {
		n, isRef := reference(stringOf(value))
		if !isRef {
			return value, nil
		}
		if n < 0 || n >= limit {
			return nil, invalid("%s does not name an eligible create in this batch", value)
		}
		if *ids == nil {
			*ids = map[int]string{}
		}
		if (*ids)[n] == "" {
			(*ids)[n] = model.NewID("obj")
		}
		return (*ids)[n], nil
	}
	var err error
	for _, key := range []string{"parent", "group"} {
		if value, given := params[key]; given {
			limit := count
			if key == "group" {
				limit = index
			}
			params[key], err = resolve(value, limit)
			if err != nil {
				return err
			}
		}
	}
	props := asMap(params["props"])
	if props == nil {
		return nil
	}
	switch params["type"] {
	case string(model.Group):
		if members, ok := props["members"].([]any); ok {
			members = append([]any(nil), members...)
			for i, member := range members {
				members[i], err = resolve(member, index)
				if err != nil {
					return err
				}
			}
			props = copyParams(props)
			props["members"] = members
			params["props"] = props
		}
	case string(model.Arrow):
		props = copyParams(props)
		for _, key := range []string{"from", "to"} {
			if endpoint := asMap(props[key]); endpoint != nil {
				if value, given := endpoint["object"]; given {
					endpoint = copyParams(endpoint)
					endpoint["object"], err = resolve(value, count)
					if err != nil {
						return err
					}
					props[key] = endpoint
				}
			}
		}
		params["props"] = props
	case string(model.Question):
		if links, ok := props["context"].([]any); ok {
			links = append([]any(nil), links...)
			for i, link := range links {
				fields := asMap(link)
				if value, given := fields["object"]; given {
					fields = copyParams(fields)
					fields["object"], err = resolve(value, count)
					if err != nil {
						return err
					}
					links[i] = fields
				}
			}
			props = copyParams(props)
			props["context"] = links
			params["props"] = props
		}
	}
	return nil
}

// resolve replaces every "$n" in value with the id op n created (or an upsert updated).
func (r *Router) resolve(value any, results []map[string]any, index int) (any, error) {
	return replacingReferences(value, func(n int, text string) (any, bool, error) {
		if n >= 0 && n < index && n < len(results) {
			if id, ok := asMap(results[n]["object"])["id"]; ok {
				return id, true, nil
			}
		}
		return nil, false, invalid("%s must name an earlier create or upsert op", text)
	})
}

// replacingReferences is value with each string "$n" replaced by what replacement gives.
func replacingReferences(value any, replacement func(int, string) (any, bool, error)) (any, error) {
	switch x := value.(type) {
	case string:
		n, ok := reference(x)
		if !ok {
			return x, nil
		}
		v, replaced, err := replacement(n, x)
		if err != nil {
			return nil, err
		}
		if !replaced {
			return x, nil
		}
		return v, nil
	case []any:
		out := make([]any, len(x))
		for i, e := range x {
			v, err := replacingReferences(e, replacement)
			if err != nil {
				return nil, err
			}
			out[i] = v
		}
		return out, nil
	case map[string]any:
		out := make(map[string]any, len(x))
		keys := make([]string, 0, len(x))
		for k := range x {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			v, err := replacingReferences(x[k], replacement)
			if err != nil {
				return nil, err
			}
			out[k] = v
		}
		return out, nil
	}
	return value, nil
}
