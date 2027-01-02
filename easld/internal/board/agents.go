package board

import (
	"bytes"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

// NotifyingVia is props.lifecycle.via of a lifecycle that comes from terminal notifications.
const NotifyingVia = "notifications"

var turnEndedAtPattern = regexp.MustCompile(`^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,9})?Z$`)

func lifecycleOf(o model.Object) map[string]any {
	lc, _ := o.Props["lifecycle"].(map[string]any)
	return lc
}

// LifecycleState is a terminal's lifecycle state, "" when it has none.
func LifecycleState(o model.Object) string {
	s, _ := lifecycleOf(o)["state"].(string)
	return s
}

// NotifyingReports: the terminal's lifecycle comes from its program's notifications.
func NotifyingReports(o model.Object) bool { return lifecycleOf(o)["via"] == NotifyingVia }

// RunsAgent: an agent runs in the terminal (PromptTarget.runsAgent).
func RunsAgent(o model.Object) bool {
	agent, _ := o.Props["agent"].(map[string]any)
	_, hasKind := agent["kind"].(string)
	return LifecycleState(o) != "" && hasKind
}

const managedOMP = "omp-managed"

// ManagedAttach identifies the supervisor's viewer even between owner launches.
func ManagedAttach(o model.Object) bool {
	agent, _ := o.Props["agent"].(map[string]any)
	return agent["kind"] == managedOMP || OwnerViewerCommand(o)
}

// OwnerViewerCommand is the exact configured command that can safely be restarted as a viewer.
func OwnerViewerCommand(o model.Object) bool {
	words, _ := o.Props["command"].([]any)
	if len(words) != 4 || words[1] != "owner" || words[2] != "attach" && words[2] != "terminal" {
		return false
	}
	command, _ := words[0].(string)
	return filepath.Base(command) == "tstack-v2"
}

// ManagedLeaseExpired is checked before routing to a disappeared owner, even when its viewer lives.
func ManagedLeaseExpired(o model.Object, now time.Time) bool {
	agent, _ := o.Props["agent"].(map[string]any)
	until, _ := jsonInt(agent["leaseUntil"])
	return agent["kind"] == managedOMP && int64(until) <= now.Unix()
}

// Drains: the terminal's agent integration takes staged mentions with its next prompt.
func Drains(o model.Object) bool {
	agent, _ := o.Props["agent"].(map[string]any)
	return RunsAgent(o) && !NotifyingReports(o) &&
		(agent["kind"] != managedOMP || agent["terminalInput"] == true && !ManagedLeaseExpired(o, time.Now()))
}

func isLifecycleState(s string) bool {
	for _, x := range model.LifecycleStates {
		if x == s {
			return true
		}
	}
	return false
}

// Report is an agent.report's params.
type Report struct {
	Tile, Kind, State string
	Message           *string
	Seq               *int
	Source            string // "" for none
	Call              *string
	Final             *string
	Serial            bool
	Error             *string
	TurnOutcome       string
	TurnEndedAt       *string
	// Protocol is the integration's protocol version (props.agent.protocol; 1 takes out-of-band
	// messages, TakesMessages); nil or 0 says none.
	Protocol *int
	// Draft and Pid are what only the running agent knows (its unsent input, its process): a
	// report keeps them in props.agent, a report without them removes them.
	Draft         *bool
	Pid           *int
	Lease         int
	TerminalInput bool
}

// ReportLifecycle applies lifecycle reports in sequence, including approvals, final answers,
// and failed dispatched requests. Outcome-aware failures persist until an explicit success.
func (b *Board) ReportLifecycle(r Report) error {
	terminal, err := b.Object(r.Tile)
	if err != nil {
		return err
	}
	if terminal.Type != model.Terminal {
		return InvalidParams("%s is not a terminal tile", r.Tile)
	}
	if r.Final != nil && r.State != "idle" {
		return InvalidParams("final comes only with state idle: the answer of the turn that just ended")
	}
	switch r.TurnOutcome {
	case "":
		if r.Error != nil && r.State != "idle" {
			return InvalidParams("error comes only with state idle unless turnOutcome is error")
		}
	case "error":
		if r.Error == nil || strings.TrimSpace(*r.Error) == "" {
			return InvalidParams("turnOutcome error requires a nonblank error")
		}
	case "success", "aborted":
		if r.Error != nil {
			return InvalidParams("error is forbidden with turnOutcome %s", r.TurnOutcome)
		}
	default:
		return InvalidParams("unknown turnOutcome")
	}
	endedAt := ""
	if r.TurnEndedAt != nil {
		if r.TurnOutcome == "" {
			return InvalidParams("turnEndedAt requires turnOutcome")
		}
		stamp, err := time.Parse(time.RFC3339Nano, *r.TurnEndedAt)
		if err != nil || !turnEndedAtPattern.MatchString(*r.TurnEndedAt) {
			return InvalidParams("turnEndedAt must be a UTC RFC3339 timestamp")
		}
		endedAt = stamp.UTC().Format(time.RFC3339Nano)
	}
	newLease := false
	if r.Kind == managedOMP {
		if r.Lease <= 0 {
			return InvalidParams("omp-managed needs a lease")
		}
		key := managedLeaseKey(r.Tile)
		agent, _ := terminal.Props["agent"].(map[string]any)
		current, _ := jsonInt(agent["lease"])
		if current != r.Lease {
			if r.Lease <= b.lifecycleSeq[key] {
				return InvalidParams("omp-managed lease was retired or replaced")
			}
			if agent["kind"] == managedOMP {
				if err := b.ReleaseAgent(r.Tile); err != nil {
					return err
				}
				terminal = b.objects[r.Tile]
			}
			keep(b, b.lifecycleSeq, key)
			b.lifecycleSeq[key] = r.Lease
			newLease = true
		}
	}
	source := r.Source
	if source == "" {
		source = r.Kind
	}
	key := r.Tile + "|" + source
	if r.Seq != nil {
		if last, ok := b.lifecycleSeq[key]; ok && *r.Seq <= last && !newLease {
			if r.State == "working" && r.Call != nil {
				b.resolveApproval(r.Tile, *r.Call)
			}
			return nil
		}
		keep(b, b.lifecycleSeq, key)
		b.lifecycleSeq[key] = *r.Seq
	}
	before, _ := terminal.Props["agent"].(map[string]any)
	outcomes := r.TurnOutcome != "" || r.Protocol != nil && *r.Protocol >= 4
	state, message := r.State, r.Message
	switch {
	case state == "blocked" && r.Call != nil:
		keep(b, b.pendingApprovals, r.Tile)
		if r.Serial {
			b.pendingApprovals[r.Tile] = nil
		}
		b.pendingApprovals[r.Tile] = append(b.pendingApprovals[r.Tile], approval{*r.Call, message})
	case state == "working" && r.Call != nil:
		b.resolveApproval(r.Tile, *r.Call)
	case state == "blocked":
	default:
		forget(b, b.pendingApprovals, r.Tile)
	}
	if waiting := b.pendingApprovals[r.Tile]; len(waiting) > 0 {
		state, message = "blocked", waiting[0].message
	}
	if state == "working" {
		forget(b, b.seenSinceWorking, r.Tile)
		previous := LifecycleState(terminal)
		if previous != "working" && previous != "blocked" {
			b.agentStartedTurn(r.Tile)
			keep(b, b.finalAnswers, r.Tile)
			delete(b.finalAnswers, r.Tile)
			if !outcomes {
				keep(b, b.turnErrors, r.Tile)
				delete(b.turnErrors, r.Tile)
			}
		}
	}
	if state == "idle" && r.Final != nil && strings.TrimSpace(*r.Final) != "" {
		keep(b, b.finalAnswers, r.Tile)
		b.finalAnswers[r.Tile] = *r.Final
	}
	was := lifecycleOf(terminal)
	failed, _ := was["error"].(string)
	count, _ := TruncInt(was["errorCount"])
	since, _ := was["errorSince"].(string)
	if failed != "" && count < 1 {
		count = 1
	}
	if failed != "" && since == "" {
		since = time.Now().UTC().Format(time.RFC3339Nano)
	}
	if !outcomes && state != "idle" && state != "unknown" || r.TurnOutcome == "success" {
		failed, count, since = "", 0, ""
	}
	reportedError := ""
	if r.Error != nil {
		reportedError = boundedTurnError(*r.Error)
	}
	if r.TurnOutcome == "error" || !outcomes && state == "idle" && reportedError != "" {
		if r.TurnOutcome == "" {
			count, since = 0, ""
		}
		failed = reportedError
		count++
		if since == "" {
			since = endedAt
			if since == "" {
				since = time.Now().UTC().Format(time.RFC3339Nano)
			}
		}
		if message == nil && (state == "idle" || state == "unknown") {
			message = &failed
		}
	}
	switch r.TurnOutcome {
	case "success":
		keep(b, b.turnErrors, r.Tile)
		delete(b.turnErrors, r.Tile)
	case "aborted":
		keep(b, b.turnErrors, r.Tile)
		b.turnErrors[r.Tile] = "interrupted"
	default:
		if reportedError != "" {
			keep(b, b.turnErrors, r.Tile)
			b.turnErrors[r.Tile] = reportedError
		}
	}
	wasDone := LifecycleState(terminal) == "done"
	effective := state
	if failed != "" {
		if state == "idle" || state == "unknown" {
			effective = "idle"
		}
	} else if b.turnErrors[r.Tile] == "" && !b.seenSinceWorking[r.Tile] && (state == "idle" && wasWorking(terminal) || state == "unknown" && wasDone) {
		effective = "done"
	}
	lifecycle := map[string]any{"state": effective, "seen": b.seenSinceWorking[r.Tile]}
	if message != nil {
		lifecycle["message"] = *message
	} else if (effective == "done" && wasDone || failed != "" && was["state"] == "idle" && (state == "idle" || state == "unknown")) && was["message"] != nil {
		lifecycle["message"] = was["message"]
	} else if failed != "" && (state == "idle" || state == "unknown") {
		lifecycle["message"] = failed
	}
	if failed != "" {
		lifecycle["error"] = failed
		lifecycle["errorCount"] = float64(count)
		lifecycle["errorSince"] = since
	}
	if state == "unknown" {
		lifecycle["via"] = NotifyingVia
	}
	var version any
	if r.Protocol != nil && *r.Protocol > 0 {
		version = float64(*r.Protocol)
	}
	patch := r.agentPatch()
	patch["protocol"] = version
	agent, _ := model.Merge(orEmpty(terminal.Props["agent"]), patch).(map[string]any)
	if _, err := b.Update(r.Tile, nil, nil, nil, map[string]any{"lifecycle": lifecycle, "agent": agent}, r.Tile, ""); err != nil {
		return err
	}
	forget(b, b.relaunchedAgents, r.Tile)
	keep(b, b.exitedAgents, r.Tile)
	delete(b.exitedAgents, r.Tile)
	if took, _ := TruncInt(before["protocol"]); took >= 1 && (before["kind"] != r.Kind || version == nil) {
		b.endAgentSession(r.Tile)
	}
	b.emit(EventAgentLifecycle, map[string]any{"tile": r.Tile, "lifecycle": model.Clone(lifecycle)})
	b.ComposerAgentReported(r.Tile, state, time.Now())
	return nil
}

func orEmpty(v any) any {
	if v == nil {
		return map[string]any{}
	}
	return v
}

// agentPatch is what a report merges into props.agent: its kind, and its draft and pid, removed
// when the report doesn't say them.
func (r Report) agentPatch() map[string]any {
	patch := map[string]any{"kind": r.Kind, "draft": nil, "pid": nil, "lease": nil, "leaseUntil": nil, "terminalInput": nil}
	if r.Kind == managedOMP {
		patch["lease"] = float64(r.Lease)
		patch["leaseUntil"] = float64(time.Now().Unix() + 30)
		patch["terminalInput"] = r.TerminalInput
		patch["sessionPath"] = nil
	}
	if r.Draft != nil {
		patch["draft"] = *r.Draft
	}
	if r.Pid != nil {
		patch["pid"] = float64(*r.Pid)
	}
	return patch
}

func (b *Board) resolveApproval(tile, call string) {
	waiting := b.pendingApprovals[tile]
	for i, a := range waiting {
		if a.call == call {
			keep(b, b.pendingApprovals, tile)
			waiting = append(waiting[:i:i], waiting[i+1:]...)
			if len(waiting) == 0 {
				delete(b.pendingApprovals, tile)
			} else {
				b.pendingApprovals[tile] = waiting
			}
			return
		}
	}
}

func wasWorking(terminal model.Object) bool {
	s := LifecycleState(terminal)
	return s == "working" || s == "done"
}

func boundedTurnError(failure string) string {
	failure = strings.TrimSpace(failure)
	for n, offset := 0, 0; offset < len(failure); n++ {
		_, size := utf8.DecodeRuneInString(failure[offset:])
		if n == 499 {
			if offset+size < len(failure) {
				return failure[:offset] + "…"
			}
			break
		}
		offset += size
	}
	return failure
}

// ReportParams is agent.report given as its params (also a spooled report).
func (b *Board) ReportParams(p map[string]any) error {
	tile, ok1 := p["tile"].(string)
	kind, ok2 := p["kind"].(string)
	state, ok3 := p["state"].(string)
	if !ok1 || !ok2 || !ok3 {
		return InvalidParams("agent.report needs tile, kind, and state")
	}
	if !isLifecycleState(state) {
		return InvalidParams("unknown state")
	}
	r := Report{Tile: tile, Kind: kind, State: state}
	r.Message = optString(p["message"])
	if n, ok := TruncInt(p["seq"]); ok {
		r.Seq = &n
	}
	if s := optString(p["source"]); s != nil {
		r.Source = *s
	}
	r.Call = optString(p["call"])
	r.Final = optString(p["final"])
	r.Serial, _ = p["serial"].(bool)
	r.Error = optString(p["error"])
	if outcome, present := p["turnOutcome"]; present {
		s, ok := outcome.(string)
		if !ok || s == "" {
			return InvalidParams("turnOutcome must be success, error, or aborted")
		}
		r.TurnOutcome = s
		if value, present := p["error"]; present {
			if _, ok := value.(string); !ok {
				return InvalidParams("error must be a string")
			}
		}
	}
	if value, present := p["turnEndedAt"]; present {
		stamp, ok := value.(string)
		if !ok {
			return InvalidParams("turnEndedAt must be a UTC RFC3339 timestamp")
		}
		r.TurnEndedAt = &stamp
	}
	if n, ok := TruncInt(p["protocol"]); ok {
		r.Protocol = &n
	}
	if draft, ok := p["draft"].(bool); ok {
		r.Draft = &draft
	}
	if n, ok := TruncInt(p["pid"]); ok {
		r.Pid = &n
	}
	r.Lease, _ = jsonInt(p["lease"])
	r.TerminalInput, _ = p["terminalInput"].(bool)
	return b.ReportLifecycle(r)
}

func optString(v any) *string {
	if s, ok := v.(string); ok {
		return &s
	}
	return nil
}

// TruncInt reads a number as JSONValue.int does: Int(number), truncating.
func TruncInt(v any) (int, bool) {
	f, ok := v.(float64)
	if !ok {
		return 0, false
	}
	return int(f), true
}

// jsonInt reads an integral number (Codable Int).
func jsonInt(v any) (int, bool) { return model.Int(v) }

// ReportSession records an agent's session on its terminal, and the model and thinking level it
// runs (agent.restart relaunches it with them); one left out, or empty, keeps its last value.
// Another session where one was recorded (a new conversation, or a replacement agent) ends the
// agent session its messages were queued for (endAgentSession).
func (b *Board) ReportSession(tile, kind string, sessionID, sessionPath, agentModel, thinking *string, lease int) error {
	terminal, err := b.Object(tile)
	if err != nil {
		return err
	}
	agent, _ := model.Clone(terminal.Props["agent"]).(map[string]any)
	if agent == nil {
		agent = map[string]any{}
	}
	if kind == managedOMP {
		current, _ := jsonInt(agent["lease"])
		if lease <= 0 || current != lease {
			return InvalidParams("omp-managed session report needs its registered lease")
		}
		sessionPath = nil // The supervisor, not Easl, owns the transcript.
	}
	previous, recorded := agent["sessionId"].(string)
	agent["kind"] = kind
	if sessionID != nil {
		agent["sessionId"] = *sessionID
	}
	if sessionPath != nil {
		agent["sessionPath"] = *sessionPath
	}
	if agentModel != nil && *agentModel != "" {
		agent["model"] = *agentModel
	}
	if thinking != nil && *thinking != "" {
		agent["thinking"] = *thinking
	}
	if _, err = b.Update(tile, nil, nil, nil, map[string]any{"agent": agent}, tile, ""); err != nil {
		return err
	}
	forget(b, b.relaunchedAgents, tile)
	if recorded && sessionID != nil && *sessionID != previous {
		b.endAgentSession(tile)
	}
	return nil
}

func managedLeaseKey(tile string) string { return tile + "|omp-managed:lease" }

// CheckInboxLease fences managed inbox requests without mutating the queue.
func (b *Board) CheckInboxLease(tile string, lease int) error {
	terminal := b.objects[tile]
	if lease == 0 && !ManagedAttach(terminal) {
		return nil
	}
	agent, _ := terminal.Props["agent"].(map[string]any)
	current, _ := jsonInt(agent["lease"])
	if lease == 0 || current != lease || agent["kind"] != managedOMP {
		if lease > 0 && (lease <= b.lifecycleSeq[managedLeaseKey(tile)] || lease < current) {
			return InvalidParams("omp-managed lease was retired or replaced")
		}
		return InvalidParams("omp-managed inbox needs its registered lease")
	}
	if ManagedLeaseExpired(terminal, time.Now()) {
		return InvalidParams("omp-managed lease expired; renew with agent.report")
	}
	return nil
}

// ReleaseParams also fences spooled releases, which can arrive after a new launch.
func (b *Board) ReleaseParams(tile, kind string, lease int) error {
	terminal, err := b.Object(tile)
	if err != nil {
		return err
	}
	agent, _ := terminal.Props["agent"].(map[string]any)
	if kind != managedOMP && agent["kind"] != managedOMP {
		return b.ReleaseAgent(tile)
	}
	if kind != managedOMP || lease <= 0 {
		return nil
	}
	key := managedLeaseKey(tile)
	if lease > b.lifecycleSeq[key] {
		keep(b, b.lifecycleSeq, key)
		b.lifecycleSeq[key] = lease
	}
	current, _ := jsonInt(agent["lease"])
	if agent["kind"] != managedOMP || current != lease {
		return nil
	}
	return b.ReleaseAgent(tile)
}

// ExpireManagedLease stops routing after a missed heartbeat but lets the same live process
// recover (for example, after the board was closed). Explicit release cannot be recovered.
func (b *Board) ExpireManagedLease(tile string) error {
	terminal, ok := b.objects[tile]
	if !ok || !ManagedLeaseExpired(terminal, time.Now()) || LifecycleState(terminal) == "" {
		return nil
	}
	agent := model.Merge(terminal.Props["agent"], map[string]any{"protocol": nil, "pid": nil, "draft": nil})
	if _, err := b.Update(tile, nil, nil, nil, map[string]any{"lifecycle": nil, "agent": agent}, tile, ""); err != nil {
		return err
	}
	b.endAgentSession(tile)
	b.DropComposerPrompts(tile)
	b.emit(EventAgentLifecycle, map[string]any{"tile": tile, "lifecycle": nil})
	return nil
}

// ReleaseAgent: the agent exited; the tile is a plain shell again, and the messages its
// integration never took bounce (endAgentSession). Ignored while a relaunched agent hasn't
// reported yet (relaunchedAgents): that release is the killed agent's, which can exit after
// agent.restart recorded the relaunch, and the tile keeps what it resumes (its session, model
// and thinking) also when the relaunch never starts. Held while agent.restart kills the agent
// and hasn't recorded the relaunch yet (restartingAgents): recording it replaces the release, a
// restart that ends without it applies it (AgentRestartEnded).
func (b *Board) ReleaseAgent(tile string) error {
	if _, err := b.Object(tile); err != nil {
		return err
	}
	if b.relaunchedAgents[tile] {
		return nil
	}
	if _, restarting := b.restartingAgents[tile]; restarting {
		keep(b, b.restartingAgents, tile)
		b.restartingAgents[tile] = true
		return nil
	}
	forget(b, b.pendingApprovals, tile)
	keep(b, b.exitedAgents, tile)
	delete(b.exitedAgents, tile)
	if _, err := b.Update(tile, nil, nil, nil, map[string]any{"lifecycle": nil, "agent": nil}, tile, ""); err != nil {
		return err
	}
	b.endAgentSession(tile)
	b.DropComposerPrompts(tile)
	b.emit(EventAgentLifecycle, map[string]any{"tile": tile, "lifecycle": nil})
	return nil
}

// AgentRestartBegan: agent.restart is about to kill the agent in `tile` and relaunch it
// (Board.agentRestartBegan): until it records the relaunch (RestartedAgent) or ends without one
// (AgentRestartEnded), a release there is held (ReleaseAgent), so the tile shows what it had,
// its unseen answer too, throughout.
func (b *Board) AgentRestartBegan(tile string) {
	b.restartingAgents[tile] = false
}

// AgentRestartEnded: agent.restart of `tile` is over (Board.agentRestartEnded): a release held
// meanwhile applies unless the relaunch was recorded, which took its place, as agent.release does
// (Sending): one that would leave a line easld can't send is refused, and the tile keeps what it
// shows.
func (b *Board) AgentRestartEnded(tile string) {
	released := b.restartingAgents[tile]
	delete(b.restartingAgents, tile)
	if _, ok := b.objects[tile]; released && ok {
		_ = b.Sending(func() error { return b.ReleaseAgent(tile) }, nil)
	}
}

// RestartedAgent: the agent in `tile` was killed and is being relaunched (agent.restart,
// Board.restartedAgent): the tile runs `command` now (what a reboot reruns), its agent is
// `agent` (what it was, without what only the killed process knew: its draft and pid), and its
// lifecycle is unknown until the new agent reports, but for a done the user hasn't seen
// (unseenDone, the needs-you badge): that answer is still theirs to read, so the tile stays done
// through the relaunch, also through the relaunched agent's reports that start no turn
// (ReportLifecycle), until the user sees it or the relaunched agent starts a turn (working), as
// without a restart. A turn that ended on an error (failedTurn) stays the same way, seen or not:
// it says why the agent stopped, which a relaunch doesn't change, and the relaunched agent has no
// error to report again. A release the killed agent sent as it exited was held
// (AgentRestartBegan) and is replaced by this. Waits on approvals the killed agent had end.
// Recorded once the old session is gone and its agent session ended (EndAgentSession), before
// the relaunch starts, so what the relaunched agent reports stays.
func (b *Board) RestartedAgent(tile string, command []string, agent any) error {
	terminal, err := b.Object(tile)
	if err != nil {
		return err
	}
	forget(b, b.pendingApprovals, tile)
	keep(b, b.exitedAgents, tile)
	delete(b.exitedAgents, tile)
	keep(b, b.relaunchedAgents, tile)
	b.relaunchedAgents[tile] = true
	forget(b, b.restartingAgents, tile)
	record := b.relaunchRecord(terminal, command, agent)
	// No one's step to undo: a reboot would run what the agent ran before.
	if err := b.unrecorded(func() error {
		_, err := b.Update(tile, nil, nil, nil, record, tile, "")
		return err
	}); err != nil {
		return err
	}
	b.emit(EventAgentLifecycle, map[string]any{"tile": tile, "lifecycle": model.Clone(record["lifecycle"])})
	b.DropComposerPrompts(tile)
	return nil
}

// relaunchRecord is the props RestartedAgent writes of terminal relaunched as command, its agent
// as given: the command, the agent, and the lifecycle a done the user hasn't seen or a turn that
// ended on an error keeps (nil: none).
func (b *Board) relaunchRecord(terminal model.Object, command []string, agent any) map[string]any {
	words := make([]any, len(command))
	for i, w := range command {
		words[i] = w
	}
	var kept any
	if shown := terminal.Props["lifecycle"]; unseenDone(shown) && !b.seenSinceWorking[terminal.ID] || failedTurn(shown) {
		kept = model.Clone(shown)
	}
	return map[string]any{"command": words, "lifecycle": kept, "agent": agent}
}

// Relaunched is terminal tile as the record of its relaunch as command, its agent as given, leaves
// it once the killed agent has let it go (RestartedAgent): its command, agent and lifecycle those
// of the record, without writing it. What agent.restart answers that a client relaunches, built
// before the client is asked.
func (b *Board) Relaunched(tile string, command []string, agent any) (model.Object, error) {
	terminal, err := b.Object(tile)
	if err != nil {
		return terminal, err
	}
	terminal = terminal.Clone()
	if terminal.Props == nil {
		terminal.Props = map[string]any{}
	}
	for k, v := range b.relaunchRecord(terminal, command, agent) {
		if v == nil {
			delete(terminal.Props, k)
		} else {
			terminal.Props[k] = v
		}
	}
	return terminal, nil
}

// unseenDone: a terminal lifecycle that is a done the user hasn't seen, the answer waiting for
// them (Board.isUnseenDone).
func unseenDone(lifecycle any) bool {
	l, _ := lifecycle.(map[string]any)
	return l["state"] == "done" && l["seen"] != true
}

// failedTurn reports whether the lifecycle has an uncleared failure run.
func failedTurn(lifecycle any) bool {
	l, _ := lifecycle.(map[string]any)
	_, failed := l["error"].(string)
	return failed
}

// AwaitsRelaunchedAgent: agent.restart relaunched the agent in `tile` and no agent has reported
// there since (relaunchedAgents, Board.awaitsRelaunchedAgent): whatever the tile shows,
// agent.wait waits for the relaunched agent's first report.
func (b *Board) AwaitsRelaunchedAgent(tile string) bool {
	return b.relaunchedAgents[tile]
}

// AgentExited: the message integration in terminal tile died without its release
// (MessageIntegrationDied); nothing there takes a prompt or a page message until an agent
// reports there again or the tile is released.
func (b *Board) AgentExited(tile string) bool { return b.exitedAgents[tile] }

// MessageIntegrationDied: terminal tile's shell is confirmed back at its prompt while an
// integration that took messages never released it (killed or crashed; Board.terminalProgram).
// One still working or blocked is released. One idle or done keeps its lifecycle and answer but
// takes no messages any more: its protocol goes and what was queued for it bounces, or is
// dropped for page messages (endAgentSession).
func (b *Board) MessageIntegrationDied(tile string) {
	terminal, ok := b.objects[tile]
	if !ok || !TakesMessages(terminal) {
		return
	}
	if state := LifecycleState(terminal); state == "working" || state == "blocked" {
		_ = b.ReleaseAgent(tile)
		return
	}
	lifecycle, reported := terminal.Props["lifecycle"]
	if !reported {
		return
	}
	if _, err := b.Update(tile, nil, nil, nil, map[string]any{"agent": map[string]any{"protocol": nil}}, tile, ""); err != nil {
		return
	}
	keep(b, b.exitedAgents, tile)
	b.exitedAgents[tile] = true
	b.endAgentSession(tile)
	b.emit(EventAgentLifecycle, map[string]any{"tile": tile, "lifecycle": model.Clone(lifecycle)})
}

// TerminalNotice records a terminal's own notification. At a shell prompt it is an ordinary
// marker; with a foreground program it tells when an agent without hooks is awaiting a reply.
func (b *Board) TerminalNotice(tile, message, program string, watched, bell, answersKey bool) error {
	terminal, ok := b.objects[tile]
	if !ok || terminal.Type != model.Terminal {
		return nil
	}
	if state := LifecycleState(terminal); state != "" && state != "unknown" && !NotifyingReports(terminal) {
		return nil
	}
	if !ManagedAttach(terminal) && program != "" && !(bell && answersKey) {
		kind := program
		if NotifyingReports(terminal) {
			agent, _ := terminal.Props["agent"].(map[string]any)
			if before, ok := agent["kind"].(string); ok {
				kind = before
			}
		}
		state := "done"
		if watched {
			state = "idle"
		}
		lifecycle := map[string]any{"state": state, "seen": watched, "message": message, "via": NotifyingVia}
		agent := map[string]any{"kind": kind}
		if !b.relaunchedAgents[tile] && model.Equal(terminal.Props["lifecycle"], lifecycle) && model.Equal(terminal.Props["agent"], agent) {
			return nil
		}
		keep(b, b.seenSinceWorking, tile)
		b.seenSinceWorking[tile] = watched
		if _, err := b.Update(tile, nil, nil, nil, map[string]any{"lifecycle": lifecycle, "agent": agent}, tile, SystemActor); err != nil {
			return err
		}
		forget(b, b.relaunchedAgents, tile)
		forget(b, b.exitedAgents, tile)
		b.emit(EventAgentLifecycle, map[string]any{"tile": tile, "lifecycle": model.Clone(lifecycle)})
		return nil
	}
	if watched {
		return nil
	}
	if marker, exists := b.attention[tile]; exists && (bell || marker.Message != nil && *marker.Message == message) {
		return nil
	}
	_, _, err := b.RaiseAttention(tile, &message, "")
	return err
}

// TerminalAtPrompt ends the lifecycle of a program once its shell owns the terminal again.
func (b *Board) TerminalAtPrompt(tile string) error {
	terminal, ok := b.objects[tile]
	if !ok || terminal.Type != model.Terminal {
		return nil
	}
	if ManagedAttach(terminal) {
		return b.ExpireManagedLease(tile)
	}
	b.DropComposerPrompts(tile)
	state := LifecycleState(terminal)
	if NotifyingReports(terminal) || state == "working" || state == "blocked" {
		return b.ReleaseAgent(tile)
	}
	b.MessageIntegrationDied(tile)
	return nil
}

// NotifyingAgentSubmitted: Return was pressed in a terminal whose agent reports by
// notification; its state is unknown until its next notification.
func (b *Board) NotifyingAgentSubmitted(tile string) error {
	terminal, ok := b.objects[tile]
	if !ok || !NotifyingReports(terminal) || LifecycleState(terminal) == "unknown" {
		return nil
	}
	agent, _ := terminal.Props["agent"].(map[string]any)
	kind, ok := agent["kind"].(string)
	if !ok {
		return InvalidParams("terminal %s reports by notification but has no agent kind", tile)
	}
	lifecycle := map[string]any{"state": "unknown", "via": NotifyingVia}
	if _, err := b.Update(tile, nil, nil, nil, map[string]any{"lifecycle": lifecycle, "agent": map[string]any{"kind": kind}}, tile, ""); err != nil {
		return err
	}
	b.emit(EventAgentLifecycle, map[string]any{"tile": tile, "lifecycle": model.Clone(lifecycle)})
	return nil
}

// Replay applies spooled agent reports, oldest first (AgentReportSpool / Board.replay), each as
// agent.report or agent.release applies it (Sending): one that would leave a line easld can't send
// is refused, its seq with it, as it would have been had easld been there to take it.
func (b *Board) Replay(entries []SpoolEntry) {
	for _, e := range entries {
		if o, ok := b.objects[e.Tile]; !ok || o.Type != model.Terminal {
			continue
		}
		params := map[string]any{}
		for k, v := range e.Params {
			params[k] = v
		}
		params["tile"] = e.Tile
		switch e.Method {
		case "agent.report":
			_ = b.Sending(func() error { return b.ReportParams(params) }, nil)
		case "agent.release":
			kind, _ := params["kind"].(string)
			agent, _ := b.objects[e.Tile].Props["agent"].(map[string]any)
			if kind == managedOMP || agent["kind"] == managedOMP {
				lease, _ := jsonInt(params["lease"])
				_ = b.Sending(func() error { return b.ReleaseParams(e.Tile, kind, lease) }, nil)
				continue
			}
			source, ok := params["source"].(string)
			if !ok {
				source, _ = params["kind"].(string)
			}
			key := e.Tile + "|" + source
			if last, ok := b.lifecycleSeq[key]; ok && e.Seq <= last {
				continue
			}
			_ = b.Sending(func() error {
				keep(b, b.lifecycleSeq, key)
				b.lifecycleSeq[key] = e.Seq
				return b.ReleaseAgent(e.Tile)
			}, nil)
		}
	}
}

// --- attention (Attention.swift) ---

// AttentionStamp is the wire identity of a marker: UTC RFC3339 with fixed nanoseconds,
// so a later view.seen can echo it without fractional loss.
func AttentionStamp(t time.Time) string {
	return t.UTC().Format("2006-01-02T15:04:05.000000000Z")
}

func ensureStamp(a store.Attention) store.Attention {
	if a.Stamp == "" {
		a.Stamp = AttentionStamp(a.RaisedAt)
	}
	return a
}

// AttentionMarkerJSON is a marker as board.get and view.seen carry it.
func AttentionMarkerJSON(a store.Attention) map[string]any {
	a = ensureStamp(a)
	m := map[string]any{"id": a.Object, "raisedAt": a.Stamp}
	if a.Message != nil {
		m["message"] = *a.Message
	}
	if a.RaisedBy != nil {
		m["raisedBy"] = *a.RaisedBy
	}
	return m
}

// AttentionJSON is a marker as attention.changed carries it.
func AttentionJSON(a store.Attention) map[string]any {
	m := AttentionMarkerJSON(a)
	m["active"] = true
	return m
}

// AttentionMarkers are the unseen markers, sorted by id. ids nil is the whole board;
// otherwise only markers on those objects. Empty is omitted by the caller.
func (b *Board) AttentionMarkers(ids map[string]bool) []map[string]any {
	var keys []string
	for id := range b.attention {
		if ids != nil && !ids[id] {
			continue
		}
		keys = append(keys, id)
	}
	sort.Strings(keys)
	out := make([]map[string]any, 0, len(keys))
	for _, id := range keys {
		marker := ensureStamp(b.attention[id])
		b.attention[id] = marker
		out = append(out, AttentionMarkerJSON(marker))
	}
	return out
}

// RaiseAttention raises (or re-raises) the marker on id, clearing the caller's markers from
// earlier turns. The stamp is fixed here and reused by the event and later snapshots. As an API
// write (Sending), a marker that would grow board.get past MaxLine is refused (too_large).
func (b *Board) RaiseAttention(id string, message *string, caller string) (store.Attention, []string, error) {
	if _, ok := b.objects[id]; !ok {
		return store.Attention{}, nil, NotFound("object %s", id)
	}
	var cleared []string
	if caller != "" {
		for _, old := range b.attention {
			if old.RaisedBy != nil && *old.RaisedBy == caller && old.EarlierTurn != nil && *old.EarlierTurn && old.Object != id {
				cleared = append(cleared, old.Object)
			}
		}
		sort.Strings(cleared)
	}
	now := time.Now()
	marker := store.Attention{Object: id, Message: message, RaisedAt: now, Stamp: AttentionStamp(now)}
	if caller != "" {
		c := caller
		marker.RaisedBy = &c
	}
	for _, k := range cleared {
		b.ClearAttention(k)
	}
	b.setMarker(marker)
	b.changed()
	b.emit(EventAttentionChanged, AttentionJSON(marker))
	return marker, cleared, nil
}

// ClearAttention removes the marker on id; false when it had none.
func (b *Board) ClearAttention(id string) bool {
	if !b.dropMarker(id) {
		return false
	}
	b.changed()
	b.emit(EventAttentionChanged, map[string]any{"id": id, "active": false})
	return true
}

// MarkSeen is Board.markSeen: a done agent becomes idle. Working and blocked are not seen.
func (b *Board) MarkSeen(tile string) bool {
	terminal, ok := b.objects[tile]
	if !ok || terminal.Type != model.Terminal || b.seenSinceWorking[tile] {
		return false
	}
	state := LifecycleState(terminal)
	if state == "working" || state == "blocked" {
		return false
	}
	keep(b, b.seenSinceWorking, tile)
	b.seenSinceWorking[tile] = true
	if state != "done" {
		return true
	}
	seen := map[string]any{"state": "idle", "seen": true}
	if via, ok := lifecycleOf(terminal)["via"]; ok {
		seen["via"] = via
	}
	if _, err := b.Update(tile, nil, nil, nil, map[string]any{"lifecycle": seen}, "", ""); err != nil {
		return false
	}
	b.emit(EventAgentLifecycle, map[string]any{"tile": tile, "lifecycle": model.Clone(seen)})
	return true
}

// Seen acknowledges a marker only when raisedAt still matches, and marks a terminal seen
// only when rev is still its revision. A mismatch leaves the newer state.
func (b *Board) Seen(id string, rev *int, marker map[string]any) (cleared, seen bool) {
	if marker != nil {
		got, _ := marker["raisedAt"].(string)
		if current, ok := b.attention[id]; ok {
			current = ensureStamp(current)
			b.attention[id] = current
			if got != "" && current.Stamp == got {
				cleared = b.ClearAttention(id)
			}
		}
	}
	if rev != nil {
		if terminal, ok := b.objects[id]; ok && terminal.Rev == *rev {
			seen = b.MarkSeen(id)
		}
	}
	return cleared, seen
}

func (b *Board) agentStartedTurn(tile string) {
	changed := false
	for _, m := range b.attention {
		if m.RaisedBy != nil && *m.RaisedBy == tile && (m.EarlierTurn == nil || !*m.EarlierTurn) {
			t := true
			m.EarlierTurn = &t
			b.setMarker(m)
			changed = true
		}
	}
	if changed {
		b.changed()
	}
}

// --- follow mode ---

// FollowHistoryLimit is how many recent locations a follow tile keeps.
const FollowHistoryLimit = 8

// IsEdit: a follow report's action changed the file.
func IsEdit(action string) bool { return action == "edit" || action == "write" }

// FollowAim is where a follow tile aims among an edit's hunks: the one spanning the most lines,
// the last of equals.
func FollowAim(changes []model.LineRange) (model.LineRange, bool) {
	best, found, bestI := model.LineRange{}, false, -1
	for i, c := range changes {
		if !found || c.End-c.Start > best.End-best.Start || (c.End-c.Start == best.End-best.Start && i > bestI) {
			best, found, bestI = c, true, i
		}
	}
	return best, found
}

// Follow re-aims the terminal's follow tile at path/range, creating it on first use
// (Board.follow); ok false when ignored.
func (b *Board) Follow(tile, path string, rng *model.LineRange, changes []model.LineRange, action string) (model.Object, bool, error) {
	terminal, err := b.Object(tile)
	if err != nil {
		return model.Object{}, false, err
	}
	if terminal.Props["follow"] == false {
		return model.Object{}, false, nil
	}
	projects := []string{b.root}
	if cwd, ok := terminal.Props["cwd"].(string); ok {
		projects = append(projects, cwd)
	}
	if !Follows(b.AbsolutePath(path), projects, TempDirectories()) {
		return model.Object{}, false, nil
	}
	relative := b.RelativePath(path)
	var kept []model.LineRange
	for _, c := range changes {
		if c.Start >= 1 {
			kept = append(kept, model.LineRange{Start: c.Start, End: max(c.Start, c.End)})
		}
	}
	if rng == nil {
		if aim, ok := FollowAim(kept); ok {
			rng = &aim
		}
	}
	var rangeValue any
	if rng != nil {
		rangeValue = rng.JSON()
	}
	var lastChanges any
	if len(kept) > 0 {
		list := make([]any, len(kept))
		for i, c := range kept {
			list[i] = c.JSON()
		}
		lastChanges = list
	}
	props := map[string]any{"path": relative, "followOf": tile, "lastAction": action, "range": rangeValue, "lastChanges": lastChanges}
	var existing *model.Object
	if tiles := b.FollowTiles(tile); len(tiles) > 0 {
		existing = &tiles[0]
	}
	entry := map[string]any{"path": relative, "action": action}
	if rng != nil {
		entry["range"] = rangeValue
	}
	var hist []any
	if existing != nil {
		hist, _ = model.Clone(existing.Props["history"]).([]any)
	}
	same := func(other any) bool {
		o, _ := other.(map[string]any)
		return jsonEqualKey(o, entry, "path") && jsonEqualKey(o, entry, "range")
	}
	if !IsEdit(action) {
		for _, h := range hist {
			if same(h) {
				if earlier, ok := asJSONMap(h)["action"].(string); ok && IsEdit(earlier) {
					entry["action"] = earlier
				}
				break
			}
		}
	}
	filtered := []any{entry}
	for _, h := range hist {
		if !same(h) {
			filtered = append(filtered, h)
		}
	}
	hist = filtered
	for len(hist) > FollowHistoryLimit {
		drop := len(hist) - 1
		for i := len(hist) - 1; i >= 1; i-- {
			a, _ := asJSONMap(hist[i])["action"].(string)
			if !IsEdit(a) {
				drop = i
				break
			}
		}
		hist = append(hist[:drop:drop], hist[drop+1:]...)
	}
	props["history"] = hist
	var follow model.Object
	b.activityMuted = true
	err = func() error {
		defer func() { b.activityMuted = false }()
		if existing != nil {
			return b.unrecorded(func() error {
				var err error
				follow, err = b.Update(existing.ID, nil, nil, nil, props, tile, "")
				return err
			})
		}
		props["diffBase"] = "merge-base"
		w, h := DefaultSize(model.Code)
		created := map[string]any{}
		for k, v := range props {
			if v != nil {
				created[k] = v
			}
		}
		return b.unrecorded(func() error {
			frame := b.Place(w, h, tile, &FollowMinimumSize, false)
			var err error
			follow, err = b.Create(model.Code, created, &frame, "", tile)
			return err
		})
	}()
	if err != nil {
		return model.Object{}, false, err
	}
	at := ""
	if rng != nil {
		at = fmt.Sprintf(":%d-%d", rng.Start, rng.End)
	}
	verb := "follow tile re-aimed"
	if existing == nil {
		verb = "follow tile created"
	}
	b.Activity.Record(KindFollow, AgentActor(tile), b.revision, follow.ID, model.Code, fmt.Sprintf("%s at %s%s (%s)", verb, relative, at, action), "")
	b.emit(EventFollowUpdated, map[string]any{"tile": tile, "follow": follow.ID})
	return follow, true, nil
}

// FollowTiles is the code tiles following terminal, by id.
func (b *Board) FollowTiles(terminal string) []model.Object {
	var out []model.Object
	for _, id := range b.sortedIDs() {
		o := b.objects[id]
		if o.Type == model.Code && o.Props["followOf"] == terminal {
			out = append(out, o)
		}
	}
	return out
}

// RelativePath is path (absolute, or relative to the root) relative to the board root when it
// lies under it (also through a symlink), else absolute.
func (b *Board) RelativePath(path string) string { return RelativePath(path, b.root) }

func RelativePath(path, root string) string {
	if !filepath.IsAbs(path) {
		path = filepath.Join(root, path)
	}
	abs := store.Standardized(path)
	if rel, ok := subpath(store.Standardized(root), abs); ok && rel != "." {
		return rel
	}
	if rel, ok := subpath(RealPath(root), RealPath(abs)); ok && rel != "." {
		return rel
	}
	return abs
}

func subpath(root, path string) (string, bool) {
	rel, err := filepath.Rel(root, path)
	if err != nil || rel == ".." || strings.HasPrefix(rel, ".."+string(filepath.Separator)) {
		return "", false
	}
	return filepath.ToSlash(rel), true
}

// RealPath is GitDiffEngine.realPath: realpath(3) of the existing part, the rest appended.
func RealPath(path string) string {
	std := store.Standardized(path)
	existing, missing := std, []string{}
	for {
		if _, err := os.Lstat(existing); err == nil {
			break
		}
		parent := filepath.Dir(existing)
		if parent == existing {
			return std
		}
		missing = append([]string{filepath.Base(existing)}, missing...)
		existing = parent
	}
	real, err := filepath.EvalSymlinks(existing)
	if err != nil {
		return std
	}
	return filepath.Join(append([]string{real}, missing...)...)
}

// AbsolutePath is path resolved against the board root.
func (b *Board) AbsolutePath(path string) string {
	if filepath.IsAbs(path) {
		return path
	}
	return filepath.Join(b.root, path)
}

// autoWidthMaxBytes is the largest file NewCodeSize reads to widen a tile (Board.autoWidthMaxBytes).
const autoWidthMaxBytes = 1 << 20

// NewCodeSize is Board.newCodeSize: the size a new code tile with props gets without a frame,
// the default size widened so the longest line of the file it shows doesn't wrap at its
// content zoom, up to measure.DefaultFitWidth of content, with SideText's lines and columns. A
// follow tile (followOf), a tile shown from git (ref, pinnedCommit), and a missing, binary or
// larger file or a directory keep the default size.
func (b *Board) NewCodeSize(props map[string]any) (float64, float64) {
	w, h := DefaultSize(model.Code)
	path, ok := props["path"].(string)
	ref, _ := props["ref"].(string)
	pinned, _ := props["pinnedCommit"].(string)
	if _, follow := props["followOf"].(string); !ok || ref != "" || pinned != "" || follow {
		return w, h
	}
	if props["range"] != nil {
		text, err := b.CodeSource(props).RangeText(props, b.root)
		if err != nil || strings.IndexByte(text[:min(len(text), 8192)], 0) >= 0 {
			return w, h
		}
		lines := measure.SideLines(text)
		return measure.AutoWidth(measure.LongestColumns(lines), len(lines), measure.ZoomOf(props), w), h
	}
	file := b.AbsolutePath(path)
	info, err := os.Stat(file)
	if err != nil || !info.Mode().IsRegular() || info.Size() > autoWidthMaxBytes {
		return w, h
	}
	data, err := os.ReadFile(file)
	if err != nil || bytes.IndexByte(data[:min(len(data), 8192)], 0) >= 0 {
		return w, h
	}
	lines := measure.SideLines(measure.DecodeUTF8(data))
	return measure.AutoWidth(measure.LongestColumns(lines), len(lines), measure.ZoomOf(props), w), h
}

var followBinaryExtensions = map[string]bool{}

func init() {
	for _, e := range strings.Fields("png jpg jpeg gif webp bmp tif tiff ico icns svg heic heif avif psd pdf zip tar gz tgz bz2 xz zst 7z rar dmg iso jar war whl o a so dylib dll exe bin class wasm pyc db sqlite sqlite3 mp3 mp4 mov m4a wav webm ogg ttf otf woff woff2") {
		followBinaryExtensions[e] = true
	}
}

// MaxFileSize is the largest file a code tile shows (GitDiffEngine.maxFileSize).
const MaxFileSize = 4 << 20

// TempDirectories are the OS temp directory, /tmp and /var/tmp.
func TempDirectories() []string { return []string{os.TempDir(), "/tmp", "/var/tmp"} }

// Follows is FollowFilter.follows: a text file that exists in one of projects (or another
// worktree of a project's repository), outside temp directories unless the project is too.
func Follows(path string, projects, temps []string) bool {
	file := store.Standardized(path)
	within := func(dir, p string) bool { return dir == "/" || p == dir || strings.HasPrefix(p, dir+"/") }
	var containing []string
	for _, p := range projects {
		if s := store.Standardized(p); within(s, file) {
			containing = append(containing, s)
		}
	}
	if len(containing) == 0 {
		if w := store.Containing(file); w != nil {
			for _, p := range projects {
				if o := store.Containing(p); o != nil && o.CommonDir == w.CommonDir {
					containing = []string{w.Toplevel}
					break
				}
			}
		}
	}
	ext := strings.ToLower(strings.TrimPrefix(filepath.Ext(file), "."))
	if len(containing) == 0 || followBinaryExtensions[ext] {
		return false
	}
	real := store.Normalized(file)
	info, err := os.Stat(real)
	if err != nil || info.IsDir() || info.Size() > MaxFileSize {
		return false
	}
	var tempsHolding []string
	for _, t := range temps {
		if r := store.Normalized(t); within(r, real) {
			tempsHolding = append(tempsHolding, r)
		}
	}
	ok := false
	for _, project := range containing {
		all := true
		for _, t := range tempsHolding {
			if !within(t, store.Normalized(project)) {
				all = false
			}
		}
		if all {
			ok = true
		}
	}
	if !ok {
		return false
	}
	f, err := os.Open(file)
	if err != nil {
		return false
	}
	defer f.Close()
	head := make([]byte, 8000)
	n, _ := f.Read(head)
	return !bytes.Contains(head[:n], []byte{0})
}

// SpoolEntry is one spooled agent report (AgentReportSpool.Entry).
type SpoolEntry struct {
	Tile   string
	Seq    int
	Method string
	Params map[string]any
	File   string
}
