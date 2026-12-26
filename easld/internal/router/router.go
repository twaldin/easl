// Package router maps schema/easl-api.json methods onto boards: a port of ApiRouter.swift as
// it behaves without the Mac app's closures (no window, terminal surfaces, WebKit or renderer),
// whose work goes to an attached Mac client instead (the client protocol, package clients).
// Requests resolve against the registry under its lock, as Swift does on the main actor.
// Work such as waiting for a forwarded call or producing an image preview runs off the lock.
package router

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/clients"
	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/mention"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/relay"
	"github.com/twaldin/easl/easld/internal/server"
	"github.com/twaldin/easl/easld/internal/session"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/surfaces"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// Failure is an API error with its code (ApiRouter.Failure).
type Failure struct {
	Code    string
	Message string
}

func (f *Failure) Error() string { return f.Message }

func fail(code, format string, args ...any) error {
	return &Failure{code, fmt.Sprintf(format, args...)}
}

func invalid(format string, args ...any) error { return fail(api.CodeInvalidParams, format, args...) }

// bounded is an error whose message easld writes in its reply only as far as line, the line it
// can send (Board.MaxLine; 0: no limit), leaves room for under the request's id (failureReply): a
// delegate's, relayed as the delegate wrote it (await), or a submission's, answered again from
// its receipt.
type bounded struct {
	err  error
	line int
}

func (e *bounded) Error() string { return e.err.Error() }
func (e *bounded) Unwrap() error { return e.err }

// failureReply is the error reply to request id for err: a bounded error cut so that the line
// fits (cutFailure).
func failureReply(id any, err error) map[string]any {
	f := asFailure(err)
	var b *bounded
	if errors.As(err, &b) {
		f = cutFailure(f, b.line, func(f *Failure) int { return lineLen(errorReply(id, f)) })
	}
	return errorReply(id, f)
}

// cutFailure is f as a line of at most limit bytes, newline included, carries it, lineOf being
// the line that carries a failure: f itself when it already fits, or limit is 0; else f with its
// message cut at a rune's edge, ending "…", what is left of it and the code as they were; but a
// code that leaves no room even with no message goes as `internal`, saying so as far as the line
// has room.
func cutFailure(f *Failure, limit int, lineOf func(*Failure) int) *Failure {
	if limit <= 0 {
		return f
	}
	over := lineOf(f) - limit
	if over <= 0 {
		return f
	}
	cut := &Failure{f.Code, cutJSON(f.Message, over)}
	if lineOf(cut) <= limit {
		return cut
	}
	canonical := &Failure{api.CodeInternal, "the error's code is too long to send"}
	if over := lineOf(canonical) - limit; over > 0 {
		canonical.Message = cutJSON(canonical.Message, over)
	}
	return canonical
}

// cutJSON is s cut at a rune's edge, ending "…", so that its JSON is at least over bytes shorter;
// "" when nothing of it is left so.
func cutJSON(s string, over int) string {
	const ellipsis = "…"
	room := swiftjson.EscapedLen(s, true, math.MaxInt) - over - len(ellipsis)
	n := 0
	for i := 0; i < len(s); {
		_, size := utf8.DecodeRuneInString(s[i:])
		cost := swiftjson.EscapedLen(s[i:i+size], true, math.MaxInt)
		if n+cost > room {
			if i == 0 {
				return ""
			}
			return s[:i] + ellipsis
		}
		n += cost
		i += size
	}
	return s
}

// Conn is what the router needs of a connection.
type Conn interface {
	Send(v any) bool
	IsOpen() bool
	// Done is closed when the connection closes.
	Done() <-chan struct{}
	// Context ends once the connection closes or its server begins closing.
	Context() context.Context
	// Go runs f on a goroutine of the connection's own, which its server waits for on close as
	// it does for a request's; false, f not run, once the connection or server is closing.
	Go(f func()) bool
}

