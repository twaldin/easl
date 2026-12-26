package board

import (
	"net/url"
	"os"
	"path/filepath"
	"slices"
	"strings"

	"github.com/twaldin/easl/easld/internal/measure"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/store"
	"github.com/twaldin/easl/easld/internal/weblink"
)

// OpenLink is Board.openLink: a web link the user or an agent followed, shown in a browser tile
// beside source. The tile already showing the same address (weblink.Address, compared with each
// browser tile's props.url; a tile in another browser profile, props.profile against the
// `profile` in props, is another page) is returned as it is (existing) and nothing is created;
// otherwise a browser tile with that url and props is placed beside source (Place) and credited
// to caller. url is http(s), spelled as weblink.Parse spells it.
func (b *Board) OpenLink(url, source, caller string, props map[string]any) (o model.Object, existing bool) {
	address, web := weblink.Address(url)
	profile, hasProfile := props["profile"].(string)
	if o, ok := b.nearest(source, func(o model.Object) bool {
		if !web || o.Type != model.Browser {
			return false
		}
		if p, ok := o.Props["profile"].(string); ok != hasProfile || p != profile {
			return false
		}
		shown, _ := o.Props["url"].(string)
		a, ok := weblink.Address(shown)
		return ok && a == address
	}); ok {
		return o, true
	}
	return b.openBeside(model.Browser, props, "url", url, source, caller), false
}

// OpensAs is what a file opens in (Board.openReference): a video or an image that image and video
// tiles are served (measure.BoardAssets) in one of those, a page (Board.referencePage) in a browser
// tile, and anything else, or with lines, as code. A page runs scripts with the browser profile,
// the network and its folder: so only one that is, once its symlinks are resolved, inside the board
// root or a temp directory (a home-rooted board: a temp directory) and no dependency's.
func (b *Board) OpensAs(path string, lines *model.LineRange) model.ObjectType {
	if lines != nil {
		return model.Code
	}
	ext := strings.ToLower(filepath.Ext(path))
	switch ext {
	case ".mp4", ".m4v", ".mov", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".bmp", ".tif", ".tiff", ".heic", ".heif":
		if _, ok := measure.BoardAssets(b.root)(path); !ok {
			return model.Code
		}
		if ext == ".mp4" || ext == ".m4v" || ext == ".mov" {
			return model.Video
		}
		return model.Image
	case ".html", ".htm", ".pdf":
		file, real := store.Standardized(path), RealPath(path)
		dirs := TempDirectories()
		home, _ := os.UserHomeDir()
		if root := RealPath(b.root); root != RealPath(home) {
			dirs = append(dirs, root)
		}
		inside := slices.ContainsFunc(dirs, func(dir string) bool { return strings.HasPrefix(real, strings.TrimSuffix(RealPath(dir), "/")+"/") })
		dependency := slices.Contains(strings.Split(file+"/"+real, "/"), "node_modules")
		// A name that says PDF never runs a page.
		if inside && !dependency && (ext != ".pdf" || strings.EqualFold(filepath.Ext(real), ".pdf")) {
			return model.Browser
		}
	}
	return model.Code
}

// OpenFile is Board.openReference: the file at path (absolute) in the kind of tile that OpensAs
// says, beside source and credited to caller. A tile already showing it is returned as it is
// (existing), for a page at any anchor or query, and for props' drawingMachine alone: another
// machine's page is another file. easld keeps no preview tile that the next code file would re-aim.
func (b *Board) OpenFile(kind model.ObjectType, path string, lines *model.LineRange, source, caller string, props map[string]any) (o model.Object, existing bool) {
	switch kind {
	case model.Browser:
		file := RealPath(path)
		if o, ok := b.nearest(source, func(o model.Object) bool {
			if _, ok := o.Props["profile"].(string); ok || o.Type != model.Browser {
				return false
			}
			shown, _ := o.Props["url"].(string)
			at, err := url.Parse(shown)
			return err == nil && at.Scheme == "file" && RealPath(at.Path) == file && drawerID(o.Props) == drawerID(props)
		}); ok {
			return o, true
		}
		return b.openBeside(kind, props, "url", (&url.URL{Scheme: "file", Path: file}).String(), source, caller), false
	case model.Image, model.Video:
		assets := measure.BoardAssets(b.root)
		file, _ := assets(path)
		if o, ok := b.nearest(source, func(o model.Object) bool {
			if o.Type != kind {
				return false
			}
			shown, _ := o.Props["path"].(string)
			at, ok := assets(shown)
			return ok && at == file
		}); ok {
			return o, true
		}
		return b.openBeside(kind, nil, "path", b.RelativePath(path), source, caller), false
	}
	stored := b.RelativePath(path)
	if o, ok := b.nearest(source, func(o model.Object) bool {
		for _, other := range []string{"followOf", "ref", "pinnedCommit"} {
			if s, _ := o.Props[other].(string); s != "" {
				return false
			}
		}
		shown, _ := o.Props["path"].(string)
		if o.Type != model.Code || shown == "" || b.RelativePath(shown) != stored {
			return false
		}
		at, ok := model.LineRangeFromJSON(o.Props["range"])
		return ok == (lines != nil) && (!ok || at == *lines)
	}); ok {
		return o, true
	}
	code := map[string]any{"path": stored}
	if lines != nil {
		code["range"] = lines.JSON()
	}
	w, h := b.NewCodeSize(code)
	frame := b.Place(w, h, source, &Size{w, FollowMinimumSize.H}, false)
	o, _ = b.Create(model.Code, code, &frame, "", caller)
	return o, false
}

func drawerID(props map[string]any) string {
	machine, _ := props["drawingMachine"].(map[string]any)
	id, _ := machine["id"].(string)
	return id
}

// nearest is the object that shows says shows something, of several (the user made a second on
// purpose) the one nearest source.
func (b *Board) nearest(source string, shows func(model.Object) bool) (nearest model.Object, found bool) {
	here, hasSource := b.objects[source]
	var least float64
	for _, o := range b.objects {
		if !shows(o) {
			continue
		}
		d := 0.0
		if hasSource {
			d = centerDistance(o.Frame, here.Frame)
		}
		if !found || d < least || d == least && o.ID < nearest.ID {
			found, nearest, least = true, o, d
		}
	}
	return nearest, found
}

// openBeside creates a tile of kind with props and prop key, beside source.
func (b *Board) openBeside(kind model.ObjectType, props map[string]any, key string, value any, source, caller string) model.Object {
	all := make(map[string]any, len(props)+1)
	for k, v := range props {
		all[k] = v
	}
	all[key] = value
	w, h := DefaultSize(kind)
	frame := b.Place(w, h, source, nil, false)
	// Only a group's create is refused, never a tile's.
	o, _ := b.Create(kind, all, &frame, "", caller)
	return o
}

// centerDistance is Frame.centerDistance: how far a's center is from b's.
func centerDistance(a, b model.Frame) float64 {
	return route.Hypot(a.X+a.W/2-(b.X+b.W/2), a.Y+a.H/2-(b.Y+b.H/2))
}
