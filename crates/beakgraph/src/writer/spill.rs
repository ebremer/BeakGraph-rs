//! What a writer keeps on disk when it does not keep it in memory: a
//! workspace of files, columns of numbers and arrays of bytes kept in memory
//! or in a file, terms written as bytes, and a sort of records too many for
//! memory, in sorted runs merged a few at a time.

use std::cmp::Ordering;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use crate::term::{Direction, Literal, Term};
use crate::{Error, Result};

/// Bytes of buffer for each file read or written.
const BUFFER: usize = 1 << 16;

/// A directory of a build's own files, removed with everything in it when
/// the build ends, however it ends.
pub(crate) struct Workspace {
    dir: PathBuf,
    next: AtomicU64,
}

impl Workspace {
    /// A new directory in `parent`, named for this process and build. One of
    /// that name may be there, another process's: two containers on one
    /// mounted directory may each run this as process 1. The next name is
    /// taken then, and the directory never shared.
    pub(crate) fn create(parent: &Path) -> Result<Arc<Workspace>> {
        static BUILDS: AtomicU64 = AtomicU64::new(0);
        let failed = |dir: &Path, e: std::io::Error| {
            Error::Io(std::io::Error::new(e.kind(), format!("cannot make the workspace {}: {e}", dir.display())))
        };
        std::fs::create_dir_all(parent).map_err(|e| failed(parent, e))?;
        loop {
            let n = BUILDS.fetch_add(1, AtomicOrdering::Relaxed);
            let dir = parent.join(format!(".beakgraph-work-{}-{n}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(Arc::new(Workspace { dir, next: AtomicU64::new(0) })),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(failed(&dir, e)),
            }
        }
    }

    /// A path for a new file of the workspace.
    pub(crate) fn file(&self, what: &str) -> PathBuf {
        let n = self.next.fetch_add(1, AtomicOrdering::Relaxed);
        self.dir.join(format!("{n:06}-{what}"))
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn create(path: &Path) -> Result<BufWriter<File>> {
    let file = File::create(path).map_err(|e| Error::Io(std::io::Error::new(e.kind(), format!("cannot write {}: {e}", path.display()))))?;
    Ok(BufWriter::with_capacity(BUFFER, file))
}

fn open(path: &Path) -> Result<BufReader<File>> {
    let file = File::open(path).map_err(|e| Error::Io(std::io::Error::new(e.kind(), format!("cannot read {}: {e}", path.display()))))?;
    Ok(BufReader::with_capacity(BUFFER, file))
}

/// A sequence of numbers a writer builds, in memory or in a file of the
/// workspace, with what its encoders need to know of it.
pub(crate) struct Column {
    kept: Kept,
    len: u64,
    /// The greatest value, as unsigned.
    max: u64,
    any_negative: bool,
}

enum Kept {
    Memory(Vec<u64>),
    Disk { path: PathBuf, out: Option<BufWriter<File>> },
}

impl Column {
    /// A column kept in memory.
    pub(crate) fn memory() -> Self {
        Self::of(Kept::Memory(Vec::new()))
    }

    /// A column in memory when `ws` is `None`, else in a file of `ws`.
    pub(crate) fn new(ws: Option<&Workspace>, what: &str) -> Result<Self> {
        match ws {
            None => Ok(Self::memory()),
            Some(ws) => {
                let path = ws.file(what);
                Ok(Self::of(Kept::Disk { out: Some(create(&path)?), path }))
            }
        }
    }

    fn of(kept: Kept) -> Self {
        Column { kept, len: 0, max: 0, any_negative: false }
    }

    /// Appends `v`.
    #[inline]
    pub(crate) fn push(&mut self, v: u64) -> Result<()> {
        self.len += 1;
        self.max = self.max.max(v);
        self.any_negative |= (v as i64) < 0;
        match &mut self.kept {
            Kept::Memory(values) => values.push(v),
            Kept::Disk { out, .. } => out.as_mut().expect("written until read").write_all(&v.to_le_bytes())?,
        }
        Ok(())
    }

    /// Values appended.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The greatest value, unsigned; 0 for an empty column.
    pub(crate) fn max(&self) -> u64 {
        self.max
    }

    /// Whether any value read as a signed number is negative.
    pub(crate) fn any_negative(&self) -> bool {
        self.any_negative
    }

    /// Calls `f` with each value in order; a column on disk is read once more each time.
    pub(crate) fn for_each(&mut self, mut f: impl FnMut(u64) -> Result<()>) -> Result<()> {
        match &mut self.kept {
            Kept::Memory(values) => values.iter().try_for_each(|&v| f(v)),
            Kept::Disk { path, out } => {
                if let Some(mut w) = out.take() {
                    w.flush()?;
                }
                let mut r = open(path)?;
                let mut buf = vec![0u8; BUFFER];
                let mut left = self.len;
                while left > 0 {
                    let n = ((left * 8) as usize).min(BUFFER);
                    r.read_exact(&mut buf[..n])?;
                    for &word in buf[..n].as_chunks::<8>().0 {
                        f(u64::from_le_bytes(word))?;
                    }
                    left -= n as u64 / 8;
                }
                Ok(())
            }
        }
    }

    /// The values, when the column is in memory.
    pub(crate) fn as_slice(&self) -> Option<&[u64]> {
        match &self.kept {
            Kept::Memory(v) => Some(v),
            Kept::Disk { .. } => None,
        }
    }
}

/// An array of bytes as an encoder makes it: in memory, or in a file of the workspace.
pub(crate) struct ByteSink {
    kept: ByteKept,
    len: u64,
}

enum ByteKept {
    Memory(Vec<u8>),
    Disk { path: PathBuf, out: BufWriter<File> },
}

/// A finished array of bytes.
pub(crate) enum Encoded {
    Memory(Vec<u8>),
    /// A file of the workspace, which the store takes over.
    File(PathBuf, u64),
}

impl ByteSink {
    /// An array in memory when `ws` is `None`, else in a file of `ws`.
    pub(crate) fn new(ws: Option<&Workspace>, what: &str) -> Result<Self> {
        let kept = match ws {
            None => ByteKept::Memory(Vec::new()),
            Some(ws) => {
                let path = ws.file(what);
                ByteKept::Disk { out: create(&path)?, path }
            }
        };
        Ok(ByteSink { kept, len: 0 })
    }

    /// Bytes written so far.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    pub(crate) fn finish(self) -> Result<Encoded> {
        Ok(match self.kept {
            ByteKept::Memory(b) => Encoded::Memory(b),
            ByteKept::Disk { path, mut out } => {
                out.flush()?;
                drop(out);
                Encoded::File(path, self.len)
            }
        })
    }
}

impl Write for ByteSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.write_all(buf)?;
        Ok(buf.len())
    }

    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.len += buf.len() as u64;
        match &mut self.kept {
            ByteKept::Memory(b) => {
                b.extend_from_slice(buf);
                Ok(())
            }
            ByteKept::Disk { out, .. } => out.write_all(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match &mut self.kept {
            ByteKept::Memory(_) => Ok(()),
            ByteKept::Disk { out, .. } => out.flush(),
        }
    }
}

// ---------------------------------------------------------------------------
// Terms as bytes
// ---------------------------------------------------------------------------

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

/// Appends `term` as bytes that [`Bytes::term`] reads back to the same term.
pub(crate) fn put_term(out: &mut Vec<u8>, term: &Term) {
    match term {
        Term::Iri(i) => {
            out.push(0);
            put_str(out, i);
        }
        Term::Blank(b) => {
            out.push(1);
            put_str(out, b);
        }
        Term::Literal(l) => match (l.language(), l.direction()) {
            (None, _) => {
                out.push(2);
                put_str(out, l.lexical());
                put_str(out, l.datatype());
            }
            (Some(tag), direction) => {
                out.push(match direction {
                    None => 3,
                    Some(Direction::Ltr) => 4,
                    Some(Direction::Rtl) => 5,
                });
                put_str(out, l.lexical());
                put_str(out, tag);
            }
        },
        Term::Triple(t) => {
            out.push(6);
            put_term(out, &t.subject);
            put_term(out, &t.predicate);
            put_term(out, &t.object);
        }
        Term::Sequence(elements) => {
            out.push(7);
            put_varint(out, elements.len() as u64);
            for e in elements {
                match e {
                    None => out.push(0),
                    Some(t) => {
                        out.push(1);
                        put_term(out, t);
                    }
                }
            }
        }
    }
}

/// Reads bytes [`put_term`] and its kin wrote.
pub(crate) struct Bytes<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Bytes<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Self {
        Bytes { b, at: 0 }
    }

