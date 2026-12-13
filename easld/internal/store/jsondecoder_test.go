package store

import (
	"errors"
	"testing"
)

// jsonUTF8 reads a board file's bytes as Foundation 6.1.3's JSONDecoder does
// (JSONDecoder.withUTF8Representation, then String(bytes:encoding:)), each case's outcome as Swift
// 6.1.3 gave it.
func TestABoardFileIsReadInTheEncodingFoundationTakesItToBeIn(t *testing.T) {
	for _, c := range []struct {
		name string
		data []byte
		text string // "" for none
	}{
		{"UTF-8", []byte(`{"a":1}`), `{"a":1}`},
		{"UTF-8 after its mark", []byte("\xEF\xBB\xBF{}"), `{}`},
		{"UTF-16 little-endian", []byte("{\x00}\x00"), `{}`},
		{"UTF-16 big-endian after its mark", []byte("\xFE\xFF\x00{\x00}"), `{}`},
		{"UTF-16 little-endian after its mark", []byte("\xFF\xFE{\x00}\x00"), `{}`},
		{"UTF-16 little-endian, a byte after its last unit", []byte("{\x00}\x00x"), `{}`},
		{"UTF-16, a digit in two bytes", []byte("\x001"), `1`},
		{"UTF-16 little-endian, a pair", []byte("[\x00\"\x00\x3D\xD8\x00\xDE\"\x00]\x00"), "[\"😀\"]"},
		{"UTF-32 big-endian", []byte("\x00\x00\x00{\x00\x00\x00}"), `{}`},
		{"UTF-32 big-endian after its mark", []byte("\x00\x00\xFE\xFF\x00\x00\x00{\x00\x00\x00}"), `{}`},
		{"UTF-32 little-endian", []byte("{\x00\x00\x00}\x00\x00\x00"), `{}`},
		{"UTF-32 little-endian after Foundation's mark for it", []byte("\xFE\xFF\x00\x00{\x00\x00\x00}\x00\x00\x00"), `{}`},
		{"UTF-32 little-endian, three bytes after its last unit", []byte("{\x00\x00\x00}\x00\x00\x00\x00\x00\x00"), `{}`},
		{"UTF-32 little-endian after its own mark, read as UTF-16", []byte("\xFF\xFE\x00\x00{\x00\x00\x00}\x00\x00\x00"), "\x00{\x00}\x00"},
		{"UTF-16 little-endian, a lead surrogate with no partner", []byte("[\x00\"\x00\x00\xD8\"\x00]\x00"), ""},
		{"UTF-16 little-endian, a trail surrogate first", []byte("[\x00\"\x00\x00\xDC\"\x00]\x00"), ""},
		{"UTF-16 little-endian, a lead surrogate last", []byte("[\x00\"\x00\x00\xD8"), ""},
		{"UTF-16 little-endian, a lead surrogate and a byte last", []byte("[\x00\"\x00\x00\xD8x"), ""},
		{"UTF-32 little-endian, a unit past U+10FFFF", []byte("[\x00\x00\x00\x00\x00\x11\x00]\x00\x00\x00"), ""},
		{"UTF-32 little-endian, a surrogate", []byte("[\x00\x00\x00\x00\xD8\x00\x00]\x00\x00\x00"), ""},
		{"UTF-32 big-endian, a unit past 2^31", []byte("\x00\x00\x00[\xFF\xFF\xFF\xFF\x00\x00\x00]"), ""},
	} {
		text, err := jsonUTF8(c.data)
		if c.text == "" {
			if !errors.Is(err, errNotText) {
				t.Errorf("%s: %q (%v), want none", c.name, text, err)
			}
		} else if err != nil || string(text) != c.text {
			t.Errorf("%s: %q (%v), want %q", c.name, text, err, c.text)
		}
	}
}

// wholeWithin reads a JSON number as the integer it spells, as JSONDecoder decodes an Int, however
// it is written.
func TestAWholeNumberIsReadHoweverItIsWritten(t *testing.T) {
	for lit, want := range map[string]bool{
		"0": true, "-0": true, "0.0e-99999999999999999999": true, "9007199254740992": true, "-9007199254740992": true,
		"9007199254740992.000": true, "9.007199254740992e15": true, "90071992547409920e-1": true, "1e2": true, "1E+2": true,
		"100.0": true, "1000e-1": true, "0.5e1": true,
		"9007199254740993": false, "-9007199254740993": false, "9007199254740993.0": false, "9.007199254740993e15": false,
		"1e16": false, "1e20": false, "9223372036854775808": false, "1.5": false, "100.5": false, "1e-1": false,
		"1e99999999999999999999": false, "1e-99999999999999999999": false, "1e-9223372036854775808": false,
		"1e9223372036854775807": false, "12345678901234567890123": false,
	} {
		if got := wholeWithin(lit, 1<<53); got != want {
			t.Errorf("wholeWithin(%s) = %v, want %v", lit, got, want)
		}
	}
}

// A pending run's move names the file it takes a board from as the scan found it: a name in the
// store of a file whose extension Foundation names `json`, not a path, nor the repository board's
// own file. Foundation names none for `.json`, `..json` or `..x.json`.
func TestAPendingRunMovesOnlyAFileTheScanReadsABoardFrom(t *testing.T) {
	const id = "brd_0123456789abcdef0123"
	for name, want := range map[string]bool{
		"brd_folder.json": true, "renamed.json": true, ".x.json": true, "a..json": true, "é.json": true,
		".json": false, "..json": false, "..x.json": false, "...json": false, id + ".json": false, "renamed": false,
		"renamed.json.bak": false, "renamed.JSON": false, "../renamed.json": false, "sub/renamed.json": false, "/boards/renamed.json": false,
		"renamed.json/": false, "": false, ".": false, "..": false,
	} {
		if got := isSourceName(name, id); got != want {
			t.Errorf("isSourceName(%q) = %v, want %v", name, got, want)
		}
	}
}
