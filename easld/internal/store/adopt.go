package store

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"math"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"sort"
	"strconv"
	"strings"
	"syscall"
	"time"
	"unicode/utf8"

	"github.com/twaldin/easl/easld/internal/model"
	"github.com/twaldin/easl/easld/internal/route"
	"github.com/twaldin/easl/easld/internal/swiftjson"
	"golang.org/x/sys/unix"
)

// A folder's board (path-keyed: PathID of its root) made before the folder was in git is taken
// into its repository's board when that board first loads, as the app's BoardStore does
// (mergeIntoRepositoryBoard, RepoBoardMigration for identity `.path`; docs/design/repo-boards.md
// "Migration"): its objects become the repository board's (a region of it unless it is the
// first, from the main checkout), re-rooted onto the canonical root; its file moves to
// BackupFolder and the run is appended to the ledger there. easld writes no per-branch board,
// so the app's launch migration alone merges those.

// BackupFolder is RepoBoardMigration.backupFolder: where merged board files move, beside the ledger.
const BackupFolder = "pre-repo-migration"

// LedgerFile is RepoBoardMigration.reportFile: every migration run's report, latest last.
const LedgerFile = "migration.json"

// regionGap is RepoBoardMigration.gap: space between regions placed side by side.
const regionGap = 200.0

// MigrationRun is RepoBoardMigration.Report: one run of the ledger, but `unresolved`, which
// stageLedger works out as it appends the run. The tags are the keys json writes, for a pending
// run read back (readPending).
type MigrationRun struct {
	RanAt  time.Time    `json:"ranAt"`
	DryRun bool         `json:"dryRun"`
	Repos  []RepoReport `json:"repos"`
	// NonGit is the app's: easld identifies no board outside git.
	NonGit []string `json:"nonGit"`
}

// RepoReport is RepoBoardMigration.RepoReport.
type RepoReport struct {
	Board         string         `json:"board"`
	Root          string         `json:"root"`
	CommonDir     string         `json:"commonDir"`
	ObjectsBefore int            `json:"objectsBefore"`
	ObjectsAfter  int            `json:"objectsAfter"`
	Legacy        []LegacyReport `json:"legacy"`
	KeyRenames    []KeyRename    `json:"keyRenames"`
}

// KeyRename is RepoBoardMigration.KeyRename.
type KeyRename struct {
	Object string `json:"object"`
	Board  string `json:"board"`
	From   string `json:"from"`
	To     string `json:"to"`
}

// LegacyReport is RepoBoardMigration.LegacyReport, of a path-keyed board; Branch is its live
// worktree's HEAD, independent of the absolute reroot anchor.
type LegacyReport struct {
	Board         string    `json:"board"`
	Root          string    `json:"root"`
	Label         string    `json:"label"`
	Branch        *string   `json:"branch"`
	Anchor        string    `json:"anchor"` // "main" or "worktree"
	Worktree      string    `json:"worktree"`
	WorktreeLive  bool      `json:"worktreeLive"`
	Temporary     bool      `json:"temporary"`
	Status        string    `json:"status"` // merged, alreadyMerged, conflict
	ObjectsBefore int       `json:"objectsBefore"`
	ObjectsAfter  int       `json:"objectsAfter"`
	Region        string    `json:"region"` // "" for none
	Offset        []float64 `json:"offset"` // nil for none
	Unanchored    []string  `json:"unanchored"`
}

// Loading is BoardStore.load up to the board's opening: board id as its file will load it (nil
// when none is stored, an *Unreadable error when easld can't open it, or it holds another board:
// Read), and, the first time a repository's board (commonDir != "", id its RepoID) loads, with
// the boards of directories that became part of that repository merged into it
// (mergeIntoRepositoryBoard). A repository board with no file of its own loads as the one other
// file of the store holding it holds it at every load, the first or not (repositoryBoard,
// anotherFile): a board renamed on disk while easld runs, after it opened and closed, opens as it
// was, never as a new board. Nothing is written, moved or recorded until the board opens
// (Load.Commit): a board refused leaves the store as it was, and loads as it did again. A merged
// board easld can't save (a number JSON doesn't hold, as a z stacked past the largest double)
// fails the load: it would open without the boards it takes in, and, once counted as loaded,
// never take them in. So does a store easld can't tell those boards in: one it can't list, a
// board file in it it can't read, a folder board of the repository the app reads that easld
// can't decode, or would hold otherwise than the app reads it (decodeTakenIn), or that two files
// of the store hold, a ledger it can't look for, a pending run it can't read or that isn't one
// easld wrote for the board (readPending), a backup folder it can't look in, or that is a
// symbolic link it doesn't look through; and a pending run in a store the app hasn't migrated
// (mergeIntoRepositoryBoard). So does, whether or not a board is taken in, a repository board
// with no file of its own that easld can't tell, or read as the app does (repositoryBoard): no
// board opens in its place; and a repository board's own file holding the board as another
// repository's (its repo's commonDir another): easld neither opens it as this repository's
// board, nor writes this repository over it as it closes. The caller holds the store's lock.
func (s *Store) Loading(id, commonDir string, now time.Time) (*Load, error) {
	l := &Load{s: s, id: id, commonDir: commonDir, now: now}
	if commonDir != "" {
		look := s.mergeIntoRepositoryBoard
		if s.loaded[id] {
			look = s.anotherFile
		}
		if err := look(l, commonDir); err != nil {
			return nil, err
		}
	}
	if l.data == nil {
		var own boardFileVersion
		snap, data, err := s.read(id, &own)
		if err != nil {
			return nil, err
		}
		if commonDir != "" && snap != nil && snap.Repo != nil && !sameString(snap.Repo.CommonDir, commonDir) {
			return nil, fmt.Errorf("board file %s holds board %s as a repository board of %s, not of %s: easld doesn't open it as that repository's board, and leaves every file as it is", s.Path(id), id, snap.Repo.CommonDir, commonDir)
		}
		l.Snapshot = snap
		sum := sha256.Sum256(data)
		// The board used to authorize the moves must be the one that opens.
		if (l.pending != nil || l.run != nil && len(l.run.moves) > 0) && (sum != l.sum || own != l.own) {
			return nil, l.changedOwn()
		}
		l.sum, l.own = sum, own
	}
	return l, nil
}

// CheckFolderBoard refuses an unreadable canonical folder board at the exact opening root.
// A truncated file has no header for the repository adoption scan to find.
func (s *Store) CheckFolderBoard(root string) error {
	id := PathID(root)
	path := s.Path(id)
	data, _, _, err := readRegular(path)
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	if err != nil {
		return &Unreadable{Path: path, Err: err}
	}
	h, err := boardHeader(data)
	if err == nil {
		if h.id != id || h.repo {
			return nil
		}
		err = h.exactFormat()
	}
	if err == nil {
		if format := h.version(); format > Format {
			return &Unreadable{Path: path, Format: format, data: data}
		}
		_, err = decodeTakenIn(withoutCommas(h.text, h.commas))
	}
	if err != nil {
		return &Unreadable{Path: path, Err: err, data: data}
	}
	return nil
}

// Load is a board as Loading reads it, to be opened, and what its opening commits.
type Load struct {
	// Snapshot is the board as its file will load it; nil when none is stored.
	Snapshot *Snapshot
	// Adopted: the board isn't as easld wrote it to its own file, so an object may read as easld
	// never sent it: the merge rewrote it, its own format migrated and the boards it took in as it
	// rewrote them (migrated from their formats, re-rooted, moved into regions, their keys
	// renamed), or it was found in another file of the store (repositoryBoard), which easld may
	// never have sent.
	Adopted bool

	s         *Store
	id        string
	commonDir string
	now       time.Time
	// data is the board's file, Snapshot encoded: the merged board, or the repository board found
	// in another file of the store, written to its own; nil unless the load took a board in or
	// found it so. rewrite, once Rewrite gives it, is what the commit encodes in its place.
	data    []byte
	rewrite *Snapshot
	// create: the load found no file of the board's own, which data makes (Store.create): source,
	// the one other file of the store holding the board, of whose bytes sum is the SHA-256, or ""
	// when there was none, the board made of the folder boards it took in alone. The commit asks the
	// store again that it is so (Load.unchanged), and makes the file only where none is. Otherwise
	// sum is the SHA-256 of the bytes of the board's own file the load read, if it read one, which
	// the commit writes over only while it holds them still (Load.save).
	create bool
	source string
	sum    [sha256.Size]byte
	own    boardFileVersion
	// run is the merge's run, nil when no merge ran.
	run *pendingRun
	// pending is the run of an earlier opening that wrote the board but didn't finish; stale,
	// that the board's pending file is of an opening that failed before it wrote the board.
	pending *pendingRun
	stale   bool
}

// Rewrite has the opening write snap, the board as it opens (its anchors scrubbed, asks due
// archived as it opens), to the board's own file as it commits, in place of the board as the load
// read it: once, where and as the commit writes that (Load.save), never after it. A snap the
// commit can't encode fails it, every file as it was.
func (l *Load) Rewrite(snap *Snapshot) {
	l.rewrite = snap
	if l.Snapshot == nil {
		l.create = true
	}
}

// pendingRun is a merge's run of repository board board, of the repository at commonDir, as the
// ledger will hold it, and the move of each file of a board it took in or backs up (its legacy
// boards but the conflicts), in the run's order; path is the board's pending file (pendingPath),
// which holds them for a run that moves a file (persist). runsBefore is how many runs the ledger
// held when the run was first staged (stageLedger), -1 until then: the ledger holds the run once
// one of the runs after those is it, whatever runs before them are like it (several runs of one
// second).
type pendingRun struct {
	board      string
	commonDir  string
	path       string
	run        map[string]any
	runsBefore int
	moves      []backupMove
}

// backupMove is the move of the file of a board a run took in or backs up to BackupFolder: Source,
// the name in the store of the file the scan found the board in (`<board>.json`, or any name: the
// app keeps the file it found, BoardStore.storedPathBoards), the regular file the run read there
// (through no symbolic link), inode Ino of device Dev, last changed at Ctime (fileStamp), its
// bytes' SHA-256 (hex) SHA256, to Target, a name in BackupFolder (backupName) that no file had when
// it was chosen. Source and Target are names, not paths: the store they are in is the one that
// opens, however its folder is spelled. The stamp tells the file read from another made at Source
// since, its bytes the same or not (a board restored there), and the SHA-256 from the file read
// rewritten in place.
type backupMove struct {
	Board   string `json:"board"`
	Source  string `json:"source"`
	Dev     uint64 `json:"dev"`
	Ino     uint64 `json:"ino"`
	Ctime   int64  `json:"ctime"`
	SHA256  string `json:"sha256"`
	Target  string `json:"target"`
	Linking bool   `json:"linking,omitempty"`
}

// pendingSuffix ends the name of a repository board's pending run in BackupFolder,
// `<board id>.pending.json` (pendingFile): the run of a merge whose opening wrote the board but
// hasn't yet moved every board it took in to BackupFolder and appended the run to the ledger.
const pendingSuffix = ".pending.json"

// Commit publishes the opening snapshot, if any, and finishes migration before marking the
// board open. New runs stage a ledger and persist their receipt before publishing the board.
// Both new and pending runs require a durable canonical board before moving any folder files.
// The caller holds the store's lock.
func (l *Load) Commit() error {
	s := l.s
	if l.rewrite != nil {
		data, err := l.rewrite.Encode()
		if err != nil {
			return fmt.Errorf("board %s can't be saved as it opens (%v); every file is left as it is", l.id, err)
		}
		l.data = data
	}
	moves := l.run != nil && len(l.run.moves) > 0
	if l.create || moves {
		scan, err := s.scanStore()
		if err != nil {
			return err
		}
		if l.create {
			if err := l.unchanged(scan); err != nil {
				return err
			}
		}
		if moves {
			if err := s.claimed(l.run, scan); err != nil {
				return err
			}
		}
	}
	if l.stale && !moves {
		pending := s.pendingPath(l.id)
		if err := remove(pending); err != nil && !errors.Is(err, fs.ErrNotExist) {
			return fmt.Errorf("stale migration run %s can't be removed (%w); the board isn't written, and every other file is left as it is", pending, err)
		}
	}
	publishPending := l.pending != nil && l.create
	if l.pending != nil {
		prepare := l.syncUnchangedOwn
		if publishPending {
			prepare = func() error {
				_, err := l.publish()
				return err
			}
		}
		if err := s.finish(l.pending, prepare, l.verifyOwn, l.now); err != nil {
			return err
		}
	}
	if l.run != nil {
		var write func() error
		if moves {
			write = l.write
		}
		if err := s.finish(l.run, write, l.verifyOwn, l.now); err != nil {
			return err
		}
	}
	if l.data != nil && !moves && !publishPending {
		if _, err := l.save(); err != nil {
			return err
		}
	}
	s.loaded[l.id] = true
	return nil
}

// unchanged is nil when the store, as scan found it now, holds board l.id as the load found it,
// which the commit makes the board's own file of (create): no file of its own, and source the one
// other file holding the board (storeScan.repositoryFile), its bytes as they were, or, where the
// load found none, none still. A file of its own made since (a board restored there), the source
// changed or gone, another file holding the board since, or one easld can't tell, fails the
// opening, every file as it was: the board would be written from what the store no longer holds,
// or in place of what it does.
func (l *Load) unchanged(scan *storeScan) error {
	if l.s.hasOwnFile(l.id) {
		return fmt.Errorf("board %s's own file was made since the opening looked for it: easld writes nothing in its place, and leaves every file as it is", l.id)
	}
	name, err := scan.repositoryFile(l.id, l.commonDir)
	if err != nil {
		return err
	}
	if name != l.source {
		return fmt.Errorf("board %s is in %q now, not in %q as the opening found it (\"\" for no file): easld leaves every file as it is", l.id, name, l.source)
	}
	if name == "" {
		return nil
	}
	path := filepath.Join(l.s.Dir, name)
	data, _, _, err := readRegular(path)
	if err != nil {
		return &Unreadable{Path: path, Err: err}
	}
	if sha256.Sum256(data) != l.sum {
		return fmt.Errorf("board %s's file %s changed since the opening read it: easld leaves every file as it is", l.id, path)
	}
	return nil
}

// claimed is nil when each board p moves is, in the store as scan found it on disk now, in the
// one file it was taken in from, its move's source, and that file is still the one the run read
// (backupMove.original). A file made holding the board since the load found it (a copy, the board
// saved under another name), or the file read changed or gone, fails the opening, every file as
// it was, as the load fails that finds a board in two files: the board, listed as merged once the
// repository board is written, would otherwise be backed up from that file at a later opening
// without being taken in.
func (s *Store) claimed(p *pendingRun, scan *storeScan) error {
	for _, m := range p.moves {
		files := scan.boards[m.Board].files
		source := filepath.Join(s.Dir, m.Source)
		if !slices.Equal(files, []string{m.Source}) {
			return fmt.Errorf("folder board %s is in %q now, not in %s alone, the file the opening read it from: easld leaves every file as it is", m.Board, files, m.Source)
		}
		if at, _, err := m.original(source); err != nil {
			return err
		} else if at == nil {
			return fmt.Errorf("folder board %s's file %s isn't the one the opening read, which it would take in: easld leaves every file as it is", m.Board, source)
		}
	}
	return nil
}

// write persists a new run's receipt, then publishes the opening snapshot or revalidates the
// canonical board that already lists its sources as merged, before any source can move.
func (l *Load) write() error {
	if err := l.run.persist(); err != nil {
		os.Remove(l.run.path)
		return fmt.Errorf("migration run can't be written to %s (%w); the folder boards are left as they are", l.run.path, err)
	}
	var written bool
	var err error
	if l.data != nil {
		written, err = l.publish()
	} else {
		err = l.syncUnchangedOwn()
	}
	if err != nil && !written {
		os.Remove(l.run.path)
	}
	return err
}

