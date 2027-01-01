//go:build windows

package zmxtest

import (
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"sync"
)

var (
	buildOnce sync.Once
	builtBin  string
	buildErr  error
)

// Install compiles (once per test process) and copies a native fake `easl-session.exe` into `dir`.
func Install(dir string) (string, error) {
	buildOnce.Do(func() {
		tmp, err := os.MkdirTemp("", "easl-zmxtest-*")
		if err != nil {
			buildErr = err
			return
		}
		src := filepath.Join(tmp, "main.go")
		bin := filepath.Join(tmp, "easl-session.exe")
		if err := os.WriteFile(src, []byte(windowsFakeSource), 0o600); err != nil {
			buildErr = err
			return
		}
		cmd := exec.Command("go", "build", "-o", bin, src)
		cmd.Env = append(os.Environ(), "GO111MODULE=off", "CGO_ENABLED=0")
		if out, err := cmd.CombinedOutput(); err != nil {
			buildErr = fmt.Errorf("build zmxtest windows fake: %v: %s", err, out)
			return
		}
		builtBin = bin
	})
	if buildErr != nil {
		return "", buildErr
	}
	dst := filepath.Join(dir, "easl-session.exe")
	in, err := os.Open(builtBin)
	if err != nil {
		return "", err
	}
	defer in.Close()
	out, err := os.OpenFile(dst, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o755)
	if err != nil {
		return "", err
	}
	if _, err := io.Copy(out, in); err != nil {
		out.Close()
		return "", err
	}
	return dst, out.Close()
}

const windowsFakeSource = `package main

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

func main() {
	state := os.Getenv("ZMX_DIR")
	args := os.Args[1:]
	if len(args) == 0 {
		return
	}
	switch args[0] {
	case "create", "attach":
		rest := args[1:]
		labels := ""
		shell := ""
		afterShell := false
		for len(rest) > 0 && strings.HasPrefix(rest[0], "-") {
			switch rest[0] {
			case "--":
				rest = rest[1:]
				goto doneFlags
			case "--labels":
				if len(rest) < 2 {
					os.Exit(2)
				}
				if labels != "" {
					labels += " "
				}
				labels += rest[1]
				rest = rest[2:]
			case "--shell":
				if len(rest) < 2 {
					os.Exit(2)
				}
				shell = rest[1]
				rest = rest[2:]
			case "--after-shell":
				afterShell = true
				rest = rest[1:]
			default:
				os.Exit(2)
			}
		}
	doneFlags:
		if len(rest) == 0 {
			os.Exit(2)
		}
		name := rest[0]
		cmdArgs := rest[1:]
		target := filepath.Join(state, name)
		if _, err := os.Stat(target); err == nil {
			return
		}
		cwd, _ := os.Getwd()
		var b strings.Builder
		fmt.Fprintf(&b, "labels=%s\n", labels)
		fmt.Fprintf(&b, "cwd=%s\n", cwd)
		fmt.Fprintf(&b, "socket=%s\n", os.Getenv("EASL_SOCKET"))
		fmt.Fprintf(&b, "tile=%s\n", os.Getenv("EASL_TILE_ID"))
		fmt.Fprintf(&b, "path=%s\n", os.Getenv("PATH"))
		if shell != "" {
			fmt.Fprintf(&b, "shell=%s\n", shell)
		}
		if afterShell {
			fmt.Fprintf(&b, "after_shell=1\n")
		}
		for _, a := range cmdArgs {
			fmt.Fprintf(&b, "arg=%s\n", a)
		}
		for _, kv := range os.Environ() {
			fmt.Fprintf(&b, "env=%s\n", kv)
		}
		if err := os.WriteFile(target, []byte(b.String()), 0o600); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
	case "list":
		entries, err := os.ReadDir(state)
		if err != nil {
			fmt.Fprintf(os.Stdout, "no sessions found in %s\n", state)
			return
		}
		found := false
		for _, e := range entries {
			if e.IsDir() {
				continue
			}
			found = true
			name := e.Name()
			p := filepath.Join(state, name)
			data, err := os.ReadFile(p)
			if err != nil {
				continue
			}
			lines := strings.Split(strings.TrimSuffix(string(data), "\n"), "\n")
			dead := false
			labels := ""
			pid := "4242424"
			for _, line := range lines {
				line = strings.TrimSuffix(line, "\r")
				if line == "dead" {
					dead = true
				} else if v, ok := strings.CutPrefix(line, "labels="); ok {
					labels = v
				} else if v, ok := strings.CutPrefix(line, "pid="); ok && v != "" {
					pid = v
				}
			}
			if dead {
				_ = os.Remove(p)
				fmt.Fprintf(os.Stdout, "  name=%s\terr=ConnectionRefused\tstatus=cleaning up\n", name)
				continue
			}
			fmt.Fprintf(os.Stdout, "  name=%s\tpid=%s\tclients=0\tcreated=1\tcwd=file://h/tmp\tcmd=pwsh", name, pid)
			if labels != "" {
				fmt.Fprintf(os.Stdout, "\t%s", strings.ReplaceAll(labels, " ", "\t"))
			}
			fmt.Fprint(os.Stdout, "\n")
		}
		if !found {
			fmt.Fprintf(os.Stdout, "no sessions found in %s\n", state)
		}
	case "get":
		if len(args) < 2 {
			os.Exit(2)
		}
		data, err := os.ReadFile(filepath.Join(state, args[1]))
		if err != nil {
			fmt.Fprintf(os.Stderr, "error: session=%s not found\n", args[1])
			os.Exit(1)
		}
		for _, line := range strings.Split(strings.TrimSuffix(string(data), "\n"), "\n") {
			line = strings.TrimSuffix(line, "\r")
			if v, ok := strings.CutPrefix(line, "labels="); ok {
				fmt.Fprintln(os.Stdout, v)
			}
		}
	case "kill":
		if len(args) < 2 {
			os.Exit(2)
		}
		p := filepath.Join(state, args[1])
		if _, err := os.Stat(p); err != nil {
			fmt.Fprintf(os.Stdout, "error: failed to kill session=%s: SessionNotFound\n", args[1])
			os.Exit(1)
		}
		if err := os.Remove(p); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		fmt.Fprintf(os.Stdout, "killed session %s\n", args[1])
	case "version":
		fmt.Fprintf(os.Stdout, "easl-session\t0.1.0\nsocket_dir\t%s\nlog_dir\t\t%s\n", state, filepath.Join(state, "logs"))
	}
}
`
