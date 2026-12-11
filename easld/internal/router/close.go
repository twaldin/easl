package router

import (
	"fmt"
	"os"
	"slices"
	"strings"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/store"
)

type closeDisposition uint8

const (
	keepSessions closeDisposition = iota
	endOwnedSessions
)

type boardClose struct {
	board       *board.Board
	disposition closeDisposition
	terminals   []model.Object
	ended       []string
}

func (r *Router) availableBoard(b *board.Board) (*board.Board, error) {
	if r.closing[b.ID()] != nil {
		return nil, fail(api.CodeConflict, "board %s is closing", b.ID())
	}
	return b, nil
}

func (r *Router) boardClose(rid any, p map[string]any) (any, error) {
	disposition := keepSessions
	if value, present := p["endSessions"]; present {
		end, ok := value.(bool)
		if !ok {
			return nil, invalid("endSessions must be a boolean")
		}
		if end {
			disposition = endOwnedSessions
		}
	}
	if value, present := p["board"]; present {
		if id, ok := value.(string); !ok || id == "" {
			return nil, invalid("board must be a board id")
		}
	}
	b, err := r.boardOf(p)
	if err != nil {
		return nil, err
	}
	if disposition == endOwnedSessions && r.Owns == nil {
		return nil, fail(api.CodeUnsupported, "this easld does not own terminal sessions; omit endSessions")
	}
	closing := &boardClose{board: b, disposition: disposition, terminals: sortedTerminals(b)}
	for _, terminal := range closing.terminals {
		if _, restarting := r.restarts[terminal.ID]; restarting {
			return nil, fail(api.CodeConflict, "terminal %s is restarting (agent.restart); wait before closing board %s", terminal.ID, b.ID())
		}
		if disposition == endOwnedSessions && r.typing[terminal.ID] > 0 {
			return nil, fail(api.CodeConflict, "terminal %s is being prompted (agent.prompt); wait before closing board %s", terminal.ID, b.ID())
		}
	}
	if disposition == keepSessions {
		return r.finishBoardClose(rid, closing)
	}
	r.closing[b.ID()] = closing
	var result any
	var closeErr error
	r.queueSession(func() {
		r.reg.Mu.Lock()
		defer r.reg.Mu.Unlock()
		closing.terminals = sortedTerminals(b)
		result, closeErr = r.finishBoardClose(rid, closing)
		delete(r.closing, b.ID())
		if closeErr != nil {
			r.wakeInboxes(b)
		}
	})
	queued := r.queuedSessions()
	r.reg.Mu.Unlock()
	r.waitSessions(queued)
	r.reg.Mu.Lock()
	return result, closeErr
}

func (r *Router) finishBoardClose(rid any, closing *boardClose) (any, error) {
	b := closing.board
	kept, ending := []any{}, []any{}
	for _, terminal := range closing.terminals {
		if closing.disposition == endOwnedSessions && board.TerminalHost(terminal) == "" {
			ending = append(ending, closedTerminal(terminal))
		} else {
			kept = append(kept, closedTerminal(terminal))
		}
	}
	result := map[string]any{"board": b.ID(), "root": b.Root(), "kept": kept, "ended": ending}
	if len(ending) > 0 {
		if b.MaxLine > 0 {
			if err := replyFits(b, rid, result); err != nil {
				return nil, err
			}
		}
		if err := r.endClosingSessions(closing); err != nil {
			return nil, closing.failure(err)
		}
	}
	if err := r.reg.Close(b.ID(), func() error { return r.forgetClosed(b) }, replyLine(rid, &result)); err != nil {
		// A close refused before it did anything says so as any write easld can't send does.
		if asFailure(err).Code == api.CodeTooLarge && len(closing.ended) == 0 {
			return nil, err
		}
		return nil, closing.failure(err)
	}
	for _, terminal := range closing.terminals {
		delete(r.startedSessions, terminal.ID)
	}
	r.dropOwnedSockets(closing.terminals)
	r.closedBoard(closing)
	return result, nil
}

// wakeInboxes: b stays open after a close failed; what a poll let go of while it was closing
// goes to the polls waiting on its terminals.
func (r *Router) wakeInboxes(b *board.Board) {
	for _, terminal := range sortedTerminals(b) {
		r.serveInbox(terminal.ID, b)
	}
}

func closedTerminal(terminal model.Object) map[string]any {
	name, _ := terminal.Props["name"].(string)
	if name == "" {
		name, _ = terminal.Props["title"].(string)
	}
	if name == "" {
		name = "Terminal"
	}
	return map[string]any{"id": terminal.ID, "name": name}
}

func (closing *boardClose) failure(err error) error {
	return fail(api.CodeUnavailable, "couldn't close board %s; board remains open; ended terminals [%s]: %s", closing.board.ID(), strings.Join(closing.ended, ", "), err)
}

