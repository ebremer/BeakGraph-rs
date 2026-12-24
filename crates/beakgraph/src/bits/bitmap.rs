//! Bitmaps and their rank/select directory (SPEC §5.1, §8.4).
//!
//! A bitmap is a 1-bit bit-packed sequence. The indexes are built around
//! `select1`: the position of the r-th set bit, which is where the r-th run of
//! a level starts. Two bit-packed datasets beside each bitmap make it cheap:
//! `SB`, the set bits before each superblock of 512 bits, and `BB`, the set
//! bits of a superblock before each of its blocks of 64.

use std::sync::OnceLock;

use super::{BitPacked, BitPackedWriter, byte_rounded, min_bits, partition_point};
use crate::io::Data;
use crate::{Error, Result};

/// Bits a superblock covers.
pub const SUPERBLOCK_BITS: u64 = 512;
/// Bits a block covers.
pub const BLOCK_BITS: u64 = 64;
/// Blocks in a superblock.
const BLOCKS_PER_SUPERBLOCK: u64 = SUPERBLOCK_BITS / BLOCK_BITS;

/// A bitmap, read where it lies.
#[derive(Debug)]
pub struct Bitmap {
    bits: Data,
    len: u64,
    /// The stored directory, when the store's version makes it trustworthy.
    stored: Option<(BitPacked, BitPacked)>,
    /// The set bits before each superblock, counted here on first use when
    /// there is no stored directory to trust (format v1-v2, or none written).
    built: OnceLock<Vec<u64>>,
    /// Every [`SAMPLE`]-th entry of the stored `SB`, read on first use: the
    /// search of `select1` narrowed to that many entries before it reads the
    /// store - a large level's `SB` is tens of megabytes, and a binary search
    /// over it twenty reads far apart.
    sampled: OnceLock<Vec<u64>>,
}

/// The stride of [`Bitmap::sampled`].
const SAMPLE: u64 = 1024;

impl Bitmap {
    /// A bitmap over `bits` (which must be 1 bit wide), with its `SB` and
    /// `BB` datasets when they are to be trusted. `what` names the bitmap in errors.
    pub fn new(bits: BitPacked, directory: Option<(BitPacked, BitPacked)>, what: &str) -> Result<Self> {
        if bits.width() != 1 {
            return Err(Error::format(format!("'{what}' is {} bits wide; a bitmap is 1 bit wide (SPECIFICATIONS.md §5.1)", bits.width())));
        }
        let len = bits.len();
        if let Some((sb, bb)) = &directory {
            let (need_sb, need_bb) = (1 + len / SUPERBLOCK_BITS, 1 + len / BLOCK_BITS);
            if sb.len() < need_sb || bb.len() < need_bb {
                return Err(Error::format(format!(
                    "the rank/select directory of '{what}' holds {} superblock and {} block entries where {len} bits need {need_sb} and {need_bb} (SPECIFICATIONS.md §8.4)",
                    sb.len(),
                    bb.len()
                )));
            }
        }
        Ok(Bitmap { bits: bits.data().clone(), len, stored: directory, built: OnceLock::new(), sampled: OnceLock::new() })
    }

    /// How many bits.
    #[inline]
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether there are no bits.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Bit `i`.
    #[inline]
    pub fn get(&self, i: u64) -> bool {
        debug_assert!(i < self.len);
        self.bits.u8(i >> 3) & (0x80 >> (i & 7)) != 0
    }

    /// The 64 bits from bit `64 * w`, the first of them the word's most
    /// significant; bits past the bitmap's end read as zeros.
    #[inline]
    fn word(&self, w: u64) -> u64 {
        let word = self.bits.u64_be(w * 8);
        let start = w * BLOCK_BITS;
        if start + BLOCK_BITS <= self.len {
            word
        } else if start >= self.len {
            0
        } else {
            // The last byte's padding is zero in a conformant store; do not rely on it.
            word & !(u64::MAX >> (self.len - start))
        }
    }

