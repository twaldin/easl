package router

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/json"
	"errors"
	"fmt"
	"regexp"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/twaldin/easl/easld/internal/api"
	"github.com/twaldin/easl/easld/internal/board"
	"github.com/twaldin/easl/easld/internal/model"
)

const promptReceiptLimit = 4096
const promptReceiptLifetime = 24 * time.Hour

var submissionIDPattern = regexp.MustCompile(`^sub_[A-Za-z0-9_-]{4,76}$`)

// submissionDatePattern is RFC 3339's date-time, its T and Z in either case (§5.6), which
// time.Parse reads more loosely (an offset of +24:00 or +00:60) and more strictly (only T and Z):
// a submission's createdAt, and the submittedAt a client answers a typed prompt with
// (submittedAt), are read only so (submissionDate).
var submissionDatePattern = regexp.MustCompile(`^[0-9]{4}-[0-9]{2}-[0-9]{2}[Tt][0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?([Zz]|[+-]([01][0-9]|2[0-3]):[0-5][0-9])$`)

// submissionDate is s read as RFC 3339's date-time (submissionDatePattern), and whether it is one.
func submissionDate(s string) (time.Time, bool) {
	if !submissionDatePattern.MatchString(s) {
		return time.Time{}, false
	}
	t, err := time.Parse(time.RFC3339Nano, strings.ToUpper(s))
	return t, err == nil
}

type promptReceiptState uint8

const (
	promptInFlight promptReceiptState = iota
	promptFinished
	promptCancelled
)

// promptReceipt is what a submission did: its params (payload), when it was made, how far it is,
// and once finished what it answered: its result, or its failure, as executePrompt failed (a
// delegate's bounded).
type promptReceipt struct {
	payload   []byte
	createdAt time.Time
	state     promptReceiptState
	result    any
	failure   error
}

func newPromptEpoch() string {
	var id [16]byte
	if _, err := rand.Read(id[:]); err != nil {
		panic(err)
	}
	id[6] = id[6]&0x0f | 0x40
	id[8] = id[8]&0x3f | 0x80
	return fmt.Sprintf("%x-%x-%x-%x-%x", id[:4], id[4:6], id[6:8], id[8:10], id[10:])
}

func promptDelivery(delivery string) map[string]any {
	return map[string]any{"delivery": delivery}
}

