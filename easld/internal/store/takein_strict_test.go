package store

import (
	"bytes"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/model"
	"golang.org/x/text/unicode/norm"
)

// The review of the folder boards a repository's board takes in named a folder board's file
// `bad\xff.json`, a name that isn't UTF-8: the pending run, interrupted, named its source
// `bad\uFFFD.json`, and the next easld recorded the run with the file left in the store and no
// backup made. It also took a board in from a file named `.json`, which Foundation gives no
// extension and the app never reads. A folder board in a file the run can't name as it is fails
// the opening, every file as it was, until it is in one it can; one in a file the app doesn't read
// (`.json`, `..json`, `..x.json`) isn't taken in, and stays.
func TestAFolderBoardIsTakenInOnlyFromAFileTheAppReadsAndTheRunNames(t *testing.T) {
	t.Run("a name that isn't UTF-8", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		bad := filepath.Join(u.boards, "bad\xff.json")
		if err := os.Rename(u.folderFile, bad); errors.Is(err, syscall.EILSEQ) {
			t.Skip("the file system takes no such name")
		} else if err != nil {
			t.Fatal(err)
		}
		u.folderFile = bad
		refusedAs(t, u, u.files(), holding("isn't UTF-8"))
		good := filepath.Join(u.boards, "good.json")
		if err := os.Rename(bad, good); err != nil {
			t.Fatal(err)
		}
		u.folderFile = good
		u.finished(t, "renamed to a UTF-8 name")
	})
	for _, name := range []string{".json", "..json", "..x.json"} {
		t.Run(name, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			file := filepath.Join(u.boards, name)
			if err := os.Rename(u.folderFile, file); err != nil {
				t.Fatal(err)
			}
			data, err := os.ReadFile(file)
			if err != nil {
				t.Fatal(err)
			}
			if err := u.commit(); err != nil {
				t.Fatal(err)
			}
			if now, err := os.ReadFile(file); err != nil || !bytes.Equal(now, data) {
				t.Errorf("the file holds %s (%v), want it as it was", now, err)
			}
			if got, err := u.s.Read(u.repoID); got != nil || err != nil {
				t.Errorf("the repository board was written: %v (%v)", got, err)
			}
			if _, err := os.Lstat(u.ledger); !os.IsNotExist(err) {
				t.Errorf("wrote a ledger: %v", err)
			}
		})
	}
}

// The review of the folder boards a repository's board takes in named two props of a note `p`, 30
// U+0315 and U+0300, then `p`, U+0300 and 30 U+0315: one name to Swift, which reads the first, two
// to easld, whose comparison broke the run of marks after 30 (the Stream-Safe Text Format), and
// whose rewrite the app read the second of. Names are compared as Swift compares them however long
// their runs of marks: the opening fails, every file as it was.
func TestALongRunOfMarksSpelledTwoWaysIsOneName(t *testing.T) {
	marks := strings.Repeat(`\u0315`, 30)
	u := newUnmigrated(t, false)
	u.s = New(u.boards, time.Hour, nil)
	asFolderBoard(t, u, folderBoard(t, u, `"props":{"markdown":"folder","p`+marks+`\u0300":1,"p\u0300`+marks+`":2},"rev":1`, ""))
	refusedAs(t, u, u.files(), unreadableAt(u.folderFile))
	asFolderBoard(t, u, folderBoard(t, u, `"props":{"markdown":"folder","p`+marks+`\u0300":1},"rev":1`, ""))
	u.finished(t, "the name once")
}

