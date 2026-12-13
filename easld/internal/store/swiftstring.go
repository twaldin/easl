package store

import (
	"bytes"
	"cmp"
	"slices"
	"strings"
	"unicode/utf8"

	"golang.org/x/text/unicode/norm"
)

// Swift 6.1.3's String compares strings by the NFC form its own normalizer makes
// (StringComparison.swift, NFD.swift, NFC.swift), not norm.NFC's, which applies the Stream-Safe
// Text Format: that breaks a run of more than 30 characters that aren't starters with U+034F, so
// two spellings of one long run of combining marks Swift holds equal (`p`, 30 U+0315 and U+0300;
// `p`, U+0300 and 30 U+0315) would differ. Nor is Swift's form quite canonical equivalence: its
// normalizer puts marks in canonical order only within a segment, one begun by each character
// whose own combining class is 0, though its decomposition starts with a mark (U+0F73, U+0F75,
// U+0F81), so `a` and two U+0F75 differ to Swift from `a`, U+0F71, U+0F71, U+0F74, U+0F74.

// char is a character of a string being normalized and its canonical combining class.
type char struct {
	r     rune
	class uint8
}

// decomposed is s's characters, each replaced by its canonical decomposition, its marks put in
// canonical order (by class, stably): within each run of marks (canonical decomposition, NFD), or,
// as Swift's _NFDNormalizer orders them, within each segment begun by a character of s of class 0.
func decomposed(s string, swift bool) []char {
	chars := make([]char, 0, len(s))
	var one [utf8.UTFMax]byte
	var parts []byte
	segment := 0
	order := func(from int) {
		slices.SortStableFunc(chars[from:], func(a, b char) int { return cmp.Compare(a.class, b.class) })
	}
	for _, r := range s {
		b := one[:utf8.EncodeRune(one[:], r)]
		if swift && norm.NFD.Properties(b).CCC() == 0 {
			order(segment)
			segment = len(chars)
		}
		parts = norm.NFD.Append(parts[:0], b...)
		for p := parts; len(p) > 0; {
			class := norm.NFD.Properties(p).CCC()
			r, n := utf8.DecodeRune(p)
			chars = append(chars, char{r, class})
			p = p[n:]
		}
	}
	if swift {
		order(segment)
		return chars
	}
	for start := 0; start < len(chars); {
		end := start
		for end < len(chars) && chars[end].class != 0 {
			end++
		}
		if end > start {
			slices.SortStableFunc(chars[start:end], func(a, b char) int { return cmp.Compare(a.class, b.class) })
			start = end
		} else {
			start++
		}
	}
	return chars
}

// isASCII is whether s is ASCII alone, its own form in each.
func isASCII(s string) bool {
	for i := range len(s) {
		if s[i] >= utf8.RuneSelf {
			return false
		}
	}
	return true
}

// canonicalString is s's canonical decomposition (NFD), without the Stream-Safe Text Format's
// limit: two strings are canonically equivalent when theirs are equal. Two strings Swift holds
// equal always are (its normalizer only decomposes, orders marks and composes), and some it holds
// apart are too (swiftString).
func canonicalString(s string) string {
	if isASCII(s) {
		return s
	}
	var out strings.Builder
	for _, c := range decomposed(s, false) {
		out.WriteRune(c.r)
	}
	return out.String()
}

// swiftString is s in the NFC form Swift's String compares (_NFCNormalizer over _NFDNormalizer):
// Swift's segments decomposed and ordered (decomposed), then composed as its _NFCNormalizer
// composes, a mark joining the last starter (the composee) unless the last mark held since it is
// of its class or above, or a starter is. Two strings are equal to Swift when theirs are.
func swiftString(s string) string {
	if isASCII(s) {
		return s
	}
	var out strings.Builder
	composee, held := rune(-1), []char(nil)
	for _, c := range decomposed(s, true) {
		switch {
		case composee < 0:
			if c.class != 0 {
				out.WriteRune(c.r)
				continue
			}
			composee = c.r
			continue
		case len(held) == 0 || held[len(held)-1].class < c.class:
			if p, ok := composite(composee, c.r); ok {
				composee = p
				continue
			}
		}
		if c.class != 0 {
			held = append(held, c)
			continue
		}
		out.WriteRune(composee)
		for _, h := range held {
			out.WriteRune(h.r)
		}
		composee, held = c.r, held[:0]
	}
	if composee >= 0 {
		out.WriteRune(composee)
	}
	for _, h := range held {
		out.WriteRune(h.r)
	}
	return out.String()
}

// composite is the primary composite of a, a starter or one composed of it, and b, if they have
// one: the one character NFC makes of the two, so long as it decomposes to a's decomposition and
// then b, as a pair in Swift's composition table does (NFC makes U+1F82 of ᾀ and U+0300 by putting
// U+0300 before ᾀ's U+0345, which Swift's normalizer, composing ᾀ in a segment of its own, does not).
func composite(a, b rune) (rune, bool) {
	var pair [2 * utf8.UTFMax]byte
	n := utf8.EncodeRune(pair[:], a)
	split := n
	n += utf8.EncodeRune(pair[n:], b)
	var held [2 * utf8.UTFMax]byte
	c := norm.NFC.Append(held[:0], pair[:n]...)
	r, size := utf8.DecodeRune(c)
	if size != len(c) {
		return 0, false
	}
	parts := append(norm.NFD.Bytes(pair[:split]), norm.NFD.Bytes(pair[split:n])...)
	return r, bytes.Equal(norm.NFD.Bytes(c), parts)
}

// sameString is whether a and b are one string to Swift's `==` (swiftString).
func sameString(a, b string) bool { return a == b || swiftString(a) == swiftString(b) }

// compareStrings orders a and b as Swift's String `<` does: -1, 0 or 1. A string the other starts
// with, byte for byte, is the lesser; otherwise their NFC forms (swiftString) are compared scalar by
// scalar, and when one form is the other's start, the string of fewer bytes is the lesser, as
// _StringGutsSlice.compare has it.
func compareStrings(a, b string) int {
	switch {
	case a == b:
		return 0
	case strings.HasPrefix(b, a):
		return -1
	case strings.HasPrefix(a, b):
		return 1
	}
	x, y := []rune(swiftString(a)), []rune(swiftString(b))
	for i := range min(len(x), len(y)) {
		if x[i] != y[i] {
			return cmp.Compare(x[i], y[i])
		}
	}
	if len(x) == len(y) {
		return 0
	}
	return cmp.Or(cmp.Compare(len(a), len(b)), strings.Compare(a, b))
}
