package store

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"
)

// folderBoard is u's folder board's file as the app may write it, its note's rev and props
// spelled note, and top the members after its objects, each with its comma.
func folderBoard(t *testing.T, u *unmigrated, note, top string) []byte {
	t.Helper()
	data, err := os.ReadFile(u.folderFile)
	if err != nil {
		t.Fatal(err)
	}
	var held struct{ Root string }
	if err := json.Unmarshal(data, &held); err != nil {
		t.Fatal(err)
	}
	root, err := json.Marshal(held.Root)
	if err != nil {
		t.Fatal(err)
	}
	return []byte(`{"format":3,"id":"` + u.folderID + `","root":` + string(root) + `,"revision":1,"objects":[{"id":"obj_folder",` +
		`"type":"note","frame":{"x":0,"y":0,"w":200,"h":100},"z":1,"createdBy":{"kind":"user"},"createdAt":"2026-10-01T12:00:00Z",` +
		`"updatedAt":"2026-10-01T12:00:00Z",` + note + `}]` + top + `}`)
}

// asFolderBoard is u with its folder board's file holding data.
func asFolderBoard(t *testing.T, u *unmigrated, data []byte) {
	t.Helper()
	if err := os.WriteFile(u.folderFile, data, 0o644); err != nil {
		t.Fatal(err)
	}
}

// noteProps is the folder board's note's props, as the app writes them, then rev 1.
const noteProps = `"props":{"markdown":"folder"},"rev":1`