// save writes data, the board as it opens, to its own file, then syncs the store's folder, so the
// file is on disk before a file the run moves leaves the store: where the load found none
// (create), as a new file only where none is still (Store.create); else over the file the load
// read, only while that holds the bytes the load read (unchangedOwn). written is whether the
// board's own file holds data, whatever failed once it did: the store's sync, or the removal of
// the file it was staged in.
func (l *Load) save() (written bool, err error) {
	s := l.s
	if l.create {
		written, err = s.create(l.id, l.data, s.taken.Add(1))
	} else {
		err = s.saveData(l.id, l.data, s.taken.Add(1), l.unchangedOwn)
		written = err == nil
	}
	if written {
		err = errors.Join(err, l.syncBoardDir())
	}
	return written, err
}

func (l *Load) publish() (written bool, err error) {
	written, err = l.save()
	if err == nil {
		l.sum = sha256.Sum256(l.data)
		err = l.checkOwn(true)
	}
	return written, err
}

func (l *Load) syncBoardDir() error {
	if err := syncDir(l.s.Dir); err != nil {
		return fmt.Errorf("board %s's own file is written, but the store %s can't be synced (%w)", l.id, l.s.Dir, err)
	}
	return nil
}

func (l *Load) syncUnchangedOwn() error {
	if err := l.syncBoardDir(); err != nil {
		return err
	}
	if l.own.entry != l.own.target {
		return &Unreadable{Path: l.s.Path(l.id), Err: errNotRegular}
	}
	return l.unchangedOwn()
}

func (l *Load) unchangedOwn() error { return l.checkOwn(false) }

func (l *Load) checkOwn(published bool) error {
	path := l.s.Path(l.id)
	var own boardFileVersion
	f, _, err := openBoardFile(path, &own)
	if errors.Is(err, fs.ErrNotExist) {
		return fmt.Errorf("board %s's own file %s is gone since the opening read it: easld writes nothing in its place, and leaves every file as it is", l.id, path)
	}
	if err != nil {
		return &Unreadable{Path: path, Err: err}
	}
	if (!published && own != l.own) || (published && own.entry != own.target) {
		f.Close()
		return l.changedOwn()
	}
	hash := sha256.New()
	_, err = io.Copy(hash, f)
	f.Close()
	if err != nil {
		return &Unreadable{Path: path, Err: err}
	}
	var sum [sha256.Size]byte
	hash.Sum(sum[:0])
	if sum != l.sum || !own.matches(path) {
		return l.changedOwn()
	}
	l.own = own
	return nil
}

func (l *Load) verifyOwn() error {
	if !l.own.matches(l.s.Path(l.id)) {
		return l.changedOwn()
	}
	return nil
}

func (l *Load) changedOwn() error {
	return fmt.Errorf("board %s's own file %s changed since the opening read it: easld writes nothing over it, and leaves it in place", l.id, l.s.Path(l.id))
}

// promote is l loading as existing, repository board l.id as repositoryBoard found it in file
// name, of whose bytes sum is the SHA-256: when that is another file than the board's own, the
// board is written to its own file as it opens (Load.Commit), as easld would save it, at its
// revision, that other file left as it is. Nothing when existing is nil or in its own file.
func (l *Load) promote(existing *Snapshot, name string, sum [sha256.Size]byte) error {
	if existing == nil || name == l.id+".json" {
		return nil
	}
	data, err := existing.Encode()
	if err == nil {
		l.Snapshot, err = DecodeSnapshot(data)
	}
	if err != nil {
		return fmt.Errorf("board %s, in %s, can't be written to its own file (%v); every file is left as it is", l.id, name, err)
	}
	l.data, l.Adopted = data, true
	l.create, l.source, l.sum = true, name, sum
	return nil
}

// anotherFile is mergeIntoRepositoryBoard for a board loaded before in this easld, which takes no
// folder board in again (the app merges them at a repository board's first load in a session):
// with no file of its own, the board loads as the one other file of the store holding it holds it
// (repositoryBoard, promote), as at its first load, so a board whose file was renamed once it
// closed opens as it was, never as a new board in its place.
func (s *Store) anotherFile(l *Load, commonDir string) error {
	if s.hasOwnFile(l.id) {
		return nil
	}
	scan, err := s.scanStore()
	if err != nil {
		return err
	}
	existing, name, sum, err := s.repositoryBoard(l.id, commonDir, scan, &l.own)
	if err != nil {
		return err
	}
	return l.promote(existing, name, sum)
}

// pendingPath is the file of board id's pending run (pendingSuffix).
func (s *Store) pendingPath(id string) string {
	return filepath.Join(s.Dir, BackupFolder, id+pendingSuffix)
}

// persist writes p as its pending file (pendingFile), atomically, and syncs BackupFolder, so it is
// on disk before any file it moves is linked to the name it gives: the first one it chose and,
// when another file takes that, each it chooses then (Store.move).
func (p *pendingRun) persist() error {
	data, err := pendingFile(p.board, p.run, p.runsBefore, p.moves)
	if err == nil {
		err = writeAtomic(p.path, data)
	}
	if err == nil {
		err = syncDir(filepath.Dir(p.path))
	}
	return err
}

// finish is a run p done: the ledger with the run is staged (stageLedger) before anything is
// written or moved, so a ledger easld can't read or that isn't one, or a BackupFolder that won't
// take it, fails with the store as it was; then write, if any (Load.write); the files of the
// boards the run took in move to BackupFolder (backUp); the staged ledger is put in place (none
// is when the ledger records the run already: the pending file outlived the ledger's write); the
// pending file goes. Whatever of that fails removes the staged ledger, and leaves the pending
// file of a run whose board is written, for the board's next load to finish.
//
// The first ledger, which tells the app its launch migration has run, goes only to a store that
// holds no board that migration may take in (legacyUnmigrated), asked of the disk as the run is
// committed, not only as it loaded: first before anything is staged, written or moved, which
// fails with the store as it was, the board's file, the boards' files and the pending run, if
// any, untouched; then again once the files have moved, just before the ledger is put in place,
// which fails with the run pending, for the board's next load to finish once the app has
// migrated the store or that board is gone (a run of conflicts alone, which writes and moves
// nothing, leaves no pending run: a load makes it again then). Each check is the step's last, not
// atomic with it: a board another process puts in the store between the check and the step isn't
// seen.
func (s *Store) finish(p *pendingRun, write, verify func() error, now time.Time) error {
	backups := filepath.Join(s.Dir, BackupFolder)
	ledger := filepath.Join(backups, LedgerFile)
	if legacy, err := s.legacyUnmigrated(backups); err != nil {
		return err
	} else if legacy {
		return fmt.Errorf("migration run of board %s isn't committed: the store holds a board the app's launch migration may take in, and the ledger the run would write first tells the app it has run; nothing is written or moved", p.board)
	}
	var version ledgerVersion
	staged, err := stageLedger(p, ledger, &version)
	if err != nil {
		return err
	}
	defer func() {
		if staged != "" {
			os.Remove(staged)
		}
	}()
	if write != nil {
		if err := write(); err != nil {
			return err
		}
	}
	if err := s.backUp(p, verify, now); err != nil {
		return err
	}
	if !version.matches(ledger) {
		if staged != "" {
			os.Remove(staged)
		}
		staged, err = stageLedger(p, ledger, &version)
		if err != nil {
			return err
		}
	}
	if staged != "" {
		if legacy, err := s.legacyUnmigrated(backups); err != nil {
			return err
		} else if legacy {
			left := "what the run wrote and moved stays, its pending run with it, until the app has migrated the store or that board is gone"
			if len(p.moves) == 0 {
				left = "the run, of conflicts alone, wrote and moved nothing and left no pending run, for a load to make again once the app has migrated the store or that board is gone"
			}
			return fmt.Errorf("migration run of board %s isn't recorded: the store holds a board the app's launch migration may take in, and the first ledger would tell the app it has run; %s", p.board, left)
		}
	}
	// The app and daemon share the home instance lock. This check cannot serialize
	// the rename with a manual restore that does not take that lock.
	if !version.matches(ledger) {
		return fmt.Errorf("migration ledger %s changed before publication; it is left as it is", ledger)
	}
	if err := putLedger(staged, ledger); err != nil {
		return err
	}
	if staged != "" || len(p.moves) > 0 {
		staged = ""
		if err := syncDir(backups); err != nil {
			return fmt.Errorf("migration ledger directory %s can't be synced (%w)", backups, err)
		}
	}
	if err := os.Remove(p.path); err != nil && !errors.Is(err, fs.ErrNotExist) {
		return fmt.Errorf("migration run %s, recorded, can't be removed (%w)", p.path, err)
	}
	return nil
}

// mergeIntoRepositoryBoard is BoardStore.mergeIntoRepositoryBoard for path-keyed boards: those
// whose directory lies in a worktree of commonDir now, none loaded, are merged into its board, l's
// (RepoBoardMigration.run with `only` and `skipping`), for l to commit. Starts no git process: a
// path-keyed board costs the walk up its directory for `.git` (Containing).
//
// A store holding legacy per-branch boards with no ledger yet is left alone: the app's launch
// migration hasn't run on it, and it merges those boards and the path-keyed ones in git alike.
// A ledger written here would tell the app it had run (RepoBoardMigration.pending), and the
// legacy boards would never be merged. easld identifies no legacy board, so that store is the
// app's to migrate first; a board file easld doesn't read (storedPathBoards) may be one. Whether
// the store holds one is asked of the disk (legacyUnmigrated), by a scan of its own, when a load
// is about to write the first ledger, to finish a pending run or take a board in, not of the
// scan that found the boards to take in, an earlier load's or this one's: a legacy board removed
// since lets the load go on, one restored since, even as this load read the boards it takes in,
// stops it, each in this easld; and the commit asks again (finish). A ledger easld can't look for
// (its folder unsearchable) fails instead: the store may be the app's, or have folder boards to
// take in. So does a pending run there, which easld can finish only by writing the ledger: the
// load fails, the run, the store and the board left as they are, until the app has migrated the
// store or the legacy boards are gone; a pending run is never passed over.
//
// A pending run whose board still lists its sources as merged finishes only after the canonical
// board is durable. If the board was renamed, first publish it at its canonical name; new merges
// wait for another open so this one doesn't publish twice or combine two receipts. A run whose
// board doesn't list its sources is stale. A malformed receipt fails the load and stays.
//
// BackupFolder, where the pending run, the ledger and the backups are, is the store's own folder
// or nothing yet: one that is a symbolic link, wherever it points, or isn't a folder fails the
// load before easld looks in it, every file as it was. easld would otherwise move the boards'
// files, and write the ledger, wherever the link points, and couldn't tell whether a run is
// pending there without following it.
//
// A folder board easld can't reach the root of is no directory of the repository's now, as one
// deleted: it stays in the store, for the first load that reaches it.
//
// A folder board is read from the file the scan found it in, whatever its name, as the app reads
// it (BoardStore.storedPathBoards keeps the file it found): `renamed.json` as well as
// `<board>.json`, each a name Foundation gives the extension `json` (isBoardName). The store is
// scanned anew at each load, never as an earlier load found it, and again as the load commits
// (claimed). A folder board that more than one file of the store holds, one in a file whose name
// isn't UTF-8 text (the pending run, JSON, can't name it), and one whose format easld can't read
// exactly as the app does (header.exactFormat) fail the load, every file as it is: easld can't
// tell which the app takes in, or how. A folder board whose file in the store is a symbolic link,
// or anything but a regular file, isn't taken in: easld never reads (storedPathBoards) or moves it
// (Store.move), and it stays where it is.
//
// The repository board they go into is the one the app finds, read as the app reads it and as
// easld would write it back, or the load fails before anything changes (repositoryBoard): its own
// file or, with none, the one file holding a repository board of commonDir, whose board is then
// written to its own file. A board is written one revision past the latest of those merged, or,
// were that past what a board file holds exactly (model.MaxRevision), not at all.
//
// With no folder board to take in, a repository board with no file of its own opens as the one
// other file of the store holding it holds it (the board the app's merge would go into), read as
// above, and is written to its own file as it opens (Load.Commit), at its revision, the other file
// left as it is; with two such files, or one easld can't tell (scan.unsure), or can't read so, the
// load fails, and no board opens, nor is saved, in its place.
func (s *Store) mergeIntoRepositoryBoard(l *Load, commonDir string) error {
	// The store as it is now: a scan of its own, never an earlier load's.
	scan, err := s.scanStore()
	if err != nil {
		return err
	}
	backups := filepath.Join(s.Dir, BackupFolder)
	if info, err := os.Lstat(backups); err == nil && !info.IsDir() {
		return fmt.Errorf("backup folder %s isn't a folder (a symbolic link, wherever it points, or a file); easld looks in it for no migration run, nor takes a folder board in, until it is one, and every file is left as it is", backups)
	} else if err != nil && !errors.Is(err, fs.ErrNotExist) {
		return fmt.Errorf("backup folder %s can't be looked for (%w); the folder boards are left as they are", backups, err)
	}
	pending, err := s.readPending(l.id, commonDir)
	if err != nil {
		return err
	}
	// The first ledger tells the app its launch migration has run: it is written only to a store
	// the live disk shows no legacy board in, whatever a scan found before, this load's own too.
	if pending != nil {
		if legacy, err := s.legacyUnmigrated(backups); err != nil {
			return err
		} else if legacy {
			return fmt.Errorf("pending migration run %s can't be finished: the store holds a board the app's launch migration may take in, and the ledger finishing the run writes would tell the app it had run; the run, the board and the store are left as they are until the app has migrated the store or that board is gone", pending.path)
		}
	}
	// The repository board, as the app finds it and easld would write it back (repositoryBoard),
	// the name of its file in the store and the SHA-256 of that file's bytes.
	var existing *Snapshot
	var existingFile string
	var existingSum [sha256.Size]byte
	var finished []string
	if pending != nil {
		if existing, existingFile, existingSum, err = s.repositoryBoard(l.id, commonDir, scan, &l.own); err != nil {
			return err
		}
		for _, m := range pending.moves {
			finished = append(finished, m.Board)
		}
		// The run wrote the board, listing each board it took in as merged: in its own file, or in
		// the one other file holding it now, renamed since.
		if existing != nil && existing.Repo != nil && !slices.ContainsFunc(finished, func(id string) bool { return !slices.Contains(existing.Repo.Merged, id) }) {
			l.pending = pending
			if existingFile != l.id+".json" {
				return l.promote(existing, existingFile, existingSum)
			}
			l.sum = existingSum
		} else {
			l.stale, finished = true, nil
		}
	}
	var boards []pathBoard
	for _, id := range sortedKeys(scan.boards) {
		board := scan.boards[id]
		if s.loaded[id] || slices.Contains(finished, id) || !IsDirectory(board.root) {
			continue
		}
		w := Containing(Standardized(board.root))
		if w == nil || w.CommonDir != commonDir {
			continue
		}
		var taken *pathBoard
		for _, name := range board.files {
			file := filepath.Join(s.Dir, name)
			data, info, stamp, err := readRegular(file)
			if errors.Is(err, fs.ErrNotExist) || errors.Is(err, errNotRegular) {
				continue
			}
			if err != nil {
				return &Unreadable{Path: file, Err: err}
			}
			h, err := boardHeader(data)
			// A file that changed since it was scanned, into no board the app reads, another board,
			// or one whose id isn't its root's, isn't taken in.
			if err != nil || h.repo || h.id != id || !isPathBoard(id, h.root) {
				continue
			}
			// Nor is a board in a newer format than easld reads, as the app reads its format, which
			// isn't taken apart; but a format easld can't read as the app does (exactFormat) fails
			// the opening, every file as it is.
			if err := h.exactFormat(); err != nil {
				return &Unreadable{Path: file, Err: err, data: data}
			}
			if h.version() > Format {
				continue
			}
			if taken != nil {
				return fmt.Errorf("folder board %s is in two files of the store, %s and %s: easld can't tell which the app takes in, and leaves every file as it is", id, filepath.Base(taken.file), name)
			}
			if !isSourceName(name, l.id) {
				// The repository board's own file, which the merge would write over.
				return fmt.Errorf("folder board %s is in %s, the repository board's own file: easld can't take it in from there, and leaves every file as it is", id, name)
			}
			if !utf8.ValidString(name) {
				// The pending run names the file it moves in JSON, whose strings are text: a decoder
				// reads such a name back as another, U+FFFD in place of what isn't text.
				return fmt.Errorf("folder board %s is in %q, a name that isn't UTF-8 text, which the migration run moving it can't name as it is: easld takes it in from no such file, and leaves every file as it is", id, name)
			}
			// The board as the app reads it, which encoding/json reads alike once it is UTF-8 and
			// without its trailing commas, or an error where it reads otherwise (decodeTakenIn); its
			// file's own bytes, data, are those its backup keeps and its run names (sum).
			snap, err := decodeTakenIn(withoutCommas(h.text, h.commas))
			if err != nil {
				// A folder board the app reads as this one but easld can't decode as the app does (a
				// value nothing in the app decodes holding what JSON has none of, a member named
				// twice, text a decoder reads as U+FFFD, a revision past 2^53) fails the opening, as
				// one the app can't decode fails the app's: every file is left as it is.
				return &Unreadable{Path: file, Err: err, data: data}
			}
			sum := sha256.Sum256(data)
			taken = &pathBoard{file: file, stamp: stamp, sum: hex.EncodeToString(sum[:]), snap: snap, top: w.Toplevel,
				branch: branchPtr(*w), modified: info.ModTime()}
		}
		if taken != nil {
			boards = append(boards, *taken)
		}
	}
	if pending == nil && len(boards) > 0 {
		if legacy, err := s.legacyUnmigrated(backups); err != nil {
			return err
		} else if legacy {
			// The app's launch migration takes them in, with the legacy boards.
			boards = nil
		}
	}
	// The repository board as the app finds it and easld would write it back (repositoryBoard):
	// the board the folder boards go into, and, with no file of its own, the board that opens.
	if pending == nil && (len(boards) > 0 || !s.hasOwnFile(l.id)) {
		if existing, existingFile, existingSum, err = s.repositoryBoard(l.id, commonDir, scan, &l.own); err != nil {
			// A repository board easld can't read, or tell, is never rewritten, nor opened.
			return err
		}
	}
	// Found in another file of the store, the board loads as that file holds it, written to its own
	// as it opens (promote), whatever the merge makes of the folder boards: a merge that takes
	// none in (a run of conflicts alone, or of backups alone) opens it so, at its revision, and one
	// that does writes the board it makes instead. Asked before the merge, which rewrites existing.
	if err := l.promote(existing, existingFile, existingSum); err != nil {
		return err
	}
	if len(boards) == 0 {
		// Nothing taken in: the board loads from its own file (Loading), or, with none, from the
		// one other file of the store holding it (promote); that file stays.
		return nil
	}
	var existingModified time.Time
	if existing != nil {
		path := filepath.Join(s.Dir, existingFile)
		info, err := os.Stat(path)
		if err != nil {
			return &Unreadable{Path: path, Err: err}
		}
		existingModified = info.ModTime()
	}
	target, report := mergePathBoards(boards, existing, existingModified, commonDir, l.now)
	took := slices.ContainsFunc(report.Legacy, func(legacy LegacyReport) bool { return legacy.Status == "merged" })
	if took {
		// The revision the board is written at: one past the latest of those merged, which a board
		// file must hold exactly (model.MaxRevision).
		if target.Revision >= model.MaxRevision {
			return fmt.Errorf("board %s would be written at revision %d + 1, past the %d a board file holds exactly: the folder boards are left as they are", l.id, target.Revision, model.MaxRevision)
		}
		target.Revision++
		// The board as its file will hold it, as a save writes it and the next load reads it.
		data, err := target.Encode()
		if err == nil {
			l.Snapshot, err = DecodeSnapshot(data)
		}
		if err != nil {
			return fmt.Errorf("board %s can't be saved with the folder boards it takes in (%v); they are left as they are", l.id, err)
		}
		l.Adopted, l.data = true, data
		// The board's own file, made where the load found none: of the board found in another
		// file, or of the folder boards alone.
		l.create, l.source, l.sum = existingFile != l.id+".json", existingFile, existingSum
	} else {
		// Nothing taken in (boards backed up alone, as they are merged already, or conflicts): the
		// board loads as it is stored, in its own file or, found in another, as that holds it, its
		// revision too, written so to its own file as it opens (promote), and no key changed hands.
		report.KeyRenames = []KeyRename{}
	}
	run := MigrationRun{RanAt: l.now, Repos: []RepoReport{report}, NonGit: []string{}}
	moves, err := s.backupMoves(boards, report.Legacy, l.now)
	if err != nil {
		return err
	}
	if !l.create && len(moves) > 0 {
		l.sum = existingSum
	}
	record, err := run.record()
	if err != nil {
		return fmt.Errorf("migration run of board %s can't be written (%v); the folder boards are left as they are", l.id, err)
	}
	l.run = &pendingRun{board: l.id, commonDir: commonDir, path: s.pendingPath(l.id), run: record, runsBefore: -1, moves: moves}
	return nil
}

