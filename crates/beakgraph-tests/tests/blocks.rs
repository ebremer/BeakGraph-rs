//! Stores read through blocks the caller gives (`BeakGraph::open_blocks`):
//! the same quads as from the file, whatever the blocks' size, and a block
//! that cannot be read, or is not the length it should be, an error of the
//! call that needed it.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use beakgraph::{BeakGraph, Blocks, Term};

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

/// A file's bytes in blocks of `size`, the first `good` reads of them answered.
struct InMemory {
    bytes: Vec<u8>,
    size: usize,
    good: AtomicUsize,
    reads: AtomicUsize,
    /// Bytes left off the end of each block: a caller's mistake.
    short: usize,
}

impl InMemory {
    fn new(name: &str, size: usize) -> Self {
        let bytes = std::fs::read(testdata(name)).unwrap();
        InMemory { bytes, size, good: AtomicUsize::new(usize::MAX), reads: AtomicUsize::new(0), short: 0 }
    }
}

impl Blocks for InMemory {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn block_size(&self) -> u64 {
        self.size as u64
    }

    fn block(&self, index: u64) -> io::Result<Arc<[u8]>> {
        if self.reads.fetch_add(1, Ordering::Relaxed) >= self.good.load(Ordering::Relaxed) {
            return Err(io::Error::other("cut off"));
        }
        let start = index as usize * self.size;
        let end = (start + self.size).min(self.bytes.len());
        Ok(self.bytes[start..end - self.short].into())
    }
}

/// Every quad of the store, as N-Quads lines.
fn quads(bg: &BeakGraph) -> beakgraph::Result<Vec<String>> {
    bg.quads_matching(None, None, None, None)?.map(|q| q.map(|q| q.to_string())).collect()
}

#[test]
fn a_store_read_by_blocks_is_the_file_s() {
    for name in ["appendix_a/appendixA.h5", "gen/gen.h5", "spatial/geo.h5"] {
        let file = BeakGraph::open(testdata(name)).unwrap();
        let expected = quads(&file).unwrap();
        assert!(!expected.is_empty());
        // Small and odd, usual, and the file in one.
        for size in [61, 4096, 128 * 1024, 1 << 30] {
            let mut bg = BeakGraph::open_blocks(Arc::new(InMemory::new(name, size)), name).unwrap();
            assert_eq!(quads(&bg).unwrap(), expected, "{name} in blocks of {size}");
            assert_eq!((bg.num_quads(), bg.format_version()), (file.num_quads(), file.format_version()));
            // As many terms kept as a server of many stores would: the same answers.
            bg.set_cached_terms(16);
            assert_eq!(quads(&bg).unwrap(), expected, "{name}, few terms kept");
        }
    }
}

#[test]
fn a_block_that_cannot_be_read_is_an_error() {
    let name = "gen/gen.h5";
    let whole = Arc::new(InMemory::new(name, 512));
    let bg = BeakGraph::open_blocks(whole.clone(), name).unwrap();
    let opening = whole.reads.load(Ordering::Relaxed);
    // Cut off after opening: a lookup and a scan say so.
    whole.good.store(0, Ordering::Relaxed);
    assert!(bg.count(None, Some(&Term::iri("http://example.org/none")), None, None).is_err());
    let e = quads(&bg).unwrap_err().to_string();
    assert!(e.contains("cut off"), "{e}");
    // Read again, it answers again: no failure is kept.
    whole.good.store(usize::MAX, Ordering::Relaxed);
    assert_eq!(quads(&bg).unwrap(), quads(&BeakGraph::open(testdata(name)).unwrap()).unwrap());
    // Cut off anywhere while it is opened: it does not open.
    for good in 0..opening.min(40) {
        let cut = InMemory::new(name, 512);
        cut.good.store(good, Ordering::Relaxed);
        assert!(BeakGraph::open_blocks(Arc::new(cut), name).is_err(), "{good} reads of {opening}");
    }
}

#[test]
fn blocks_that_are_not_what_they_say_are_refused() {
    let name = "appendix_a/appendixA.h5";
    let mut short = InMemory::new(name, 4096);
    short.short = 1;
    let e = BeakGraph::open_blocks(Arc::new(short), name).unwrap_err().to_string();
    assert!(e.contains("block 0 holds 4095 bytes"), "{e}");
    assert!(BeakGraph::open_blocks(Arc::new(InMemory::new(name, 0)), name).is_err(), "blocks of 0 bytes");
    // No HDF5 file: a Zarr archive is read from a local file.
    assert!(BeakGraph::open_blocks(Arc::new(InMemory::new("appendix_a/appendixA.zarr.zip", 4096)), name).is_err());
    let mut empty = InMemory::new(name, 4096);
    empty.bytes.clear();
    assert!(BeakGraph::open_blocks(Arc::new(empty), name).is_err(), "no bytes");
}
