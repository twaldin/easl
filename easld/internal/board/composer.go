package board

import (
	"log"
	"maps"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode"

	"github.com/clipperhouse/uax29/v2/graphemes"
	"golang.org/x/text/cases"
	"golang.org/x/text/unicode/norm"

	"github.com/twaldin/easl/easld/internal/model"
)

const (
	composerLifetime    = 2 * time.Hour
	composerAnswerGrace = 2 * time.Second
	composerShortest    = 3
)

const (
	EventComposerReturned  = "composer.returned"
	EventComposerSubmitted = "composer.submitted"
)

// ComposerPrompt is one composer prompt waiting for its own submission drain
// (Composer.swift). Mentions are per-terminal copies. Origins are the staged ids
// those copies were made from, in the same order, so a commit or return can name
// the originals without broadcasting their targets.
type ComposerPrompt struct {
	ID              string
	Prompt          string
	Folded          string
	Mentions        []model.Mention
	Origins         []string
	Answer          bool
	QueuedAt        time.Time
	AnswerSettledAt *time.Time
	Viewer          string
	match           composerPattern
}

type composerKind int

const (
	composerReturned composerKind = iota
	composerSubmitted
)

type composerNotice struct {
	kind     composerKind
	viewer   string
	terminal string
	ids      []string
}

// Fold is ComposerPrompt.fold: Unicode case folding of letters, numbers and marks, normalized to NFC.
func Fold(text string) string {
	folded := cases.Fold().String(text)
	var b strings.Builder
	for _, r := range folded {
		if unicode.IsLetter(r) || unicode.IsNumber(r) || unicode.IsMark(r) {
			b.WriteRune(r)
		}
	}
	return norm.NFC.String(b.String())
}

type composerPattern struct {
	clusters []string
	fallback []int
}

func composerGraphemeCount(text string) int {
	count := 0
	for clusters := graphemes.FromString(text); clusters.Next(); {
		count++
	}
	return count
}

func compileComposerPattern(text string) composerPattern {
	pattern := composerPattern{clusters: make([]string, 0, composerGraphemeCount(text))}
	for clusters := graphemes.FromString(text); clusters.Next(); {
		pattern.clusters = append(pattern.clusters, clusters.Value())
	}
	if len(pattern.clusters) < composerShortest {
		return pattern
	}
	pattern.fallback = make([]int, len(pattern.clusters))
	for i, matched := 1, 0; i < len(pattern.clusters); i++ {
		for matched > 0 && pattern.clusters[i] != pattern.clusters[matched] {
			matched = pattern.fallback[matched-1]
		}
		if pattern.clusters[i] == pattern.clusters[matched] {
			matched++
		}
		pattern.fallback[i] = matched
	}
	return pattern
}

func (p ComposerPrompt) claimedBy(submitted string) bool {
	if len(p.match.clusters) < composerShortest {
		return p.Folded == submitted
	}
	matched := 0
	for clusters := graphemes.FromString(submitted); clusters.Next(); {
		cluster := clusters.Value()
		for matched > 0 && cluster != p.match.clusters[matched] {
			matched = p.match.fallback[matched-1]
		}
		if cluster == p.match.clusters[matched] {
			matched++
		}
		if matched == len(p.match.clusters) {
			return true
		}
	}
	return false
}

func SkipsDrain(text string, terminal model.Object) bool {
	trimmed := strings.TrimSpace(text)
	if trimmed == "" {
		return true
	}
	var first rune
	for _, r := range trimmed {
		first = r
		break
	}
	agent, _ := terminal.Props["agent"].(map[string]any)
	kind, _ := agent["kind"].(string)
	switch kind {
	case "claude", "codex", "gemini":
		return first == '/' || first == '!'
	case "omp", "omp-managed":
		return first == '/' || first == '!' || first == '$'
	default:
		return false
	}
}

// AnswersAsPrompt is PromptTarget.answersAsPrompt: only Codex submits an answer as a prompt.
func AnswersAsPrompt(terminal model.Object) bool {
	agent, _ := terminal.Props["agent"].(map[string]any)
	return agent["kind"] == "codex"
}