// repositoryBoard is the repository board of commonDir that a merge into board id writes, and
// that opens when its own file isn't there, as the app finds it (RepoBoardMigration.run), the name
// of its file in the store and the SHA-256 of the bytes read there: the board's own file,
// `<id>.json`, else the one file of the store the scan found holding a repository board of
// commonDir (storeScan.repositoryFile), whose board the app takes the folder boards into, and
// writes to its own file; nil and "" when there is none. It is read as the app reads it, as a
// folder board is, in its encoding and with a comma after a last member or element (appJSON), and
// as easld would write it back, or not at all (decodeTakenIn), and is board id, of commonDir (one
// easld wrote before boards had a `repo`, with none, at its own file too): a board file easld
// can't read so, one holding another board or another repository's (an unrelated board saved at
// `<id>.json`), a board in a newer format than easld reads, and, with no file of its own, a store
// in which easld can't tell the repository's board (repositoryFile) fail the load, every file as
// it was. A file the scan doesn't open (a symbolic link, a FIFO) is no repository board looked
// for.
func (s *Store) repositoryBoard(id, commonDir string, scan *storeScan, version *boardFileVersion) (*Snapshot, string, [sha256.Size]byte, error) {
	var none [sha256.Size]byte
	name := id + ".json"
	data, err := readBoardFile(filepath.Join(s.Dir, name), version)
	if errors.Is(err, fs.ErrNotExist) {
		if name, err = scan.repositoryFile(id, commonDir); err != nil || name == "" {
			return nil, "", none, err
		}
		data, _, _, err = readRegular(filepath.Join(s.Dir, name))
	}
	path := filepath.Join(s.Dir, name)
	if err != nil {
		return nil, "", none, &Unreadable{Path: path, Err: err}
	}
	text, err := appJSON(data)
	var snap *Snapshot
	if err == nil {
		snap, err = decodeTakenIn(text)
	}
	if err != nil {
		return nil, "", none, &Unreadable{Path: path, Err: err, data: data}
	}
	if snap.Format != nil && *snap.Format > Format {
		return nil, "", none, &Unreadable{Path: path, Format: *snap.Format, data: data}
	}
	if snap.ID != id || snap.Repo != nil && !sameString(snap.Repo.CommonDir, commonDir) || snap.Repo == nil && name != id+".json" {
		return nil, "", none, fmt.Errorf("board file %s holds board %s, not repository board %s of %s: easld neither opens it as that board nor takes a folder board into it, and leaves every file as it is", path, snap.ID, id, commonDir)
	}
	return snap, name, sha256.Sum256(data), nil
}

// repositoryFile is the name of the one file of the store, as scan found it, holding a repository
// board of commonDir (repos), the board the app takes the folder boards into when board id, the
// repository's, has no file of its own; "" when there is none. An error, when easld can't tell
// which board the app finds: a file of the store naming its id, root, repo or its repo's commonDir
// twice (unsure), two files holding a repository board of commonDir, or a file holding board id
// otherwise than as a repository board of commonDir (ids: another repository's, or no
// repository's), which a board opened new, or written to its own file, would leave behind.
func (scan *storeScan) repositoryFile(id, commonDir string) (string, error) {
	var found []string
	for dir, files := range scan.repos {
		if sameString(dir, commonDir) {
			found = append(found, files...)
		}
	}
	slices.Sort(found)
	switch {
	case len(scan.unsure) > 0:
		return "", fmt.Errorf("repository board %s has no file of its own, and easld can't tell whether %s, which names its id, root, repo or its repo's commonDir twice, holds it: it opens no board in its place, takes no folder board in, and leaves every file as it is", id, scan.unsure[0])
	case len(found) > 1:
		return "", fmt.Errorf("repository board %s has no file of its own, and %s each hold a repository board of %s: easld can't tell which the app finds, opens neither, takes no folder board in, and leaves every file as it is", id, strings.Join(found, " and "), commonDir)
	}
	for _, name := range scan.ids[swiftString(id)] {
		if !slices.Contains(found, name) {
			return "", fmt.Errorf("repository board %s has no file of its own, and %s holds board %s, but not as a repository board of %s: easld can't tell which board the app finds, opens no board in its place, takes no folder board in, and leaves every file as it is", id, name, id, commonDir)
		}
	}
	if len(found) == 0 {
		return "", nil
	}
	return found[0], nil
}

// hasOwnFile reports any entry occupying the canonical name, including a dangling symlink.
func (s *Store) hasOwnFile(id string) bool {
	_, err := os.Lstat(s.Path(id))
	return !errors.Is(err, fs.ErrNotExist)
}

// backupMoves is the move of the file of each board of legacy, the run's, but the conflicts, in
// its order, from boards, to the first name in BackupFolder no file has (freeBackup).
func (s *Store) backupMoves(boards []pathBoard, legacy []LegacyReport, now time.Time) ([]backupMove, error) {
	backups := filepath.Join(s.Dir, BackupFolder)
	var moves []backupMove
	for _, entry := range legacy {
		if entry.Status == "conflict" {
			continue
		}
		p := boards[slices.IndexFunc(boards, func(p pathBoard) bool { return p.snap.ID == entry.Board })]
		target, _, err := freeBackup(backups, entry.Board, now, 0)
		if err != nil {
			return nil, fmt.Errorf("backup folder %s can't be looked in (%w); the folder boards are left as they are", backups, err)
		}
		moves = append(moves, backupMove{Board: entry.Board, Source: filepath.Base(p.file), Dev: p.stamp.dev, Ino: p.stamp.ino,
			Ctime: p.stamp.ctime, SHA256: p.sum, Target: target})
	}
	return moves, nil
}

// freeBackup is the first name board id's file takes in the backup folder dir, from its nth
// (backupName), that no file has, and which it is.
func freeBackup(dir, id string, now time.Time, n int) (string, int, error) {
	for ; ; n++ {
		name := backupName(id, now, n)
		if _, err := os.Lstat(filepath.Join(dir, name)); errors.Is(err, fs.ErrNotExist) {
			return name, n, nil
		} else if err != nil {
			return "", n, err
		}
	}
}

// pendingFile is board id's pending run of run, as the ledger will hold it, first staged after
// runsBefore runs of the ledger, moving moves: `board`, `run`, `runsBefore` and `moves`, each
// `board`, `source`, `dev`, `ino`, `ctime`, `sha256` and `target` (backupMove), plus `linking`
// once a link may have changed the source's ctime. The stamp is written without rounding.
func pendingFile(id string, run any, runsBefore int, moves []backupMove) ([]byte, error) {
	list := make([]any, len(moves))
	for i, m := range moves {
		move := map[string]any{"board": m.Board, "source": m.Source, "sha256": m.SHA256, "target": m.Target,
			"dev": swiftjson.Raw(strconv.FormatUint(m.Dev, 10)), "ino": swiftjson.Raw(strconv.FormatUint(m.Ino, 10)),
			"ctime": swiftjson.Raw(strconv.FormatInt(m.Ctime, 10))}
		if m.Linking {
			move["linking"] = true
		}
		list[i] = move
	}
	return swiftjson.Encode(map[string]any{"board": id, "run": run, "runsBefore": runsBefore, "moves": list}, true, false)
}

// readPending is board id's pending run (pendingSuffix), of the repository at commonDir; nil when
// there is none. One easld can't read fails, as does one that isn't exactly a pending file easld
// writes for this board (parsePending), one that isn't a regular file (a symbolic link, even one
// that points nowhere), and one that counts more runs before it than the ledger holds (readLedger),
// or with a ledger easld can't read or that isn't one. It may be the only record of a merge: it
// is left as it is, the board refused, before anything decides it stale, rather than dropped,
// written over, finished without its moves or recorded as another board's run.
func (s *Store) readPending(id, commonDir string) (*pendingRun, error) {
	path := s.pendingPath(id)
	data, _, _, err := readRegular(path)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, fmt.Errorf("pending migration run %s can't be read (%w); it is left as it is", path, err)
	}
	p, err := parsePending(data, id, commonDir)
	if err != nil {
		return nil, fmt.Errorf("pending migration run %s %v; it is left as it is", path, err)
	}
	_, runs, err := readLedger(filepath.Join(s.Dir, BackupFolder, LedgerFile), nil)
	if err != nil {
		return nil, err
	}
	if p.runsBefore > len(runs) {
		return nil, fmt.Errorf("pending migration run %s was staged after %d runs of the ledger, which holds %d; it is left as it is", path, p.runsBefore, len(runs))
	}
	p.path = path
	return p, nil
}