func (r *Router) endClosingSessions(closing *boardClose) error {
	b := closing.board
	merged := mergedInto(b)
	for _, terminal := range closing.terminals {
		if board.TerminalHost(terminal) != "" {
			continue
		}
		onTerminals := b.OnTerminals
		b.OnTerminals = nil // The committed deletion must not queue a second kill.
		err := b.SendingAfter(func() error {
			return b.Delete(terminal.ID, "")
		}, func() error {
			r.reg.Mu.Unlock()
			err := r.endClosingSession(b, terminal, merged)
			r.reg.Mu.Lock()
			if err == nil {
				closing.ended = append(closing.ended, terminal.ID)
			}
			return err
		})
		b.OnTerminals = onTerminals
		if err != nil {
			return fmt.Errorf("terminal %s couldn't be closed: %w", terminal.ID, err)
		}
		delete(r.startedSessions, terminal.ID)
		r.terminalGone(b, terminal.ID)
	}
	return nil
}

func (r *Router) endClosingSession(b *board.Board, terminal model.Object, merged []string) error {
	if _, err := r.Sessions.End(terminal.ID, r.Owns.Labels(b.ID(), terminal.ID), merged...); err != nil {
		r.sessionFailed(b, terminal, "easld couldn't end its session: "+err.Error())
		return err
	}
	if err := r.confirmSessionEnded(terminal.ID); err != nil {
		r.sessionFailed(b, terminal, "easld couldn't confirm its session ended: "+err.Error())
		return err
	}
	if spool := r.spoolOf(terminal.ID); spool != "" {
		_ = os.RemoveAll(spool)
	}
	return nil
}

func (r *Router) confirmSessionEnded(tile string) error {
	deadline := time.Now().Add(unlistedWithin)
	for {
		left := time.Until(deadline)
		if left <= 0 {
			return fmt.Errorf("zmx didn't confirm within %s that its session ended", unlistedWithin)
		}
		if sessions, err := r.Sessions.ListWithin(left); err == nil && !listed(sessions, tile) {
			return nil
		}
		time.Sleep(min(100*time.Millisecond, time.Until(deadline)))
	}
}

func (r *Router) forgetClosed(b *board.Board) error {
	if r.Owns == nil || r.Reopens == "" {
		return nil
	}
	listed, err := store.ReadReopened(r.Reopens)
	if err != nil {
		return fmt.Errorf("can't read the boards to reopen: %w", err)
	}
	kept := slices.DeleteFunc(listed, func(entry store.Reopened) bool {
		return entry.Board == b.ID() || (b.Repo != nil && slices.Contains(b.Repo.Merged, entry.Board))
	})
	if err := store.WriteReopened(r.Reopens, kept); err != nil {
		return fmt.Errorf("can't record the boards to reopen: %w", err)
	}
	return nil
}

func (r *Router) dropOwnedSockets(terminals []model.Object) {
	if r.Owns == nil {
		return
	}
	var tiles []string
	for _, terminal := range terminals {
		if board.TerminalHost(terminal) == "" {
			tiles = append(tiles, terminal.ID)
		}
	}
	if len(tiles) == 0 {
		return
	}
	r.queueSession(func() {
		for _, tile := range tiles {
			r.removeCmux(tile)
		}
	})
}

func (r *Router) closedBoard(closing *boardClose) {
	r.announceClients(r.clients.RemoveBoard(closing.board.ID()))
	r.surfaces.Recheck(closing.board.ID())
	terminals := map[string]bool{}
	for _, terminal := range closing.terminals {
		terminals[terminal.ID] = true
		delete(r.pendingPrompts, terminal.ID)
	}
	waiters := r.waiters[:0]
	for _, w := range r.waiters {
		if terminals[w.tile] {
			w.conn.Send(errorReply(w.id, &Failure{api.CodeNotFound, "board " + closing.board.ID() + " was closed"}))
			r.finish(w)
		} else {
			waiters = append(waiters, w)
		}
	}
	clear(r.waiters[len(waiters):])
	r.waiters = waiters
	inbox := r.inboxWaiters[:0]
	for _, w := range r.inboxWaiters {
		if terminals[w.tile] {
			w.timer.Stop()
			w.conn.Send(errorReply(w.id, &Failure{api.CodeNotFound, "board " + closing.board.ID() + " was closed"}))
		} else {
			inbox = append(inbox, w)
		}
	}
	clear(r.inboxWaiters[len(inbox):])
	r.inboxWaiters = inbox
	for hold := range r.messageHolds {
		if terminals[hold.tile] {
			delete(r.messageHolds, hold)
		}
	}
}
