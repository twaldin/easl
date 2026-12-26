package store

import (
	"encoding/json"
	"errors"
	"io/fs"
	"os"
	"slices"
)

// Reopened is a board easld reopens at start (`<home>/open-boards.json`): Board, its id, is the
// board; Root is a directory it was opened from, tried first. A repository board's own root may
// not open it (a bare repository's is its common directory's parent, which no worktree
// contains), and the worktree it was opened from may be gone by then.
type Reopened struct {
	Root  string `json:"root"`
	Board string `json:"board"`
}

// ReadReopened is the list of boards to reopen at path: none when there is no file.
func ReadReopened(path string) ([]Reopened, error) {
	data, err := os.ReadFile(path)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	var boards []Reopened
	if err := json.Unmarshal(data, &boards); err != nil {
		return nil, err
	}
	return boards, nil
}

// WriteReopened replaces the list of boards to reopen at path.
func WriteReopened(path string, boards []Reopened) error {
	if boards == nil {
		boards = []Reopened{}
	}
	data, err := json.Marshal(boards)
	if err != nil {
		return err
	}
	return writeAtomic(path, data)
}

// TakeInMacBoards adds the boards open in the Mac app to the list at path. The Mac app lists their
// folders alone, in `app`, which stays its own: it finds its tabs there again. They are taken in
// once each time that it has written its list, so a board closed since doesn't come back.
func TakeInMacBoards(path, app string) error {
	theirs, err := os.Stat(app)
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if ours, err := os.Stat(path); err == nil && !theirs.ModTime().After(ours.ModTime()) {
		return nil
	}
	data, err := os.ReadFile(app)
	if err != nil {
		return err
	}
	var open []Reopened
	var roots []string
	if json.Unmarshal(data, &roots) == nil {
		for _, root := range roots {
			id, _ := Identify(root)
			open = append(open, Reopened{Root: root, Board: id})
		}
	} else if err := json.Unmarshal(data, &open); err != nil { // An earlier easld wrote its own there.
		return err
	}
	listed, err := ReadReopened(path)
	if err != nil {
		return err
	}
	for _, e := range open {
		if !slices.ContainsFunc(listed, func(l Reopened) bool { return l.Board == e.Board }) {
			listed = append(listed, e)
		}
	}
	return WriteReopened(path, listed)
}
