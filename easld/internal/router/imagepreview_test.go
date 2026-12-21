package router

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"hash/crc32"
	"image"
	"image/color"
	"image/jpeg"
	"image/png"
	"net"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/server"
	"golang.org/x/sys/unix"
)

func previewPNG(t *testing.T, w, h int) []byte {
	t.Helper()
	im := image.NewNRGBA(image.Rect(0, 0, w, h))
	for y := range h {
		for x := range w {
			alpha := uint8(127)
			if x < w/2 {
				alpha = 0
			}
			im.SetNRGBA(x, y, color.NRGBA{uint8(x*19 + y*37), uint8(x*41 + y*7), uint8(x * y), alpha})
		}
	}
	var b bytes.Buffer
	if err := (&png.Encoder{CompressionLevel: png.NoCompression}).Encode(&b, im); err != nil {
		t.Fatal(err)
	}
	return b.Bytes()
}

func previewObject(t *testing.T, f *fixture, path string) string {
	t.Helper()
	return idOf(f.result("object.create", map[string]any{"type": "image", "props": map[string]any{"path": path}, "frame": map[string]any{"x": 0.0, "y": 0.0, "w": 200.0, "h": 100.0}}))
}

func previewResult(t *testing.T, f *fixture, params map[string]any) map[string]any {
	t.Helper()
	c := &conn{}
	reply := f.on(c, "image.preview", params)
	if sent := c.messages(); reply == nil && len(sent) == 1 {
		reply = sent[0]
	}
	if reply["ok"] != true {
		t.Fatalf("image.preview: %v", reply)
	}
	return reply["result"].(map[string]any)
}

func TestImagePreviewConsumerDimensionsAlphaAndVersion(t *testing.T) {
	for _, size := range [][4]int{{641, 319, 128, 64}, {319, 641, 64, 128}, {1024, 1, 128, 1}} {
		t.Run(fmt.Sprint(size), func(t *testing.T) {
			f := newFixture(t)
			path := filepath.Join(f.board.Root(), "preview.png")
			data := previewPNG(t, size[0], size[1])
			if err := os.WriteFile(path, data, 0600); err != nil {
				t.Fatal(err)
			}
			id := previewObject(t, f, "preview.png")
			p := map[string]any{"id": id, "maxPixels": 128.0}
			got := previewResult(t, f, p)
			if got["kind"] != "preview" || got["naturalWidth"] != size[0] || got["naturalHeight"] != size[1] || got["width"] != size[2] || got["height"] != size[3] {
				t.Fatalf("preview dimensions: %v", got)
			}
			encoded, err := base64.StdEncoding.DecodeString(got["data"].(string))
			if err != nil || len(encoded) >= len(data) {
				t.Fatalf("preview payload: bytes=%d original=%d err=%v", len(encoded), len(data), err)
			}
			decoded, err := png.Decode(bytes.NewReader(encoded))
			if err != nil {
				t.Fatal(err)
			}
			if decoded.Bounds().Dx() != size[2] || decoded.Bounds().Dy() != size[3] {
				t.Fatal(decoded.Bounds())
			}
			_, _, _, alpha := decoded.At(0, 0).RGBA()
			if alpha != 0 {
				t.Fatalf("transparent pixel became opaque: %d", alpha)
			}
			_, _, _, alpha = decoded.At(size[2]-1, 0).RGBA()
			if alpha != 127*257 {
				t.Fatalf("partial alpha changed: %d", alpha)
			}
			version := got["version"].(measure.ImageVersion)
			var st unix.Stat_t
			if err := unix.Stat(path, &st); err != nil {
				t.Fatal(err)
			}
			stamp := fmt.Sprintf("%d:%d:%d:%d:%d", st.Dev, st.Ino, st.Size, st.Mtim.Sec*1_000_000_000+st.Mtim.Nsec, st.Ctim.Sec*1_000_000_000+st.Ctim.Nsec)
			if version.Root != f.board.Root() || version.Path != path || version.Stamp != stamp {
				t.Fatalf("version=%+v expected stamp=%s", version, stamp)
			}
			if err := os.WriteFile(path, append(data, 0), 0600); err != nil {
				t.Fatal(err)
			}
			next := previewResult(t, f, p)["version"].(measure.ImageVersion)
			if next.Stamp == version.Stamp {
				t.Fatal("changed source reused old version")
			}
		})
	}
}

