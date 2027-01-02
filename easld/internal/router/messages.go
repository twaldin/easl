package router

import (
	"context"
	"errors"
	"fmt"
	"math"
	"regexp"
	"slices"
	"strings"
	"time"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/mention"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// Peer messages (docs/contracts.md, Peer messages): agent.prompt to a terminal whose
// integration takes messages queues out of band (Board.QueueMessage), and that integration
// takes them with agent.inbox. A port of ApiRouter.swift's queueMessage, inbox and their helpers.

// inboxWaiter is an agent.inbox long poll waiting for a message to its terminal, with that
// request's capability (protocol, wakeOnly).
type inboxWaiter struct {
	id       any
	conn     Conn
	tile     string
	lease    int
	protocol int
	wakeOnly bool
	timer    *time.Timer
}

// messageHold names a delivery agent.inbox handed out: by terminal and id, since a sender's own
// id (agent.prompt `message`) may name a message to each of several terminals, and by kind,
// since a page message's notice and data are held and acked independently.
type messageHold struct {
	tile, message string
	kind          holdKind
}

// holder is the poll that holds a delivery: its connection, and its own number, so a poll never
// takes for its own what a later poll on that connection was handed (the same id queued again).
type holder struct {
	conn Conn
	poll uint64
}

// newHolder is a fresh poll's holder on c.
func (r *Router) newHolder(c Conn) holder {
	r.pollSeq++
	return holder{c, r.pollSeq}
}

type holdKind int

const (
	holdOrdinary holdKind = iota
	holdPageData
	holdPageNotice
)

// preparedItem is a message's inbox rendering made ahead, with its size in a batch; fits false,
// it cannot fit one alone or outgrew the render budget (overflowed).
type preparedItem struct {
	item       map[string]any
	bytes      int
	fits       bool
	overflowed bool
	// unsized: item was not encoded under the lock (sizeWithin); bytes and fits wait for it.
	unsized bool
}

func holdOf(tile string, m board.Message, wakeOnly bool) messageHold {
	switch {
	case m.HTML == "":
		return messageHold{tile, m.ID, holdOrdinary}
	case wakeOnly:
		return messageHold{tile, m.ID, holdPageNotice}
	}
	return messageHold{tile, m.ID, holdPageData}
}

// queueMessage is an out-of-band agent.prompt: queued for terminal, whose integration takes it
// with agent.inbox; nothing is typed, so none of typing's refusals apply. From a terminal
// (caller, honoured when it is a terminal on an open board) the message is the agent's; with a
// label (`from`) or none, the user's. It is refused when its rendering cannot fit an inbox batch
// alone: text longer than a batch at once, unrendered. Rendering reads its mentions' files, git
// objects and image headers with the registry's lock let go (mention.Reads); the lock taken
// again, the recipient is checked again as ApiRouter.swift does: board open and not closing,
// terminal still there, not restarting or exited, taking messages, in the same agent session.
// A poll waiting for it takes the rendering made here. With an id (`message`) already queued
// for the terminal it answers with that message and queues nothing (duplicateMessage): a sender
// whose call timed out sends the same id again. The message is queued as an API write
// (Board.Sending) with its reply to request rid: one easld couldn't send queues nothing.
func (r *Router) queueMessage(ctx context.Context, rid any, text string, terminal model.Object, b *board.Board, mentions []any, caller, label, when, id string) (any, error) {
	if queued, ok := queuedMessage(b, terminal.ID, id); ok {
		return r.duplicateMessage(rid, queued, terminal, b)
	}
	// The text and a label render as they are, so together longer than a batch nothing fits.
	if len(text)+len(label) > board.InboxBytes {
		return nil, invalid("%s; nothing was queued", board.InboxBytesReason)
	}
	sender := ""
	if caller != "" {
		if owner, ok := r.reg.Containing(caller); ok && owner.Objects()[caller].Type == model.Terminal {
			sender = caller
		}
	}
	session := b.AgentSession(terminal.ID)
	reads := mention.NewReads(board.InboxBytes)
	revision := b.Revision()
	labels := board.NewLabels()
	// messageID: the message keeps one id however many times it is built, its mentions' labels
	// and render made with the lock let go (mention.Labels, mention.Context) taken by the next.
	messageID := id
	if messageID == "" {
		messageID = model.NewID("msg")
	}
	for changes, learnt := 0, 0; ; {
		senders := board.NewSenders(labels)
		targets := make([]map[string]any, len(mentions))
		for i, m := range mentions {
			target, err := promptMention(m, b, reads)
			if err != nil {
				return nil, err
			}
			targets[i] = target
		}
		if reads.Complete() {
			attached, err := b.MessageMentions(targets, messageID, reads)
			if err != nil {
				return nil, err
			}
			message := board.NewMessage(text, sender, label, when, attached)
			message.ID = messageID
			boards := r.reg.SortedBoards()
			if !b.SenderUnclassified(message, boards, senders) {
				if b.SenderTooLong(message, boards, senders) {
					return nil, invalid("%s; nothing was queued", board.InboxBytesReason)
				}
				item := b.InboxMessageReading(message, terminal.ID, boards, reads, senders)
				if reads.Complete() {
					if reads.Overflowed() {
						return nil, invalid("%s; nothing was queued", board.InboxBytesReason)
					}
					itemBytes, fits := renderedBytes(item)
					if !fits {
						return nil, invalid("%s; nothing was queued", board.InboxBytesReason)
					}
					if ctx.Err() != nil {
						return nil, errClosing
					}
					if err := b.Sending(func() error { return b.QueueMessage(message, terminal.ID) }, func(bool) int {
						return lineLen(okReply(rid, r.messageResult(message, terminal, b, false)))
					}); err != nil {
						return nil, err
					}
					r.prepared = map[messageHold]preparedItem{{terminal.ID, message.ID, holdOrdinary}: {item, itemBytes, true, false, false}}
					r.serveInboxKnowing(terminal.ID, b, labels)
					r.prepared = nil
					return r.messageResult(message, terminal, b, false), nil
				}
			}
		}
		if changes == maxReadChanges {
			return nil, fail(api.CodeUnavailable, "the files %s's mentions name kept changing while easl read them, so nothing was queued; send again", terminal.ID)
		}
		if senders.Renamed() {
			if learnt == maxReadChanges {
				return nil, fail(api.CodeUnavailable, "the sender's name or title kept changing while easl read it, so nothing was queued; send again")
			}
			learnt++
		}
		r.reg.Mu.Unlock()
		r.fetch(reads, ctx)
		labels.Learn(senders)
		r.reg.Mu.Lock()
		if ctx.Err() != nil {
			return nil, errClosing
		}
		if b.Revision() != revision {
			revision = b.Revision()
			changes++
		}
		if current, open := r.reg.Board(b.ID()); !open || current != b {
			return nil, fail(api.CodeNotFound, "board %s was closed", b.ID())
		}
		if _, err := r.availableBoard(b); err != nil {
			return nil, err
		}
		current, ok := b.Objects()[terminal.ID]
		if !ok {
			return nil, fail(api.CodeNotFound, "terminal %s was closed", terminal.ID)
		}
		terminal = current
		if queued, ok := queuedMessage(b, terminal.ID, id); ok {
			return r.duplicateMessage(rid, queued, terminal, b)
		}
		if _, restarting := r.restarts[terminal.ID]; restarting && !board.ManagedAttach(terminal) {
			return nil, restartingFailure(terminal.ID)
		}
		if r.noteIntegrationGone(b, terminal.ID) || b.AgentExited(terminal.ID) {
			return nil, agentExited(terminal)
		}
		if !board.TakesMessages(terminal) || b.AgentSession(terminal.ID) != session {
			return nil, fail(api.CodeUnavailable, "%s's agent session ended while the message was being sent (its agent was released, exited, "+
				"or another session took the terminal), so nothing was queued; agent.list shows what runs there now", terminal.ID)
		}
	}
}

// duplicateMessage is queueMessage's answer to request rid for a message already queued for
// terminal with the sender's id: that message, measured as the first send's reply was, against
// the terminal and its aliases as they are now and this request's id: one easld couldn't send
// is refused (too_large), and nothing was queued either way.
func (r *Router) duplicateMessage(rid any, queued board.Message, terminal model.Object, b *board.Board) (any, error) {
	result := r.messageResult(queued, terminal, b, true)
	if err := replyFits(b, rid, result); err != nil {
		return nil, err
	}
	return result, nil
}

// errClosing refuses a prompt easld's shutdown (Router.Shutdown) overtook before it queued.
var errClosing = fail(api.CodeUnavailable, "easld is closing, so nothing was queued; send again once it is back")

// queuedMessage is the message with the sender's own id (agent.prompt `message`) already
// queued for terminal.
func queuedMessage(b *board.Board, terminal, id string) (board.Message, bool) {
	if id != "" {
		for _, queued := range b.Messages(terminal) {
			if queued.ID == id {
				return queued, true
			}
		}
	}
	return board.Message{}, false
}

// noteIntegrationGone: the message integration in terminal tile reported a pid on this machine
// (agent.report `pid`) that no longer runs, so it died without its release; it is ended
// (Board.MessageIntegrationDied, as an API write: Board.Sending), and the request that found it
// is refused, whatever the tile takes next. A pid that runs, none reported, or a hosted
// terminal's proves nothing. A signal-0 probe: no process starts, and nothing runs while
// terminals idle. An end easld couldn't send is left unwritten, to be found again by the next
// request; this one is refused all the same.
func (r *Router) noteIntegrationGone(b *board.Board, tile string) bool {
	terminal, ok := b.Objects()[tile]
	if ok && board.ManagedLeaseExpired(terminal, time.Now()) {
		_ = b.Sending(func() error { return b.ExpireManagedLease(tile) }, nil)
		return false // The viewer remains, but there is no live peer integration.
	}
	if !ok || !board.TakesMessages(terminal) || board.TerminalHost(terminal) != "" {
		return false
	}
	pid, reported := board.TruncInt(asMap(terminal.Props["agent"])["pid"])
	if !reported || pid < 1 || pid > math.MaxInt32 || processLives(pid) {
		return false
	}
	_ = b.Sending(func() error {
		b.MessageIntegrationDied(tile)
		return nil
	}, nil)
	return true
}

// noticesDropped: a committed deletion took pending gesture notices for terminals along, which
// can end a wait on them.
func (r *Router) noticesDropped(b *board.Board, terminals []string) {
	for _, w := range append([]*waiter(nil), r.waiters...) {
		if slices.Contains(terminals, w.tile) {
			r.recheck(w)
		}
	}
}

// messageResult is agent.prompt's result for message, queued for terminal: now, or by an
// earlier attempt with its id (duplicate).
func (r *Router) messageResult(message board.Message, terminal model.Object, b *board.Board, duplicate bool) map[string]any {
	result := map[string]any{
		"agent":       r.agentEntry(terminal, b),
		"submittedAt": model.FileTime(message.QueuedAt),
		"waitable":    true,
		"delivery":    "message",
		"message":     message.ID,
	}
	if len(message.Mentions) > 0 {
		result["mentions"] = board.MentionsJSON(message.Mentions)
	}
	if duplicate {
		result["duplicate"] = true
	}
	return result
}

// messageID is agent.prompt's `message`: an id of the sender's own, the same on every attempt
// at one message ("" when absent).
func messageID(p map[string]any) (string, error) {
	value, present := p["message"]
	if !present || value == nil {
		return "", nil
	}
	id, _ := value.(string)
	if !messageIDPattern.MatchString(id) {
		return "", invalid("message is the id the message gets, the same on every attempt to send it: msg_ and 8 to 64 letters, digits, _ or -")
	}
	return id, nil
}

var messageIDPattern = regexp.MustCompile(`^msg_[A-Za-z0-9_-]{8,64}$`)

// inbox is agent.inbox: a terminal's integration acks what it delivered, then takes what waits
// for it (held by this connection until acked, offered again once it closes), or waits up to
// waitMs for a message. Ordinary messages go to every protocol; without wakeOnly, protocol ≥ 2
// also reads page data, escaped and labeled; with wakeOnly, protocol ≥ 3 also takes ID-only
// notices of gesture-authorized page messages, acked with noticeAck, which keeps their data.
func (r *Router) inbox(id any, p map[string]any, c Conn) (any, error) {
	tile, err := str(p, "tile")
	if err != nil {
		return nil, err
	}
	b, err := r.boardForObject(tile)
	if err != nil {
		return nil, err
	}
	if b.Objects()[tile].Type != model.Terminal {
		return nil, invalid("%s is not a terminal tile", tile)
	}
	waitMs, _ := intParam(p, "waitMs")
	if waitMs < 0 || waitMs > 60_000 {
		return nil, invalid("waitMs is from 0 to 60000")
	}
	protocol := 1
	if v, present := p["protocol"]; present && v != nil {
		n, ok := v.(float64)
		if !ok || n != math.Trunc(n) || n < math.MinInt64 || n >= math.MaxInt64 {
			return nil, invalid("protocol must be a representable integer")
		}
		protocol = int(n)
	}
	if protocol < 1 {
		return nil, invalid("protocol is at least 1")
	}
	if v, present := p["wakeOnly"]; present && v != nil {
		if _, ok := v.(bool); !ok {
			return nil, invalid("wakeOnly must be a boolean")
		}
	}
	noticeAck, hasNoticeAck := p["noticeAck"]
	if noticeAck != nil {
		items, ok := noticeAck.([]any)
		for _, x := range items {
			if _, isString := x.(string); !isString {
				ok = false
			}
		}
		if !ok {
			return nil, invalid("noticeAck must be an array of message ids")
		}
	}
	wakeOnly := boolParam(p, "wakeOnly")
	if hasNoticeAck && (!wakeOnly || protocol < board.PageNoticeProtocol) {
		return nil, invalid("noticeAck requires wakeOnly: true and protocol ≥ %d", board.PageNoticeProtocol)
	}
	var lease int
	if v := p["lease"]; v != nil {
		var ok bool
		if lease, ok = model.Int(v); !ok || lease <= 0 {
			return nil, invalid("lease must be a positive integer")
		}
	}
	if err := b.CheckInboxLease(tile, lease); err != nil {
		return nil, err
	}
	delivered := false
	if ack := strings_(p["ack"]); len(ack) > 0 {
		delivered = len(b.AckMessages(ack, tile, false)) > 0
		for _, message := range ack {
			delete(r.messageHolds, messageHold{tile, message, holdOrdinary})
		}
		if !wakeOnly && protocol >= board.PageDataProtocol {
			delivered = len(b.AckMessages(ack, tile, true)) > 0 || delivered
			for _, message := range ack {
				delete(r.messageHolds, messageHold{tile, message, holdPageData})
				delete(r.messageHolds, messageHold{tile, message, holdPageNotice})
			}
		}
	}
	if receipts := strings_(noticeAck); len(receipts) > 0 {
		delivered = b.AckHTMLNotices(receipts, tile) || delivered
		for _, message := range receipts {
			delete(r.messageHolds, messageHold{tile, message, holdPageNotice})
		}
	}
	if delivered {
		r.messagesDelivered(tile, b, boolParam(p, "started"))
	}
	r.releaseClosed()
	h := r.newHolder(c)
	offered := r.offer(tile, b, h, protocol, wakeOnly)
	if len(offered) > 0 || waitMs == 0 {
		return r.readInbox(offered, tile, b, h, lease, protocol, wakeOnly)
	}
	w := &inboxWaiter{id: id, conn: c, tile: tile, lease: lease, protocol: protocol, wakeOnly: wakeOnly}
	r.inboxWaiters = append(r.inboxWaiters, w)
	w.timer = time.AfterFunc(time.Duration(waitMs)*time.Millisecond, func() {
		r.reg.Mu.Lock()
		defer r.reg.Mu.Unlock()
		for i, x := range r.inboxWaiters {
			if x == w {
				r.inboxWaiters = append(r.inboxWaiters[:i:i], r.inboxWaiters[i+1:]...)
				if err := b.CheckInboxLease(tile, w.lease); err != nil {
					w.conn.Send(failureReply(w.id, err))
				} else {
					w.conn.Send(okReply(w.id, map[string]any{"messages": []any{}}))
				}
				return
			}
		}
	})
	return nil, nil
}

// offer is at most one inbox batch of the deliveries for tile that this request's capability
// takes and no open connection holds, now held by h; none while agent.restart has a client
// kill and relaunch it (restarts).
func (r *Router) offer(tile string, b *board.Board, h holder, protocol int, wakeOnly bool) []board.Message {
	terminal := b.Objects()[tile]
	if _, restarting := r.restarts[tile]; restarting && !board.ManagedAttach(terminal) {
		return nil
	}
	if board.ManagedAttach(terminal) && !board.TakesMessages(terminal) {
		return nil
	}
	pending := pendingFor(tile, b, protocol, wakeOnly)
	var free []board.Message
	for _, m := range pending {
		if len(free) == board.InboxCount {
			break
		}
		if wakeOnly && m.HTML != "" && !b.Notifies(m) {
			continue
		}
		// Held, even by a connection now closed: that one's holds go to the waiting polls first
		// (releaseClosed), never to whichever poll comes next.
		if _, held := r.messageHolds[holdOf(tile, m, wakeOnly)]; held {
			continue
		}
		free = append(free, m)
		r.messageHolds[holdOf(tile, m, wakeOnly)] = h
		r.watchHolds(h.conn)
	}
	return free
}

// releaseClosed: what polls on connections now closed held goes to the polls waiting for it,
// oldest first, ahead of any poll still to come.
func (r *Router) releaseClosed() {
	var tiles []string
	for hold, h := range r.messageHolds {
		if !h.conn.IsOpen() {
			delete(r.messageHolds, hold)
			if !slices.Contains(tiles, hold.tile) {
				tiles = append(tiles, hold.tile)
			}
		}
	}
	slices.Sort(tiles)
	for _, tile := range tiles {
		if b, err := r.boardForObject(tile); err == nil {
			r.serveInbox(tile, b)
		}
	}
}

// watchHolds: once c closes, what it holds is released (releaseClosed) then and there, not
// only when another poll comes.
func (r *Router) watchHolds(c Conn) {
	done := c.Done()
	if done == nil || r.watched[c] {
		return
	}
	r.watched[c] = true
	go func() {
		<-done
		r.reg.Mu.Lock()
		defer r.reg.Mu.Unlock()
		delete(r.watched, c)
		r.releaseClosed()
	}()
}

// pendingFor is tile's queue as a poll with protocol and wakeOnly reads it: its ordinary
// messages, and its page messages when it takes them.
func pendingFor(tile string, b *board.Board, protocol int, wakeOnly bool) []board.Message {
	if (wakeOnly && protocol >= board.PageNoticeProtocol) || (!wakeOnly && protocol >= board.PageDataProtocol) {
		return b.PendingMessages(tile)
	}
	return b.Messages(tile)
}

// maxReadChanges is how many times the board may change while a render's reads are made with
// the lock let go before the render settles for what it has.
const maxReadChanges = 4

// readInbox answers a poll with what offer held for h, rendered as inboxResult does with the
// mentions' reads (files, git objects, long notes and titles) made with the registry's lock let
// go (mention.Reads), and no further than the batch they make ends. Each message is rendered
// once while the board stays as it was; the lock taken again, what h still holds is taken from
// the queue as it is then. Reads go on as long as each round makes the reads the last lacked;
// once the board changed maxReadChanges times meanwhile, the messages rendered so far go and the
// rest are let go. Nothing is delivered to a terminal gone or restarting, on a board closed or
// closing, or over a connection closed. What a poll lets go of goes to the polls waiting for it.
func (r *Router) readInbox(messages []board.Message, tile string, b *board.Board, h holder, lease, protocol int, wakeOnly bool) (any, error) {
	reads, labels := mention.NewReads(board.InboxBytes), board.NewLabels()
	prepared := map[messageHold]preparedItem{}
	revision := b.Revision()
	ctx := h.conn.Context()
	for changes, learnt := 0, 0; ; {
		if !h.conn.IsOpen() || ctx.Err() != nil {
			r.letGo(messages, tile, h, wakeOnly)
			r.serveInbox(tile, b)
			return nil, fail(api.CodeUnavailable, "the connection closed or easld is closing")
		}
		if err := r.deliverable(tile, b, lease); err != nil {
			r.letGo(messages, tile, h, wakeOnly)
			if err == errRestarting {
				return map[string]any{"messages": []any{}}, nil
			}
			return nil, err
		}
		if b.Revision() != revision {
			revision = b.Revision()
			clear(prepared)
			changes++
		}
		senders := board.NewSenders(labels)
		complete, rendered := r.prepareBatch(messages, tile, b, wakeOnly, reads, senders, prepared)
		if complete || changes == maxReadChanges || senders.Renamed() && learnt == maxReadChanges {
			released := false
			if !complete {
				r.letGo(messages[rendered:], tile, h, wakeOnly)
				messages, released = messages[:rendered], true
			}
			r.prepared = prepared
			result, rest, _ := r.inboxResult(messages, tile, b, h, wakeOnly, senders, false)
			r.prepared = nil
			if released || rest {
				r.serveInboxKnowing(tile, b, labels)
			}
			return result, nil
		}
		if senders.Renamed() {
			learnt++
		}
		r.reg.Mu.Unlock()
		r.fetch(reads, ctx)
		labels.Learn(senders)
		for hold, p := range prepared {
			if p.unsized {
				p.bytes, p.fits = renderedBytes(p.item)
				p.unsized, p.fits = false, p.fits && !p.overflowed
				prepared[hold] = p
			}
		}
		r.reg.Mu.Lock()
		messages = r.stillHeld(messages, tile, b, h, protocol, wakeOnly)
	}
}

// errRestarting: a poll's terminal is held by agent.restart; it answers with nothing.
var errRestarting = errors.New("restarting")

// deliverable checks the terminal and lease again after an inbox read drops the registry lock.
func (r *Router) deliverable(tile string, b *board.Board, lease int) error {
	if current, open := r.reg.Board(b.ID()); !open || current != b {
		return fail(api.CodeNotFound, "board %s was closed", b.ID())
	}
	if _, err := r.availableBoard(b); err != nil {
		return err
	}
	terminal, ok := b.Objects()[tile]
	if !ok {
		return fail(api.CodeNotFound, "terminal %s was closed", tile)
	}
	if _, restarting := r.restarts[tile]; restarting && !board.ManagedAttach(terminal) {
		return errRestarting
	}
	return b.CheckInboxLease(tile, lease)
}

// prepareBatch renders into prepared, through reads, the messages it lacks, in order, each
// against a budget of its own, until the batch they make would end (complete) or a message
// lacks reads, its size unknown until they are made, waits to be sized with the lock let go
// (one rendered before it does), or its sender's label turns on a long string not classified
// (in senders.Unclassified): those after it are neither rendered nor read. rendered is how many
// messages lead the batch rendered.
func (r *Router) prepareBatch(messages []board.Message, tile string, b *board.Board, wakeOnly bool, reads *mention.Reads, senders *board.Senders, prepared map[messageHold]preparedItem) (complete bool, rendered int) {
	boards := r.reg.SortedBoards()
	size, count := len(`{"messages":[]}`), 0
	// meetRest has senders meet the senders of the messages from i on, so that the lock let go,
	// their names and titles are learnt, and what is learnt of them kept, in one pass.
	meetRest := func(i int) {
		for _, rest := range messages[i:] {
			b.SenderUnclassified(rest, boards, senders)
		}
	}
	// unsized: the first message whose item waits to be sized with the lock let go. The batch
	// waits for it, and no message after it not rendered yet is built or read meanwhile.
	unsized := -1
	stop := func(i int) (bool, int) {
		meetRest(i + 1)
		if unsized >= 0 {
			return false, unsized
		}
		return false, i
	}
	for i, m := range messages {
		if b.SenderUnclassified(m, boards, senders) {
			return stop(i)
		}
		hold := holdOf(tile, m, wakeOnly)
		p, ok := prepared[hold]
		if !ok && unsized >= 0 {
			return stop(i)
		}
		if !ok {
			reads.ResetBudget()
			switch {
			case wakeOnly && m.HTML != "":
				p.item = b.HTMLNotice(m)
			case b.MessageUnfit(m, boards, senders):
				// Unfit, for its sender alone or with its text: nothing is built (p.item nil).
			default:
				p.item = b.InboxMessageReading(m, tile, boards, reads, senders)
			}
			if !reads.Complete() {
				return stop(i)
			}
			if p.item != nil {
				p.overflowed = reads.Overflowed()
				sized := false
				p.bytes, p.fits, sized = sizeWithin(p.item, senders)
				p.unsized, p.fits = !sized, p.fits && !p.overflowed
			}
			prepared[hold] = p
		}
		if p.unsized && unsized < 0 {
			unsized = i
		}
		if unsized >= 0 || !p.fits {
			continue
		}
		if count > 0 && size+1+p.bytes > board.InboxBytes {
			return true, i
		}
		if count > 0 {
			size++
		}
		size += p.bytes
		count++
	}
	if unsized >= 0 {
		return false, unsized
	}
	return true, len(messages)
}

// stillHeld is messages as tile's queue holds them now, those h still holds, in its order.
func (r *Router) stillHeld(messages []board.Message, tile string, b *board.Board, h holder, protocol int, wakeOnly bool) []board.Message {
	held := map[messageHold]bool{}
	for _, m := range messages {
		held[holdOf(tile, m, wakeOnly)] = true
	}
	var still []board.Message
	for _, m := range pendingFor(tile, b, protocol, wakeOnly) {
		if hold := holdOf(tile, m, wakeOnly); held[hold] && r.messageHolds[hold] == h {
			still = append(still, m)
		}
	}
	return still
}

// letGo: h no longer holds messages.
func (r *Router) letGo(messages []board.Message, tile string, h holder, wakeOnly bool) {
	for _, m := range messages {
		if hold := holdOf(tile, m, wakeOnly); r.messageHolds[hold] == h {
			delete(r.messageHolds, hold)
		}
	}
}

// inboxResult renders what offer held for h (its prepared rendering when made ahead): page
// messages as ID-only notices for a wakeOnly request, as labeled data otherwise. A batch stops
// before it outgrows board.InboxBytes, or at a message whose mentions read files and that was
// not rendered ahead (those reads are never made under the lock), and h lets go of the rest
// (released), free for the next poll; a message that cannot fit even alone is dropped with one
// bounded outcome (dropUnfit), and the batch goes on. At a message it has no room left to
// encode (sizeWithin), it lets go of the rest, or, deferOnBudget, keeps them all held and
// answers nothing (deferred), for readInbox to size them with the lock let go.
func (r *Router) inboxResult(messages []board.Message, tile string, b *board.Board, h holder, wakeOnly bool, senders *board.Senders, deferOnBudget bool) (result map[string]any, released, deferred bool) {
	boards := r.reg.SortedBoards()
	rendered := make([]any, 0, len(messages))
	size := len(`{"messages":[]}`)
	for i, m := range messages {
		hold := holdOf(tile, m, wakeOnly)
		if b.SenderUnclassified(m, boards, senders) {
			// Its sender's label or address turns on names or titles not read under the lock:
			// a poll learns them with the lock let go.
			r.letGo(messages[i:], tile, h, wakeOnly)
			return map[string]any{"messages": rendered}, true, false
		}
		p, ok := r.prepared[hold]
		if ok && p.item == nil && !b.MessageUnfit(m, boards, senders) {
			// Rendered ahead as unfit for its sender, renamed since: taken as not rendered ahead,
			// its reads, if any, made by a poll with the lock let go.
			delete(r.prepared, hold)
			ok = false
		}
		switch {
		case !ok && r.needsReads(m, tile, wakeOnly, b, boards, senders):
			r.letGo(messages[i:], tile, h, wakeOnly)
			return map[string]any{"messages": rendered}, true, false
		case !ok:
			switch {
			case wakeOnly && m.HTML != "":
				p.item = b.HTMLNotice(m)
			case b.MessageUnfit(m, boards, senders):
			default:
				p.item = b.InboxMessage(m, tile, boards, senders)
			}
			if p.item != nil {
				sized := false
				if p.bytes, p.fits, sized = sizeWithin(p.item, senders); !sized {
					if deferOnBudget {
						return nil, false, true
					}
					r.letGo(messages[i:], tile, h, wakeOnly)
					return map[string]any{"messages": rendered}, true, false
				}
			}
		case p.item == nil:
			// Rendered ahead as unfit for its sender, unfit still: dropped.
		case p.overflowed:
			// Its mentions' context passed a batch: no sender makes it fit, and it is dropped.
		case !wakeOnly || m.HTML == "":
			// Rendered ahead: its sender is taken as it is now, as a sender on another board may
			// have gone, been renamed, or another taken its name, meanwhile.
			item, changed, unfit := b.RefreshSender(m, p.item, boards, senders)
			switch {
			case unfit:
				p.fits = false
			case changed:
				fits, sized := false, false
				if p.bytes, fits, sized = sizeWithin(item, senders); !sized {
					if deferOnBudget {
						return nil, false, true
					}
					r.letGo(messages[i:], tile, h, wakeOnly)
					return map[string]any{"messages": rendered}, true, false
				}
				p.item, p.fits = item, fits && !p.overflowed
			}
		}
		if !p.fits {
			r.dropUnfit(m, tile, b, wakeOnly)
			continue
		}
		if len(rendered) > 0 && size+1+p.bytes > board.InboxBytes {
			r.letGo(messages[i:], tile, h, wakeOnly)
			released = true
			break
		}
		if len(rendered) > 0 {
			size++
		}
		size += p.bytes
		rendered = append(rendered, p.item)
	}
	return map[string]any{"messages": rendered}, released, false
}

// needsReads: rendering m reads files, git objects or long titles (its mentions), unless it was
// rendered ahead, or names or titles of its sender's not read under the lock (senders, for this
// lock hold), rendered ahead or not.
func (r *Router) needsReads(m board.Message, tile string, wakeOnly bool, b *board.Board, boards []*board.Board, senders *board.Senders) bool {
	if m.HTML != "" {
		return false
	}
	if b.SenderUnclassified(m, boards, senders) {
		return true
	}
	_, prepared := r.prepared[holdOf(tile, m, wakeOnly)]
	return !prepared && len(m.Mentions) > 0
}

// renderedBytes is item's size in an inbox batch, and whether it fits one alone. It stops
// encoding once item outgrows a batch.
func renderedBytes(item map[string]any) (int, bool) {
	encoded, err := swiftjson.EncodeWithin(item, false, true, board.InboxBytes-len(`{"messages":[]}`))
	return len(encoded), !errors.Is(err, swiftjson.ErrTooLarge)
}

// sizeWithin is renderedBytes within the encoding senders' lock hold has room for: sized false,
// item takes more, and is sized with the lock let go.
func sizeWithin(item map[string]any, senders *board.Senders) (n int, fits, sized bool) {
	limit, room := board.InboxBytes-len(`{"messages":[]}`), senders.EncodeRoom()
	if room <= 0 {
		return 0, false, false
	}
	encoded, err := swiftjson.EncodeWithin(item, false, true, min(limit, room))
	switch {
	case err == nil:
		senders.Encoded(len(encoded))
		return len(encoded), true, true
	case room < limit:
		senders.Encoded(room)
		return 0, false, false
	}
	senders.Encoded(limit)
	return 0, false, true
}

// dropUnfit takes m, which cannot fit an inbox batch even alone (its mentions' context grew, or a
// board file held it), off tile's queue: an ordinary message bounces with the reason, a page
// message is logged in board.history.
func (r *Router) dropUnfit(m board.Message, tile string, b *board.Board, wakeOnly bool) {
	delete(r.messageHolds, holdOf(tile, m, wakeOnly))
	if m.HTML == "" {
		b.AckMessages([]string{m.ID}, tile, false)
		name, _ := board.AgentName(b.Objects()[tile])
		r.bounce(b, board.Bounce{Tile: tile, Name: name, Messages: []board.Message{m}}, board.InboxBytesReason)
		return
	}
	b.AckMessages([]string{m.ID}, tile, true)
	b.Activity.Record(board.KindMessage, board.SystemActor, b.Revision(), tile, model.Terminal,
		fmt.Sprintf("undelivered page message %s to %s: exceeded the %d-byte inbox batch limit; dropped", boundedID(m.ID), tile, board.InboxBytes), "")
	for _, w := range append([]*waiter(nil), r.waiters...) {
		if w.tile == tile {
			r.recheck(w)
		}
	}
}

// boundedID is a stored message's id for an outcome: a board file's id is unbounded, so at most
// 128 bytes of it.
func boundedID(id string) string {
	if len(id) > 128 {
		return strings.ToValidUTF8(id[:128], "\uFFFD")
	}
	return id
}

// serveInbox: a message reached tile's queue (or agent.restart or another poll let it go
// again), and each open long poll for it, oldest first, takes what its capability takes and
// nobody holds. A poll whose messages all render without reads is answered now; rendering can
// bounce a message and serve other polls, reshaping the list, so after each reply it looks again
// from the start. One whose messages read files, git objects or long notes keeps them held and
// is answered by readInbox on its own connection's goroutine (Conn.Go, answerWoken), which
// makes those reads with the lock let go; a connection closing takes none.
func (r *Router) serveInbox(tile string, b *board.Board) {
	r.serveInboxKnowing(tile, b, board.NewLabels())
}

func (r *Router) rejectStaleInboxes(tile string, b *board.Board) {
	kept := r.inboxWaiters[:0]
	for _, w := range r.inboxWaiters {
		if !w.conn.IsOpen() {
			w.timer.Stop()
			continue
		}
		if w.tile == tile {
			if err := b.CheckInboxLease(tile, w.lease); err != nil {
				w.timer.Stop()
				w.conn.Send(failureReply(w.id, err))
				continue
			}
		}
		kept = append(kept, w)
	}
	clear(r.inboxWaiters[len(kept):])
	r.inboxWaiters = kept
}

// serveInboxKnowing is serveInbox knowing what labels learnt of senders' names and titles.
func (r *Router) serveInboxKnowing(tile string, b *board.Board, labels *board.Labels) {
	r.rejectStaleInboxes(tile, b)
	if _, restarting := r.restarts[tile]; restarting && !board.ManagedAttach(b.Objects()[tile]) {
		return
	}
	boards, senders := r.reg.SortedBoards(), board.NewSenders(labels)
	for i := 0; i < len(r.inboxWaiters); {
		w := r.inboxWaiters[i]
		if w.tile != tile {
			i++
			continue
		}
		h := r.newHolder(w.conn)
		offered := r.offer(tile, b, h, w.protocol, w.wakeOnly)
		if len(offered) == 0 {
			i++
			continue
		}
		r.inboxWaiters = append(r.inboxWaiters[:i:i], r.inboxWaiters[i+1:]...)
		w.timer.Stop()
		if slices.ContainsFunc(offered, func(m board.Message) bool { return r.needsReads(m, tile, w.wakeOnly, b, boards, senders) }) {
			if !w.conn.Go(func() { r.answerWoken(w, h, offered) }) {
				r.letGo(offered, tile, h, w.wakeOnly)
			}
			continue
		}
		result, _, deferred := r.inboxResult(offered, tile, b, h, w.wakeOnly, senders, true)
		if deferred {
			// More to size than this lock hold encodes: answered by readInbox, as one that
			// reads.
			if !w.conn.Go(func() { r.answerWoken(w, h, offered) }) {
				r.letGo(offered, tile, h, w.wakeOnly)
			}
			continue
		}
		w.conn.Send(okReply(w.id, result))
		i = 0
	}
}

// answerWoken answers waiting poll w with messages, held for it by h, as readInbox renders
// them: on w's connection's own goroutine, under the lock it takes and lets go for the reads.
func (r *Router) answerWoken(w *inboxWaiter, h holder, messages []board.Message) {
	r.reg.Mu.Lock()
	defer r.reg.Mu.Unlock()
	b, err := r.boardForObject(w.tile)
	var result any
	if err == nil {
		result, err = r.readInbox(r.stillHeld(messages, w.tile, b, h, w.protocol, w.wakeOnly), w.tile, b, h, w.lease, w.protocol, w.wakeOnly)
	} else {
		r.letGo(messages, w.tile, h, w.wakeOnly)
	}
	if err != nil {
		w.conn.Send(failureReply(w.id, err))
		return
	}
	w.conn.Send(okReply(w.id, result))
}

// messagesDelivered: tile's integration delivered messages. One that started a new turn
// (started) is waited on as a prompt to an idle agent is, unless that turn already reported;
// one that joined the running turn ends with it.
func (r *Router) messagesDelivered(tile string, b *board.Board, started bool) {
	terminal, ok := b.Objects()[tile]
	if !ok {
		return
	}
	if state := stateOf(terminal); started && state != "working" && state != "blocked" && state != "unknown" {
		r.pendingPrompts[tile] = time.Now()
	}
	for _, w := range append([]*waiter(nil), r.waiters...) {
		if w.tile == tile {
			r.recheck(w)
		}
	}
}

// pageSend is page.send: what a page running in a viewer sends the agent that made it. Only the
// viewer knows whether the user just clicked or typed in the page (`gesture`); the rest is decided
// here.
func (r *Router) pageSend(rid any, p map[string]any) (any, error) {
	id, err := str(p, "id")
	if err != nil {
		return nil, err
	}
	b, err := r.heldBoard(p, id)
	if err != nil {
		return nil, err
	}
	page, err := b.Object(id)
	if err != nil {
		return nil, err
	}
	if page.Type != model.HTML {
		return nil, invalid("page.send requires an HTML tile")
	}
	payload, sends := p["payload"]
	submit, submits := p["submit"]
	if sends == submits {
		return nil, invalid("page.send takes either payload or submit")
	}
	gesture, now := boolParam(p, "gesture"), time.Now()
	var state map[string]any
	if submits {
		if !gesture {
			return nil, fail(api.CodeRefused, "Submit requires a fresh native click or key")
		}
		if payload, state, err = pageSubmission(page, asMap(submit), now); err != nil {
			return nil, err
		}
	}
	return r.htmlSend(rid, payload, page, b, state, gesture, now)
}

// pageSubmission is the message and the change of props.state of a page's Submit: the drafts it
// names move to `submitted`. They must be saved as the page shows them: what another viewer
// submitted or changed meanwhile is neither sent twice nor sent unseen.
func pageSubmission(page model.Object, submit map[string]any, now time.Time) (payload, state map[string]any, err error) {
	id, _ := submit["id"].(string)
	fields, _ := submit["fields"].(map[string]any)
	if !submissionIDPattern.MatchString(id) || len(fields) == 0 || len(fields) > 16 {
		return nil, nil, invalid("submit takes an id matching %s and 1 to 16 fields", submissionIDPattern)
	}
	saved := asMap(page.Props["state"])
	state = map[string]any{"submitted": map[string]any{"id": id, "at": model.FileTime(now), "fields": fields}}
	for key, shown := range fields {
		if key == "submitted" || key == "applied" {
			return nil, nil, invalid("submitted and applied cannot be submitted")
		}
		if !model.Equal(saved[key], shown) {
			return nil, nil, fail(api.CodeConflict, "%s has changed since the page showed it, so nothing was submitted", key)
		}
		state[key] = nil
	}
	return map[string]any{"submit": id, "fields": fields}, state, nil
}

// htmlSend is canvasKit.send (HtmlChannel.send), the host's native page-data writer: page's
// payload is queued, escaped, as data for the agent terminal that created page. mayStartTurn is
// true only when the viewer consumed a fresh native gesture for this send; false stores inert data
// that wakes nothing. state, a submission's change of the page's state, is one write with the
// message: a refusal leaves the drafts as they were, and an undo brings them back without
// recalling the message. An agent that takes no page messages may still look for submissions, so
// one is then recorded alone, and the reason is in the reply.
func (r *Router) htmlSend(rid, payload any, page model.Object, b *board.Board, state map[string]any, mayStartTurn bool, now time.Time) (map[string]any, error) {
	encoded, err := swiftjson.EncodeWithin(payload, false, true, board.HTMLPayloadBytes)
	if errors.Is(err, swiftjson.ErrTooLarge) {
		return nil, fail(api.CodeTooLarge, "message too large (limit %d bytes)", board.HTMLPayloadBytes)
	}
	if err != nil {
		return nil, invalid("malformed message: the payload is not JSON")
	}
	result := map[string]any{}
	creator, err := r.pageAgent(page, b)
	if err != nil {
		if state == nil || asFailure(err).Code != api.CodeUnsupported {
			return nil, err
		}
		result["reason"] = err.Error()
	}
	message := board.NewHTMLMessage(board.HTMLPayloadText(encoded), page.ID, mayStartTurn, now)
	if !mayStartTurn {
		// The page sends this in every viewer that shows it, and again whenever it loads.
		for _, waiting := range b.HTMLMessages(creator) {
			if waiting.HTML == page.ID && waiting.Text == message.Text {
				return map[string]any{"terminal": creator, "message": waiting.ID}, nil
			}
		}
	}
	err = b.SendingOrRollback(func() error {
		if creator != "" {
			if err := b.QueueHTMLMessage(message, creator, now); err != nil {
				return err
			}
			result["terminal"], result["message"] = creator, message.ID
		}
		if state == nil {
			return nil
		}
		o, err := b.Update(page.ID, nil, nil, nil, map[string]any{"state": state}, "", "")
		result["object"] = objectJSON(b.ReportedOne(o))
		return err
	}, replyLine(rid, &result))
	if err != nil {
		return nil, err
	}
	r.serveInbox(creator, b)
	return result, nil
}

// pageAgent is the terminal whose agent made page and takes its messages. The error says why there
// is none: unsupported, when it never takes any, or unavailable, when nobody is there now.
func (r *Router) pageAgent(page model.Object, b *board.Board) (string, error) {
	creator := page.CreatedBy.Tile
	if page.CreatedBy.Kind != "agent" {
		return "", fail(api.CodeUnsupported, "this tile was made by the user, so canvasKit.send has no agent terminal to send to")
	}
	r.noteIntegrationGone(b, creator)
	terminal, ok := b.Objects()[creator]
	_, elsewhere := r.reg.Containing(creator)
	switch {
	case !ok && elsewhere:
		return "", fail(api.CodeUnsupported, "the terminal that created this page (%s) is on another board: a page reaches only an agent on its own", creator)
	case !ok:
		return "", fail(api.CodeUnavailable, "the terminal that created this page (%s) is gone", creator)
	case terminal.Type != model.Terminal:
		return "", fail(api.CodeUnavailable, "the tile that created this page (%s) is not a terminal", creator)
	case b.AgentExited(creator), !board.RunsAgent(terminal) && b.AgentSession(creator) > 0:
		return "", fail(api.CodeUnavailable, "the agent in terminal %s that created this page exited: nothing takes its messages until an agent reports there again", creator)
	case !board.TakesMessages(terminal):
		return "", fail(api.CodeUnsupported, "the agent in terminal %s that created this page takes no messages: it needs an integration that takes them (agent.report protocol ≥ 1)", creator)
	case !board.TakesPageMessages(terminal):
		return "", fail(api.CodeUnsupported, "the agent in terminal %s that created this page does not take page messages: it needs an integration at protocol ≥ %d", creator, board.PageNoticeProtocol)
	}
	if _, restarting := r.restarts[creator]; restarting && !board.ManagedAttach(terminal) {
		return "", restartingFailure(creator)
	}
	return creator, nil
}

// bounce: messages whose receiver's agent session ended before its integration took them
// (Board.endAgentSession), or that cannot fit an inbox batch (reason), never dropped silently.
// Each goes back to a sending terminal whose integration takes messages, as a message from easl
// ("undelivered to bob@canvas: its first line…", or with a reason its id alone); a script's, or
// one whose sender takes no messages or has closed, is logged in the receiver's board.history
// (`message`), with a reason by its bounded id alone. Waits on the receiver look again.
func (r *Router) bounce(b *board.Board, bounce board.Bounce, reason string) {
	boards := r.reg.SortedBoards()
	// Named only by a bounce without reason: a reason's names the tile by its id.
	receiver := bounce.Tile
	if reason == "" {
		if terminal, ok := b.Objects()[bounce.Tile]; ok {
			receiver = board.Address(terminal, b, boards)
		} else if bounce.Name != "" {
			receiver = bounce.Name + "@" + board.BoardName(b.Root())
		}
	}
	for _, m := range bounce.Messages {
		delete(r.messageHolds, messageHold{bounce.Tile, m.ID, holdOrdinary})
		var notice string
		if reason != "" {
			notice = "undelivered message " + boundedID(m.ID) + " to " + bounce.Tile + ": " + reason
		} else {
			notice = "undelivered to " + receiver + ": " + board.Gist(m)
		}
		home, sent := r.reg.Containing(m.From)
		if m.From != "" && sent {
			if tile := home.Objects()[m.From]; board.TakesMessages(tile) {
				if err := home.QueueMessage(board.NewMessage(notice, "", board.BounceSender, "now", nil), m.From); err == nil {
					if reason != "" {
						b.Activity.Record(board.KindMessage, board.SystemActor, b.Revision(), bounce.Tile, model.Terminal, notice+"; dropped", "")
					}
					r.serveInbox(m.From, home)
					continue
				}
			}
		}
		if reason != "" {
			b.Activity.Record(board.KindMessage, board.SystemActor, b.Revision(), bounce.Tile, model.Terminal, notice+"; dropped", "")
			continue
		}
		from := m.Label
		switch {
		case from != "":
		case m.From != "" && sent:
			from = board.Address(home.Objects()[m.From], home, boards)
		case m.From != "":
			from = m.From
		default:
			from = board.ScriptName
		}
		b.Activity.Record(board.KindMessage, board.SystemActor, b.Revision(), bounce.Tile, model.Terminal, notice+" (from "+from+")", "")
	}
	for _, w := range append([]*waiter(nil), r.waiters...) {
		if w.tile == bounce.Tile {
			r.recheck(w)
		}
	}
}