// The review of the folder boards a repository's board takes in found boards the app reads
// otherwise than easld took them in, each merged, its file moved to the backup folder and the
// ledger recording it: the second of two `objects`, an empty list, after the note's (in UTF-16
// big-endian), opened the repository board empty, and a note's props or markdown named twice
// held the second, where the app reads the first; a markdown escaping `"\uD800"`, or holding a
// byte that isn't UTF-8, which the app doesn't decode, held U+FFFD; and a rev of 2^53 + 1, which
// the app reads exactly, held 2^53. A folder board easld would take in otherwise than the app
// reads it fails the opening, every file as it was: a member named twice anywhere in it, names
// compared as Swift compares strings (by canonical equivalence); a string anywhere that isn't
// text; a number the app decodes as an Int and easld holds as an int (the board's format,
// revision and lifecycleSeq's counts, an object's rev and contentRev) that isn't a whole number
// within ±2^53, however it is written. Once the file is as the app writes it, the same easld
// takes it in.
func TestAFolderBoardEasldWouldTakeInOtherwiseThanTheAppReadsItFailsTheOpening(t *testing.T) {
	note := func(props string) func(*testing.T, *unmigrated) []byte {
		return func(t *testing.T, u *unmigrated) []byte { return folderBoard(t, u, props, "") }
	}
	top := func(members string) func(*testing.T, *unmigrated) []byte {
		return func(t *testing.T, u *unmigrated) []byte { return folderBoard(t, u, noteProps, members) }
	}
	for name, spell := range map[string]func(*testing.T, *unmigrated) []byte{
		"its objects named twice, the note's first, in UTF-16 big-endian": func(t *testing.T, u *unmigrated) []byte {
			return inUnicode(withMember(folderBoard(t, u, noteProps, ""), `"objects":[]`, true), 2, binary.BigEndian, false)
		},
		"its note's props named twice":                             note(`"props":{"markdown":"folder"},"props":{"markdown":"REPLACED"},"rev":1`),
		"its note's markdown named twice":                          note(`"props":{"markdown":"folder","markdown":"REPLACED"},"rev":1`),
		"its note's markdown named twice, escaped once":            note(`"props":{"markdown":"folder","m\u0061rkdown":"REPLACED"},"rev":1`),
		"a prop named twice, composed and decomposed":              note(`"props":{"markdown":"folder","caf\u00e9":1,"cafe\u0301":2},"rev":1`),
		"a prop named twice, K and the Kelvin sign":                note(`"props":{"markdown":"folder","K":1,"\u212a":2},"rev":1`),
		"a member nothing decodes naming one of its own twice":     top(`,"extra":{"a":1,"a":2}`),
		`its note's markdown escaping "\uD800"`:                    note(`"props":{"markdown":"fo\uD800lder"},"rev":1`),
		`its note's markdown escaping "\uDC00"`:                    note(`"props":{"markdown":"fo\uDC00lder"},"rev":1`),
		"its note's markdown holding a byte that isn't UTF-8":      note("\"props\":{\"markdown\":\"fo\xfflder\"},\"rev\":1"),
		"its note's markdown holding a surrogate in UTF-8":         note("\"props\":{\"markdown\":\"fo\xed\xa0\x80lder\"},\"rev\":1"),
		"a member nothing decodes holding a byte that isn't UTF-8": top(",\"extra\":\"\xff\""),
		"its note's rev 2^53 + 1":                                  note(`"props":{"markdown":"folder"},"rev":9007199254740993`),
		"its note's rev 2^53 + 1, with a fraction":                 note(`"props":{"markdown":"folder"},"rev":9007199254740993.0`),
		"its note's rev 2^53 + 1, with an exponent":                note(`"props":{"markdown":"folder"},"rev":9.007199254740993e15`),
		"its note's rev -(2^53 + 1)":                               note(`"props":{"markdown":"folder"},"rev":-9007199254740993`),
		"its note's rev 2^60, which a double holds":                note(`"props":{"markdown":"folder"},"rev":1152921504606846976`),
		"its note's rev 1e20, which the app refuses as well":       note(`"props":{"markdown":"folder"},"rev":1e20`),
		"its note's contentRev 2^53 + 1":                           note(`"contentRev":9007199254740993,` + noteProps),
		"its revision 2^53 + 1": func(t *testing.T, u *unmigrated) []byte {
			return bytes.Replace(folderBoard(t, u, noteProps, ""), []byte(`"revision":1`), []byte(`"revision":9007199254740993`), 1)
		},
		"a lifecycle count 2^53 + 1": top(`,"lifecycleSeq":{"obj_t|hook":9007199254740993}`),
	} {
		t.Run(name, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			plain := folderBoard(t, u, noteProps, "")
			asFolderBoard(t, u, spell(t, u))
			kept := contents(t, u.files())
			var unreadable *Unreadable
			if err := u.commit(); !errors.As(err, &unreadable) || unreadable.Path != u.folderFile {
				t.Fatalf("%v, want the folder board unreadable", err)
			}
			if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
				t.Error("changed the store")
			}
			if got := backups(t, u.boards, u.folderID); len(got) != 0 || u.s.loaded[u.repoID] {
				t.Errorf("backed up %v, loaded %v", got, u.s.loaded[u.repoID])
			}
			asFolderBoard(t, u, plain)
			u.finished(t, name+", then as the app writes it")
		})
	}
}

