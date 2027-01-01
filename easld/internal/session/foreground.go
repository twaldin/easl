package session

import (
	"path/filepath"
	"strings"
)

func programName(argv []string) string {
	if len(argv) == 0 || argv[0] == "" {
		return ""
	}
	first := strings.TrimPrefix(filepath.Base(argv[0]), "-")
	words := argv[1:]
	switch strings.TrimRight(strings.ToLower(first), "0123456789.") {
	case "node", "bun", "deno", "python", "ruby", "perl", "php", "sh", "bash", "zsh", "dash", "fish":
		for len(words) > 0 && strings.HasPrefix(words[0], "-") {
			switch words[0] {
			case "-c", "-e", "-m", "-r", "--eval", "--command":
				return first
			}
			words = words[1:]
		}
		if len(words) > 0 && strings.ContainsAny(words[0], "/.") && !strings.ContainsAny(words[0], " \t\n") {
			first = filepath.Base(words[0])
		}
	}
	// Operands can contain private text. The executable or script name is enough to identify it.
	return strings.Map(func(ch rune) rune {
		if ch < 32 || ch == 127 {
			return -1
		}
		return ch
	}, first)
}

// shells are the programs a terminal's shell can be (SessionProcesses.shells).
var shells = words("sh", "bash", "zsh", "dash", "fish", "ksh", "tcsh", "csh", "nu", "elvish", "xonsh", "login")

// isShell is whether argv0 runs a shell (SessionProcesses.isShell): by its last path component,
// a login shell's leading `-` dropped.
func isShell(argv0 string) bool {
	return shells[strings.TrimPrefix(filepath.Base(argv0), "-")]
}
