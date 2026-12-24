//! Block-structured unsigned integer sequences (SPEC §5.1a, format v6), the
//! form of a store's id sequences, and [`IdSeq`], which reads either form.
//!
//! A sequence `X` is two datasets: `X`, its blocks of `blockEntries` entries
//! each packed at the width of its own spread, and `X_blocks`, a directory of
//! one 9-byte entry (base, width) a block.

use super::{BitPacked, min_bits, partition_point};
use crate::io::Data;
use crate::{Error, Result};

/// Blocks a writer may fill at most (SPEC §5.1a, "Block size").
const MAX_BLOCKS: u64 = 1 << 22;
/// Bytes of a directory entry: an 8-byte base and a 1-byte width.
const DIR_ENTRY: u64 = 9;

/// A block-structured sequence, read where it lies. Its directory is held in memory.
#[derive(Clone, Debug)]
pub struct Blocked {
    data: Data,
    len: u64,
    /// log2 of the entries per block.
    shift: u32,
    bases: Vec<u64>,
    widths: Vec<u8>,
    /// Byte offset of each block in `data`.
    offsets: Vec<u64>,
}

impl Blocked {
    /// A sequence of `len` entries in blocks of `block_entries`, over the
    /// blocks `data` and the directory `dir`. `declared_width`, when given, is
    /// the dataset's `width` attribute: no block may declare more. `what`
    /// names the dataset in errors.
    pub fn new(data: Data, dir: &Data, len: u64, block_entries: u64, declared_width: Option<u64>, what: &str) -> Result<Self> {
        if block_entries == 0 || !block_entries.is_power_of_two() {
            return Err(Error::format(format!(
                "'{what}' declares blockEntries {block_entries}; it must be a power of two (SPECIFICATIONS.md §5.1a)"
            )));
        }
        if len == 0 {
            return Err(Error::format(format!("'{what}' declares no entries; an empty sequence is not written (SPECIFICATIONS.md §5.1a)")));
        }
        let shift = block_entries.trailing_zeros();
        let blocks = len.div_ceil(block_entries);
        // A count from a damaged store may be more than any directory has.
        let needed = blocks.saturating_mul(DIR_ENTRY);
        if dir.len() != needed {
            return Err(Error::format(format!(
                "'{what}_blocks' holds {} bytes; {blocks} blocks of {block_entries} entries need {needed} (SPECIFICATIONS.md §5.1a)",
                dir.len()
            )));
        }
        let dir = dir.bytes(0..dir.len())?;
        let mut bases = Vec::with_capacity(blocks as usize);
        let mut widths = Vec::with_capacity(blocks as usize);
        let mut offsets = Vec::with_capacity(blocks as usize);
        let mut offset = 0u64;
        for (b, entry) in dir.as_chunks::<{ DIR_ENTRY as usize }>().0.iter().enumerate() {
            let base = u64::from_be_bytes(entry[..8].try_into().expect("8 bytes"));
            let width = entry[8];
            if width > 57 && width != 64 {
                return Err(Error::format(format!(
                    "block {b} of '{what}' declares width {width}; a block is 0 to 57 bits wide, or 64 (SPECIFICATIONS.md §5.1a)"
                )));
            }
            if let Some(max) = declared_width
                && width as u64 > max
            {
                return Err(Error::format(format!(
                    "block {b} of '{what}' declares width {width}, more than the dataset's {max} (SPECIFICATIONS.md §5.1a)"
                )));
            }
            let count = if b as u64 == blocks - 1 { len - (blocks - 1) * block_entries } else { block_entries };
            bases.push(base);
            widths.push(width);
            offsets.push(offset);
            offset = offset
                .checked_add(block_bytes(count, width as u32))
                .ok_or_else(|| Error::format(format!("the blocks of '{what}' overflow 64 bits")))?;
        }
        if data.len() < offset {
            return Err(Error::format(format!("'{what}' holds {} bytes where its directory declares {offset} (truncated?)", data.len())));
        }
        Ok(Blocked { data, len, shift, bases, widths, offsets })
    }

    /// How many entries.
    #[inline]
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether there are no entries (never: an empty sequence is not written).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Entries per block.
    #[inline]
    pub fn block_entries(&self) -> u64 {
        1 << self.shift
    }

