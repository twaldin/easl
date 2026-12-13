package store

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode/utf16"
	"unicode/utf8"
)

// The app reads a board file with Foundation's JSONDecoder (JSON5 off), which takes more than RFC
// 8259 JSON. It reads the file in UTF-16 or UTF-32, or after a byte order mark (jsonUTF8). Its scan
// (JSONScanner.scan) checks the text's structure alone, a comma allowed after an object's last
// member and an array's last element, and leaves each string and number to be read when a
// Decodable decodes it, a name when one decodes its object, every name of it at once
// (KeyedContainer.stringify): a value nothing decodes may hold an escape JSON has none of (`\q`,
// `\u12XX`), a control character unescaped, bytes that aren't UTF-8, or a number such as `1e+`.
// It refuses arrays and objects nested more than jsonDepth deep, and whitespace but JSON's four.

// jsonDepth is how deep JSONScanner nests arrays and objects, the top-level one counted.
const jsonDepth = 512

// errNotJSON is a text JSONDecoder doesn't read.
var errNotJSON = errors.New("isn't JSON the app's JSONDecoder reads")

// scanJSON reads text, UTF-8, as JSONScanner.scan does: one value, JSON's whitespace around it.
// member, unless nil, is called with each member of the top-level object, if it is one, in order:
// its key's token and its value's, as text holds them. It returns where each comma after the
// last member of an object, or the last element of an array, is, in order.
func scanJSON(text []byte, member func(key, value []byte)) ([]int, error) {
	s := jsonScan{text: text, member: member}
	if !s.value() {
		return nil, errNotJSON
	}
	if _, more := s.next(); more {
		return nil, errNotJSON
	}
	return s.commas, nil
}

// withoutCommas is text without the bytes at commas, places in it in order (scanJSON's): JSON
// encoding/json reads as JSONDecoder reads it, but for a value nothing decodes. text itself when
// there are none.
func withoutCommas(text []byte, commas []int) []byte {
	if len(commas) == 0 {
		return text
	}
	out := make([]byte, 0, len(text)-len(commas))
	from := 0
	for _, at := range commas {
		out = append(out, text[from:at]...)
		from = at + 1
	}
	return append(out, text[from:]...)
}

// appJSON is data, a board file, as JSON encoding/json reads as the app's JSONDecoder reads it, but
// for a value nothing decodes: in UTF-8 (jsonUTF8), without the commas after a last member or
// element (scanJSON, withoutCommas); an error for a file JSONDecoder reads no JSON in.
func appJSON(data []byte) ([]byte, error) {
	text, err := jsonUTF8(data)
	if err != nil {
		return nil, err
	}
	commas, err := scanJSON(text, nil)
	if err != nil {
		return nil, err
	}
	return withoutCommas(text, commas), nil
}

// jsonScan is scanJSON's reading of text, at i, depth arrays and objects deep.
type jsonScan struct {
	text   []byte
	i      int
	depth  int
	commas []int
	member func(key, value []byte)
}

// next is the byte at i once i is past whitespace (DocumentReader.consumeWhitespace); false at the
// text's end.
func (s *jsonScan) next() (byte, bool) {
	for ; s.i < len(s.text); s.i++ {
		if c := s.text[s.i]; c != ' ' && c != '\t' && c != '\r' && c != '\n' {
			return c, true
		}
	}
	return 0, false
}

// value reads a value from i (JSONScanner.scanValue).
func (s *jsonScan) value() bool {
	c, ok := s.next()
	switch {
	case !ok:
		return false
	case c == '"':
		return s.str()
	case c == '{':
		return s.object()
	case c == '[':
		return s.array()
	case c == 't':
		return s.word("true")
	case c == 'f':
		return s.word("false")
	case c == 'n':
		return s.word("null")
	case c == '-', '0' <= c && c <= '9':
		// A run of digits, signs, points and exponents (skipNumber): decoding it checks it.
		for s.i++; s.i < len(s.text) && strings.IndexByte("0123456789.+-eE", s.text[s.i]) >= 0; s.i++ {
		}
		return true
	}
	return false
}

