package router

import (
	"slices"
	"strings"
	"unicode"

	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/session"
)

// Each window projects its live terminal attachments onto its connection. The focused viewer
// wins, otherwise the first attached reporter; neither a discarded window nor an old opening
// can update the terminal after it has been replaced.
type terminalViewer struct {
	conn     Conn
	board    *board.Board
	attached map[string]bool
	watched  string
}

func (r *Router) terminalViewer(c Conn) *terminalViewer {
	for _, v := range r.terminalViewers {
		if v.conn == c {
			return v
		}
	}
	return nil
}

func (r *Router) terminalReporter(b *board.Board, tile string) *terminalViewer {
	var first *terminalViewer
	for _, v := range r.terminalViewers {
		if v.board != b || !v.attached[tile] {
			continue
		}
		select {
		case <-v.conn.Done():
			continue
		default:
		}
		if v.watched == tile {
			return v
		}
		if first == nil {
			first = v
		}
	}
	return first
}

type terminalSignal struct {
	tile, kind, message string
	answersKey          bool
}

func (r *Router) terminalSignals(rid any, p map[string]any, c Conn) (any, error) {
	result := map[string]any{}
	viewer := r.terminalViewer(c)
	if raw, changed := p["watch"]; changed {
		if raw == nil {
			if viewer != nil {
				viewer.board, viewer.attached, viewer.watched = nil, nil, ""
			}
			return result, nil
		}
		watch, ok := raw.(map[string]any)
		if !ok || watch["opening"] == nil {
			return nil, invalid("watch must name the board and its opening")
		}
		b, err := r.boardOf(watch)
		if err != nil {
			return nil, err
		}
		ids, ok := watch["attached"].([]any)
		if !ok || len(ids) > 128 {
			return nil, invalid("attached must be a list of terminal ids")
		}
		attached := make(map[string]bool, len(ids))
		for _, raw := range ids {
			id, _ := raw.(string)
			if terminal, ok := b.Objects()[id]; ok && terminal.Type == model.Terminal && board.TerminalHost(terminal) == "" {
				attached[id] = true
			}
		}
		if viewer == nil {
			viewer = &terminalViewer{conn: c}
			r.terminalViewers = append(r.terminalViewers, viewer)
			if done := c.Done(); done != nil {
				go func() {
					select {
					case <-done:
					case <-r.stopping.Done():
					}
					r.reg.Mu.Lock()
					r.terminalViewers = slices.DeleteFunc(r.terminalViewers, func(v *terminalViewer) bool { return v == viewer })
					r.reg.Mu.Unlock()
				}()
			}
		}
		watched, _ := watch["watched"].(string)
		viewer.board, viewer.attached, viewer.watched = b, attached, watched
	}
	if viewer == nil || viewer.board == nil || p["reports"] == nil {
		return result, nil
	}
	reports, ok := p["reports"].([]any)
	if !ok || len(reports) > 256 {
		return nil, invalid("reports must be a list of terminal signals")
	}
	b := viewer.board
	var signals []terminalSignal
	for _, raw := range reports {
		report, _ := raw.(map[string]any)
		tile, _ := report["tile"].(string)
		kind, _ := report["kind"].(string)
		terminal, exists := b.Objects()[tile]
		if !exists || terminal.Type != model.Terminal || r.terminalReporter(b, tile) != viewer {
			continue
		}
		if kind != "prompt" && kind != "submit" && kind != "command" && kind != "bell" && kind != "notice" {
			return nil, invalid("unknown terminal signal %q", kind)
		}
		message, _ := report["message"].(string)
		if len(message) > 2048 {
			return nil, invalid("terminal signal is too long")
		}
		message = strings.TrimSpace(strings.Map(func(ch rune) rune {
			if unicode.IsControl(ch) && ch != '\n' && ch != '\t' {
				return -1
			}
			return ch
		}, message))
		answersKey, _ := report["answers_key"].(bool)
		if viewer.watched == tile && (kind == "bell" && answersKey || kind == "command") {
			continue
		}
		signals = append(signals, terminalSignal{tile, kind, message, answersKey})
	}
	if len(signals) == 0 {
		return result, nil
	}
	// zmx is queried outside the board lock. Recheck the opening and the reporter after it answers.
	var sessions map[string]session.Session
	if slices.ContainsFunc(signals, func(s terminalSignal) bool { return s.kind != "submit" && s.kind != "command" }) {
		sessions = r.ownSessions()
	}
	if current, open := r.reg.Board(b.ID()); !open || current != b || viewer.board != b {
		return result, nil
	}
	return result, b.Sending(func() error {
		for _, s := range signals {
			terminal, ok := b.Objects()[s.tile]
			if !ok || terminal.Type != model.Terminal || board.TerminalHost(terminal) != "" || r.terminalReporter(b, s.tile) != viewer {
				continue
			}
			watched := viewer.watched == s.tile
			if s.kind == "submit" {
				if err := b.NotifyingAgentSubmitted(s.tile); err != nil {
					return err
				}
				continue
			}
			var shell, program string
			var atPrompt bool
			if live, ok := sessions[s.tile]; ok && live.Carries(r.Owns.Labels(b.ID(), s.tile), mergedInto(b)...) {
				shell, program, atPrompt = session.ForegroundProgram(live.PID)
			}
			if s.kind == "prompt" {
				if atPrompt {
					if err := b.TerminalAtPrompt(s.tile); err != nil {
						return err
					}
				}
				continue
			}
			bell := s.kind == "bell"
			if bell {
				switch {
				case program != "":
					s.message = program + " rang the bell"
				case s.message != "":
					s.message = "Bell after `" + s.message + "`"
				case shell != "":
					s.message = shell + " rang the bell"
				default:
					s.message = "The shell rang the bell"
				}
			} else if s.kind == "command" {
				program = ""
			} else if s.message == "" {
				s.message = "Notification"
			}
			if err := b.TerminalNotice(s.tile, s.message, program, watched, bell, s.answersKey); err != nil {
				return err
			}
		}
		return nil
	}, replyLine(rid, &result))
}
