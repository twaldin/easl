package store

import (
	"bytes"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io/fs"
	"log"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/twaldin/easl/easld/internal/metrics"
	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/swiftjson"
)

// DefaultDebounce is how long a board's changes wait before they are written (BoardStore).
const DefaultDebounce = 500 * time.Millisecond

// Store persists boards as `<dir>/<id>.json`: one per git repository (its common git
// directory), one per directory outside git. Saves are debounced; Flush writes what is pending.
type Store struct {
	Dir      string
	debounce time.Duration
	// lock guards the boards a snapshot function reads; timers take it to snapshot.
	lock sync.Locker
	// taken numbers snapshots in the order they are taken (always under lock), so a save that
	// lost a race to a newer one is dropped instead of renamed over it.
	taken atomic.Uint64

	mu       sync.Mutex
	pending  map[string]*pendingSave
	inFlight int        // debounced saves that left pending but haven't written yet
	idle     *sync.Cond // on mu; signalled when inFlight drops to 0

	writeMu sync.Mutex
	written map[string]uint64 // per board, the number of the snapshot on disk

	// loaded is the boards currently open, guarded by lock. Moving one would let its
	// next save bring back the file we moved.
	loaded map[string]bool
}

// pendingSave is a board's save waiting for its timer, by the board's id, or its routing's, by
// routesPath.
type pendingSave struct {
	timer *time.Timer
	write func()
}

// New opens (and creates) a store directory. lock is held while a debounced save takes its
// snapshot: the lock the boards are changed under. Temporary files a crashed save left behind,
// in the store (a board's), in BackupFolder (a ledger staged or a pending run written there) or in
// routesFolder (a routing's), are removed, and no other file (isSaveTemp): one easld at a time uses
// a home (its instance lock), so none is being written. The two folders are looked in only when
// they are folders, not symbolic links to one: easld removes nothing wherever such a link points.
func New(dir string, debounce time.Duration, lock sync.Locker) *Store {
	_ = os.MkdirAll(dir, 0o755)
	for _, name := range []string{"", BackupFolder, routesFolder} {
		folder := filepath.Join(dir, name)
		if name != "" && !isFolder(folder) {
			continue
		}
		entries, err := os.ReadDir(folder)
		if err != nil {
			log.Printf("easld: can't list %s for startup temp cleanup: %v", folder, err)
			continue
		}
		for _, e := range entries {
			if e.Type().IsRegular() && isSaveTemp(e.Name(), name) {
				path := filepath.Join(folder, e.Name())
				if err := remove(path); err != nil && !errors.Is(err, fs.ErrNotExist) {
					log.Printf("easld: can't remove startup temp file %s: %v", path, err)
				}
			}
		}
	}
	s := &Store{Dir: dir, debounce: debounce, lock: lock, pending: map[string]*pendingSave{}, written: map[string]uint64{}, loaded: map[string]bool{}}
	s.idle = sync.NewCond(&s.mu)
	return s
}

// Path is the board file of id.
func (s *Store) Path(id string) string { return filepath.Join(s.Dir, id+".json") }

// Unreadable is a board file easld must not open: it doesn't decode, or it is in a newer format
// than Format. The app's `try?` decode would start such a board empty and overwrite the file on
// its first save; easld leaves it alone instead, so a board a newer app wrote is never lost.
type Unreadable struct {
	Path   string
	Format int // the file's format when it is newer than Format, else 0
	Err    error
	data   []byte // complete bytes of a file we read but could not load
}

func (e *Unreadable) Error() string {
	if e.Format > 0 {
		return fmt.Sprintf("board file %s is format %d, newer than the %d this easld reads; it is left as it is", e.Path, e.Format, Format)
	}
	return fmt.Sprintf("board file %s can't be read (%v); it is left as it is", e.Path, e.Err)
}

type boardFileVersion struct {
	entry, target fileStamp
}

func (v boardFileVersion) matches(path string) bool {
	entry, err := stampAt(path, false)
	if err != nil || entry != v.entry {
		return false
	}
	if v.entry == v.target {
		return true
	}
	target, err := stampAt(path, true)
	return err == nil && target == v.target
}

