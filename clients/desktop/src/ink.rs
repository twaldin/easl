//! Ink strokes, drawn as images: a board's strokes in layers, and each layer in square tiles of
//! the display's pixels. A tile is drawn over the first frames that show it at a zoom and a
//! display scale, with all the ink of its layer that reaches it, and freed in the frame that
//! stops showing it. A frame draws only so much ink, a line of a stroke at a time, and leaves the
//! rest of a tile to the frames after. So a pan moves images that cover the screen at most once a
//! layer, no frame draws more than a bounded amount of ink however much of it one tile holds, and
//! the ink held is about what the screen shows. A stroke that a card drawn after it hides whole is
//! drawn in no layer. Each view collects the strokes that reach its whole tiles, in order.
//! Layers entirely off the view need no stroke scan, and layers that reach none of its tiles
//! allocate no buckets.

use crate::palette::{drawing_color, resolve};
use crate::viewer::{Opaque, arrow_reach, chip_bounds, opaque};
use easl_desktop::{BoardObject, Camera, Frame, Kind, ShapeKind, Stroke};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// The side of a tile, in display pixels. Each tile is an image this size, far inside the least
/// texture size a GPU gives GPUI's atlas, so that no ink is ever too large for it.
pub(crate) const TILE: usize = 128;
/// The pixel work before a frame pauses: tile initialization, line and dot rasterization,
/// point simplification, and compositing a run of color. A frame finishes the operation that
/// crosses the limit, then leaves the rest of the tile for the next frame.
const FRAME_WORK: usize = 1 << 19;
/// The most objects a layer checks a stroke against: past them, any stroke inside the box round
/// them all starts a layer.
const COVERING: usize = 256;
/// The most cards drawn after a stroke that it is checked against for one that hides it, nearest
/// first: a stroke that only cards past them would hide is drawn all the same.
const HIDING: usize = 64;

/// What an ink stroke draws.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum InkMark {
    /// A dot at this one of its points.
    Dot([f32; 2]),
    /// A line through those of its points that `Stroke::drawn` picks, which a tile picks only
    /// once it draws them.
    Line,
}

/// What `stroke` draws at `zoom`: a dot where it is one, see `Stroke::dot`, even in a frame too
/// small for anything else; else its line, but nothing in a `tiny` frame, which shows its bounds
/// instead.
pub(crate) fn ink_mark(stroke: &Stroke, zoom: f64, tiny: bool) -> Option<InkMark> {
    match stroke.dot(zoom) {
        Some(point) => Some(InkMark::Dot(point)),
        None => (!tiny).then_some(InkMark::Line),
    }
}

/// Whether a stroke in `frame` on screen is too small for a line: see `ink_mark`.
pub(crate) fn tiny(frame: Frame) -> bool {
    frame.w < 3. && frame.h < 3.
}

/// Strokes drawn together, among the board's objects where the first of them is.
#[derive(Debug, PartialEq)]
struct Layer {
    /// Where the layer paints: the index of its first stroke in the board's objects.
    at: usize,
    /// The indices of its strokes.
    strokes: Vec<usize>,
}

/// The board's ink strokes, in layers at `zoom`: a stroke goes on the layer of the strokes before
/// it unless something the board draws since that layer began reaches it on screen, which it must
/// show over, and else starts a layer of its own. So each stroke paints over all that it reaches
/// and the board draws before it, and under all that it reaches and the board draws after it, and
/// strokes nothing else reaches share one layer. See `COVERING`. A stroke that a card after it
/// hides whole is on none: see `hidden`.
fn layers(objects: &[BoardObject], zoom: f64) -> Vec<Layer> {
    let hidden = hidden(objects, zoom);
    let mut layers: Vec<Layer> = Vec::new();
    // What the board draws since the last layer began, and the box round all of it.
    let (mut covering, mut around): (Vec<Frame>, Option<Frame>) = (Vec::new(), None);
    for (index, object) in objects.iter().enumerate() {
        let Some(frame) = object.drawable_frame() else {
            continue;
        };
        let Some(ink) = ink_box(object, frame, zoom) else {
            if !layers.is_empty() {
                let painted = painted(object, frame, zoom);
                around = Some(around.map_or(painted, |around| union(around, painted)));
                covering.push(painted);
            }
            continue;
        };
        if hidden[index] {
            continue;
        }
        let covered = around.is_some_and(|around| around.intersects(ink))
            && (covering.len() > COVERING || covering.iter().any(|over| over.intersects(ink)));
        match layers.last_mut() {
            Some(layer) if !covered => layer.strokes.push(index),
            _ => {
                layers.push(Layer {
                    at: index,
                    strokes: vec![index],
                });
                covering.clear();
                around = None;
            }
        }
    }
    layers
}

/// How wide the line of a pen is on screen at `zoom`.
pub(crate) fn pen_width(zoom: f64) -> f32 {
    (4. * zoom).max(1.5) as f32
}

/// How far past its points a stroke paints on screen: half its line, and that one's anti-aliased edge.
fn ink_reach(zoom: f64) -> f64 {
    f64::from(pen_width(zoom)) / 2. + 0.5
}

/// Where `object`, in `frame` on the board, paints at `zoom` if it is an ink stroke: round its
/// points as far as its line reaches.
fn ink_box(object: &BoardObject, frame: Frame, zoom: f64) -> Option<Frame> {
    let shape = object
        .shape()
        .filter(|shape| shape.kind == ShapeKind::Ink)?;
    let reach = ink_reach(zoom) / zoom;
    let [low, high] = shape.ink.bounds();
    Some(Frame {
        x: frame.x + f64::from(low[0]) - reach,
        y: frame.y + f64::from(low[1]) - reach,
        w: f64::from(high[0] - low[0]) + reach * 2.,
        h: f64::from(high[1] - low[1]) + reach * 2.,
    })
}

/// Which of `objects` are ink strokes that a card drawn after them hides at `zoom`: one of the
/// `HIDING` cards drawn nearest after a stroke paints over all that it paints, see `opaque`. One
/// that a card hides only in part, or that only shapes and arrows cover, shows.
fn hidden(objects: &[BoardObject], zoom: f64) -> Vec<bool> {
    let mut hidden = vec![false; objects.len()];
    let mut cards: VecDeque<Opaque> = VecDeque::with_capacity(HIDING);
    for (index, object) in objects.iter().enumerate().rev() {
        let Some(frame) = object.drawable_frame() else {
            continue;
        };
        if let Some(ink) = ink_box(object, frame, zoom) {
            hidden[index] = cards.iter().any(|card| card.covers(ink));
        } else if let Some(card) = opaque(object, frame, zoom) {
            cards.truncate(HIDING - 1);
            cards.push_front(card);
        }
    }
    hidden
}

/// Where `object`, in `frame` on the board, paints at `zoom`: an arrow reaches past its frame by
/// its head and its caption's chip.
fn painted(object: &BoardObject, frame: Frame, zoom: f64) -> Frame {
    if object.kind != Kind::Arrow {
        return frame;
    }
    let reach = arrow_reach(zoom) / zoom;
    let line = Frame {
        x: frame.x - reach,
        y: frame.y - reach,
        w: frame.w + reach * 2.,
        h: frame.h + reach * 2.,
    };
    chip_bounds(object, zoom).map_or(line, |chip| union(line, chip))
}

fn union(a: Frame, b: Frame) -> Frame {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Frame {
        x,
        y,
        w: (a.x + a.w).max(b.x + b.w) - x,
        h: (a.y + a.h).max(b.y + b.h) - y,
    }
}

#[derive(Clone, Copy)]
struct ColorRun {
    first: usize,
    color: u32,
}

/// A stroke as a zoom and a display scale draw it: its index among the board's objects, its mark
/// and layer-wide color run, its frame's top left corner in the board's display pixels, and its
/// tile bounds, from its first column and row to before its last.
struct Placed {
    index: usize,
    points: Arc<[[f32; 2]]>,
    mark: InkMark,
    run: ColorRun,
    origin: [f64; 2],
    tiles: [i64; 4],
}

impl Placed {
    /// Whether it draws what `other` does, of another scene at the same zoom and display scale.
    fn draws_as(&self, other: &Self) -> bool {
        self.mark == other.mark
            && self.origin == other.origin
            && self.run.color == other.run.color
            && (Arc::ptr_eq(&self.points, &other.points) || self.points == other.points)
    }
}

