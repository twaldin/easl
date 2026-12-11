//go:build linux || darwin

package swiftjson

import (
	"bytes"
	"os"
	"runtime/debug"
	"syscall"
	"testing"
)

// Rotating none of a slice before the rest, or all of it, leaves the slice as it is without
// writing to it, so that an entry of a typed map that a merge's empty side is rotated about is
// not reversed twice over: rotated here is a page mapped read-only, which a write faults on.
func TestRotatingNoneOrAllWritesNothing(t *testing.T) {
	page, err := syscall.Mmap(-1, 0, os.Getpagesize(), syscall.PROT_READ, syscall.MAP_PRIVATE|syscall.MAP_ANON)
	if err != nil {
		t.Fatal(err)
	}
	defer syscall.Munmap(page)
	defer debug.SetPanicOnFault(debug.SetPanicOnFault(true))
	w := &Writer{e: &encoder{}}
	w.e.buf = *bytes.NewBuffer(page)
	for _, k := range []int{0, len(page)} {
		func() {
			defer func() {
				if p := recover(); p != nil {
					t.Errorf("rotating %d of %d bytes: %v", k, len(page), p)
				}
			}()
			rotate(page, k)
			w.rotate(mark{}, mark{k}, mark{len(page)})
		}()
	}
	defer func() {
		if recover() == nil {
			t.Error("writing to the read-only page did not fault")
		}
	}()
	page[0] = 1
}
