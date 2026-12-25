package store

import (
	"cmp"
	"encoding/json"
	"fmt"
	"maps"
	"math"
	"slices"
	"sort"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/question"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// Format is the on-disk format Board.snapshot writes. 2 includes tile title bars in frames.
// 3 stores tiles and drawings in one z order instead of separate visual tiers.
const Format = 3

// Snapshot is the serializable board state BoardStore persists (BoardSnapshot in Board.swift).
// Optional parts are nil when absent, so older board files load and are written back as they
// were.
type Snapshot struct {
	// Format is nil in boards saved before tile frames included the title bar (format 1).
	Format   *int
	ID       string
	Root     string
	Revision int
	Objects  []model.Object
	// Filed is each object's JSON as the file holds it (model.Object.WriteFile), in the file's order,
	// in place of Objects: a snapshot taken only to be encoded, by a board that kept them.
	Filed [][]byte
	// Tray is nil when absent (older files); the board always writes it.
	Tray         []model.Mention
	HasTray      bool
	Attention    []Attention
	PromptTarget *PromptTargetState
	FinalAnswers map[string]string
	TurnErrors   map[string]string
	LifecycleSeq map[string]int
	Repo         *RepoRecord
	// Aliases are renamed terminals' old names, alias → tile id (Board.aliases); nil when absent.
	Aliases map[string]string
	// Messages are the peer messages each terminal's integration hasn't acked yet
	// (Board.messages); nil when absent.
	Messages map[string][]Message
	// HTMLMessages are the page messages (canvasKit.send) waiting for each terminal
	// (Board.htmlMessages); nil when absent.
	HTMLMessages map[string][]Message
	// RelaunchedAgents are the terminals whose relaunched agent (agent.restart) hasn't reported
	// yet (Board.relaunchedAgents); nil when absent.
	RelaunchedAgents []string
	// ExitedAgents are the terminals whose message integration exited without its release, so
	// nothing there takes messages until an agent reports again (Board.exitedAgents); nil when
	// absent.
	ExitedAgents []string
	// Unknown holds the file's top-level keys easld doesn't know (written by a newer app), so a
	// board easld rewrites keeps them.
	Unknown map[string]any
}

// MigrateFormat upgrades stored geometry and stacking without recording object edits.
// It only changes value fields, leaving object props and other shared state untouched.
func (s *Snapshot) MigrateFormat() {
	previous := 1
	if s.Format != nil {
		previous = *s.Format
	}
	if previous >= Format {
		return
	}
	if previous < 2 {
		for i := range s.Objects {
			if s.Objects[i].Type.IsTile() {
				s.Objects[i].Frame.H += route.TileTitleHeight
			}
		}
	}
	if previous < 3 {
		tier := func(t model.ObjectType) int {
			if t == model.Group {
				return 0
			}
			if t.IsTile() {
				return 1
			}
			return 2
		}
		sort.Slice(s.Objects, func(i, j int) bool {
			a, b := s.Objects[i], s.Objects[j]
			if x, y := tier(a.Type), tier(b.Type); x != y {
				return x < y
			}
			if a.Z != b.Z {
				return a.Z < b.Z
			}
			return a.ID < b.ID
		})
		for i := range s.Objects {
			s.Objects[i].Z = float64(i + 1)
		}
	}
	format := Format
	s.Format = &format
}

// snapshotKeys are the top-level keys of BoardSnapshot.
var snapshotKeys = map[string]bool{
	"format": true, "id": true, "root": true, "revision": true, "objects": true, "tray": true, "attention": true,
	"promptTarget": true, "finalAnswers": true, "turnErrors": true, "lifecycleSeq": true, "repo": true, "aliases": true,
	"messages": true, "htmlMessages": true, "relaunchedAgents": true, "exitedAgents": true,
}

// Message is an out-of-band agent.prompt queued for a terminal (AgentMessage), saved with the
// board until its integration acks it.
type Message struct {
	ID   string
	Text string
	// From is the sending terminal; "" for a script.
	From string
	// Label is a script's sender label (`from`); set, the message is the user's even with a
	// caller.
	Label string
	// When is "now" or "next-turn".
	When string
	// Mentions are the board objects the sender attached, as a hand-off's.
	Mentions []model.Mention
	QueuedAt time.Time
	// HTML is the sending HTML tile (canvasKit.send); "" unless a page sent it.
	HTML string
	// MayStartTurn is a page message's native turn decision; nil (an older file) or false
	// never starts a turn.
	MayStartTurn *bool
	// NoticeAcknowledged: a page message's wake notice was consumed; its payload stays queued.
	NoticeAcknowledged bool
}

// Attribution is `agent` when a terminal sent the message, `html` when a page did, `user` for a
// script.
func (m Message) Attribution() string {
	if m.HTML != "" {
		return "html"
	}
	if m.From == "" {
		return "user"
	}
	return "agent"
}

// RetainedBytes is what the board file stores for m (HtmlSendBudget.retainedBytes).
func (m Message) RetainedBytes() int {
	data, err := swiftjson.Encode(m.json(func(t time.Time) any { return model.FileTime(t) }), false, true)
	if err != nil {
		return math.MaxInt
	}
	return len(data)
}

func (m Message) json(timeOf func(time.Time) any) map[string]any {
	mentions := make([]any, len(m.Mentions))
	for i, men := range m.Mentions {
		mentions[i] = men.FileJSON()
	}
	out := map[string]any{"id": m.ID, "text": m.Text, "when": m.When, "mentions": mentions, "queuedAt": timeOf(m.QueuedAt)}
	if m.From != "" {
		out["from"] = m.From
	}
	if m.Label != "" {
		out["label"] = m.Label
	}
	if m.HTML != "" {
		out["html"] = m.HTML
		out["noticeAcknowledged"] = m.NoticeAcknowledged
		if m.MayStartTurn != nil {
			out["mayStartTurn"] = *m.MayStartTurn
		}
	}
	return out
}

// Attention is an agent's "look here" marker on one object (Attention.swift).
type Attention struct {
	Object   string
	Message  *string
	RaisedBy *string
	RaisedAt time.Time
	// Stamp is the wire raisedAt, set when the marker is raised. The board file keeps RaisedAt;
	// a load derives Stamp from it when this is empty.
	Stamp string
	// EarlierTurn: its agent has started a later turn since; nil while the raising turn is current.
	EarlierTurn *bool
}

// PromptTargetState is what the prompt target rule remembers (PromptTarget.State).
type PromptTargetState struct {
	FocusOrder []string
	Chosen     string // "" for none
}

// RepoRecord is the repository a board is for and the worktrees it has seen (RepoBoards.swift).
type RepoRecord struct {
	CommonDir string
	Worktrees []WorktreeRecord
	// Merged: legacy per-branch boards merged into this one; nil when absent.
	Merged []string
}

type WorktreeRecord struct {
	Path   string
	Branch *string
	Region string // "" for none
}

// --- encoding ---

func (a Attention) json(timeOf func(time.Time) any) map[string]any {
	m := map[string]any{"object": a.Object, "raisedAt": timeOf(a.RaisedAt)}
	if a.Message != nil {
		m["message"] = *a.Message
	}
	if a.RaisedBy != nil {
		m["raisedBy"] = *a.RaisedBy
	}
	if a.EarlierTurn != nil {
		m["earlierTurn"] = *a.EarlierTurn
	}
	return m
}

func (p PromptTargetState) json() map[string]any {
	order := make([]any, len(p.FocusOrder))
	for i, id := range p.FocusOrder {
		order[i] = id
	}
	m := map[string]any{"focusOrder": order}
	if p.Chosen != "" {
		m["chosen"] = p.Chosen
	}
	return m
}

func (r RepoRecord) json() map[string]any {
	worktrees := make([]any, len(r.Worktrees))
	for i, w := range r.Worktrees {
		e := map[string]any{"path": w.Path}
		if w.Branch != nil {
			e["branch"] = *w.Branch
		}
		if w.Region != "" {
			e["region"] = w.Region
		}
		worktrees[i] = e
	}
	m := map[string]any{"commonDir": r.CommonDir, "worktrees": worktrees}
	if r.Merged != nil {
		merged := make([]any, len(r.Merged))
		for i, id := range r.Merged {
			merged[i] = id
		}
		m["merged"] = merged
	}
	return m
}

// JSON is the snapshot as the board file holds it (dates ISO 8601), unknown keys included.
func (s *Snapshot) JSON() map[string]any {
	objects := make([]any, len(s.Objects))
	for i, o := range s.Objects {
		objects[i] = o.FileJSON()
	}
	m := s.document()
	m["objects"] = objects
	return m
}

// document is the snapshot's JSON but for its objects.
func (s *Snapshot) document() map[string]any {
	file := func(t time.Time) any { return model.FileTime(t) }
	m := make(map[string]any, len(snapshotKeys)+len(s.Unknown))
	for k, v := range s.Unknown {
		m[k] = v
	}
	m["id"], m["root"], m["revision"] = s.ID, s.Root, float64(s.Revision)
	if s.Format != nil {
		m["format"] = float64(*s.Format)
	}
	if s.HasTray {
		tray := make([]any, len(s.Tray))
		for i, t := range s.Tray {
			tray[i] = t.FileJSON()
		}
		m["tray"] = tray
	}
	if s.Attention != nil {
		list := make([]any, len(s.Attention))
		for i, a := range s.Attention {
			list[i] = a.json(file)
		}
		m["attention"] = list
	}
	if s.PromptTarget != nil {
		m["promptTarget"] = s.PromptTarget.json()
	}
	if s.FinalAnswers != nil {
		m["finalAnswers"] = stringMap(s.FinalAnswers)
	}
	if s.TurnErrors != nil {
		m["turnErrors"] = stringMap(s.TurnErrors)
	}
	if s.LifecycleSeq != nil {
		seq := map[string]any{}
		for k, v := range s.LifecycleSeq {
			seq[k] = float64(v)
		}
		m["lifecycleSeq"] = seq
	}
	if s.Repo != nil {
		m["repo"] = s.Repo.json()
	}
	if s.Aliases != nil {
		m["aliases"] = stringMap(s.Aliases)
	}
	if s.Messages != nil {
		m["messages"] = queuesJSON(s.Messages, file)
	}
	if s.HTMLMessages != nil {
		m["htmlMessages"] = queuesJSON(s.HTMLMessages, file)
	}
	if s.RelaunchedAgents != nil {
		m["relaunchedAgents"] = tilesJSON(s.RelaunchedAgents)
	}
	if s.ExitedAgents != nil {
		m["exitedAgents"] = tilesJSON(s.ExitedAgents)
	}
	return m
}

func stringMap(in map[string]string) map[string]any {
	out := make(map[string]any, len(in))
	for k, v := range in {
		out[k] = v
	}
	return out
}

// Encode is the board file's bytes, as BoardStore.encoder writes them (sortedKeys, ISO 8601);
// a swiftjson.NonFinite error when a number is NaN or infinite.
func (s *Snapshot) Encode() ([]byte, error) {
	m := s.document()
	// The objects are written from the snapshot's own: Board.Snapshot copies each one's props,
	// so they need not be copied again to be encoded. They sit among the other keys, sorted.
	m["objects"] = nil
	keys := slices.Sorted(maps.Keys(m))
	if s.Filed != nil {
		return s.encodeFiled(m, keys)
	}
	return swiftjson.EncodeCompact(func(w *swiftjson.Writer) {
		w.BeginObject()
		for _, k := range keys {
			w.Key(k)
			if k != "objects" {
				w.Any(m[k])
				continue
			}
			w.BeginArray()
			for _, o := range s.Objects {
				o.WriteFile(w)
			}
			w.EndArray()
		}
		w.EndObject()
	})
}

// encodeFiled is Encode of the document m, whose sorted keys are keys, its objects as Filed has them.
func (s *Snapshot) encodeFiled(m map[string]any, keys []string) ([]byte, error) {
	size := 4 << 10
	for _, object := range s.Filed {
		size += len(object) + 1
	}
	out := make([]byte, 0, size)
	for i, k := range keys {
		out = append(out, "{,"[min(i, 1)])
		name, err := swiftjson.Encode(k, false, true)
		if err != nil {
			return nil, err
		}
		out = append(append(out, name...), ':')
		if k != "objects" {
			value, err := swiftjson.Encode(m[k], false, true)
			if err != nil {
				return nil, err
			}
			out = append(out, value...)
			continue
		}
		out = append(out, '[')
		for i, object := range s.Filed {
			if i > 0 {
				out = append(out, ',')
			}
			out = append(out, object...)
		}
		out = append(out, ']')
	}
	return append(out, '}'), nil
}

// --- decoding ---

// decodeError mirrors a failed Codable decode: the whole snapshot is unreadable.
func decodeError(format string, args ...any) error {
	return fmt.Errorf("board file: "+format, args...)
}

// DecodeSnapshot reads a board file as BoardStore.decoder does: every required field present
// with its type, or the whole file is unreadable.
func DecodeSnapshot(data []byte) (*Snapshot, error) {
	var raw any
	if err := json.Unmarshal(data, &raw); err != nil {
		return nil, err
	}
	return decodeSnapshot(raw)
}

// decodeSnapshot is DecodeSnapshot of raw, the board file decoded as encoding/json decodes it.
func decodeSnapshot(raw any) (*Snapshot, error) {
	m, ok := raw.(map[string]any)
	if !ok {
		return nil, decodeError("not an object")
	}
	s := &Snapshot{}
	for k, v := range m {
		if !snapshotKeys[k] {
			if s.Unknown == nil {
				s.Unknown = map[string]any{}
			}
			s.Unknown[k] = v
		}
	}
	if v, present := m["format"]; present && v != nil {
		f, ok := intOf(v)
		if !ok {
			return nil, decodeError("format is not an integer")
		}
		s.Format = &f
	}
	if s.ID, ok = m["id"].(string); !ok {
		return nil, decodeError("missing id")
	}
	if s.Root, ok = m["root"].(string); !ok {
		return nil, decodeError("missing root")
	}
	if s.Revision, ok = intOf(m["revision"]); !ok {
		return nil, decodeError("missing revision")
	}
	list, ok := m["objects"].([]any)
	if !ok {
		return nil, decodeError("missing objects")
	}
	for i, v := range list {
		o, err := decodeObject(v)
		if err != nil {
			return nil, decodeError("objects[%d]: %v", i, err)
		}
		if o.Type == model.Question {
			o.Props = question.Normalize(o.Props)
		}
		s.Objects = append(s.Objects, o)
	}
	if v, present := m["tray"]; present && v != nil {
		items, ok := v.([]any)
		if !ok {
			return nil, decodeError("tray is not an array")
		}
		s.HasTray = true
		s.Tray = []model.Mention{}
		for i, item := range items {
			men, err := decodeMention(item)
			if err != nil {
				return nil, decodeError("tray[%d]: %v", i, err)
			}
			s.Tray = append(s.Tray, men)
		}
	}
	if v, present := m["attention"]; present && v != nil {
		items, ok := v.([]any)
		if !ok {
			return nil, decodeError("attention is not an array")
		}
		s.Attention = []Attention{}
		for i, item := range items {
			a, err := decodeAttention(item)
			if err != nil {
				return nil, decodeError("attention[%d]: %v", i, err)
			}
			s.Attention = append(s.Attention, a)
		}
	}
	if v, present := m["promptTarget"]; present && v != nil {
		p, ok := v.(map[string]any)
		order, ok2 := p["focusOrder"].([]any)
		if !ok || !ok2 {
			return nil, decodeError("promptTarget needs focusOrder")
		}
		state := &PromptTargetState{FocusOrder: []string{}}
		for _, id := range order {
			sid, ok := id.(string)
			if !ok {
				return nil, decodeError("promptTarget.focusOrder holds a non-string")
			}
			state.FocusOrder = append(state.FocusOrder, sid)
		}
		if c, present := p["chosen"]; present && c != nil {
			if state.Chosen, ok = c.(string); !ok {
				return nil, decodeError("promptTarget.chosen is not a string")
			}
		}
		s.PromptTarget = state
	}
	var err error
	if s.FinalAnswers, err = decodeStringMap(m, "finalAnswers"); err != nil {
		return nil, err
	}
	if s.TurnErrors, err = decodeStringMap(m, "turnErrors"); err != nil {
		return nil, err
	}
	if v, present := m["lifecycleSeq"]; present && v != nil {
		seq, ok := v.(map[string]any)
		if !ok {
			return nil, decodeError("lifecycleSeq is not an object")
		}
		s.LifecycleSeq = map[string]int{}
		for k, x := range seq {
			n, ok := intOf(x)
			if !ok {
				return nil, decodeError("lifecycleSeq.%s is not an integer", k)
			}
			s.LifecycleSeq[k] = n
		}
	}
	if v, present := m["repo"]; present && v != nil {
		r, err := decodeRepo(v)
		if err != nil {
			return nil, err
		}
		s.Repo = r
	}
	if s.Aliases, err = decodeStringMap(m, "aliases"); err != nil {
		return nil, err
	}
	if s.Messages, err = decodeQueues(m, "messages"); err != nil {
		return nil, err
	}
	if s.HTMLMessages, err = decodeQueues(m, "htmlMessages"); err != nil {
		return nil, err
	}
	if s.RelaunchedAgents, err = decodeTiles(m, "relaunchedAgents"); err != nil {
		return nil, err
	}
	if s.ExitedAgents, err = decodeTiles(m, "exitedAgents"); err != nil {
		return nil, err
	}
	return s, nil
}

func tilesJSON(tiles []string) []any {
	items := make([]any, len(tiles))
	for i, tile := range tiles {
		items[i] = tile
	}
	return items
}

// decodeTiles is the list of tile ids at key, nil when absent.
func decodeTiles(m map[string]any, key string) ([]string, error) {
	v, present := m[key]
	if !present || v == nil {
		return nil, nil
	}
	items, ok := v.([]any)
	if !ok {
		return nil, decodeError("%s is not an array", key)
	}
	tiles := []string{}
	for i, x := range items {
		tile, ok := x.(string)
		if !ok {
			return nil, decodeError("%s[%d] is not a string", key, i)
		}
		tiles = append(tiles, tile)
	}
	return tiles, nil
}

func queuesJSON(queues map[string][]Message, timeOf func(time.Time) any) map[string]any {
	out := make(map[string]any, len(queues))
	for tile, waiting := range queues {
		list := make([]any, len(waiting))
		for i, message := range waiting {
			list[i] = message.json(timeOf)
		}
		out[tile] = list
	}
	return out
}

// decodeQueues is the message queues under key, by terminal; nil when absent.
func decodeQueues(m map[string]any, key string) (map[string][]Message, error) {
	v, present := m[key]
	if !present || v == nil {
		return nil, nil
	}
	queues, ok := v.(map[string]any)
	if !ok {
		return nil, decodeError("%s is not an object", key)
	}
	out := map[string][]Message{}
	for tile, x := range queues {
		items, ok := x.([]any)
		if !ok {
			return nil, decodeError("%s.%s is not an array", key, tile)
		}
		out[tile] = []Message{}
		for i, item := range items {
			// A page row with an empty origin is malformed: dropped, never read as ordinary.
			if row, _ := item.(map[string]any); row["html"] == "" {
				continue
			}
			message, err := decodeMessage(item)
			if err != nil {
				return nil, decodeError("%s.%s[%d]: %v", key, tile, i, err)
			}
			out[tile] = append(out[tile], message)
		}
	}
	return out, nil
}

func decodeMessage(v any) (Message, error) {
	m, ok := v.(map[string]any)
	if !ok {
		return Message{}, fmt.Errorf("not an object")
	}
	message := Message{}
	if message.ID, ok = m["id"].(string); !ok {
		return message, fmt.Errorf("missing id")
	}
	if message.Text, ok = m["text"].(string); !ok {
		return message, fmt.Errorf("missing text")
	}
	if message.When, _ = m["when"].(string); message.When != "now" && message.When != "next-turn" {
		return message, fmt.Errorf("when is not now or next-turn")
	}
	if message.QueuedAt, ok = decodeTime(m["queuedAt"]); !ok {
		return message, fmt.Errorf("queuedAt is not an ISO 8601 date")
	}
	for _, key := range []string{"from", "label", "html"} {
		if x, present := m[key]; present && x != nil {
			if _, ok := x.(string); !ok {
				return message, fmt.Errorf("%s is not a string", key)
			}
		}
	}
	for _, key := range []string{"mayStartTurn", "noticeAcknowledged"} {
		if x, present := m[key]; present && x != nil {
			if _, ok := x.(bool); !ok {
				return message, fmt.Errorf("%s is not a boolean", key)
			}
		}
	}
	message.From, _ = m["from"].(string)
	message.Label, _ = m["label"].(string)
	message.HTML, _ = m["html"].(string)
	if may, ok := m["mayStartTurn"].(bool); ok {
		message.MayStartTurn = &may
	}
	message.NoticeAcknowledged, _ = m["noticeAcknowledged"].(bool)
	list, ok := m["mentions"].([]any)
	if !ok {
		return message, fmt.Errorf("missing mentions")
	}
	message.Mentions = []model.Mention{}
	for i, item := range list {
		men, err := decodeMention(item)
		if err != nil {
			return message, fmt.Errorf("mentions[%d]: %v", i, err)
		}
		message.Mentions = append(message.Mentions, men)
	}
	return message, nil
}

func decodeStringMap(m map[string]any, key string) (map[string]string, error) {
	v, present := m[key]
	if !present || v == nil {
		return nil, nil
	}
	obj, ok := v.(map[string]any)
	if !ok {
		return nil, decodeError("%s is not an object", key)
	}
	out := map[string]string{}
	for k, x := range obj {
		s, ok := x.(string)
		if !ok {
			return nil, decodeError("%s.%s is not a string", key, k)
		}
		out[k] = s
	}
	return out, nil
}

// intOf decodes an Int as JSONDecoder does: a number with no fractional part, that an int holds
// (Int(exactly:)), never one a conversion would wrap, as past 2^63 (2^31 where an int is 32 bits).
func intOf(v any) (int, bool) {
	f, ok := v.(float64)
	if !ok || f < math.MinInt || f >= -math.MinInt {
		return 0, false
	}
	return model.Int(f)
}

func decodeTime(v any) (time.Time, bool) {
	s, ok := v.(string)
	if !ok {
		return time.Time{}, false
	}
	t, err := time.Parse(time.RFC3339, s)
	return t, err == nil
}

func decodeObject(v any) (model.Object, error) {
	m, ok := v.(map[string]any)
	if !ok {
		return model.Object{}, fmt.Errorf("not an object")
	}
	if _, ok := m["id"].(string); !ok {
		return model.Object{}, fmt.Errorf("missing id")
	}
	typ, _ := m["type"].(string)
	if _, ok := model.ParseObjectType(typ); !ok {
		return model.Object{}, fmt.Errorf("unknown type %q", typ)
	}
	frame, ok := m["frame"].(map[string]any)
	if !ok {
		return model.Object{}, fmt.Errorf("missing frame")
	}
	for _, k := range []string{"x", "y", "w", "h"} {
		if _, ok := frame[k].(float64); !ok {
			return model.Object{}, fmt.Errorf("frame.%s is not a number", k)
		}
	}
	if _, ok := m["z"].(float64); !ok {
		return model.Object{}, fmt.Errorf("missing z")
	}
	if _, ok := intOf(m["rev"]); !ok {
		return model.Object{}, fmt.Errorf("missing rev")
	}
	if p, present := m["parent"]; present && p != nil {
		if _, ok := p.(string); !ok {
			return model.Object{}, fmt.Errorf("parent is not a string")
		}
	}
	if err := checkActor(m["createdBy"]); err != nil {
		return model.Object{}, fmt.Errorf("createdBy: %v", err)
	}
	if u, present := m["updatedBy"]; present && u != nil {
		if err := checkActor(u); err != nil {
			return model.Object{}, fmt.Errorf("updatedBy: %v", err)
		}
	}
	for _, k := range []string{"createdAt", "updatedAt"} {
		if _, ok := decodeTime(m[k]); !ok {
			return model.Object{}, fmt.Errorf("%s is not an ISO 8601 date", k)
		}
	}
	if value, present := m["contentUpdatedAt"]; present && value != nil {
		if _, ok := decodeTime(value); !ok {
			return model.Object{}, fmt.Errorf("contentUpdatedAt is not an ISO 8601 date")
		}
	}
	if value, present := m["contentRev"]; present && value != nil {
		if rev, ok := intOf(value); !ok || value != float64(rev) {
			return model.Object{}, fmt.Errorf("contentRev is not an integer")
		}
	}
	if _, present := m["props"]; !present {
		return model.Object{}, fmt.Errorf("missing props")
	}
	o, err := model.ObjectFromJSON(m)
	if err != nil {
		return o, err
	}
	for k, v := range m {
		if !model.ObjectKeys[k] {
			if o.Unknown == nil {
				o.Unknown = map[string]any{}
			}
			o.Unknown[k] = v
		}
	}
	return o, nil
}

func checkActor(v any) error {
	m, ok := v.(map[string]any)
	if !ok {
		return fmt.Errorf("not an object")
	}
	kind, ok := m["kind"].(string)
	if !ok {
		return fmt.Errorf("missing kind")
	}
	if kind == "agent" {
		if _, ok := m["tile"].(string); !ok {
			return fmt.Errorf("agent without tile")
		}
	}
	return nil
}

var mentionKinds = map[string]bool{"object": true, "code": true, "dom": true, "terminal": true, "group": true, "image": true, "note": true, "console": true}

func decodeMention(v any) (model.Mention, error) {
	m, ok := v.(map[string]any)
	if !ok {
		return model.Mention{}, fmt.Errorf("not an object")
	}
	target, ok := m["target"].(map[string]any)
	if !ok {
		return model.Mention{}, fmt.Errorf("missing target")
	}
	if kind, _ := target["kind"].(string); !mentionKinds[kind] {
		return model.Mention{}, fmt.Errorf("unknown mention kind %v", target["kind"])
	}
	if _, ok := m["label"].(string); !ok {
		return model.Mention{}, fmt.Errorf("missing label")
	}
	if _, ok := decodeTime(m["stagedAt"]); !ok {
		return model.Mention{}, fmt.Errorf("stagedAt is not an ISO 8601 date")
	}
	men, ok := model.MentionFromJSON(m)
	if !ok {
		return men, fmt.Errorf("missing id")
	}
	return men, nil
}

func decodeAttention(v any) (Attention, error) {
	m, ok := v.(map[string]any)
	if !ok {
		return Attention{}, fmt.Errorf("not an object")
	}
	a := Attention{}
	if a.Object, ok = m["object"].(string); !ok {
		return a, fmt.Errorf("missing object")
	}
	if a.RaisedAt, ok = decodeTime(m["raisedAt"]); !ok {
		return a, fmt.Errorf("raisedAt is not an ISO 8601 date")
	}
	if s, ok := m["message"].(string); ok {
		a.Message = &s
	}
	if s, ok := m["raisedBy"].(string); ok {
		a.RaisedBy = &s
	}
	if b, ok := m["earlierTurn"].(bool); ok {
		a.EarlierTurn = &b
	}
	return a, nil
}

func decodeRepo(v any) (*RepoRecord, error) {
	m, ok := v.(map[string]any)
	if !ok {
		return nil, decodeError("repo is not an object")
	}
	r := &RepoRecord{Worktrees: []WorktreeRecord{}}
	if r.CommonDir, ok = m["commonDir"].(string); !ok {
		return nil, decodeError("repo needs commonDir")
	}
	list, ok := m["worktrees"].([]any)
	if !ok {
		return nil, decodeError("repo needs worktrees")
	}
	for _, item := range list {
		w, ok := item.(map[string]any)
		path, ok2 := w["path"].(string)
		if !ok || !ok2 {
			return nil, decodeError("repo worktree needs path")
		}
		rec := WorktreeRecord{Path: path}
		if b, ok := w["branch"].(string); ok {
			rec.Branch = &b
		}
		rec.Region, _ = w["region"].(string)
		r.Worktrees = append(r.Worktrees, rec)
	}
	// The app's `[BoardID]?` reads a null list as none, but no element that isn't a board id, null
	// included: such a board is refused, not read as one without it and written back so.
	if v, present := m["merged"]; present && v != nil {
		items, ok := v.([]any)
		if !ok {
			return nil, decodeError("repo.merged is not an array")
		}
		r.Merged = make([]string, len(items))
		for i, x := range items {
			if r.Merged[i], ok = x.(string); !ok {
				return nil, decodeError("repo.merged[%d] isn't a board id: the app's [BoardID] decodes nothing else there, null included", i)
			}
		}
	}
	return r, nil
}

// SortObjects orders objects as Board.snapshot does: by z (ties by id, so files are stable;
// objects equal in both keep their order). It sorts positions and then moves each object once:
// objects are big enough that sorting them in place spends its time copying them.
func SortObjects(list []model.Object) {
	order := make([]int32, len(list))
	for i := range order {
		order[i] = int32(i)
	}
	slices.SortFunc(order, func(i, j int32) int {
		return cmp.Or(cmp.Compare(list[i].Z, list[j].Z), cmp.Compare(list[i].ID, list[j].ID), cmp.Compare(i, j))
	})
	// list[k] becomes the object that was at order[k]: follow each cycle of that permutation.
	for start := range order {
		if int(order[start]) == start {
			continue
		}
		first := list[start]
		k := start
		for int(order[k]) != start {
			list[k] = list[order[k]]
			next := int(order[k])
			order[k] = int32(k)
			k = next
		}
		list[k] = first
		order[k] = int32(k)
	}
}
