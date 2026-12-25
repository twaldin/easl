package store

import (
	"os"
	"path/filepath"
	"time"
)

// routesFolder holds the boards' last routings, in the store's own folder: one that is a symbolic
// link, or isn't a folder, is looked in for none and written none.
const routesFolder = "routes"

// routesDelay is how long a new routing waits to be written. A routing that is behind the board's
// only costs its first read some searching, so an easld that dies loses nothing but that.
const routesDelay = 30 * time.Second

// routesPath is the file of board id's last routing: a copy of what easld can always make again
// from the board, which only saves making it.
func (s *Store) routesPath(id string) string { return filepath.Join(s.Dir, routesFolder, id) }

// Routes is the last routing saved of board id, nil without one easld can read (readRegular): the
// caller holds the store's lock, so nothing waits on what else may be there.
func (s *Store) Routes(id string) []byte {
	path := s.routesPath(id)
	if !isFolder(filepath.Dir(path)) {
		return nil
	}
	data, _, _, _ := readRegular(path)
	return data
}

// ScheduleRoutes writes board id's routing within routesDelay. saved is called with the store's lock
// held, and what it gives, unless nil, runs without it.
func (s *Store) ScheduleRoutes(id string, saved func() func() ([]byte, error)) {
	path := s.routesPath(id)
	write := func() {
		s.lock.Lock()
		encode := saved()
		s.lock.Unlock()
		if encode == nil {
			return
		}
		if data, err := encode(); err == nil {
			writeRoutes(path, data)
		}
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if p, ok := s.pending[path]; ok {
		p.write = write
		return
	}
	s.schedule(path, routesDelay, write)
}

// writeRoutes replaces the file at path as a board's save does, or leaves it as it was when it can't be
// written.
func writeRoutes(path string, data []byte) {
	folder := filepath.Dir(path)
	_ = os.Mkdir(folder, 0o700)
	if !isFolder(folder) {
		return
	}
	if tmp, err := stageAtomic(path, data, 0o600); err == nil {
		_ = replaceStaged(tmp, path)
	}
}

// isFolder: path is a folder, not a symbolic link to one.
func isFolder(path string) bool {
	info, err := os.Lstat(path)
	return err == nil && info.IsDir()
}