// QueueComposerPrompt queues text for terminal before it is typed. viewer "" is this
// process's own composer (easld has none). Origins stay parallel to the copies.
func (b *Board) QueueComposerPrompt(text, terminal string, mentions []model.Mention, answer bool, viewer string, now time.Time) string {
	copies := []model.Mention{}
	origins := []string{}
	if !answer {
		copies = make([]model.Mention, len(mentions))
		origins = make([]string, len(mentions))
		for i, m := range mentions {
			target, _ := model.Clone(m.Target).(map[string]any)
			copies[i] = model.Mention{ID: model.NewID("men"), Target: target, Label: m.Label, StagedAt: m.StagedAt, Edited: m.Edited}
			origins[i] = m.ID
		}
	}
	blocked := LifecycleState(b.objects[terminal]) == "blocked"
	prompt := ComposerPrompt{
		ID: model.NewID("cmp"), Prompt: text, Folded: Fold(text), Mentions: copies, Origins: origins,
		Answer: answer, QueuedAt: now, Viewer: viewer,
	}
	prompt.match = compileComposerPattern(prompt.Folded)
	if answer && !blocked {
		settled := now
		prompt.AnswerSettledAt = &settled
	}
	if b.composerPrompts == nil {
		b.composerPrompts = map[string][]ComposerPrompt{}
	}
	b.keepQueue(terminal)
	b.composerPrompts[terminal] = append(b.composerPrompts[terminal], prompt)
	b.scheduleComposerExpiry()
	return prompt.ID
}

// WithdrawComposerPrompt drops the queued prompt id. A failed forward sends no
// return: the error reply covers it.
func (b *Board) WithdrawComposerPrompt(id string) {
	for terminal, queue := range b.composerPrompts {
		kept := make([]ComposerPrompt, 0, len(queue))
		found := false
		for _, prompt := range queue {
			if prompt.ID == id {
				found = true
				continue
			}
			kept = append(kept, prompt)
		}
		if !found {
			continue
		}
		b.keepQueue(terminal)
		if len(kept) == 0 {
			delete(b.composerPrompts, terminal)
		} else {
			b.composerPrompts[terminal] = kept
		}
		b.scheduleComposerExpiry()
		return
	}
}

func (b *Board) claimComposerPrompt(caller, submitted string, now time.Time) *ComposerPrompt {
	queue := b.composerPrompts[caller]
	if len(queue) == 0 {
		return nil
	}
	folded := Fold(submitted)
	index := -1
	for i, prompt := range queue {
		settled, over := prompt.expiration(now)
		if settled || over {
			continue
		}
		if prompt.claimedBy(folded) {
			index = i
			break
		}
	}
	if index < 0 {
		lengths := make([]string, len(queue))
		for i, prompt := range queue {
			lengths[i] = strconv.Itoa(len(prompt.match.clusters))
		}
		log.Printf("easl: a submission drain from %s matched none of its %d composer prompts (drained %d folded characters; waiting %s)", caller, len(queue), composerGraphemeCount(folded), strings.Join(lengths, ", "))
		return nil
	}
	found := queue[index]
	if len(found.Mentions) == 0 {
		queue = append(queue[:index:index], queue[index+1:]...)
		b.keepQueue(caller)
		if len(queue) == 0 {
			delete(b.composerPrompts, caller)
		} else {
			b.composerPrompts[caller] = queue
		}
		if found.Viewer != "" {
			b.noteComposer(composerSubmitted, found.Viewer, caller, nil)
		}
		b.scheduleComposerExpiry()
	}
	return &found
}

// ComposerAgentReported starts the answer grace once the agent is past the question.
func (b *Board) ComposerAgentReported(tile, state string, now time.Time) {
	if state != "working" && state != "idle" {
		return
	}
	queue := b.composerPrompts[tile]
	if len(queue) == 0 {
		return
	}
	changed := false
	for i := range queue {
		if queue[i].Answer && queue[i].AnswerSettledAt == nil {
			if !changed {
				// A copy, so that what a write running journaled (keep) keeps its own.
				queue = slices.Clone(queue)
			}
			settled := now
			queue[i].AnswerSettledAt = &settled
			changed = true
		}
	}
	if changed {
		b.keepQueue(tile)
		b.composerPrompts[tile] = queue
		b.scheduleComposerExpiry()
	}
}

func (p ComposerPrompt) expiration(now time.Time) (settled, over bool) {
	return p.AnswerSettledAt != nil && now.Sub(*p.AnswerSettledAt) > composerAnswerGrace,
		now.Sub(p.QueuedAt) > composerLifetime
}

// ExpireComposerPrompts is the composer timer's expiry: each terminal's queue (expireComposerQueue)
// as an API write (Sending) of its own, measured as the exit sweep's return is: a queue whose
// return would leave a line easld can't send stays as it is, to be tried again once settleRetry
// has passed.
func (b *Board) ExpireComposerPrompts(now time.Time) {
	for _, terminal := range slices.Sorted(maps.Keys(b.composerPrompts)) {
		if b.composerHeld[terminal].After(now) {
			continue
		}
		if err := b.Sending(func() error {
			b.expireComposerQueue(terminal, now)
			return nil
		}, nil); err != nil {
			if b.composerHeld == nil {
				b.composerHeld = map[string]time.Time{}
			}
			b.composerHeld[terminal] = now.Add(settleRetry)
			continue
		}
		delete(b.composerHeld, terminal)
	}
	b.scheduleComposerExpiry()
}

