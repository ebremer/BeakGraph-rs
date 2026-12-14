//! The numbers a build gives the blank nodes of a document, in the order it
//! meets them (SPEC §9.4): for each label, the number it was first given.
//!
//! A label is kept as a 128-bit hash of it, beside its number - 24 bytes,
//! in an open-addressing table - so a document of many blank nodes costs
//! little; and where a build may write to disk, a table past its budget is
//! moved into a file of its own, mapped into memory, which the system pages
//! in and out rather than the heap holding it. (Two labels of one document
//! would share a hash once in some 2^64 pairs.)

use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// Bytes a slot takes: the hash's two halves and the number.
const SLOT: usize = 24;
/// Slots a new table has.
const FIRST: usize = 1 << 10;

/// Where a table may go once it outgrows memory.
#[derive(Clone, Debug)]
struct Spill {
    dir: PathBuf,
    budget: u64,
}

#[derive(Debug)]
enum Table {
    Memory(Vec<[u64; 3]>),
    File(Mapped),
}

/// A table's file, mapped; removed when dropped, the mapping first.
#[derive(Debug)]
struct Mapped {
    map: Option<memmap2::MmapMut>,
    path: PathBuf,
    slots: usize,
}

impl Mapped {
    fn bytes(&self) -> &[u8] {
        self.map.as_deref().expect("mapped until dropped")
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        self.map.as_deref_mut().expect("mapped until dropped")
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        self.map = None;
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Table {
    fn slots(&self) -> usize {
        match self {
            Table::Memory(v) => v.len(),
            Table::File(m) => m.slots,
        }
    }

    fn slot(&self, i: usize) -> [u64; 3] {
        match self {
            Table::Memory(v) => v[i],
            Table::File(m) => {
                let b = &m.bytes()[i * SLOT..(i + 1) * SLOT];
                let word = |k: usize| u64::from_le_bytes(b[k * 8..k * 8 + 8].try_into().expect("8 bytes"));
                [word(0), word(1), word(2)]
            }
        }
    }

    fn set(&mut self, i: usize, slot: [u64; 3]) {
        match self {
            Table::Memory(v) => v[i] = slot,
            Table::File(m) => {
                let b = &mut m.bytes_mut()[i * SLOT..(i + 1) * SLOT];
                for (k, w) in slot.iter().enumerate() {
                    b[k * 8..k * 8 + 8].copy_from_slice(&w.to_le_bytes());
                }
            }
        }
    }
}

/// A document's labels and their numbers.
#[derive(Debug)]
pub(crate) struct Labels {
    table: Table,
    len: usize,
    spill: Option<Spill>,
}

impl Default for Labels {
    fn default() -> Self {
        Labels { table: Table::Memory(vec![[0; 3]; FIRST]), len: 0, spill: None }
    }
}

/// The 128-bit hash of a label, never all zeros (the empty slot).
fn key(label: &str) -> (u64, u64) {
    let hash = |salt: u8| {
        let mut h = std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default().build_hasher();
        h.write_u8(salt);
        h.write(label.as_bytes());
        h.finish()
    };
    (hash(0) | 1, hash(1))
}

impl Labels {
    /// Labels that move into a file of `dir` past `budget` bytes.
    pub(crate) fn spilling(dir: &Path, budget: u64) -> Self {
        Labels { spill: Some(Spill { dir: dir.to_owned(), budget }), ..Labels::default() }
    }

    /// Forgets every label: a new document's are its own.
    pub(crate) fn clear(&mut self) {
        self.table = Table::Memory(vec![[0; 3]; FIRST]);
        self.len = 0;
    }

    /// The number of `label`: the one it was given, or `next`, which is then taken.
    pub(crate) fn number(&mut self, label: &str, next: &mut u64) -> Result<u64> {
        let (lo, hi) = key(label);
        let mask = self.table.slots() - 1;
        let mut i = lo as usize & mask;
        loop {
            let [a, b, value] = self.table.slot(i);
            if a == 0 && b == 0 {
                break;
            }
            if a == lo && b == hi {
                return Ok(value);
            }
            i = (i + 1) & mask;
        }
        let n = *next;
        *next += 1;
        self.table.set(i, [lo, hi, n]);
        self.len += 1;
        if self.len * 10 > self.table.slots() * 7 {
            self.grow()?;
        }
        Ok(n)
    }

    /// The table at twice the slots: in memory, or in a file past the budget.
    fn grow(&mut self) -> Result<()> {
        let slots = self.table.slots() * 2;
        let to_file = self.spill.as_ref().is_some_and(|s| (slots * SLOT) as u64 > s.budget);
        let mut table = if to_file {
            let dir = &self.spill.as_ref().expect("a spill").dir;
            static FILES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = FILES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = dir.join(format!(".beakgraph-labels-{}-{n}", std::process::id()));
            let io = |e: std::io::Error| Error::Io(std::io::Error::new(e.kind(), format!("{}: {e}", path.display())));
            let file = File::options().read(true).write(true).create_new(true).open(&path).map_err(io)?;
            file.set_len((slots * SLOT) as u64).map_err(io)?;
            // SAFETY: the file is this table's own, made here with a name no
            // other writer uses and removed with the table; nothing else maps
            // it or changes its length while the mapping lives.
            #[allow(unsafe_code)]
            let map = unsafe { memmap2::MmapMut::map_mut(&file) }.map_err(io)?;
            Table::File(Mapped { map: Some(map), path, slots })
        } else {
            Table::Memory(vec![[0; 3]; slots])
        };
        let mask = slots - 1;
        for k in 0..self.table.slots() {
            let slot = self.table.slot(k);
            if slot[0] == 0 && slot[1] == 0 {
                continue;
            }
            let mut i = slot[0] as usize & mask;
            while table.slot(i) != [0; 3] {
                i = (i + 1) & mask;
            }
            table.set(i, slot);
        }
        self.table = table;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_keeps_its_first_number_in_memory_and_in_a_file() {
        let dir = std::env::temp_dir().join(format!("beakgraph-labels-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for mut labels in [Labels::default(), Labels::spilling(&dir, 4096)] {
            let mut next = 7;
            let numbers: Vec<u64> = (0..20_000).map(|i| labels.number(&format!("b{}", i % 15_000), &mut next).unwrap()).collect();
            assert_eq!(&numbers[..3], &[7, 8, 9]);
            assert_eq!(numbers[15_000], numbers[0], "met again, the same number");
            assert_eq!(next, 7 + 15_000);
            labels.clear();
            assert_eq!(labels.number("b0", &mut next).unwrap(), 7 + 15_000, "a new document's own");
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "the file is removed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