func previewChunk(kind string, data []byte) []byte {
	chunk := make([]byte, len(data)+12)
	binary.BigEndian.PutUint32(chunk, uint32(len(data)))
	copy(chunk[4:], kind)
	copy(chunk[8:], data)
	binary.BigEndian.PutUint32(chunk[len(chunk)-4:], crc32.ChecksumIEEE(chunk[4:len(chunk)-4]))
	return chunk
}

func TestImagePreviewOriginalSelectionAndCorruptRaster(t *testing.T) {
	large := previewPNG(t, 512, 256)
	animation := append(append(append([]byte{}, large[:33]...), previewChunk("acTL", []byte{0, 0, 0, 2, 0, 0, 0, 0})...), large[33:]...)
	exif := []byte{'I', 'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0}
	oriented := append(append(append([]byte{}, large[:33]...), previewChunk("eXIf", exif)...), large[33:]...)
	var smallJPEG bytes.Buffer
	if err := jpeg.Encode(&smallJPEG, image.NewRGBA(image.Rect(0, 0, 128, 128)), &jpeg.Options{Quality: 1}); err != nil {
		t.Fatal(err)
	}
	for name, data := range map[string][]byte{"animation": animation, "orientation": oriented, "fullsize": previewPNG(t, 32, 32), "unsupported": []byte("<svg/>"), "jpeg": smallJPEG.Bytes()} {
		t.Run(name, func(t *testing.T) {
			f := newFixture(t)
			if err := os.WriteFile(filepath.Join(f.board.Root(), "source"), data, 0600); err != nil {
				t.Fatal(err)
			}
			id := previewObject(t, f, "source")
			got := previewResult(t, f, map[string]any{"id": id, "maxPixels": 128.0})
			if got["kind"] != "original" || len(got) != 1 {
				t.Fatalf("expected explicit original: %v", got)
			}
		})
	}
	f := newFixture(t)
	if err := os.WriteFile(filepath.Join(f.board.Root(), "broken"), large[:45], 0600); err != nil {
		t.Fatal(err)
	}
	id := previewObject(t, f, "broken")
	if code, _ := errorOf(f.call("image.preview", map[string]any{"id": id, "maxPixels": 128.0})); code != "unreadable" {
		t.Fatalf("corrupt raster code=%s", code)
	}
}

func TestImagePreviewAuthorizationAndRequestErrors(t *testing.T) {
	f := newFixture(t)
	outside := filepath.Join(t.TempDir(), "outside.png")
	if err := os.WriteFile(outside, previewPNG(t, 512, 256), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, filepath.Join(f.board.Root(), "escape.png")); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{outside, "escape.png", "../outside.png", "~/secret", "https://example.com/image.png", "file://elsewhere/secret"} {
		id := previewObject(t, f, path)
		if code, _ := errorOf(f.call("image.preview", map[string]any{"id": id, "maxPixels": 128.0})); code != "refused" {
			t.Errorf("%s code=%s", path, code)
		}
	}
	missing := previewObject(t, f, "missing.png")
	for _, value := range []any{nil, "128", true, 63.0, 2049.0, 128.5} {
		if code, _ := errorOf(f.call("image.preview", map[string]any{"id": missing, "maxPixels": value})); code != "invalid_params" {
			t.Errorf("pixels=%v code=%s", value, code)
		}
	}
	if code, _ := errorOf(f.call("image.preview", map[string]any{"id": missing, "maxPixels": 128.0})); code != "not_found" {
		t.Fatal(code)
	}
	wrong := idOf(f.result("object.create", note(0, map[string]any{"markdown": "not an image"})))
	if code, _ := errorOf(f.call("image.preview", map[string]any{"id": wrong, "maxPixels": 128.0})); code != "invalid_params" {
		t.Fatal(code)
	}
	big := filepath.Join(f.board.Root(), "big.png")
	file, err := os.Create(big)
	if err != nil {
		t.Fatal(err)
	}
	if err := file.Truncate(measure.ImageFileLimit + 1); err != nil {
		t.Fatal(err)
	}
	file.Close()
	id := previewObject(t, f, "big.png")
	if code, _ := errorOf(f.call("image.preview", map[string]any{"id": id, "maxPixels": 128.0})); code != "too_large" {
		t.Fatal(code)
	}
}

func TestImagePreviewDisconnectDoesNotReleaseBlockedReads(t *testing.T) {
	f := newFixture(t)
	heldID := previewObject(t, f, "held.png")
	board, root := f.openBoard("other")
	nextID := idOf(f.result("object.create", map[string]any{
		"board": board, "type": "image", "props": map[string]any{"path": "next.png"},
		"frame": map[string]any{"x": 0.0, "y": 0.0, "w": 200.0, "h": 100.0},
	}))
	data := previewPNG(t, 256, 128)
	for _, path := range []string{filepath.Join(f.board.Root(), "held.png"), filepath.Join(root, "next.png")} {
		if err := os.WriteFile(path, data, 0600); err != nil {
			t.Fatal(err)
		}
	}

	held := make(chan context.Context, 2)
	admitted := make(chan string, 2)
	release := make(chan struct{})
	unblock := sync.OnceFunc(func() { close(release) })
	f.router.readPreview = func(ctx context.Context, root, path string, maxPixels int) (*measure.ImagePreview, error) {
		if path == "held.png" {
			held <- ctx
			<-release
		} else {
			admitted <- path
		}
		return measure.BoardImagePreview(ctx, root, path, maxPixels)
	}
	queuedStarted, queuedDone, nextStarted := make(chan struct{}), make(chan struct{}), make(chan struct{})
	socketDir, err := os.MkdirTemp("/tmp", "easl-preview-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(socketDir) })
	srv, err := server.Listen(filepath.Join(socketDir, "s.sock"), func(req any, c *server.Conn) any {
		switch req.(map[string]any)["id"] {
		case "queued":
			close(queuedStarted)
			defer close(queuedDone)
		case "next":
			close(nextStarted)
		}
		return f.router.Handle(req, c)
	}, f.router.Answer, f.router.Push)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(srv.Close)
	t.Cleanup(unblock)
	request := func(id, method string, params map[string]any) net.Conn {
		t.Helper()
		c, err := net.Dial("unix", srv.Path())
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { c.Close() })
		if err := c.SetDeadline(time.Now().Add(2 * time.Second)); err != nil {
			t.Fatal(err)
		}
		if err := json.NewEncoder(c).Encode(map[string]any{"id": id, "method": method, "params": params}); err != nil {
			t.Fatal(err)
		}
		return c
	}
	read := func(c net.Conn) map[string]any {
		t.Helper()
		var reply map[string]any
		if err := json.NewDecoder(c).Decode(&reply); err != nil {
			t.Fatal(err)
		}
		return reply
	}
	assertBlocked := func() {
		t.Helper()
		select {
		case path := <-admitted:
			t.Fatalf("preview %q was admitted while both reads were held", path)
		case <-time.After(25 * time.Millisecond):
		}
	}

	heldParams := map[string]any{"id": heldID, "board": f.board.ID(), "maxPixels": 64}
	first := request("first", "image.preview", heldParams)
	second := request("second", "image.preview", heldParams)
	var active [2]context.Context
	for i := range active {
		select {
		case active[i] = <-held:
		case <-time.After(2 * time.Second):
			t.Fatal("two preview reads were not admitted")
		}
	}
	params := map[string]any{"id": nextID, "board": board, "maxPixels": 64}
	queued := request("queued", "image.preview", params)
	waitFor(t, queuedStarted, "the queued preview handler")
	assertBlocked()
	queued.Close()
	waitFor(t, queuedDone, "the disconnected queued preview's return")

	first.Close()
	second.Close()
	for _, ctx := range active {
		waitFor(t, ctx.Done(), "the disconnected active preview's cancellation")
	}
	next := request("next", "image.preview", params)
	waitFor(t, nextStarted, "the new preview handler")
	if reply := read(request("board", "board.get", map[string]any{"board": board})); reply["ok"] != true {
		t.Fatalf("board.get while preview reads were held: %v", reply)
	}
	assertBlocked()

	unblock()
	reply := read(next)
	result, _ := reply["result"].(map[string]any)
	if reply["id"] != "next" || reply["ok"] != true || result["kind"] != "preview" || result["width"] != 64.0 {
		t.Fatalf("new preview did not resume after release: %v", reply)
	}
}