// Router serves the API over a board registry.
type Router struct {
	reg *board.Registry
	// clients are the attached Mac clients, which serve the delegated methods and measure text.
	clients         *clients.Registry
	terminalViewers []*terminalViewer
	// surfaces are the browser streams easld relays from a tile's drawing Mac to their viewers.
	surfaces *surfaces.Registry

	previewSlots     chan struct{}
	readPreview      func(context.Context, string, string, int) (*measure.ImagePreview, error)
	codePreviewSlots chan struct{}
	readCodePreview  func(context.Context, map[string]any, string, int, int) (api.CodePreview, error)

	codeLocationSlots chan struct{}
	readLiveCode      func(context.Context, map[string]any, string, *measure.RefSource) *measure.CodeSnapshot
	codeCounterpart   func(string, string) (string, bool)

	changesPreviewSlots chan struct{}
	readChangesPreview  func(context.Context, map[string]any, string, int, int) (api.ChangesPreview, error)

	// noteTexts are what the fences of the notes that an app draws first showed (noteExcerpts).
	noteTexts map[noteKey]noteText

	pendingPrompts map[string]time.Time
	promptEpoch    string
	promptReceipts map[string]*promptReceipt
	waiters        []*waiter
	// messageHolds: which poll holds each message agent.inbox handed out and its integration
	// hasn't acked yet; offered again once that poll's connection closes.
	messageHolds map[messageHold]holder
	pollSeq      uint64
	// watched: the connections holding messages whose close releaseClosed waits for (watchHolds).
	watched map[Conn]bool
	// inboxWaiters are agent.inbox long polls waiting for a message to their terminal.
	inboxWaiters []*inboxWaiter
	// prepared are renderings made ahead, with their reads let go of the lock, that inboxResult
	// takes as they are: agent.prompt's for the polls waiting for its message (queueMessage), a
	// poll's own (readInbox). Nil otherwise.
	prepared map[messageHold]preparedItem
	// fetch makes a Reads' reads with the lock let go ((*mention.Reads).Fetch).
	fetch func(reads *mention.Reads, ctx context.Context)
	// stopping ends once easld begins shutting down (Shutdown): a prompt still reading its
	// mentions or waiting for the lock then queues nothing.
	stopping context.Context
	stop     context.CancelFunc
	// restarts: the terminals agent.restart is having a client kill and relaunch, each with
	// the restart (a number from restartSeq) that holds it. Until it is done nothing reaches the
	// terminal: agent.prompt is refused, agent.inbox offers nothing, another restart is refused.
	restarts   map[string]uint64
	restartSeq uint64
	closing    map[string]*boardClose
	// typing: the terminals a client is typing an agent.prompt into now, with how many prompts.
	typing   map[string]int
	diagrams map[string]*diagramJob
	// FirstReportGrace: how long agent.wait gives a terminal with no lifecycle to start reporting.
	FirstReportGrace time.Duration
	// PromptStartGrace: how long agent.wait gives a prompt to start the agent's turn.
	PromptStartGrace time.Duration
	// Sessions runs hosted terminals' zmx sessions (session.*) and owned ones; nil: none
	// (`unavailable`).
	Sessions *session.Manager
	// Relays serve clients' sockets on this machine (relay.open); nil: none (`unavailable`).
	Relays *relay.Relays
	// Owns, set by `--own-terminals`, makes easld start and end the sessions of the terminals on
	// its boards that have no `props.host` (lifecycle.go), with its variables and labels. Nil: a
	// Mac's app runs them, and easld starts none.
	Owns *session.Owner
	// Reopens is the file listing the boards easld reopens at start when it owns their
	// terminals (Restore): each board opened is added. "": none.
	Reopens string

	restoreRefusals []restoreRefusal

	// Log takes easld's notes on the sessions it starts for owned terminals (startNote: an agent
	// resumed, or the command run and why), a line each; nil: none.
	Log io.Writer
	// renderScratch numbers files view.render writes here, so two in the same millisecond
	// don't overwrite each other. Nothing deletes them: pruning is the app's housekeeping.
	renderScratch int
	// lifecycle runs owned terminals' sessions off the lock.
	lifecycle       lifecycle
	cmuxMu          sync.Mutex
	cmux            map[string]*cmuxSocket
	adopted         map[string]int
	startedSessions map[string]startedSession
}

