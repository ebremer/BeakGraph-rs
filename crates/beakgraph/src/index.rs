//! Reading the quad indexes `GSPO` and `GPOS` (SPEC §8).
//!
//! An index is a trie of four levels flattened into arrays. The first level,
//! the graph, is implicit: every entity id owns exactly one run at level 1,
//! a dummy run of one row (id 0) when it names no graph. Levels 1 to 3 each
//! hold a sequence of ids and a bitmap of the same length whose set bits mark
//! where a run - the children of one row of the level above - starts. The
//! r-th run of a level starts at `select1(r)`.

use std::ops::Range;

use crate::bits::{Bitmap, IdSeq};
use crate::container::Group;
use crate::dict::{bit_packed, id_seq};
use crate::{Error, Result};

/// The format version from which a store's rank/select directory is trusted (SPEC §4.1).
pub const RANK_DIRECTORY_MIN_VERSION: u32 = 3;

/// A position of a quad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    /// The subject.
    S,
    /// The predicate.
    P,
    /// The object.
    O,
}

impl Position {
    fn letter(self) -> char {
        match self {
            Position::S => 's',
            Position::P => 'p',
            Position::O => 'o',
        }
    }
}

/// One level of an index: the ids, and where each run starts.
#[derive(Debug)]
pub struct Level {
    /// `S<c>`: the ids of the level, run after run, ascending within a run.
    pub ids: IdSeq,
    /// `B<c>`: bit set = this row starts a run.
    pub starts: Bitmap,
}

impl Level {
    /// The run with 1-based `rank`: the rows of the `rank`-th parent. Empty when the level has no such run.
    #[inline]
    pub fn run(&self, rank: u64) -> Range<u64> {
        match self.starts.select1(rank) {
            Some(start) => start..self.starts.next_one(start + 1),
            None => 0..0,
        }
    }

    /// The run that starts at row `start`.
    #[inline]
    pub fn run_from(&self, start: u64) -> Range<u64> {
        start..self.starts.next_one(start + 1)
    }

    /// How many rows the level has, padding rows included.
    pub fn len(&self) -> u64 {
        self.ids.len()
    }

    /// Whether the level has no rows.
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

/// One quad index: `GSPO` or `GPOS`.
#[derive(Debug)]
pub struct Index {
    name: &'static str,
    order: [Position; 3],
    /// The three levels below the graph; `None` for an index without rows (an empty store, SPEC §7.9).
    levels: Option<[Level; 3]>,
}

impl Index {
    /// Opens the index in `group`, whose levels are in `order`.
    pub fn open(group: &Group, name: &'static str, order: [Position; 3], format_version: u32) -> Result<Self> {
        let mut levels = Vec::with_capacity(3);
        for position in order {
            let c = position.letter();
            let (ids, bits) = (id_seq(group, &format!("S{c}"))?, bit_packed(group, &format!("B{c}"))?);
            let (ids, bits) = match (ids, bits) {
                (Some(ids), Some(bits)) => (ids, bits),
                (None, None) => continue,
                _ => {
                    return Err(Error::format(format!(
                        "index '{}' has only one of 'S{c}' and 'B{c}': a level is both (SPECIFICATIONS.md §8.1)",
                        group.path()
                    )));
                }
            };
            if ids.len() != bits.len() {
                return Err(Error::format(format!(
                    "'{0}/S{c}' holds {1} ids and '{0}/B{c}' {2} bits: a level's two datasets have one length (SPECIFICATIONS.md §8.1)",
                    group.path(),
                    ids.len(),
                    bits.len()
                )));
            }
            // The directory of format v1-v2 stores is incorrectly seeded and never read (SPEC §4.1).
            let directory = if format_version >= RANK_DIRECTORY_MIN_VERSION {
                match (bit_packed(group, &format!("SB{c}"))?, bit_packed(group, &format!("BB{c}"))?) {
                    (Some(sb), Some(bb)) => Some((sb, bb)),
                    _ => None,
                }
            } else {
                None
            };
            levels.push(Level { ids, starts: Bitmap::new(bits, directory, &format!("{}/B{c}", group.path()))? });
        }
        let levels = match <[Level; 3]>::try_from(levels) {
            Ok(levels) => Some(levels),
            Err(partial) if partial.is_empty() => None,
            Err(partial) => {
                return Err(Error::format(format!(
                    "index '{}' has {} of its 3 levels (SPECIFICATIONS.md §8.1)",
                    group.path(),
                    partial.len()
                )));
            }
        };
        Ok(Index { name, order, levels })
    }