    fn damaged() -> Error {
        Error::invalid("a file of the build's workspace is damaged")
    }

    fn byte(&mut self) -> Result<u8> {
        let v = *self.b.get(self.at).ok_or_else(Self::damaged)?;
        self.at += 1;
        Ok(v)
    }

    pub(crate) fn varint(&mut self) -> Result<u64> {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
            if shift > 63 {
                return Err(Self::damaged());
            }
        }
    }

    fn str(&mut self) -> Result<&'a str> {
        let n = self.varint()? as usize;
        let end = self.at.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(Self::damaged)?;
        let s = std::str::from_utf8(&self.b[self.at..end]).map_err(|_| Self::damaged())?;
        self.at = end;
        Ok(s)
    }

    pub(crate) fn term(&mut self) -> Result<Term> {
        Ok(match self.byte()? {
            0 => Term::iri(self.str()?),
            1 => Term::blank(self.str()?),
            2 => {
                let lexical = self.str()?;
                Term::Literal(Literal::typed(lexical, self.str()?))
            }
            k @ 3..=5 => {
                let lexical = self.str()?;
                let direction = match k {
                    3 => None,
                    4 => Some(Direction::Ltr),
                    _ => Some(Direction::Rtl),
                };
                Term::Literal(Literal::lang(lexical, self.str()?, direction))
            }
            6 => {
                let subject = self.term()?;
                let predicate = self.term()?;
                Term::triple(subject, predicate, self.term()?)
            }
            7 => {
                let n = self.varint()? as usize;
                let mut elements = Vec::with_capacity(n.min(1 << 16));
                for _ in 0..n {
                    elements.push(match self.byte()? {
                        0 => None,
                        _ => Some(self.term()?),
                    });
                }
                Term::Sequence(elements)
            }
            _ => return Err(Self::damaged()),
        })
    }
}

