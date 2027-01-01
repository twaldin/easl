package main

import (
	"bytes"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestWindowsHostPersistsAnEditFromASecondConnection(t *testing.T) {
	base, err := os.MkdirTemp("", "eh-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(base) })
	home, root := filepath.Join(base, "state"), filepath.Join(base, "Easl démo")
	if err := os.Mkdir(root, 0o700); err != nil {
		t.Fatal(err)
	}
	socket := filepath.Join(home, "easl.sock")
	launch := func() (*client, func()) {
		in, owner := io.Pipe()
		log, exit := &syncBuffer{}, make(chan int, 1)
		go func() {
			defer in.Close()
			exit <- runIO([]string{"--home", home, "--stop-on-eof"}, in, io.Discard, log)
		}()
		t.Cleanup(func() { owner.Close() })
		return connect(t, socket, log), func() {
			owner.Close()
			select {
			case code := <-exit:
				if code != 0 {
					t.Fatalf("host exited %d: %s", code, log.String())
				}
			case <-time.After(10 * time.Second):
				t.Fatal("daemon failed to stop after its owner closed the pipe")
			}
		}
	}
	first, stop := launch()
	var diagnostics bytes.Buffer
	if code := run([]string{"--home", home}, &diagnostics); code != 1 ||
		!strings.Contains(diagnostics.String(), fmt.Sprintf("pid %d", os.Getpid())) {
		t.Fatalf("second host: %d: %s", code, &diagnostics)
	}
	params := map[string]any{"root": root}
	board := first.call(t, "board.open", params)["board"]
	second := connect(t, socket, &syncBuffer{})
	if opened := second.call(t, "board.open", params)["board"]; opened != board {
		t.Fatalf("second view opened %v instead of %v", opened, board)
	}
	obj := second.call(t, "object.create", map[string]any{"board": board, "type": "note",
		"props": map[string]any{"markdown": "Edited over the second connection."},
	})["object"].(map[string]any)
	stop()
	reopened, stop := launch()
	defer stop()
	if got := reopened.call(t, "board.open", params)["board"]; got != board {
		t.Fatalf("reopened %v instead of %v", got, board)
	}
	got := reopened.call(t, "object.get", map[string]any{"board": board, "id": obj["id"]})["object"].(map[string]any)
	if text := got["props"].(map[string]any)["markdown"]; text != "Edited over the second connection." {
		t.Fatalf("saved note is %q", text)
	}
}