// parsePending is the pending run data holds, of board id of the repository at commonDir
// (readPending), or why data isn't one; its path is unset. It is one only when it is a pending
// file as easld writes one for this board (pendingFile), no member of an object in it named
// twice (distinctMembers), and holds a run as easld makes one (mergePathBoards): not one of another
// board, nor of a run of another repository, nor rooted anywhere but the repository's canonical
// root; a run that isn't one, its repository or legacy boards missing, null or of another type, a
// dry run, or with boards outside git; object counts that are negative or don't add up (the
// repository's grown by what each board it merged brought, a merged board's by its region, a
// board backed up or in conflict bringing none, its region, offset and unanchored objects none
// either); a merged board without the offset a merge moves
// it by (one of any objects, but the first, of the main checkout, merged into a repository board
// of none, which stays where it was), or with one, or a region, a merge doesn't give it (one of
// no objects); a legacy board whose id isn't one, or isn't its root's (PathID), whose worktree
// isn't an absolute path that it is labelled after, isn't live, or whose status or anchor easld
// never writes; a count of the ledger's runs that isn't one; legacy boards it took in that it
// moves none of, or a move of a file that isn't one the scan reads a board from in the store
// (isSourceName), without the device, inode or change time of the file it read, with no SHA-256,
// or to any name but a backup of that board in BackupFolder (isBackupName); every number as easld
// writes it. A file's device, inode and change time are whatever the file system gave it, any
// value of their types (a change time before 1970 negative, 0 one as well): each must be there,
// an integer of its type, of any sign.
// Every string in it is text (isText), asked before anything decodes it: a decoder reads what
// isn't text as U+FFFD, which the ledger would then hold in its place.
func parsePending(data []byte, id, commonDir string) (*pendingRun, error) {
	var held map[string]any
	err := distinctMembers(data)
	if err == nil && !isText(data) {
		err = errors.New("holds a string that isn't text")
	}
	if err == nil {
		err = decodeExact(data, &held)
	}
	if err != nil {
		return nil, fmt.Errorf("doesn't decode (%w)", err)
	}
	// heldMove is a move as the file holds it, its stamp's fields, which may hold any value, nil
	// when absent or null.
	type heldMove struct {
		backupMove
		Dev   *uint64 `json:"dev"`
		Ino   *uint64 `json:"ino"`
		Ctime *int64  `json:"ctime"`
	}
	var file struct {
		Board      string       `json:"board"`
		Run        MigrationRun `json:"run"`
		RunsBefore int          `json:"runsBefore"`
		Moves      []heldMove   `json:"moves"`
	}
	if err := json.Unmarshal(data, &file); err != nil {
		return nil, fmt.Errorf("isn't a migration run (%w)", err)
	}
	run := &file.Run
	if file.Board != id || file.RunsBefore < 0 || run.DryRun || len(run.NonGit) != 0 || len(run.Repos) != 1 || run.Repos[0].Board != id ||
		run.Repos[0].CommonDir != commonDir || run.Repos[0].Root != CanonicalRoot(commonDir) || run.Repos[0].ObjectsBefore < 0 {
		return nil, fmt.Errorf("isn't a run of board %s of %s", id, commonDir)
	}
	repo := run.Repos[0]
	var taken []string
	objects := repo.ObjectsBefore
	for i, l := range repo.Legacy {
		// The first board of the main checkout merged into a repository board of no objects stays
		// where it was; every other board of any objects moves (an offset), into a region unless
		// each of its objects is a group's member or an arrow.
		base := i == 0 && repo.ObjectsBefore == 0 && l.Anchor == anchorMain
		if !isLegacyAsMade(l) || slices.ContainsFunc(repo.Legacy[:i], func(o LegacyReport) bool { return o.Board == l.Board }) ||
			l.ObjectsAfter > math.MaxInt-objects || l.Status == "merged" && (l.Offset != nil) != (l.ObjectsBefore > 0 && !base) {
			return nil, fmt.Errorf("holds legacy board %q of %q, which isn't one", l.Board, l.Root)
		}
		if l.Status == "merged" {
			objects += l.ObjectsAfter
		}
		if l.Status != "conflict" {
			taken = append(taken, l.Board)
		}
	}
	if repo.ObjectsAfter != objects {
		return nil, fmt.Errorf("counts %d objects of board %s before it and %d after, as no run does", repo.ObjectsBefore, id, repo.ObjectsAfter)
	}
	if len(taken) == 0 || len(file.Moves) != len(taken) {
		return nil, fmt.Errorf("doesn't move the %d boards its run took in", len(taken))
	}
	moves := make([]backupMove, len(file.Moves))
	for i, h := range file.Moves {
		if h.Dev == nil || h.Ino == nil || h.Ctime == nil {
			return nil, fmt.Errorf("doesn't name the device, inode and change time of board %s's file", taken[i])
		}
		m := h.backupMove
		m.Dev, m.Ino, m.Ctime = *h.Dev, *h.Ino, *h.Ctime
		if m.Board != taken[i] || !isSourceName(m.Source, id) || len(m.SHA256) != 2*sha256.Size ||
			strings.Trim(m.SHA256, "0123456789abcdef") != "" || !isBackupName(m.Target, m.Board) {
			return nil, fmt.Errorf("doesn't move board %s's file to a backup of it in %s", taken[i], BackupFolder)
		}
		moves[i] = m
	}
	// Nothing in it missing, null, of another type, more than easld writes, or written otherwise.
	var written map[string]any
	again, err := pendingFile(id, run.json(), file.RunsBefore, moves)
	if err == nil {
		err = decodeExact(again, &written)
	}
	if err != nil || !reflect.DeepEqual(held, written) {
		return nil, errors.New("isn't a pending run as easld writes one")
	}
	return &pendingRun{board: id, commonDir: commonDir, run: held["run"].(map[string]any), runsBefore: file.RunsBefore, moves: moves}, nil
}

// isLegacyAsMade is whether l is a legacy board's report as a merge makes one (mergePathBoards):
// of a board whose id is its root's, in a live worktree, at an absolute path, labelled after its
// directory; anchored to the main checkout or to that worktree; merged, its objects then those
// it had and the region they went into, if any, which an offset moved them to; or backed up or
// in conflict, bringing nothing.
func isLegacyAsMade(l LegacyReport) bool {
	if !isPathBoard(l.Board, l.Root) || !l.WorktreeLive || !filepath.IsAbs(l.Worktree) || l.Label != filepath.Base(l.Worktree) ||
		l.Anchor != anchorMain && l.Anchor != anchorAbsolute || l.ObjectsBefore < 0 || l.Offset != nil && len(l.Offset) != 2 {
		return false
	}
	switch l.Status {
	case "merged":
		region := 0
		if l.Region != "" {
			region = 1
		}
		return l.ObjectsBefore < math.MaxInt && l.ObjectsAfter == l.ObjectsBefore+region && (l.Region == "" || l.Offset != nil)
	case "alreadyMerged", "conflict":
		return l.ObjectsAfter == 0 && l.Region == "" && l.Offset == nil && len(l.Unanchored) == 0
	}
	return false
}

// isPathBoard is whether id is the board id of a directory outside git at root (PathID), an
// absolute path.
func isPathBoard(id, root string) bool {
	return filepath.IsAbs(root) && PathID(root) == id
}

// isSourceName is whether name is one a move of a run of repository board id takes a board's file
// from (backupMove.Source): a name in the store, not a path, of a file the scan reads a board from
// (isBoardName), and not the repository board's own.
func isSourceName(name, id string) bool {
	return name == filepath.Base(name) && isBoardName(name) && name != id+".json"
}

// isBoardName is whether name is one the app reads a board from in the store: its pathExtension,
// as Foundation 6.1.3 tells it, `json` (RepoBoardMigration.run, BoardStore.storedPathBoards). It
// ends `.json` after something, and doesn't start `..`: Foundation gives `.json`, `..json` and
// `..x.json` no extension.
func isBoardName(name string) bool {
	return len(name) > len(".json") && strings.HasSuffix(name, ".json") && !strings.HasPrefix(name, "..")
}

// isBackupName is whether name is one backupName gives board id's file in BackupFolder:
// `<id>.json`, `<id>-<unix seconds>.json` or `<id>-<unix seconds>-<n>.json`, each number in
// decimal as %d writes it, n from 2 (backupName's third name and on).
func isBackupName(name, id string) bool {
	rest, ok := strings.CutPrefix(name, id)
	if ok {
		rest, ok = strings.CutSuffix(rest, ".json")
	}
	if !ok || rest == "" {
		return ok
	}
	if rest, ok = strings.CutPrefix(rest, "-"); !ok {
		return false
	}
	seconds, n, numbered := strings.Cut(rest, "-")
	return isDecimal(seconds, 0) && (!numbered || isDecimal(n, 2))
}

// isDecimal is whether s is a number from least up, in decimal as %d writes it: digits alone, the
// first not 0 unless it is the only one.
func isDecimal(s string, least int64) bool {
	v, err := strconv.ParseInt(s, 10, 64)
	return err == nil && v >= least && strconv.FormatInt(v, 10) == s
}

// storeScan is the store's board files as scanStore reads them.
type storeScan struct {
	// boards are the folder boards, by id: boards without `repo` whose id is their root's PathID,
	// each with the files it is in, whatever their names, as the app keeps the file it found
	// (BoardStore.storedPathBoards).
	boards map[string]storedBoard
	// repos are the names of the files holding a repository board, by the commonDir its repo names
	// (header.commonDir).
	repos map[string][]string
	// unsure are the names of files whose board easld can't tell, one decoder reading it otherwise
	// than another: naming its id, root or repo twice (errNamedTwice), or its repo's commonDir.
	unsure []string
	// ids are the names of the files holding each board the app reads in them, a repository's or
	// not, by its id as Swift compares it (swiftString).
	ids map[string][]string
	// legacy: the store holds a board the app's launch migration may take in, or a file easld
	// can't tell from one (legacyUnmigrated).
	legacy bool
}

// storedBoard is a folder board in the store as scanStore finds it: its root, and the names of
// the store's files that hold it, sorted.
type storedBoard struct {
	root  string
	files []string
}

// legacyUnmigrated is whether the store holds a board the app's launch migration may take in and
// no ledger is there yet: easld writes the first ledger, which would tell the app it had run, only
// to a store with none. The ledger is looked for, and, when there is none, the store scanned
// again, each time it is asked: the boards in the store are those on disk now, not what an
// earlier scan found, the one this load just made included (a board restored as the load read
// the boards it takes in). A ledger easld can't look for fails it.
func (s *Store) legacyUnmigrated(backups string) (bool, error) {
	ledger := filepath.Join(backups, LedgerFile)
	if _, err := os.Lstat(ledger); err == nil {
		return false, nil
	} else if !errors.Is(err, fs.ErrNotExist) {
		return false, fmt.Errorf("migration ledger %s can't be looked for (%w); the folder boards are left as they are", ledger, err)
	}
	scan, err := s.scanStore()
	if err != nil {
		return false, err
	}
	return scan.legacy, nil
}

// scanStore reads the store's board files on disk now, each as the app reads one (boardHeader):
// the folder boards, the repository boards and the files easld can't tell (storeScan), and
// whether there is a legacy board or a file easld can't tell from one, one that names its id, root
// or repo twice (errNamedTwice) too. A store easld can't list, or a board file in it easld can't
// read, fails, and is read again by the next load: either may be a board to take in, or a legacy
// board that leaves the store to the app. easld reads only a regular file there, through no
// symbolic link (readRegular): a symbolic link, wherever it points, a FIFO or a device is never
// opened, so nothing behind it is read and no scan waits on a FIFO's writer. easld can't tell what
// board such a file is, so it is no board to take in, and, as the app, which reads through a link,
// may find a legacy board there, one that leaves the store to the app too (legacyUnmigrated).
func (s *Store) scanStore() (*storeScan, error) {
	entries, err := os.ReadDir(s.Dir)
	if err != nil && !errors.Is(err, fs.ErrNotExist) {
		return nil, fmt.Errorf("board store %s can't be listed (%w); the folder boards are left as they are", s.Dir, err)
	}
	scan := &storeScan{boards: map[string]storedBoard{}, repos: map[string][]string{}, ids: map[string][]string{}}
	for _, e := range entries {
		if e.IsDir() || !isBoardName(e.Name()) {
			continue
		}
		path := filepath.Join(s.Dir, e.Name())
		data, _, _, err := readRegular(path)
		if errors.Is(err, fs.ErrNotExist) {
			continue
		}
		if errors.Is(err, errNotRegular) {
			scan.legacy = true
			continue
		}
		if err != nil {
			return nil, &Unreadable{Path: path, Err: err}
		}
		h, err := boardHeader(data)
		if err == nil {
			id := swiftString(h.id)
			scan.ids[id] = append(scan.ids[id], e.Name())
		}
		switch {
		case errors.Is(err, errNamedTwice):
			scan.legacy = true
			scan.unsure = append(scan.unsure, e.Name())
		case err != nil:
		case h.repo:
			if dir, ok := h.commonDir(); !ok {
				scan.unsure = append(scan.unsure, e.Name())
			} else if dir != "" {
				scan.repos[dir] = append(scan.repos[dir], e.Name())
			}
		case h.id != PathID(h.root):
			scan.legacy = true
		default:
			b, ok := scan.boards[h.id]
			if !ok {
				b.root = h.root
			}
			b.files = append(b.files, e.Name())
			scan.boards[h.id] = b
		}
	}
	return scan, nil
}

// headerKeys are the members of a board file's top-level object that tell which board it is, as
// the app's BoardStore.storedPathBoards decodes them: its id, root and repo (boardHeader).
var headerKeys = [...]string{"id", "root", "repo"}

// errNamedTwice is a board file whose top-level object names its id, root or repo twice: one
// decoder reads the first (Swift's JSONDecoder), another the last (Go's), so easld can't tell
// which board the app reads there.
var errNamedTwice = errors.New("names its id, root or repo twice")

// header is a board file as boardHeader reads it.
type header struct {
	id, root string
	// repo is whether its `repo` is there, not null: it is a repository's board.
	repo bool
	// repoValue is the token of its `repo`, as the text holds it; nil for none.
	repoValue []byte
	// format is the token of its first `format`, which the app's BoardFile.read reads; nil for none.
	format []byte
	// text is the file in UTF-8 (jsonUTF8), commas where those after a last member or element
	// are in it (scanJSON).
	text   []byte
	commas []int
}

// boardHeader is the board file data as the app's JSONDecoder reads which board it is
// (BoardStore.storedPathBoards): in the encoding JSONDecoder takes it to be in (jsonUTF8), one
// JSON value as JSONScanner reads one (scanJSON), each member of its top-level object named as
// JSONDecoder decodes the name (jsonString), its id, root and repo each the member named exactly
// so, `repo` and never `REPO` or `Repo` (Go's decoder, unlike Swift's, takes a member named in any
// case for a field), its id and root strings JSONDecoder decodes. An error when the app reads no
// board there, and errNamedTwice. The members' values are read where the text holds them, none
// decoded or copied but the id's and root's.
func boardHeader(data []byte) (h header, err error) {
	if h.text, err = jsonUTF8(data); err != nil {
		return h, err
	}
	var held [len(headerKeys)][]byte
	unnamed, twice := false, false
	h.commas, err = scanJSON(h.text, func(key, value []byte) {
		name, ok := jsonString(key)
		if !ok {
			unnamed = true
		} else if h.format == nil && string(name) == "format" {
			h.format = value
		}
		for i, k := range headerKeys {
			if string(name) == k {
				twice = twice || held[i] != nil
				if held[i] == nil {
					held[i] = value
				}
			}
		}
	})
	switch {
	case err != nil:
		return h, err
	case unnamed:
		// JSONDecoder decodes every name of the object it decodes.
		return h, errors.New("names a member JSONDecoder doesn't read")
	case twice:
		return h, errNamedTwice
	}
	var named [2][]byte
	for i := range named {
		var ok bool
		if named[i], ok = jsonString(held[i]); !ok {
			return h, errors.New("holds no id and root")
		}
	}
	h.id, h.root, h.repo = string(named[0]), string(named[1]), held[2] != nil && string(held[2]) != "null"
	h.repoValue = held[2]
	return h, nil
}

// version is the board's format as the app's BoardFile.read reads it.
func (h header) version() int {
	var v any
	if h.format == nil || json.Unmarshal(h.format, &v) != nil {
		return 0
	}
	f, _ := intOf(v)
	return f
}

// exactFormat is an error when the board's format is a number but no whole number within ±2^53
// (`9007199254740993`, `9.007199254740993e15`), however it is written: the app's BoardFile.read
// reads the integer it spells, easld a double (newer), so easld can't tell the format the app
// reads. Asked before version, so a format as exact as a double holds it (`4`, `4.0`, `4e0`)
// reads as the app does.
func (h header) exactFormat() error {
	if len(h.format) == 0 || h.format[0] != '-' && (h.format[0] < '0' || h.format[0] > '9') {
		return nil
	}
	if !wholeWithin(string(h.format), 1<<53) {
		return fmt.Errorf("format %s isn't a whole number within ±2^53: the app reads the integer it spells, which easld would read as a double", h.format)
	}
	return nil
}

// commonDir is the commonDir of the board's repo as the app's JSONDecoder reads it (RepoRecord):
// its member named exactly so, a string JSONDecoder decodes; "" when it names none or holds no
// such string (no repository board the app reads), and not ok when it names it twice (one decoder
// reads the first, another the last).
func (h header) commonDir() (string, bool) {
	var held []byte
	twice := false
	if _, err := scanJSON(h.repoValue, func(key, value []byte) {
		if name, ok := jsonString(key); ok && string(name) == "commonDir" {
			twice = twice || held != nil
			if held == nil {
				held = value
			}
		}
	}); err != nil {
		return "", true
	}
	if twice {
		return "", false
	}
	dir, _ := jsonString(held)
	return string(dir), true
}

