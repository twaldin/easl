// Package model holds the board's data types, shared by every easld package. It mirrors
// Sources/CanvasCore/Models.swift and the `definitions` of schema/easl-api.json.
//
// JSON values are the encoding/json generic forms: map[string]any, []any, string, float64,
// bool, nil. Props stay generic (each object type defines its own; unknown ones are kept).
package model

import (
	"crypto/rand"
	"fmt"
	"math"
	"slices"
	"sort"
	"strings"
	"time"

	"github.com/twaldin/easl/easld/internal/swiftjson"
)

type (
	ObjectID  = string
	BoardID   = string
	MentionID = string
)

// MaxRevision is the highest revision, a board's or an object's, that a board file holds exactly
// and an int holds: 2^53, past which a double skips whole numbers (2^53 + 1 is written 2^53), or an
// int's greatest, 2^31 - 1, where an int is 32 bits. Nothing advances a revision past it: a write
// that would is refused.
const MaxRevision = min(1<<53, math.MaxInt)

// Crockford base32, as IDs.make.
const idAlphabet = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"

// NewID returns a prefixed, time-sortable id: `obj_01J…` (10 time characters, 8 random).
func NewID(prefix string) string {
	value := uint64(time.Now().UnixMilli())
	var t [10]byte
	for i := 9; i >= 0; i-- {
		t[i] = idAlphabet[value&31]
		value >>= 5
	}
	var r [8]byte
	rand.Read(r[:])
	for i := range r {
		r[i] = idAlphabet[int(r[i])%len(idAlphabet)]
	}
	return prefix + "_" + string(t[:]) + string(r[:])
}

// Frame is an object's box in board coordinates; a tile's includes its title bar.
type Frame struct {
	X float64 `json:"x"`
	Y float64 `json:"y"`
	W float64 `json:"w"`
	H float64 `json:"h"`
}

func (f Frame) MaxX() float64 { return f.X + f.W }
func (f Frame) MaxY() float64 { return f.Y + f.H }

func (f Frame) Intersects(o Frame) bool {
	return f.X < o.MaxX() && o.X < f.MaxX() && f.Y < o.MaxY() && o.Y < f.MaxY()
}

func (f Frame) Contains(o Frame) bool {
	return o.X >= f.X && o.Y >= f.Y && o.MaxX() <= f.MaxX() && o.MaxY() <= f.MaxY()
}

func (f Frame) JSON() map[string]any {
	return map[string]any{"x": f.X, "y": f.Y, "w": f.W, "h": f.H}
}

// Actor is who created or last changed an object: the user, or an agent's terminal tile.
type Actor struct {
	Kind string `json:"kind"` // "user" | "agent"
	Tile string `json:"tile,omitempty"`
}

// ActorFor is the actor a call with this caller (a terminal tile id, or "") acts as.
func ActorFor(caller ObjectID) Actor {
	if caller == "" {
		return Actor{Kind: "user"}
	}
	return Actor{Kind: "agent", Tile: caller}
}

func (a Actor) JSON() map[string]any {
	if a.Kind == "agent" {
		return map[string]any{"kind": "agent", "tile": a.Tile}
	}
	return map[string]any{"kind": "user"}
}

func ActorFromJSON(v any) Actor {
	m, _ := v.(map[string]any)
	if m["kind"] == "agent" {
		tile, _ := m["tile"].(string)
		return Actor{Kind: "agent", Tile: tile}
	}
	return Actor{Kind: "user"}
}

type ObjectType string

const (
	Terminal ObjectType = "terminal"
	Browser  ObjectType = "browser"
	Code     ObjectType = "code"
	Note     ObjectType = "note"
	HTML     ObjectType = "html"
	Changes  ObjectType = "changes"
	Image    ObjectType = "image"
	Video    ObjectType = "video"
	Diagram  ObjectType = "diagram"
	Question ObjectType = "question"
	Shape    ObjectType = "shape"
	Arrow    ObjectType = "arrow"
	Group    ObjectType = "group"
)

var ObjectTypes = []ObjectType{Terminal, Browser, Code, Note, HTML, Changes, Image, Video, Diagram, Question, Shape, Arrow, Group}

func ParseObjectType(s string) (ObjectType, bool) {
	for _, t := range ObjectTypes {
		if string(t) == s {
			return t, true
		}
	}
	return "", false
}

// IsTile: drawn with a title bar (everything but shapes, arrows, groups).
func (t ObjectType) IsTile() bool {
	return t != Shape && t != Arrow && t != Group
}

