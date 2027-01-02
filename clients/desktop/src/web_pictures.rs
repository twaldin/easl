//! The last picture of each web tile, kept on this machine so that a board has them as it opens. A
//! page can show what only its user may see: the files are theirs alone, and a board can have none.

use super::board_tabs::BoardKey;
use super::image_tiles::rendered;
use super::web_engine::{PIXELS, decoded, within};
use super::{Viewer, connect};
use crate::settings;
use easl_desktop::{BoardObject, BoardUpdate, Kind};
use gpui::{Context, RenderImage, Window};
use image::{ExtendedColorType, ImageEncoder, ImageFormat, codecs::png::{CompressionType, FilterType, PngEncoder}};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smol::{Timer, channel::{self, Receiver, Sender}, future};
use std::{
    collections::{HashMap, HashSet},
    fs,
    hash::{DefaultHasher, Hasher},
    io::{self, Write},
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, atomic::{AtomicUsize, Ordering}},
    time::{Duration, Instant, SystemTime},
};

/// The most that the pictures of all boards take on disk. Those that no board had for the longest go first.
const DISK_BYTES: u64 = 256 << 20;
/// The most that those of a board take in memory as it opens.
const BOARD_BYTES: usize = 128 << 20;
/// How long a tile looks the same before its picture is written, and how long after the last one.
const SETTLED: Duration = Duration::from_secs(2);
const AGAIN: Duration = Duration::from_secs(60);
/// How long a tile that never looks the same waits for its first.
const FIRST: Duration = Duration::from_secs(10);
/// How long a board that opens waits for its pictures.
const PATIENCE: Duration = Duration::from_millis(1500);

/// The picture of a tile's page.
#[derive(Clone)]
pub(super) struct Kept {
    pub(super) image: Arc<RenderImage>,
    pub(super) taken: Taken,
}

/// What a picture is of.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct Taken {
    /// Whether the tile is a browser tile.
    pub(super) browser: bool,
    /// What the page was laid out at, and how large the tile's body was at 100%.
    pub(super) size: [f64; 2],
    pub(super) body: [f64; 2],
    /// Pixels to a point at 100%. None: the page was used, and left like this.
    pub(super) scale: Option<f64>,
}

/// The first line of a file. The rest is a PNG.
#[derive(Deserialize, Serialize)]
struct Header {
    tile: String,
    taken: Taken,
    /// Tells pictures apart without reading them.
    pixels: u64,
}

/// The file of a tile. Its ID comes from the board's host, so it is no file name.
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct Name([u8; 16]);

impl Name {
    fn of(tile: &str) -> Self {
        Self(Sha256::digest(tile.as_bytes())[..16].try_into().expect("a digest has 32 bytes"))
    }

    fn at(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str().filter(|name| name.len() == 32 && name.is_ascii())?;
        let mut bytes = [0; 16];
        for (byte, digits) in bytes.iter_mut().zip(name.as_bytes().chunks(2)) {
            *byte = u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
        }
        Some(Self(bytes))
    }