    /// Entry `i`.
    #[inline]
    pub fn get(&self, i: u64) -> u64 {
        debug_assert!(i < self.len, "entry {i} of {}", self.len);
        let b = (i >> self.shift) as usize;
        let j = i & ((1 << self.shift) - 1);
        let width = self.widths[b] as u32;
        let base = self.bases[b];
        if width == 0 {
            return base;
        }
        let bit = j * width as u64;
        let word = self.data.u64_be(self.offsets[b] + (bit >> 3));
        if width == 64 { word } else { base.wrapping_add((word >> (64 - (bit & 7) as u32 - width)) & ((1u64 << width) - 1)) }
    }

    /// The first index in `lo..hi` whose entry is not below `v`, the entries
    /// of `lo..hi` ascending (unsigned). `hi` when there is none.
    ///
    /// A block lying wholly inside an ascending run starts with its smallest
    /// entry, its base, so the search is narrowed to one block from the
    /// directory alone before any data is read. The run's first and last
    /// blocks may be shared with a neighbouring run; their bases are not used.
    pub fn lower_bound(&self, lo: u64, hi: u64, v: u64) -> u64 {
        let (lo, hi) = self.narrow(lo, hi, |base| base < v);
        partition_point(lo, hi, |i| self.get(i) < v)
    }

    /// The first index in `lo..hi` whose entry is above `v`; `hi` when there is none.
    pub fn upper_bound(&self, lo: u64, hi: u64, v: u64) -> u64 {
        let (lo, hi) = self.narrow(lo, hi, |base| base <= v);
        partition_point(lo, hi, |i| self.get(i) <= v)
    }

    /// Narrows `lo..hi` by the bases of the whole blocks inside it: `before`
    /// is the search's predicate, true on a prefix of the run.
    fn narrow(&self, lo: u64, hi: u64, before: impl Fn(u64) -> bool) -> (u64, u64) {
        debug_assert!(lo <= hi && hi <= self.len);
        let first = lo.div_ceil(1 << self.shift);
        let end = hi >> self.shift;
        if first >= end {
            return (lo, hi);
        }
        // Blocks first..end are whole and inside the run; p is the first of them whose base fails.
        let p = partition_point(first, end, |b| before(self.bases[b as usize]));
        let lo = if p > first { ((p - 1) << self.shift).max(lo) } else { lo };
        let hi = if p < end { (p << self.shift).min(hi) } else { hi };
        (lo, hi)
    }

    /// All entries, in order.
    pub fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        (0..self.len).map(move |i| self.get(i))
    }
}

/// Bytes of a block of `count` entries at `width`: whole 64-bit words.
fn block_bytes(count: u64, width: u32) -> u64 {
    8 * (count * width as u64).div_ceil(64)
}

/// The entries per block a writer uses for a sequence of `len` entries: the
/// smallest of 1024, 4096, 16384, ... that gives at most 2^22 blocks. A
/// function of `len` alone, so that every writer makes the same bytes.
pub fn block_entries_for(len: u64) -> u64 {
    let mut k = 1024u64;
    while len.div_ceil(k) > MAX_BLOCKS {
        k *= 4;
    }
    k
}

/// Encodes a block-structured sequence of a length known beforehand, a
/// block at a time, its data written to `out` as each block is full: the
/// bytes of [`BlockedBytes::encode`], streamed.
pub struct BlockedEncoder<W: std::io::Write> {
    out: W,
    len: u64,
    block_entries: u64,
    block: Vec<u64>,
    directory: Vec<u8>,
    widest: u32,
    pushed: u64,
}

/// What a [`BlockedEncoder`] made besides its data.
pub struct BlockedDone {
    /// The dataset `X_blocks`: 9 bytes a block.
    pub directory: Vec<u8>,
    /// Attribute `numEntries`.
    pub num_entries: u64,
    /// Attribute `blockEntries`.
    pub block_entries: u32,
    /// Attribute `width`: the widest block's.
    pub width: u32,
}

impl<W: std::io::Write> BlockedEncoder<W> {
    /// An encoder of `len` values, which must then be pushed, into `out`.
    pub fn new(len: u64, out: W) -> Self {
        let k = block_entries_for(len);
        BlockedEncoder {
            out,
            len,
            block_entries: k,
            block: Vec::with_capacity(k.min(len) as usize),
            directory: Vec::with_capacity(len.div_ceil(k) as usize * DIR_ENTRY as usize),
            widest: 0,
            pushed: 0,
        }
    }