// KnownProps are the props the type defines (schema TerminalProps … GroupProps), `key` included,
// sorted. The slice is shared: don't change it.
func (t ObjectType) KnownProps() []string { return propNames[t] }

// knows: the type defines prop key.
func (t ObjectType) knows(key string) bool {
	_, found := slices.BinarySearch(propNames[t], key)
	return found
}

// UnknownPropWarnings: one warning per prop the type doesn't define, in key order
// (ObjectType.unknownPropWarnings).
func (t ObjectType) UnknownPropWarnings(props any) []string {
	m, _ := props.(map[string]any)
	var keys []string
	for k := range m {
		if !t.knows(k) {
			keys = append(keys, k)
		}
	}
	if len(keys) == 0 {
		return nil
	}
	sort.Strings(keys)
	list := strings.Join(t.KnownProps(), ", ")
	out := make([]string, len(keys))
	for i, k := range keys {
		out[i] = fmt.Sprintf("unknown prop %q for %s (kept, but nothing reads it; %s props: %s)", k, t, t, list)
	}
	return out
}

// RequiredWriteContent is the prop holding a note's, an html tile's, an image's or a video's
// content (its schema `required` prop: markdown, html, path, path), which an easld write keeps a
// nonblank string (PropWriteProblem); "" for every other type.
func (t ObjectType) RequiredWriteContent() string {
	switch t {
	case Note, HTML, Image, Video:
		return requiredProps[t][0]
	}
	return ""
}

// propHints are the props a key some writers reach for by habit means, by type, ahead of the
// nearest name.
var propHints = map[ObjectType]map[string]string{
	Note:  {"text": "markdown"},
	Image: {"src": "path"},
	Video: {"src": "path"},
}

// PropWriteProblem is the first problem with props patch written to an object of this type by
// easld's object.create, object.update or object.upsert, or "" when it has none. Checked in
// order:
//
//   - Every key of patch, a null one too, is a prop the type defines (KnownProps); the first
//     that isn't, in key order, is the problem, with the prop it likely means. Keys only base
//     holds (props stored before) aren't checked.
//   - The type's RequiredWriteContent, when it has one, is a nonblank string: patch's when patch
//     has the key (so null, which would delete it, fails), else base's. Create and upsert pass a
//     nil base, so they must give it; an update passes the object's props.
func (t ObjectType) PropWriteProblem(patch, base map[string]any) string {
	unknown, found := "", false
	for k := range patch {
		if !t.knows(k) && (!found || k < unknown) {
			unknown, found = k, true
		}
	}
	if found {
		return t.unknownPropProblem(unknown)
	}
	content := t.RequiredWriteContent()
	if content == "" {
		return ""
	}
	value, given := patch[content]
	if !given {
		if s, ok := base[content].(string); ok && strings.TrimSpace(s) != "" {
			return ""
		}
		if base == nil {
			return fmt.Sprintf("props.%s is required for %s: a nonblank string", content, t)
		}
		return fmt.Sprintf("props.%s is required for %s: a nonblank string (the object's own is missing or blank)", content, t)
	}
	var got string
	switch v := value.(type) {
	case string:
		if strings.TrimSpace(v) != "" {
			return ""
		}
		got = "blank"
	case nil:
		got = "null"
	case bool:
		got = "a boolean"
	case []any:
		got = "an array"
	case map[string]any:
		got = "an object"
	default:
		got = "a number"
	}
	return fmt.Sprintf("props.%s must be a nonblank string for %s, not %s", content, t, got)
}

// unknownPropProblem is PropWriteProblem's problem with key, a prop the type doesn't define.
func (t ObjectType) unknownPropProblem(key string) string {
	if key == "expiresIn" {
		return fmt.Sprintf("props.expiresIn is unknown for %s; did you mean top-level `expiresIn`? Pass it beside props, not inside them.", t)
	}
	hint := propHints[t][key]
	if hint == "" {
		hint = t.nearestProp(key)
	}
	if hint != "" {
		hint = "; did you mean `" + hint + "`?"
	}
	return fmt.Sprintf("props.%s is unknown for %s%s (%s props: %s)", key, t, hint, t, strings.Join(t.KnownProps(), ", "))
}