    fn file(self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// The pictures on disk, and those on their way there. Without a directory it keeps none.
#[derive(Clone, Default)]
pub(super) struct Store(Option<Arc<Shared>>);

struct Shared {
    dir: PathBuf,
    most: u64,
    boards: Mutex<HashMap<u64, Board>>,
    wake: Sender<()>,
    /// Closes once everything is written.
    done: Receiver<()>,
}

#[derive(Default)]
struct Board {
    /// The tiles that may have a picture, once it is known which the board has.
    tiles: Option<HashSet<Name>>,
    /// The files of other tiles have yet to go.
    unswept: bool,
    files: HashMap<Name, Written>,
    waiting: HashMap<Name, Waiting>,
    reading: HashSet<Name>,
}

/// What is known of a file: which picture it has, and when this app wrote it or found that its tile
/// looks like it still.
struct Written {
    pixels: u64,
    at: Option<Instant>,
}

struct File {
    path: PathBuf,
    bytes: u64,
    at: SystemTime,
}

/// A picture that is not written yet.
struct Waiting {
    tile: String,
    kept: Kept,
    since: Instant,
    changed: Instant,
}

impl Waiting {
    /// When it is to be written, over `file`.
    fn due(&self, file: Option<&Written>) -> Instant {
        let settled = self.changed + SETTLED;
        match file {
            None => settled.min(self.since + FIRST),
            Some(Written { at, .. }) => at.map_or(settled, |at| settled.max(at + AGAIN)),
        }
    }
}

enum Work {
    /// Leaves only the files of these tiles.
    Sweep(u64, HashSet<Name>),
    Write(u64, Name, String, Kept),
}

/// Where the pictures of this user are. Other programs may empty it at any time.
pub(super) fn cache_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let dir = connect::absolute("LOCALAPPDATA")?.join("EaslDesktop");
    #[cfg(target_os = "macos")]
    let dir = connect::absolute("HOME")?.join("Library/Caches/EaslDesktop");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let dir = connect::absolute("XDG_CACHE_HOME").or_else(|| Some(connect::absolute("HOME")?.join(".cache")))?.join("easl-desktop");
    Some(dir.join("pictures"))
}

impl Store {
    pub(super) fn new(dir: PathBuf) -> Self {
        Self::with_limit(dir, DISK_BYTES)
    }

    fn with_limit(dir: PathBuf, most: u64) -> Self {
        let (wake, wakes) = channel::bounded(1);
        let (alive, done) = channel::bounded(1);
        let shared = Arc::new(Shared { dir, most, boards: Mutex::default(), wake, done });
        smol::spawn({
            let shared = shared.clone();
            async move {
                shared.write_all(wakes).await;
                drop(alive);
            }
        }).detach();
        Self(Some(shared))
    }

    /// Tells which `tiles` the board has. The pictures of others go, and without tiles all of them, for good.
    fn follow<'a>(&self, board: u64, tiles: impl Iterator<Item = &'a str>) {
        let Some(shared) = &self.0 else { return };
        let tiles: HashSet<_> = tiles.map(Name::of).collect();
        let mut boards = shared.boards();
        let board = boards.entry(board).or_default();
        if board.tiles.as_ref() == Some(&tiles) {
            return;
        }
        if board.tiles.as_ref().is_none_or(|before| !before.is_subset(&tiles)) {
            board.unswept = true;
            board.files.retain(|name, _| tiles.contains(name));
            board.waiting.retain(|name, _| tiles.contains(name));
        }
        board.tiles = Some(tiles);
        drop(boards);
        shared.wake();
    }

    /// Keeps the picture of `tile`, once it has looked like that for a while.
    pub(super) fn put(&self, board: u64, tile: &str, kept: Kept) {
        let Some(shared) = &self.0 else { return };
        let name = Name::of(tile);
        let mut boards = shared.boards();
        let Some(board) = boards.get_mut(&board).filter(|board| board.tiles.as_ref().is_some_and(|tiles| tiles.contains(&name))) else { return };
        let changed = Instant::now();
        if let Some(waiting) = board.waiting.get_mut(&name) {
            (waiting.kept, waiting.changed) = (kept, changed);
            return;
        }
        board.waiting.insert(name, Waiting { tile: tile.to_owned(), kept, since: changed, changed });
        drop(boards);
        shared.wake();
    }

    /// Whether there is a picture of `tile`.
    pub(super) fn has(&self, board: u64, tile: &str) -> bool {
        self.0.as_ref().is_some_and(|shared| {
            let (boards, name) = (shared.boards(), Name::of(tile));
            boards.get(&board).is_some_and(|board| board.files.contains_key(&name) || board.waiting.contains_key(&name))
        })
    }

    /// The picture of `tile`, if there is one and nobody reads it yet.
    pub(super) fn recall(&self, board: u64, tile: &str) -> Option<impl Future<Output = Option<Kept>> + Send + use<>> {
        let shared = self.0.clone()?;
        let name = Name::of(tile);
        {
            let mut boards = shared.boards();
            let board = boards.get_mut(&board)?;
            if !board.waiting.contains_key(&name) && !board.files.contains_key(&name) || !board.reading.insert(name) {
                return None;
            }
        }
        Some(smol::unblock(move || {
            let path = shared.folder(board).join(name.file());
            let kept = shared.load(board, name, &path).map(|(_, kept)| kept);
            if let Some(board) = shared.boards().get_mut(&board) {
                board.reading.remove(&name);
            }
            kept
        }))
    }