// word reads w, a literal, at i.
func (s *jsonScan) word(w string) bool {
	end := s.i + len(w)
	if end > len(s.text) || string(s.text[s.i:end]) != w {
		return false
	}
	s.i = end
	return true
}

// str reads a string from its opening quote at i (skipUTF8StringTillNextUnescapedQuote): to the
// first quote no backslash escapes, a backslash escaping the byte after it, and, after a `u`, the
// four bytes after that, none a quote.
func (s *jsonScan) str() bool {
	for s.i++; s.i < len(s.text); s.i++ {
		switch s.text[s.i] {
		case '"':
			s.i++
			return true
		case '\\':
			if s.i++; s.i < len(s.text) && s.text[s.i] == 'u' {
				if len(s.text)-s.i <= 4 || bytes.IndexByte(s.text[s.i+1:s.i+5], '"') >= 0 {
					return false
				}
				s.i += 4
			}
		}
	}
	return false
}

// array reads an array from its `[` at i (scanArray).
func (s *jsonScan) array() bool {
	if s.depth == jsonDepth {
		return false
	}
	s.depth++
	s.i++
	if c, ok := s.next(); ok && c == ']' {
		s.i++
		s.depth--
		return true
	}
	for {
		if !s.value() {
			return false
		}
		if ended, ok := s.after(']'); !ok || ended {
			return ok
		}
	}
}

// object reads an object from its `{` at i (scanObject), each member of the top-level one told
// to member.
func (s *jsonScan) object() bool {
	if s.depth == jsonDepth {
		return false
	}
	s.depth++
	top := s.depth == 1 && s.member != nil
	s.i++
	if c, ok := s.next(); ok && c == '}' {
		s.i++
		s.depth--
		return true
	}
	for {
		if c, ok := s.next(); !ok || c != '"' {
			return false
		}
		key := s.i
		if !s.str() {
			return false
		}
		keyEnd := s.i
		if c, ok := s.next(); !ok || c != ':' {
			return false
		}
		s.i++
		s.next()
		value := s.i
		if !s.value() {
			return false
		}
		if top {
			s.member(s.text[key:keyEnd], s.text[value:s.i])
		}
		if ended, ok := s.after('}'); !ok || ended {
			return ok
		}
	}
}

// after reads what follows a member or element, its collection's end, or a comma and, if it is
// the last's, that end: whether the collection ended there; not ok for anything else.
func (s *jsonScan) after(end byte) (ended, ok bool) {
	c, ok := s.next()
	switch {
	case ok && c == ',':
		comma := s.i
		s.i++
		if c, ok = s.next(); !ok || c != end {
			// Another member or element, which the caller reads (or the text's end, which it
			// fails at).
			return false, true
		}
		s.commas = append(s.commas, comma)
	case !ok || c != end:
		return false, false
	}
	s.i++
	s.depth--
	return true, true
}

// jsonString is the string a token of scanJSON's, lit, holds as JSONDecoder decodes it
// (JSONScanner.stringValue): UTF-8 between its escapes, no control character unescaped, each
// escape one of JSON's and a \u escape of a surrogate the first of a pair, lead then trail. It
// is lit's own bytes when lit holds no escape. False for a string JSONDecoder refuses, and for
// lit not a string's.
func jsonString(lit []byte) ([]byte, bool) {
	if len(lit) < 2 || lit[0] != '"' {
		return nil, false
	}
	text := lit[1 : len(lit)-1]
	var out []byte
	from := 0
	for i := 0; i < len(text); {
		if c := text[i]; c < 0x20 {
			return nil, false
		} else if c != '\\' {
			i++
			continue
		}
		if !utf8.Valid(text[from:i]) {
			return nil, false
		}
		out = append(out, text[from:i]...)
		// str read a byte after the backslash, and four after a u.
		r, n := rune(text[i+1]), 2
		switch r {
		case '"', '\\', '/':
		case 'b':
			r = '\b'
		case 'f':
			r = '\f'
		case 'n':
			r = '\n'
		case 'r':
			r = '\r'
		case 't':
			r = '\t'
		case 'u':
			r, n = hex4(text[i+2:i+6]), 6
			if 0xDC00 <= r && r <= 0xDFFF {
				return nil, false
			}
			if 0xD800 <= r && r <= 0xDBFF {
				// A lead surrogate: a trail must be escaped after it, which str read four bytes of.
				if len(text) < i+8 || text[i+6] != '\\' || text[i+7] != 'u' {
					return nil, false
				}
				trail := hex4(text[i+8 : i+12])
				if trail < 0xDC00 || trail > 0xDFFF {
					return nil, false
				}
				r, n = utf16.DecodeRune(r, trail), 12
			}
			if r < 0 {
				return nil, false
			}
		default:
			return nil, false
		}
		out = utf8.AppendRune(out, r)
		i += n
		from = i
	}
	if !utf8.Valid(text[from:]) {
		return nil, false
	}
	if from == 0 {
		return text, true
	}
	return append(out, text[from:]...), true
}