// pathBoard is RepoBoardMigration.Legacy of identity `.path`: a stored path-keyed board, live in
// the worktree whose top level is top.
type pathBoard struct {
	file     string
	stamp    fileStamp // its file's (backupMove)
	sum      string    // the SHA-256 of its file's bytes, hex (backupMove)
	snap     *Snapshot
	top      string
	branch   *string
	modified time.Time // when its file was saved: the latest board's object keeps a shared key
}

// label is RepoBoardMigration.label: the worktree's directory name.
func (p pathBoard) label() string { return filepath.Base(p.top) }

// keySource is where an object came from, for keys two boards hold (uniqueKeys).
type keySource struct {
	board    string
	modified time.Time
	label    *string
}

// mergePathBoards is RepoBoardMigration.merge for boards of identity `.path`: the repository
// board (existing, else a new one at the canonical root) with boards merged in, and its report.
func mergePathBoards(boards []pathBoard, existing *Snapshot, existingModified time.Time, commonDir string, now time.Time) (*Snapshot, RepoReport) {
	canonical := CanonicalRoot(commonDir)
	var main *Worktree
	if w := Containing(canonical); w != nil && w.IsMain() && w.CommonDir == commonDir {
		main = w
	}
	target := existing
	if target == nil {
		format := Format
		target = &Snapshot{Format: &format, ID: RepoID(commonDir), Root: canonical, Objects: []model.Object{}}
	}
	target.MigrateFormat()
	target.Root = canonical
	repo := RepoRecord{CommonDir: commonDir, Worktrees: []WorktreeRecord{}}
	if target.Repo != nil {
		repo = *target.Repo
		repo.Worktrees = append([]WorktreeRecord{}, target.Repo.Worktrees...)
		if target.Repo.Merged != nil {
			repo.Merged = append([]string{}, target.Repo.Merged...)
		}
	}
	before := len(target.Objects)

	isMainCheckout := func(p pathBoard) bool {
		return main != nil && realPath(Standardized(p.top)) == realPath(Standardized(main.Toplevel))
	}
	base := -1
	if len(target.Objects) == 0 {
		for i, p := range boards {
			if isMainCheckout(p) {
				base = i
				break
			}
		}
	}
	var ordered []pathBoard
	var rest []pathBoard
	for i, p := range boards {
		if i == base {
			ordered = append(ordered, p)
		} else {
			rest = append(rest, p)
		}
	}
	sort.SliceStable(rest, func(i, j int) bool { return rest[i].label() < rest[j].label() })
	ordered = append(ordered, rest...)
	isBase := func(p pathBoard) bool { return base >= 0 && p.file == boards[base].file }

	var reports []LegacyReport
	placed, hasPlaced := extent(target.Objects)
	// Keys and ids as Swift compares them (swiftString): a Dictionary or a Set of them holds two
	// spellings Swift holds equal once.
	sources := map[string]keySource{}
	for _, o := range target.Objects {
		sources[swiftString(o.ID)] = keySource{board: target.ID, modified: existingModified}
	}
	for _, p := range ordered {
		snap := p.snap
		label := p.label()
		anchor := anchorAbsolute
		if isBase(p) || isMainCheckout(p) {
			anchor = anchorMain
		}
		entry := LegacyReport{Board: snap.ID, Root: snap.Root, Label: label, Branch: p.branch, Anchor: anchor, Worktree: p.top, WorktreeLive: true,
			Temporary: isTemporary(p.top), Status: "merged", ObjectsBefore: len(snap.Objects), Unanchored: []string{}}
		if slices.Contains(repo.Merged, snap.ID) {
			entry.Status = "alreadyMerged"
			reports = append(reports, entry)
			continue
		}
		// An object whose id one of the board's objects has, as Swift compares ids (`obj_café` and
		// `obj_cafe\u0301` are one), leaves the board unmerged.
		taken := map[string]bool{}
		for _, o := range target.Objects {
			taken[swiftString(o.ID)] = true
		}
		if slices.ContainsFunc(snap.Objects, func(o model.Object) bool { return taken[swiftString(o.ID)] }) {
			entry.Status = "conflict"
			reports = append(reports, entry)
			continue
		}

		r := rerooter{oldRoot: Standardized(snap.Root), top: p.top, live: true, anchor: anchor, destinationRoot: Standardized(target.Root)}
		r.knowledgeDiagrams = map[string]bool{}
		for _, o := range snap.Objects {
			if o.Type == model.Diagram && o.Props["kind"] == "graph" {
				r.knowledgeDiagrams[swiftString(o.ID)] = true
			}
		}
		objects := make([]model.Object, len(snap.Objects))
		for i, o := range snap.Objects {
			objects[i] = o.Clone()
		}
		migrated := Snapshot{Format: snap.Format, Objects: objects}
		migrated.MigrateFormat()
		for i, o := range objects {
			objects[i] = r.reroot(o)
		}
		tray := make([]model.Mention, len(snap.Tray))
		for i, m := range snap.Tray {
			tray[i] = r.rerootMention(m)
		}

		var region *model.Object
		if !isBase(p) && len(objects) > 0 {
			// Every object of the board moves right of what is placed, top-aligned with it,
			// inside a group titled with its worktree.
			grouped := map[string]bool{}
			for _, o := range objects {
				if o.Type != model.Group {
					continue
				}
				if spec, ok := route.ParseGroup(o.Props); ok {
					for _, id := range spec.Members {
						grouped[swiftString(id)] = true
					}
				}
			}
			var members []string
			var memberFrames, all []model.Frame
			for _, o := range objects {
				all = append(all, o.Frame)
				if !grouped[swiftString(o.ID)] && o.Type != model.Arrow {
					members = append(members, o.ID)
					memberFrames = append(memberFrames, o.Frame)
				}
			}
			bounds, ok := union(memberFrames)
			if !ok {
				bounds, _ = union(all)
			}
			inset := route.GroupDefaultPadding
			dx, dy := 0.0, 0.0
			if hasPlaced {
				dx = placed.MaxX() + regionGap - (bounds.X - inset)
				dy = placed.Y - (bounds.Y - inset - route.GroupTitleHeight)
			}
			dz := 0.0
			if len(target.Objects) > 0 {
				dz = maxZ(target.Objects, 0) + 1 - minZ(objects, 0)
			}
			for i := range objects {
				objects[i] = shifted(objects[i], dx, dy, dz)
			}
			if len(members) > 0 {
				list := make([]any, len(members))
				for i, id := range members {
					list[i] = id
				}
				region = &model.Object{
					ID: model.NewID("obj"), Type: model.Group, Rev: 1, CreatedBy: model.Actor{Kind: "user"}, CreatedAt: now, UpdatedAt: now,
					Frame: model.Frame{X: bounds.X + dx - inset, Y: bounds.Y + dy - inset - route.GroupTitleHeight,
						W: bounds.W + 2*inset, H: bounds.H + 2*inset + route.GroupTitleHeight},
					Z:     maxZ(objects, 0) + 1,
					Props: map[string]any{"members": list, "title": label, "key": "worktree:" + label},
				}
			}
			entry.Offset = []float64{dx, dy}
		}
		if region != nil {
			objects = append(objects, *region)
			// A throwaway checkout's region stays marked until the user has seen it.
			if entry.Temporary {
				message := fmt.Sprintf("From a temporary worktree (%s): delete this region if you don't need it", p.top)
				target.Attention = append(target.Attention, Attention{Object: region.ID, Message: &message, RaisedAt: now})
			}
		}
		for _, o := range objects {
			sources[swiftString(o.ID)] = keySource{board: snap.ID, modified: p.modified, label: &label}
		}
		target.Objects = append(target.Objects, objects...)
		if e, ok := extent(objects); ok {
			if hasPlaced {
				placed, _ = union([]model.Frame{placed, e})
			} else {
				placed, hasPlaced = e, true
			}
		}

		target.Tray = uniqueBy(append(append([]model.Mention{}, target.Tray...), tray...), func(m model.Mention) string { return swiftString(m.ID) })
		target.HasTray = true
		target.Attention = uniqueBy(append(append([]Attention{}, target.Attention...), snap.Attention...), func(a Attention) string { return swiftString(a.Object) })
		if len(target.Attention) == 0 {
			target.Attention = nil
		}
		target.FinalAnswers = mergedMap(target.FinalAnswers, snap.FinalAnswers)
		target.TurnErrors = mergedMap(target.TurnErrors, snap.TurnErrors)
		target.LifecycleSeq = mergedMap(target.LifecycleSeq, snap.LifecycleSeq)
		target.RelaunchedAgents = unionTiles(target.RelaunchedAgents, snap.RelaunchedAgents)
		target.ExitedAgents = unionTiles(target.ExitedAgents, snap.ExitedAgents)
		// Renamed terminals' old names and their unacknowledged messages come along: a message
		// the board drops is neither delivered nor bounced.
		target.Aliases = mergedMap(target.Aliases, snap.Aliases)
		target.Messages = r.mergeQueues(target.Messages, snap.Messages)
		target.HTMLMessages = r.mergeQueues(target.HTMLMessages, snap.HTMLMessages)
		if theirs := snap.PromptTarget; theirs != nil {
			ours := PromptTargetState{FocusOrder: []string{}}
			if target.PromptTarget != nil {
				ours = *target.PromptTarget
			}
			// The base board's terminals stay the most recently focused.
			if isBase(p) {
				ours.FocusOrder = append(append([]string{}, ours.FocusOrder...), theirs.FocusOrder...)
			} else {
				ours.FocusOrder = append(append([]string{}, theirs.FocusOrder...), ours.FocusOrder...)
			}
			if ours.Chosen == "" {
				ours.Chosen = theirs.Chosen
			}
			target.PromptTarget = &ours
		}
		target.Revision = max(target.Revision, snap.Revision)
		if !(anchor == anchorMain && isMainCheckout(p)) || region != nil {
			path := Normalized(p.top)
			regionID := ""
			if region != nil {
				regionID = region.ID
			}
			if i := slices.IndexFunc(repo.Worktrees, func(w WorktreeRecord) bool { return sameString(w.Path, path) && sameBranchString(w.Branch, p.branch) }); i >= 0 {
				if regionID != "" {
					repo.Worktrees[i].Region = regionID
				}
			} else {
				repo.Worktrees = append(repo.Worktrees, WorktreeRecord{Path: path, Branch: p.branch, Region: regionID})
			}
		}
		repo.Merged = append(repo.Merged, snap.ID)
		entry.ObjectsAfter = len(objects)
		if region != nil {
			entry.Region = region.ID
		}
		entry.Unanchored = r.unanchored
		reports = append(reports, entry)
	}
	renames := uniqueKeys(target.Objects, sources)
	format := Format
	target.Format = &format
	target.Repo = &repo
	report := RepoReport{Board: target.ID, Root: canonical, CommonDir: commonDir, ObjectsBefore: before, ObjectsAfter: len(target.Objects),
		Legacy: reports, KeyRenames: renames}
	return target, report
}

// uniqueKeys is RepoBoardMigration.uniqueKeys: one holder per `props.key`, the object from the
// board saved last keeps it, every other becomes `<key>@<its board's worktree>` (a further `-2`,
// `-3` when that is taken too). Keys and ids are compared, and sorted, as Swift compares them
// (swiftString), so two spellings Swift holds equal are one key, spelled as its first holder spells
// it, as the app's Dictionary of them keeps it.
func uniqueKeys(objects []model.Object, sources map[string]keySource) []KeyRename {
	type holder struct {
		key     string
		indices []int
	}
	holders := map[string]*holder{}
	for i, o := range objects {
		if key, _ := o.Props["key"].(string); key != "" {
			if h, ok := holders[swiftString(key)]; ok {
				h.indices = append(h.indices, i)
			} else {
				holders[swiftString(key)] = &holder{key: key, indices: []int{i}}
			}
		}
	}
	taken := map[string]bool{}
	for key := range holders {
		taken[key] = true
	}
	source := func(i int) (keySource, bool) {
		s, ok := sources[swiftString(objects[i].ID)]
		return s, ok
	}
	renames := []KeyRename{}
	for _, h := range slices.SortedFunc(maps.Values(holders), func(a, b *holder) int { return compareStrings(a.key, b.key) }) {
		if len(h.indices) < 2 {
			continue
		}
		ranked := append([]int{}, h.indices...)
		sort.SliceStable(ranked, func(a, b int) bool {
			x, _ := source(ranked[a])
			y, _ := source(ranked[b])
			if !x.modified.Equal(y.modified) {
				return x.modified.After(y.modified)
			}
			return compareStrings(objects[ranked[a]].ID, objects[ranked[b]].ID) < 0
		})
		for _, i := range ranked[1:] {
			source, known := source(i)
			label := "repo"
			if source.label != nil {
				label = *source.label
			}
			base := h.key + "@" + label
			renamed, n := base, 2
			for taken[swiftString(renamed)] {
				renamed = fmt.Sprintf("%s-%d", base, n)
				n++
			}
			taken[swiftString(renamed)] = true
			if objects[i].Props == nil {
				objects[i].Props = map[string]any{}
			}
			objects[i].Props["key"] = renamed
			board := ""
			if known {
				board = source.board
			}
			renames = append(renames, KeyRename{Object: objects[i].ID, Board: board, From: h.key, To: renamed})
		}
	}
	return renames
}

// sameBranchString is whether a and b are one branch, or none, branches compared as Swift compares
// strings (sameString).
func sameBranchString(a, b *string) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return sameString(*a, *b)
}

// isTemporary is RepoBoardMigration.isTemporary: the worktree is (was) in a temporary directory.
func isTemporary(path string) bool {
	real := realPath(Standardized(path))
	return strings.HasPrefix(real, "/private/tmp/") || strings.HasPrefix(real, "/private/var/folders/")
}

// shifted is RepoBoardMigration.shifted: an object moved by (dx, dy) and its z by dz; an arrow's
// point-bound ends move with it.
func shifted(o model.Object, dx, dy, dz float64) model.Object {
	o.Frame.X += dx
	o.Frame.Y += dy
	o.Z += dz
	if o.Type == model.Arrow && o.Props != nil {
		for _, end := range []string{"from", "to"} {
			m, _ := o.Props[end].(map[string]any)
			point, _ := m["point"].([]any)
			if len(point) != 2 {
				continue
			}
			x, ok1 := point[0].(float64)
			y, ok2 := point[1].(float64)
			if !ok1 || !ok2 {
				continue
			}
			o.Props[end] = map[string]any{"point": []any{x + dx, y + dy}}
		}
	}
	return o
}

// extent is RepoBoardMigration.extent: the bounds of what the objects draw (arrows follow their
// ends, so they don't count unless nothing else is there).
func extent(objects []model.Object) (model.Frame, bool) {
	var drawn, all []model.Frame
	for _, o := range objects {
		all = append(all, o.Frame)
		if o.Type != model.Arrow {
			drawn = append(drawn, o.Frame)
		}
	}
	if f, ok := union(drawn); ok {
		return f, true
	}
	return union(all)
}

func union(frames []model.Frame) (model.Frame, bool) {
	if len(frames) == 0 {
		return model.Frame{}, false
	}
	u := frames[0]
	for _, f := range frames[1:] {
		x, y := min(u.X, f.X), min(u.Y, f.Y)
		u = model.Frame{X: x, Y: y, W: max(u.MaxX(), f.MaxX()) - x, H: max(u.MaxY(), f.MaxY()) - y}
	}
	return u, true
}