    /// The pictures of `board`, but for those tiles, as many as there is room for.
    pub(super) async fn read(self, board: u64, except: HashSet<String>) -> Vec<(String, Kept)> {
        let Some(shared) = self.0 else { return Vec::new() };
        let except: HashSet<_> = except.iter().map(|tile| Name::of(tile)).collect();
        let folder = shared.folder(board);
        let files = smol::unblock(move || {
            let mut files: Vec<_> = files(&folder).into_iter().filter_map(|file| Some((Name::at(&file.path)?, file))).collect();
            // What the user saw last is what they come back to.
            files.sort_unstable_by_key(|(_, file)| std::cmp::Reverse(file.at));
            files
        }).await;
        {
            let mut boards = shared.boards();
            let board = boards.entry(board).or_default();
            for (name, _) in files.iter().filter(|(name, _)| board.tiles.as_ref().is_none_or(|tiles| tiles.contains(name))) {
                board.files.entry(*name).or_insert(Written { pixels: 0, at: None });
            }
        }
        let files: Arc<[_]> = files.into_iter().filter(|(name, _)| !except.contains(name)).collect();
        let (next, bytes) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let readers = std::thread::available_parallelism().map_or(4, |cores| cores.get().min(8)).min(files.len());
        let readers: Vec<_> = (0..readers).map(|_| {
            let (shared, files, next, bytes) = (shared.clone(), files.clone(), next.clone(), bytes.clone());
            smol::unblock(move || {
                let mut read = Vec::new();
                while bytes.load(Ordering::Relaxed) < BOARD_BYTES
                    && let Some((name, file)) = files.get(next.fetch_add(1, Ordering::Relaxed))
                {
                    if let Some((tile, kept)) = shared.load(board, *name, &file.path) {
                        bytes.fetch_add(kept.image.as_bytes(0).map_or(0, <[u8]>::len), Ordering::Relaxed);
                        read.push((tile, kept));
                    }
                }
                read
            })
        }).collect();
        let mut pictures = Vec::with_capacity(files.len());
        for reader in readers {
            pictures.append(&mut reader.await);
        }
        pictures
    }

    /// Writes what waits, and resolves once that is done.
    pub(super) fn stop(&self) -> impl Future<Output = ()> + use<> {
        let shared = self.0.clone();
        async move {
            if let Some(shared) = shared {
                shared.wake.close();
                let _ = shared.done.recv().await;
            }
        }
    }
}

impl Shared {
    fn boards(&self) -> MutexGuard<'_, HashMap<u64, Board>> {
        self.boards.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake(&self) {
        let _ = self.wake.try_send(());
    }

    fn folder(&self, board: u64) -> PathBuf {
        self.dir.join(format!("{board:016x}"))
    }

    /// The picture of a tile, and the tile: the one that waits to be written, or else the file at `path`.
    fn load(&self, board: u64, name: Name, path: &Path) -> Option<(String, Kept)> {
        let waits = |boards: &HashMap<u64, Board>| {
            boards.get(&board)?.waiting.get(&name).map(|waiting| (waiting.tile.clone(), waiting.kept.clone()))
        };
        if let Some(waiting) = waits(&self.boards()) {
            return Some(waiting);
        }
        let read = fs::read(path).ok().and_then(|bytes| read(&bytes)).filter(|(header, _)| Name::of(&header.tile) == name);
        let mut boards = self.boards();
        let known = boards.get_mut(&board)?;
        let Some((header, image)) = read else {
            known.files.remove(&name);
            return None;
        };
        known.files.get_mut(&name)?.pixels = header.pixels;
        Some((header.tile, Kept { image, taken: header.taken }))
    }