// hex4 is the number the four hexadecimal digits b spell (_parseHexIntegerDigits); -1 if they
// don't.
func hex4(b []byte) rune {
	var r rune
	for _, c := range b {
		switch {
		case '0' <= c && c <= '9':
			r = r<<4 | rune(c-'0')
		case 'a' <= c && c <= 'f':
			r = r<<4 | rune(c-'a'+10)
		case 'A' <= c && c <= 'F':
			r = r<<4 | rune(c-'A'+10)
		default:
			return -1
		}
	}
	return r
}

// jsonUTF8 is data as UTF-8, as Foundation 6.1.3's JSONDecoder reads it
// (JSONDecoder.withUTF8Representation): in the encoding its first bytes name, UTF-8 unless they are
// a byte order mark, which goes, or the NUL bytes UTF-16 or UTF-32 gives the first two ASCII
// characters of a JSON text. The marks are Foundation's: `00 00 FE FF` for UTF-32 big-endian,
// `FE FF 00 00` for UTF-32 little-endian, `FE FF` for UTF-16 big-endian and `FF FE` for UTF-16
// little-endian, which UTF-32 little-endian's own mark, `FF FE 00 00`, starts with: such a file is
// read as UTF-16 after its first two bytes, a NUL first, which no JSON text starts with. A file in
// UTF-16 or UTF-32 holding a code unit that is no character's (a surrogate with no partner, or a
// UTF-32 unit past U+10FFFF or of a surrogate) isn't read at all, as String(bytes:encoding:) reads
// none (errNotText); a part of a code unit at its end is dropped, as Foundation drops it.
func jsonUTF8(data []byte) ([]byte, error) {
	bom, unit, big := 0, 1, false
	switch b := data; {
	case bytes.HasPrefix(b, []byte{0, 0, 0xFE, 0xFF}):
		bom, unit, big = 4, 4, true
	case bytes.HasPrefix(b, []byte{0xFE, 0xFF, 0, 0}):
		bom, unit = 4, 4
	case bytes.HasPrefix(b, []byte{0xFE, 0xFF}):
		bom, unit, big = 2, 2, true
	case bytes.HasPrefix(b, []byte{0xFF, 0xFE}):
		bom, unit = 2, 2
	case bytes.HasPrefix(b, []byte{0xEF, 0xBB, 0xBF}):
		bom = 3
	case len(b) >= 4:
		switch [4]bool{b[0] == 0, b[1] == 0, b[2] == 0, b[3] == 0} {
		case [4]bool{true, true, true, false}:
			unit, big = 4, true
		case [4]bool{true, false, true, false}:
			unit, big = 2, true
		case [4]bool{false, true, true, true}:
			unit = 4
		case [4]bool{false, true, false, true}:
			unit = 2
		}
	case len(b) == 2 && (b[0] == 0) != (b[1] == 0):
		unit, big = 2, b[0] == 0
	}
	data = data[bom:]
	if unit == 1 {
		return data, nil
	}
	var order binary.ByteOrder = binary.LittleEndian
	if big {
		order = binary.BigEndian
	}
	text := make([]byte, 0, len(data))
	for len(data) >= unit {
		var r rune
		if unit == 4 {
			r, data = rune(order.Uint32(data)), data[4:]
		} else if r, data = rune(order.Uint16(data)), data[2:]; utf16.IsSurrogate(r) {
			if len(data) < 2 {
				return nil, errNotText
			}
			// U+FFFD unless r leads and the next unit trails: no pair decodes to it.
			if r = utf16.DecodeRune(r, rune(order.Uint16(data))); r == utf8.RuneError {
				return nil, errNotText
			}
			data = data[2:]
		}
		if !utf8.ValidRune(r) {
			return nil, errNotText
		}
		text = utf8.AppendRune(text, r)
	}
	return text, nil
}