// The review of the folder boards a repository's board takes in gave the repository board's note
// and the folder board's ids `obj_café` and `obj_cafe\u0301`: one id to the app, whose merge leaves
// a board holding an id the repository board has unmerged, two to easld, which merged it. With the
// two spellings as their props' key, easld kept both, where the app renames one. Ids and keys are
// compared as Swift compares them.
func TestAMergeComparesIdsAndKeysAsTheAppDoes(t *testing.T) {
	t.Run("an id spelled otherwise", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		board := repositoryBoardFile(t, u, noteJSON(t, "obj_caf\u00e9", `"props":{"markdown":"repo"},"rev":1`), "")
		writeFile(t, u.repoFile, board)
		data := []byte(strings.Replace(string(folderBoard(t, u, noteProps, "")), `"id":"obj_folder"`, `"id":"obj_cafe\u0301"`, 1))
		asFolderBoard(t, u, data)
		if err := u.commit(); err != nil {
			t.Fatal(err)
		}
		if now, err := os.ReadFile(u.repoFile); err != nil || !bytes.Equal(now, board) {
			t.Errorf("the repository board holds %s (%v), want it as it was", now, err)
		}
		if now, err := os.ReadFile(u.folderFile); err != nil || !bytes.Equal(now, data) {
			t.Errorf("the folder board holds %s (%v), want it left in the store", now, err)
		}
		if runs := ledgerRuns(t, u.boards); len(runs) != 1 || len(runs[0]) != 1 || runs[0][0].Board != u.folderID {
			t.Errorf("ledger runs %v, want the folder board unresolved", runs)
		}
	})
	t.Run("a key spelled otherwise", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		writeFile(t, u.repoFile, repositoryBoardFile(t, u, noteJSON(t, "obj_repo", `"props":{"markdown":"repo","key":"caf\u00e9"},"rev":1`), ""))
		asFolderBoard(t, u, folderBoard(t, u, `"props":{"markdown":"folder","key":"cafe\u0301"},"rev":1`, ""))
		u.finished(t, "merged")
		keys := map[string]string{}
		for _, o := range readStored(t, u.s, u.repoID).Objects {
			if o.Type == model.Note {
				keys[o.ID], _ = o.Props["key"].(string)
			}
		}
		if len(keys) != 2 || norm.NFC.String(keys["obj_repo"]) == norm.NFC.String(keys["obj_folder"]) {
			t.Errorf("keys %q, want one renamed", keys)
		}
		ledger, err := os.ReadFile(u.ledger)
		var held struct {
			Runs []struct {
				Repos []struct{ KeyRenames []KeyRename }
			}
		}
		if err != nil || json.Unmarshal(ledger, &held) != nil || len(held.Runs) != 1 || len(held.Runs[0].Repos[0].KeyRenames) != 1 ||
			held.Runs[0].Repos[0].KeyRenames[0].From != "caf\u00e9" {
			t.Errorf("ledger %s (%v), want one key renamed from the first holder's spelling", ledger, err)
		}
	})
}