// New is a router over reg; it observes every board's events (agent.wait), measures the text of
// reg's boards through its clients, and keeps what an API write leaves of them within a line it
// can send (Board.MaxLine): easld ends a connection rather than queue it a line longer than
// server.MaxPendingOutput.
func New(reg *board.Registry) *Router {
	r := &Router{reg: reg, clients: clients.New(), pendingPrompts: map[string]time.Time{}, messageHolds: map[messageHold]holder{}, watched: map[Conn]bool{}, restarts: map[string]uint64{}, closing: map[string]*boardClose{}, typing: map[string]int{}, diagrams: map[string]*diagramJob{},
		cmux: map[string]*cmuxSocket{}, adopted: map[string]int{},
		FirstReportGrace: 15 * time.Second, PromptStartGrace: 60 * time.Second, fetch: (*mention.Reads).Fetch}
	r.previewSlots = make(chan struct{}, 2)
	r.readPreview = measure.BoardImagePreview
	r.codePreviewSlots = make(chan struct{}, 2)
	r.readCodePreview = measure.ReadCodePreview
	r.codeLocationSlots = make(chan struct{}, 2)
	r.readLiveCode = func(ctx context.Context, props map[string]any, root string, ref *measure.RefSource) *measure.CodeSnapshot {
		return measure.SnapshotCodeRange(ctx, props, root, ref, nil)
	}
	r.codeCounterpart = store.Counterpart
	r.changesPreviewSlots = make(chan struct{}, 2)
	r.readChangesPreview = measure.ReadChangesPreview
	r.promptEpoch = newPromptEpoch()
	r.stopping, r.stop = context.WithCancel(context.Background())
	r.promptReceipts = make(map[string]*promptReceipt)
	r.surfaces = surfaces.New(r.clients, r.surfaceEnds)
	reg.Hook = func(b *board.Board, e model.Event) {
		r.observeDiagrams(b, e)
		r.observe(b, e)
		r.observeSurfaces(b, e)
	}
	reg.Bounced = func(b *board.Board, bounce board.Bounce) { r.bounce(b, bounce, "") }
	reg.NoticesDropped = r.noticesDropped
	reg.Terminals = r.terminals
	reg.Opened = r.opened
	reg.TerminalHome = func() string {
		if r.Owns != nil {
			home := r.Owns.Home
			if strings.HasPrefix(home, "/") && utf8.ValidString(home) && strings.IndexFunc(home, unicode.IsControl) == -1 {
				return home
			}
		}
		return ""
	}
	reg.Texts, reg.MaxLine = r.clients, server.MaxPendingOutput
	r.clients.OnPresence(r.clientsChanged)
	return r
}

// Shutdown: easld is closing. A prompt still reading its mentions, or waiting for the lock,
// queues nothing from now on, so nothing changes the boards once the server has closed.
func (r *Router) Shutdown() { r.stop() }

// Clients is the attached clients.
func (r *Router) Clients() *clients.Registry { return r.clients }

// Answer is the server's Answers: a client's answer to a call forwarded to it.
func (r *Router) Answer(c *server.Conn, line map[string]any) bool {
	return r.clients.Answer(c, line)
}

// Push is the server's Pushes: a drawing Mac's event line for a stream easld relays.
func (r *Router) Push(c *server.Conn, line []byte) {
	r.surfaces.Push(c, line)
}

// Handle is the server's handler: the response, or nil when the reply is deferred (agent.wait,
// an agent.inbox long poll) or the connection became an event stream.
func (r *Router) Handle(req any, c *server.Conn) any {
	return r.HandleConn(req, c)
}