// errNotText is a board file in UTF-16 or UTF-32 holding a code unit that is no character's.
var errNotText = errors.New("holds a UTF-16 or UTF-32 code unit that is no character's")

// decodeTakenIn is the board text holds, JSON read in UTF-8 and without the commas after a last
// member or element (withoutCommas: boardHeader's of a folder board, appJSON of the repository
// board), as the app's JSONDecoder decodes it, for easld to take in (a folder board) or write over
// (the repository board taking it in, or written to its own file); an error when the app decodes
// something easld wouldn't hold as it does, or that easld would write back otherwise than the app
// reads it. Go's decoder, unlike JSONDecoder, reads a string that isn't text (a byte
// that isn't UTF-8, or a surrogate escape with no partner), anywhere in the file, as U+FFFD, where
// the app decodes none (isText); takes the last of the members an object names twice, anywhere in
// it, where the app takes the first, names compared as Swift compares strings, by canonical
// equivalence (`"é"` and `"e\u0301"` are one name: distinctMembers); reads a number as a double,
// where the app decodes an Int as the integer the number spells (exactInts); and reads a number
// nearer 0 than the least double as 0, which the app refuses (doubles). What easld holds as the app
// doesn't (heldAsRead) is refused too. A number JSONDecoder decodes as a Double it rounds as Go
// does.
func decodeTakenIn(text []byte) (*Snapshot, error) {
	if !isText(text) {
		return nil, errors.New("holds a string that isn't text (a byte that isn't UTF-8, or a surrogate escape with no partner), which the app doesn't decode and easld would read as U+FFFD")
	}
	if err := distinctMembers(text); err != nil {
		return nil, fmt.Errorf("%w, the first of which the app reads, and easld the last", err)
	}
	var raw any
	if err := decodeExact(text, &raw); err != nil {
		return nil, err
	}
	if err := exactInts(raw); err != nil {
		return nil, err
	}
	if err := heldAsRead(raw); err != nil {
		return nil, err
	}
	raw, err := doubles(raw)
	if err != nil {
		return nil, err
	}
	return decodeSnapshot(raw)
}