// What a folder board holds as the app reads it, easld takes in so: a whole number the app decodes
// as an Int however it is written, within ±2^53, and past it where a double is the app's own; each
// name an object holds once, however Swift spells it; a surrogate pair escaped. The backup is the
// file's own bytes.
func TestAFolderBoardIsTakenInHoldingWhatTheAppReadsInIt(t *testing.T) {
	type want struct {
		rev   int
		props map[string]any
	}
	folder := map[string]any{"markdown": "folder"}
	cases := map[string]struct {
		note string
		want want
	}{
		"its note's rev 2^31 - 1":                         {`"props":{"markdown":"folder"},"rev":2147483647`, want{2147483647, folder}},
		"its note's rev 1e2":                              {`"props":{"markdown":"folder"},"rev":1e2`, want{100, folder}},
		"its note's rev 100.0":                            {`"props":{"markdown":"folder"},"rev":100.0`, want{100, folder}},
		"its note's rev 1000e-1":                          {`"props":{"markdown":"folder"},"rev":1000e-1`, want{100, folder}},
		"a prop of 2^53 + 1, which the app reads rounded": {`"props":{"markdown":"folder","n":9007199254740993},"rev":1`, want{1, map[string]any{"markdown": "folder", "n": 9007199254740992.0}}},
		"a prop named once, composed":                     {`"props":{"markdown":"folder","caf\u00e9":1},"rev":1`, want{1, map[string]any{"markdown": "folder", "café": 1.0}}},
		"its note's markdown escaping a surrogate pair":   {`"props":{"markdown":"fo\uD83D\uDE00lder"},"rev":1`, want{1, map[string]any{"markdown": "fo😀lder"}}},
	}
	if strconv.IntSize == 64 {
		// Not a constant: 2^53 overflows a 32-bit int, which this case doesn't run on.
		exact := int64(1) << 53
		cases["its note's rev 2^53"] = struct {
			note string
			want want
		}{`"props":{"markdown":"folder"},"rev":9007199254740992`, want{int(exact), folder}}
	}
	for name, c := range cases {
		t.Run(name, func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			data := folderBoard(t, u, c.note, "")
			asFolderBoard(t, u, data)
			u.finished(t, name)
			if got := backups(t, u.boards, u.folderID); got[u.folderID+".json"] != string(data) {
				t.Errorf("backups %q, want the folder board's file as it was", got)
			}
			got := readStored(t, u.s, u.repoID)
			if len(got.Objects) != 1 || got.Objects[0].Rev != c.want.rev {
				t.Fatalf("the repository board holds %+v, want rev %d", got.Objects, c.want.rev)
			}
			for k, v := range c.want.props {
				if got.Objects[0].Props[k] != v {
					t.Errorf("props[%q] %v, want %v", k, got.Objects[0].Props[k], v)
				}
			}
		})
	}
}

// The review of the folder boards a repository's board takes in found easld reading a folder board
// in UTF-32 little-endian after its byte order mark, `FF FE 00 00`, which Foundation 6.1.3 takes
// for UTF-16 little-endian's and a NUL, and in UTF-16 or UTF-32 holding a code unit that is no
// character's, which it doesn't read at all: easld took each in, a unit that is no character's as
// U+FFFD. Neither is a board to the app, nor so to easld: the opening goes on, the file left as it
// is, unrecorded. Foundation's own mark for UTF-32 little-endian, `FE FF 00 00`, and a file in
// UTF-16 or UTF-32 with part of a unit at its end, which Foundation drops, are taken in.
func TestAFolderBoardIsReadInTheEncodingFoundationReads(t *testing.T) {
	ignored := map[string]func([]byte) []byte{
		"in UTF-32 little-endian after its byte order mark": func(data []byte) []byte {
			return inUnicode(data, 4, binary.LittleEndian, true)
		},
		"in UTF-16 holding a surrogate with no partner": func(data []byte) []byte {
			return bytes.Replace(inUnicode(data, 2, binary.LittleEndian, false), []byte{0x03, 0x26}, []byte{0x00, 0xD8}, 1)
		},
		"in UTF-16 big-endian after its mark, holding a trailing surrogate first": func(data []byte) []byte {
			return bytes.Replace(inUnicode(data, 2, binary.BigEndian, true), []byte{0x26, 0x03}, []byte{0xDC, 0x00}, 1)
		},
		"in UTF-32 holding a unit past U+10FFFF": func(data []byte) []byte {
			return bytes.Replace(inUnicode(data, 4, binary.LittleEndian, false), []byte{0x03, 0x26, 0, 0}, []byte{0, 0, 0x11, 0}, 1)
		},
		"in UTF-32 big-endian holding a surrogate": func(data []byte) []byte {
			return bytes.Replace(inUnicode(data, 4, binary.BigEndian, false), []byte{0, 0, 0x26, 0x03}, []byte{0, 0, 0xD8, 0}, 1)
		},
	}
	for name, encode := range ignored {
		t.Run(name+" is no board", func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			asFolderBoard(t, u, encode(folderBoard(t, u, `"props":{"markdown":"fo☃lder"},"rev":1`, "")))
			kept := contents(t, u.files())
			if err := u.commit(); err != nil {
				t.Fatal(err)
			}
			if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
				t.Error("took the folder board in, or wrote a ledger")
			}
			if got, err := u.s.Read(u.repoID); got != nil || err != nil {
				t.Errorf("the folder board was taken in into %+v (%v)", got, err)
			}
		})
	}
	read := map[string]func([]byte) []byte{
		"in UTF-32 little-endian after Foundation's mark for it, FE FF 00 00": func(data []byte) []byte {
			return append([]byte{0xFE, 0xFF, 0, 0}, inUnicode(data, 4, binary.LittleEndian, false)...)
		},
		"in UTF-16 little-endian, a byte after its last unit": func(data []byte) []byte {
			return append(inUnicode(data, 2, binary.LittleEndian, false), 'x')
		},
		"in UTF-32 big-endian after its mark, three bytes after its last unit": func(data []byte) []byte {
			return append(inUnicode(data, 4, binary.BigEndian, true), 0, 0, 0)
		},
	}
	for name, encode := range read {
		t.Run(name+" is taken in", func(t *testing.T) {
			u := newUnmigrated(t, false)
			u.s = New(u.boards, time.Hour, nil)
			data := encode(folderBoard(t, u, `"props":{"markdown":"fo☃lder"},"rev":1`, ""))
			asFolderBoard(t, u, data)
			u.finished(t, name)
			if got := backups(t, u.boards, u.folderID); got[u.folderID+".json"] != string(data) {
				t.Errorf("backups %q, want the folder board's file as it was", got)
			}
			if got := readStored(t, u.s, u.repoID); len(got.Objects) != 1 || got.Objects[0].Props["markdown"] != "fo☃lder" {
				t.Errorf("the repository board holds %+v, want the folder board's note", got.Objects)
			}
		})
	}
}

