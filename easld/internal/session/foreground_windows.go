//go:build windows

package session

// ForegroundState reports unknown on Windows because /proc does not exist there.
// Callers treat unknown as inconclusive rather than evidence that an agent exited.
func ForegroundState(shell int) (pid int, known bool) { return 0, false }

// ForegroundProgram reports unknown on Windows because /proc does not exist there.
func ForegroundProgram(shell int) (shellName, program string, atPrompt bool) { return "", "", false }