// heldAsRead is an error when board, a board file decoded exactly (decodeExact), holds what easld
// would hold, and write back, otherwise than the app reads it, or reads where the app reads
// nothing:
//   - an object's props that aren't an object: the app holds any JSON value there, easld an object
//     (`["KEEP", 123]` would be `{}`);
//   - a date the app's decoder (dateDecodingStrategy .iso8601) doesn't read and Go's does: one
//     that isn't RFC 3339's date and time to the second (isFileTime), as `00:00:00,123Z` or
//     `00:00:00.123Z`, at an object's createdAt, updatedAt or contentUpdatedAt, a mention's
//     stagedAt, in the tray or a queued message, a marker's raisedAt or a message's queuedAt; an
//     object's expires that ObjectExpiry doesn't read (isExpiry: a fraction after a `,`);
//   - what easld holds as nothing and drops, where the app holds a value: an object's parent, the
//     prompt target's chosen terminal, a queued message's from, label or html, or a worktree's
//     region held as "", and an object's contentUpdatedAt at the first instant of year 1 (Go's
//     zero time);
//   - what the app doesn't decode and easld would skip or read as nothing: a marker's message or
//     raisedBy that isn't a string or its earlierTurn a boolean, and a worktree's branch or region
//     that isn't a string. The lists of ids or strings a board holds (relaunchedAgents,
//     exitedAgents, a prompt target's focusOrder, a repository's merged boards) decodeSnapshot
//     refuses an element of that isn't a string, null too, as it does for every board it opens.
func heldAsRead(board any) error {
	var errs []error
	refuse := func(format string, args ...any) { errs = append(errs, fmt.Errorf(format, args...)) }
	date := func(what string, v any) {
		if v != nil && !isFileTime(v) {
			refuse("%s %v isn't a date the app reads (RFC 3339's date and time to the second)", what, v)
		}
	}
	empty := func(what string, m map[string]any, key string) {
		if s, ok := m[key].(string); ok && s == "" {
			refuse(`%s.%s is "", which the app holds and easld would drop`, what, key)
		}
	}
	typed := func(what string, v any, is func(any) bool) {
		if v != nil && !is(v) {
			refuse("%s %v isn't of the type the app decodes", what, v)
		}
	}
	mention := func(what string, v any) {
		men, _ := v.(map[string]any)
		date(what+".stagedAt", men["stagedAt"])
		mentionTargetAsRead(what+".target", men["target"], refuse)
	}
	m, _ := board.(map[string]any)
	objects, _ := m["objects"].([]any)
	for i, v := range objects {
		o, _ := v.(map[string]any)
		what := fmt.Sprintf("objects[%d]", i)
		if props, present := o["props"]; present {
			if _, ok := props.(map[string]any); !ok {
				refuse("%s.props isn't an object: the app holds any JSON value there, which easld would write back as {}", what)
			}
		}
		empty(what, o, "parent")
		for _, key := range []string{"createdAt", "updatedAt", "contentUpdatedAt"} {
			date(what+"."+key, o[key])
		}
		if s, ok := o["contentUpdatedAt"].(string); ok {
			if t, err := time.Parse(time.RFC3339, s); err == nil && t.IsZero() {
				refuse("%s.contentUpdatedAt %s is the instant easld holds as none, and would drop", what, s)
			}
		}
		if s, ok := o["expires"].(string); ok && !isExpiry(s) {
			refuse("%s.expires %s isn't an expiry the app reads", what, s)
		}
	}
	tray, _ := m["tray"].([]any)
	for i, v := range tray {
		mention(fmt.Sprintf("tray[%d]", i), v)
	}
	attention, _ := m["attention"].([]any)
	for i, v := range attention {
		a, _ := v.(map[string]any)
		what := fmt.Sprintf("attention[%d]", i)
		date(what+".raisedAt", a["raisedAt"])
		typed(what+".message", a["message"], isString)
		typed(what+".raisedBy", a["raisedBy"], isString)
		typed(what+".earlierTurn", a["earlierTurn"], isBool)
	}
	if p, ok := m["promptTarget"].(map[string]any); ok {
		empty("promptTarget", p, "chosen")
	}
	for _, key := range []string{"messages", "htmlMessages"} {
		queues, _ := m[key].(map[string]any)
		for _, tile := range sortedKeys(queues) {
			list, _ := queues[tile].([]any)
			for i, v := range list {
				message, _ := v.(map[string]any)
				what := fmt.Sprintf("%s[%q][%d]", key, tile, i)
				date(what+".queuedAt", message["queuedAt"])
				for _, k := range []string{"from", "label", "html"} {
					empty(what, message, k)
				}
				mentions, _ := message["mentions"].([]any)
				for j, men := range mentions {
					mention(fmt.Sprintf("%s.mentions[%d]", what, j), men)
				}
			}
		}
	}
	if repo, ok := m["repo"].(map[string]any); ok {
		worktrees, _ := repo["worktrees"].([]any)
		for i, v := range worktrees {
			w, _ := v.(map[string]any)
			what := fmt.Sprintf("repo.worktrees[%d]", i)
			typed(what+".branch", w["branch"], isString)
			typed(what+".region", w["region"], isString)
			empty(what, w, "region")
		}
	}
	return errors.Join(errs...)
}