    /// The smallest position at or after `from` whose bit is set, or `len()`
    /// when there is none. The end of the run that starts at `p` is
    /// `next_one(p + 1)`.
    ///
    /// A few words are scanned, which finds the end of a short run at once;
    /// past them the rank directory answers (`rank1`, then `select1`), so a
    /// run of a million rows - a large graph's subjects - costs no more than a
    /// short one (the reference's `RangeSelect.blockEnd`).
    pub fn next_one(&self, from: u64) -> u64 {
        /// Words scanned before the directory is asked.
        const SCAN_WORDS: u64 = 16;
        if from >= self.len {
            return self.len;
        }
        let first = from / BLOCK_BITS;
        let mut w = first;
        let mut word = self.word(w) & (u64::MAX >> (from % BLOCK_BITS));
        loop {
            if word != 0 {
                return (w * BLOCK_BITS + word.leading_zeros() as u64).min(self.len);
            }
            w += 1;
            if w * BLOCK_BITS >= self.len {
                return self.len;
            }
            if w - first == SCAN_WORDS {
                // No bit set in from..w * 64: the next is the one after those before.
                return self.select1(self.rank1(w * BLOCK_BITS) + 1).unwrap_or(self.len);
            }
            word = self.word(w);
        }
    }

    /// The position of the `rank`-th set bit, `rank` counted from 1; `None`
    /// when the bitmap has fewer.
    pub fn select1(&self, rank: u64) -> Option<u64> {
        if rank == 0 {
            return None;
        }
        let (mut w, mut left) = match &self.stored {
            Some((sb, bb)) => {
                // The greatest superblock j with SB[j] < rank (SB[0] = 0, so there is one,
                // in a directory that is not damaged; in one that is, no answer): first among
                // the samples, then among the SAMPLE entries after the last sample below rank.
                let supers = 1 + self.len / SUPERBLOCK_BITS;
                let read = || (0..supers).step_by(SAMPLE as usize).map(|j| sb.get(j)).collect();
                let samples = self.sampled.get_or_init(|| crate::memory::uncounted(read));
                let i = samples.partition_point(|&ones| ones < rank) as u64;
                let lo = i.checked_sub(1)? * SAMPLE;
                let j = partition_point(lo, (i * SAMPLE).min(supers), |j| sb.get(j) < rank).checked_sub(1)?;
                let before = sb.get(j);
                // Within it, the greatest block k with SB[j] + BB[k] < rank (BB of a superblock's first block is 0).
                let first = j.checked_mul(BLOCKS_PER_SUPERBLOCK)?;
                let end = first.saturating_add(BLOCKS_PER_SUPERBLOCK).min(1 + self.len / BLOCK_BITS);
                let k = partition_point(first, end, |k| before.saturating_add(bb.get(k)) < rank).checked_sub(1)?;
                (k, rank.checked_sub(before)?.checked_sub(bb.get(k))?)
            }
            None => {
                let sb = self.built();
                let j = sb.partition_point(|&ones| ones < rank) - 1;
                (j as u64 * BLOCKS_PER_SUPERBLOCK, rank - sb[j])
            }
        };
        while w * BLOCK_BITS < self.len {
            let word = self.word(w);
            let ones = word.count_ones() as u64;
            if left <= ones {
                return Some(w * BLOCK_BITS + select_in_word(word, left as u32) as u64);
            }
            left -= ones;
            w += 1;
        }
        None
    }

    /// How many bits are set in `0..pos`.
    pub fn rank1(&self, pos: u64) -> u64 {
        let pos = pos.min(self.len);
        let w = pos / BLOCK_BITS;
        let (mut ones, from) = match &self.stored {
            Some((sb, bb)) => (sb.get(pos / SUPERBLOCK_BITS).saturating_add(bb.get(w)), w),
            None => {
                let j = pos / SUPERBLOCK_BITS;
                (self.built()[j as usize], j * BLOCKS_PER_SUPERBLOCK)
            }
        };
        for full in from..w {
            ones = ones.saturating_add(self.word(full).count_ones() as u64);
        }
        let rest = pos % BLOCK_BITS;
        if rest > 0 {
            ones = ones.saturating_add((self.word(w) >> (BLOCK_BITS - rest)).count_ones() as u64);
        }
        ones
    }

