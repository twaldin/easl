package router

import (
	"fmt"
	"maps"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/session"
)

// restartOwned is agent.restart of a terminal easld owns, served by easld itself as a Mac's
// TerminalHost.restart serves a hosted one's: one lifecycle job (so no start, end, reconcile or
// sweep of its sessions comes between) checks the terminal again, ends its session, waits until
// zmx no longer lists it, ends the killed agent's session (its queued messages bounce) and
// records the relaunch (Board.RestartedAgent), then starts the relaunch in a new session. The
// terminal is held meanwhile (restarts), with the registry's lock let go, as a client's restart
// does. The caller holds the lock and has made the restart's first checks. rid is the request's
// id: the relaunch's record and the reply that says it went are measured before the terminal is
// held or the job queued, and again before the kill.
func (r *Router) restartOwned(rid any, b *board.Board, terminal model.Object, mode string, args []string, force, viewer bool) (any, error) {
	agent := asMap(terminal.Props["agent"])
	// A fresh default shell has neither an agent nor a command; Spawn handles its empty argv.
	launch, _ := relaunchOf(terminal, mode, args)
	relaunched := relaunchedAgent(agent, mode)
	tile := terminal.ID
	// Refuse an unsendable relaunch before holding or killing the terminal. The lifecycle
	// worker checks again, as what came meanwhile may have grown it.
	if err := b.CheckWrite(func() error {
		if viewer {
			return nil
		}
		return b.RestartedAgent(tile, launch.Command, relaunched)
	}, r.restartReply(rid, b, tile, launch.Argv)); err != nil {
		return nil, err
	}
	r.restartSeq++
	op := r.restartSeq
	r.restarts[tile] = op
	var failure error
	var result map[string]any
	r.queueSession(func() { result, failure = r.relaunch(rid, b, tile, launch, relaunched, force, viewer) })
	queued := r.queuedSessions()
	r.reg.Mu.Unlock()
	r.waitSessions(queued)
	r.reg.Mu.Lock()
	if r.restarts[tile] == op {
		delete(r.restarts, tile)
	}
	if !viewer {
		b.AgentRestartEnded(tile)
	}
	r.serveInbox(tile, b)
	if failure != nil {
		return nil, failure
	}
	if _, ok := b.Objects()[tile]; !ok {
		return nil, fail(api.CodeNotFound, "terminal %s was closed while it restarted", tile)
	}
	return result, nil
}

// relaunchOf is what agent.restart relaunches terminal as in mode with args: its agent's own
// relaunch, resumed with its recorded model and thinking or fresh, else its command; false when
// it has neither.
func relaunchOf(terminal model.Object, mode string, args []string) (session.Relaunch, bool) {
	agent := asMap(terminal.Props["agent"])
	kind, _ := agent["kind"].(string)
	if board.OwnerViewerCommand(terminal) {
		kind = "" // Never infer an agent to launch when the command is an owner viewer.
	}
	resumed := ""
	if mode == "resume" {
		resumed = session.ResumedSession(agent)
	}
	agentModel, _ := agent["model"].(string)
	thinking, _ := agent["thinking"].(string)
	return session.RelaunchOf(kind, strings_(terminal.Props["command"]), resumed, agentModel, thinking, args)
}

// relaunchedAgent is what the agent in mode's relaunch is until it reports, from agent, what it
// was: the same agent, model and thinking (and session, resumed), without what only the killed
// process knew; nil without one. Taken before the kill: the old agent's release as it exits
// clears props.agent.
func relaunchedAgent(agent map[string]any, mode string) any {
	if agent == nil {
		return nil
	}
	kept := maps.Clone(agent)
	delete(kept, "draft")
	delete(kept, "pid")
	if mode == "fresh" {
		delete(kept, "sessionId")
		delete(kept, "sessionPath")
	}
	return kept
}

// restartResult is agent.restart's result: the relaunched terminal's agent entry, and the
// command it was relaunched with.
func restartResult(entry map[string]any, argv []string) map[string]any {
	command := make([]any, len(argv))
	for i, word := range argv {
		command[i] = word
	}
	return map[string]any{"agent": entry, "command": command}
}

// restartReply is the line of agent.restart's reply to request rid once tile on b is relaunched
// as argv: its agent entry as the tile reads then.
func (r *Router) restartReply(rid any, b *board.Board, tile string, argv []string) func(bool) int {
	return func(bool) int { return lineLen(okReply(rid, restartResult(r.agentEntry(b.Objects()[tile], b), argv))) }
}

