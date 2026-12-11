package board

import (
	"maps"
	"sort"
	"time"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/question"
)

// maxExpiryWait is the longest the expiry timer sleeps; it checks again after.
const maxExpiryWait = 24 * time.Hour

// QuestionToCreate is Board.questionToCreate: `object.create` props for a question:
// question.Creating, the host delay when that is not the historical 10 and the call
// gave no archiveAfter, then validated. An explicit value, valid or not, is left for validation.
func (b *Board) QuestionToCreate(props map[string]any, caller string) (map[string]any, error) {
	props = question.Creating(props, caller)
	// A host default of 10 stays absent so a new question matches the historical implicit delay.
	if b.defaultQuestionArchiveAfter != question.DefaultArchiveAfter && props["archiveAfter"] == nil {
		props["archiveAfter"] = b.defaultQuestionArchiveAfter
	}
	if problem, bad := question.Problem(props, nil); bad {
		return nil, InvalidParams("%s", problem)
	}
	return props, nil
}

// QuestionUpdate is Board.questionUpdate: what an update of object id writes: the patch (the
// call's `props` as received, has saying whether it gave one) validated, `answer.at` and
// `answer.by` stamped when it answers the question, and, when it closes the question and the
// call gave no frame, the frame shrunk to the closed tile (closedFrame). Anything else passes
// through: the props are the patch when it is an object, else nil.
func (b *Board) QuestionUpdate(id string, patch any, has bool, frame *model.Frame, caller string, now time.Time) (map[string]any, *model.Frame, error) {
	before, err := b.Object(id)
	if err != nil {
		return nil, nil, err
	}
	fields, _ := patch.(map[string]any)
	if before.Type != model.Question || !has {
		return fields, frame, nil
	}
	if problem, bad := question.Problem(patch, &before); bad {
		return nil, nil, InvalidParams("%s", problem)
	}
	if question.StatusOf(before.Props) != question.Open {
		return fields, frame, nil
	}
	merged, _ := model.Merge(before.Props, fields).(map[string]any)
	status := question.StatusOf(merged)
	if answer, ok := merged["answer"].(map[string]any); ok && status == question.Answered {
		answer["at"] = question.Stamp(now)
		answer["by"] = model.ActorFor(caller).JSON()
		if correct, ok := merged["correct"].(string); ok {
			if option, ok := answer["option"].(string); ok {
				answer["correct"] = option == correct
			}
		}
		fields, _ = model.Merge(fields, map[string]any{"answer": answer}).(map[string]any)
		merged, _ = model.Merge(before.Props, fields).(map[string]any)
	}
	if status == question.Open || frame != nil {
		return fields, frame, nil
	}
	return fields, closedFrame(before, merged), nil
}

// closedFrame is Board.closedFrame: a closing question's frame: no taller than the closed tile
// (at its zoom), where it was. Nil when it already is.
func closedFrame(before model.Object, props map[string]any) *model.Frame {
	w, h := question.Size(props)
	_, height := measure.Zoomed(w, h, measure.ZoomOf(props))
	if !(height < before.Frame.H) {
		return nil
	}
	return &model.Frame{X: before.Frame.X, Y: before.Frame.Y, W: before.Frame.W, H: height}
}

// answeredHeader is Board.answeredHeader: the block header over an answered question's hand-off
// to its asker.
func answeredHeader(id string) string { return "Your question " + id + " was answered (easl ask):" }

// questionWritten is Board.questionWritten: after a write or a restore of a question (Board.write,
// restore): the hand-off of its answer waits for the asker only while the question is answered.
// One just answered is handed to its asker's terminal, when that is a terminal on this board, as a
// mention of the question delivered with its next prompt (HandOff), never typed into what the
// agent is writing. One no longer answered (reverted with a failed batch) takes back a hand-off
// not yet drained.
func (b *Board) questionWritten(before, after model.Object) {
	was, now := question.StatusOf(before.Props), question.StatusOf(after.Props)
	if was == question.Answered && now != question.Answered {
		b.withdrawAnswer(after.ID)
		return
	}
	if was != question.Open || now != question.Answered {
		return
	}
	asker, _ := after.Props["asker"].(map[string]any)
	tile, ok := asker["tile"].(string)
	if !ok || b.objects[tile].Type != model.Terminal {
		return
	}
	target := map[string]any{"kind": "object", "object": after.ID}
	_, _ = b.HandOff([]map[string]any{target}, tile, "", "", false, answeredHeader(after.ID))
}