/// The bytes a term takes in memory, about: what a sort's budget counts.
pub(crate) fn term_bytes(term: &Term) -> usize {
    48 + match term {
        Term::Iri(s) | Term::Blank(s) => s.len(),
        Term::Literal(l) => l.lexical().len() + l.datatype().len() + l.language().map_or(0, str::len),
        Term::Triple(t) => term_bytes(&t.subject) + term_bytes(&t.predicate) + term_bytes(&t.object),
        Term::Sequence(e) => e.iter().flatten().map(term_bytes).sum::<usize>() + 8 * e.len(),
    }
}

// ---------------------------------------------------------------------------
// The sort of records too many for memory
// ---------------------------------------------------------------------------

/// A record a [`Sorter`] sorts: written and read as bytes, and weighed.
pub(crate) trait Record: Sized + Send + Sync {
    fn write(&self, out: &mut Vec<u8>);
    fn read(bytes: &mut Bytes<'_>) -> Result<Self>;
    /// About the bytes it takes in memory.
    fn weight(&self) -> usize;
}

/// How much a [`Sorter`] keeps in memory, and merges at once.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Budget {
    /// Records held before a run is sorted and spilled.
    pub records: usize,
    /// Bytes held before a run is sorted and spilled, whatever the count.
    pub bytes: usize,
    /// Runs merged at once; more are merged in passes.
    pub fan_in: usize,
}

/// A sort of records by `order` that spills sorted runs to the workspace
/// when its budget is spent and merges them, at most `fan_in` at once.
/// Records the order puts level come out in the order they were added.
pub(crate) struct Sorter<R: Record, F: Fn(&R, &R) -> Ordering + Sync> {
    ws: Arc<Workspace>,
    what: &'static str,
    order: F,
    budget: Budget,
    threads: usize,
    held: Vec<R>,
    held_bytes: usize,
    runs: Vec<PathBuf>,
    count: u64,
    /// The run being sorted and written on another thread while records
    /// come in: at most one. A run is spilled at half the budget, so the run
    /// filling and the run being written hold no more than the budget - what
    /// the reference's sorter, which writes as it stops, holds.
    writing: Option<std::thread::JoinHandle<Result<PathBuf>>>,
}

