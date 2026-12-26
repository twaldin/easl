//! Which rows a changes tile has and where they are, in the lengths of a tile at 100%.

use super::changes_actions::{Diff, wrap};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

const LISTED: f64 = 20.;
pub(super) const FILE: f64 = 28.;
const HUNK: f64 = 24.;
pub(super) const LINE: f64 = super::code_tiles::ROW;
const NOTICE: f64 = 24.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Row {
    /// A file in the list over all of them.
    Listed(usize),
    File(usize),
    /// Why a file has no lines.
    Notice(usize),
    Hunk(usize, usize),
    Line(usize, usize, usize),
    /// What the tile leaves out.
    More,
}

impl Row {
    fn height(self) -> f64 {
        match self {
            Self::Listed(_) => LISTED,
            Self::File(_) => FILE,
            Self::Hunk(..) => HUNK,
            Self::Line(..) => LINE,
            Self::Notice(_) | Self::More => NOTICE,
        }
    }
}

/// What the user has a tile leave out.
#[derive(Default)]
pub(super) struct View {
    /// Paths of the files that show their name alone.
    pub folded: HashSet<String>,
    pub unlisted: bool,
    pub filter: String,
}

/// A row that keeps its place while others come and go: its file, its line there, and how far down
/// it is meant.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Place {
    path: String,
    /// The number of a line, on the old side if that alone has it.
    line: Option<(bool, usize)>,
    down: f64,
}

pub(super) struct Rows {
    rows: Vec<Row>,
    /// Where each row begins, and where the last one ends.
    tops: Vec<f64>,
    /// Of a line that takes more than one row, where the others start, and how far they are set in.
    wraps: HashMap<usize, (Vec<usize>, usize)>,
    /// The rows of the files' names.
    files: Vec<usize>,
}