/// The mark of `objects[index]`, if it shows one at `zoom` on a display of `scale`, `ratio`
/// display pixels to a point of the board.
fn place(
    objects: &[BoardObject],
    index: usize,
    zoom: f64,
    scale: f64,
    ratio: f64,
    previous: Option<&Placed>,
) -> Option<Placed> {
    let object = &objects[index];
    let frame = object.drawable_frame()?;
    let shape = object.shape()?;
    let stroke = &shape.ink;
    let screen = Frame {
        w: frame.w * zoom,
        h: frame.h * zoom,
        ..frame
    };
    let mark = ink_mark(stroke, zoom, tiny(screen))?;
    let origin = [frame.x * ratio, frame.y * ratio];
    let [low, high] = match mark {
        InkMark::Dot(point) => [point; 2],
        InkMark::Line => stroke.bounds(),
    };
    let reach = ink_reach(zoom) * scale;
    let bounds = [
        origin[0] + f64::from(low[0]) * ratio - reach,
        origin[1] + f64::from(low[1]) * ratio - reach,
        origin[0] + f64::from(high[0]) * ratio + reach,
        origin[1] + f64::from(high[1]) * ratio + reach,
    ];
    let tile = TILE as f64;
    let color = resolve(drawing_color(shape.color));
    let run = match previous {
        Some(stroke) if stroke.run.color == color => stroke.run,
        _ => ColorRun { first: index, color },
    };
    Some(Placed {
        index,
        points: stroke.points().clone(),
        mark,
        run,
        origin,
        tiles: [
            (bounds[0] / tile).floor(),
            (bounds[1] / tile).floor(),
            (bounds[2] / tile).ceil(),
            (bounds[3] / tile).ceil(),
        ]
        .map(|edge| edge as i64),
    })
}

/// A layer as a zoom and a display scale place it: where it paints among the board's objects,
/// its strokes that show a mark there, in their order, the tiles round all that they reach, and
/// for the tiles of the last view, the ordered strokes that reach each tile.
struct Placing {
    at: usize,
    strokes: Vec<Placed>,
    around: [i64; 4],
    view: Option<[i64; 4]>,
    visible: Vec<TileStrokes>,
}

struct TileStrokes {
    key: [i64; 2],
    indices: Vec<usize>,
}

impl TileStrokes {
    /// Whether the tile's image is the one `other` has in another scene at the same zoom and
    /// display scale: the same strokes in the same order, which change color runs at the same ones.
    fn draws_as(&self, strokes: &[Placed], other: &Self, others: &[Placed]) -> bool {
        let runs = |strokes: &[Placed], [a, b]: [usize; 2]| strokes[a].run.first == strokes[b].run.first;
        self.indices.len() == other.indices.len()
            && self.indices.iter().zip(&other.indices).all(|(&a, &b)| strokes[a].draws_as(&others[b]))
            && self.indices.array_windows().zip(other.indices.array_windows())
                .all(|(&a, &b)| runs(strokes, a) == runs(others, b))
    }
}

impl Placing {
    /// Finds the tiles of `view` that its strokes reach, unless it has for that view.
    fn look(&mut self, view: [i64; 4]) {
        if self.view != Some(view) {
            self.visible = if meet(self.around, view).is_some() {
                reached(&self.strokes, view)
            } else {
                Vec::new()
            };
            self.view = Some(view);
        }
    }
}

/// The tiles round those of `a` and of `b`, each from its first column and row to before its
/// last.
fn join(a: [i64; 4], b: [i64; 4]) -> [i64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// The tiles both of `a` and of `b`, if there are any.
fn meet(a: [i64; 4], b: [i64; 4]) -> Option<[i64; 4]> {
    let [left, top, right, bottom] = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    (left < right && top < bottom).then_some([left, top, right, bottom])
}

#[cfg(test)]
thread_local! {
    static BUCKETED_VIEWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BOUNDS_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CANDIDATE_VISITS: std::cell::RefCell<HashMap<[i64; 2], usize>> = Default::default();
    static TILE_MATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The strokes that reach each whole tile of `view`, in stroke order and tile row order.
fn reached(strokes: &[Placed], view: [i64; 4]) -> Vec<TileStrokes> {
    let mut tiles = HashMap::<_, Vec<_>>::new();
    for (index, placed) in strokes.iter().enumerate() {
        #[cfg(test)]
        BOUNDS_CHECKS.set(BOUNDS_CHECKS.get() + 1);
        if let Some([left, top, right, bottom]) = meet(placed.tiles, view) {
            for row in top..bottom {
                for column in left..right {
                    tiles.entry([row, column]).or_default().push(index);
                }
            }
        }
    }
    #[cfg(test)]
    if !tiles.is_empty() {
        BUCKETED_VIEWS.set(BUCKETED_VIEWS.get() + 1);
    }
    let mut visible: Vec<_> = tiles
        .into_iter()
        .map(|(key, indices)| TileStrokes { key, indices })
        .collect();
    visible.sort_unstable_by_key(|tile| tile.key);
    visible
}

type VisibleLayer<I> = (usize, Vec<(I, [i64; 2])>);

/// What a frame shows of the board's ink.
pub(crate) struct Shown<I> {
    /// Each layer that shows ink: where among the board's objects it paints, and each of its
    /// tiles that shows ink, with its top left corner in display pixels from the board's on
    /// screen.
    pub layers: Vec<VisibleLayer<I>>,
    /// Whether ink that shows was left to the frames after, past `FRAME_WORK`.
    pub pending: bool,
}

/// A tile of a layer: drawn, as its image, none where no ink reaches it, or still being drawn.
enum Tile<I> {
    Drawn(Option<I>),
    Drawing(Progress),
}

/// A tile being drawn: the coverage of its pixels so far, `TILE` × `TILE`, and the next line or
/// dot it draws, by its position in the tile's stroke list and the line of it.
/// The list for a retained tile is unchanged by a pan: it covers the whole tile.
struct Progress {
    alpha: Vec<u8>,
    run: ColorRun,
    mixed: Option<Mixed>,
    stroke: usize,
    segment: usize,
}

impl Progress {
    fn new(run: ColorRun) -> Self {
        Self {
            alpha: vec![0; TILE * TILE],
            run,
            mixed: None,
            stroke: 0,
            segment: 0,
        }
    }

    fn select_run(&mut self, run: ColorRun, work: &mut usize) {
        if let Some(mixed) = &mut self.mixed {
            *work += mixed.flush(&mut self.alpha, self.run.color);
        } else {
            let image = pixels(&self.alpha, self.run.color).unwrap_or_else(|| vec![0; TILE * TILE * 4]);
            self.alpha.fill(0);
            *work += 3 * TILE * TILE;
            self.mixed = Some(Mixed { image, touched: Vec::new() });
        }
        self.run = run;
    }

    fn paint(&mut self, a: [f32; 2], b: [f32; 2], half: f32) -> usize {
        let alpha = &mut self.alpha;
        if let Some(mixed) = &mut self.mixed {
            rasterize(a, b, half, |index, covered| {
                let pixel = &mut alpha[index];
                if *pixel == 0 && covered != 0 {
                    mixed.touched.push(index);
                }
                *pixel = (*pixel).max(covered);
            })
        } else {
            cover(alpha, a, b, half)
        }
    }

    fn image(&mut self) -> Option<Vec<u8>> {
        match self.mixed.take() {
            Some(mixed) => mixed.image.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0).then_some(mixed.image),
            None => pixels(&self.alpha, self.run.color),
        }
    }
}

/// Consecutive strokes of one color in the layer share a coverage mask. A change of run
/// composites it even where the intervening strokes do not reach this tile.
struct Mixed {
    image: Vec<u8>,
    touched: Vec<usize>,
}

impl Mixed {
    fn flush(&mut self, alpha: &mut [u8], color: u32) -> usize {
        let [_, r, g, b] = color.to_be_bytes();
        let source = [b, g, r];
        let count = self.touched.len();
        let pixels = self.image.as_chunks_mut::<4>().0;
        for index in self.touched.drain(..) {
            let covered = std::mem::take(&mut alpha[index]);
            let dest = &mut pixels[index];
            if covered == 255 || dest[3] == 0 {
                *dest = [b, g, r, covered];
            } else {
                let incoming = u32::from(covered) * 255;
                let behind = u32::from(dest[3]) * (255 - u32::from(covered));
                let sum = incoming + behind;
                for (channel, src) in dest[..3].iter_mut().zip(source) {
                    *channel =
                        ((u32::from(src) * incoming + u32::from(*channel) * behind + sum / 2) / sum)
                            as u8;
                }
                dest[3] = ((sum + 127) / 255) as u8;
            }
        }
        count
    }
}

pub(crate) struct InkScene<'a> {
    pub objects: &'a [BoardObject],
    pub generation: u64,
}

