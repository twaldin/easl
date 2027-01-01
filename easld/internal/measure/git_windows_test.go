package measure

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/windows"
)

const gitTestMode = "EASLD_MEASURE_TEST_GIT_MODE"

func TestMain(m *testing.M) {
	switch mode := os.Getenv(gitTestMode); mode {
	case "child":
		time.Sleep(30 * time.Second)
		os.Exit(0)
	case "overflow":
		os.Stderr.Close()
		chunk := strings.Repeat("x", 4096)
		for {
			if _, err := io.WriteString(os.Stdout, chunk); err != nil {
				os.Exit(1)
			}
		}
	case "inherited-pipe", "no-pipe":
		cmd := exec.Command(os.Args[0])
		cmd.Env = append(os.Environ(), gitTestMode+"=child")
		if mode == "inherited-pipe" {
			cmd.Stdout = os.Stdout
		}
		if err := cmd.Start(); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(2)
		}
		if err := os.WriteFile("helper.pid", []byte(strconv.Itoa(cmd.Process.Pid)), 0o600); err != nil {
			os.Exit(3)
		}
		if mode == "no-pipe" {
			for limit := time.Now().Add(30 * time.Second); time.Now().Before(limit); time.Sleep(5 * time.Millisecond) {
				if _, err := os.Stat("finish"); err == nil {
					os.Exit(0)
				}
			}
			os.Exit(4)
		}
		os.Exit(0)
	}
	os.Exit(m.Run())
}

func installWindowsTestGit(t *testing.T) {
	t.Helper()
	bin := t.TempDir()
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	in, err := os.Open(self)
	if err != nil {
		t.Fatal(err)
	}
	defer in.Close()
	out, err := os.Create(filepath.Join(bin, "git.exe"))
	if err != nil {
		t.Fatal(err)
	}
	_, copyErr := io.Copy(out, in)
	if err := errors.Join(copyErr, out.Close()); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", bin+string(os.PathListSeparator)+os.Getenv("PATH"))
}

func TestWindowsGitDoesNotLeaveDescendants(t *testing.T) {
	installWindowsTestGit(t)
	for _, mode := range []string{"inherited-pipe", "no-pipe"} {
		t.Run(mode, func(t *testing.T) {
			t.Setenv(gitTestMode, mode)
			dir := t.TempDir()
			ctx, cancel := context.WithTimeout(t.Context(), 6*time.Second)
			defer cancel()
			result := make(chan error, 1)
			go func() {
				_, err := RunGitContext(ctx, []string{"status"}, dir, nil, 1024, 0)
				result <- err
			}()
			var child windows.Handle
			for deadline := time.Now().Add(4 * time.Second); time.Now().Before(deadline); time.Sleep(5 * time.Millisecond) {
				select {
				case err := <-result:
					t.Fatalf("git returned before the descendant check: %v", err)
				default:
				}
				data, err := os.ReadFile(filepath.Join(dir, "helper.pid"))
				if err != nil || len(data) == 0 {
					continue
				}
				pid, err := strconv.Atoi(string(data))
				if err != nil || pid < 1 {
					t.Fatalf("invalid helper pid %q: %v", data, err)
				}
				child, err = windows.OpenProcess(windows.SYNCHRONIZE|windows.PROCESS_TERMINATE, false, uint32(pid))
				if err != nil {
					t.Fatal(err)
				}
				break
			}
			if child == 0 {
				t.Fatal("git never started its helper")
			}
			t.Cleanup(func() {
				windows.TerminateProcess(child, 1)
				windows.CloseHandle(child)
			})
			if mode == "inherited-pipe" {
				cancel()
			} else if err := os.WriteFile(filepath.Join(dir, "finish"), nil, 0o600); err != nil {
				t.Fatal(err)
			}
			select {
			case err := <-result:
				var failure *GitError
				if mode == "inherited-pipe" && (!errors.As(err, &failure) || failure.Kind != "cancelled") || mode == "no-pipe" && err != nil {
					t.Fatalf("git: %v", err)
				}
			case <-time.After(3 * time.Second):
				t.Fatal("git did not return")
			}
			if status, err := windows.WaitForSingleObject(child, 2000); status != windows.WAIT_OBJECT_0 || err != nil {
				t.Fatalf("helper survived git: wait status %d, %v", status, err)
			}
		})
	}
}

func TestWindowsGitOutputLimit(t *testing.T) {
	installWindowsTestGit(t)
	t.Setenv(gitTestMode, "overflow")
	data, err := RunGit([]string{"status"}, t.TempDir(), nil, 1024, 4*time.Second)
	var failure *GitError
	if !errors.As(err, &failure) || failure.Kind != "outputTooLarge" || string(data) != strings.Repeat("x", 1024) {
		t.Fatalf("got %d bytes and %v", len(data), err)
	}
}
