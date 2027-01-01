package main

import (
	"bufio"
	"io"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/server"
)

func TestRelayRoundTripOverStdio(t *testing.T) {
	dir, err := os.MkdirTemp("", "er-")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(dir)
	path := filepath.Join(dir, "private", "easl.sock")
	srv, err := server.Listen(path, func(req any, _ *server.Conn) any {
		return map[string]any{"result": req}
	}, nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer srv.Close()
	in, write := io.Pipe()
	defer write.Close()
	out, reply := io.Pipe()
	defer out.Close()
	go func() { reply.CloseWithError(relayStdio(path, in, reply)) }()
	go func() { _, _ = io.WriteString(write, "{\"id\":52}\n") }()
	type result struct {
		line string
		err  error
	}
	resultCh := make(chan result, 1)
	go func() {
		line, err := bufio.NewReader(out).ReadString('\n')
		resultCh <- result{line, err}
	}()
	select {
	case got := <-resultCh:
		if got.err != nil || got.line != "{\"result\":{\"id\":52}}\n" {
			t.Fatalf("relay reply = %q (%v)", got.line, got.err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("no reply over stdio")
	}
}