// openBoardFile follows symlinks to regular files without waiting on a FIFO.
func openBoardFile(path string, version *boardFileVersion) (*os.File, fs.FileInfo, error) {
	if version != nil {
		entry, err := stampAt(path, false)
		if err != nil {
			return nil, nil, err
		}
		version.entry = entry
	}
	f, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NONBLOCK, 0)
	if err != nil {
		if errors.Is(err, fs.ErrNotExist) {
			// Open also reports ENOENT when the name is a dangling symlink.
			if _, lerr := os.Lstat(path); lerr == nil {
				return nil, nil, errNotRegular
			} else {
				return nil, nil, lerr
			}
		}
		return nil, nil, err
	}
	info, err := f.Stat()
	if err == nil && !info.Mode().IsRegular() {
		err = errNotRegular
	}
	if err == nil && version != nil {
		version.target, err = stampOf(f)
	}
	if err != nil {
		f.Close()
		return nil, nil, err
	}
	return f, info, nil
}

func readBoardFile(path string, version *boardFileVersion) ([]byte, error) {
	f, info, err := openBoardFile(path, version)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	var data bytes.Buffer
	data.Grow(int(min(info.Size(), 1<<30)) + bytes.MinRead)
	if _, err := data.ReadFrom(f); err != nil {
		return nil, err
	}
	if version != nil && !version.matches(path) {
		return nil, errors.New("file changed while being read")
	}
	return data.Bytes(), nil
}

// Read decodes a stored board: nil and no error when there is none, an *Unreadable error when
// there is one easld can't open, a file that isn't a regular file (readBoardFile) too, or one
// holding another board than id: a board opened from it would be that board, which no call
// naming it finds open.
func (s *Store) Read(id string) (*Snapshot, error) {
	snap, _, err := s.read(id, nil)
	return snap, err
}

// read is Read, and the bytes of the file the board was read from.
func (s *Store) read(id string, version *boardFileVersion) (*Snapshot, []byte, error) {
	path := s.Path(id)
	data, err := readBoardFile(path, version)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, nil, nil
	}
	if err != nil {
		return nil, nil, &Unreadable{Path: path, Err: err}
	}
	snap, err := decodeStoredBoard(path, data)
	if err != nil {
		return nil, nil, err
	}
	if snap.ID != id {
		return nil, nil, &Unreadable{Path: path, Err: fmt.Errorf("it holds board %s, not board %s", snap.ID, id), data: data}
	}
	return snap, data, nil
}

func decodeStoredBoard(path string, data []byte) (*Snapshot, error) {
	snap, err := DecodeSnapshot(data)
	if err != nil {
		return nil, &Unreadable{Path: path, Err: err, data: data}
	}
	if snap.Format != nil && *snap.Format > Format {
		return nil, &Unreadable{Path: path, Format: *snap.Format, data: data}
	}
	return snap, nil
}

// ScheduleSave writes the board `debounce` after its last change. snapshot is called with the
// store's lock held; nil abandons a save whose board has since closed.
func (s *Store) ScheduleSave(id string, snapshot func() *Snapshot) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if p, ok := s.pending[id]; ok {
		p.timer.Stop()
	}
	s.schedule(id, s.debounce, func() { s.saveNow(snapshot) })
}

// schedule has write run once delay has passed, or as the store is flushed. mu must be held.
func (s *Store) schedule(key string, delay time.Duration, write func()) {
	p := &pendingSave{write: write}
	p.timer = time.AfterFunc(delay, func() {
		s.mu.Lock()
		if s.pending[key] != p {
			s.mu.Unlock()
			return
		}
		delete(s.pending, key)
		s.inFlight++
		s.mu.Unlock()
		defer s.landed()
		p.write()
	})
	s.pending[key] = p
}

func (s *Store) landed() {
	s.mu.Lock()
	s.inFlight--
	if s.inFlight == 0 {
		s.idle.Broadcast()
	}
	s.mu.Unlock()
}

// saveNow snapshots under the store's lock and writes the snapshot.
func (s *Store) saveNow(snapshot func() *Snapshot) {
	s.lock.Lock()
	snap := snapshot()
	if snap == nil {
		s.lock.Unlock()
		return
	}
	n := s.taken.Add(1)
	s.lock.Unlock()
	_ = s.save(snap, n)
}

// Cancel drops a pending save of id (the caller is about to save it itself).
func (s *Store) Cancel(id string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if p, ok := s.pending[id]; ok {
		p.timer.Stop()
		delete(s.pending, id)
	}
}