    /// Writes the pictures as they settle, and all that is left once the app ends.
    async fn write_all(self: Arc<Self>, wakes: Receiver<()>) {
        loop {
            let last = wakes.is_closed();
            let (work, next) = self.due(last);
            if !work.is_empty() {
                let shared = self.clone();
                smol::unblock(move || shared.work(work)).await;
            } else if last {
                return;
            } else if let Some(next) = next {
                let _ = future::or(wakes.recv(), async {
                    Timer::at(next).await;
                    Ok(())
                }).await;
            } else {
                let _ = wakes.recv().await;
            }
        }
    }

    /// What is to be done now, or when there is something to do.
    fn due(&self, all: bool) -> (Vec<Work>, Option<Instant>) {
        let (now, mut work, mut next) = (Instant::now(), Vec::new(), None::<Instant>);
        for (&id, board) in self.boards().iter_mut() {
            if std::mem::take(&mut board.unswept) {
                work.extend(board.tiles.clone().map(|tiles| Work::Sweep(id, tiles)));
            }
            let Board { files, waiting, .. } = board;
            for (name, waiting) in waiting.extract_if(|name, waiting| {
                let due = waiting.due(files.get(name));
                if !all && due > now {
                    next = Some(next.map_or(due, |next| next.min(due)));
                }
                all || due <= now
            }) {
                work.push(Work::Write(id, name, waiting.tile, waiting.kept));
            }
        }
        (work, next)
    }

    fn work(&self, work: Vec<Work>) {
        let mut wrote = false;
        for work in work {
            let done = match work {
                Work::Sweep(board, tiles) => self.sweep(board, &tiles),
                Work::Write(board, name, tile, kept) => self.write(board, name, tile, &kept).map(|new| wrote |= new),
            };
            if let Err(error) = done {
                eprintln!("keep pictures: {error}");
            }
        }
        if wrote {
            self.trim();
        }
    }

    fn sweep(&self, board: u64, tiles: &HashSet<Name>) -> io::Result<()> {
        let folder = self.folder(board);
        for file in files(&folder) {
            if Name::at(&file.path).is_none_or(|name| !tiles.contains(&name)) {
                fs::remove_file(&file.path)?;
            }
        }
        // It stays if it still has files.
        let _ = fs::remove_dir(folder);
        Ok(())
    }

    /// Whether there is a new file now. One that has the same picture only counts as new.
    fn write(&self, board: u64, name: Name, tile: String, kept: &Kept) -> io::Result<bool> {
        let bytes = kept.image.as_bytes(0).unwrap_or_default();
        let pixels = {
            let mut hasher = DefaultHasher::new();
            hasher.write(bytes);
            hasher.write(format!("{:?}", kept.taken).as_bytes());
            hasher.finish()
        };
        let folder = self.folder(board);
        let path = folder.join(name.file());
        let same = self.boards().get(&board).and_then(|board| board.files.get(&name)).is_some_and(|file| file.pixels == pixels);
        let touched = same && fs::File::options().append(true).open(&path).is_ok_and(|file| file.set_modified(SystemTime::now()).is_ok());
        if !touched {
            let mut file = serde_json::to_vec(&Header { tile, taken: kept.taken, pixels })?;
            file.push(b'\n');
            encode(&kept.image, &mut file)?;
            private(&self.dir)?;
            private(&folder)?;
            // A picture that a crash cuts short is not read, so nothing waits for the disk.
            let whole = folder.join(format!(".{}", std::process::id()));
            let written = connect::private_write_options().create(true).truncate(true).open(&whole).and_then(|mut new| new.write_all(&file))
                .and_then(|()| fs::rename(&whole, &path));
            if let Err(error) = written {
                let _ = fs::remove_file(whole);
                return Err(error);
            }
        }
        if let Some(board) = self.boards().get_mut(&board) {
            if board.tiles.as_ref().is_some_and(|tiles| tiles.contains(&name)) {
                board.files.insert(name, Written { pixels, at: Some(Instant::now()) });
            } else {
                board.unswept = true;
            }
        }
        Ok(!touched)
    }