// A board's integers are those an int holds, as the app's are those an Int holds: one past them is
// no integer, the board unreadable, never one wrapped (1e20 read as -2^63).
func TestABoardHoldingAnIntegerPastAnIntsIsUnreadable(t *testing.T) {
	board := func(rev string) []byte {
		return []byte(`{"id":"brd_x","root":"/x","revision":1,"objects":[{"id":"obj_n","type":"note","frame":{"x":0,"y":0,"w":1,"h":1},` +
			`"z":1,"rev":` + rev + `,"createdBy":{"kind":"user"},"createdAt":"2026-10-01T12:00:00Z","updatedAt":"2026-10-01T12:00:00Z","props":{}}]}`)
	}
	past := []string{"1e20", "9223372036854775808", "-9223372036854775809e3"}
	if strconv.IntSize == 32 {
		past = append(past, "2147483648", "-2147483649")
	}
	for _, rev := range past {
		if snap, err := DecodeSnapshot(board(rev)); err == nil {
			t.Errorf("rev %s read as %d", rev, snap.Objects[0].Rev)
		}
	}
	if snap, err := DecodeSnapshot(board("2147483647")); err != nil || snap.Objects[0].Rev != 2147483647 {
		t.Errorf("rev 2^31 - 1: %v", err)
	}
}