// MarkClosed lets later opens adopt a board that no longer has a live writer. The caller holds lock.
func (s *Store) MarkClosed(id string) {
	delete(s.loaded, id)
}

// Write saves a snapshot now, atomically (BoardStore.save). The caller holds the store's lock,
// which snap was taken under. A snapshot that can't be encoded (NaN or infinity) leaves the
// file as it was, as the app's save does when JSONEncoder throws.
func (s *Store) Write(snap *Snapshot) error {
	return s.save(snap, s.taken.Add(1))
}

// save writes snapshot number n of its board unless a later one is on disk already.
func (s *Store) save(snap *Snapshot, n uint64) error {
	start := time.Now()
	data, err := snap.Encode()
	if err != nil {
		return err
	}
	metrics.Shared.Record("save.encode", metrics.Since(start), 0)
	return s.saveData(snap.ID, data, n, nil)
}

// saveData writes snapshot number n unless a later one is on disk already. If provided, check
// validates the destination after staging, immediately before replacement.
func (s *Store) saveData(id string, data []byte, n uint64, check func() error) error {
	s.writeMu.Lock()
	defer s.writeMu.Unlock()
	if n <= s.written[id] {
		return nil
	}
	start := time.Now()
	path := s.Path(id)
	tmp, err := stageAtomic(path, data, 0o666)
	if err != nil {
		return err
	}
	if check != nil {
		if err := check(); err != nil {
			os.Remove(tmp)
			return err
		}
	}
	if err := replaceStaged(tmp, path); err != nil {
		return err
	}
	metrics.Shared.Record("save.write", metrics.Since(start), len(data))
	s.written[id] = n
	return nil
}

// create is saveData of a board whose file the store doesn't hold: data staged as writeAtomic
// stages it, then linked to the board's file, which never replaces a file there (a board restored
// since easld looked for one), and fails, that file left as it is. written is whether the board's
// file holds data: once it does, the staged file's name is removed, and a removal that fails is
// the error, the board written (its next start removes the staged file, isSaveTemp).
func (s *Store) create(id string, data []byte, n uint64) (written bool, err error) {
	s.writeMu.Lock()
	defer s.writeMu.Unlock()
	path := s.Path(id)
	tmp, err := stageAtomic(path, data, 0o666)
	if err != nil {
		return false, err
	}
	err = link(tmp, path)
	removed := remove(tmp)
	if errors.Is(err, fs.ErrExist) {
		err = fmt.Errorf("board %s's own file %s was made since the opening looked for it: easld leaves it as it is, and writes nothing in its place", id, path)
	}
	if err != nil {
		if removed != nil {
			err = errors.Join(err, fmt.Errorf("the file the board was staged in, %s, can't be removed (%w)", tmp, removed))
		}
		return false, err
	}
	s.written[id] = max(s.written[id], n)
	if removed != nil {
		return true, fmt.Errorf("board %s's own file %s is written, but the file it was staged in, %s, can't be removed (%w); easld removes it as it next starts", id, path, tmp, removed)
	}
	return true, nil
}

// Flush writes every pending save now and waits for saves already under way (shutdown). It
// takes the store's lock to snapshot, so the caller must not hold it.
func (s *Store) Flush() {
	s.mu.Lock()
	pending := s.pending
	s.pending = map[string]*pendingSave{}
	s.mu.Unlock()
	ids := make([]string, 0, len(pending))
	for id, p := range pending {
		p.timer.Stop()
		ids = append(ids, id)
	}
	sort.Strings(ids)
	for _, id := range ids {
		pending[id].write()
	}
	s.mu.Lock()
	for s.inFlight > 0 {
		s.idle.Wait()
	}
	s.mu.Unlock()
}

// writeAtomic replaces path with data as Data.write(options: .atomic) does: a temporary file
// beside it (mode 0666 less the umask, as Foundation creates it), synced, then renamed over.
func writeAtomic(path string, data []byte) error {
	tmp, err := stageAtomic(path, data, 0o666)
	if err != nil {
		return err
	}
	return replaceStaged(tmp, path)
}

