package measure

import (
	"errors"
	"io"
	"os"
)

// MaxReadBytes is the most of a file ReadRegular reads.
const MaxReadBytes = 64 << 20

// ErrNotRegular: the path names a FIFO, socket, device or directory, which a read could block on
// or never finish.
var ErrNotRegular = errors.New("not a regular file")

// ErrTooLarge: the file holds more than MaxReadBytes.
var ErrTooLarge = errors.New("file too large")

// OpenRegular opens a regular file for reading without blocking on a FIFO or opening a terminal.
func OpenRegular(file string) (*os.File, error) {
	f, err := openLocalFile(file)
	if err != nil {
		return nil, err
	}
	info, err := f.Stat()
	if err != nil {
		f.Close()
		return nil, err
	}
	if !info.Mode().IsRegular() {
		f.Close()
		return nil, ErrNotRegular
	}
	return f, nil
}

// ReadRegular is os.ReadFile for a regular file of at most MaxReadBytes (OpenRegular).
func ReadRegular(file string) ([]byte, error) {
	f, err := OpenRegular(file)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	data, err := io.ReadAll(io.LimitReader(f, MaxReadBytes+1))
	if err != nil {
		return nil, err
	}
	if len(data) > MaxReadBytes {
		return nil, ErrTooLarge
	}
	return data, nil
}