    /// Appends `v`.
    #[inline]
    pub fn push(&mut self, v: u64) -> std::io::Result<()> {
        self.block.push(v);
        self.pushed += 1;
        if self.block.len() as u64 == self.block_entries {
            self.flush_block()?;
        }
        Ok(())
    }

    fn flush_block(&mut self) -> std::io::Result<()> {
        let block = &self.block;
        let base = *block.iter().min().expect("a block has entries");
        let max = *block.iter().max().expect("a block has entries");
        let spread = max - base;
        let mut width = if spread == 0 { 0 } else { min_bits(spread) };
        if width > 57 {
            width = 64;
        }
        self.widest = self.widest.max(width);
        self.directory.extend_from_slice(&base.to_be_bytes());
        self.directory.push(width as u8);
        let mut data = Vec::with_capacity(block_bytes(block.len() as u64, width) as usize);
        match width {
            0 => {}
            64 => {
                for &v in block {
                    data.extend_from_slice(&v.to_be_bytes());
                }
            }
            _ => {
                let mut acc = 0u128;
                let mut pending = 0u32;
                for &v in block {
                    acc = (acc << width) | (v - base) as u128;
                    pending += width;
                    while pending >= 8 {
                        pending -= 8;
                        data.push((acc >> pending) as u8);
                    }
                    acc &= (1u128 << pending) - 1;
                }
                if pending > 0 {
                    data.push((acc << (8 - pending)) as u8);
                }
            }
        }
        data.resize(block_bytes(block.len() as u64, width) as usize, 0);
        self.out.write_all(&data)?;
        self.block.clear();
        Ok(())
    }

    /// The last block and the tail written: the output, and the rest.
    pub fn finish(mut self) -> std::io::Result<(W, BlockedDone)> {
        debug_assert_eq!(self.pushed, self.len, "as many values as announced");
        if !self.block.is_empty() {
            self.flush_block()?;
        }
        self.out.write_all(&[0u8; 8])?;
        let done =
            BlockedDone { directory: self.directory, num_entries: self.len, block_entries: self.block_entries as u32, width: self.widest };
        Ok((self.out, done))
    }
}

/// A block-structured sequence as a writer hands it to a container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockedBytes {
    /// The dataset `X`: the blocks and the 8-byte tail.
    pub data: Vec<u8>,
    /// The dataset `X_blocks`: 9 bytes a block.
    pub directory: Vec<u8>,
    /// Attribute `numEntries`.
    pub num_entries: u64,
    /// Attribute `blockEntries`.
    pub block_entries: u32,
    /// Attribute `width`: the widest block's.
    pub width: u32,
}

impl BlockedBytes {
    /// Encodes `values`. `None` for an empty sequence, which is not written.
    pub fn encode(values: &[u64]) -> Option<Self> {
        if values.is_empty() {
            return None;
        }
        let mut e = BlockedEncoder::new(values.len() as u64, Vec::new());
        for &v in values {
            e.push(v).expect("a Vec takes any bytes");
        }
        let (data, done) = e.finish().expect("a Vec takes any bytes");
        Some(BlockedBytes {
            data,
            directory: done.directory,
            num_entries: done.num_entries,
            block_entries: done.block_entries,
            width: done.width,
        })
    }

    /// Reads the encoded sequence back, for tests and for writers that search what they wrote.
    pub fn reader(&self, what: &str) -> Result<Blocked> {
        Blocked::new(
            Data::from_vec(self.data.clone()),
            &Data::from_vec(self.directory.clone()),
            self.num_entries,
            self.block_entries as u64,
            Some(self.width as u64),
            what,
        )
    }
}

/// A sequence of ids in either of its forms: block-structured since format v6
/// (SPEC §5.1a), one width for the whole sequence before (SPEC §5.1). A
/// dataset says which it is by carrying `blockEntries` or not.
#[derive(Clone, Debug)]
pub enum IdSeq {
    /// One width for every entry.
    Packed(BitPacked),
    /// Blocks, each with its own base and width.
    Blocked(Blocked),
}

impl IdSeq {
    /// How many entries.
    #[inline]
    pub fn len(&self) -> u64 {
        match self {
            IdSeq::Packed(p) => p.len(),
            IdSeq::Blocked(b) => b.len(),
        }
    }

    /// Whether there are no entries.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Entry `i`.
    #[inline]
    pub fn get(&self, i: u64) -> u64 {
        match self {
            IdSeq::Packed(p) => p.get(i),
            IdSeq::Blocked(b) => b.get(i),
        }
    }