func (r *Router) prompt(ctx context.Context, rid any, p map[string]any, blankFrom bool) (any, error) {
	reconcile := false
	if value, present := p["reconcile"]; present {
		var ok bool
		reconcile, ok = value.(bool)
		if !ok {
			return nil, invalid("reconcile must be a boolean")
		}
		if p["submission"] == nil {
			return nil, invalid("reconcile requires submission")
		}
	}
	if p["submission"] == nil {
		if err := checkParams("agent.prompt", p); err != nil {
			return nil, err
		}
		return r.executePrompt(ctx, rid, p, blankFrom)
	}
	submission, ok := p["submission"].(map[string]any)
	if !ok || len(submission) != 3 {
		return nil, invalid("submission must contain id, epoch and createdAt")
	}
	id, _ := submission["id"].(string)
	if !submissionIDPattern.MatchString(id) {
		return nil, invalid("submission.id must match ^sub_[A-Za-z0-9_-]{4,76}$")
	}
	epoch, _ := submission["epoch"].(string)
	if epoch == "" || utf8.RuneCountInString(epoch) > 80 {
		return nil, invalid("submission.epoch must be a nonempty string of at most 80 characters")
	}
	stamp, _ := submission["createdAt"].(string)
	createdAt, ok := submissionDate(stamp)
	if !ok {
		return nil, invalid("submission.createdAt must be an RFC3339 date")
	}
	payload := copyParams(p)
	delete(payload, "reconcile")
	encoded, err := json.Marshal(payload)
	if err != nil {
		return nil, invalid("submission payload must be JSON: %s", err)
	}
	if receipt := r.promptReceipts[id]; receipt != nil {
		if !bytes.Equal(receipt.payload, encoded) {
			return nil, invalid("submission.id was already used with different prompt parameters")
		}
		return r.replayed(rid, p, receipt, reconcile)
	}
	now := time.Now()
	if epoch != r.promptEpoch || now.Sub(createdAt) > promptReceiptLifetime || createdAt.Sub(now) > 5*time.Minute {
		return promptDelivery("unknown"), nil
	}
	if len(r.promptReceipts) >= promptReceiptLimit {
		for key, receipt := range r.promptReceipts {
			if receipt.state != promptInFlight && now.Sub(receipt.createdAt) > promptReceiptLifetime {
				delete(r.promptReceipts, key)
			}
		}
		if len(r.promptReceipts) >= promptReceiptLimit {
			if reconcile {
				return promptDelivery("unknown"), nil
			}
			return nil, fail(api.CodeUnavailable, "prompt receipt registry is full; no prompt was sent")
		}
	}
	receipt := &promptReceipt{payload: encoded, createdAt: createdAt, state: promptInFlight}
	r.promptReceipts[id] = receipt
	if reconcile {
		receipt.state = promptCancelled
		return promptDelivery("not-delivered"), nil
	}
	var result any
	if err = checkParams("agent.prompt", p); err == nil {
		result, err = r.executePrompt(ctx, rid, p, blankFrom)
	}
	if err != nil {
		// What easld refuses as a line it couldn't send (an API write's too_large: Board.Sending)
		// it refuses before anything is queued, handed or typed, for what the board holds now,
		// not for the prompt: the refusal leaves no receipt, so the same submission goes once it
		// fits.
		if be := (*board.Error)(nil); errors.As(err, &be) && be.Code == api.CodeTooLarge {
			delete(r.promptReceipts, id)
			return nil, err
		}
		receipt.failure = err
	} else {
		receipt.result = model.Clone(result)
	}
	receipt.state = promptFinished
	return result, err
}

// replayed is a submission's receipt's answer to request rid, p its params, reconcile whether it
// asks only what became of it: as far as it went, or what it answered once finished, measured to
// this request's id as a repeated message is (duplicateMessage), on its target's board, else
// against the line every board is held to. One easld couldn't send is refused (too_large), and
// the receipt kept: the same submission asked again with a shorter id is answered. A failure's
// message is cut to the line instead (cutFailure), its code kept unless it alone leaves no room.
func (r *Router) replayed(rid any, p map[string]any, receipt *promptReceipt, reconcile bool) (any, error) {
	b := r.promptBoard(p)
	line := r.reg.MaxLine
	if b != nil {
		line = b.MaxLine
	}
	var result map[string]any
	switch {
	case receipt.state == promptInFlight:
		result = promptDelivery("pending")
	case receipt.state == promptCancelled:
		result = promptDelivery("not-delivered")
	case receipt.failure != nil && !reconcile:
		return nil, &bounded{receipt.failure, line}
	case receipt.failure != nil:
		settled := func(f *Failure) map[string]any {
			return map[string]any{"delivery": "not-delivered", "error": map[string]any{"code": f.Code, "message": f.Message}}
		}
		result = settled(cutFailure(asFailure(receipt.failure), line, func(f *Failure) int { return lineLen(okReply(rid, settled(f))) }))
	default:
		result, _ = model.Clone(receipt.result).(map[string]any)
	}
	if b != nil {
		if err := replyFits(b, rid, result); err != nil {
			return nil, err
		}
	} else if n := lineLen(okReply(rid, result)); line > 0 && n > line {
		return nil, fail(api.CodeTooLarge, "the reply would be a %d-byte line, past the %d that easld can send; nothing was changed", n, line)
	}
	return result, nil
}

// promptBoard is the open board of agent.prompt's target (p), as executePrompt finds it; nil once
// it is on none.
func (r *Router) promptBoard(p map[string]any) *board.Board {
	target, _ := p["target"].(string)
	caller, _ := p["caller"].(string)
	b, _, err := r.resolveAgentTile(target, caller)
	if err != nil {
		return nil
	}
	return b
}