// nearestProp is the type's prop fewest single-character edits from key (the first in key order
// of the nearest), when that's close enough to be a typo of it (at most max(2, len/3) edits, as
// `easl` suggests methods, and fewer than key has characters); else "".
func (t ObjectType) nearestProp(key string) string {
	limit := min(max(2, len(key)/3), len(key)-1)
	best, bestDistance := "", limit+1
	for _, name := range t.KnownProps() {
		if len(key)-len(name) >= bestDistance || len(name)-len(key) >= bestDistance {
			continue
		}
		if d := editDistance(key, name); d < bestDistance {
			best, bestDistance = name, d
		}
	}
	return best
}

// editDistance is the Levenshtein distance between a and b, in bytes.
func editDistance(a, b string) int {
	row := make([]int, len(b)+1)
	for j := range row {
		row[j] = j
	}
	for i := 1; i <= len(a); i++ {
		diagonal := row[0]
		row[0] = i
		for j := 1; j <= len(b); j++ {
			cost := 1
			if a[i-1] == b[j-1] {
				cost = 0
			}
			diagonal, row[j] = row[j], min(row[j]+1, row[j-1]+1, diagonal+cost)
		}
	}
	return row[len(b)]
}

// DefaultSize is the frame size a new object gets without one (Board.defaultSize).
func DefaultSize(t ObjectType) (w, h float64) {
	switch t {
	case Terminal:
		return 1000, 620
	case Browser:
		return 1000, 726
	case Code:
		return 640, 446
	case Note:
		return 280, 266
	case HTML:
		return 640, 506
	case Changes:
		return 820, 620
	case Image:
		return 640, 506
	case Video:
		return 640, 386
	case Diagram:
		return 760, 480
	case Question:
		// Three options, no context; a new question is sized by its props (question.Size).
		return 460, 194 + 3*50
	case Shape:
		return 160, 100
	}
	return 0, 0
}

// Object is a CanvasObject.
type Object struct {
	ID               ObjectID
	Type             ObjectType
	Frame            Frame
	Z                float64
	Rev              int
	Parent           ObjectID // "" for none
	CreatedBy        Actor
	UpdatedBy        *Actor
	CreatedAt        time.Time
	UpdatedAt        time.Time
	ContentUpdatedAt time.Time
	ContentRev       int
	// ContentRevZero: the file named contentRev, 0, which the app holds apart from none (an Int?):
	// FileJSON writes it back while ContentRev is 0.
	ContentRevZero bool
	Expires        *time.Time
	Props          map[string]any
	// Unknown is a stored object's keys easld doesn't know (written by a newer app); FileJSON
	// writes them back, the API doesn't report them. Never changed, so copies share it.
	Unknown map[string]any
}

func (o Object) Hidden() bool {
	archived, _ := o.Props["archived"].(bool)
	return o.Type == Question && archived
}

// ObjectKeys are the keys of a CanvasObject.
var ObjectKeys = map[string]bool{
	"id": true, "type": true, "frame": true, "z": true, "rev": true, "parent": true, "createdBy": true,
	"updatedBy": true, "createdAt": true, "updatedAt": true, "contentUpdatedAt": true, "contentRev": true, "expires": true, "props": true,
}

// Clone copies the object deeply (props included), so a copy can be changed freely.
func (o Object) Clone() Object {
	c := o
	c.Props, _ = Clone(o.Props).(map[string]any)
	if c.Props == nil {
		c.Props = map[string]any{}
	}
	if o.UpdatedBy != nil {
		u := *o.UpdatedBy
		c.UpdatedBy = &u
	}
	if o.Expires != nil {
		at := *o.Expires
		c.Expires = &at
	}
	return c
}

// ContentTime trusts content age only while its revision matches the stored object.
func (o Object) ContentTime() time.Time {
	if o.ContentRev > 0 && o.ContentRev == o.Rev && !o.ContentUpdatedAt.IsZero() {
		return o.ContentUpdatedAt
	}
	return o.UpdatedAt
}

// referenceDate is Foundation's reference date: the API encodes dates as seconds since it
// (Swift JSONEncoder's default strategy), the board file as ISO 8601.
var referenceDate = time.Date(2001, 1, 1, 0, 0, 0, 0, time.UTC)

// APITime encodes a time as the API does: seconds since 2001-01-01, fractional.
func APITime(t time.Time) float64 {
	return float64(t.Sub(referenceDate).Nanoseconds()) / 1e9
}

// FileTime encodes a time as the board file does: ISO 8601 to the second, UTC.
func FileTime(t time.Time) string {
	return t.UTC().Format("2006-01-02T15:04:05Z")
}