// HandleConn is Handle for any connection. The sessions of owned terminals a request created or
// deleted are up or gone (or their failure logged) before it is answered, and a finite diagram
// reload has waited for its graph: both happen once the registry's lock is let go, as a board's
// first routing does, after which its board.get is read again. A measured
// read (layout.check, text.measure) creates and deletes none, so waits for no session. A
// successful preview queues its own reply before releasing its admission slot.
func (r *Router) HandleConn(req any, c Conn) any {
	if reply, ok := r.hostCall(req); ok {
		return reply
	}
	if reply, ok := r.surfaceCall(req, c); ok {
		return reply
	}
	blankFrom := blankSender(req)
	reply, before, after := r.locked(req, c, blankFrom)
	for {
		first, ok := reply.(*board.FirstRouting)
		if !ok {
			break
		}
		first.Make()
		r.reg.Mu.Lock()
		first.Keep()
		r.reg.Mu.Unlock()
		reply, before, after = r.locked(req, c, blankFrom)
	}
	if after != before && !measuredRead(req) {
		r.waitSessions(after)
	}
	if wait, ok := reply.(diagramWait); ok {
		return r.awaitDiagram(wait)
	}
	if read, ok := reply.(imagePreviewRead); ok {
		return r.replyImagePreview(c, read)
	}
	if read, ok := reply.(codePreviewRead); ok {
		return r.replyCodePreview(c, read)
	}
	if read, ok := reply.(changesPreviewRead); ok {
		return r.replyChangesPreview(c, read)
	}
	if read, ok := reply.(noteExcerptsRead); ok {
		return r.replyNoteExcerpts(c, read)
	}
	if prep, ok := reply.(questionImagePrep); ok {
		warnings := classifyQuestionImages(prep.root, prep.paths)
		var wroteBefore, wroteAfter uint64
		reply, wroteBefore, wroteAfter = r.commitQuestionImages(prep, warnings)
		if wroteAfter != wroteBefore && !measuredRead(req) {
			r.waitSessions(wroteAfter)
		}
	}
	return reply
}

type requestWork struct {
	started  time.Time
	sessions uint64
}

// locked handles req under the registry's lock, with the session jobs queued before and after.
// blankFrom is blankSender's verdict, made before the lock.
func (r *Router) locked(req any, c Conn, blankFrom bool) (reply any, before, after uint64) {
	work := requestWork{started: time.Now()}
	r.reg.Mu.Lock()
	defer r.reg.Mu.Unlock()
	work.sessions = r.queuedSessions()
	reply = r.handle(req, c, blankFrom, &work)
	return reply, work.sessions, r.queuedSessions()
}

// measuredRead: req is layout.check or text.measure, which queue no session job but let the
// registry's lock go while a client measures their text (unlockedTexts): the jobs locked counts
// as queued meanwhile are other requests', which those requests wait for.
func measuredRead(req any) bool {
	m, _ := req.(map[string]any)
	return m["method"] == "layout.check" || m["method"] == "text.measure"
}

func (r *Router) handle(req any, c Conn, blankFrom bool, work *requestWork) any {
	m, _ := req.(map[string]any)
	id := m["id"]
	method, ok := m["method"].(string)
	if !ok {
		return errorReply(id, &Failure{api.CodeInvalidParams, "missing method"})
	}
	params, present := m["params"]
	if !present || params == nil {
		params = map[string]any{}
	}
	result, err := r.call(id, method, params, c, blankFrom, work)
	if err != nil {
		return failureReply(id, err)
	}
	if result == nil {
		return nil
	}
	if wait, ok := result.(diagramWait); ok {
		return wait
	}
	if first, ok := result.(*board.FirstRouting); ok {
		return first
	}
	if read, ok := result.(imagePreviewRead); ok {
		read.requestID = id
		return read
	}
	if read, ok := result.(codePreviewRead); ok {
		read.requestID = id
		return read
	}
	if read, ok := result.(changesPreviewRead); ok {
		read.requestID = id
		return read
	}
	if read, ok := result.(noteExcerptsRead); ok {
		read.requestID = id
		return read
	}
	if prep, ok := result.(questionImagePrep); ok {
		return prep
	}
	// Swift encodes every result with JSONEncoder (JSONValue.encode), which throws on NaN and
	// infinities; the change is made, the reply is that error.
	if nf, bad := nonFinite(result); bad {
		return errorReply(id, &Failure{api.CodeInvalidParams, nf.Debug()})
	}
	return okReply(id, result)
}

