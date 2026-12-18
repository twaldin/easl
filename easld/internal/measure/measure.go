// Package measure ports ObjectMeasure.swift (`object.measure`, `size: "fit"`) for what needs no
// AppKit text layout: code tiles (CodeMetrics), images (pixel size from the file header),
// diagrams (DiagramLayout); and the source reading code tiles and note fences share with it
// (NoteFence, NoteAnchor, NoteSource, RefSource/GitRefs, GitWorktree, GitRunner).
package measure

import (
	"errors"
	"math"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/question"
)

// Failure is ObjectMeasure.Failure: Code is the API error code (unsupported, unavailable,
// not_found, invalid_params), Message Swift's text.
type Failure struct{ Code, Message string }

func (f *Failure) Error() string { return f.Message }

// NotPorted is the failure for what easld could measure but doesn't yet.
type NotPorted struct{ What string }

func (e *NotPorted) Error() string { return e.What + " is not ported to easld" }

// Size is ObjectMeasure.size: the full object frame that shows type's content with props
// without scrolling. width (nil: default) wraps code (its maximum width), notes and text, and
// scales images; a zoomed tile lays out at width / zoom and measures zoom times that under a 1×
// title bar. Text AppKit lays out (notes, text shapes and labelled rects/ellipses, a code tile's
// caption) is measured by texts; approximate says the glyph table measured it. Errors are
// *Failure, *NeedsApp for image formats ImageIO alone reads, or *NotPorted (changes tiles).
func Size(typ model.ObjectType, props map[string]any, width *float64, root string, texts Texts) (w, h float64, approximate bool, err error) {
	return SizeWithCodeSource(typ, props, width, root, texts, nil)
}

func SizeWithCodeSource(typ model.ObjectType, props map[string]any, width *float64, root string, texts Texts, source *CodeSnapshot) (w, h float64, approximate bool, err error) {
	zoom := 1.0
	if ZoomApplies(typ) {
		zoom = ZoomOf(props)
	}
	var natural *float64
	if width != nil {
		natural = new(*width / zoom)
	}
	switch typ {
	case model.Code:
		excerpt, err := source.excerpt(props, root)
		if err != nil {
			return 0, 0, false, err
		}
		caption, _ := props["caption"].(string)
		_, follow := props["followOf"].(string)
		maxWidth := DefaultFitWidth
		if natural != nil {
			maxWidth = *natural
		}
		w, h = CodeRowsSize(excerpt.Lines, excerpt.FileLineCount, caption != "", follow, maxWidth)
		// The caption widens the tile up to the same maximum (a longer one truncates).
		if caption != "" && w < Widest(maxWidth) {
			size := texts.MeasureText([]TextItem{{Kind: "caption", Text: caption}})[0]
			w = min(max(w, size.W), Widest(maxWidth))
			approximate = size.Approximate
		}
	case model.Note:
		markdown, _ := props["markdown"].(string)
		size := texts.MeasureText([]TextItem{{Kind: "note", Text: markdown, Width: natural, Root: root}})[0]
		w, h, approximate = size.W, size.H, size.Approximate
	case model.Shape:
		kind, _ := props["kind"].(string)
		switch kind {
		case "rect", "ellipse", "text":
			w, h, approximate = shapeSize(kind, props, width, texts)
			return w, h, approximate, nil
		case "ink":
			return 0, 0, false, &Failure{"unsupported", "ink has no intrinsic size"}
		}
		return 0, 0, false, &Failure{"invalid_params", "shape props need a kind"}
	case model.HTML:
		return 0, 0, false, &Failure{"unavailable", "an html page is measured by the app"}
	case model.Changes:
		return 0, 0, false, &NotPorted{What: "measuring a changes tile (ChangeSet.load + ChangesMetrics)"}
	case model.Video:
		if problem := VideoProblem(props); problem != "" {
			return 0, 0, false, &Failure{"invalid_params", problem}
		}
		pw, ph, err := VideoNaturalSize(props["path"].(string), root)
		if err != nil {
			return 0, 0, false, err
		}
		maxWidth := ImageDefaultMaxWidth
		if natural != nil {
			maxWidth = *natural
		}
		w, h = FittedImage(pw, ph, maxWidth)
		h += TitleHeight
	case model.Image:
		path, _ := props["path"].(string)
		if path == "" {
			return 0, 0, false, &Failure{"invalid_params", "an image needs props.path"}
		}
		file := ImageFile(path, root)
		pw, ph, ok, err := ImageNaturalSize(file)
		if err != nil {
			return 0, 0, false, err
		}
		if !ok {
			return 0, 0, false, &Failure{"not_found", "no readable image at " + file}
		}
		maxWidth := ImageDefaultMaxWidth
		if natural != nil {
			maxWidth = *natural
		}
		fw, fh := FittedImage(pw, ph, maxWidth)
		caption := 0.0
		if c, ok := props["caption"].(string); ok && c != "" {
			caption = ImageCaptionHeight
		}
		w, h = fw, TitleHeight+fh+caption
	case model.Diagram:
		graph, ok := DecodeDiagramGraph(model.DiagramGraphValue(props))
		if !ok {
			return 0, 0, false, &Failure{"unavailable", "the diagram isn't computed yet: object.reload it (it waits for the language server), then measure or fit"}
		}
		bw, bh := graph.BodySize()
		w, h = bw, TitleHeight+bh
	case model.Question:
		// Counted from the props (question.Size), not measured: `width` wide, if given.
		w, h = question.Size(props)
		if natural != nil {
			w = *natural
		}
	default:
		return 0, 0, false, &Failure{"unsupported", string(typ) + " objects have no intrinsic size"}
	}
	w, h = Zoomed(w, h, zoom)
	return w, h, approximate, nil
}

