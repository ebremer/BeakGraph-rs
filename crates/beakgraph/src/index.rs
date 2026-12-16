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
    pub(crate) fn run(&self, rank: u64) -> Range<u64> {
        match self.starts.select1(rank) {
            Some(start) => start..self.starts.next_one(start + 1),
            None => 0..0,
        }
    }

    /// The run that starts at row `start`.
    #[inline]
    pub(crate) fn run_from(&self, start: u64) -> Range<u64> {
        start..self.starts.next_one(start + 1)
    }

    /// The rows of this level under the rows `parents` of the level above:
    /// one range, since runs lie in their parents' order. Two `select1`.
    #[inline]
    pub(crate) fn under(&self, parents: Range<u64>) -> Range<u64> {
        if parents.is_empty() {
            return 0..0;
        }
        let start = self.starts.select1(parents.start + 1).unwrap_or(self.len());
        let end = self.starts.select1(parents.end + 1).unwrap_or(self.len());
        start..end.max(start)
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
    /// This index among those opened, for [`KEPT`]: never 0, never reused.
    id: u64,
}

/// The numbers [`Index::id`] is taken from.
static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A graph's first-level run as a thread keeps it: an index's id (0 for an empty slot), the graph, the run.
#[derive(Clone, Copy)]
struct Kept {
    index: u64,
    graph: u64,
    start: u64,
    end: u64,
}

/// log2 of the graphs' runs a thread keeps.
const KEPT_BITS: u32 = 10;

thread_local! {
    /// The first-level runs of the graphs this thread looked in last, a slot a
    /// graph by its hash: every lookup in a graph starts at its run, two
    /// `select1` over a level whose set bits are every entity of the store.
    /// Kept by each thread, so the workers of a split query share no lock.
    static KEPT: std::cell::RefCell<[Kept; 1 << KEPT_BITS]> =
        const { std::cell::RefCell::new([Kept { index: 0, graph: 0, start: 0, end: 0 }; 1 << KEPT_BITS]) };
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
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Index { name, order, levels, id })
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

    /// The first level's run of graph `graph` (not 0), as this thread keeps it.
    #[inline]
    fn run_of(&self, levels: &[Level; 3], graph: u64) -> Range<u64> {
        let slot = ((graph ^ self.id.rotate_left(40)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - KEPT_BITS)) as usize;
        KEPT.try_with(|kept| {
            let mut kept = kept.borrow_mut();
            let k = &mut kept[slot];
            if k.index == self.id && k.graph == graph {
                return k.start..k.end;
            }
            let run = levels[0].run(graph);
            *k = Kept { index: self.id, graph, start: run.start, end: run.end };
            run
        })
        // A thread being torn down keeps nothing.
        .unwrap_or_else(|_| levels[0].run(graph))
    }

    /// The rows of graph `graph` that match the ids bound in `bound` (one a
    /// level, in the index's own order; `None` is a variable), each as the
    /// three ids of its levels.
    pub(crate) fn scan(&self, graph: u64, bound: [Option<u64>; 3]) -> Scan<'_> {
        self.scan_within(graph, bound.map(Bound::from))
    }

    /// The first level's rows of graph `graph`, which [`Index::scan_rows`]
    /// scans a part of at a time.
    #[cfg_attr(not(feature = "sparql"), allow(dead_code))]
    pub(crate) fn graph_run(&self, graph: u64) -> Range<u64> {
        match &self.levels {
            Some(levels) if graph != 0 => self.run_of(levels, graph),
            _ => 0..0,
        }
    }

    /// [`Index::scan`] of a graph with nothing bound, from the first-level
    /// rows `rows` only (a part of [`Index::graph_run`]): the parts of a
    /// division of the run read the graph's rows, each once, in order.
    #[cfg_attr(not(feature = "sparql"), allow(dead_code))]
    pub(crate) fn scan_rows(&self, rows: Range<u64>) -> Scan<'_> {
        let Some(levels) = &self.levels else {
            return Scan::empty();
        };
        Scan { levels: Some(levels), bound: [Bound::Any; 3], rows: [rows, 0..0, 0..0], ids: [0; 2], next_run: [(u64::MAX, 0); 2] }
    }

    /// [`Index::scan`], a level bound to an id, to a range of ids, or to none.
    pub(crate) fn scan_within(&self, graph: u64, bound: [Bound; 3]) -> Scan<'_> {
        let Some(levels) = &self.levels else {
            return Scan::empty();
        };
        if graph == 0 {
            return Scan::empty();
        }
        let run = restrict_within(&levels[0], self.run_of(levels, graph), bound[0]);
        Scan { levels: Some(levels), bound, rows: [run, 0..0, 0..0], ids: [0; 2], next_run: [(u64::MAX, 0); 2] }
    }

    /// The first level's rows of graph `graph`: none for an entity that names
    /// no graph, whose run is the one dummy row (SPEC §8.2).
    fn graph_rows(&self, graph: u64) -> Option<(&[Level; 3], Range<u64>)> {
        let levels = self.levels.as_ref()?;
        if graph == 0 {
            return None;
        }
        let run = self.run_of(levels, graph);
        (!run.is_empty() && levels[0].ids.get(run.start) != 0).then_some((levels, run))
    }

    /// How many rows [`Index::scan`] would return, read off the index: the
    /// rows under a run are one range at every level below it, so a pattern
    /// whose bound positions lead the index's order costs a binary search a
    /// bound position and two `select1` a level. A bound position after a
    /// variable is searched for once a row of the level above.
    pub(crate) fn count(&self, graph: u64, bound: [Option<u64>; 3]) -> u64 {
        let Some((levels, run)) = self.graph_rows(graph) else {
            return 0;
        };
        count_under(levels, 0, restrict(&levels[0], run, bound[0]), &bound)
    }

    /// How many distinct ids the first level holds in graph `graph`: subjects
    /// for `GSPO`, predicates for `GPOS`.
    pub(crate) fn first_level_len(&self, graph: u64) -> u64 {
        self.graph_rows(graph).map_or(0, |(_, run)| run.end - run.start)
    }

    /// Each first-level id of graph `graph` - a subject for `GSPO`, a
    /// predicate for `GPOS` - with how many rows it has, ascending; four
    /// `select1` an id, no row of the lower levels read.
    pub(crate) fn first_level_counts(&self, graph: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
        let rows = self.graph_rows(graph);
        let run = rows.as_ref().map_or(0..0, |(_, run)| run.clone());
        run.map(move |row| {
            let levels = rows.as_ref().expect("a row implies the levels").0;
            let leaves = levels[2].under(levels[1].under(row..row + 1));
            (levels[0].ids.get(row), leaves.end - leaves.start)
        })
    }
}