func parseFileTime(v any) time.Time {
	s, _ := v.(string)
	if t, err := time.Parse(time.RFC3339Nano, s); err == nil {
		return t
	}
	if f, ok := v.(float64); ok {
		return referenceDate.Add(time.Duration(f * 1e9))
	}
	return time.Time{}
}

func (o Object) encode(timeOf func(time.Time) any) map[string]any {
	m := map[string]any{
		"id": o.ID, "type": string(o.Type), "frame": o.Frame.JSON(), "z": o.Z, "rev": float64(o.Rev),
		"createdBy": o.CreatedBy.JSON(), "createdAt": timeOf(o.CreatedAt), "updatedAt": timeOf(o.UpdatedAt),
		"props": Clone(o.Props),
	}
	if o.Props == nil {
		m["props"] = map[string]any{}
	}
	if o.Parent != "" {
		m["parent"] = o.Parent
	}
	if o.UpdatedBy != nil {
		m["updatedBy"] = o.UpdatedBy.JSON()
	}
	if o.Expires != nil {
		m["expires"] = o.Expires.UTC().Format(time.RFC3339Nano)
	}
	return m
}

// APIJSON is the object as API results and events carry it.
func (o Object) APIJSON() map[string]any {
	return o.encode(func(t time.Time) any { return APITime(t) })
}

// FileJSON is the object as the board file stores it, keys easld doesn't know included.
func (o Object) FileJSON() map[string]any {
	m := o.encode(func(t time.Time) any { return FileTime(t) })
	if !o.ContentUpdatedAt.IsZero() {
		m["contentUpdatedAt"] = FileTime(o.ContentUpdatedAt)
	}
	if o.ContentRev != 0 || o.ContentRevZero {
		m["contentRev"] = float64(o.ContentRev)
	}
	for k, v := range o.Unknown {
		if !ObjectKeys[k] {
			m[k] = v
		}
	}
	return m
}

// WriteAPI writes the object as Encode writes APIJSON, without building it: props are read as
// they are, not copied, so w must be done with them before the object's props are changed.
func (o Object) WriteAPI(w *swiftjson.Writer) { o.write(w, false) }

// WriteFile writes the object as Encode writes FileJSON, unknown keys included, without building
// it; props are read as WriteAPI reads them.
func (o Object) WriteFile(w *swiftjson.Writer) { o.write(w, true) }

// write is encode (and FileJSON's additions) with its keys in the order Encode sorts them.
func (o Object) write(w *swiftjson.Writer, file bool) {
	var unknown []string
	if file {
		for k := range o.Unknown {
			if !ObjectKeys[k] {
				unknown = append(unknown, k)
			}
		}
		slices.Sort(unknown)
	}
	// key writes the keys of the object that sort before name, then name's.
	key := func(name string) {
		for len(unknown) > 0 && unknown[0] < name {
			w.Key(unknown[0])
			w.Any(o.Unknown[unknown[0]])
			unknown = unknown[1:]
		}
		w.Key(name)
	}
	timeOf := func(t time.Time) {
		if file {
			w.String(FileTime(t))
		} else {
			w.Number(APITime(t))
		}
	}
	w.BeginObject()
	if file {
		if o.ContentRev != 0 || o.ContentRevZero {
			key("contentRev")
			w.Number(float64(o.ContentRev))
		}
		if !o.ContentUpdatedAt.IsZero() {
			key("contentUpdatedAt")
			w.String(FileTime(o.ContentUpdatedAt))
		}
	}
	key("createdAt")
	timeOf(o.CreatedAt)
	key("createdBy")
	o.CreatedBy.write(w)
	if o.Expires != nil {
		key("expires")
		w.String(o.Expires.UTC().Format(time.RFC3339Nano))
	}
	key("frame")
	o.Frame.write(w)
	key("id")
	w.String(o.ID)
	if o.Parent != "" {
		key("parent")
		w.String(o.Parent)
	}
	key("props")
	if o.Props == nil {
		w.BeginObject()
		w.EndObject()
	} else {
		w.Any(o.Props)
	}
	key("rev")
	w.Number(float64(o.Rev))
	key("type")
	w.String(string(o.Type))
	key("updatedAt")
	timeOf(o.UpdatedAt)
	if o.UpdatedBy != nil {
		key("updatedBy")
		o.UpdatedBy.write(w)
	}
	key("z")
	w.Number(o.Z)
	for _, k := range unknown {
		w.Key(k)
		w.Any(o.Unknown[k])
	}
	w.EndObject()
}