impl<R: Record + 'static, F: Fn(&R, &R) -> Ordering + Sync + Send + Clone + 'static> Sorter<R, F> {
    pub(crate) fn new(ws: &Arc<Workspace>, what: &'static str, budget: Budget, threads: usize, order: F) -> Self {
        Sorter {
            ws: Arc::clone(ws),
            what,
            order,
            budget,
            threads,
            held: Vec::new(),
            held_bytes: 0,
            runs: Vec::new(),
            count: 0,
            writing: None,
        }
    }

    /// Waits for the run being written, and keeps it.
    fn written(&mut self) -> Result<()> {
        if let Some(writing) = self.writing.take() {
            let path = writing.join().unwrap_or_else(|e| std::panic::resume_unwind(e))?;
            self.runs.push(path);
        }
        Ok(())
    }

    pub(crate) fn push(&mut self, r: R) -> Result<()> {
        self.held_bytes += r.weight();
        self.held.push(r);
        self.count += 1;
        if self.held.len() >= (self.budget.records / 2).max(1) || self.held_bytes >= self.budget.bytes / 2 {
            self.spill()?;
        }
        Ok(())
    }

    /// The records held, sorted stably, on the sorter's threads.
    fn sorted_held(&mut self) -> Vec<R> {
        let held = std::mem::take(&mut self.held);
        self.held_bytes = 0;
        sorted(held, &self.order, self.threads)
    }

    /// Sorts what is held and writes it out as a run, on another thread,
    /// once the run before is written: the records go on coming meanwhile.
    fn spill(&mut self) -> Result<()> {
        if self.held.is_empty() {
            return Ok(());
        }
        self.written()?;
        let held = std::mem::take(&mut self.held);
        self.held_bytes = 0;
        let (path, order, threads) = (self.ws.file(self.what), self.order.clone(), self.threads);
        self.writing = Some(std::thread::spawn(move || {
            let held = sorted(held, &order, threads);
            let mut out = create(&path)?;
            let mut buf = Vec::new();
            for r in &held {
                buf.clear();
                r.write(&mut buf);
                put_len_prefixed(&mut out, &buf)?;
            }
            out.flush()?;
            Ok(path)
        }));
        Ok(())
    }

    /// Every record, in no order that means anything, the sort going on after.
    pub(crate) fn each(&mut self, mut f: impl FnMut(&R) -> Result<()>) -> Result<()> {
        self.written()?;
        self.held.iter().try_for_each(&mut f)?;
        for path in &self.runs {
            let mut run = RunReader::open(path)?;
            while let Some(r) = run.next()? {
                f(&r)?;
            }
        }
        Ok(())
    }

    /// Gives every record away, in no order that means anything, each run's
    /// file gone once it is read: for a sort of them in another order.
    pub(crate) fn drain(mut self, mut f: impl FnMut(R) -> Result<()>) -> Result<()> {
        self.written()?;
        std::mem::take(&mut self.held).into_iter().try_for_each(&mut f)?;
        for path in std::mem::take(&mut self.runs) {
            let mut run = RunReader::open(&path)?;
            while let Some(r) = run.next()? {
                f(r)?;
            }
            drop(run);
            let _ = std::fs::remove_file(path);
        }
        Ok(())
    }

    /// The records in order: what is held, and the runs, merged; runs past
    /// `fan_in` are merged in passes first, the oldest first.
    pub(crate) fn finish(mut self) -> Result<Merge<R, F>> {
        self.written()?;
        let held = self.sorted_held();
        let fan_in = self.budget.fan_in.max(2);
        while self.runs.len() + usize::from(!held.is_empty()) > fan_in {
            let take = fan_in.min(self.runs.len());
            let group: Vec<PathBuf> = self.runs.drain(..take).collect();
            let path = self.ws.file(self.what);
            {
                let readers = group.iter().map(|p| RunReader::open(p)).collect::<Result<Vec<_>>>()?;
                let mut merge = Merge::of(readers, Vec::new(), &self.order)?;
                let mut out = create(&path)?;
                let mut buf = Vec::new();
                while let Some(r) = merge.next_by(&self.order)? {
                    buf.clear();
                    r.write(&mut buf);
                    put_len_prefixed(&mut out, &buf)?;
                }
                out.flush()?;
            }
            for p in group {
                let _ = std::fs::remove_file(p);
            }
            // The merged run is older than every run left.
            self.runs.insert(0, path);
        }
        let readers = self.runs.iter().map(|p| RunReader::open(p)).collect::<Result<Vec<_>>>()?;
        let mut merge = Merge::of(readers, held, &self.order)?;
        merge.order = Some(self.order);
        Ok(merge)
    }
}