// withdrawAnswer drops the waiting hand-off of question id's answer, from whichever terminal it
// waits for.
func (b *Board) withdrawAnswer(id string) {
	for terminal, waiting := range b.handoffs {
		var left []Handoff
		for _, h := range waiting {
			if answerOf(h) != id {
				left = append(left, h)
			}
		}
		switch {
		case len(left) == len(waiting):
		case len(left) == 0:
			forget(b, b.handoffs, terminal)
		default:
			keep(b, b.handoffs, terminal)
			b.handoffs[terminal] = left
		}
	}
}

// answerOf is the question whose answer h hands off, "" for any other hand-off.
func answerOf(h Handoff) string {
	id, _ := h.Mention.Target["object"].(string)
	if h.From != "" || h.Mention.Target["kind"] != "object" || id == "" || h.Header != answeredHeader(id) {
		return ""
	}
	return id
}

// handoffStands is Board.handoffStands: still to be delivered: anything but a question's answer
// hand-off, and that one only while its question is there and answered (the drain's guard;
// questionWritten keeps it so).
func (b *Board) handoffStands(h Handoff) bool {
	id := answerOf(h)
	if id == "" {
		return true
	}
	q, ok := b.objects[id]
	return ok && q.Type == model.Question && question.StatusOf(q.Props) == question.Answered
}

// ExpireQuestions is Board.expireQuestions: open questions whose `expiresAt` is at or before now
// become `expired`, frames shrunk as a closing question's are, written by the app itself (no undo
// step), each as an API write (settle). Returns the ids of those expired.
func (b *Board) ExpireQuestions(now time.Time) []string {
	var due []string
	for id, o := range b.objects {
		if o.Type != model.Question || b.settleHeld[id].After(now) {
			continue
		}
		spec := question.Read(o.Props)
		if spec.Status == question.Open && spec.ExpiresAt != nil && !spec.ExpiresAt.After(now) {
			due = append(due, id)
		}
	}
	sort.Strings(due)
	expired := due[:0]
	for _, id := range due {
		before, ok := b.objects[id]
		if !ok {
			continue
		}
		patch := map[string]any{"status": string(question.Expired)}
		merged, _ := model.Merge(before.Props, patch).(map[string]any)
		if b.settle(id, now, func() error {
			_, err := b.Update(id, nil, closedFrame(before, merged), nil, patch, "", SystemActor)
			return err
		}) {
			expired = append(expired, id)
		}
	}
	return expired
}

// ArchiveQuestions is Board.archiveQuestions: closed questions whose archive deadline is at or
// before now become archived. Status, answer and frame stay. Written by the app itself (no undo
// step), each as an API write (settle). Returns the ids of those archived.
func (b *Board) ArchiveQuestions(now time.Time) []string {
	var due []string
	for id, o := range b.objects {
		if o.Type != model.Question || b.settleHeld[id].After(now) {
			continue
		}
		if at, ok := question.Read(o.Props).ArchiveAt(o.UpdatedAt); ok && !at.After(now) {
			due = append(due, id)
		}
	}
	sort.Strings(due)
	archived := due[:0]
	for _, id := range due {
		if _, ok := b.objects[id]; !ok {
			continue
		}
		if b.settle(id, now, func() error {
			_, err := b.Update(id, nil, nil, nil, map[string]any{"archived": true}, "", SystemActor)
			return err
		}) {
			archived = append(archived, id)
		}
	}
	return archived
}

// settleRetry is how long easld's own write that it couldn't send waits before it is tried again:
// an object's deletion past its expires, an ask's expiry or archiving (settle, archiveDue), a
// composer queue's expiry (ExpireComposerPrompts). A board held past the line isn't measured
// again each time its timer fires.
const settleRetry = time.Minute

// settle writes easld's own change of object id, its deletion past its expires, an ask's expiry or
// its archiving, as an API write (Sending), measured as any is, with all that follows from it
// (arrows let go, groups refit): one that would leave a line easld can't send is left unwritten,
// unheard, to be tried again once settleRetry has passed. Whether it was written.
func (b *Board) settle(id string, now time.Time, write func() error) bool {
	if err := b.Sending(write, nil); err != nil {
		b.hold(id, now)
		return false
	}
	delete(b.settleHeld, id)
	return true
}

// hold leaves easld's own write of object id that it couldn't send until settleRetry after now.
func (b *Board) hold(id string, now time.Time) {
	if b.settleHeld == nil {
		b.settleHeld = map[string]time.Time{}
	}
	b.settleHeld[id] = now.Add(settleRetry)
}