    /// Makes room for what was written.
    fn trim(&self) {
        let folders = fs::read_dir(&self.dir).into_iter().flatten().flatten().map(|folder| folder.path());
        let mut all: Vec<_> = folders.flat_map(|folder| files(&folder)).collect();
        let mut bytes: u64 = all.iter().map(|file| file.bytes).sum();
        if bytes <= self.most {
            return;
        }
        all.sort_unstable_by_key(|file| file.at);
        for File { path, bytes: freed, .. } in all {
            if bytes <= self.most {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                bytes -= freed;
                let folder = path.parent().and_then(Path::file_name).and_then(|name| u64::from_str_radix(name.to_str()?, 16).ok());
                if let Some((name, board)) = Name::at(&path).zip(folder)
                    && let Some(board) = self.boards().get_mut(&board)
                {
                    board.files.remove(&name);
                }
                let _ = path.parent().map(fs::remove_dir);
            }
        }
    }
}

fn files(folder: &Path) -> Vec<File> {
    fs::read_dir(folder).into_iter().flatten().flatten()
        .filter_map(|entry| {
            let about = entry.metadata().ok().filter(fs::Metadata::is_file)?;
            Some(File { path: entry.path(), bytes: about.len(), at: about.modified().ok()? })
        })
        .collect()
}

/// What the viewer has of them.
#[derive(Default)]
pub(super) struct Pictures {
    store: Store,
    /// The board whose pictures are read now or were last. It closes once the tiles have them.
    opening: Option<(u64, Receiver<()>)>,
}

impl Viewer {
    /// Keeps pictures in `dir` from now on.
    pub(super) fn keep_pictures(&mut self, dir: PathBuf) {
        let store = Store::new(dir);
        (self.web.store, self.browsers.store) = (store.clone(), store.clone());
        self.pictures.store = store;
    }

    /// Tells which tiles of the board can have a picture.
    pub(super) fn follow_pictures(&self) {
        let Some((scene, board)) = self.scene.as_ref().zip(self.web.board()) else { return };
        let none = settings::get().no_pictures.iter().any(|folder| Path::new(&scene.root).starts_with(folder));
        self.pictures.store.follow(board, scene.on_board().filter(|object| !none && pictured(object)).map(|object| object.id.as_str()));
    }

    /// Has the pictures of the board `id` on the link read, so that it opens with them.
    pub(super) fn read_pictures(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = self.web.link.clone().filter(|_| self.pictures.store.0.is_some()) else { return };
        let board = BoardKey::new(link, id.to_owned()).viewport_id();
        if self.web.board() == Some(board) || self.pictures.opening.as_ref().is_some_and(|(opening, _)| *opening == board) {
            return;
        }
        let (done, read) = channel::bounded(1);
        self.pictures.opening = Some((board, read));
        let shown = self.web.pictures_of(board).chain(self.browsers.pictures_of(board)).map(str::to_owned).collect();
        let reading = self.pictures.store.clone().read(board, shown);
        cx.spawn_in(window, async move |viewer, cx| {
            let pictures = reading.await;
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                viewer.restore_pictures(board, pictures, window);
                cx.notify();
            });
            drop(done);
        }).detach();
    }

    pub(super) fn restore_pictures(&mut self, board: u64, pictures: Vec<(String, Kept)>, window: &mut Window) {
        let (pages, stills) = pictures.into_iter().partition(|(_, kept)| kept.taken.browser);
        self.browsers.restore(board, pages);
        self.web.restore(board, stills, window);
    }

    /// What `update` waits for: a board opens with its pictures.
    pub(super) fn pictures_first(
        &mut self, update: &BoardUpdate, window: &mut Window, cx: &mut Context<Self>,
    ) -> Option<impl Future<Output = ()> + use<>> {
        let (id, opens) = match update {
            BoardUpdate::Selected(Some(board)) => (&board.id, false),
            BoardUpdate::Sample(scene) => (&scene.board, true),
            _ => return None,
        };
        self.read_pictures(id, window, cx);
        let (board, read) = self.pictures.opening.as_ref().filter(|(_, read)| opens && !read.is_closed())?;
        if self.web.board() == Some(*board) {
            return None;
        }
        let read = read.clone();
        Some(async move {
            let _ = within(PATIENCE, read.recv()).await;
        })
    }
}

