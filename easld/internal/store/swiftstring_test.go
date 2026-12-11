package store

import (
	"strings"
	"testing"
)

// Strings compare as Swift 6.1.3's String compares them (each pair as a Swift program read it):
// equal when its normalizer makes them one NFC form, however long a run of combining marks, and
// otherwise ordered by those forms, scalar by scalar, a string another starts with byte for byte
// the lesser. Its normalizer orders marks within a segment begun by a character of class 0,
// U+0F75 too, whose decomposition starts with a mark: `a` and two U+0F75 differ from `a`, U+0F71,
// U+0F71, U+0F74, U+0F74, which are canonically equivalent; and it composes ᾀ before U+0300 in
// the next segment, which NFC would make ᾂ. Names are told apart by canonical equivalence, which
// every two strings Swift holds equal have.
func TestStringsCompareAsSwiftComparesThem(t *testing.T) {
	marks := strings.Repeat("\u0315", 30)
	long := strings.Repeat("\u0315", 100)
	for _, c := range []struct {
		a, b      string
		cmp       int
		canonical bool
	}{
		{"p" + marks + "\u0300", "p\u0300" + marks, 0, true},
		{"p" + long + "\u0300", "p\u0300" + long, 0, true},
		{"caf\u00e9", "cafe\u0301", 0, true},
		{"K", "\u212a", 0, true},
		{"\u00c5", "\u212b", 0, true},
		{"\uac00", "\u1100\u1161", 0, true},
		{"\uac01", "\u1100\u1161\u11a8", 0, true},
		{"a\u0323\u0302", "a\u0302\u0323", 0, true},
		{"a\u0344", "a\u0308\u0301", 0, true},
		{"a\u0f71\u0f71\u0f74\u0f74", "a\u0f71\u0f74\u0f71\u0f74", 0, true},
		{"a\u0f75", "a\u0f71\u0f74", 0, true},
		{"a\u0f75\u0f75", "a\u0f71\u0f71\u0f74\u0f74", 1, true},
		{"\u0f75\u0f75", "\u0f71\u0f71\u0f74\u0f74", 1, true},
		{"\U0001d15e\u0f73", "\U0001d157\u0f71\u0f72\U0001d165", 1, true},
		{"\u1f80\u0f75\u0300", "\u1f82\u0f71\u0f74", -1, true},
		{"e\u0301", "f", 1, false},
		{"\u00e9", "f", 1, false},
		{"a", "b", -1, false},
		{"obj_a", "obj_a", 0, true},
		{"p" + marks + "\u0300", "p" + marks, 1, false},
	} {
		if got := compareStrings(c.a, c.b); got != c.cmp {
			t.Errorf("compareStrings(%+q, %+q) = %d, want %d", c.a, c.b, got, c.cmp)
		}
		if got := compareStrings(c.b, c.a); got != -c.cmp {
			t.Errorf("compareStrings(%+q, %+q) = %d, want %d", c.b, c.a, got, -c.cmp)
		}
		if got := sameString(c.a, c.b); got != (c.cmp == 0) {
			t.Errorf("sameString(%+q, %+q) = %v", c.a, c.b, got)
		}
		if got := canonicalString(c.a) == canonicalString(c.b); got != c.canonical {
			t.Errorf("canonicalString(%+q) == canonicalString(%+q) is %v", c.a, c.b, got)
		}
	}
	if err := distinctMembers([]byte(`{"p` + marks + `\u0300":1,"p\u0300` + marks + `":2}`)); err == nil {
		t.Error("two spellings of a long run of marks named twice")
	}
}