// ExpireObjects deletes the objects whose expires is at or before now, written by easld itself (no
// undo step), each as an API write (settle) with its follow tiles, the arrows it lets go and the
// groups it refits. Returns the ids of those deleted.
func (b *Board) ExpireObjects(now time.Time) []string {
	var due []string
	for id, o := range b.objects {
		if o.Expires != nil && !o.Expires.After(now) && !b.settleHeld[id].After(now) {
			due = append(due, id)
		}
	}
	sort.Strings(due)
	deleted := due[:0]
	for _, id := range due {
		if _, ok := b.objects[id]; !ok {
			continue
		}
		if b.settle(id, now, func() error {
			return b.unrecorded(func() error { return b.delete(id, "", SystemActor) })
		}) {
			deleted = append(deleted, id)
		}
	}
	return deleted
}

// ScheduleQuestionExpiry requires callers to hold Lock while changing the schedule.
func (b *Board) ScheduleQuestionExpiry() { b.scheduleQuestionExpiry(time.Now()) }

func (b *Board) scheduleQuestionExpiry(now time.Time) {
	b.StopQuestionExpiry()
	if b.closed {
		return
	}
	var next time.Time
	found := false
	for _, o := range b.objects {
		if o.Expires != nil {
			at := *o.Expires
			if held := b.settleHeld[o.ID]; held.After(at) {
				at = held
			}
			if !found || at.Before(next) {
				next, found = at, true
			}
		}
		if o.Type != model.Question {
			continue
		}
		spec := question.Read(o.Props)
		var at time.Time
		var due bool
		if spec.Status == question.Open {
			if spec.ExpiresAt != nil {
				at, due = *spec.ExpiresAt, true
			}
		} else {
			at, due = spec.ArchiveAt(o.UpdatedAt)
		}
		if held := b.settleHeld[o.ID]; held.After(at) {
			at = held
		}
		if due && (!found || at.Before(next)) {
			next, found = at, true
		}
	}
	for id := range b.settleHeld {
		if _, ok := b.objects[id]; !ok {
			delete(b.settleHeld, id)
		}
	}
	if !found || b.Lock == nil {
		return
	}
	b.expirySeq++
	seq := b.expirySeq
	lock := b.Lock
	b.questionExpiry = time.AfterFunc(min(max(0, next.Sub(now)), maxExpiryWait), func() {
		lock.Lock()
		defer lock.Unlock()
		if b.closed || b.expirySeq != seq {
			return
		}
		b.questionExpiry = nil
		now := time.Now()
		b.ExpireObjects(now)
		b.ExpireQuestions(now)
		b.ArchiveQuestions(now)
		b.ScheduleQuestionExpiry()
	})
}

// StopQuestionExpiry cancels the pending expiry check (the board closed, or is about to be
// rescheduled).
func (b *Board) StopQuestionExpiry() {
	b.expirySeq++
	if b.questionExpiry != nil {
		b.questionExpiry.Stop()
		b.questionExpiry = nil
	}
}

// dueArchives is the closed asks already past their archive deadline at now, sorted.
func (b *Board) dueArchives(now time.Time) []string {
	var due []string
	for id, o := range b.objects {
		if o.Type != model.Question {
			continue
		}
		if at, ok := question.Read(o.Props).ArchiveAt(o.UpdatedAt); ok && !at.After(now) {
			due = append(due, id)
		}
	}
	sort.Strings(due)
	return due
}

// archiveStored archives ask id as a board file opening does (archiveDue): the flag alone, with
// no revision, stamp or step. Inside a write running (Sending), it is kept to be put back.
func (b *Board) archiveStored(id string) {
	o := b.objects[id]
	b.touch(id)
	was := o
	o.Props = maps.Clone(o.Props)
	o.Props["archived"] = true
	b.indexed(&was, &o)
	b.objects[id] = o
	b.edits++
}

// archiveDue archives the closed asks already past their archive deadline as the board opens,
// before anything is said of it: the flag alone, with no revision, stamp or step, the groups around
// them refit as a board file loads them (refitStored). Each is an API write (Sending): one that
// would leave a line easld can't send is left to ArchiveQuestions once settleRetry has passed.
// Whether any was archived.
func (b *Board) archiveDue(now time.Time) bool {
	archived := false
	for _, id := range b.dueArchives(now) {
		if err := b.Sending(func() error {
			b.archiveStored(id)
			b.refitStored()
			return nil
		}, nil); err != nil {
			b.hold(id, now)
			continue
		}
		archived = true
	}
	return archived
}