// expireComposerQueue drops terminal's answers past their grace and returns its prompts past the
// cap to their viewers.
func (b *Board) expireComposerQueue(terminal string, now time.Time) {
	queue := b.composerPrompts[terminal]
	var left []ComposerPrompt
	var expired []ComposerPrompt
	for _, prompt := range queue {
		settled, over := prompt.expiration(now)
		if settled || over {
			if over && !settled {
				expired = append(expired, prompt)
			}
			continue
		}
		left = append(left, prompt)
	}
	if len(left) == len(queue) {
		return
	}
	b.keepQueue(terminal)
	if len(left) == 0 {
		delete(b.composerPrompts, terminal)
	} else {
		b.composerPrompts[terminal] = left
	}
	b.returnComposer(expired, terminal)
}

// CommitComposerPrompts removes delivered copies and emits submitted for each
// commit batch's origins, even when the prompt still has mentions left.
func (b *Board) CommitComposerPrompts(ids []string) int {
	if len(ids) == 0 || len(b.composerPrompts) == 0 {
		return 0
	}
	count := 0
	type key struct{ viewer, terminal string }
	batched := map[key][]string{}
	for terminal, queue := range b.composerPrompts {
		was := count
		var left []ComposerPrompt
		for _, prompt := range queue {
			before := len(prompt.Mentions)
			var keptM []model.Mention
			var keptO []string
			for i, mention := range prompt.Mentions {
				origin := ""
				if i < len(prompt.Origins) {
					origin = prompt.Origins[i]
				}
				if contains(ids, mention.ID) {
					count++
					if prompt.Viewer != "" && origin != "" {
						k := key{prompt.Viewer, terminal}
						batched[k] = append(batched[k], origin)
					}
					continue
				}
				keptM = append(keptM, mention)
				keptO = append(keptO, origin)
			}
			if before == 0 || len(keptM) > 0 {
				prompt.Mentions = keptM
				prompt.Origins = keptO
				left = append(left, prompt)
			}
		}
		if count == was {
			continue
		}
		b.keepQueue(terminal)
		if len(left) == 0 {
			delete(b.composerPrompts, terminal)
		} else {
			b.composerPrompts[terminal] = left
		}
	}
	for k, origins := range batched {
		b.noteComposer(composerSubmitted, k.viewer, k.terminal, origins)
	}
	if count > 0 {
		b.scheduleComposerExpiry()
	}
	return count
}

// ComposerQueues identifies each pending terminal queue by its newest prompt.
// A changed token invalidates a foreground observation made before a new prompt.
func (b *Board) ComposerQueues() map[string]string {
	queues := make(map[string]string, len(b.composerPrompts))
	for terminal, prompts := range b.composerPrompts {
		if len(prompts) > 0 {
			queues[terminal] = prompts[len(prompts)-1].ID
		}
	}
	return queues
}

// HasComposerQueue verifies that no new prompt replaced a queue observation.
func (b *Board) HasComposerQueue(terminal, token string) bool {
	queue := b.composerPrompts[terminal]
	return len(queue) > 0 && queue[len(queue)-1].ID == token
}

// DropComposerPrompts returns a terminal's undrained prompts. Its agent will not drain them.
func (b *Board) DropComposerPrompts(terminal string) {
	queue, ok := b.composerPrompts[terminal]
	if !ok {
		return
	}
	b.keepQueue(terminal)
	delete(b.composerPrompts, terminal)
	b.returnComposer(queue, terminal)
	b.scheduleComposerExpiry()
}

// returnComposerPrompts returns every terminal's undrained prompts to their viewers
// (DropComposerPrompts): the board closes.
func (b *Board) returnComposerPrompts() {
	for _, terminal := range slices.Sorted(maps.Keys(b.composerPrompts)) {
		b.DropComposerPrompts(terminal)
	}
}

// ForgetComposerPrompts drops mentions of a deleted object (those origins are returned)
// and returns a deleted terminal's own remaining prompts.
func (b *Board) ForgetComposerPrompts(id string) {
	for terminal, queue := range b.composerPrompts {
		left := make([]ComposerPrompt, len(queue))
		dropped := false
		for i, prompt := range queue {
			var keptM []model.Mention
			var keptO []string
			var gone []string
			for j, mention := range prompt.Mentions {
				origin := ""
				if j < len(prompt.Origins) {
					origin = prompt.Origins[j]
				}
				if contains(model.MentionObjects(mention.Target), id) {
					dropped = true
					if origin != "" {
						gone = append(gone, origin)
					}
					continue
				}
				keptM = append(keptM, mention)
				keptO = append(keptO, origin)
			}
			prompt.Mentions = keptM
			prompt.Origins = keptO
			left[i] = prompt
			if prompt.Viewer != "" && len(gone) > 0 {
				b.noteComposer(composerReturned, prompt.Viewer, terminal, gone)
			}
		}
		if dropped {
			b.keepQueue(terminal)
			b.composerPrompts[terminal] = left
		}
	}
	b.DropComposerPrompts(id)
}