// mentionTargetAsRead checks the fields MentionTarget.init(from:) decodes, leaving unknown
// fields alone. Its Ints must also survive the board's Double representation.
func mentionTargetAsRead(what string, v any, refuse func(string, ...any)) {
	target, _ := v.(map[string]any)
	kind, _ := target["kind"].(string)
	if !mentionKinds[kind] {
		return // decodeMention reports a missing target or unknown kind.
	}
	check := func(m map[string]any, prefix string, optional bool, is func(any) bool, keys ...string) {
		for _, key := range keys {
			if value := m[key]; !(optional && value == nil) && !is(value) {
				if prefix != "" {
					key = prefix + "." + key
				}
				refuse("%s.%s isn't of the type the app decodes or wouldn't round-trip", what, key)
			}
		}
	}
	field := func(optional bool, is func(any) bool, keys ...string) {
		check(target, "", optional, is, keys...)
	}
	nested := func(key string, optional bool) map[string]any {
		value := target[key]
		m, ok := value.(map[string]any)
		if !ok && !(optional && value == nil) {
			refuse("%s.%s isn't an object", what, key)
		}
		return m
	}
	oneOf := func(options ...string) func(any) bool {
		return func(v any) bool {
			s, ok := v.(string)
			return ok && slices.Contains(options, s)
		}
	}
	isInt := func(v any) bool {
		n, ok := v.(json.Number)
		return ok && wholeWithin(string(n), 1<<53)
	}
	isStrings := func(v any) bool {
		list, ok := v.([]any)
		for _, item := range list {
			if !isString(item) {
				return false
			}
		}
		return ok
	}
	if kind != "group" {
		field(false, isString, "object")
	}
	switch kind {
	case "code", "note":
		if lines := nested("lines", false); lines != nil {
			check(lines, "lines", false, isInt, "start", "end")
		}
		if kind == "code" {
			field(false, isString, "path")
			field(true, isString, "side", "symbol", "commit", "diff")
		} else {
			field(false, oneOf("paragraph", "item", "heading", "quote", "code", "row", "html"), "block")
			field(false, isStrings, "headings")
			field(false, isString, "text")
		}
	case "dom":
		field(false, isString, "url", "selector")
		field(true, isString, "text")
		if point := nested("point", true); point != nil {
			check(point, "point", false, isInt, "x", "y", "w", "h")
		}
	case "terminal":
		field(false, isString, "text")
		field(true, oneOf("selection", "rows", "command"), "part")
		if command := nested("command", true); command != nil {
			check(command, "command", true, isString, "command")
			check(command, "command", true, isInt, "exit", "durationMs")
		}
	case "group":
		field(false, isStrings, "objects")
		field(true, isString, "name")
	case "image":
		field(false, isString, "path")
		field(false, isInt, "x", "y")
	case "console":
		field(false, isString, "url")
		if entry := nested("entry", false); entry != nil {
			check(entry, "entry", false, isInt, "seq")
			check(entry, "entry", false, oneOf("console", "exception", "request"), "kind")
			check(entry, "entry", false, isString, "time", "level", "text")
			check(entry, "entry", true, isString, "source", "stack", "method", "url", "resource")
			check(entry, "entry", true, isInt, "status")
		}
	}
}

// expiry is ObjectExpiry.parse's form of a date: RFC 3339's date and time, a fraction after a `.`
// alone, of at most the nine digits Go reads (it drops the rest, which the app reads), `T` and `Z`
// in either case. Go's parse checks the rest (a day its month has).
var expiry = regexp.MustCompile(`^\d{4}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])[Tt](?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\.\d{1,9})?(?:[Zz]|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])$`)

// isExpiry is whether s is an expiry the app reads as easld does (expiry).
func isExpiry(s string) bool { return expiry.MatchString(s) }