// maxZ and minZ are the objects' highest and lowest z, or `none` without objects.
func maxZ(objects []model.Object, none float64) float64 {
	if len(objects) == 0 {
		return none
	}
	z := objects[0].Z
	for _, o := range objects[1:] {
		z = max(z, o.Z)
	}
	return z
}

func minZ(objects []model.Object, none float64) float64 {
	if len(objects) == 0 {
		return none
	}
	z := objects[0].Z
	for _, o := range objects[1:] {
		z = min(z, o.Z)
	}
	return z
}

// unionTiles is the union of two tile lists as the app's `Array(Set(ours + theirs)).sorted()` is:
// tiles compared, and sorted, as Swift compares strings (swiftString), the first spelling of one
// kept; ours (nil included) when theirs is empty.
func unionTiles(ours, theirs []string) []string {
	if len(theirs) == 0 {
		return ours
	}
	seen := map[string]bool{}
	var out []string
	for _, tile := range slices.Concat(ours, theirs) {
		if key := swiftString(tile); !seen[key] {
			seen[key] = true
			out = append(out, tile)
		}
	}
	slices.SortFunc(out, compareStrings)
	return out
}

// mergedMap is ours with theirs' entries it lacks, keys compared as Swift compares them
// (swiftString: a Dictionary's merging keeps ours' key and value for theirs' of a key Swift holds
// equal); nil when that is empty.
func mergedMap[V any](ours, theirs map[string]V) map[string]V {
	out := map[string]V{}
	held := map[string]bool{}
	for k, v := range ours {
		out[k] = v
		held[swiftString(k)] = true
	}
	for k, v := range theirs {
		if !held[swiftString(k)] {
			out[k] = v
		}
	}
	if len(out) == 0 {
		return nil
	}
	return out
}

func uniqueBy[T any](list []T, key func(T) string) []T {
	seen := map[string]bool{}
	out := []T{}
	for _, v := range list {
		if k := key(v); !seen[k] {
			seen[k] = true
			out = append(out, v)
		}
	}
	return out
}

func sortedKeys[V any](m map[string]V) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return keys
}

// Rerooter anchors (Rerooter.Anchor.name) a path-keyed board can have: it names no branch.
const (
	anchorMain     = "main"     // the main checkout: paths relative to the new root
	anchorAbsolute = "worktree" // another worktree: paths absolute in it
)

// rerooter is Rerooter for a board without a branch (anchor main or absolute): it rewrites a
// path-keyed board's paths for the repository board's root.
type rerooter struct {
	oldRoot, top string
	live         bool
	anchor       string
	// destinationRoot is the board that will build the diagram next, not this worktree's top.
	destinationRoot   string
	unanchored        []string
	knowledgeDiagrams map[string]bool
}

// absolute is `path` as written on the old board, absolute.
func (r *rerooter) absolute(path string) string {
	if strings.HasPrefix(path, "/") {
		return path
	}
	return Standardized(r.oldRoot + "/" + path)
}

// repoRelative is `path` relative to the repository's top level, when it lies in the worktree.
func (r *rerooter) repoRelative(path string) (string, bool) {
	abs := r.absolute(path)
	if strings.HasPrefix(abs, r.top+"/") {
		return abs[len(r.top)+1:], true
	}
	return "", false
}

// tilePath is Rerooter.tilePath without a branch: relative to the repository from the main
// checkout, else absolute in the worktree.
func (r *rerooter) tilePath(path, what string) string {
	if strings.HasPrefix(path, "/") {
		return path
	}
	if r.anchor == anchorMain {
		if rel, ok := r.repoRelative(path); ok {
			return rel
		}
	}
	return r.pinned(r.absolute(path), what)
}

// worktreePath is Rerooter.worktreePath: a path nothing anchors by branch (an image).
func (r *rerooter) worktreePath(path, what string) string { return r.tilePath(path, what) }

// pinned is an absolute path in the worktree, reported when that worktree is gone or the path is.
func (r *rerooter) pinned(path, what string) string {
	if !r.live || !exists(path) {
		r.unanchored = append(r.unanchored, what+": "+path)
	}
	return path
}

// rootPath is Rerooter.rootPath: a `root` prop, relative to the new root in the main checkout,
// else absolute.
func (r *rerooter) rootPath(path, what string) string {
	if r.anchor == anchorMain {
		if rel, ok := r.repoRelative(path); ok {
			if rel == "" {
				return "."
			}
			return rel
		}
	}
	abs := r.absolute(path)
	if !exists(abs) {
		r.unanchored = append(r.unanchored, what+": "+abs)
	}
	return abs
}

// reroot is Rerooter.reroot(_:branch:) with no branch. o is the caller's own copy.
func (r *rerooter) reroot(o model.Object) model.Object {
	props := o.Props
	if props == nil {
		return o
	}
	what := o.ID + " " + string(o.Type)
	switch o.Type {
	case model.Code:
		if path, ok := props["path"].(string); ok {
			props["path"] = r.tilePath(path, what)
		}
		if history, ok := props["history"].([]any); ok {
			for i, entry := range history {
				fields, _ := entry.(map[string]any)
				if path, ok := fields["path"].(string); ok {
					fields["path"] = r.tilePath(path, what+" history")
					history[i] = fields
				}
			}
		}
	case model.Note, model.HTML:
		// A note's relative images and links resolve against its root, the board's when it
		// names none: the old root, unless that is the new one.
		if root, _ := props["root"].(string); root != "" {
			props["root"] = r.rootPath(root, what)
		} else if r.anchor == anchorAbsolute || r.place() != "" {
			props["root"] = r.rootPath(r.oldRoot, what)
		}
	case model.Changes:
		if root, _ := props["root"].(string); root != "" {
			props["root"] = r.rootPath(root, what)
			break
		}
		// Paths and Viewed keys were relative to the old root.
		place := r.place()
		moved := func(path string) string {
			switch {
			case strings.HasPrefix(path, "/"):
				return path
			case r.anchor == anchorAbsolute:
				return r.absolute(path)
			case place == "":
				return path
			}
			return place + "/" + path
		}
		if r.anchor == anchorAbsolute {
			props["root"] = r.rootPath(r.oldRoot, what)
		} else if paths, ok := props["paths"].([]any); ok {
			for i, p := range paths {
				if s, ok := p.(string); ok {
					paths[i] = moved(s)
				}
			}
		}
		if viewed, ok := props["viewed"].(map[string]any); ok {
			out := map[string]any{}
			for _, k := range sortedKeys(viewed) {
				if _, dup := out[moved(k)]; !dup {
					out[moved(k)] = viewed[k]
				}
			}
			props["viewed"] = out
		}
	case model.Image:
		if path, ok := props["path"].(string); ok {
			props["path"] = r.worktreePath(path, what)
		}
	case model.Video:
		for _, key := range []string{"path", "poster"} {
			path, ok := props[key].(string)
			if ok && IsRelativeFileReference(path) {
				props[key] = r.worktreePath(path, what)
			}
		}
	case model.Diagram:
		if props["kind"] == "graph" {
			break
		}
		// Its file, the graph as last computed (node paths and ids, its aim) and the nodes it
		// expanded, as the repository board's next build writes them (moved), so that build
		// finds them again: nothing anchors a diagram by branch.
		if path, ok := props["path"].(string); ok {
			rebased := r.moved(path)
			if strings.HasPrefix(rebased, "/") && !strings.HasPrefix(path, "/") {
				rebased = r.pinned(rebased, what)
			}
			props["path"] = rebased
		}
		if expanded, ok := props["expanded"].([]any); ok {
			for i, id := range expanded {
				if id, ok := id.(string); ok {
					expanded[i] = r.nodeID(id)
				}
			}
		}
		graph, _ := props["graph"].(map[string]any)
		if aim, ok := graph["aim"].(map[string]any); ok {
			if path, ok := aim["path"].(string); ok {
				aim["path"] = r.moved(path)
			}
		}
		if root, ok := graph["root"].(string); ok {
			graph["root"] = r.nodeID(root)
		}
		nodes, _ := graph["nodes"].([]any)
		for _, node := range nodes {
			if fields, ok := node.(map[string]any); ok {
				if id, ok := fields["id"].(string); ok {
					fields["id"] = r.nodeID(id)
				}
				if path, ok := fields["path"].(string); ok {
					fields["path"] = r.moved(path)
				}
			}
		}
		edges, _ := graph["edges"].([]any)
		for _, edge := range edges {
			if fields, ok := edge.(map[string]any); ok {
				for _, end := range []string{"from", "to"} {
					if id, ok := fields[end].(string); ok {
						fields[end] = r.nodeID(id)
					}
				}
			}
		}
	case model.Arrow:
		// An end bound to a diagram's node names it by id.
		for _, end := range []string{"from", "to"} {
			if binding, ok := props[end].(map[string]any); ok {
				if target, _ := binding["object"].(string); r.knowledgeDiagrams[swiftString(target)] {
					continue
				}
				if node, ok := binding["node"].(string); ok {
					binding["node"] = r.nodeID(node)
				}
			}
		}
	case model.Terminal:
		if cwd, _ := props["cwd"].(string); cwd != "" {
			dir := r.absolute(cwd)
			props["cwd"] = dir
			if !r.live || !IsDirectory(dir) {
				r.unanchored = append(r.unanchored, what+" cwd: "+dir)
			}
			if _, has := props["worktree"]; !has && (dir == r.top || strings.HasPrefix(dir, r.top+"/")) {
				props["worktree"] = Normalized(r.top)
			}
		}
	}
	return o
}

// place is the old root relative to the worktree's top level ("" when it is the top level).
func (r *rerooter) place() string {
	if strings.HasPrefix(r.oldRoot, r.top+"/") {
		return r.oldRoot[len(r.top)+1:]
	}
	return ""
}

// moved is Rerooter.moved: as Board.RelativePath and the destination board's next diagram
// build write it, relative to that board's root when beneath it as written or through symlinks,
// including nested linked worktrees; standardized and absolute otherwise.
func (r *rerooter) moved(path string) string {
	abs := Standardized(r.absolute(path))
	if strings.HasPrefix(abs, r.destinationRoot+"/") {
		return abs[len(r.destinationRoot)+1:]
	}
	real, realRoot := realPath(abs), realPath(r.destinationRoot)
	if strings.HasPrefix(real, realRoot+"/") {
		return real[len(realRoot)+1:]
	}
	return abs
}

// nodeID is Rerooter.nodeID: a diagram node's id, `<path>#<symbol>` (CallGraphBuilder), its path
// moved as the node's is, so the diagram's next build finds its nodes, expansions and bound
// arrows again.
func (r *rerooter) nodeID(id string) string {
	path, symbol, found := strings.Cut(id, "#")
	if !found {
		return id
	}
	return r.moved(path) + "#" + symbol
}

// rerootMention is Rerooter.reroot(_: Mention): a staged code or image mention's path, rewritten
// as its tile's.
func (r *rerooter) rerootMention(m model.Mention) model.Mention {
	kind, _ := m.Target["kind"].(string)
	path, ok := m.Target["path"].(string)
	if !ok || (kind != "code" && kind != "image") {
		return m
	}
	target, _ := model.Clone(m.Target).(map[string]any)
	if kind == "code" {
		target["path"] = r.tilePath(path, "tray "+m.ID)
	} else {
		target["path"] = r.worktreePath(path, "tray "+m.ID)
	}
	m.Target = target
	return m
}

// mergeQueues appends from's queues to into's, terminal by terminal, their mentions rerooted, a
// terminal's into the queue of the terminal Swift holds equal (swiftString); nil when both are
// empty.
func (r *rerooter) mergeQueues(into, from map[string][]Message) map[string][]Message {
	for _, tile := range sortedKeys(from) {
		if into == nil {
			into = map[string][]Message{}
		}
		key := tile
		for held := range into {
			if sameString(held, tile) {
				key = held
				break
			}
		}
		for _, m := range from[tile] {
			mentions := make([]model.Mention, len(m.Mentions))
			for i, men := range m.Mentions {
				mentions[i] = r.rerootMention(men)
			}
			m.Mentions = mentions
			into[key] = append(into[key], m)
		}
	}
	return into
}

// backUp is RepoBoardMigration.backUp for each of p's moves, as the board's saves wait (writeMu):
// the file the run took in moves to BackupFolder (Store.move). A file of a board opened since the
// run read it (loaded: its next save would bring it back) is left as it is.
func (s *Store) backUp(p *pendingRun, verify func() error, now time.Time) error {
	s.writeMu.Lock()
	defer s.writeMu.Unlock()
	for i, m := range p.moves {
		if s.loaded[m.Board] {
			continue
		}
		if err := s.move(p, i, verify, now); err != nil {
			return err
		}
	}
	return nil
}

// move is the file of p's ith move, m, moved from the store to m.Target in BackupFolder, never over
// a file: linked there, BackupFolder synced, then unlinked from the store. When another file has
// that name (a symbolic link too, wherever it points), the file goes to the first name there that
// no file has (freeBackup), and that name is m.Target, written to p's pending file (persist) before
// the file is linked to it, so a run finished later knows where the file went. Only the file the
// run read moves (backupMove.original), unchanged since (its ctime m's) unless an earlier try
// linked it: a file no longer at m.Source, or another there (a board made since where the board
// was, as the standalone board of a directory that left the repository, its bytes those read or
// not, its inode too once the file read was removed), a symbolic link, or the file rewritten or
// changed, is left as it is. A try that stopped once it had linked the file to m.Target, the same
// regular file under both names, is finished as one that linked it: BackupFolder synced, then the
// file unlinked from the store, and only while both names are still that file's. That name may
// as well be a board restored at m.Source as a hard link to its backup, which easld can't tell
// from it (the link changed the file, as the try's did): the name is unlinked only while the
// board's folder is still the repository's (pendingRun.owns), whose board took the board in, and
// stays, with the backup, once the folder has left it. That is asked of any file about to be
// unlinked, the one this try linked as well as one an earlier try did, as the last check before
// the unlink, after the backup folder is synced: a folder that left the repository since the
// run was written, or as the folder was synced, keeps its name in the store. Each check is made
// just before the step it guards, not atomically with it: it keeps a file that changed between
// openings, or between a try's steps, where it is, not one another process puts at m.Source, or
// a folder that leaves the repository, as the step is taken.
//
// easld tells the file by its device and inode, which every name of a file reports, as POSIX has a
// file system do. On one that doesn't report a file's hard links as one file (FUSE's without
// use_ino, which numbers a name, not a file), the backup a try linked isn't reported as the file,
// and a file at m.Target holding the bytes read can't be told from that link: the move fails
// (unverified), both names and the run left as they are, rather than taking the file for backed
// up or changed since, until the file system reports the link as the file or one name is gone.
// Such a file system may number the file otherwise once it has forgotten its name (remounted): a
// file at m.Source holding the bytes read, of another inode, is the one a try linked when it is
// the file at m.Target too, and its move is finished as that try's (renumbered).
func (s *Store) move(p *pendingRun, i int, verify func() error, now time.Time) error {
	m := &p.moves[i]
	source, backups := filepath.Join(s.Dir, m.Source), filepath.Join(s.Dir, BackupFolder)
	at, read, err := m.original(source)
	if err != nil {
		return err
	}
	var linked bool
	if at == nil {
		if at, err = m.renumbered(source, filepath.Join(backups, m.Target)); err != nil || at == nil {
			return err
		}
		linked = true
	} else if linked, err = isSameRegular(filepath.Join(backups, m.Target), at); err != nil {
		return err
	} else if !linked {
		// A file at m.Target holding the file's bytes may be its link, an earlier try's, on a file
		// system that doesn't report it as the file: easld can't tell it from a copy.
		if copied, err := holds(filepath.Join(backups, m.Target), m.SHA256); err != nil {
			return err
		} else if copied {
			return m.unverified(source, filepath.Join(backups, m.Target))
		}
		// A lost backup link and a replacement that reused the inode can both explain the newer change time.
		if read.ctime != m.Ctime {
			if !m.Linking || !p.owns(m.Board) {
				return nil
			}
			return fmt.Errorf("board %s's file %s changed and has no verified backup at %s; the source and migration receipt are left in place", m.Board, source, filepath.Join(backups, m.Target))
		}
	}
	// The backup at m.Source may be a board restored there as a link to it, unless its folder is
	// still the repository's.
	if linked && !p.owns(m.Board) {
		return nil
	}
	firstLink := !linked && !m.Linking
	if firstLink {
		// A hard link changes ctime even if the backup name doesn't survive a crash.
		m.Linking = true
		if err := p.persist(); err != nil {
			return err
		}
	}
	for n := 0; !linked; n++ {
		err := link(source, filepath.Join(backups, m.Target))
		if err == nil {
			break
		}
		if !errors.Is(err, fs.ErrExist) {
			if firstLink {
				m.Linking = false
				return errors.Join(err, p.persist())
			}
			return err
		}
		name, next, err := freeBackup(backups, m.Board, now, n)
		if err != nil {
			return err
		}
		m.Target, n = name, next
		if err := p.persist(); err != nil {
			return err
		}
	}
	if err := syncDir(backups); err != nil {
		return err
	}
	// Linked, by this try or an earlier one, the backup is the file: one that isn't is a file
	// system's that doesn't report it as the file, or another file put in its place.
	if backedUp, err := isSameRegular(filepath.Join(backups, m.Target), at); err != nil {
		return err
	} else if !backedUp {
		return m.unverified(source, filepath.Join(backups, m.Target))
	}
	// Another file at m.Source now: the file read is backed up, and the other stays.
	if still, err := isSameRegular(source, at); err != nil || !still {
		return err
	}
	// The folder may have left the repository since we made or verified the link.
	if !p.owns(m.Board) {
		return nil
	}
	if err := verify(); err != nil {
		return err
	}
	return os.Remove(source)
}