/// The tiles a board's ink is drawn in, of images of type `I`.
pub(crate) struct InkTiles<I> {
    /// The scene, by its generation, that the layers are for.
    scene: Option<u64>,
    /// The zoom the layers and tiles are for.
    zoom: u64,
    /// The display scale the tiles are for.
    scale: u32,
    layers: Vec<Placing>,
    excluded: Vec<String>,
    /// Each tile, by its layer's first stroke and its column and row in the board's display
    /// pixels, and the last frame that showed it.
    tiles: HashMap<(usize, i64, i64), (Tile<I>, u64)>,
    frame: u64,
}

impl<I> Default for InkTiles<I> {
    fn default() -> Self {
        Self {
            scene: None,
            zoom: 0,
            scale: 0,
            excluded: Vec::new(),
            layers: Vec::new(),
            tiles: HashMap::new(),
            frame: 0,
        }
    }
}

impl<I: Clone> InkTiles<I> {
    pub(crate) fn exclude<'a>(&mut self, ids: impl Iterator<Item = &'a str> + Clone) {
        if !self.excluded.iter().map(String::as_str).eq(ids.clone()) {
            self.excluded.clear();
            self.excluded.extend(ids.map(str::to_owned));
            self.scene = None;
        }
    }

    /// The ink of `objects`, the scene of `generation`, that shows in `viewport` through `camera`
    /// on a display of `scale`. Tiles are drawn up to `FRAME_WORK`, and each one drawn whole
    /// becomes an image through `make`; every tile this frame does not show goes, its image to
    /// `free`, as do all of them when the zoom or the scale changes, and those a new scene draws
    /// other ink in. The layers and their strokes' places are found once for a scene, a zoom and a
    /// scale, and the tiles each layer's strokes reach once for each view of them: at once for a
    /// layer whose strokes all lie in a box of tiles off the view, and by a look at each of its
    /// strokes, with no buckets allocated if none reach the view's tiles. A frame that shows what
    /// the one before it did does little more than show its images, and an offscreen layer needs
    /// only its view check.
    pub(crate) fn show(
        &mut self,
        InkScene { objects, generation }: InkScene<'_>,
        camera: Camera,
        viewport: Frame,
        scale: f32,
        mut make: impl FnMut(Vec<u8>) -> I,
        mut free: impl FnMut(I),
    ) -> Shown<I> {
        let zoom = camera.zoom();
        let (scale_bits, scale, tile) = (scale.to_bits(), f64::from(scale), TILE as f64);
        let ratio = zoom * scale;
        // Where the board's display pixels start on screen: on a whole pixel, so that each pixel
        // of a tile is one of the display's.
        let offset = camera.offset.map(|at| (at * scale).round());
        // The tiles of the board's display pixels that the viewport shows. A tile holds all the
        // ink that reaches it, not only what the viewport shows of it, as a pan can show the rest
        // of it.
        let view = [
            ((viewport.x * scale - offset[0]) / tile).floor(),
            ((viewport.y * scale - offset[1]) / tile).floor(),
            (((viewport.x + viewport.w) * scale - offset[0]) / tile).ceil(),
            (((viewport.y + viewport.h) * scale - offset[1]) / tile).ceil(),
        ]
        .map(|edge| edge as i64);
        let zoomed = self.zoom != zoom.to_bits() || self.scale != scale_bits;
        if zoomed || self.scene != Some(generation) {
            let mut drawn = std::mem::take(&mut self.tiles);
            let before = std::mem::take(&mut self.layers);
            self.layers = layers(objects, zoom)
                .into_iter()
                .filter_map(|layer| {
                    let mut strokes = Vec::new();
                    let mut around = None;
                    for index in layer.strokes {
                        if !self.excluded.contains(&objects[index].id)
                            && let Some(stroke) = place(objects, index, zoom, scale, ratio, strokes.last())
                        {
                            around = Some(around.map_or(stroke.tiles, |bounds| join(bounds, stroke.tiles)));
                            strokes.push(stroke);
                        }
                    }
                    Some(Placing {
                        at: layer.at,
                        around: around?,
                        strokes,
                        view: None,
                        visible: Vec::new(),
                    })
                })
                .collect();
            // Most new scenes change no ink: a host edit of any object makes one. A tile drawn
            // whole shows on where its ink is the same, in whichever layer now holds it.
            if !zoomed {
                // The tiles drawn at each place, from the bottom up, and the one over the last that
                // a layer took: where nothing changed it is the next layer's.
                let mut places = HashMap::<_, (Vec<_>, usize)>::new();
                for layer in &before {
                    for tile in &layer.visible {
                        places.entry(tile.key).or_default().0.push((layer, tile));
                    }
                }
                for layer in &mut self.layers {
                    layer.look(view);
                    for tile in &layer.visible {
                        let [row, column] = tile.key;
                        let Some((places, next)) = places.get_mut(&tile.key) else {
                            continue;
                        };
                        for place in (*next..places.len()).chain(0..*next) {
                            #[cfg(test)]
                            TILE_MATCHES.set(TILE_MATCHES.get() + 1);
                            let (old, was) = places[place];
                            let key = (old.at, column, row);
                            if tile.draws_as(&layer.strokes, was, &old.strokes)
                                && let Entry::Occupied(entry) = drawn.entry(key)
                                && matches!(entry.get().0, Tile::Drawn(_))
                            {
                                self.tiles.insert((layer.at, column, row), entry.remove());
                                *next = place + 1;
                                break;
                            }
                        }
                    }
                }
            }
            for (tile, _) in drawn.into_values() {
                if let Tile::Drawn(Some(image)) = tile {
                    free(image);
                }
            }
            (self.scene, self.zoom, self.scale) = (Some(generation), zoom.to_bits(), scale_bits);
        }
        self.frame += 1;
        let frame = self.frame;
        let (mut work, mut pending, mut shown) = (0, false, Vec::new());
        for layer in &mut self.layers {
            layer.look(view);
            let mut tiles = Vec::new();
            for candidates in &layer.visible {
                let [row, column] = candidates.key;
                let entry = match self.tiles.entry((layer.at, column, row)) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) if work < FRAME_WORK => {
                        work += TILE * TILE;
                        let run = layer.strokes[candidates.indices[0]].run;
                        entry.insert((Tile::Drawing(Progress::new(run)), frame))
                    }
                    Entry::Vacant(_) => {
                        pending = true;
                        continue;
                    }
                };
                entry.1 = frame;
                let tile = &mut entry.0;
                if let Tile::Drawing(progress) = tile {
                    if !draw(
                        objects,
                        &layer.strokes,
                        candidates,
                        zoom,
                        scale,
                        progress,
                        &mut work,
                    ) {
                        pending = true;
                        continue;
                    }
                    *tile = Tile::Drawn(progress.image().map(&mut make));
                }
                if let Tile::Drawn(Some(image)) = tile {
                    let corner = [column, row].map(|at| at * TILE as i64);
                    tiles.push((
                        image.clone(),
                        [corner[0] + offset[0] as i64, corner[1] + offset[1] as i64],
                    ));
                }
            }
            if !tiles.is_empty() {
                shown.push((layer.at, tiles));
            }
        }
        self.tiles.retain(|_, (tile, seen)| {
            let shows = *seen == frame;
            if !shows
                && let Tile::Drawn(image) = tile
                && let Some(image) = image.take()
            {
                free(image);
            }
            shows
        });
        Shown {
            layers: shown,
            pending,
        }
    }
}

