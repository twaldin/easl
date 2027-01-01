//go:build windows

package session

// shellPaths is unused on Windows: programs start from argv with the user's environment rather
// than probing a POSIX interactive login shell.
type shellPaths struct{}

func (m *Manager) interactivePath([]string, string) string { return "" }