// nonFinite finds a NaN or infinite number in a result.
func nonFinite(v any) (swiftjson.NonFinite, bool) {
	switch x := v.(type) {
	case nil, bool, string, int:
	case float64:
		if math.IsNaN(x) || math.IsInf(x, 0) {
			return swiftjson.NonFinite{Value: x}, true
		}
	case []any:
		for _, e := range x {
			if nf, bad := nonFinite(e); bad {
				return nf, true
			}
		}
	case map[string]any:
		for _, e := range x {
			if nf, bad := nonFinite(e); bad {
				return nf, true
			}
		}
	case model.Frame:
		return nonFinite([]any{x.X, x.Y, x.W, x.H})
	case model.Object:
		if nf, bad := nonFinite(x.Frame); bad {
			return nf, true
		}
		if nf, bad := nonFinite(x.Z); bad {
			return nf, true
		}
		return nonFinite(x.Props)
	case *swiftjson.Tape: // written to as the numbers in it are found: its Err is that
	case []model.Object:
		for _, o := range x {
			if nf, bad := nonFinite(o); bad {
				return nf, true
			}
		}
	default:
		var unsupported *json.UnsupportedValueError
		if _, err := json.Marshal(x); errors.As(err, &unsupported) {
			f, _ := strconv.ParseFloat(unsupported.Str, 64)
			return swiftjson.NonFinite{Value: f}, true
		}
	}
	return swiftjson.NonFinite{}, false
}

func (r *Router) call(id any, method string, raw any, c Conn, blankFrom bool, work *requestWork) (any, error) {
	if method == "client.attach" {
		// A newer client may send params this server doesn't know: they are ignored.
		raw = known(method, raw)
	}
	if method == "agent.prompt" {
		p, _ := raw.(map[string]any)
		return r.prompt(r.stopping, id, p, blankFrom)
	}
	if err := checkParams(method, raw); err != nil {
		return nil, err
	}
	p, _ := raw.(map[string]any)
	switch method {
	case "client.attach":
		return r.attach(p, c)
	case "client.list":
		return r.clientList(), nil
	case "text.measure":
		return r.textMeasure(p)
	case "code.validate_location":
		return r.validateCodeLocation(p, c, work)
	case "terminal.signals":
		return r.terminalSignals(id, p, c)
	case "tray.render":
		return r.renderStaged(p, c, work)
	case "events.subscribe":
		boardID := ""
		if s, ok := p["board"].(string); ok {
			boardID = s
			if b, ok := r.reg.Board(s); ok {
				boardID = b.ID()
			}
		}
		var events []string
		if list, ok := p["events"].([]any); ok {
			events = []string{}
			for _, e := range list {
				if s, ok := e.(string); ok {
					events = append(events, s)
				}
			}
		}
		r.reg.Subscribe(c, boardID, events)
		c.Send(okReply(id, map[string]any{"boardCursor": true, "boardRoutes": true, "boardUndo": true}))
		return nil, nil
	case "agent.wait":
		return r.wait(id, p, c)
	case "agent.inbox":
		return r.inbox(id, p, c)
	case "agent.read":
		return r.read(p)
	case "agent.restart":
		return r.restart(id, p)
	case "view.render":
		return r.render(id, p)
	case "view.snapshot":
		return r.snapshot(p)
	case "tray.drain":
		return r.drain(id, p)
	case "object.get":
		return r.get(p)
	case "object.find":
		return r.find(p)
	case "object.measure":
		return r.measure(p)
	case "object.reload":
		return r.reload(id, p)
	case "object.batch":
		return r.batch(id, p, c, work)
	case "layout.check":
		return r.check(p)
	case "object.create", "object.update", "object.upsert":
		return r.write(id, method, p, c, work)
	case "browser.call":
		return r.browserCall(p)
	case "browser.report":
		return r.browserReport(id, p, c)
	}
	return r.dispatch(id, method, p, c)
}