func (f Frame) write(w *swiftjson.Writer) {
	w.BeginObject()
	w.Key("h")
	w.Number(f.H)
	w.Key("w")
	w.Number(f.W)
	w.Key("x")
	w.Number(f.X)
	w.Key("y")
	w.Number(f.Y)
	w.EndObject()
}

func (a Actor) write(w *swiftjson.Writer) {
	w.BeginObject()
	w.Key("kind")
	if a.Kind == "agent" {
		w.String("agent")
		w.Key("tile")
		w.String(a.Tile)
	} else {
		w.String("user")
	}
	w.EndObject()
}

// ObjectFromJSON decodes a stored (or API-shaped) object.
func ObjectFromJSON(v any) (Object, error) {
	m, ok := v.(map[string]any)
	if !ok {
		return Object{}, fmt.Errorf("object is not a JSON object")
	}
	id, _ := m["id"].(string)
	typ, ok := ParseObjectType(fmt.Sprint(m["type"]))
	if id == "" || !ok {
		return Object{}, fmt.Errorf("object needs an id and a known type")
	}
	o := Object{ID: id, Type: typ, CreatedBy: ActorFromJSON(m["createdBy"])}
	o.Frame = FrameFromJSON(m["frame"])
	o.Z, _ = m["z"].(float64)
	if r, ok := m["rev"].(float64); ok {
		o.Rev = int(r)
	} else {
		o.Rev = 1
	}
	o.Parent, _ = m["parent"].(string)
	if u, ok := m["updatedBy"]; ok && u != nil {
		a := ActorFromJSON(u)
		o.UpdatedBy = &a
	}
	o.CreatedAt = parseFileTime(m["createdAt"])
	o.UpdatedAt = parseFileTime(m["updatedAt"])
	if value, present := m["contentUpdatedAt"]; present && value != nil {
		o.ContentUpdatedAt = parseFileTime(value)
	}
	if value, ok := m["contentRev"].(float64); ok {
		o.ContentRev, o.ContentRevZero = int(value), value == 0
	}
	if value, present := m["expires"]; present && value != nil {
		text, ok := value.(string)
		if !ok {
			return Object{}, fmt.Errorf("expires must be an RFC3339 timestamp")
		}
		at, err := time.Parse(time.RFC3339Nano, text)
		if err != nil {
			return Object{}, fmt.Errorf("invalid expires: %w", err)
		}
		at = at.UTC()
		o.Expires = &at
	}
	o.Props, _ = Clone(m["props"]).(map[string]any)
	if o.Props == nil {
		o.Props = map[string]any{}
	}
	return o, nil
}

func FrameFromJSON(v any) Frame {
	m, _ := v.(map[string]any)
	num := func(k string) float64 { f, _ := m[k].(float64); return f }
	return Frame{X: num("x"), Y: num("y"), W: num("w"), H: num("h")}
}

// LineRange is a 1-based inclusive line span.
type LineRange struct {
	Start int `json:"start"`
	End   int `json:"end"`
}

func (r LineRange) JSON() map[string]any {
	return map[string]any{"start": float64(r.Start), "end": float64(r.End)}
}

// LineRangeFromJSON decodes {start, end}; ok is false when either is missing or not an integer.
func LineRangeFromJSON(v any) (LineRange, bool) {
	m, _ := v.(map[string]any)
	s, ok1 := Int(m["start"])
	e, ok2 := Int(m["end"])
	return LineRange{Start: s, End: e}, ok1 && ok2
}

// Mention is a staged tray item. Target stays generic JSON (schema MentionTarget: kind object,
// code, dom, terminal, group, image, note, console), encoded exactly as received after
// validation.
type Mention struct {
	ID       MentionID
	Target   map[string]any
	Label    string
	StagedAt time.Time
	Edited   bool
}

func (m Mention) encode(timeOf func(time.Time) any) map[string]any {
	return map[string]any{"id": m.ID, "target": Clone(m.Target), "label": m.Label, "stagedAt": timeOf(m.StagedAt), "edited": m.Edited}
}

func (m Mention) APIJSON() map[string]any {
	return m.encode(func(t time.Time) any { return APITime(t) })
}

func (m Mention) FileJSON() map[string]any {
	return m.encode(func(t time.Time) any { return FileTime(t) })
}