// exactInts is an error when a number of board, a board file decoded exactly (decodeExact), that
// the app decodes as an Int and easld holds as an int (the board's format, revision and
// lifecycleSeq's counts, each object's rev and contentRev) isn't a whole number within ±2^53: the
// app reads the integer it spells, exactly, through 2^63, where easld holds a double, and writes it
// back as one, which the app reads otherwise past 2^53 (`9007199254740993` is
// `9007199254740992`). What isn't a number is left for decodeSnapshot to refuse.
func exactInts(board any) error {
	m, _ := board.(map[string]any)
	check := func(what string, v any) error {
		if n, ok := v.(json.Number); ok && !wholeWithin(n.String(), 1<<53) {
			return fmt.Errorf("%s %s isn't a whole number within ±2^53: the app reads the integer it spells, which easld would hold as a double", what, n)
		}
		return nil
	}
	errs := []error{check("format", m["format"]), check("revision", m["revision"])}
	seq, _ := m["lifecycleSeq"].(map[string]any)
	for _, k := range sortedKeys(seq) {
		errs = append(errs, check(fmt.Sprintf("lifecycleSeq[%q]", k), seq[k]))
	}
	objects, _ := m["objects"].([]any)
	for i, o := range objects {
		object, _ := o.(map[string]any)
		errs = append(errs, check(fmt.Sprintf("objects[%d].rev", i), object["rev"]), check(fmt.Sprintf("objects[%d].contentRev", i), object["contentRev"]))
	}
	return errors.Join(errs...)
}

// wholeWithin is whether lit, a JSON number, spells a whole number of at most limit in magnitude,
// limit below 10^16: its digits, its fraction and its exponent alike (`100`, `1e2`, `100.0` and
// `1000e-1` are 100; `100.5` is none).
func wholeWithin(lit string, limit uint64) bool {
	lit = strings.TrimPrefix(lit, "-")
	exponent := ""
	if i := strings.IndexAny(lit, "eE"); i >= 0 {
		lit, exponent = lit[:i], lit[i+1:]
	}
	whole, fraction, _ := strings.Cut(lit, ".")
	digits := strings.TrimLeft(whole+fraction, "0")
	if digits == "" {
		return true
	}
	shift := 0
	if exponent != "" {
		var err error
		// An exponent past an int's is a number past limit, or no whole number.
		if shift, err = strconv.Atoi(exponent); err != nil {
			return false
		}
	}
	significant := strings.TrimRight(digits, "0")
	// The number is significant times ten to the power of shift: no whole number when shift is
	// below 0 (significant ends in no 0), 10^16 or more once it is 17 digits long. An exponent near
	// an int's least or greatest wraps as it is added to, far outside 0 to 16 either way.
	shift += len(digits) - len(significant) - len(fraction)
	if shift < 0 || shift > 16 || len(significant)+shift > 16 {
		return false
	}
	v, err := strconv.ParseUint(significant+strings.Repeat("0", shift), 10, 64)
	return err == nil && v <= limit
}

// doubles is v, a JSON value decoded exactly (decodeExact), with each number the double
// encoding/json decodes it to (strconv.ParseFloat), in place; an error for one past the largest
// double, which encoding/json refuses, and for one other than 0 that is nearer 0 than half the
// least double (`1e-400`), which ParseFloat reads as 0 and Foundation refuses.
func doubles(v any) (any, error) {
	switch x := v.(type) {
	case json.Number:
		f, err := x.Float64()
		// Its digits before any exponent, one of them not 0, spell a number other than 0.
		mantissa, _, _ := strings.Cut(strings.ToLower(x.String()), "e")
		if err == nil && f == 0 && strings.Trim(mantissa, "-0.") != "" {
			err = fmt.Errorf("number %s is nearer 0 than any double: the app refuses it, and easld would read it as 0", x)
		}
		return f, err
	case map[string]any:
		for k, e := range x {
			var err error
			if x[k], err = doubles(e); err != nil {
				return nil, err
			}
		}
	case []any:
		for i, e := range x {
			var err error
			if x[i], err = doubles(e); err != nil {
				return nil, err
			}
		}
	}
	return v, nil
}
