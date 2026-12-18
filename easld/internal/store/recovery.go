package store

import (
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
)

// WithRecoveryCopy annotates an unreadable board error on an explicit open or restore.
// Read-only callers leave the error and the store as they are.
func WithRecoveryCopy(err error) (error, bool) {
	var unreadable *Unreadable
	if !errors.As(err, &unreadable) {
		return err, false
	}
	path, copyErr := unreadable.recoveryCopy()
	if copyErr != nil {
		return fmt.Errorf("%w\nRecovery copy failed: %v", err, copyErr), true
	}
	return fmt.Errorf("%w\nRecovery copy: %s", err, path), true
}

func (e *Unreadable) recoveryCopy() (string, error) {
	if e.data == nil {
		return "", fmt.Errorf("could not read the board's bytes: %v", e.Err)
	}
	original, err := filepath.Abs(e.Path)
	if err != nil {
		return "", err
	}
	size, sum := int64(len(e.data)), sha256.Sum256(e.data)
	// Canonical board reads can follow a symlink. Recovery must never copy bytes from one.
	source, err := matchRecoveryBytes(original, size, sum)
	if err != nil {
		return "", err
	}
	path := fmt.Sprintf("%s.unreadable-%x", original, sum)
	matchCopy := func() error {
		info, err := matchRecoveryBytes(path, size, sum)
		if err == nil && os.SameFile(source, info) {
			return fmt.Errorf("%s points to the original board, not an independent copy", path)
		}
		return err
	}
	if err := matchCopy(); !errors.Is(err, fs.ErrNotExist) {
		if err != nil {
			return "", err
		}
		return path, syncDir(filepath.Dir(path))
	}

	tmp, err := stageAtomic(original, e.data, 0o600)
	if err != nil {
		return "", err
	}
	defer remove(tmp)
	if err := link(tmp, path); err != nil {
		if !errors.Is(err, fs.ErrExist) {
			return "", err
		}
		if err := matchCopy(); err != nil {
			return "", err
		}
	}
	return path, syncDir(filepath.Dir(path))
}

func matchRecoveryBytes(path string, size int64, sum [sha256.Size]byte) (fs.FileInfo, error) {
	f, info, err := openRegular(path)
	if err != nil {
		return nil, fmt.Errorf("%s: %w", path, err)
	}
	defer f.Close()
	if info.Size() == size {
		hash := sha256.New()
		n, err := io.Copy(hash, io.LimitReader(f, size+1))
		if err != nil {
			return nil, fmt.Errorf("%s: %w", path, err)
		}
		var got [sha256.Size]byte
		hash.Sum(got[:0])
		if n == size && got == sum {
			return info, nil
		}
	}
	return nil, fmt.Errorf("%s does not match the unreadable payload", path)
}
