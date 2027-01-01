package measure

import (
	"bytes"
	"context"
	"encoding/binary"
	"errors"
	"image"
	"image/jpeg"
	"image/png"
	"io"
	"math"
	"net/url"
	"path/filepath"
	"regexp"
	"strings"

	"golang.org/x/image/draw"
)

const ImageFileLimit = 4 * 1024 * 1024

var boardImageRemoteURL = regexp.MustCompile(`(?i)^[a-z][a-z0-9+.-]*://`)

type ImageVersion struct {
	Root  string `json:"root"`
	Path  string `json:"path"`
	Stamp string `json:"stamp"`
}

type ImagePreview struct {
	NaturalWidth  int
	NaturalHeight int
	Width         int
	Height        int
	Data          []byte
	Version       ImageVersion
}

// BoardImagePreview reads only through HostFiles.boardImage's live-file policy.
// A nil preview explicitly selects the existing original-file transport.
func BoardImagePreview(ctx context.Context, root, input string, maxPixels int) (*ImagePreview, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	path, err := boardImagePath(ctx, root, input)
	if err != nil {
		return nil, err
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	f, err := openNoFollow(path)
	if err != nil {
		return nil, classifyOpenErr(err)
	}
	defer f.Close()
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	before, err := imageFileState(f)
	if err != nil {
		return nil, &SourceError{Kind: "unreadable"}
	}
	if !before.regular {
		return nil, &SourceError{Kind: "noSuchFile"}
	}
	if before.size > ImageFileLimit {
		return nil, &SourceError{Kind: "too_large"}
	}
	data, err := io.ReadAll(io.LimitReader(previewReader{ctx, f}, ImageFileLimit+1))
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if err != nil {
		return nil, &SourceError{Kind: "unreadable"}
	}
	after, err := imageFileState(f)
	if err != nil || before != after {
		return nil, &SourceError{Kind: "unreadable"}
	}
	if len(data) > ImageFileLimit {
		return nil, &SourceError{Kind: "too_large"}
	}
	preview, err := rasterPreview(ctx, data, maxPixels)
	if preview != nil {
		preview.Version = ImageVersion{Root: cleanAbs(root), Path: path, Stamp: after.stamp()}
	}
	return preview, err
}

type previewReader struct {
	ctx context.Context
	src io.Reader
}

func (r previewReader) Read(p []byte) (int, error) {
	if err := r.ctx.Err(); err != nil {
		return 0, err
	}
	return r.src.Read(p)
}

type imageState struct {
	volume, idLow, idHigh   uint64
	size, modified, changed int64
	regular                 bool
}

func BoardImagePathRefused(root, input string) bool {
	path, err := boardImagePath(context.Background(), root, input)
	if err == nil {
		// Same no-follow open as BoardImagePreview, without reading the file: a dangling
		// link or a loop is ELOOP (refused); a missing file is ENOENT (not refused).
		f, openErr := openNoFollow(path)
		if openErr != nil {
			err = classifyOpenErr(openErr)
		} else {
			f.Close()
		}
	}
	var source *SourceError
	return errors.As(err, &source) && source.Kind == "refused"
}

func boardImagePath(ctx context.Context, root, input string) (string, error) {
	refused := func() (string, error) { return "", &SourceError{Kind: "refused"} }
	if input == "" || strings.ContainsRune(input, 0) || strings.HasPrefix(input, "~") {
		return refused()
	}
	if strings.HasPrefix(strings.ToLower(input), "file:") {
		u, err := url.Parse(input)
		if err != nil || !strings.EqualFold(u.Scheme, "file") || (u.Host != "" && u.Host != "localhost") || u.User != nil {
			return refused()
		}
		input = fileURLPath(u.Path)
		if !filepath.IsAbs(input) {
			return refused()
		}
	} else if boardImageRemoteURL.MatchString(input) {
		return refused()
	}
	if strings.ContainsRune(input, 0) || !validFilePath(input) || !validFilePath(root) {
		return refused()
	}
	root = cleanAbs(root)
	requested := input
	if !filepath.IsAbs(requested) {
		requested = filepath.Join(root, requested)
	}
	requested = StandardPath(requested)
	if requested == root || !pathInside(root, requested) {
		return refused()
	}
	base := RealPath(root)
	if !validFilePath(base) {
		return refused()
	}
	if err := ctx.Err(); err != nil {
		return "", err
	}
	candidate := RealPath(requested)
	if candidate == base || !pathInside(base, candidate) {
		return refused()
	}
	return candidate, nil
}

func rasterPreview(ctx context.Context, data []byte, maxPixels int) (*ImagePreview, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	isPNG := bytes.HasPrefix(data, []byte("\x89PNG\r\n\x1a\n"))
	isJPEG := len(data) >= 2 && data[0] == 0xff && data[1] == 0xd8
	if !isPNG && !isJPEG {
		return nil, nil
	}
	w, h, orientation, ok := bitmapHeader(data)
	bad := func() (*ImagePreview, error) { return nil, &SourceError{Kind: "unreadable"} }
	if !ok || w <= 0 || h <= 0 {
		return bad()
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	var config image.Config
	var err error
	var unsupported jpeg.UnsupportedError
	if isPNG {
		config, err = png.DecodeConfig(bytes.NewReader(data))
	} else {
		config, err = jpeg.DecodeConfig(bytes.NewReader(data))
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if errors.As(err, &unsupported) {
		return nil, nil
	}
	if err != nil || config.Width != w || config.Height != h {
		return bad()
	}
	if int64(w)*int64(h) > 16_000_000 || orientation != 1 || (isPNG && originalPNG(data)) || (isJPEG && profiledJPEG(data)) || max(w, h) <= maxPixels {
		return nil, nil
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	var source image.Image
	if isPNG {
		source, err = png.Decode(bytes.NewReader(data))
	} else {
		source, err = jpeg.Decode(bytes.NewReader(data))
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if errors.As(err, &unsupported) {
		return nil, nil
	}
	if err != nil {
		return bad()
	}
	if _, cmyk := source.(*image.CMYK); cmyk {
		return nil, nil
	}
	width, height := maxPixels, maxPixels
	if w >= h {
		height = max(1, int(math.Round(float64(h)*float64(maxPixels)/float64(w))))
	} else {
		width = max(1, int(math.Round(float64(w)*float64(maxPixels)/float64(h))))
	}
	out := image.NewNRGBA(image.Rect(0, 0, width, height))
	draw.CatmullRom.Scale(out, out.Bounds(), source, source.Bounds(), draw.Src, nil)
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	var encoded bytes.Buffer
	if err := png.Encode(&encoded, out); err != nil {
		return bad()
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if encoded.Len() >= len(data) {
		return nil, nil
	}
	return &ImagePreview{NaturalWidth: w, NaturalHeight: h, Width: width, Height: height, Data: encoded.Bytes()}, nil
}

func profiledJPEG(data []byte) bool {
	for at := 2; at+1 < len(data); {
		if data[at] != 0xff {
			return false
		}
		for at < len(data) && data[at] == 0xff {
			at++
		}
		if at >= len(data) {
			return false
		}
		marker := data[at]
		at++
		if marker == 0xda || marker == 0xd9 {
			return false
		}
		if marker == 1 || marker == 0xd8 || (marker >= 0xd0 && marker <= 0xd7) {
			continue
		}
		if at+2 > len(data) {
			return false
		}
		length := int(binary.BigEndian.Uint16(data[at : at+2]))
		if length < 2 || length > len(data)-at {
			return false
		}
		if marker == 0xe2 && bytes.HasPrefix(data[at+2:at+length], []byte("ICC_PROFILE\x00")) {
			return true
		}
		at += length
	}
	return false
}

func originalPNG(data []byte) bool {
	for at := 8; at+12 <= len(data); {
		length := int(binary.BigEndian.Uint32(data[at : at+4]))
		if length > len(data)-at-12 {
			return false
		}
		switch string(data[at+4 : at+8]) {
		case "acTL", "iCCP", "gAMA", "cHRM", "sRGB", "cICP", "eXIf":
			return true
		case "IDAT", "IEND":
			return false
		}
		at += length + 12
	}
	return false
}