// owns is whether board's folder, the root p's run reports it at, is a folder of p's repository
// now, as each board a merge takes in is (mergeIntoRepositoryBoard): its board is the repository
// board's, which backs up any file of it in the store.
func (p *pendingRun) owns(board string) bool {
	for _, l := range legacyEntries(p.run) {
		if l["board"] != board {
			continue
		}
		root, _ := l["root"].(string)
		if !IsDirectory(root) {
			return false
		}
		w := Containing(Standardized(root))
		return w != nil && w.CommonDir == p.commonDir
	}
	return false
}

// unverified is the error of m's move when its backup, at target, linked there by a try or holding
// the bytes of its file at source, isn't reported as that file (its device and inode), as on a
// file system that doesn't report a file's hard links as one file (move): both names stay, the
// run pending.
func (m *backupMove) unverified(source, target string) error {
	return fmt.Errorf("board %s's file %s isn't backed up: %s isn't reported as the same file (its device and inode), as a file system that doesn't report a file's hard links as one file reports a link (FUSE's without use_ino); both are left as they are, the migration run pending", m.Board, source, target)
}

// original is the file at path, and its stamp, when it is the one m moves: the regular file the
// run read, not a symbolic link to it (openRegular), of m's device and inode, its bytes' SHA-256
// m's; nil when there is none there, or another.
func (m *backupMove) original(path string) (fs.FileInfo, fileStamp, error) {
	f, info, err := openRegular(path)
	if errors.Is(err, fs.ErrNotExist) || errors.Is(err, errNotRegular) {
		return nil, fileStamp{}, nil
	}
	if err != nil {
		return nil, fileStamp{}, err
	}
	defer f.Close()
	stamp, err := stampOf(f)
	if err != nil || stamp.dev != m.Dev || stamp.ino != m.Ino {
		return nil, fileStamp{}, err
	}
	if sum, err := sha256Hex(f); err != nil || sum != m.SHA256 {
		return nil, fileStamp{}, err
	}
	return info, stamp, nil
}

// renumbered is the file at source when it is the one m moves though not of m's device and inode,
// as a file system that numbers a name, not a file (FUSE's without use_ino), reports it once it has
// forgotten the name (remounted): a regular file holding the bytes read that is the file at target
// too, one file under both names as the file system reports them now, as only a try that linked it
// there leaves it. nil when there is none: no regular file there holding those bytes, or one that
// target doesn't hold, which holds nothing, another file, or the file read itself (m's device and
// inode: moved, and another file made at source since). A file at target holding the bytes read
// that is reported as neither can't be told from that try's link (unverified).
func (m *backupMove) renumbered(source, target string) (fs.FileInfo, error) {
	f, info, err := openRegular(source)
	if errors.Is(err, fs.ErrNotExist) || errors.Is(err, errNotRegular) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	defer f.Close()
	if sum, err := sha256Hex(f); err != nil || sum != m.SHA256 {
		return nil, err
	}
	backup, err := os.Lstat(target)
	switch {
	case errors.Is(err, fs.ErrNotExist):
		return nil, nil
	case err != nil:
		return nil, err
	case !backup.Mode().IsRegular():
		return nil, nil
	case os.SameFile(info, backup):
		return info, nil
	}
	if st, ok := backup.Sys().(*syscall.Stat_t); ok && uint64(st.Dev) == m.Dev && uint64(st.Ino) == m.Ino {
		return nil, nil
	}
	if copied, err := holds(target, m.SHA256); err != nil || !copied {
		return nil, err
	}
	return nil, m.unverified(source, target)
}

// isSameRegular is whether the file at path, not followed if it is a symbolic link, is a regular
// file and the one file describes; false when there is none.
func isSameRegular(path string, file fs.FileInfo) (bool, error) {
	info, err := os.Lstat(path)
	if errors.Is(err, fs.ErrNotExist) {
		return false, nil
	}
	return err == nil && info.Mode().IsRegular() && os.SameFile(file, info), err
}

// holds is whether the regular file at path, not followed if it is a symbolic link (openRegular),
// holds the bytes whose SHA-256 (hex) is sum; false when there is none.
func holds(path, sum string) (bool, error) {
	f, _, err := openRegular(path)
	if errors.Is(err, fs.ErrNotExist) || errors.Is(err, errNotRegular) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	defer f.Close()
	got, err := sha256Hex(f)
	return err == nil && got == sum, err
}

// sha256Hex is the SHA-256 (hex) of what r reads.
func sha256Hex(r io.Reader) (string, error) {
	h := sha256.New()
	if _, err := io.Copy(h, r); err != nil {
		return "", err
	}
	return hex.EncodeToString(h.Sum(nil)), nil
}

// fileStamp tells a file from every other: its device and inode, and when it last changed (its
// ctime, in nanoseconds since 1970, negative before), which a file made at the name of one
// removed doesn't share, though it may take its inode. Each is the file system's, whatever its
// value: only compared, never taken as unset at any.
type fileStamp struct {
	dev, ino uint64
	ctime    int64
}

// stampOf is the stamp of the file f is open on (Fstat).
func stampOf(f *os.File) (fileStamp, error) {
	conn, err := f.SyscallConn()
	if err != nil {
		return fileStamp{}, err
	}
	var st unix.Stat_t
	if controlErr := conn.Control(func(fd uintptr) { err = unix.Fstat(int(fd), &st) }); controlErr != nil {
		return fileStamp{}, controlErr
	}
	return fileStamp{dev: uint64(st.Dev), ino: uint64(st.Ino), ctime: st.Ctim.Nano()}, err
}

func stampAt(path string, follow bool) (fileStamp, error) {
	stat := unix.Lstat
	if follow {
		stat = unix.Stat
	}
	var st unix.Stat_t
	err := stat(path, &st)
	return fileStamp{dev: uint64(st.Dev), ino: uint64(st.Ino), ctime: st.Ctim.Nano()}, err
}

// errNotRegular is a file that isn't a regular file: a symbolic link (whatever it points at, if
// anything), a folder, a FIFO or a device, or a file put there in place of another as it opened.
var errNotRegular = errors.New("not a regular file")

// openRegular opens the regular file at path, never through a symbolic link, and its file info:
// fs.ErrNotExist when nothing is there, errNotRegular when something else is, which it doesn't
// open (os.Lstat), or once another file took its place as it opened (O_NOFOLLOW, then Fstat).
func openRegular(path string) (*os.File, fs.FileInfo, error) {
	before, err := os.Lstat(path)
	if err != nil {
		return nil, nil, err
	}
	if !before.Mode().IsRegular() {
		return nil, nil, errNotRegular
	}
	f, err := openFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if errors.Is(err, syscall.ELOOP) {
		return nil, nil, errNotRegular
	}
	if err != nil {
		return nil, nil, err
	}
	info, err := f.Stat()
	if err == nil && (!info.Mode().IsRegular() || !os.SameFile(before, info)) {
		err = errNotRegular
	}
	if err != nil {
		f.Close()
		return nil, nil, err
	}
	return f, info, nil
}

// readRegular is the bytes of the regular file at path, read through no symbolic link, its file
// info (openRegular) and its stamp.
func readRegular(path string) ([]byte, fs.FileInfo, fileStamp, error) {
	f, info, err := openRegular(path)
	if err != nil {
		return nil, nil, fileStamp{}, err
	}
	defer f.Close()
	stamp, err := stampOf(f)
	if err != nil {
		return nil, nil, fileStamp{}, err
	}
	var data bytes.Buffer
	data.Grow(int(min(info.Size(), 1<<30)) + bytes.MinRead)
	if _, err := data.ReadFrom(f); err != nil {
		return nil, nil, fileStamp{}, err
	}
	return data.Bytes(), info, stamp, nil
}

// backupName is the nth name the file of board id takes in BackupFolder: `<id>.json`, then
// `<id>-<unix seconds>.json` (RepoBoardMigration.backUp's), then `<id>-<unix seconds>-<n>.json`.
func backupName(id string, now time.Time, n int) string {
	// A clock before 1970 names the seconds 0: the name has no sign (isBackupName).
	seconds := max(now.Unix(), 0)
	switch n {
	case 0:
		return id + ".json"
	case 1:
		return fmt.Sprintf("%s-%d.json", id, seconds)
	}
	return fmt.Sprintf("%s-%d-%d.json", id, seconds, n)
}

type ledgerVersion struct {
	stamp   fileStamp
	present bool
}

func (v ledgerVersion) matches(path string) bool {
	stamp, err := stampAt(path, false)
	if !v.present {
		return errors.Is(err, fs.ErrNotExist)
	}
	return err == nil && stamp == v.stamp
}

// readLedger is the ledger at path, each of its members, its key spelled and its value held as
// the ledger has them, and its runs, each as it holds it, to the byte; empty when there is none.
// A ledger there that easld can't read, or that isn't one (its runs not a list, or one of them not
// a run's report: isRunReport, its numbers read as written, never rounded to a double), fails
// instead of starting again as the app's does: its earlier runs, and the boards they left
// unresolved, are never written over, nor is a file moved on its say. So does one that names a key
// twice (members), of which easld would write back only one, and one that isn't a regular file
// (readRegular): a symbolic link, wherever it points, which the ledger's write would replace,
// severing it from the file it points at.
func readLedger(path string, version *ledgerVersion) (map[string]member, []json.RawMessage, error) {
	ledger, runs := map[string]member{}, []json.RawMessage{}
	data, _, stamp, err := readRegular(path)
	if version != nil {
		*version = ledgerVersion{stamp: stamp, present: err == nil}
	}
	switch {
	case errors.Is(err, fs.ErrNotExist):
	case errors.Is(err, errNotRegular):
		return nil, nil, fmt.Errorf("migration ledger %s isn't a regular file (a symbolic link, wherever it points, or another kind of file); it is left as it is", path)
	case err != nil:
		return nil, nil, fmt.Errorf("migration ledger can't be read (%w); it is left as it is", err)
	default:
		if ledger, err = members(data); err != nil {
			return nil, nil, fmt.Errorf("migration ledger %s doesn't decode (%w); it is left as it is", path, err)
		}
		var list []any
		if err := decodeExact(ledger["runs"].value, &list); err != nil || list == nil {
			return nil, nil, fmt.Errorf("migration ledger %s holds no runs; it is left as it is", path)
		}
		for i, run := range list {
			if !isRunReport(run) {
				return nil, nil, fmt.Errorf("migration ledger %s holds a run %d that isn't a run's report; it is left as it is", path, i)
			}
		}
		if err := json.Unmarshal(ledger["runs"].value, &runs); err != nil {
			return nil, nil, fmt.Errorf("migration ledger %s doesn't decode (%w); it is left as it is", path, err)
		}
	}
	return ledger, runs, nil
}

// decodeExact is json.Unmarshal of data into v, its numbers json.Numbers, as written: never
// rounded to a double, so that what is decoded is compared, or written again, exactly.
func decodeExact(data []byte, v any) error {
	d := json.NewDecoder(bytes.NewReader(data))
	d.UseNumber()
	if err := d.Decode(v); err != nil {
		return err
	}
	if _, err := d.Token(); err != io.EOF {
		return errors.New("more than one JSON value")
	}
	return nil
}

// member is a member of a JSON object as written: its key's literal, its quotes and escapes as
// written (`"\uD83D\uDE00"`, not `"😀"`), and its value, each to the byte.
type member struct {
	lit   []byte
	value json.RawMessage
}

// members is the members of the JSON object data is, by key, decoded, each as written (member);
// an error when data isn't one JSON object, or names a member twice, however each spells it
// (`"\uD83D\uDE00"` and `"😀"` are one key): a map holds only one of them.
func members(data []byte) (map[string]member, error) {
	d := json.NewDecoder(bytes.NewReader(data))
	if t, err := d.Token(); err != nil || t != json.Delim('{') {
		return nil, errors.New("isn't a JSON object")
	}
	held := map[string]member{}
	for d.More() {
		from := d.InputOffset()
		t, err := d.Token()
		if err != nil {
			return nil, err
		}
		key, _ := t.(string)
		lit := bytes.TrimLeft(data[from:d.InputOffset()], " \t\r\n,")
		// A decoder reads a key that isn't text as U+FFFD, which easld would write back for it.
		if !isText(lit) {
			return nil, fmt.Errorf("names key %q that isn't valid text", key)
		}
		if _, ok := held[key]; ok {
			return nil, fmt.Errorf("names %q twice", key)
		}
		var value json.RawMessage
		if err := d.Decode(&value); err != nil {
			return nil, err
		}
		held[key] = member{lit: lit, value: value}
	}
	if _, err := d.Token(); err != nil {
		return nil, err
	}
	if _, err := d.Token(); err != io.EOF {
		return nil, errors.New("more than one JSON value")
	}
	return held, nil
}

// isText is whether lit, the literal of a JSON string with its quotes or a JSON text (in which a
// backslash is a string's), spells text in each of its strings: valid UTF-8, and each \u escape a
// character, a surrogate only as half of a pair. A decoder reads anything else as U+FFFD.
func isText(lit []byte) bool {
	if !utf8.Valid(lit) {
		return false
	}
	for i := 0; i < len(lit); i++ {
		if lit[i] != '\\' {
			continue
		}
		if i++; i >= len(lit) || lit[i] != 'u' {
			continue
		}
		r, ok := escape(lit[i+1:])
		switch {
		case !ok || r >= 0xDC00 && r <= 0xDFFF:
			return false
		case r >= 0xD800 && r < 0xDC00:
			// A high half, then `\u` and its low half.
			if len(lit) < i+7 || lit[i+5] != '\\' || lit[i+6] != 'u' {
				return false
			}
			if low, ok := escape(lit[i+7:]); !ok || low < 0xDC00 || low > 0xDFFF {
				return false
			}
			i += 10
		default:
			i += 4
		}
	}
	return true
}