// stageAtomic is writeAtomic up to its rename: data in a temporary file beside path, synced; the
// file's name. One that fails leaves nothing behind.
func stageAtomic(path string, data []byte, mode fs.FileMode) (string, error) {
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return "", err
	}
	var tmp *os.File
	for {
		var suffix [tempDigits / 2]byte
		rand.Read(suffix[:])
		name := filepath.Join(filepath.Dir(path), saveTempPrefix(filepath.Base(path))+hex.EncodeToString(suffix[:]))
		f, err := os.OpenFile(name, os.O_WRONLY|os.O_CREATE|os.O_EXCL, mode)
		if errors.Is(err, fs.ErrExist) {
			continue
		}
		if err != nil {
			return "", err
		}
		tmp = f
		break
	}
	_, err := tmp.Write(data)
	if err == nil {
		err = fsync(tmp)
	}
	if closeErr := tmp.Close(); err == nil {
		err = closeErr
	}
	if err != nil {
		os.Remove(tmp.Name())
		return "", err
	}
	return tmp.Name(), nil
}

// replaceStaged renames tmp, a file stageAtomic staged, over path; tmp is removed if that fails.
func replaceStaged(tmp, path string) error {
	err := rename(tmp, path)
	if err != nil {
		os.Remove(tmp)
	}
	return err
}

// syncDir makes what was renamed, linked or unlinked in dir durable: a rename that must land
// before a file moves (a pending run's) is on disk when the move starts, and a file's link into
// BackupFolder before the file leaves the store.
func syncDir(dir string) error {
	f, err := os.Open(dir)
	if err != nil {
		return err
	}
	err = fsync(f)
	if closeErr := f.Close(); err == nil {
		err = closeErr
	}
	return err
}

// rename is os.Rename, for every file the store puts in place (replaceStaged), link os.Link, for
// every file it moves or puts in place without replacing another (Store.move, Store.create),
// remove os.Remove, for the file a board's own file was staged in once it is linked into place
// (Store.create), stale pending runs and startup cleanup, and fsync (*os.File).Sync, for files
// and directories: a test fails one as a file system can (EBUSY on a mount point, EIO
// from a disk, EACCES). openFile is os.OpenFile, for every file the store reads through no
// symbolic link (openRegular): a test changes the store as one opens, as another process can.
var (
	rename   = os.Rename
	link     = os.Link
	remove   = os.Remove
	fsync    = (*os.File).Sync
	openFile = os.OpenFile
)

// tempDigits is how many lowercase hex digits (random) end the name of a save's temporary file.
const tempDigits = 12

// saveTempPrefix starts the name of a save's temporary file for the file named base; tempDigits
// lowercase hex digits end it.
func saveTempPrefix(base string) string { return "." + base + ".tmp-" }

// stagedBase is the name of the file a save's temporary file named name was made for: name is
// saveTempPrefix of it and tempDigits lowercase hex digits, exactly, or ok is false.
func stagedBase(name string) (base string, ok bool) {
	end := len(name) - tempDigits - len(".tmp-")
	if end < 2 || name[0] != '.' || name[end:end+len(".tmp-")] != ".tmp-" {
		return "", false
	}
	for _, c := range name[end+len(".tmp-"):] {
		if (c < '0' || c > '9') && (c < 'a' || c > 'f') {
			return "", false
		}
	}
	return name[1:end], true
}

// isSaveTemp is whether name, a file in the store (folder "") or in its folder BackupFolder or
// routesFolder, is a temporary file a save makes there (stagedBase): of a board's file, `<id>.json`,
// in the store; of LedgerFile or of a pending run, `<id>.pending.json`, in BackupFolder; of a
// routing, `<id>`, in routesFolder; id a board id as easld gives one (isBoardID).
func isSaveTemp(name, folder string) bool {
	base, ok := stagedBase(name)
	if !ok {
		return false
	}
	suffix := ".json"
	switch folder {
	case BackupFolder:
		if base == LedgerFile {
			return true
		}
		suffix = pendingSuffix
	case routesFolder:
		suffix = ""
	}
	id, ok := strings.CutSuffix(base, suffix)
	return ok && isBoardID(id)
}

// Stored is a board as stored on disk, whether or not it is open (BoardStore.Stored).
type Stored struct {
	ID          string
	Root        string
	Archived    bool
	UpdatedAt   *time.Time
	ObjectCount int
	Repo        string // "" outside git
	Worktrees   []WorktreeInfo
	HasRepo     bool
}