/// `held`, sorted stably by `order` on `threads` threads.
fn sorted<R: Record>(held: Vec<R>, order: &(impl Fn(&R, &R) -> Ordering + Sync), threads: usize) -> Vec<R> {
    let mut index: Vec<u32> = (0..held.len() as u32).collect();
    crate::par::merge_sort(&mut index, threads, &|a: &u32, b: &u32| order(&held[*a as usize], &held[*b as usize]).is_lt());
    let mut slots: Vec<Option<R>> = held.into_iter().map(Some).collect();
    index.into_iter().map(|i| slots[i as usize].take().expect("each once")).collect()
}

fn put_len_prefixed(out: &mut impl Write, record: &[u8]) -> Result<()> {
    let mut len = Vec::with_capacity(10);
    put_varint(&mut len, record.len() as u64);
    out.write_all(&len)?;
    out.write_all(record)?;
    Ok(())
}

/// A run being read back, a record at a time.
pub(crate) struct RunReader {
    r: BufReader<File>,
    buf: Vec<u8>,
}

impl RunReader {
    fn open(path: &Path) -> Result<Self> {
        Ok(RunReader { r: open(path)?, buf: Vec::new() })
    }

    fn next<R: Record>(&mut self) -> Result<Option<R>> {
        // The length, a varint; the end of the file before it is the end of the run.
        let (mut len, mut shift) = (0u64, 0);
        loop {
            let mut b = [0u8];
            match self.r.read(&mut b)? {
                0 if shift == 0 => return Ok(None),
                0 => return Err(Bytes::damaged()),
                _ => {}
            }
            len |= u64::from(b[0] & 0x7f) << shift;
            if b[0] & 0x80 == 0 {
                break;
            }
            shift += 7;
            if shift > 63 {
                return Err(Bytes::damaged());
            }
        }
        self.buf.resize(len as usize, 0);
        self.r.read_exact(&mut self.buf)?;
        R::read(&mut Bytes::new(&self.buf)).map(Some)
    }
}

/// Sorted runs merged into one sequence: a heap of the runs' heads, the
/// earlier run first among level records.
pub(crate) struct Merge<R: Record, F: Fn(&R, &R) -> Ordering> {
    readers: Vec<RunReader>,
    /// The records held in memory: the last source.
    held: std::vec::IntoIter<R>,
    /// The sources' heads, as a heap by (record, source).
    heap: Vec<(R, usize)>,
    order: Option<F>,
}

impl<R: Record, F: Fn(&R, &R) -> Ordering> Merge<R, F> {
    fn of(mut readers: Vec<RunReader>, held: Vec<R>, order: &F) -> Result<Self> {
        let mut heap = Vec::with_capacity(readers.len() + 1);
        for (i, r) in readers.iter_mut().enumerate() {
            if let Some(first) = r.next()? {
                heap.push((first, i));
            }
        }
        let mut held = held.into_iter();
        if let Some(first) = held.next() {
            heap.push((first, readers.len()));
        }
        let mut m = Merge { readers, held, heap, order: None };
        for i in (0..m.heap.len() / 2).rev() {
            m.sift_down(i, order);
        }
        Ok(m)
    }

    fn before(a: &(R, usize), b: &(R, usize), order: &F) -> bool {
        match order(&a.0, &b.0) {
            Ordering::Less => true,
            Ordering::Greater => false,
            Ordering::Equal => a.1 < b.1,
        }
    }

    fn sift_down(&mut self, mut i: usize, order: &F) {
        let n = self.heap.len();
        loop {
            let (l, r) = (2 * i + 1, 2 * i + 2);
            let mut least = i;
            if l < n && Self::before(&self.heap[l], &self.heap[least], order) {
                least = l;
            }
            if r < n && Self::before(&self.heap[r], &self.heap[least], order) {
                least = r;
            }
            if least == i {
                return;
            }
            self.heap.swap(i, least);
            i = least;
        }
    }

    /// The next record in order.
    pub(crate) fn next(&mut self) -> Result<Option<R>> {
        let order = self.order.take().expect("a finished sort's merge");
        let r = self.next_by(&order);
        self.order = Some(order);
        r
    }