/// Draws into `progress`, the tile at `column` and `row` of the board's display pixels, the ink
/// of `strokes` selected for `tile` at `zoom` on a display of `scale`, from the line or
/// dot it reached before, adding what each takes to `work`: see `FRAME_WORK`. A stroke picks its
/// points at a zoom the first time a tile draws it there, see `Stroke::pick`. Whether it drew the
/// last before `work` reached that.
fn draw(
    objects: &[BoardObject],
    strokes: &[Placed],
    tile: &TileStrokes,
    zoom: f64,
    scale: f64,
    progress: &mut Progress,
    work: &mut usize,
) -> bool {
    let [row, column] = tile.key;
    let (side, ratio) = (TILE as f64, zoom * scale);
    let corner = [column as f64 * side, row as f64 * side];
    let half = pen_width(zoom) * scale as f32 / 2.;
    for &index in &tile.indices[progress.stroke..] {
        #[cfg(test)]
        CANDIDATE_VISITS.with_borrow_mut(|visits| *visits.entry(tile.key).or_default() += 1);
        let placed = &strokes[index];
        // A point of the stroke, in the tile's pixels from its top left corner.
        let at = |[x, y]: [f32; 2]| {
            [
                (placed.origin[0] + f64::from(x) * ratio - corner[0]) as f32,
                (placed.origin[1] + f64::from(y) * ratio - corner[1]) as f32,
            ]
        };
        if *work >= FRAME_WORK {
            return false;
        }
        if placed.run.first != progress.run.first {
            progress.select_run(placed.run, work);
            if *work >= FRAME_WORK {
                return false;
            }
        }
        match placed.mark {
            InkMark::Dot(point) => {
                let center = at(point);
                *work += 1 + progress.paint(center, center, half);
            }
            InkMark::Line => {
                let shape = objects[placed.index].shape().unwrap();
                *work += shape.ink.pick(zoom);
                let points = shape.ink.drawn(zoom);
                for (segment, pair) in points.windows(2).enumerate().skip(progress.segment) {
                    if *work >= FRAME_WORK {
                        progress.segment = segment;
                        return false;
                    }
                    *work += 1 + progress.paint(at(pair[0]), at(pair[1]), half);
                }
            }
        }
        progress.stroke += 1;
        progress.segment = 0;
    }
    if let Some(mixed) = &mut progress.mixed
        && !mixed.touched.is_empty()
    {
        if *work >= FRAME_WORK {
            return false;
        }
        *work += mixed.flush(&mut progress.alpha, progress.run.color);
    }
    true
}

/// The BGRA pixels of a tile with one color and its coverage mask.
fn pixels(alpha: &[u8], color: u32) -> Option<Vec<u8>> {
    if alpha.iter().all(|&covered| covered == 0) {
        return None;
    }
    let [_, r, g, b] = color.to_be_bytes();
    let mut pixels = [b, g, r, 0].repeat(TILE * TILE);
    for (pixel, &covered) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(alpha) {
        pixel[3] = covered;
    }
    Some(pixels)
}

fn cover(alpha: &mut [u8], a: [f32; 2], b: [f32; 2], half: f32) -> usize {
    rasterize(a, b, half, |index, covered| {
        let pixel = &mut alpha[index];
        *pixel = (*pixel).max(covered);
    })
}

/// Visits the coverage of the line from `a` to `b`, `half` px to either side, with a 1 px
/// anti-aliased edge. Returns how many pixels it looked at.
fn rasterize(a: [f32; 2], b: [f32; 2], half: f32, mut paint: impl FnMut(usize, u8)) -> usize {
    let ([ax, ay], [bx, by]) = (a, b);
    let reach = half + 0.5;
    let side = TILE as f32;
    let (dx, dy) = (bx - ax, by - ay);
    // The part of the segment within `reach` of the tile, from `low` to `high` along it: only
    // pixels near it can be covered, so a long line that passes the tile looks at none.
    let (mut low, mut high) = (0_f32, 1_f32);
    for (start, delta) in [(ax, dx), (ay, dy)] {
        let (near, far) = (-reach - start, side + reach - start);
        if delta == 0. {
            if near >= 0. || far <= 0. {
                return 0;
            }
        } else {
            let (t0, t1) = (near / delta, far / delta);
            low = low.max(t0.min(t1));
            high = high.min(t0.max(t1));
        }
    }
    if low > high {
        return 0;
    }
    let length = dx * dx + dy * dy;
    let mut looked = 0;
    let (y0, y1) = (ay + dy * low, ay + dy * high);
    for row in span(y0.min(y1), y0.max(y1), reach) {
        let y = row as f32 + 0.5;
        // The part of the segment within `reach` of the row's center, `reach` to either side.
        let (t0, t1) = if ay == by {
            (low, high)
        } else {
            let (t0, t1) = ((y - reach - ay) / dy, (y + reach - ay) / dy);
            (t0.min(t1).clamp(low, high), t0.max(t1).clamp(low, high))
        };
        let (x0, x1) = (ax + dx * t0, ax + dx * t1);
        for column in span(x0.min(x1), x0.max(x1), reach) {
            looked += 1;
            // How far the pixel's center lies from the nearest point of the segment, squared.
            let (px, py) = (column as f32 + 0.5 - ax, y - ay);
            let t = if length > 0. {
                ((px * dx + py * dy) / length).clamp(0., 1.)
            } else {
                0.
            };
            let (ox, oy) = (px - t * dx, py - t * dy);
            let off = ox * ox + oy * oy;
            if off < reach * reach {
                let covered = ((reach - off.sqrt()).min(1.) * 255.).round() as u8;
                paint(row * TILE + column, covered);
            }
        }
    }
    looked
}