// The review of the folder boards a repository's board takes in renamed a folder board's file, its
// bytes as they were: easld found the board as the app does, then read `<board id>.json` for it,
// and opened the repository board without it, the file left in the store unrecorded. The app keeps
// the file it found (BoardStore.storedPathBoards); easld takes the board in from that file, which
// moves to the backup folder, in this opening or, once it failed as it moved the file, in the next
// easld's. A folder board two files hold fails the opening, every file as it was, until one is gone;
// so does one in the repository board's own file, which the merge would write over.
func TestAFolderBoardIsTakenInFromTheFileItIsIn(t *testing.T) {
	renamed := func(t *testing.T, u *unmigrated) []byte {
		t.Helper()
		data, err := os.ReadFile(u.folderFile)
		if err != nil {
			t.Fatal(err)
		}
		file := filepath.Join(u.boards, "renamed.json")
		if err := os.Rename(u.folderFile, file); err != nil {
			t.Fatal(err)
		}
		u.folderFile = file
		return data
	}
	taken := func(t *testing.T, u *unmigrated, data []byte) {
		t.Helper()
		if got := backups(t, u.boards, u.folderID); !reflect.DeepEqual(got, map[string]string{u.folderID + ".json": string(data)}) {
			t.Errorf("backups %q, want the folder board's file as it was", got)
		}
		if got := readStored(t, u.s, u.repoID); len(got.Objects) != 1 || got.Objects[0].Props["markdown"] != "folder" {
			t.Errorf("the repository board holds %+v, want the folder board's note", got.Objects)
		}
	}
	t.Run("renamed", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		data := renamed(t, u)
		u.finished(t, "renamed")
		taken(t, u, data)
	})
	t.Run("renamed, its move failed once", func(t *testing.T) {
		u := newUnmigrated(t, false)
		data := renamed(t, u)
		failRename(t, &u.busy, func(from, _ string) bool { return from == u.folderFile })
		u.s = New(u.boards, time.Hour, nil)
		u.pending = u.s.pendingPath(u.repoID)
		if err := u.commit(); !errors.Is(err, syscall.EBUSY) {
			t.Fatalf("%v, want EBUSY", err)
		}
		pending, err := os.ReadFile(u.pending)
		if err != nil || !strings.Contains(string(pending), `"source" : "renamed.json"`) {
			t.Fatalf("pending run %s (%v), want its move from renamed.json", pending, err)
		}
		u.busy = false
		u.s = New(u.boards, time.Hour, nil)
		u.finished(t, "renamed, finished by the next easld")
		taken(t, u, data)
	})
	t.Run("in two files", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		data, err := os.ReadFile(u.folderFile)
		if err != nil {
			t.Fatal(err)
		}
		copied := filepath.Join(u.boards, "copy.json")
		if err := os.WriteFile(copied, data, 0o644); err != nil {
			t.Fatal(err)
		}
		files := append(u.files(), copied)
		kept := contents(t, files)
		if err := u.commit(); err == nil || !strings.Contains(err.Error(), "copy.json") {
			t.Fatalf("%v, want the opening refused for the folder board in two files", err)
		}
		if now := contents(t, files); !reflect.DeepEqual(now, kept) {
			t.Error("changed the store")
		}
		if got := backups(t, u.boards, u.folderID); len(got) != 0 || u.s.loaded[u.repoID] {
			t.Errorf("backed up %v, loaded %v", got, u.s.loaded[u.repoID])
		}
		if err := os.Remove(copied); err != nil {
			t.Fatal(err)
		}
		u.finished(t, "the copy gone")
		taken(t, u, data)
	})
	t.Run("in the repository board's own file", func(t *testing.T) {
		u := newUnmigrated(t, false)
		u.s = New(u.boards, time.Hour, nil)
		data, err := os.ReadFile(u.folderFile)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.Rename(u.folderFile, u.repoFile); err != nil {
			t.Fatal(err)
		}
		kept := contents(t, u.files())
		if err := u.commit(); err == nil || !strings.Contains(err.Error(), "the repository board's own file") {
			t.Fatalf("%v, want the opening refused for the folder board in the repository board's file", err)
		}
		if now := contents(t, u.files()); !reflect.DeepEqual(now, kept) {
			t.Error("changed the store")
		}
		if got := backups(t, u.boards, u.folderID); len(got) != 0 || u.s.loaded[u.repoID] {
			t.Errorf("backed up %v, loaded %v", got, u.s.loaded[u.repoID])
		}
		if err := os.Rename(u.repoFile, u.folderFile); err != nil {
			t.Fatal(err)
		}
		u.s = New(u.boards, time.Hour, nil)
		u.finished(t, "back in its own file, in the next easld")
		taken(t, u, data)
	})
}