func okReply(id, result any) map[string]any {
	return map[string]any{"id": id, "ok": true, "result": result}
}

func errorReply(id any, f *Failure) map[string]any {
	return map[string]any{"id": id, "ok": false, "error": map[string]any{"code": f.Code, "message": f.Message}}
}

// known is params without the keys method's schema doesn't list.
func known(method string, raw any) any {
	given, ok := raw.(map[string]any)
	if !ok {
		return raw
	}
	out := map[string]any{}
	for _, k := range api.Methods[method].Accepted {
		if v, ok := given[k]; ok {
			out[k] = v
		}
	}
	return out
}

// asFailure maps an error to its API code (ApiRouter.handle's catch clauses).
func asFailure(err error) *Failure {
	var f *Failure
	if errors.As(err, &f) {
		return f
	}
	var be *board.Error
	if errors.As(err, &be) {
		return &Failure{be.Code, be.Message}
	}
	var mf *measure.Failure
	if errors.As(err, &mf) {
		return &Failure{mf.Code, mf.Message}
	}
	var cf *clients.Failure
	if errors.As(err, &cf) {
		return &Failure{cf.Code, cf.Message}
	}
	var se *session.Error
	if errors.As(err, &se) {
		return &Failure{se.Code, se.Message}
	}
	var re *relay.Error
	if errors.As(err, &re) {
		return &Failure{re.Code, re.Message}
	}
	return &Failure{api.CodeInvalidParams, err.Error()}
}

// checkParams rejects a param the method's schema doesn't list and a missing required one,
// naming what the method takes.
func checkParams(method string, raw any) error {
	spec, ok := api.Methods[method]
	// Easl Desktop's own methods do not change the shared v2 schema.
	switch method {
	case "code.validate_location":
		spec, ok = api.ParamSpec{
			Accepted: []string{"board", "opening", "path", "line", "endLine"},
			Required: []string{"board", "opening", "path"},
		}, true
	case "tray.render":
		spec, ok = api.ParamSpec{
			Accepted: []string{"board", "opening", "staged", "caller"},
			Required: []string{"board", "staged"},
		}, true
	}
	if method == "terminal.signals" {
		spec, ok = api.ParamSpec{Accepted: []string{"watch", "reports"}}, true
	}
	if method == "note.excerpts" {
		spec, ok = api.ParamSpec{Accepted: []string{"board", "opening", "id"}, Required: []string{"id"}}, true
	}
	given, isObject := raw.(map[string]any)
	if !ok || !isObject {
		return nil
	}
	accepted := map[string]bool{}
	for _, a := range spec.Accepted {
		accepted[a] = true
	}
	if value, present := given["requireLocation"]; method == "object.create" && present {
		if _, ok := value.(bool); !ok {
			return invalid("requireLocation must be a boolean")
		}
		accepted["requireLocation"] = true
	}
	if value, present := given["allowTerminalExpiry"]; present && accepted["allowTerminalExpiry"] {
		if _, ok := value.(bool); !ok {
			return invalid("allowTerminalExpiry must be a boolean")
		}
	}
	var unknown []string
	for k := range given {
		if !accepted[k] {
			unknown = append(unknown, k)
		}
	}
	sort.Strings(unknown)
	var missing []string
	for _, k := range spec.Required {
		if v, ok := given[k]; !ok || v == nil {
			missing = append(missing, k)
		}
	}
	if len(unknown) == 0 && len(missing) == 0 {
		return nil
	}
	var problems []string
	if len(unknown) > 0 {
		s := "s"
		if len(unknown) == 1 {
			s = ""
		}
		problems = append(problems, "unknown param"+s+" "+strings.Join(unknown, ", "))
	}
	if len(missing) > 0 {
		problems = append(problems, "missing "+strings.Join(missing, ", "))
	}
	takes := "no params"
	if len(spec.Accepted) > 0 {
		required := map[string]bool{}
		for _, k := range spec.Required {
			required[k] = true
		}
		parts := make([]string, len(spec.Accepted))
		for i, a := range spec.Accepted {
			parts[i] = a
			if required[a] {
				parts[i] += " (required)"
			}
		}
		takes = strings.Join(parts, ", ")
	}
	return invalid("%s; %s takes %s", strings.Join(problems, "; "), method, takes)
}