    /// The first index in `lo..hi` whose entry is not below `v`, the entries
    /// of `lo..hi` ascending; `hi` when there is none.
    pub fn lower_bound(&self, lo: u64, hi: u64, v: u64) -> u64 {
        match self {
            IdSeq::Packed(p) => partition_point(lo, hi, |i| p.get(i) < v),
            IdSeq::Blocked(b) => b.lower_bound(lo, hi, v),
        }
    }

    /// The first index in `lo..hi` whose entry is above `v`; `hi` when there is none.
    pub fn upper_bound(&self, lo: u64, hi: u64, v: u64) -> u64 {
        match self {
            IdSeq::Packed(p) => partition_point(lo, hi, |i| p.get(i) <= v),
            IdSeq::Blocked(b) => b.upper_bound(lo, hi, v),
        }
    }

    /// The index in `lo..hi` whose entry is `v`, the entries ascending and distinct.
    pub fn binary_search(&self, lo: u64, hi: u64, v: u64) -> Option<u64> {
        let i = self.lower_bound(lo, hi, v);
        (i < hi && self.get(i) == v).then_some(i)
    }

    /// All entries, in order.
    pub fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        (0..self.len()).map(move |i| self.get(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_count_no_directory_has_blocks_for_is_an_error() {
        for (len, entries) in [(u64::MAX, 1), (u64::MAX, 2), (1 << 62, 1)] {
            let e = Blocked::new(Data::empty(), &Data::empty(), len, entries, None, "x").unwrap_err();
            assert!(e.to_string().contains("'x_blocks' holds 0 bytes"), "{e}");
        }
    }

    #[test]
    fn block_size_is_a_function_of_the_length() {
        assert_eq!(block_entries_for(1), 1024);
        assert_eq!(block_entries_for(1024 << 22), 1024);
        assert_eq!(block_entries_for((1024 << 22) + 1), 4096);
        assert_eq!(block_entries_for(4096 << 22), 4096);
        assert_eq!(block_entries_for((4096 << 22) + 1), 16384);
    }

    #[test]
    fn appendix_a_graphs_list() {
        // dictionary/graphs = [1, 3, 5]: base 1, spread 4, width 3; one word and the tail.
        let e = BlockedBytes::encode(&[1, 3, 5]).unwrap();
        assert_eq!(e.width, 3);
        assert_eq!(e.block_entries, 1024);
        assert_eq!(e.num_entries, 3);
        assert_eq!(e.directory, [0, 0, 0, 0, 0, 0, 0, 1, 3]);
        // 000 010 100 -> 0000 1010 0...
        assert_eq!(e.data, [0x0a, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(e.reader("graphs").unwrap().iter().collect::<Vec<_>>(), [1, 3, 5]);
    }

    #[test]
    fn a_constant_sequence_is_the_tail_alone() {
        let e = BlockedBytes::encode(&[7; 5000]).unwrap();
        assert_eq!(e.width, 0);
        assert_eq!(e.data, [0u8; 8]);
        assert_eq!(e.directory.len(), 9 * 5);
        let r = e.reader("x").unwrap();
        assert!(r.iter().all(|v| v == 7));
        assert_eq!(r.len(), 5000);
    }

    #[test]
    fn wide_spreads_take_64_bits_and_store_the_entries_themselves() {
        let values = [5u64, u64::MAX - 3, 1 << 60, 5, 6];
        let e = BlockedBytes::encode(&values).unwrap();
        assert_eq!(e.width, 64);
        assert_eq!(&e.directory[..8], &5u64.to_be_bytes());
        assert_eq!(e.directory[8], 64);
        assert_eq!(e.data.len(), 5 * 8 + 8);
        assert_eq!(&e.data[8..16], &(u64::MAX - 3).to_be_bytes());
        assert_eq!(e.reader("x").unwrap().iter().collect::<Vec<_>>(), values);
        // A spread of exactly 58 bits also takes 64.
        let e = BlockedBytes::encode(&[1, 1 + (1 << 57)]).unwrap();
        assert_eq!(e.width, 64);
        // 57 bits is still packed.
        let e = BlockedBytes::encode(&[1, 1 + (1 << 56)]).unwrap();
        assert_eq!(e.width, 57);
        assert_eq!(e.reader("x").unwrap().iter().collect::<Vec<_>>(), [1, 1 + (1 << 56)]);
    }

    fn rng(seed: u64) -> impl FnMut() -> u64 {
        let mut s = seed;
        move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        }
    }

    #[test]
    fn round_trips_and_blocks_start_on_word_boundaries() {
        let mut next = rng(42);
        for len in [1usize, 2, 1023, 1024, 1025, 2048, 5000] {
            for bits in [0u32, 1, 3, 8, 13, 31, 40, 57, 60, 64] {
                let mask = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
                let values: Vec<u64> = (0..len).map(|_| 1000 + (next() & mask) / 2).collect();
                let e = BlockedBytes::encode(&values).unwrap();
                assert_eq!(e.data.len() % 8, 0);
                let r = e.reader("x").unwrap();
                assert_eq!(r.iter().collect::<Vec<_>>(), values, "{len} entries of {bits} bits");
            }
        }
    }

    #[test]
    fn searches_agree_with_a_plain_scan() {
        let mut next = rng(7);
        // Ascending runs of varying length, laid end to end as an index level is.
        let mut values = Vec::new();
        let mut runs = Vec::new();
        while values.len() < 9000 {
            let n = 1 + (next() % 3000) as usize;
            let mut v = next() % 50;
            let start = values.len();
            for _ in 0..n {
                v += 1 + next() % 4;
                values.push(v);
            }
            runs.push((start as u64, values.len() as u64));
        }
        let seq = IdSeq::Blocked(BlockedBytes::encode(&values).unwrap().reader("x").unwrap());
        let packed = IdSeq::Packed(
            BitPacked::new(Data::from_vec(super::super::BitPackedWriter::pack(&values, 16)), 16, values.len() as u64, "x").unwrap(),
        );
        for &(lo, hi) in &runs {
            let run = &values[lo as usize..hi as usize];
            let mut probes = vec![0, run[0], run[0] - 1, run[run.len() - 1], run[run.len() - 1] + 1, u64::MAX];
            for _ in 0..40 {
                probes.push(run[(next() % run.len() as u64) as usize] + next() % 2);
            }
            for v in probes {
                let lb = lo + run.partition_point(|&x| x < v) as u64;
                let ub = lo + run.partition_point(|&x| x <= v) as u64;
                for s in [&seq, &packed] {
                    assert_eq!(s.lower_bound(lo, hi, v), lb, "lower_bound({lo}, {hi}, {v})");
                    assert_eq!(s.upper_bound(lo, hi, v), ub, "upper_bound({lo}, {hi}, {v})");
                    assert_eq!(s.binary_search(lo, hi, v), run.binary_search(&v).ok().map(|i| lo + i as u64));
                }
            }
        }
    }

    #[test]
    fn a_reader_takes_any_power_of_two_and_refuses_the_rest() {
        // Blocks of 2 entries, written by hand: [10, 11], [20, 23], [7].
        let dir: Vec<u8> = [(10u64, 1u8), (20, 2), (7, 0)].iter().flat_map(|&(b, w)| [&b.to_be_bytes()[..], &[w][..]].concat()).collect();
        let mut data = vec![0u8; 24];
        data[0] = 0b0100_0000; // 0, 1
        data[8] = 0b0011_0000; // 0, 3
        let r = Blocked::new(Data::from_vec(data.clone()), &Data::from_vec(dir.clone()), 5, 2, None, "x").unwrap();
        assert_eq!(r.iter().collect::<Vec<_>>(), [10, 11, 20, 23, 7]);

        let err = |r: Result<Blocked>| r.unwrap_err().to_string();
        let d = || Data::from_vec(data.clone());
        assert!(err(Blocked::new(d(), &Data::from_vec(dir.clone()), 5, 3, None, "x")).contains("power of two"));
        assert!(err(Blocked::new(d(), &Data::from_vec(dir.clone()), 7, 2, None, "x")).contains("x_blocks"));
        assert!(err(Blocked::new(d(), &Data::from_vec(dir.clone()), 5, 2, Some(1), "x")).contains("more than"));
        assert!(err(Blocked::new(Data::from_vec(vec![0; 8]), &Data::from_vec(dir.clone()), 5, 2, None, "x")).contains("truncated"));
        let mut bad = dir.clone();
        bad[8] = 60;
        assert!(err(Blocked::new(d(), &Data::from_vec(bad), 5, 2, None, "x")).contains("width 60"));
    }
}