    /// How many bits are set.
    pub fn count_ones(&self) -> u64 {
        self.rank1(self.len)
    }

    fn built(&self) -> &[u64] {
        let count = || {
            let mut sb = Vec::with_capacity((1 + self.len / SUPERBLOCK_BITS) as usize);
            let mut ones = 0u64;
            sb.push(0);
            for w in 0..self.len.div_ceil(BLOCK_BITS) {
                ones += self.word(w).count_ones() as u64;
                if (w + 1) % BLOCKS_PER_SUPERBLOCK == 0 {
                    sb.push(ones);
                }
            }
            sb
        };
        self.built.get_or_init(|| crate::memory::uncounted(count))
    }
}

/// The index, counted from the most significant bit, of the `n`-th set bit of
/// `word` (`n` from 1; `word` has at least `n` set bits).
#[inline]
fn select_in_word(mut word: u64, n: u32) -> u32 {
    for _ in 1..n {
        word &= !(1u64 << (63 - word.leading_zeros()));
    }
    word.leading_zeros()
}

/// Builds the `SB` and `BB` datasets of a bitmap as its bits are appended (SPEC §8.4).
#[derive(Clone, Debug)]
pub struct RankDirectoryWriter {
    sb: Vec<u64>,
    bb: Vec<u64>,
    bits: u64,
    ones: u64,
    /// Set bits of the current superblock so far.
    within: u64,
}

impl Default for RankDirectoryWriter {
    fn default() -> Self {
        Self::new()
    }
}

/// A finished rank/select directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankDirectoryBytes {
    /// Dataset `SB<c>`, bit-packed at `sb_width`.
    pub sb: Vec<u8>,
    /// Its `width` attribute.
    pub sb_width: u32,
    /// Its `numEntries` attribute.
    pub sb_entries: u64,
    /// Dataset `BB<c>`, bit-packed at `bb_width`.
    pub bb: Vec<u8>,
    /// Its `width` attribute: 16.
    pub bb_width: u32,
    /// Its `numEntries` attribute.
    pub bb_entries: u64,
}

impl RankDirectoryWriter {
    /// A directory seeded with its two zero entries.
    pub fn new() -> Self {
        RankDirectoryWriter { sb: vec![0], bb: vec![0], bits: 0, ones: 0, within: 0 }
    }

    /// Appends one bit of the bitmap.
    #[inline]
    pub fn push(&mut self, bit: bool) {
        self.ones += bit as u64;
        self.within += bit as u64;
        self.bits += 1;
        if self.bits.is_multiple_of(BLOCK_BITS) {
            if self.bits.is_multiple_of(SUPERBLOCK_BITS) {
                self.sb.push(self.ones);
                self.within = 0;
            }
            self.bb.push(self.within);
        }
    }

    /// Set bits appended so far.
    pub fn ones(&self) -> u64 {
        self.ones
    }