// List is every board the store's readable files hold, one for each (listBoards), sorted by id.
func (s *Store) List() []Stored {
	out := listBoards(s, func(snap *Snapshot, e fs.DirEntry) Stored {
		entry := Stored{ID: snap.ID, Root: snap.Root, Archived: !IsDirectory(snap.Root), ObjectCount: len(snap.Objects)}
		if info, err := e.Info(); err == nil {
			t := info.ModTime()
			entry.UpdatedAt = &t
		}
		if snap.Repo != nil {
			objects := map[string]model.Object{}
			for _, o := range snap.Objects {
				if _, dup := objects[o.ID]; !dup {
					objects[o.ID] = o
				}
			}
			entry.Repo = snap.Repo.CommonDir
			entry.HasRepo = true
			entry.Worktrees = snap.Repo.WorktreeList(objects)
		}
		return entry
	})
	sort.SliceStable(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	return out
}

// Snapshots is every board the store's readable files hold as it decodes, sorted by id: the
// boards List lists, with their objects.
func (s *Store) Snapshots() []*Snapshot {
	out := listBoards(s, func(snap *Snapshot, _ fs.DirEntry) *Snapshot { return snap })
	sort.SliceStable(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	return out
}

// listBoards is f of each readable board and the file that holds it. An unreadable canonical
// entry suppresses alternate copies. Noncanonical files may use the app's encoding and trailing
// commas (appJSON); the canonical name follows Read's validation. IDs are grouped as Swift
// compares them (swiftString), with a readable canonical entry preferred over another spelling.
func listBoards[T any](s *Store, f func(*Snapshot, fs.DirEntry) T) []T {
	type found struct {
		v   T
		id  string
		own bool
	}
	var all []found
	at := map[string]int{}
	// The ids, as Swift's `==` holds them, of the files named for a board that hold none easld reads
	// as it.
	unreadable := map[string]bool{}
	entries, _ := os.ReadDir(s.Dir)
	for _, e := range entries {
		name, board := strings.CutSuffix(e.Name(), ".json")
		if !board {
			continue
		}
		path := filepath.Join(s.Dir, e.Name())
		data, err := readBoardFile(path, nil)
		if errors.Is(err, fs.ErrNotExist) {
			continue
		}
		var snap *Snapshot
		if err == nil {
			snap, err = decodeStoredBoard(path, data)
			if err != nil {
				if text, appErr := appJSON(data); appErr == nil {
					if alt, appErr := decodeStoredBoard(path, text); appErr == nil && !sameString(name, alt.ID) {
						snap, err = alt, nil
					}
				}
			}
		}
		if err != nil || !sameString(name, snap.ID) {
			unreadable[swiftString(name)] = true
		}
		if err != nil {
			continue
		}
		own := sameString(name, snap.ID)
		id := swiftString(snap.ID)
		if i, seen := at[id]; !seen {
			at[id] = len(all)
			all = append(all, found{f(snap, e), id, own})
		} else if own && !all[i].own {
			all[i] = found{f(snap, e), id, true}
		}
	}
	out := make([]T, 0, len(all))
	for _, b := range all {
		if b.own || !unreadable[b.id] {
			out = append(out, b.v)
		}
	}
	return out
}

// Export writes a human-readable snapshot (BoardStore.export): the tray, attention markers,
// agents' answers, lifecycle seqs, repo record, undelivered messages and pending relaunches left
// out; pretty-printed with sorted keys and unescaped slashes, ending in a newline.
func Export(snap Snapshot, path string) error {
	snap.Tray, snap.HasTray = nil, false
	snap.Attention = nil
	snap.FinalAnswers = nil
	snap.TurnErrors = nil
	snap.LifecycleSeq = nil
	snap.Repo = nil
	snap.Messages = nil
	snap.HTMLMessages = nil
	snap.RelaunchedAgents, snap.ExitedAgents = nil, nil
	snap.Unknown = nil // the app's export writes BoardSnapshot's own keys
	data, err := swiftjson.Encode(snap.JSON(), true, false)
	if err != nil {
		return err
	}
	data = append(data, '\n')
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	return writeAtomic(path, data)
}

// HashedID is `brd_` + 20 hex digits of SHA-256 of identity.
func HashedID(identity string) string {
	sum := sha256.Sum256([]byte(identity))
	return "brd_" + hex.EncodeToString(sum[:])[:20]
}

// isBoardID is whether id is a board id as HashedID gives every board easld opens: `brd_` and 20
// lowercase hex digits.
func isBoardID(id string) bool {
	digits, ok := strings.CutPrefix(id, "brd_")
	return ok && len(digits) == 20 && strings.Trim(digits, "0123456789abcdef") == ""
}

// RepoID is the board id of a repository: its common git directory.
func RepoID(commonDir string) string { return HashedID(commonDir) }

// PathID is the board id of a directory outside git: its path.
func PathID(root string) string { return HashedID(Standardized(root)) }

// Identify is the board a directory opens: its repository's (RepoID), with the worktree it is
// in, when it is in git; else its own (PathID), with no worktree.
func Identify(root string) (id string, worktree *Worktree) {
	if worktree = Containing(root); worktree != nil {
		return RepoID(worktree.CommonDir), worktree
	}
	return PathID(root), nil
}

// WorktreeInfo is a worktree as board.list and board.open report it.
type WorktreeInfo struct {
	Path   string
	Branch *string
	Live   bool
	Main   bool
	Region string
}

func (w WorktreeInfo) JSON() map[string]any {
	m := map[string]any{"path": w.Path, "live": w.Live, "main": w.Main}
	if w.Branch != nil {
		m["branch"] = *w.Branch
	}
	if w.Region != "" {
		m["region"] = w.Region
	}
	return m
}

func branchPtr(w Worktree) *string {
	if b, ok := w.Branch(); ok {
		return &b
	}
	return nil
}

func sameBranch(a, b *string) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return *a == *b
}

// WorktreeList is the worktrees to report: the repository's live ones (main checkout first)
// and every recorded one, without repeats; a record's region must exist among objects.
func (r RepoRecord) WorktreeList(objects map[string]model.Object) []WorktreeInfo {
	var list []WorktreeInfo
	for _, w := range Worktrees(r.CommonDir) {
		path := Normalized(w.Toplevel)
		branch := branchPtr(w)
		list = append(list, WorktreeInfo{Path: path, Branch: branch, Live: true, Main: w.IsMain(), Region: r.Region(branch, path, objects)})
	}
	for _, rec := range r.Worktrees {
		seen := false
		for _, l := range list {
			if l.Path == rec.Path && (sameBranch(l.Branch, rec.Branch) || (l.Live && rec.Branch == nil)) {
				seen = true
			}
		}
		if seen {
			continue
		}
		region := ""
		if _, ok := objects[rec.Region]; ok && rec.Region != "" {
			region = rec.Region
		}
		checkout := Containing(rec.Path)
		live := checkout != nil && checkout.CommonDir == r.CommonDir && Normalized(checkout.Toplevel) == rec.Path && rec.Branch == nil
		list = append(list, WorktreeInfo{Path: rec.Path, Branch: rec.Branch, Live: live, Region: region})
	}
	return list
}

// Region is the region of branch (any worktree it was in), else a branchless region at path;
// detached HEAD uses only its path. Missing groups aren't regions.
func (r RepoRecord) Region(branch *string, path string, objects map[string]model.Object) string {
	if branch != nil {
		for _, w := range r.Worktrees {
			if sameBranch(w.Branch, branch) && w.Region != "" {
				if _, ok := objects[w.Region]; ok {
					return w.Region
				}
			}
		}
	}
	for _, w := range r.Worktrees {
		if w.Path == path && w.Branch == nil && w.Region != "" {
			if _, ok := objects[w.Region]; ok {
				return w.Region
			}
		}
	}
	return ""
}

// Record adds the worktree at path (normalized) with its branch; false when already recorded.
func (r *RepoRecord) Record(path string, branch *string) bool {
	path = Normalized(path)
	for _, w := range r.Worktrees {
		if w.Path == path && sameBranch(w.Branch, branch) {
			return false
		}
	}
	r.Worktrees = append(r.Worktrees, WorktreeRecord{Path: path, Branch: branch})
	return true
}

// BranchOf is a worktree's branch as an optional (nil when detached).
func BranchOf(w Worktree) *string { return branchPtr(w) }