    /// `GSPO` or `GPOS`.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The positions of the three levels below the graph, in order.
    pub fn order(&self) -> [Position; 3] {
        self.order
    }

    /// The three levels; `None` when the index has no rows.
    pub fn levels(&self) -> Option<&[Level; 3]> {
        self.levels.as_ref()
    }

    /// How many rows the last level has, padding rows included.
    pub fn rows(&self) -> u64 {
        self.levels.as_ref().map_or(0, |l| l[2].len())
    }

    /// The rows of graph `graph` that match the ids bound in `bound` (one a
    /// level, in the index's own order; `None` is a variable), each as the
    /// three ids of its levels.
    pub fn scan(&self, graph: u64, bound: [Option<u64>; 3]) -> Scan<'_> {
        let Some(levels) = &self.levels else {
            return Scan::empty();
        };
        if graph == 0 {
            return Scan::empty();
        }
        let run = restrict(&levels[0], levels[0].run(graph), bound[0]);
        Scan { levels: Some(levels), bound, rows: [run, 0..0, 0..0], ids: [0; 2], next_run: [(u64::MAX, 0); 2] }
    }
}

/// `run` cut down to the row that holds `id`, or to nothing; all of it for a variable.
#[inline]
fn restrict(level: &Level, run: Range<u64>, id: Option<u64>) -> Range<u64> {
    match id {
        None => run,
        Some(id) => match level.ids.binary_search(run.start, run.end, id) {
            Some(at) => at..at + 1,
            None => 0..0,
        },
    }
}

/// The matching rows of one graph, in the index's order. See [`Index::scan`].
#[derive(Debug)]
pub struct Scan<'a> {
    levels: Option<&'a [Level; 3]>,
    bound: [Option<u64>; 3],
    /// The rows still to visit at each level.
    rows: [Range<u64>; 3],
    /// The ids of the rows the scan stands on at levels 1 and 2.
    ids: [u64; 2],
    /// For levels 2 and 3: (the parent row whose run starts next, where it
    /// starts). Runs lie in their parents' order, so the run of the row after
    /// the one just read starts where that one's ended, without a `select1`.
    next_run: [(u64, u64); 2],
}

impl<'a> Scan<'a> {
    fn empty() -> Self {
        Scan { levels: None, bound: [None; 3], rows: [0..0, 0..0, 0..0], ids: [0; 2], next_run: [(u64::MAX, 0); 2] }
    }

    /// The run of the children of `parent_row`, a row of level `child - 1`, at level `child` (1 or 2).
    #[inline]
    fn child_run(&mut self, levels: &'a [Level; 3], child: usize, parent_row: u64) -> Range<u64> {
        let level = &levels[child];
        let hint = &mut self.next_run[child - 1];
        let run = if hint.0 == parent_row { level.run_from(hint.1) } else { level.run(parent_row + 1) };
        *hint = (parent_row + 1, run.end);
        restrict(level, run, self.bound[child])
    }
}

impl Iterator for Scan<'_> {
    /// The ids of the row's three levels, in the index's order.
    type Item = [u64; 3];

    fn next(&mut self) -> Option<[u64; 3]> {
        let levels = self.levels?;
        loop {
            if let Some(row) = self.rows[2].next() {
                return Some([self.ids[0], self.ids[1], levels[2].ids.get(row)]);
            }
            if let Some(row) = self.rows[1].next() {
                self.ids[1] = levels[1].ids.get(row);
                self.rows[2] = self.child_run(levels, 2, row);
                continue;
            }
            let row = self.rows[0].next()?;
            self.ids[0] = levels[0].ids.get(row);
            // Id 0 is the dummy row of an entity that names no graph (SPEC §8.2).
            if self.ids[0] == 0 {
                continue;
            }
            self.rows[1] = self.child_run(levels, 1, row);
        }
    }
}