func (b *Board) returnComposer(prompts []ComposerPrompt, terminal string) {
	grouped := map[string][]string{}
	for _, prompt := range prompts {
		if prompt.Viewer == "" || len(prompt.Origins) == 0 {
			continue
		}
		grouped[prompt.Viewer] = append(grouped[prompt.Viewer], prompt.Origins...)
	}
	for viewer, ids := range grouped {
		b.noteComposer(composerReturned, viewer, terminal, ids)
	}
}

func (b *Board) noteComposer(kind composerKind, viewer, terminal string, ids []string) {
	if viewer == "" {
		return
	}
	keepValue(b, &b.composerNotices)
	b.composerNotices = append(b.composerNotices, composerNotice{kind: kind, viewer: viewer, terminal: terminal, ids: append([]string(nil), ids...)})
	b.flushComposerNotices()
}

// flushComposerNotices turns the notices of the steps closed into receipts, announced at once or,
// inside a write running (Sending), as it is let go: board.get is measured with them, and they go
// with it should it be refused.
func (b *Board) flushComposerNotices() {
	if b.history.isOpen() || len(b.composerNotices) == 0 {
		return
	}
	keepValue(b, &b.composerNotices)
	b.keepReceipts()
	due := b.composerNotices
	b.composerNotices = nil
	for _, notice := range due {
		name := EventComposerReturned
		if notice.kind == composerSubmitted {
			name = EventComposerSubmitted
		}
		ids := make([]any, len(notice.ids))
		for i, id := range notice.ids {
			ids[i] = id
		}
		receipt := map[string]any{"receipt": model.NewID("crp"), "event": name, "viewer": notice.viewer, "terminal": notice.terminal, "ids": ids}
		b.composerReceipts = append(b.composerReceipts, receipt)
		if len(b.composerReceipts) > 2000 {
			b.composerReceipts = slices.Clone(b.composerReceipts[len(b.composerReceipts)-2000:])
		}
		b.emit(name, receipt)
	}
	b.receiptsLen = -1
}

func (b *Board) ComposerReceipts(viewer string) []map[string]any {
	if viewer == "" {
		return nil
	}
	var receipts []map[string]any
	for _, receipt := range b.composerReceipts {
		if receipt["viewer"] == viewer {
			receipts = append(receipts, receipt)
		}
	}
	return receipts
}

func (b *Board) scheduleComposerExpiry() {
	b.StopComposerExpiry()
	if b.closed || b.Lock == nil {
		return
	}
	var next time.Time
	found := false
	for terminal, queue := range b.composerPrompts {
		held := b.composerHeld[terminal]
		for _, prompt := range queue {
			due := prompt.QueuedAt.Add(composerLifetime)
			if prompt.AnswerSettledAt != nil {
				grace := prompt.AnswerSettledAt.Add(composerAnswerGrace)
				if grace.Before(due) {
					due = grace
				}
			}
			if held.After(due) {
				due = held
			}
			if !found || due.Before(next) {
				next, found = due, true
			}
		}
	}
	// A queue a write running took may come back as it is put back: its hold stays till then.
	for terminal := range b.composerHeld {
		if _, queued := b.composerPrompts[terminal]; !queued && b.tx == nil {
			delete(b.composerHeld, terminal)
		}
	}
	if !found {
		return
	}
	b.composerExpirySeq++
	seq := b.composerExpirySeq
	wait := next.Sub(time.Now())
	if wait < 0 {
		wait = 0
	}
	if wait > 24*time.Hour {
		wait = 24 * time.Hour
	}
	b.composerExpiry = time.AfterFunc(wait, func() {
		b.Lock.Lock()
		defer b.Lock.Unlock()
		if b.composerExpirySeq != seq {
			return
		}
		b.composerExpiry = nil
		b.ExpireComposerPrompts(time.Now())
	})
}

// StopComposerExpiry cancels the pending composer check (the board closed, or the
// schedule is about to be replaced).
func (b *Board) StopComposerExpiry() {
	b.composerExpirySeq++
	if b.composerExpiry != nil {
		b.composerExpiry.Stop()
		b.composerExpiry = nil
	}
}