// escape is the code unit the four hex digits at the start of s are.
func escape(s []byte) (rune, bool) {
	if len(s) < 4 {
		return 0, false
	}
	v, err := strconv.ParseUint(string(s[:4]), 16, 16)
	return rune(v), err == nil
}

// distinctMembers is nil when data is one JSON value, no object in which names a member twice:
// names compared by canonical equivalence (canonicalString), so `"é"`, `"\u00e9"` and `"e\u0301"`
// are one name, as are two spellings of a long run of combining marks in another order that is
// canonically the same; every two names Swift holds equal, which a Swift dictionary holds once, are
// (swiftString), and a few it holds apart too, refused all the same.
func distinctMembers(data []byte) error {
	d := json.NewDecoder(bytes.NewReader(data))
	if err := distinctValue(d); err != nil {
		return err
	}
	if _, err := d.Token(); err != io.EOF {
		return errors.New("more than one JSON value")
	}
	return nil
}

// distinctValue reads d's next value, failing on an object in it that names a member twice.
func distinctValue(d *json.Decoder) error {
	t, err := d.Token()
	if err != nil {
		return err
	}
	switch t {
	case json.Delim('{'):
		seen := map[string]bool{}
		for d.More() {
			t, err := d.Token()
			if err != nil {
				return err
			}
			key, _ := t.(string)
			key = canonicalString(key)
			if seen[key] {
				return fmt.Errorf("names %q twice", key)
			}
			seen[key] = true
			if err := distinctValue(d); err != nil {
				return err
			}
		}
	case json.Delim('['):
		for d.More() {
			if err := distinctValue(d); err != nil {
				return err
			}
		}
	default:
		return nil
	}
	_, err = d.Token()
	return err
}

// isRunReport is whether run, decoded exactly (decodeExact), is a ledger's run as
// RepoBoardMigration.Report decodes one: `ranAt` a date and time to the second (isFileTime),
// `dryRun` a boolean, `repos` repositories' reports (isRepoReport), `nonGit` strings and
// `unresolved` a list. What its unresolved boards are, and keys it doesn't name, it keeps as they
// are (stageLedger carries them over).
func isRunReport(run any) bool {
	r, ok := run.(map[string]any)
	return ok && isFileTime(r["ranAt"]) && isBool(r["dryRun"]) && isList(r["repos"], isRepoReport) &&
		isList(r["nonGit"], isString) && isList(r["unresolved"], func(any) bool { return true })
}

// isRepoReport is whether v is a RepoBoardMigration.RepoReport as it decodes one.
func isRepoReport(v any) bool {
	r, ok := v.(map[string]any)
	return ok && isString(r["board"]) && isString(r["root"]) && isString(r["commonDir"]) && isInt(r["objectsBefore"]) &&
		isInt(r["objectsAfter"]) && isList(r["legacy"], isLegacyReport) && isList(r["keyRenames"], isKeyRename)
}

// isLegacyReport is whether v is a RepoBoardMigration.LegacyReport as it decodes one: `branch`,
// `worktree`, `region` and `offset` may be absent or null.
func isLegacyReport(v any) bool {
	l, ok := v.(map[string]any)
	return ok && isString(l["board"]) && isString(l["root"]) && isString(l["label"]) && optional(l["branch"], isString) &&
		isString(l["anchor"]) && optional(l["worktree"], isString) && isBool(l["worktreeLive"]) && isBool(l["temporary"]) &&
		isString(l["status"]) && isInt(l["objectsBefore"]) && isInt(l["objectsAfter"]) && optional(l["region"], isString) &&
		optional(l["offset"], func(v any) bool { return isList(v, isNumber) }) && isList(l["unanchored"], isString)
}

// isKeyRename is whether v is a RepoBoardMigration.KeyRename as it decodes one.
func isKeyRename(v any) bool {
	k, ok := v.(map[string]any)
	return ok && isString(k["object"]) && isString(k["board"]) && isString(k["from"]) && isString(k["to"])
}

// isFileTime is whether v is a date as the ledger's decoder reads one, as model.FileTime writes it:
// RFC 3339's date-time to the second, `T` and `Z` upper case, without a fraction of a second (a
// `.` or a `,`), its date, time and offset in range (an offset's hours 00-23, minutes 00-59).
func isFileTime(v any) bool {
	s, ok := v.(string)
	layout := "dddd-dd-ddTdd:dd:ddZ"
	if len(s) == len("2006-01-02T15:04:05+00:00") {
		layout = "dddd-dd-ddTdd:dd:dd+dd:dd"
	}
	if !ok || len(s) != len(layout) {
		return false
	}
	for i := range len(s) {
		switch c := s[i]; layout[i] {
		case 'd':
			if c < '0' || c > '9' {
				return false
			}
		case '+':
			if c != '+' && c != '-' {
				return false
			}
		default:
			if c != layout[i] {
				return false
			}
		}
	}
	// The month, the day of the month, the hour, minute and second; then the offset's.
	if _, err := time.Parse(time.RFC3339, s); err != nil {
		return false
	}
	return s[19] == 'Z' || s[20:22] <= "23" && s[23:25] <= "59"
}

func isString(v any) bool { _, ok := v.(string); return ok }

func isBool(v any) bool { _, ok := v.(bool); return ok }

// isNumber is whether v is a number Swift decodes as a Double: one within a double's range.
func isNumber(v any) bool {
	n, ok := v.(json.Number)
	if ok {
		_, err := n.Float64()
		ok = err == nil
	}
	return ok
}

// isInt is whether v is a number Swift decodes as an Int: an integer an Int holds, or a number
// written otherwise (1.0, 1e2) that is whole and exact as a double.
func isInt(v any) bool {
	n, ok := v.(json.Number)
	if !ok {
		return false
	}
	if _, err := n.Int64(); err == nil {
		return true
	}
	f, err := n.Float64()
	return err == nil && f == math.Trunc(f) && math.Abs(f) <= 1<<53
}

// isList is whether v is a list whose every entry is.
func isList(v any, is func(any) bool) bool {
	list, ok := v.([]any)
	return ok && !slices.ContainsFunc(list, func(e any) bool { return !is(e) })
}

// optional is whether v, an optional's value, is absent or null, or is.
func optional(v any, is func(any) bool) bool { return v == nil || is(v) }

// stageLedger is RepoBoardMigration.appendToLedger up to the ledger's write: the ledger at path
// (readLedger) with p's run, as the ledger holds it (MigrationRun.record), appended to its runs,
// pretty-printed with sorted keys and unescaped slashes (ledgerFile), staged beside it
// (stageAtomic) for putLedger; the staged file, "" when the run isn't appended. What the ledger
// held is written as it held it, to the byte (swiftjson.Raw): each earlier run, and each of its
// keys, spelled as the ledger spelled it, and their values but `runs`', whatever they hold (a key
// easld doesn't name, an integer no double holds). The app reads the last run's `unresolved` as
// the legacy boards to retry, and lists there every legacy board a run leaves in the store,
// conflicts too, sorted, whichever repository the run is for. easld identifies only
// this repository's folder boards: the last run's other boards carry over, each as the ledger
// held it, and this run's conflicts join them. A run that took in nothing (only conflicts) and
// leaves the last run's `unresolved` as it was isn't appended: each load would add it again. Nor
// is a run the ledger holds already: one of the runs after the p.runsBefore the ledger held when
// it was first staged is it, whatever it left unresolved (a pending run whose file outlived the
// ledger's write). Staged for the first time, p.runsBefore is the ledger's runs now and the run is
// new, so appended however like an earlier run it is, as several runs of a second may be. A
// ledger holding fewer runs than p.runsBefore isn't the one the run was staged in: it fails.
func stageLedger(p *pendingRun, path string, version *ledgerVersion) (string, error) {
	ledger, runs, err := readLedger(path, version)
	if err != nil {
		return "", err
	}
	switch {
	case p.runsBefore < 0:
		p.runsBefore = len(runs)
	case p.runsBefore > len(runs):
		return "", fmt.Errorf("migration ledger %s holds %d runs, fewer than the %d it held when the run was staged; it is left as it is", path, len(runs), p.runsBefore)
	case slices.ContainsFunc(runs[p.runsBefore:], func(held json.RawMessage) bool { return sameRun(held, p.run) }):
		return "", nil
	}
	var earlier []json.RawMessage
	if len(runs) > 0 {
		var last map[string]json.RawMessage
		if err := json.Unmarshal(runs[len(runs)-1], &last); err != nil {
			return "", err
		}
		if err := json.Unmarshal(last["unresolved"], &earlier); err != nil {
			return "", err
		}
	}
	type entry struct {
		board string
		value any
	}
	unresolved, seen, took := []entry{}, map[string]bool{}, false
	for _, l := range legacyEntries(p.run) {
		id, _ := l["board"].(string)
		seen[id] = true
		if l["status"] == "conflict" {
			unresolved = append(unresolved, entry{id, map[string]any{"board": id, "root": l["root"], "objects": l["objectsBefore"]}})
		} else {
			took = true
		}
	}
	before := make([]string, len(earlier))
	for i, u := range earlier {
		if before[i] = unresolvedID(u); !seen[before[i]] {
			unresolved = append(unresolved, entry{before[i], swiftjson.Raw(u)})
		}
	}
	slices.SortStableFunc(unresolved, func(a, b entry) int { return strings.Compare(a.board, b.board) })
	// A repository's load that changed nothing (its boards still conflict, the same ones left
	// unresolved) adds no run: each load would add the same one.
	after, list := make([]string, len(unresolved)), make([]any, len(unresolved))
	for i, u := range unresolved {
		after[i], list[i] = u.board, u.value
	}
	if !took && slices.Equal(after, before) {
		return "", nil
	}
	// The run as the ledger holds it, p's left as its pending file holds it.
	record := maps.Clone(p.run)
	record["unresolved"] = list
	held := make([]any, len(runs), len(runs)+1)
	for i, run := range runs {
		held[i] = swiftjson.Raw(run)
	}
	data, err := ledgerFile(ledger, append(held, record))
	if err != nil {
		return "", err
	}
	staged, err := stageAtomic(path, data, 0o666)
	if err != nil {
		return "", fmt.Errorf("migration ledger %s can't be written (%w)", path, err)
	}
	return staged, nil
}

// ledgerFile is the ledger stageLedger writes, held its members (readLedger) and runs its runs:
// what swiftjson.Encode(…, true, false) writes of an object of held's keys, held's values but
// `runs`', written as they are (swiftjson.Raw), and runs, but with each key spelled as the
// ledger spelled it, to the byte (`"\uD83D\uDE00"` stays so, never `"😀"`; `runs` is named so
// when the ledger had none). The keys are sorted as the encoding sorts them, by what they decode
// to, and the layout is its: each member on a line of its own, two spaces in, ` : ` after its key.
func ledgerFile(held map[string]member, runs []any) ([]byte, error) {
	// runs as the encoding writes them at the top level: an object of them alone, but its own lines.
	const before, after = "{\n  \"runs\" : ", "\n}"
	alone, err := swiftjson.Encode(map[string]any{"runs": runs}, true, false)
	if err != nil {
		return nil, err
	}
	list := alone[len(before) : len(alone)-len(after)]
	keys, size := sortedKeys(held), len(alone)
	if _, ok := held["runs"]; !ok {
		keys = append(keys, "runs")
		slices.Sort(keys)
	}
	for key, m := range held {
		if key != "runs" {
			size += len(",\n   : ") + len(m.lit) + len(m.value)
		}
	}
	data := make([]byte, 0, size)
	data = append(data, '{')
	for i, key := range keys {
		if i > 0 {
			data = append(data, ',')
		}
		m := held[key]
		if key == "runs" {
			if m.lit == nil {
				m.lit = []byte(`"runs"`)
			}
			m.value = list
		}
		data = append(data, "\n  "...)
		data = append(data, m.lit...)
		data = append(data, " : "...)
		data = append(data, m.value...)
	}
	return append(data, after...), nil
}

// unresolvedID is the board an entry of a run's `unresolved` names; "" when it names none.
func unresolvedID(entry json.RawMessage) string {
	var record map[string]json.RawMessage
	var id string
	if json.Unmarshal(entry, &record) == nil {
		_ = json.Unmarshal(record["board"], &id)
	}
	return id
}

// putLedger renames staged, the ledger stageLedger staged, over the ledger at path, atomically;
// nothing when none is staged.
func putLedger(staged, path string) error {
	if staged == "" {
		return nil
	}
	if err := replaceStaged(staged, path); err != nil {
		return fmt.Errorf("migration ledger %s can't be written (%w)", path, err)
	}
	return nil
}

// sameRun is whether held, a run as the ledger holds it, is run, whatever either left unresolved.
func sameRun(held json.RawMessage, run map[string]any) bool {
	var record map[string]any
	if decodeExact(held, &record) != nil || len(record) != len(run) {
		return false
	}
	for key, value := range run {
		if other, ok := record[key]; !ok || key != "unresolved" && !reflect.DeepEqual(value, other) {
			return false
		}
	}
	return true
}

// legacyEntries are the reports of a run's legacy boards, as the ledger holds them.
func legacyEntries(run map[string]any) []map[string]any {
	var entries []map[string]any
	repos, _ := run["repos"].([]any)
	for _, r := range repos {
		repo, _ := r.(map[string]any)
		legacy, _ := repo["legacy"].([]any)
		for _, l := range legacy {
			if entry, ok := l.(map[string]any); ok {
				entries = append(entries, entry)
			}
		}
	}
	return entries
}

// json is the run as the ledger holds it (RepoBoardMigration.Report's Codable form: optionals
// absent when nil, dates ISO 8601).
func (run *MigrationRun) json() map[string]any {
	repos := make([]any, len(run.Repos))
	for i, repo := range run.Repos {
		legacy := make([]any, len(repo.Legacy))
		for j, l := range repo.Legacy {
			unanchored := make([]any, len(l.Unanchored))
			for k, u := range l.Unanchored {
				unanchored[k] = u
			}
			m := map[string]any{
				"board": l.Board, "root": l.Root, "label": l.Label, "anchor": l.Anchor, "worktree": l.Worktree,
				"worktreeLive": l.WorktreeLive, "temporary": l.Temporary, "status": l.Status,
				"objectsBefore": l.ObjectsBefore, "objectsAfter": l.ObjectsAfter, "unanchored": unanchored,
			}
			if l.Branch != nil {
				m["branch"] = *l.Branch
			}
			if l.Region != "" {
				m["region"] = l.Region
			}
			if l.Offset != nil {
				m["offset"] = []any{l.Offset[0], l.Offset[1]}
			}
			legacy[j] = m
		}
		renames := make([]any, len(repo.KeyRenames))
		for j, k := range repo.KeyRenames {
			renames[j] = map[string]any{"object": k.Object, "board": k.Board, "from": k.From, "to": k.To}
		}
		repos[i] = map[string]any{
			"board": repo.Board, "root": repo.Root, "commonDir": repo.CommonDir, "objectsBefore": repo.ObjectsBefore,
			"objectsAfter": repo.ObjectsAfter, "legacy": legacy, "keyRenames": renames,
		}
	}
	nonGit := make([]any, len(run.NonGit))
	for i, id := range run.NonGit {
		nonGit[i] = id
	}
	return map[string]any{
		"ranAt": model.FileTime(run.RanAt), "dryRun": run.DryRun, "repos": repos, "nonGit": nonGit,
		"unresolved": []any{},
	}
}

// record is the run as the ledger holds it, decoded as a ledger's runs are (decodeExact).
func (run *MigrationRun) record() (map[string]any, error) {
	data, err := swiftjson.Encode(run.json(), true, false)
	if err != nil {
		return nil, err
	}
	var record map[string]any
	if err := decodeExact(data, &record); err != nil {
		return nil, err
	}
	return record, nil
}