// Read by the SPARQL engine only.
#[cfg_attr(not(feature = "sparql"), allow(dead_code))]
impl Index {
    /// The second level's rows under the first-level row of `first` in graph
    /// `graph`: for `GPOS`, the distinct objects of predicate `first` - their
    /// number is the length. Empty when the graph lacks `first`.
    pub(crate) fn second_level_under(&self, graph: u64, first: u64) -> Range<u64> {
        let Some((levels, run)) = self.graph_rows(graph) else {
            return 0..0;
        };
        let row = restrict(&levels[0], run, Some(first));
        levels[1].under(row)
    }

    /// The rows of level `depth` (0, 1 or 2) that belong to graph `graph`.
    pub(crate) fn graph_level(&self, graph: u64, depth: usize) -> Range<u64> {
        let Some((levels, run)) = self.graph_rows(graph) else {
            return 0..0;
        };
        levels[1..=depth].iter().fold(run, |rows, level| level.under(rows))
    }

    /// The id of row `row` of level `depth`.
    pub(crate) fn id_at(&self, depth: usize, row: u64) -> u64 {
        self.levels.as_ref().map_or(0, |levels| levels[depth].ids.get(row))
    }

    /// The rows of level `depth + 1` under the rows `rows` of level `depth`.
    pub(crate) fn under(&self, depth: usize, rows: Range<u64>) -> Range<u64> {
        self.levels.as_ref().map_or(0..0, |levels| levels[depth + 1].under(rows))
    }

    /// Under the first-level row of `first` in graph `graph`, the second-level
    /// rows `second` takes, and the third-level rows under them: for `GPOS`, a
    /// predicate's objects in a range and its rows with those objects.
    pub(crate) fn under_first(&self, graph: u64, first: u64, second: Bound) -> (Range<u64>, Range<u64>) {
        let Some((levels, run)) = self.graph_rows(graph) else {
            return (0..0, 0..0);
        };
        let rows = levels[1].under(restrict(&levels[0], run, Some(first)));
        let seconds = restrict_within(&levels[1], rows, second);
        let thirds = levels[2].under(seconds.clone());
        (seconds, thirds)
    }
}