// The review of the folder boards a repository's board takes in found values the app reads that
// easld wrote back otherwise: a note's props `["KEEP", 123]` written `{}`, a contentRev of 0
// dropped, a number nearer 0 than any double (`1e-400`, which Foundation refuses) taken in as 0,
// and a date the app's decoder doesn't read (`00:00:00,123Z`) taken in. A folder board holding
// what easld would hold otherwise than the app reads it fails the opening, every file as it was,
// until it is as the app writes it.
func TestAFolderBoardEasldWouldWriteBackOtherwiseFailsTheOpening(t *testing.T) {
	const at = `"createdAt":"2026-10-01T12:00:00Z","updatedAt":"2026-10-01T12:00:00Z"`
	note := func(props string) func(*testing.T, *unmigrated) []byte {
		return func(t *testing.T, u *unmigrated) []byte { return folderBoard(t, u, props, "") }
	}
	dated := func(from, to string) func(*testing.T, *unmigrated) []byte {
		return func(t *testing.T, u *unmigrated) []byte {
			return bytes.Replace(folderBoard(t, u, noteProps, ""), []byte(from), []byte(to), 1)
		}
	}
	top := func(members string) func(*testing.T, *unmigrated) []byte {
		return func(t *testing.T, u *unmigrated) []byte { return folderBoard(t, u, noteProps, members) }
	}
	message := func(fields string) string {
		return `,"messages":{"obj_t":[{"id":"msg_1","text":"hi","when":"now","mentions":[],"queuedAt":"2026-10-01T12:00:00Z"` + fields + `}]}`
	}
	for name, spell := range map[string]func(*testing.T, *unmigrated) []byte{
		"its note's props a list":                         note(`"props":["KEEP",123],"rev":1`),
		"its note's props null":                           note(`"props":null,"rev":1`),
		"a prop nearer 0 than any double":                 note(`"props":{"markdown":"folder","n":1e-400},"rev":1`),
		"a prop nearer 0 than any double, negative":       note(`"props":{"markdown":"folder","n":-2.4e-324},"rev":1`),
		"its note made at a comma's fraction of a second": dated(at, `"createdAt":"2026-10-01T12:00:00,123Z","updatedAt":"2026-10-01T12:00:00Z"`),
		"its note changed at a fraction of a second":      dated(at, `"createdAt":"2026-10-01T12:00:00Z","updatedAt":"2026-10-01T12:00:00.123Z"`),
		"its note's content changed at year 1":            dated(at, at+`,"contentUpdatedAt":"0001-01-01T00:00:00Z"`),
		"its note expiring at a comma's fraction":         dated(at, at+`,"expires":"2026-10-02T12:00:00,5Z"`),
		"its note's parent empty":                         dated(at, at+`,"parent":""`),
		"the tray's mention staged at a fraction": top(`,"tray":[{"id":"men_1","target":{"kind":"object","object":"obj_folder"},"label":"n",` +
			`"stagedAt":"2026-10-01T12:00:00.5Z","edited":false}]`),
		"a marker raised at a fraction":      top(`,"attention":[{"object":"obj_folder","raisedAt":"2026-10-01T12:00:00.5Z"}]`),
		"a marker whose message is a number": top(`,"attention":[{"object":"obj_folder","raisedAt":"2026-10-01T12:00:00Z","message":7}]`),
		"the prompt target chosen empty":     top(`,"promptTarget":{"focusOrder":[],"chosen":""}`),
		"a message labelled empty":           top(message(`,"label":""`)),
		"a message queued at a fraction":     top(strings.Replace(message(""), `12:00:00Z`, `12:00:00.5Z`, 1)),
	} {
		t.Run(name, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			plain := folderBoard(t, u, noteProps, "")
			asFolderBoard(t, u, spell(t, u))
			refusedAs(t, u, u.files(), unreadableAt(u.folderFile))
			asFolderBoard(t, u, plain)
			u.finished(t, name+", then as the app writes it")
		})
	}
}

func TestFolderBoardMentionTargetsMustDecodeInSwift(t *testing.T) {
	for _, container := range []string{"tray", "messages", "htmlMessages"} {
		for _, tc := range []struct{ name, invalid, valid string }{
			{"object", `"object":42`, `"object":"obj_folder"`},
			{"code", `"object":"obj_folder","path":"file","lines":{"start":1,"end":1.5}`, `"object":"obj_folder","path":"file","lines":{"start":1e0,"end":2},"side":null`},
			{"dom", `"object":"obj_folder","url":"page","selector":"img","point":{"x":1,"y":2,"w":3}`, `"object":"obj_folder","url":"page","selector":"img","point":{"x":1,"y":2,"w":3,"h":4}`},
			{"terminal", `"object":"obj_folder","text":"output","part":"other"`, `"object":"obj_folder","text":"output","part":"command","command":{"exit":0,"durationMs":null}`},
			{"group", `"objects":["obj_folder",null]`, `"objects":["obj_folder"],"name":null`},
			{"image", `"object":"obj_folder","path":"img","x":9007199254740993,"y":1`, `"object":"obj_folder","path":"img","x":1,"y":2`},
			{"note", `"object":"obj_folder","text":"note","block":"paragraph","lines":{"start":1,"end":1}`, `"object":"obj_folder","text":"note","block":"paragraph","headings":[],"lines":{"start":1,"end":1}`},
			{"console", `"object":"obj_folder","url":"page","entry":{"seq":1,"time":"now","kind":"exception","level":"error","text":"error","status":"400"}`, `"object":"obj_folder","url":"page","entry":{"seq":1,"time":"now","kind":"exception","level":"error","text":"error","status":400}`},
		} {
			t.Run(container+"/"+tc.name, func(t *testing.T) {
				u := newUnmigrated(t, false)
				u.s = New(u.boards, time.Hour, nil)
				fixture := func(fields string) []byte {
					const at = "2026-10-01T12:00:00Z"
					mentions := `[{"id":"men_1","target":{"kind":"` + tc.name + `",` + fields + `},"label":"mention","stagedAt":"` + at + `","edited":false}]`
					top := `,"` + container + `":` + mentions
					if container != "tray" {
						top = `,"` + container + `":{"obj_folder":[{"id":"msg_1","text":"hi","when":"now","mentions":` + mentions + `,"queuedAt":"` + at + `"}]}`
					}
					return folderBoard(t, u, noteProps, top)
				}
				asFolderBoard(t, u, fixture(tc.invalid))
				refusedAs(t, u, u.files(), unreadableAt(u.folderFile))
				asFolderBoard(t, u, fixture(tc.valid))
				u.finished(t, "with a target the app decodes")
			})
		}
	}
}