// --- helpers ---

func str(p map[string]any, key string) (string, error) {
	s, ok := p[key].(string)
	if !ok {
		return "", invalid("missing %s", key)
	}
	return s, nil
}

func optStr(p map[string]any, key string) (string, bool) {
	s, ok := p[key].(string)
	return s, ok
}

func num(p map[string]any, key string) (float64, bool) {
	f, ok := p[key].(float64)
	return f, ok
}

// intParam reads a number as JSONValue.int does (truncating).
func intParam(p map[string]any, key string) (int, bool) { return board.TruncInt(p[key]) }

func boolParam(p map[string]any, key string) bool {
	b, _ := p[key].(bool)
	return b
}

func asMap(v any) map[string]any {
	m, _ := v.(map[string]any)
	return m
}

func strings_(list any) []string {
	items, _ := list.([]any)
	var out []string
	for _, x := range items {
		if s, ok := x.(string); ok {
			out = append(out, s)
		}
	}
	return out
}

// boardOf is the target board: explicit board, else the caller tile's, else the frontmost. An
// `opening` needs the explicit board, and that board still in it (inOpening).
func (r *Router) boardOf(p map[string]any) (*board.Board, error) {
	if id, ok := p["board"].(string); ok {
		b, ok := r.reg.Board(id)
		if !ok {
			return nil, board.NotFound("board %s", id)
		}
		if err := inOpening(b, p); err != nil {
			return nil, err
		}
		return r.availableBoard(b)
	}
	if _, named := p["opening"]; named {
		return nil, invalid("opening needs board")
	}
	if caller, ok := p["caller"].(string); ok {
		if b, ok := r.reg.Containing(caller); ok {
			return r.availableBoard(b)
		}
	}
	if b, ok := r.reg.Boards()[r.reg.Frontmost]; ok {
		return r.availableBoard(b)
	}
	return nil, fail(api.CodeNotFound, "no open board")
}

func (r *Router) boardForObject(id string) (*board.Board, error) {
	b, ok := r.reg.Containing(id)
	if !ok {
		return nil, board.NotFound("object %s", id)
	}
	return r.availableBoard(b)
}

// objectBoard is the open board whose object `id` a write with params p names: p's `board`, when
// it gives one, else the one open board that holds such an object. Without `board`, an id that
// more than one open board holds (a board restored from another's file) is ambiguous, rather
// than whichever of them sorts first. With `opening` too, the board must still be in that
// opening (inOpening).
func (r *Router) objectBoard(p map[string]any, id string) (*board.Board, error) {
	_, named := p["opening"]
	raw, scoped := p["board"]
	if !scoped {
		if named {
			return nil, invalid("opening needs board")
		}
		var holders []string
		for _, b := range r.reg.SortedBoards() {
			if _, ok := b.Objects()[id]; ok {
				holders = append(holders, b.ID())
			}
		}
		if len(holders) > 1 {
			return nil, invalid("object %s is on more than one open board (%s): name its board", id, strings.Join(holders, ", "))
		}
		return r.boardForObject(id)
	}
	name, ok := raw.(string)
	if !ok {
		return nil, invalid("board must be a board id")
	}
	b, ok := r.reg.Board(name)
	if !ok {
		return nil, board.NotFound("board %s", name)
	}
	if err := inOpening(b, p); err != nil {
		return nil, err
	}
	if _, ok := b.Objects()[id]; !ok {
		return nil, board.NotFound("object %s on board %s", id, b.ID())
	}
	return r.availableBoard(b)
}