/// How many rows of the last level lie under `rows` of level `k` and match
/// the bound ids of the levels below it.
fn count_under(levels: &[Level; 3], k: usize, rows: Range<u64>, bound: &[Option<u64>; 3]) -> u64 {
    if rows.is_empty() {
        return 0;
    }
    if k == 2 {
        return rows.end - rows.start;
    }
    if bound[k + 1..].iter().all(Option::is_none) {
        let leaves = levels[k + 1..].iter().fold(rows, |r, level| level.under(r));
        return leaves.end - leaves.start;
    }
    let level = &levels[k + 1];
    match bound[k + 1] {
        None => count_under(levels, k + 1, level.under(rows), bound),
        Some(id) => {
            // The runs of consecutive parents follow one another.
            let mut start = level.starts.select1(rows.start + 1).unwrap_or(level.len());
            let mut total = 0;
            for _ in rows {
                let run = level.run_from(start);
                start = run.end;
                total += count_under(levels, k + 1, restrict(level, run, Some(id)), bound);
            }
            total
        }
    }
}

/// What a scan takes at one level of an index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    /// Every id: a variable.
    Any,
    /// One id.
    Is(u64),
    /// The ids from the first to the second, both included.
    Within(u64, u64),
}

impl From<Option<u64>> for Bound {
    fn from(id: Option<u64>) -> Self {
        id.map_or(Bound::Any, Bound::Is)
    }
}

/// `run` cut down to the rows `bound` takes: a run's ids ascend, so a range
/// of ids is one range of rows, found by two binary searches.
#[inline]
fn restrict_within(level: &Level, run: Range<u64>, bound: Bound) -> Range<u64> {
    match bound {
        Bound::Any => run,
        Bound::Is(id) => restrict(level, run, Some(id)),
        Bound::Within(first, last) => {
            if first > last {
                return 0..0;
            }
            let start = level.ids.lower_bound(run.start, run.end, first);
            let end = level.ids.upper_bound(start, run.end, last);
            start..end
        }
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

/// The matching rows of one graph, in the index's order.
#[derive(Debug)]
pub struct Scan<'a> {
    levels: Option<&'a [Level; 3]>,
    bound: [Bound; 3],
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
        Scan { levels: None, bound: [Bound::Any; 3], rows: [0..0, 0..0, 0..0], ids: [0; 2], next_run: [(u64::MAX, 0); 2] }
    }

    /// The run of the children of `parent_row`, a row of level `child - 1`, at level `child` (1 or 2).
    #[inline]
    fn child_run(&mut self, levels: &'a [Level; 3], child: usize, parent_row: u64) -> Range<u64> {
        let level = &levels[child];
        let hint = &mut self.next_run[child - 1];
        let run = if hint.0 == parent_row { level.run_from(hint.1) } else { level.run(parent_row + 1) };
        *hint = (parent_row + 1, run.end);
        restrict_within(level, run, self.bound[child])
    }
}

impl Scan<'_> {
    /// Passes over the next `n` rows, as `n` calls of `next` would, but a run
    /// of the last level at a time by its length: a row of the level above is
    /// passed with its children unread. Returns how many of them there were
    /// not, the scan having ended.
    pub(crate) fn skip_rows(&mut self, mut n: u64) -> u64 {
        let Some(levels) = self.levels else { return n };
        loop {
            let left = self.rows[2].end - self.rows[2].start;
            if n < left {
                self.rows[2].start += n;
                return 0;
            }
            n -= left;
            self.rows[2].start = self.rows[2].end;
            // The last level unbound: the rows under what is left of the level above are one
            // range, and the row a leaf is under is found by its rank, without reading between.
            if self.bound[2] == Bound::Any && !self.rows[1].is_empty() {
                let leaves = levels[2].under(self.rows[1].clone());
                let all = leaves.end - leaves.start;
                if n >= all {
                    n -= all;
                    self.rows[1].start = self.rows[1].end;
                } else {
                    let leaf = leaves.start + n;
                    let row = levels[2].starts.rank1(leaf + 1) - 1;
                    self.ids[1] = levels[1].ids.get(row);
                    self.rows[1].start = row + 1;
                    self.rows[2] = leaf..self.child_run(levels, 2, row).end;
                    return 0;
                }
            }
            if let Some(row) = self.rows[1].next() {
                self.ids[1] = levels[1].ids.get(row);
                self.rows[2] = self.child_run(levels, 2, row);
                continue;
            }
            let Some(row) = self.rows[0].next() else { return n };
            self.ids[0] = levels[0].ids.get(row);
            if self.ids[0] == 0 {
                continue;
            }
            self.rows[1] = self.child_run(levels, 1, row);
        }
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