// What the app holds that easld can hold, easld takes in so: a contentRev of 0, which the app's
// Int? holds apart from none, is written back; a number nearer 0 than the least normal double but
// not than the least double is the double the app reads.
func TestAFolderBoardKeepsWhatTheAppHolds(t *testing.T) {
	u := newUnmigrated(t, false)
	u.s = New(u.boards, time.Hour, nil)
	asFolderBoard(t, u, folderBoard(t, u, `"contentRev":0,"props":{"markdown":"folder","n":5e-324,"m":3e-324},"rev":1`, ""))
	u.finished(t, "taken in")
	data, err := os.ReadFile(u.repoFile)
	if err != nil {
		t.Fatal(err)
	}
	var board struct{ Objects []map[string]any }
	if err := json.Unmarshal(data, &board); err != nil || len(board.Objects) != 1 {
		t.Fatalf("the repository board holds %s (%v)", data, err)
	}
	o := board.Objects[0]
	if rev, ok := o["contentRev"]; !ok || rev != 0.0 {
		t.Errorf("contentRev %v (held %v), want 0 written back", rev, ok)
	}
	props, _ := o["props"].(map[string]any)
	if props["n"] != 5e-324 || props["m"] != 5e-324 {
		t.Errorf("props %v, want the least double for each", props)
	}
}

// The review of the folder boards a repository's board takes in gave a folder board the format
// 9007199254740993, and 9.007199254740993e15: easld read each as a double, a newer format than it
// reads, and passed the board over, where it can't tell the format the app reads. A format that
// isn't a whole number within ±2^53, however it is written, fails the opening, every file as it
// was; a newer format easld reads exactly (4, 4.0, 4e0, up to 2^53 or, where an int is 32 bits,
// the largest int) is passed over, as the app passes it over.
func TestAFolderBoardsFormatIsReadExactlyBeforeItIsTakenForNewer(t *testing.T) {
	with := func(t *testing.T, u *unmigrated, format string) []byte {
		return bytes.Replace(folderBoard(t, u, noteProps, ""), []byte(`"format":3`), []byte(`"format":`+format), 1)
	}
	for _, format := range []string{"9007199254740993", "9.007199254740993e15", "-9007199254740993", "4.5"} {
		t.Run(format, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			asFolderBoard(t, u, with(t, u, format))
			refusedAs(t, u, u.files(), unreadableAt(u.folderFile))
			asFolderBoard(t, u, with(t, u, "3"))
			u.finished(t, "format 3")
		})
	}
	for _, format := range []string{"4", "4.0", "4e0", strconv.Itoa(lastRevision)} {
		t.Run(format, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			asFolderBoard(t, u, with(t, u, format))
			kept := contents(t, u.files())
			if err := u.commit(); err != nil {
				t.Fatal(err)
			}
			if now := contents(t, u.files()); !slices.EqualFunc(now, kept, bytes.Equal) {
				t.Error("took the folder board in, or wrote a ledger")
			}
		})
	}
}