// inOpening refuses params p that name an `opening` of b other than the one b is in now: b has
// closed and opened again since, which is a conflict whatever it now holds.
func inOpening(b *board.Board, p map[string]any) error {
	opening, named := p["opening"]
	if !named {
		return nil
	}
	if opening, ok := opening.(string); !ok {
		return invalid("opening must be a string")
	} else if opening != b.Opening() {
		return fail(api.CodeConflict, "board %s has closed and opened again since opening %s: read it again", b.ID(), opening)
	}
	return nil
}

// heldBoard is the open board an op on object id acts on: the board p names, in the opening it
// names, as each op of a batch names the batch's, else the one holding id.
func (r *Router) heldBoard(p map[string]any, id string) (*board.Board, error) {
	_, scoped := p["board"]
	if _, named := p["opening"]; scoped || named {
		return r.objectBoard(p, id)
	}
	return r.boardForObject(id)
}

// callerOf honours a caller only when it is a terminal tile on an open board.
func (r *Router) callerOf(p map[string]any) string {
	caller, ok := p["caller"].(string)
	if !ok {
		return ""
	}
	b, ok := r.reg.Containing(caller)
	if !ok || b.Objects()[caller].Type != model.Terminal {
		return ""
	}
	return caller
}

// option is an optional enum parameter; an unknown value is invalid rather than ignored.
func option(p map[string]any, key string, cases []string, fallback string) (string, error) {
	raw, ok := p[key].(string)
	if !ok {
		return fallback, nil
	}
	for _, c := range cases {
		if c == raw {
			return raw, nil
		}
	}
	return "", invalid("%s must be one of %s", key, strings.Join(cases, ", "))
}

func point(p map[string]any, key string) (*board.Point, error) {
	v, present := p[key]
	if !present {
		return nil, nil
	}
	m := asMap(v)
	x, ok1 := m["x"].(float64)
	y, ok2 := m["y"].(float64)
	if !ok1 || !ok2 {
		return nil, invalid("%s needs x and y", key)
	}
	return &board.Point{X: x, Y: y}, nil
}

func objectJSON(o model.Object) map[string]any { return o.APIJSON() }

// withWarnings adds `warnings` (unknown props) when there are any.
func withWarnings(result map[string]any, warnings []string) map[string]any {
	if len(warnings) > 0 {
		list := make([]any, len(warnings))
		for i, w := range warnings {
			list[i] = w
		}
		result["warnings"] = list
	}
	return result
}

// describe is Swift's default description of a JSONValue (`string("x")`), which some messages
// interpolate.
func describe(v any) string {
	switch x := v.(type) {
	case nil:
		return "null"
	case bool:
		return "bool(" + strconv.FormatBool(x) + ")"
	case float64:
		return "number(" + swiftjson.Description(x) + ")"
	case string:
		return "string(" + swiftQuoted(x) + ")"
	case []any:
		parts := make([]string, len(x))
		for i, e := range x {
			parts[i] = describe(e)
		}
		return "array([" + strings.Join(parts, ", ") + "])"
	case map[string]any:
		if len(x) == 0 {
			return "object([:])"
		}
		keys := make([]string, 0, len(x))
		for k := range x {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		parts := make([]string, len(keys))
		for i, k := range keys {
			parts[i] = swiftQuoted(k) + ": " + describe(x[k])
		}
		return "object([" + strings.Join(parts, ", ") + "])"
	}
	return fmt.Sprint(v)
}

// swiftQuoted is String.debugDescription.
func swiftQuoted(s string) string {
	var b strings.Builder
	b.WriteByte('"')
	for _, r := range s {
		switch r {
		case '"':
			b.WriteString(`\"`)
		case '\\':
			b.WriteString(`\\`)
		case '\n':
			b.WriteString(`\n`)
		case '\r':
			b.WriteString(`\r`)
		case '\t':
			b.WriteString(`\t`)
		case 0:
			b.WriteString(`\0`)
		default:
			if r < 0x20 || r == 0x7f {
				fmt.Fprintf(&b, `\u{%x}`, r)
			} else {
				b.WriteRune(r)
			}
		}
	}
	b.WriteByte('"')
	return b.String()
}