func MentionFromJSON(v any) (Mention, bool) {
	m, _ := v.(map[string]any)
	id, _ := m["id"].(string)
	target, _ := m["target"].(map[string]any)
	if id == "" || target == nil {
		return Mention{}, false
	}
	label, _ := m["label"].(string)
	edited, _ := m["edited"].(bool)
	return Mention{ID: id, Target: target, Label: label, StagedAt: parseFileTime(m["stagedAt"]), Edited: edited}, true
}

// MentionObjects are the objects a mention target depends on; deleting any removes the mention.
func MentionObjects(target map[string]any) []ObjectID {
	if target["kind"] == "group" {
		var out []ObjectID
		list, _ := target["objects"].([]any)
		for _, x := range list {
			if s, ok := x.(string); ok {
				out = append(out, s)
			}
		}
		return out
	}
	if s, ok := target["object"].(string); ok {
		return []ObjectID{s}
	}
	return nil
}

// Lifecycle states an agent reports.
var LifecycleStates = []string{"working", "blocked", "idle", "done", "unknown"}

// Event is one board event as events.subscribe delivers it ({event, board, data}).
type Event struct {
	Name string
	Data any
}

// --- generic JSON helpers ---

// Clone deep-copies a generic JSON value.
func Clone(v any) any {
	switch x := v.(type) {
	case map[string]any:
		out := make(map[string]any, len(x))
		for k, e := range x {
			out[k] = Clone(e)
		}
		return out
	case []any:
		out := make([]any, len(x))
		for i, e := range x {
			out[i] = Clone(e)
		}
		return out
	default:
		return v
	}
}

// Merge is shallow (JSONValue.merging): keys in patch replace keys in base, a null deletes;
// a non-object on either side yields patch. object.update uses MergeProps.
func Merge(base, patch any) any {
	b, ok1 := base.(map[string]any)
	p, ok2 := patch.(map[string]any)
	if !ok1 || !ok2 {
		return Clone(patch)
	}
	out := Clone(b).(map[string]any)
	for k, v := range p {
		if v == nil {
			delete(out, k)
		} else {
			out[k] = Clone(v)
		}
	}
	return out
}

// MergeProps preserves independently authored HTML state keys; other props stay shallow.
func MergeProps(typ ObjectType, base, patch map[string]any) map[string]any {
	state, mergingState := patch["state"].(map[string]any)
	if typ != HTML || !mergingState {
		out, _ := Merge(base, patch).(map[string]any)
		return out
	}
	out := make(map[string]any, len(base)+len(patch))
	for key, value := range base {
		if _, replaced := patch[key]; !replaced {
			out[key] = Clone(value)
		}
	}
	for key, value := range patch {
		if key == "state" {
			stored, _ := base["state"].(map[string]any)
			if stored == nil {
				stored = map[string]any{}
			}
			out[key] = Merge(stored, state)
		} else if value != nil {
			out[key] = Clone(value)
		}
	}
	return out
}

// DiagramGraphValue selects authored knowledge independently of the old calls cache.
func DiagramGraphValue(props map[string]any) any {
	if props["kind"] == "graph" {
		knowledge, _ := props["knowledge"].(map[string]any)
		aim, _ := knowledge["aim"].(map[string]any)
		if aim["kind"] != "graph" {
			return nil
		}
		nodes, _ := knowledge["nodes"].([]any)
		for _, value := range nodes {
			node, _ := value.(map[string]any)
			level, ok := node["level"].(float64)
			if !ok || math.IsNaN(level) || math.IsInf(level, 0) || level < 0 || level != math.Trunc(level) || level >= 9223372036854775808.0 {
				return nil
			}
		}
		return knowledge
	}
	return props["graph"]
}

// Int reads an integral JSON number (JSONValue.int: a number with no fractional part).
func Int(v any) (int, bool) {
	f, ok := v.(float64)
	if !ok || f != math.Trunc(f) || math.IsInf(f, 0) {
		return 0, false
	}
	return int(f), true
}

// Equal compares two generic JSON values.
func Equal(a, b any) bool {
	switch x := a.(type) {
	case map[string]any:
		y, ok := b.(map[string]any)
		if !ok || len(x) != len(y) {
			return false
		}
		for k, v := range x {
			w, ok := y[k]
			if !ok || !Equal(v, w) {
				return false
			}
		}
		return true
	case []any:
		y, ok := b.([]any)
		if !ok || len(x) != len(y) {
			return false
		}
		for i := range x {
			if !Equal(x[i], y[i]) {
				return false
			}
		}
		return true
	default:
		return a == b
	}
}