impl Rows {
    /// `columns` is how much of a line fits the tile. `more` says that the tile leaves something out.
    pub(super) fn new(diff: &Diff, view: &View, columns: usize, more: bool) -> Self {
        let needle = view.filter.trim().to_lowercase();
        let shown: Vec<_> = (0..diff.files.len())
            .filter(|&file| needle.is_empty() || diff.files[file].name.to_lowercase().contains(&needle))
            .collect();
        let mut rows = Vec::new();
        if diff.files.len() > 1 && !view.unlisted {
            rows.extend(shown.iter().map(|&file| Row::Listed(file)));
        }
        let mut files = Vec::with_capacity(shown.len());
        for at in shown {
            let file = &diff.files[at];
            files.push(rows.len());
            rows.push(Row::File(at));
            if view.folded.contains(&file.path) {
                continue;
            }
            if file.notice.is_some() {
                rows.push(Row::Notice(at));
            }
            for (hunk, found) in file.hunks.iter().enumerate() {
                rows.push(Row::Hunk(at, hunk));
                rows.extend((0..found.lines.len()).map(|line| Row::Line(at, hunk, line)));
            }
        }
        if more {
            rows.push(Row::More);
        }
        let mut wraps = HashMap::new();
        let mut tops = Vec::with_capacity(rows.len() + 1);
        let mut top = 0.;
        for (at, &row) in rows.iter().enumerate() {
            tops.push(top);
            top += row.height();
            if let Row::Line(file, hunk, line) = row {
                let line = &diff.files[file].hunks[hunk].lines[line];
                if line.columns > columns {
                    let wrapped = wrap(&line.text, columns);
                    top += wrapped.0.len() as f64 * LINE;
                    wraps.insert(at, wrapped);
                }
            }
        }
        tops.push(top);
        Self { rows, tops, wraps, files }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub(super) fn height(&self) -> f64 {
        *self.tops.last().unwrap()
    }

    pub(super) fn row(&self, at: usize) -> Row {
        self.rows[at]
    }

    pub(super) fn top(&self, at: usize) -> f64 {
        self.tops[at]
    }

    /// Where the rows of a line after its first start in its text, and how far they are set in.
    pub(super) fn wrapped(&self, at: usize) -> (&[usize], usize) {
        self.wraps.get(&at).map_or((&[], 0), |(starts, indent)| (starts, *indent))
    }

    /// The row at `y`.
    pub(super) fn at(&self, y: f64) -> Option<usize> {
        let at = self.tops.partition_point(|&top| top <= y).checked_sub(1)?;
        (at < self.rows.len()).then_some(at)
    }

    /// The row at `y`, or with `near` that of the line of the hunk `near` that is nearest to it, and where in it.
    pub(super) fn aimed(&self, diff: &Diff, y: f64, near: Option<(usize, usize)>) -> Option<(usize, f64)> {
        let Some((file, hunk)) = near else { return Some((self.at(y)?, y)) };
        let first = self.find(file, Some(hunk))? + 1;
        let row = self.at(y.clamp(0., self.height() - 0.01))?.clamp(first, first + diff.files[file].hunks[hunk].lines.len() - 1);
        Some((row, y.clamp(self.top(row), self.top(row + 1) - 0.01)))
    }

    pub(super) fn visible(&self, from: f64, to: f64) -> Range<usize> {
        let first = self.at(from.max(0.)).unwrap_or(0);
        first..self.tops[..self.rows.len()].partition_point(|&top| top < to).max(first)
    }

    /// The file whose name stays at the top of a tile scrolled by `offset`, as its own row is above
    /// that, and how far the next file pushes it up.
    pub(super) fn pinned(&self, offset: f64) -> Option<(usize, f64)> {
        let next = self.files.partition_point(|&row| self.tops[row] < offset);
        let row = self.files[next.checked_sub(1)?];
        let Row::File(file) = self.rows[row] else { unreachable!("files are rows of their names") };
        let end = self.files.get(next).map_or(self.height(), |&row| self.tops[row]);
        Some((file, (end - offset - FILE).min(0.)))
    }

    /// Where a file, or its hunk, begins.
    pub(super) fn find(&self, file: usize, hunk: Option<usize>) -> Option<usize> {
        let start = *self.files.iter().find(|&&row| self.rows[row] == Row::File(file))?;
        match hunk {
            None => Some(start),
            Some(hunk) => (start..self.rows.len()).find(|&at| self.rows[at] == Row::Hunk(file, hunk)),
        }
    }

    /// Where the hunk or the file that begins at the row `at` ends.
    pub(super) fn end(&self, at: usize) -> f64 {
        let end = (at + 1..self.rows.len()).find(|&at| !matches!(self.rows[at], Row::Line(..) | Row::Notice(_)));
        self.tops[end.unwrap_or(self.rows.len())]
    }

    /// What the keys step through: each hunk that shows, and the files that show none.
    pub(super) fn stops(&self) -> impl DoubleEndedIterator<Item = (usize, Option<usize>)> {
        self.rows.iter().enumerate().filter_map(|(at, &row)| match row {
            Row::Hunk(file, hunk) => Some((file, Some(hunk))),
            Row::File(file) if !matches!(self.rows.get(at + 1), Some(Row::Hunk(..))) => Some((file, None)),
            _ => None,
        })
    }

    /// What is at `y`, to be found again in other rows.
    pub(super) fn place(&self, diff: &Diff, y: f64) -> Option<Place> {
        let at = self.at(y)?;
        let (file, line) = match self.rows[at] {
            Row::Listed(_) | Row::More => return None,
            Row::File(file) | Row::Notice(file) => (file, None),
            Row::Hunk(file, hunk) => (file, diff.files[file].hunks[hunk].lines.first()),
            Row::Line(file, hunk, line) => (file, diff.files[file].hunks[hunk].lines.get(line)),
        };
        // A hunk's own row is above its first line.
        let up = if matches!(self.rows[at], Row::Hunk(..)) { HUNK } else { 0. };
        Some(Place {
            path: diff.files[file].path.clone(),
            line: line.map(|line| if line.new == 0 { (true, line.old) } else { (false, line.new) }),
            down: y - self.tops[at] - up,
        })
    }

    /// Where `place` is now: at its line, the one after it, or the file's name.
    pub(super) fn locate(&self, diff: &Diff, place: &Place) -> Option<f64> {
        let file = diff.files.iter().position(|file| file.path == place.path)?;
        let start = self.find(file, None)?;
        let line = place.line.and_then(|(old, number)| {
            (start + 1..self.rows.len()).take_while(|&at| !matches!(self.rows[at], Row::File(_) | Row::More)).find(|&at| {
                let Row::Line(file, hunk, line) = self.rows[at] else { return false };
                let line = &diff.files[file].hunks[hunk].lines[line];
                (if old { line.old } else { line.new }) >= number
            })
        });
        Some(match line {
            Some(at) => self.tops[at] + place.down.min(self.tops[at + 1] - self.tops[at]),
            None if place.line.is_none() => self.tops[start] + place.down.min(FILE),
            None => self.tops[start],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::changes_actions::tests::diff;

    const PATCH: &str = "\
diff --git a/one.rs b/one.rs
index 1111111..2222222 100644
--- a/one.rs
+++ b/one.rs
@@ -1,3 +1,3 @@
 fn one() {
-    let a = 1;
+    let a = 2;
 }
@@ -20,2 +20,3 @@ fn two() {
 let b = 1;
+let c = 2;
 }
diff --git a/logo.png b/logo.png
index 1111111..2222222 100644
Binary files a/logo.png and b/logo.png differ
diff --git a/two.txt b/two.txt
index 1111111..2222222 100644
--- a/two.txt
+++ b/two.txt
@@ -1 +1 @@
-old
+a new line that is too long for a narrow tile and goes on
";

    fn rows(view: &View, columns: usize) -> (Diff, Rows) {
        let diff = diff(PATCH);
        let rows = Rows::new(&diff, view, columns, false);
        (diff, rows)
    }

    #[test]
    fn the_keys_stop_at_each_hunk_that_shows_and_at_files_without_one() {
        let all = [(0, Some(0)), (0, Some(1)), (1, None), (2, Some(0))];
        let (_, shown) = rows(&View::default(), 80);
        assert_eq!(shown.stops().collect::<Vec<_>>(), all);
        let folded = View { folded: ["one.rs".to_owned()].into(), ..View::default() };
        assert_eq!(rows(&folded, 80).1.stops().collect::<Vec<_>>(), [(0, None), (1, None), (2, Some(0))]);
        let filtered = View { filter: "TXT".into(), ..View::default() };
        let (_, shown) = rows(&filtered, 80);
        assert_eq!((shown.row(0), shown.stops().collect::<Vec<_>>()), (Row::Listed(2), vec![(2, Some(0))]));
    }

    #[test]
    fn the_name_of_the_file_being_read_stays_until_the_next_one_pushes_it_out() {
        let (_, rows) = rows(&View::default(), 80);
        let [one, logo] = [0, 1].map(|file| rows.top(rows.find(file, None).unwrap()));
        assert_eq!(rows.pinned(one), None);
        assert_eq!(rows.pinned(one + 1.), Some((0, 0.)));
        assert_eq!(rows.pinned(logo - 10.), Some((0, 10. - FILE)));
        assert_eq!(rows.pinned(logo + 1.), Some((1, 0.)));
    }

    #[test]
    fn a_line_keeps_its_place_in_other_rows() {
        let (diff, wide) = rows(&View::default(), 80);
        let narrow = Rows::new(&diff, &View { unlisted: true, ..View::default() }, 20, false);
        assert!(narrow.height() > wide.height() - 3. * LISTED, "the long line takes more rows");
        let at = |rows: &Rows, row: Row| (0..).find(|&at| rows.row(at) == row).unwrap();
        for row in [Row::Line(0, 1, 1), Row::Line(2, 0, 0), Row::Hunk(0, 1), Row::File(1)] {
            let place = wide.place(&diff, wide.top(at(&wide, row)) + 5.).unwrap();
            assert_eq!(narrow.locate(&diff, &place), Some(narrow.top(at(&narrow, row)) + 5.), "{row:?}");
        }
        // A file that folds leaves its name there.
        let folded = Rows::new(&diff, &View { folded: ["one.rs".to_owned()].into(), ..View::default() }, 80, false);
        let place = wide.place(&diff, wide.top(at(&wide, Row::Line(0, 1, 1)))).unwrap();
        assert_eq!(folded.locate(&diff, &place), Some(folded.top(at(&folded, Row::File(0)))));
    }
}