fn pictured(object: &BoardObject) -> bool {
    rendered(&object.kind) || object.kind == Kind::Browser
}

/// Makes `dir` this user's alone.
fn private(dir: &Path) -> io::Result<()> {
    let mut make = fs::DirBuilder::new();
    make.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        make.mode(0o700).create(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    make.create(dir)
}

fn read(file: &[u8]) -> Option<(Header, Arc<RenderImage>)> {
    let (header, picture) = file.split_at(file.iter().position(|&byte| byte == b'\n')?);
    let header: Header = serde_json::from_slice(header).ok()?;
    // Places on the page are found in its picture by its size.
    header.taken.size.iter().all(|side| side.is_finite() && *side > 0.).then_some(())?;
    Some((header, decoded(&picture[1..], ImageFormat::Png, PIXELS)?))
}

fn encode(image: &RenderImage, file: &mut Vec<u8>) -> io::Result<()> {
    let size = image.size(0);
    let bytes = image.as_bytes(0).unwrap_or_default().as_chunks::<4>().0;
    let mut pixels = Vec::with_capacity(bytes.len() * 3);
    for &[b, g, r, _] in bytes {
        pixels.extend_from_slice(&[r, g, b]);
    }
    PngEncoder::new_with_quality(file, CompressionType::Fast, FilterType::Adaptive)
        .write_image(&pixels, size.width.0 as u32, size.height.0 as u32, ExtendedColorType::Rgb8)
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: u64 = 1;
    const THERE: u64 = 2;

    fn picture(shade: u8) -> Kept {
        let pixels = image::RgbaImage::from_fn(40, 30, |x, y| image::Rgba([shade, x as u8, y as u8, 255]));
        let taken = Taken { browser: false, size: [40., 30.], body: [40., 30.], scale: Some(1.) };
        Kept { image: Arc::new(RenderImage::new([image::Frame::new(pixels)])), taken }
    }

    fn shades(store: &Store, board: u64) -> Vec<(String, u8)> {
        let mut shades: Vec<_> = smol::block_on(store.clone().read(board, HashSet::new())).into_iter()
            .map(|(tile, kept)| {
                assert_eq!((kept.taken, kept.image.as_bytes(0).unwrap()[1..4].to_vec()), (picture(0).taken, vec![0, 0, 255]));
                (tile, kept.image.as_bytes(0).unwrap()[0])
            })
            .collect();
        shades.sort();
        shades
    }

    fn file(store: &Store, board: u64, tile: &str) -> PathBuf {
        store.0.as_ref().unwrap().folder(board).join(Name::of(tile).file())
    }

    #[test]
    fn a_board_that_opens_again_has_its_own_pictures_and_only_of_the_tiles_it_still_has() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().join("cache/pictures");
        let store = Store::new(dir.clone());
        store.put(HERE, "obj_a", picture(9));
        store.follow(HERE, ["obj_a", "obj_b"].into_iter());
        store.follow(THERE, ["obj_a"].into_iter());
        for (board, tile, shade) in [(HERE, "obj_a", 1), (HERE, "obj_b", 2), (THERE, "obj_a", 3), (HERE, "obj_gone", 4), (HERE, "obj_a", 5)] {
            store.put(board, tile, picture(shade));
        }
        smol::block_on(store.stop());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = file(&store, HERE, "obj_a");
            let modes = [&path, path.parent().unwrap(), &dir].map(|path| fs::metadata(path).unwrap().permissions().mode() & 0o777);
            assert_eq!(modes, [0o600, 0o700, 0o700]);
        }

        let store = Store::new(dir.clone());
        assert_eq!(shades(&store, HERE), [("obj_a".to_owned(), 5), ("obj_b".to_owned(), 2)]);
        assert_eq!(shades(&store, THERE), [("obj_a".to_owned(), 3)]);
        // One tile went while the app was closed, and one board keeps none any more.
        store.follow(HERE, ["obj_b"].into_iter());
        store.follow(THERE, [].into_iter());
        store.put(THERE, "obj_a", picture(6));
        assert!(!store.has(HERE, "obj_a") && store.recall(HERE, "obj_a").is_none() && store.has(HERE, "obj_b"));
        smol::block_on(store.stop());
        assert!(!file(&store, HERE, "obj_a").exists() && !file(&store, THERE, "obj_a").parent().unwrap().exists());
        assert_eq!(shades(&Store::new(dir), HERE), [("obj_b".to_owned(), 2)]);
    }

    #[test]
    fn a_picture_that_a_crash_cut_short_is_not_shown() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_owned());
        store.follow(HERE, ["obj_a"].into_iter());
        store.put(HERE, "obj_a", picture(1));
        smol::block_on(store.stop());
        let path = file(&store, HERE, "obj_a");
        let whole = fs::read(&path).unwrap();
        fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        let store = Store::new(dir.path().to_owned());
        assert_eq!(shades(&store, HERE), []);
        assert!(!store.has(HERE, "obj_a"), "it would be read in every frame");
    }

    #[test]
    fn a_picture_of_a_page_without_a_size_is_not_shown() {
        for size in [[-40., 30.], [40., 0.]] {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::new(dir.path().to_owned());
            store.follow(HERE, ["obj_a"].into_iter());
            let mut kept = picture(1);
            kept.taken.size = size;
            store.put(HERE, "obj_a", kept);
            smol::block_on(store.stop());
            let store = Store::new(dir.path().to_owned());
            assert_eq!(shades(&store, HERE), [], "{size:?}");
        }
    }

    #[test]
    fn the_pictures_that_no_board_had_for_the_longest_make_room() {
        let dir = tempfile::tempdir().unwrap();
        let tiles = ["obj_a", "obj_b", "obj_c", "obj_d"];
        let store = Store::new(dir.path().to_owned());
        store.follow(HERE, tiles.into_iter());
        for (shade, tile) in tiles.into_iter().take(3).enumerate() {
            store.put(HERE, tile, picture(shade as u8));
        }
        smol::block_on(store.stop());
        let old = |tile, hours: u64| {
            let file = fs::File::options().append(true).open(file(&store, HERE, tile)).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(3600 * hours)).unwrap();
            file.metadata().unwrap().len()
        };
        let bytes = [old("obj_a", 3), old("obj_b", 2), old("obj_c", 1)];

        let store = Store::with_limit(dir.path().to_owned(), bytes.iter().sum::<u64>() + 8);
        assert_eq!(shades(&store, HERE).len(), 3);
        store.follow(HERE, tiles.into_iter());
        // The first looks like it did, which is no reason to write it, but one not to lose it.
        store.put(HERE, "obj_a", picture(0));
        store.put(HERE, "obj_d", picture(7));
        smol::block_on(store.stop());
        assert_eq!(shades(&Store::new(dir.path().to_owned()), HERE).into_iter().map(|(tile, _)| tile).collect::<Vec<_>>(), ["obj_a", "obj_c", "obj_d"]);
    }

    /// A page that draws something new every second is written once, and then as the user leaves it.
    #[test]
    fn a_page_that_never_rests_does_not_wear_the_disk() {
        let start = Instant::now();
        let at = |seconds: f64| start + Duration::from_secs_f64(seconds);
        let waits = |since: f64, changed: f64| Waiting { tile: "obj_a".into(), kept: picture(1), since: at(since), changed: at(changed) };
        assert_eq!(waits(0., 0.).due(None), at(2.));
        assert_eq!(waits(0., 9.).due(None), at(10.), "a tile without any waits for ever");
        let written = |seconds: f64| Written { pixels: 0, at: Some(at(seconds)) };
        assert_eq!(waits(11., 20.).due(Some(&written(10.))), at(70.));
        assert_eq!(waits(11., 100.).due(Some(&written(10.))), at(102.));
        assert_eq!(waits(1., 5.).due(Some(&Written { pixels: 0, at: None })), at(7.), "one of an earlier run says nothing of this one");
    }
}