    fn next_by(&mut self, order: &F) -> Result<Option<R>> {
        if self.heap.is_empty() {
            return Ok(None);
        }
        let source = self.heap[0].1;
        let next = if source == self.readers.len() { self.held.next() } else { self.readers[source].next()? };
        let top = match next {
            Some(r) => std::mem::replace(&mut self.heap[0], (r, source)).0,
            None => {
                let last = self.heap.len() - 1;
                self.heap.swap(0, last);
                self.heap.pop().expect("not empty").0
            }
        };
        self.sift_down(0, order);
        Ok(Some(top))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Another process may have this one's id, in a container of its own.
    #[test]
    fn a_workspace_is_never_one_that_is_there() {
        let dir = std::env::temp_dir().join(format!("beakgraph-workspaces-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // Its parent is made. Tests of this process make workspaces too, so the names after it are many.
        let first = Workspace::create(&dir.join("a")).unwrap();
        let name = first.dir.file_name().unwrap().to_str().unwrap().to_owned();
        let (stem, n) = name.rsplit_once('-').unwrap();
        let n: u64 = n.parse().unwrap();
        let others: Vec<PathBuf> = (n + 1..n + 200).map(|n| dir.join("a").join(format!("{stem}-{n}"))).collect();
        for other in &others {
            std::fs::create_dir(other).unwrap();
            std::fs::write(other.join("000000-ids"), "another's").unwrap();
        }
        let ours = Workspace::create(&dir.join("a")).unwrap();
        assert!(!others.contains(&ours.dir) && ours.dir != first.dir, "{}", ours.dir.display());
        std::fs::write(ours.file("ids"), "ours").unwrap();
        drop((first, ours));
        for other in &others {
            assert_eq!(std::fs::read_to_string(other.join("000000-ids")).unwrap(), "another's");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    impl Record for (u64, u64) {
        fn write(&self, out: &mut Vec<u8>) {
            put_varint(out, self.0);
            put_varint(out, self.1);
        }
        fn read(b: &mut Bytes<'_>) -> Result<Self> {
            Ok((b.varint()?, b.varint()?))
        }
        fn weight(&self) -> usize {
            16
        }
    }

    #[test]
    fn a_sort_of_many_runs_merged_in_passes_is_a_stable_sort() {
        let dir = std::env::temp_dir().join(format!("beakgraph-spill-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ws = Workspace::create(&dir).unwrap();
        let input: Vec<(u64, u64)> = (0..10_000u64).map(|i| ((i * 7919) % 97, i)).collect();
        for (records, fan_in, threads) in [(10_000, 2, 1), (64, 2, 1), (100, 3, 4), (20, 5, 1), (333, 64, 8)] {
            let budget = Budget { records, bytes: usize::MAX, fan_in };
            let mut sorter = Sorter::new(&ws, "test", budget, threads, |a: &(u64, u64), b: &(u64, u64)| a.0.cmp(&b.0));
            for &r in &input {
                sorter.push(r).unwrap();
            }
            let mut merge = sorter.finish().unwrap();
            let mut got = Vec::new();
            while let Some(r) = merge.next().unwrap() {
                got.push(r);
            }
            let mut expected = input.clone();
            expected.sort_by_key(|r| r.0); // stable
            assert_eq!(got, expected, "{records} a run, {fan_in} at once");
        }
        drop(ws);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn terms_are_read_back_as_written() {
        let terms = vec![
            Term::iri("http://example.org/é"),
            Term::blank("b0"),
            Term::Literal(Literal::simple("x")),
            Term::Literal(Literal::typed("1", "http://www.w3.org/2001/XMLSchema#int")),
            Term::Literal(Literal::lang("chat", "fr", None)),
            Term::Literal(Literal::lang("مرحبا", "ar", Some(Direction::Rtl))),
            Term::triple(
                Term::iri("s"),
                Term::iri("p"),
                Term::triple(Term::blank("x"), Term::iri("q"), Term::Literal(Literal::simple("o"))),
            ),
            Term::Sequence(vec![Some(Term::iri("a")), None, Some(Term::Sequence(vec![]))]),
        ];
        let mut out = Vec::new();
        for t in &terms {
            put_term(&mut out, t);
        }
        let mut b = Bytes::new(&out);
        for t in &terms {
            assert_eq!(&b.term().unwrap(), t);
        }
    }
}