    /// The finished datasets. `max_cumulative_ones` sizes the `SB` entries: any
    /// bound at or above the bitmap's set bits is readable, and the reference
    /// writers pass one that depends only on the store's counts, so that every
    /// engine writes the same width.
    pub fn finish(self, max_cumulative_ones: u64) -> RankDirectoryBytes {
        debug_assert!(max_cumulative_ones >= self.ones);
        let sb_width = byte_rounded(min_bits(max_cumulative_ones.max(self.ones)));
        let bb_width = byte_rounded(min_bits(SUPERBLOCK_BITS));
        RankDirectoryBytes {
            sb_entries: self.sb.len() as u64,
            bb_entries: self.bb.len() as u64,
            sb: BitPackedWriter::pack(&self.sb, sb_width),
            bb: BitPackedWriter::pack(&self.bb, bb_width),
            sb_width,
            bb_width,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bitmap(bits: &[bool], with_directory: bool) -> Bitmap {
        let mut w = BitPackedWriter::new(1);
        let mut dir = RankDirectoryWriter::new();
        for &b in bits {
            w.push(b as u64);
            dir.push(b);
        }
        let packed = BitPacked::new(Data::from_vec(w.finish()), 1, bits.len() as u64, "B").unwrap();
        let directory = with_directory.then(|| {
            let d = dir.finish(bits.len() as u64 + 128);
            (
                BitPacked::new(Data::from_vec(d.sb), d.sb_width as u64, d.sb_entries, "SB").unwrap(),
                BitPacked::new(Data::from_vec(d.bb), d.bb_width as u64, d.bb_entries, "BB").unwrap(),
            )
        });
        Bitmap::new(packed, directory, "B").unwrap()
    }

    #[test]
    fn long_runs_are_ended_by_the_directory() {
        // Gaps far longer than the words next_one scans, ending on every bit of a word.
        let mut bits = vec![false; 40_000];
        for p in [0usize, 1, 5_000, 5_063, 5_064, 20_000, 20_001, 39_999] {
            bits[p] = true;
        }
        check(&bits);
        for with_directory in [true, false] {
            let bm = bitmap(&bits, with_directory);
            for from in [2u64, 1_000, 4_999, 5_001, 5_065, 6_000, 19_999, 20_002, 39_000] {
                let next = (from as usize..bits.len()).find(|&p| bits[p]).map_or(bits.len() as u64, |p| p as u64);
                assert_eq!(bm.next_one(from), next, "next_one({from}) with directory: {with_directory}");
            }
        }
        let empty_tail = [vec![true], vec![false; 3_000]].concat();
        check(&empty_tail);
    }

    #[test]
    fn select_crosses_the_samples_of_the_directory() {
        // Over 3 samples of superblocks; long empty stretches, so whole samples
        // share one count, a bit on each side of every sample's boundary, and dense spans.
        let span = (SAMPLE * SUPERBLOCK_BITS) as usize;
        let mut bits = vec![false; 3 * span + 777];
        for k in 1..=3 {
            for p in [k * span - 1, k * span, k * span + 1, k * span + 511, k * span + 512] {
                if p < bits.len() {
                    bits[p] = true;
                }
            }
        }
        for p in (span / 2..span / 2 + 5_000).chain(2 * span + 100..2 * span + 140) {
            bits[p] = true;
        }
        bits[0] = true;
        let last = bits.len() - 1;
        bits[last] = true;
        let positions: Vec<u64> = bits.iter().enumerate().filter(|(_, b)| **b).map(|(i, _)| i as u64).collect();
        for with_directory in [true, false] {
            let bm = bitmap(&bits, with_directory);
            for (r, &p) in positions.iter().enumerate() {
                assert_eq!(bm.select1(r as u64 + 1), Some(p), "select1({}) with directory: {with_directory}", r + 1);
            }
            assert_eq!(bm.select1(positions.len() as u64 + 1), None);
            for from in [1u64, span as u64 - 2, span as u64 + 2, 2 * span as u64 + 141, 3 * span as u64 + 513] {
                let next = positions.iter().copied().find(|&p| p >= from).unwrap_or(bits.len() as u64);
                assert_eq!(bm.next_one(from), next, "next_one({from}) with directory: {with_directory}");
            }
        }
    }

    fn check(bits: &[bool]) {
        let positions: Vec<u64> = bits.iter().enumerate().filter(|(_, b)| **b).map(|(i, _)| i as u64).collect();
        for with_directory in [true, false] {
            let bm = bitmap(bits, with_directory);
            assert_eq!(bm.len(), bits.len() as u64);
            assert_eq!(bm.count_ones(), positions.len() as u64);
            assert_eq!(bm.select1(0), None);
            for (r, &p) in positions.iter().enumerate() {
                assert_eq!(bm.select1(r as u64 + 1), Some(p), "select1({}) with directory: {with_directory}", r + 1);
            }
            assert_eq!(bm.select1(positions.len() as u64 + 1), None);
            let step = (bits.len() / 300).max(1);
            for i in (0..=bits.len()).step_by(step) {
                let next = positions.iter().copied().find(|&p| p >= i as u64).unwrap_or(bits.len() as u64);
                assert_eq!(bm.next_one(i as u64), next, "next_one({i})");
                let rank = positions.iter().filter(|&&p| p < i as u64).count() as u64;
                assert_eq!(bm.rank1(i as u64), rank, "rank1({i})");
            }
            for (i, &b) in bits.iter().enumerate().step_by(step) {
                assert_eq!(bm.get(i as u64), b);
            }
        }
    }

    #[test]
    fn appendix_a_bs() {
        // SPEC A.4: Bs = 1 0 0 1 1 1 1 1 1 1 1 1; graph g's subject run starts at select1(g).
        let bits: Vec<bool> = [1, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1].iter().map(|&b| b == 1).collect();
        check(&bits);
        let bm = bitmap(&bits, true);
        assert_eq!(bm.select1(1), Some(0));
        assert_eq!(bm.next_one(1), 3);
        assert_eq!(bm.select1(3), Some(4));
        assert_eq!(bm.select1(10), Some(11));
        assert_eq!(bm.next_one(12), 12);
    }

    #[test]
    fn lengths_around_the_block_and_superblock_boundaries() {
        let mut seed = 99u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for len in [0usize, 1, 63, 64, 65, 511, 512, 513, 1024, 1500, 4096, 5000] {
            for density in [0u64, 1, 2, 16, 100] {
                let bits: Vec<bool> = (0..len).map(|_| density != 0 && next() % 100 < density).collect();
                check(&bits);
            }
            check(&vec![true; len]);
        }
    }

    #[test]
    fn the_directory_is_seeded_and_grows_at_each_crossing() {
        // An empty store's level: one entry of value 0 in each dataset (SPEC §7.9).
        let d = RankDirectoryWriter::new().finish(128);
        assert_eq!((d.sb_entries, d.bb_entries), (1, 1));
        assert_eq!((d.sb_width, d.bb_width), (8, 16));
        assert_eq!(d.sb, [0]);
        assert_eq!(d.bb, [0, 0]);

        let mut w = RankDirectoryWriter::new();
        for i in 0..1024 {
            w.push(i % 2 == 0);
        }
        // 1 + 1024/512 superblock entries, 1 + 1024/64 block entries.
        let d = w.finish(1024 + 128);
        assert_eq!((d.sb_entries, d.bb_entries), (3, 17));
        assert_eq!(d.sb_width, 16);
        let sb = BitPacked::new(Data::from_vec(d.sb), 16, 3, "SB").unwrap();
        assert_eq!(sb.iter().collect::<Vec<_>>(), [0, 256, 512]);
        let bb = BitPacked::new(Data::from_vec(d.bb), 16, 17, "BB").unwrap();
        // Within a superblock: 0, 32, ..., 224; a superblock boundary writes 0.
        assert_eq!(bb.iter().collect::<Vec<_>>(), [0, 32, 64, 96, 128, 160, 192, 224, 0, 32, 64, 96, 128, 160, 192, 224, 0]);
    }

    #[test]
    fn a_short_directory_is_refused() {
        let bits = BitPacked::new(Data::from_vec(vec![0xFF; 128]), 1, 1024, "B").unwrap();
        let one = |n| BitPacked::new(Data::from_vec(vec![0; 64]), 8, n, "d").unwrap();
        assert!(Bitmap::new(bits.clone(), Some((one(3), one(16))), "B").is_err());
        assert!(Bitmap::new(bits.clone(), Some((one(2), one(17))), "B").is_err());
        assert!(Bitmap::new(bits, Some((one(3), one(17))), "B").is_ok());
        let wide = BitPacked::new(Data::from_vec(vec![0; 8]), 8, 8, "S").unwrap();
        assert!(Bitmap::new(wide, None, "S").is_err());
    }
}