// relaunch is restartOwned's job, off the registry's lock (TerminalHost.restart): the kill,
// then, once zmx no longer lists the session (within unlistedWithin, each listing given what is
// left of it: the job holds every queued start and end meanwhile), the relaunch. A failure
// before the kill leaves the session as it was; one after it leaves the terminal without a
// session, logged in its board's history as a failed start is. Relaunched, it answers with the
// result measured with the record of the relaunch, as that record left the tile: what comes to
// the tile while it starts doesn't grow the reply past what was measured.
func (r *Router) relaunch(rid any, b *board.Board, tile string, launch session.Relaunch, agent any, force, viewer bool) (map[string]any, error) {
	// Checked again at the kill: a turn, prompt or draft that came since would be lost too.
	r.reg.Mu.Lock()
	err := r.restartable(b, tile, force)
	merged := mergedInto(b)
	reply := r.restartReply(rid, b, tile, launch.Argv)
	if err == nil {
		// One easld couldn't record or send ends nothing.
		err = b.CheckWrite(func() error {
			if viewer {
				return nil
			}
			return b.RestartedAgent(tile, launch.Command, agent)
		}, reply)
	}
	if err == nil && !viewer {
		// From the kill until the relaunch is recorded, the killed agent's release waits for that
		// record, which replaces it, so the tile keeps showing its lifecycle (an unseen done
		// stays: Board.RestartedAgent). A restart ending without it applies it (restartOwned).
		b.AgentRestartBegan(tile)
	}
	r.reg.Mu.Unlock()
	if err != nil {
		return nil, err
	}
	if _, err := r.Sessions.End(tile, r.Owns.Labels(b.ID(), tile), merged...); err != nil {
		return nil, asFailure(err)
	}
	deadline := time.Now().Add(unlistedWithin)
	for {
		left := time.Until(deadline)
		if left <= 0 {
			why := fmt.Sprintf("zmx didn't confirm within %s that its session ended: nothing was relaunched", unlistedWithin)
			r.reg.Mu.Lock()
			terminal, ok := b.Objects()[tile]
			r.reg.Mu.Unlock()
			if ok {
				r.sessionFailed(b, terminal, "easld couldn't relaunch it: "+why)
			}
			return nil, fail(api.CodeUnavailable, "terminal %s: %s", tile, why)
		}
		if list, err := r.Sessions.ListWithin(left); err == nil && !listed(list, tile) {
			break
		}
		time.Sleep(min(100*time.Millisecond, time.Until(deadline)))
	}
	r.reg.Mu.Lock()
	terminal, ok := b.Objects()[tile]
	if !ok {
		r.reg.Mu.Unlock()
		// Closed while its session was killed: its delete ended the agent session and bounced
		// the queue; there is nothing to relaunch into.
		return nil, fail(api.CodeNotFound, "terminal %s was closed while it restarted: nothing was relaunched", tile)
	}
	if !viewer {
		b.EndAgentSession(tile)
		delete(r.pendingPrompts, tile)
	}
	// Recorded as an API write (Board.Sending), with the reply that says it went, as the record
	// leaves the tile: one easld couldn't send is refused, and nothing is relaunched, as when the
	// record fails.
	var result map[string]any
	err = b.Sending(func() error {
		if !viewer {
			if err := b.RestartedAgent(tile, launch.Command, agent); err != nil {
				return err
			}
		}
		result = restartResult(r.agentEntry(b.Objects()[tile], b), launch.Argv)
		return nil
	}, replyLine(rid, &result))
	if err != nil {
		r.reg.Mu.Unlock()
		r.sessionFailed(b, terminal, "easld couldn't record its relaunch: "+err.Error())
		return nil, err
	}
	cwd, _ := terminal.Props["cwd"].(string)
	spawn := r.Owns.Request(b.ID(), tile, b.Root(), cwd, launch.Argv)
	spawn.Merged = merged
	if path, ok := r.ensureCmux(tile); ok {
		spawn.Env = cmuxEnv(spawn.Env, path, tile, b.ID())
	}
	r.reg.Mu.Unlock()
	_, created, err := r.Sessions.Spawn(spawn)
	switch {
	case err != nil:
		r.sessionFailed(b, terminal, "easld couldn't start its relaunch: "+err.Error())
		return nil, asFailure(err)
	case !created:
		return nil, fail(api.CodeUnavailable, "terminal %s's session was started again before the relaunch could", tile)
	}
	r.sessionStarted(b, terminal)
	return result, nil
}

// unlistedWithin is how long a restart waits for zmx to stop listing the session it ended
// (TerminalHost.restart's 3 s).
var unlistedWithin = 3 * time.Second

// restartable is why agent.restart can no longer restart `tile` on b as it kills its session:
// it was closed, a prompt is being typed into it, or (unless forced) a restart would lose
// something now (restartRefusal). The caller holds the registry's lock.
func (r *Router) restartable(b *board.Board, tile string, force bool) error {
	terminal, ok := b.Objects()[tile]
	if !ok {
		return fail(api.CodeNotFound, "terminal %s was closed", tile)
	}
	if r.typing[tile] > 0 {
		return typingFailure(tile)
	}
	if force {
		return nil
	}
	return r.restartRefusal(b, terminal, asMap(terminal.Props["agent"]))
}

// listed is whether zmx lists terminal tile's session.
func listed(sessions []session.Session, tile string) bool {
	for _, s := range sessions {
		if s.Tile == tile {
			return true
		}
	}
	return false
}