// CodeExcerpt is ObjectMeasure.codeExcerpt: the lines a code tile shows fitted: its range,
// else its symbol's declaration, else the whole file, at its pinned commit or its ref.
func CodeExcerpt(props map[string]any, root string) (Excerpt, error) {
	return (*CodeSnapshot)(nil).excerpt(props, root)
}

func (s *CodeSnapshot) excerpt(props map[string]any, root string) (Excerpt, error) {
	path, ok := props["path"].(string)
	if !ok {
		return Excerpt{}, &Failure{"invalid_params", "code props need a path"}
	}
	fence := Fence{Path: &path}
	if commit, ok := props["pinnedCommit"].(string); ok {
		fence.Commit = &commit
	}
	if r, ok := props["range"].(map[string]any); ok {
		k, _ := DecodeKeyed(r, nil)
		if start, end, err := DecodeLineRangeIn(k); err == nil {
			fence.Lines = &model.LineRange{Start: start, End: end}
		}
	}
	if fence.Lines == nil {
		if symbol, ok := props["symbol"].(string); ok {
			fence.Symbol = &symbol
		}
	}
	var excerpt Excerpt
	if props["range"] != nil {
		text, err := s.RangeText(props, root)
		if err != nil {
			excerpt = excerptFailure(path, fence.Commit, nil, err)
		} else {
			excerpt = interpretExcerpt(fence, path, text, nil, nil)
		}
	} else {
		if fence.Commit == nil || *fence.Commit == "" {
			if ref := RefOf(props); ref != "" {
				refSha, _ := props["refSha"].(string)
				source, err := ResolveRef(ref, refSha, root)
				if err != nil {
					return Excerpt{}, &Failure{"not_found", DescribeRefFailure(err, ref)}
				}
				fence = source.Fence(fence)
				root = source.Root
			}
		}
		excerpt = ExcerptFor(fence, root, nil, nil)
	}
	if excerpt.Range == nil {
		if excerpt.Status.Kind == "stale" {
			if excerpt.Missing {
				return Excerpt{}, &Failure{"not_found", excerpt.Status.Reason}
			}
			return Excerpt{}, &Failure{"unavailable", excerpt.Status.Reason}
		}
		return Excerpt{}, &Failure{"unavailable", "cannot resolve " + path}
	}
	return excerpt, nil
}

// Widest is ObjectMeasure.widest: maxWidth in whole points, at least MinWidth.
func Widest(maxWidth float64) float64 {
	return max(MinWidth, math.Floor(maxWidth+0.001))
}

// CodeRowsSize is ObjectMeasure.codeRows: the frame the rows need, as wide as the longest line
// or maxWidth (at least MinWidth) with longer lines wrapped, as tall as the rows that makes.
func CodeRowsSize(lines []string, fileLineCount int, caption, follow bool, maxWidth float64) (w, h float64) {
	longest := 0
	units := make([][]uint16, len(lines))
	for i, line := range lines {
		units[i] = UTF16(line)
		longest = max(longest, ColumnsOfUnits(units[i]))
	}
	header := ChromeHeight(caption, follow) - TitleHeight
	gutter := GutterWidth(fileLineCount)
	natural, _ := Content(len(lines), longest, gutter, header)
	width := min(natural, Widest(maxWidth))
	columns := TextColumns(width, fileLineCount)
	rows := len(lines)
	if longest > columns {
		rows = 0
		for _, u := range units {
			breaks, _ := Wrap(u, columns)
			rows += 1 + len(breaks)
		}
	}
	_, height := Content(rows, 0, gutter, header)
	return width, height + TitleHeight
}

// Reanchor is the code tile's anchor write-back (CodeTile.reanchor → Board.reanchor) done
// server-side: the range resolved against a policy-authorized source, and its first line;
// changed false when the tile doesn't anchor, the source is refused, empty or gone, the range
// is stale, or nothing moved.
func Reanchor(props map[string]any, root string) (rng model.LineRange, anchor *string, changed bool) {
	return (*CodeSnapshot)(nil).Reanchor(props, root)
}

func (s *CodeSnapshot) Reanchor(props map[string]any, root string) (rng model.LineRange, anchor *string, changed bool) {
	fence, ok := CodeAnchorFence(props)
	if !ok {
		return model.LineRange{}, nil, false
	}
	text, err := s.RangeText(props, root)
	if err != nil || text == "" {
		return model.LineRange{}, nil, false
	}
	source := NoteLines(text)
	resolution := ResolveAnchor(fence, source, nil, nil)
	if resolution.Range == nil {
		return model.LineRange{}, nil, false
	}
	rng = *resolution.Range
	if first := TrimWS(source[rng.Start-1]); first != "" {
		anchor = &first
	}
	written := *fence.Lines
	same := (anchor == nil) == (fence.Anchor == nil) && (anchor == nil || *anchor == *fence.Anchor)
	return rng, anchor, rng != written || !same
}

// IsNeedsApp reports whether err is a *NeedsApp.
func IsNeedsApp(err error) bool {
	var n *NeedsApp
	return errors.As(err, &n)
}