/// The pixels of a tile's side from `reach` before `low` to `reach` past `high`.
fn span(low: f32, high: f32, reach: f32) -> std::ops::Range<usize> {
    (low - reach).floor() as usize..((high + reach).ceil() as usize).min(TILE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use easl_desktop::Scene;
    use serde_json::{Value, json};

    fn scene(objects: Vec<(&str, [f64; 4], Value)>) -> Scene {
        let objects: Vec<_> = objects
            .into_iter()
            .enumerate()
            .map(|(index, (kind, [x, y, w, h], props))| {
                json!({
                    "id": format!("obj_{index}"), "type": kind, "z": index, "rev": 1,
                    "frame": {"x": x, "y": y, "w": w, "h": h}, "props": props,
                })
            })
            .collect();
        let snapshot = json!({"board": "brd_t", "root": "/t", "revision": 1, "objects": objects});
        Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap())
    }

    fn ink(points: Value) -> Value {
        json!({"kind": "ink", "points": points})
    }

    /// The 300 strokes, each 138 × 100 and of 129 points, 40 × 30 apart in rows of 20, of a
    /// board that fits at 100%.
    fn waves() -> Scene {
        scene(
            (0..300)
                .map(|i| {
                    let points: Vec<_> = (0..129)
                        .map(|j| {
                            let j = f64::from(j);
                            [136. * j / 128., 50. + 46. * (0.09 * j + f64::from(i)).sin()]
                        })
                        .collect();
                    let at = [f64::from(i % 20) * 40., f64::from(i / 20) * 30.];
                    ("shape", [at[0], at[1], 138., 100.], ink(json!(points)))
                })
                .collect(),
        )
    }

    const VIEWPORT: Frame = Frame {
        x: 0.,
        y: 0.,
        w: 960.,
        h: 572.,
    };

    fn camera(zoom: f64, offset: [f64; 2]) -> Camera {
        let mut camera = Camera::default();
        camera.zoom_to(zoom, [0., 0.]);
        camera.offset = offset;
        camera
    }

    #[test]
    fn a_stroke_of_one_point_is_a_dot() {
        let strokes = [
            json!([[4, 4]]),
            json!([[4, 4], [4.2, 4.1], [4, 4]]),
            json!([[0, 0], [10, 0]]),
            json!([]),
        ];
        let scene = scene(
            strokes
                .into_iter()
                .map(|points| ("shape", [0., 0., 12., 12.], ink(points)))
                .collect(),
        );
        let mark = |index: usize, zoom, tiny| {
            ink_mark(&scene.objects[index].shape().unwrap().ink, zoom, tiny)
        };
        let line = |index, zoom| mark(index, zoom, false) == Some(InkMark::Line);
        assert_eq!(mark(0, 1., false), Some(InkMark::Dot([4., 4.])));
        assert_eq!(mark(1, 1., false), Some(InkMark::Dot([4., 4.])));
        assert!(line(2, 1.));
        assert!(line(3, 1.));
        // At 4%, the line's points are within half a pixel of its first, and it is a dot there.
        assert_eq!(mark(2, 0.04, false), Some(InkMark::Dot([0., 0.])));
        // In a frame too small for a line, a dot is still a dot, and a line leaves its bounds.
        assert_eq!(mark(0, 1., true), Some(InkMark::Dot([4., 4.])));
        assert_eq!(mark(2, 1., true), None);
    }

    #[test]
    fn mixed_ink_tiles_composite_antialiased_edges_in_board_order() {
        let paint = |colors: &[&str]| {
            let board = scene(colors.iter().map(|color| {
                ("shape", [0., 0., 32., 32.], json!({
                    "kind": "ink", "color": color, "points": [[8., 8.5], [18., 8.5]]
                }))
            }).collect());
            let mut images = Vec::new();
            let shown = InkTiles::default().show(
                InkScene { objects: &board.objects, generation: 1 },
                camera(1., [0., 0.]),
                Frame { x: 0., y: 0., w: TILE as f64, h: TILE as f64 },
                1.,
                |image| {
                    images.push(image);
                    images.len() - 1
                },
                |_| {},
            );
            assert!(!shown.pending);
            let at = |y: usize| -> [u8; 4] {
                let i = (y * TILE + 12) * 4;
                images[0][i..i + 4].try_into().unwrap()
            };
            [at(8), at(6)]
        };
        assert_eq!(paint(&["#ff0000", "#ff0000", "#0000ff"]), [[255, 0, 0, 255], [170, 0, 85, 192]]);
        assert_eq!(paint(&["#0000ff", "#ff0000"]), [[0, 0, 255, 255], [85, 0, 170, 192]]);
    }

    #[test]
    fn ink_color_runs_do_not_change_at_tile_edges() {
        let red = || ("shape", [0., 0., 256., 32.], json!({
            "kind": "ink", "color": "#ff0000", "points": [[8., 8.5], [248., 8.5]]
        }));
        let blue = ("shape", [0., 0., 256., 32.], json!({
            "kind": "ink", "color": "#0000ff", "points": [[104., 8.5], [112., 8.5]]
        }));
        let board = scene(vec![red(), blue, red()]);
        let shown = InkTiles::default().show(
            InkScene { objects: &board.objects, generation: 1 },
            camera(1., [0., 0.]),
            Frame { x: 0., y: 0., w: 2. * TILE as f64, h: TILE as f64 },
            1.,
            std::sync::Arc::<[u8]>::from,
            |_| {},
        );
        assert!(!shown.pending);
        let pixel = |x: usize, y: usize| -> [u8; 4] {
            let corner = [(x / TILE * TILE) as i64, 0];
            let (image, _) = shown.layers[0].1.iter().find(|(_, at)| *at == corner).unwrap();
            let i = (y * TILE + x % TILE) * 4;
            image[i..i + 4].try_into().unwrap()
        };
        assert_eq!(pixel(108, 6), [73, 0, 182, 224]);
        assert_eq!(pixel(TILE - 1, 6), [0, 0, 255, 192]);
        assert_eq!(pixel(TILE, 6), [0, 0, 255, 192]);
    }

    #[test]
    fn ink_covers_its_line_and_the_edge_round_it_and_meets_itself_across_tiles() {
        let line = |a, b, half| {
            let mut alpha = vec![0; TILE * TILE];
            cover(&mut alpha, a, b, half);
            alpha
        };
        let at = |alpha: &[u8], [x, y]: [usize; 2]| alpha[y * TILE + x];
        // Along the middle of row 2, from 2 to 8, 1.5 px wide: a pixel the line runs through is
        // opaque, one whose center lies 1 px off it a quarter, and one 1.5 px off clear.
        let alpha = line([2., 2.5], [8., 2.5], 0.75);
        assert!((2..8).all(|x| at(&alpha, [x, 2]) == 255));
        assert_eq!(at(&alpha, [4, 1]), 64);
        assert_eq!(at(&alpha, [4, 3]), 64);
        assert_eq!(at(&alpha, [8, 2]), 191);
        for clear in [[4, 0], [4, 4], [0, 2], [9, 2]] {
            assert_eq!(at(&alpha, clear), 0, "{clear:?}");
        }
        // Corner to corner, through each pixel's center on the diagonal.
        let alpha = line([0.5, 0.5], [9.5, 9.5], 0.75);
        assert!((0..10).all(|step| at(&alpha, [step, step]) == 255));
        assert!((0..8).all(|step| at(&alpha, [step + 2, step]) == 0));
        // A dot covers its 1.5 px radius all round, with an edge past it.
        let alpha = line([10.5, 10.5], [10.5, 10.5], 1.5);
        let row = [8, 9, 10, 11, 12].map(|x| at(&alpha, [x, 10]));
        assert_eq!(row, [0, 255, 255, 255, 0]);
        assert_eq!([at(&alpha, [11, 11]), at(&alpha, [12, 12])], [149, 0]);
        // A line that leaves a tile goes on in the next as it would in one image: each half of
        // the tile between them holds what one of them does.
        let ([a, b], shift) = (
            [[100.3, 7.1], [171.9, 90.6]],
            |[x, y]: [f32; 2], by: f32| [x - by, y],
        );
        let (left, right, middle) = (
            line(a, b, 1.5),
            line(shift(a, 128.), shift(b, 128.), 1.5),
            line(shift(a, 64.), shift(b, 64.), 1.5),
        );
        for y in 0..TILE {
            for x in 0..64 {
                for (tile, x_in, middle_x) in [(&left, x + 64, x), (&right, x, x + 64)] {
                    let (one, other) = (at(tile, [x_in, y]), at(&middle, [middle_x, y]));
                    assert!(one.abs_diff(other) <= 1, "{x_in},{y}: {one} {other}");
                }
            }
        }
        assert!((0..TILE).any(|y| at(&right, [0, y]) == 255));
    }

    #[test]
    fn no_ink_image_is_larger_than_a_tile_however_long_and_thin_its_stroke() {
        // A stroke 100,000 px long and half a pixel tall: at 200% it would be an image 200,000
        // display pixels wide, past any GPU's texture, but for the tiles that show it.
        let scene = scene(vec![(
            "shape",
            [0., 100., 100_000., 1.],
            ink(json!([[0, 0], [100_000, 0.5]])),
        )]);
        let mut sizes = Vec::new();
        let shown = InkTiles::default().show(
            InkScene {
                objects: &scene.objects,
                generation: 1,
            },
            camera(1., [-50_000., 0.]),
            VIEWPORT,
            2.,
            |pixels| sizes.push(pixels.len()),
            |()| {},
        );
        assert!(!shown.pending);
        // The tiles across the viewport, 1920 display pixels wide, and the one it starts inside.
        assert_eq!(sizes.len(), 1920 / TILE + 1);
        assert!(sizes.iter().all(|&size| size == TILE * TILE * 4));
        assert_eq!(shown.layers[0].1.len(), sizes.len());
    }

    #[test]
    fn a_frame_draws_a_bounded_amount_of_new_ink_and_the_frames_after_the_rest() {
        let waves = waves();
        let mut tiles = InkTiles::default();
        let (mut made, mut frames) = (Vec::new(), 0);
        let camera = camera(1., [31., 26.]);
        loop {
            let mut count = 0;
            let shown = tiles.show(
                InkScene {
                    objects: &waves.objects,
                    generation: 1,
                },
                camera,
                VIEWPORT,
                2.,
                |_| count += 1,
                |()| {},
            );
            frames += 1;
            made.push(count);
            if !shown.pending {
                // Every tile made shows, the whole board, 898 × 520 at 200%, in the viewport.
                let shows: usize = shown.layers.iter().map(|(_, tiles)| tiles.len()).sum();
                assert_eq!(shows, made.iter().sum::<usize>());
                assert!(shows >= (1796 / TILE) * (1040 / TILE));
                break;
            }
        }
        // A tile counts all of its pixels, so a frame makes no more tiles than fit `FRAME_WORK`:
        // here, fewer than the board needs, so it takes more than one frame.
        assert!(frames > 1, "{made:?}");
        assert!(
            made.iter()
                .all(|&count| count <= FRAME_WORK / (TILE * TILE)),
            "{made:?}"
        );
        // Once all of it shows, a frame makes none, and asks for no frame after it.
        let shown = tiles.show(
            InkScene {
                objects: &waves.objects,
                generation: 1,
            },
            camera,
            VIEWPORT,
            2.,
            |_| unreachable!(),
            |()| {},
        );
        assert!(!shown.pending);
    }

    #[test]
    fn a_tile_is_freed_in_the_frame_that_stops_showing_it() {
        let waves = waves();
        let mut tiles = InkTiles::default();
        // A viewport that shows part of the ink, 4 × 3 tiles of it at 100%.
        let viewport = Frame {
            w: 400.,
            h: 300.,
            ..VIEWPORT
        };
        let mut show = |camera, scale, generation| {
            let (mut made, mut freed) = (0, 0);
            let shown = tiles.show(
                InkScene {
                    objects: &waves.objects,
                    generation,
                },
                camera,
                viewport,
                scale,
                |_| made += 1,
                |()| freed += 1,
            );
            let shows: usize = shown.layers.iter().map(|(_, tiles)| tiles.len()).sum();
            (made, freed, shows, shown.pending)
        };
        // The first frames at a zoom pick the strokes' points, and may leave tiles to the next.
        let (mut made, mut freed) = (0, 0);
        let shows = loop {
            let (more, less, shows, pending) = show(camera(1., [0., 0.]), 1., 1);
            (made, freed) = (made + more, freed + less);
            if !pending {
                break shows;
            }
        };
        assert_eq!((made, freed, shows), (12, 0, 12));
        // A pan of one tile frees the column it leaves in the same frame, and makes the one it
        // shows.
        let (made, freed, now, pending) = show(camera(1., [-(TILE as f64), 0.]), 1., 1);
        assert!(
            !pending && made > 0 && freed == made && now == shows,
            "{made} {freed} {now}"
        );
        // Panned off the ink, a frame frees all of it.
        let (made, freed, shows, _) = show(camera(1., [-10_000., 0.]), 1., 1);
        assert_eq!((made, shows), (0, 0));
        assert_eq!(freed, now);
        // A new zoom or a new display scale draws it anew.
        let (first, ..) = show(camera(1., [0., 0.]), 1., 1);
        for scale in [1., 2.] {
            let (_, freed, ..) = show(camera(0.5, [0., 0.]), scale, 1);
            assert!(freed > 0);
        }
        assert!(first > 0);
    }

    #[test]
    fn a_new_scene_redraws_only_the_tiles_whose_ink_changed() {
        let bar = |x: f64, y: f64, w: f64, color: &str| {
            ("shape", [x, y, w, 8.], json!({"kind": "ink", "color": color, "points": [[0, 4], [w, 4]]}))
        };
        let note = |x| ("note", [x, 300., 40., 40.], json!({}));
        let side = TILE as f64;
        let row = |color| {
            [bar(8., 20., 40., "red"), bar(side + 8., 20., 40., color), bar(side * 2. + 8., 20., 40., "red")]
        };
        let mut tiles = InkTiles::default();
        for (generation, (objects, redrawn)) in [
            (Vec::from(row("red")), 3),
            // The same ink, at other places among the board's objects.
            ([vec![note(0.), note(60.)], row("red").into()].concat(), 0),
            // A stroke that crosses the first two tiles over the ink there.
            ([Vec::from(row("red")), vec![bar(60., 60., 100., "red")]].concat(), 2),
            // One color changes, which also parts the run of the two red strokes in the first tile.
            ([Vec::from(row("blue")), vec![bar(60., 60., 100., "red")]].concat(), 2),
            // A card under the last stroke puts it in a layer of its own.
            ([Vec::from(row("blue")), vec![("note", [60., 50., 100., 40.], json!({})), bar(60., 60., 100., "red")]]
                .concat(), 4),
            (Vec::from(row("blue")), 0),
        ]
        .into_iter()
        .enumerate()
        {
            let board = scene(objects);
            let mut made = 0;
            let show = |tiles: &mut InkTiles<Vec<u8>>, made: &mut usize| {
                let shown = tiles.show(
                    InkScene { objects: &board.objects, generation: generation as u64 },
                    camera(1., [0., 0.]),
                    VIEWPORT,
                    1.,
                    |pixels| {
                        *made += 1;
                        pixels
                    },
                    |_| {},
                );
                assert!(!shown.pending);
                shown.layers
            };
            let shown = show(&mut tiles, &mut made);
            assert_eq!(made, redrawn, "scene {generation}");
            assert!(shown == show(&mut InkTiles::default(), &mut 0), "scene {generation}");
        }
    }

    /// Strokes on one spot, each in a layer of its own over a note that hides part of the one before.
    #[test]
    fn a_new_scene_finds_the_tiles_of_stacked_layers_without_a_search() {
        const LAYERS: usize = 100;
        // The stack with `under` notes below it, less the layer `without`.
        let stack = |under: usize, without: usize| {
            let mut objects = vec![("note", [600., 600., 40., 40.], json!({})); under];
            for layer in (0..LAYERS).filter(|&layer| layer != without) {
                objects.push(("note", [30., 0., 40., 30.], json!({})));
                objects.push(("shape", [8., 4., 40., 20.], ink(json!([[layer as f64 / 5., 0], [40, 20]]))));
            }
            scene(objects)
        };
        let mut tiles = InkTiles::default();
        let mut show = |board: &Scene, generation| {
            let before = TILE_MATCHES.get();
            let mut made = 0;
            while tiles.show(
                InkScene { objects: &board.objects, generation },
                camera(1., [0., 0.]),
                VIEWPORT,
                1.,
                |_| made += 1,
                |_| {},
            ).pending {}
            (made, TILE_MATCHES.get() - before)
        };
        // Each scene's tiles drawn anew, and the old tiles looked at for the rest.
        assert_eq!(show(&stack(0, LAYERS), 1), (LAYERS, 0));
        assert_eq!(show(&stack(0, LAYERS), 2), (0, LAYERS), "nothing changed");
        assert_eq!(show(&stack(1, LAYERS), 3), (0, LAYERS), "every stroke has another place on the board");
        assert_eq!(show(&stack(1, 40), 4), (0, LAYERS), "one stroke went");
        // The one that is back is looked for among all the others.
        assert_eq!(show(&stack(1, LAYERS), 5), (1, 2 * (LAYERS - 1)));
    }

    #[test]
    fn ink_is_drawn_in_the_layer_of_the_ink_before_it_unless_something_between_covers_it() {
        let stroke = |x| ("shape", [x, 0., 20., 20.], ink(json!([[0, 0], [20, 20]])));
        let note = |x| ("note", [x, 0., 20., 20.], json!({}));
        let at = |objects: Vec<(&str, [f64; 4], Value)>| {
            let scene = scene(objects);
            layers(&scene.objects, 1.)
                .into_iter()
                .map(|layer| (layer.at, layer.strokes))
                .collect::<Vec<_>>()
        };
        // A note away from the second stroke leaves it in the first's layer, under the note it
        // does not reach.
        assert_eq!(
            at(vec![stroke(0.), note(100.), stroke(200.)]),
            [(0, vec![0, 2])]
        );
        // A note it reaches, within the 2 px a line reaches past its points, it shows over.
        assert_eq!(
            at(vec![stroke(0.), note(221.), stroke(200.)]),
            [(0, vec![0]), (2, vec![2])]
        );
        assert_eq!(
            at(vec![stroke(0.), note(222.5), stroke(200.)]),
            [(0, vec![0, 2])]
        );
        // Strokes and notes that each reach the one before: each stroke takes a layer of its own,
        // which paints where it is, over the note before it and under the note after it. The fifth
        // and the sixth are no different.
        let alternating = (0..11)
            .map(|index| if index % 2 == 0 { stroke(0.) } else { note(0.) })
            .collect();
        assert_eq!(
            at(alternating),
            (0..11)
                .step_by(2)
                .map(|index| (index, vec![index]))
                .collect::<Vec<_>>()
        );
        // Strokes with nothing between them share a layer, however many.
        let strokes = (0..300).map(|index| stroke(f64::from(index))).collect();
        assert_eq!(at(strokes), [(0, (0..300).collect::<Vec<_>>())]);
    }

    #[test]
    fn ink_that_a_card_drawn_after_it_hides_whole_is_drawn_in_no_layer() {
        // Forty-eight 800 × 480 notes, each under a stroke across it and over the stroke before:
        // at a display scale of 2, only the last stroke shows, in a layer of its own, at 100% and
        // at 50% too, where the strokes run 5 px in from the notes' sides.
        let across = || ink(json!([[10, 60], [790, 60], [790, 460], [10, 460]]));
        let stacked = scene(
            (0..96)
                .map(|index| match index % 2 {
                    0 => ("note", [0., 0., 800., 480.], json!({})),
                    _ => ("shape", [0., 0., 800., 480.], across()),
                })
                .collect(),
        );
        let at = |scene: &Scene, zoom| {
            let mut tiles = InkTiles::default();
            loop {
                let shown = tiles.show(
                    InkScene {
                        objects: &scene.objects,
                        generation: 1,
                    },
                    camera(zoom, [80., 46.]),
                    VIEWPORT,
                    2.,
                    |_| (),
                    |()| {},
                );
                if !shown.pending {
                    break shown.layers.iter().map(|&(at, _)| at).collect::<Vec<_>>();
                }
            }
        };
        assert_eq!(at(&stacked, 1.), [95]);
        assert_eq!(at(&stacked, 0.5), [95]);
        // A stroke that reaches past the notes after it, or into one of their rounded corners,
        // shows, as does one that only a shape covers.
        let partly = scene(vec![
            (
                "shape",
                [0., 0., 800., 480.],
                ink(json!([[10, 60], [810, 60]])),
            ),
            ("note", [0., 0., 800., 480.], json!({})),
            (
                "shape",
                [0., 0., 800., 480.],
                ink(json!([[3, 3], [10, 10]])),
            ),
            ("note", [0., 0., 800., 480.], json!({})),
            ("shape", [0., 0., 800., 480.], across()),
            ("shape", [0., 0., 800., 480.], json!({"kind": "rect"})),
        ]);
        assert_eq!(at(&partly, 1.), [0, 2, 4]);
        // Along a side, clear of the corners, a note hides a stroke that stays out of the pixel
        // round its edge, and not one that reaches it.
        let sides = scene(vec![
            (
                "shape",
                [0., 0., 800., 480.],
                ink(json!([[4, 100], [4, 300]])),
            ),
            (
                "shape",
                [0., 0., 800., 480.],
                ink(json!([[2, 100], [2, 300]])),
            ),
            ("note", [0., 0., 800., 480.], json!({})),
        ]);
        assert_eq!(at(&sides, 1.), [1]);
    }

    #[test]
    fn a_frame_like_the_one_before_draws_nothing_and_after_a_pan_or_a_zoom_shows_what_a_new_start_would()
     {
        let waves = waves();
        // Each tile's corner on screen and pixels, in the order the layers show them, once no
        // ink is left to the frames after.
        let settle = |tiles: &mut InkTiles<Vec<u8>>, camera: Camera| {
            let (mut made, mut freed) = (0, 0);
            for _ in 0..200 {
                let shown = tiles.show(
                    InkScene {
                        objects: &waves.objects,
                        generation: 1,
                    },
                    camera,
                    VIEWPORT,
                    2.,
                    |pixels| {
                        made += 1;
                        pixels
                    },
                    |_| freed += 1,
                );
                if !shown.pending {
                    let tiled = shown.layers.into_iter().flat_map(|(_, tiles)| tiles);
                    return (
                        tiled
                            .map(|(pixels, corner)| (corner, pixels))
                            .collect::<Vec<_>>(),
                        made,
                        freed,
                    );
                }
            }
            panic!("ink still pending");
        };
        let mut tiles = InkTiles::default();
        let first = settle(&mut tiles, camera(1., [0., 0.]));
        assert!(first.1 > 0);
        // A frame with the view of the one before finds no tile that its strokes reach again:
        // with the strokes' places taken from its layers, it shows all the same tiles.
        let places: Vec<_> = tiles
            .layers
            .iter_mut()
            .map(|layer| std::mem::take(&mut layer.strokes))
            .collect();
        let again = settle(&mut tiles, camera(1., [0., 0.]));
        assert_eq!((&again.0, again.1, again.2), (&first.0, 0, 0));
        for (layer, strokes) in tiles.layers.iter_mut().zip(places) {
            layer.strokes = strokes;
        }
        for camera in [
            camera(1., [-301.5, 187.]),
            camera(0.75, [120., -40.]),
            camera(1., [0., 0.]),
        ] {
            let shown = settle(&mut tiles, camera).0;
            assert_eq!(shown, settle(&mut InkTiles::default(), camera).0);
        }
    }

    #[test]
    fn a_pan_shows_the_ink_of_a_tile_that_reaches_past_the_view() {
        // At 100%, a viewport that shows the board from -480 to 480, and two strokes in the tile
        // from 384 to 512: one in the viewport, and one past it, until a pan of 64 px shows it.
        let scene = scene(vec![
            ("shape", [450., -2., 12., 4.], ink(json!([[0, 2], [12, 2]]))),
            ("shape", [497., -2., 10., 4.], ink(json!([[0, 2], [10, 2]]))),
        ]);
        let mut tiles = InkTiles::default();
        let mut images: Vec<Vec<u8>> = Vec::new();
        for (offset, columns) in [(480., [450..462, 0..0]), (416., [450..462, 497..507])] {
            let shown = tiles.show(
                InkScene {
                    objects: &scene.objects,
                    generation: 1,
                },
                camera(1., [offset, 286.]),
                VIEWPORT,
                1.,
                |pixels| {
                    images.push(pixels);
                    images.len() - 1
                },
                |_| {},
            );
            assert!(!shown.pending);
            // The tile of the strokes, below the line at the top of the board.
            let &(image, _) = shown.layers[0]
                .1
                .iter()
                .find(|(_, corner)| *corner == [384 + offset as i64, 286])
                .unwrap();
            // The opacity of its top row of pixels along each stroke, and beside them.
            let alpha = |x: usize| images[image][(x - 384) * 4 + 3];
            for (stroke, mut xs) in columns.into_iter().enumerate() {
                assert!(xs.all(|x| alpha(x) > 128), "{offset} {stroke}");
            }
            assert!((465..494).chain(510..512).all(|x| alpha(x) == 0));
        }
    }

    #[test]
    fn a_pan_past_layers_of_ink_off_screen_does_little_work_for_each() {
        // 12,000 strokes 240 × 170 apart in 100 columns, each over a note of its own and so in a
        // layer of its own, below the strip along the top of the board that a viewport of 1920 ×
        // 1080 pans along; and 12,000 more, each over a note above and left of that strip and in
        // a layer with a stroke below and right of it, round the strip but never in it.
        let grid = |index: u32, [x, y]: [f64; 2]| {
            [
                x + 240. * f64::from(index % 100),
                y + 170. * f64::from(index / 100),
            ]
        };
        let layers = (0..12_000)
            .map(|index| vec![grid(index, [0., 3_000.])])
            .chain((0..12_000).map(|index| {
                vec![
                    grid(index, [-30_720., -30_720.]),
                    grid(index, [30_720., 3_000.]),
                ]
            }));
        // Each stroke's top left corner, and its layer: where its first stroke is.
        let (mut objects, mut strokes) = (Vec::new(), Vec::new());
        for corners in layers {
            let [x, y] = corners[0];
            objects.push(("note", [x, y, 200., 140.], json!({})));
            let at = objects.len();
            for [x, y] in corners {
                strokes.push((at, [x, y]));
                let line = ink(json!([[11, 45], [168, 104]]));
                objects.push(("shape", [x, y, 200., 140.], line));
            }
        }
        let board = scene(objects);
        let viewport = Frame {
            x: 0.,
            y: 0.,
            w: 1920.,
            h: 1080.,
        };
        let mut tiles = InkTiles::default();
        let mut show = |[x, y]: [f64; 2]| {
            let at = camera(1., [-x, -y]);
            tiles.show(
                InkScene {
                    objects: &board.objects,
                    generation: 1,
                },
                at,
                viewport,
                2.,
                |_| (),
                |()| {},
            )
        };
        // The first frame lays the layers out. Then each of 32 pans of 256 px shows no ink, and
        // finds that each layer reaches no tiles, so allocates no buckets.
        let bucketed = BUCKETED_VIEWS.get();
        for step in 1..=32 {
            let shown = show([256. * f64::from(step), 0.]);
            assert!(shown.layers.is_empty() && !shown.pending);
        }
        assert_eq!(BUCKETED_VIEWS.get() - bucketed, 0);
        // Panned onto either kind of stroke, the viewport shows the layers of those whose ink
        // reaches its 30 × 17 tiles of 64 px, and no others.
        for [x0, y0] in [[2_624., 3_840.], [33_344., 3_840.]] {
            let [x1, y1] = [x0 + 1920., y0 + 1088.];
            let reach = ink_reach(1.);
            let reaches = |&&(_, [x, y]): &&(usize, [f64; 2])| {
                x + 11. - reach < x1 && x + 168. + reach > x0 && y + 45. - reach < y1 && y + 104. + reach > y0
            };
            let mut reaching: Vec<_> = strokes.iter().filter(reaches).map(|&(at, _)| at).collect();
            reaching.dedup();
            let shown = loop {
                let shown = show([x0, y0]);
                if !shown.pending {
                    break shown.layers.iter().map(|&(at, _)| at).collect::<Vec<_>>();
                }
            };
            assert_eq!(reaching.len(), 56);
            assert_eq!(shown, reaching);
        }
    }

    #[test]
    fn a_sparse_layer_checks_only_its_tile_candidates_and_resumes_after_a_pan() {
        let side = TILE as f64;
        let viewport = Frame {
            w: 4. * side - 30.,
            h: 2. * side,
            ..VIEWPORT
        };
        let mut counts = Vec::new();
        for offscreen in [512, 8_192] {
            let mut objects: Vec<_> = (0..offscreen)
                .map(|i| {
                    (
                        "shape",
                        [4_096. + f64::from(i), 8., 12., 4.],
                        ink(json!([[0, 2], [12, 2]])),
                    )
                })
                .collect();
            objects.push((
                "shape",
                [8., 4., 4. * side - 16., 4.],
                ink(json!([[0, 2], [4. * side - 16., 2]])),
            ));
            for row in 0..2 {
                for column in 0..4 {
                    let [x, y] = [column, row].map(|i| side * f64::from(i));
                    objects.push((
                        "shape",
                        [x + 112., y + 8., 4., 4.],
                        ink(json!([[2, 2]])),
                    ));
                }
            }
            for i in 0..32 {
                let points: Vec<_> = (0..129)
                    .map(|j| {
                        let y = if j % 2 == 0 { 8. } else { 110. };
                        [2. + 0.86 * f64::from(j), y + f64::from(i % 3)]
                    })
                    .collect();
                objects.push(("shape", [0., 0., 120., 120.], ink(json!(points))));
            }
            let board = scene(objects);
            let mut tiles = InkTiles::default();
            let show = |tiles: &mut InkTiles<_>, y, idle: bool| {
                tiles.show(
                    InkScene {
                        objects: &board.objects,
                        generation: 1,
                    },
                    camera(1., [0., y]),
                    viewport,
                    1.,
                    |pixels| {
                        assert!(!idle, "idle frame redrew ink");
                        pixels
                    },
                    |_| panic!("no ink tile leaves the view"),
                )
            };
            CANDIDATE_VISITS.with_borrow_mut(HashMap::clear);
            let before = BOUNDS_CHECKS.get();
            assert!(show(&mut tiles, 0., false).pending);
            let scan = BOUNDS_CHECKS.get() - before;
            assert_eq!(scan, board.objects.len());
            let Tile::Drawing(progress) = &tiles.tiles[&(0, 0, 0)].0 else {
                panic!("the first tile must still be drawing when the view changes");
            };
            assert!(progress.stroke > 0);
            let before = BOUNDS_CHECKS.get();
            let mut shown = show(&mut tiles, 1., false);
            assert_eq!(BOUNDS_CHECKS.get() - before, scan);
            let before = BOUNDS_CHECKS.get();
            for _ in 0..8 {
                if !shown.pending {
                    break;
                }
                shown = show(&mut tiles, 1., false);
            }
            assert!(!shown.pending);
            assert!(!show(&mut tiles, 1., true).pending);
            assert_eq!(BOUNDS_CHECKS.get(), before);
            let visits = CANDIDATE_VISITS.take();
            assert_eq!(visits.len(), 8);

            let [layer] = shown.layers.as_slice() else {
                panic!("the fixture paints one layer");
            };
            assert_eq!(layer.1.len(), 8);
            let full_scan = |[row, column]: [i64; 2]| {
                let mut alpha = vec![0; TILE * TILE];
                for placed in &tiles.layers[0].strokes {
                    let [left, top, right, bottom] = placed.tiles;
                    if !(left..right).contains(&column) || !(top..bottom).contains(&row) {
                        continue;
                    }
                    let at = |[x, y]: [f32; 2]| {
                        [
                            (placed.origin[0] + f64::from(x) - column as f64 * side) as f32,
                            (placed.origin[1] + f64::from(y) - row as f64 * side) as f32,
                        ]
                    };
                    match placed.mark {
                        InkMark::Dot(point) => {
                            cover(&mut alpha, at(point), at(point), pen_width(1.) / 2.);
                        }
                        InkMark::Line => {
                            let shape = board.objects[placed.index].shape().unwrap();
                            for pair in shape.ink.drawn(1.).windows(2) {
                                cover(&mut alpha, at(pair[0]), at(pair[1]), pen_width(1.) / 2.);
                            }
                        }
                    }
                }
                pixels(&alpha, resolve(drawing_color(easl_desktop::DrawingColor::Default))).unwrap()
            };
            let checks: Vec<_> = layer
                .1
                .iter()
                .enumerate()
                .map(|(index, (pixels, corner))| {
                    let [row, column] = [(index / 4) as i64, (index % 4) as i64];
                    assert_eq!(*corner, [column * TILE as i64, row * TILE as i64 + 1]);
                    assert!(*pixels == full_scan([row, column]), "tile {row},{column}");
                    visits[&[row, column]]
                })
                .collect();
            assert!(checks.iter().all(|&count| count <= 64));
            println!(
                "{offscreen} offscreen: {checks:?} candidate visits, {scan} bounds checks per changed view"
            );
            counts.push(checks);
        }
        assert_eq!(counts[0], counts[1]);
    }

    #[test]
    fn ink_candidate_lists_follow_appended_replaced_and_cleared_strokes() {
        let dot = |x| ("shape", [x, 16., 8., 8.], ink(json!([[4, 4]])));
        let mut tiles = InkTiles::default();
        for (generation, (objects, marks)) in [
            (vec![dot(8.)], [true, false, false]),
            (vec![dot(8.), dot(16.)], [true, true, false]),
            (vec![dot(24.), dot(16.)], [false, true, true]),
            (vec![], [false, false, false]),
        ]
        .into_iter()
        .enumerate()
        {
            let board = scene(objects);
            let shown = tiles.show(
                InkScene {
                    objects: &board.objects,
                    generation: generation as u64,
                },
                camera(1., [0., 0.]),
                VIEWPORT,
                1.,
                |pixels| pixels,
                |_| {},
            );
            assert!(!shown.pending);
            if marks == [false; 3] {
                assert!(shown.layers.is_empty());
            } else {
                let [(pixels, [0, 0])] = shown.layers[0].1.as_slice() else {
                    panic!("expected one tile");
                };
                assert_eq!(
                    [12, 20, 28].map(|x| pixels[(20 * TILE + x) * 4 + 3] > 0),
                    marks
                );
            }
        }
    }

    #[test]
    fn a_frame_draws_part_of_a_tile_with_more_ink_than_it_may_draw_and_the_frames_after_the_rest() {
        // Three hundred strokes of 129 points, each up and down the same 120 × 120 frame.
        let dense = scene(
            (0..300)
                .map(|i| {
                    let points: Vec<_> = (0..129)
                        .map(|j| {
                            let y = if j % 2 == 0 { 8. } else { 110. };
                            [2. + 0.86 * f64::from(j), y + f64::from(i % 3)]
                        })
                        .collect();
                    ("shape", [0., 0., 120., 120.], ink(json!(points)))
                })
                .collect(),
        );
        for scale in [1., 2.] {
            let mut tiles = InkTiles::default();
            let mut images: Vec<Vec<u8>> = Vec::new();
            let offset = [100., 100.];
            let mut frames = 0;
            let shown = loop {
                let shown = tiles.show(
                    InkScene {
                        objects: &dense.objects,
                        generation: 1,
                    },
                    camera(1., offset),
                    VIEWPORT,
                    scale,
                    |pixels| {
                        images.push(pixels);
                        images.len() - 1
                    },
                    |_| {},
                );
                frames += 1;
                if !shown.pending {
                    break shown;
                }
            };
            // Each tile holds more ink than a frame draws, so takes frames to draw, and then holds
            // what it would hold drawn all at once.
            assert!(frames > 4, "{scale}: {frames}");
            let tiled = &shown.layers[0].1;
            assert_eq!(tiled.len(), if scale == 1. { 1 } else { 4 }, "{scale}");
            for &(image, corner) in tiled {
                let corner = [0, 1]
                    .map(|axis| (corner[axis] - (offset[axis] * f64::from(scale)) as i64) as f32);
                let mut alpha = vec![0; TILE * TILE];
                for object in &dense.objects {
                    let points = object.shape().unwrap().ink.drawn(1.);
                    let at = |[x, y]: [f32; 2]| [x * scale - corner[0], y * scale - corner[1]];
                    for pair in points.windows(2) {
                        cover(
                            &mut alpha,
                            at(pair[0]),
                            at(pair[1]),
                            pen_width(1.) * scale / 2.,
                        );
                    }
                }
                let drawn: Vec<u8> = images[image].chunks(4).map(|pixel| pixel[3]).collect();
                assert!(drawn == alpha, "{scale} {corner:?}");
            }
        }
    }
}
