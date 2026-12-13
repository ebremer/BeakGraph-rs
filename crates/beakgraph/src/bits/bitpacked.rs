//! Bit-packed unsigned integer sequences (SPEC §5.1).
//!
//! `numEntries` values of `width` bits each, concatenated MSB-first: bit 0 of
//! the stream is the most significant bit of byte 0, and the last byte is
//! zero-padded in its low bits.

use super::legal_width;
use crate::io::Data;
use crate::{Error, Result};

/// A bit-packed sequence, read where it lies.
#[derive(Clone, Debug)]
pub struct BitPacked {
    data: Data,
    width: u32,
    len: u64,
    mask: u64,
}

impl BitPacked {
    /// A sequence of `len` entries of `width` bits over `data`. `what` names
    /// the dataset in errors.
    pub fn new(data: Data, width: u64, len: u64, what: &str) -> Result<Self> {
        if width > 64 || !legal_width(width as u32) {
            return Err(Error::format(format!(
                "'{what}' declares width {width}; a bit-packed sequence is 1 to 57 bits wide, or 64 (SPECIFICATIONS.md §5.1)"
            )));
        }
        let need = (len as u128 * width as u128).div_ceil(8);
        if (data.len() as u128) < need {
            return Err(Error::format(format!(
                "'{what}' declares {len} entries of {width} bits ({need} bytes) but holds {} bytes (truncated?)",
                data.len()
            )));
        }
        let width = width as u32;
        let mask = if width == 64 { u64::MAX } else { (1u64 << width) - 1 };
        Ok(BitPacked { data, width, len, mask })
    }

    /// How many entries.
    #[inline]
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether there are no entries.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Bits per entry.
    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The bytes underneath.
    pub fn data(&self) -> &Data {
        &self.data
    }

    /// Entry `i`. Panics in debug builds when `i` is out of range; in release
    /// builds an out-of-range entry reads as whatever bits lie there, zeros
    /// past the dataset.
    #[inline]
    pub fn get(&self, i: u64) -> u64 {
        debug_assert!(i < self.len, "entry {i} of {}", self.len);
        let bit = i * self.width as u64;
        let word = self.data.u64_be(bit >> 3);
        (word >> (64 - (bit & 7) as u32 - self.width)) & self.mask
    }

    /// Entry `i` as a signed value: the raw two's-complement pattern widths 32
    /// and 64 may carry (SPEC §5.1, "signedness exception"). At any other
    /// width the value is non-negative.
    #[inline]
    pub fn get_signed(&self, i: u64) -> i64 {
        let v = self.get(i);
        match self.width {
            32 => v as u32 as i32 as i64,
            _ => v as i64,
        }
    }

    /// All entries, in order.
    pub fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        (0..self.len).map(move |i| self.get(i))
    }
}

/// Builds a bit-packed sequence in memory.
#[derive(Clone, Debug)]
pub struct BitPackedWriter {
    width: u32,
    buf: Vec<u8>,
    /// Bits not yet written out, in the low `pending` bits.
    acc: u128,
    pending: u32,
    len: u64,
}

impl BitPackedWriter {
    /// A writer of `width`-bit entries. Panics on an illegal width.
    pub fn new(width: u32) -> Self {
        assert!(legal_width(width), "width {width} is not 1..=57 or 64");
        BitPackedWriter { width, buf: Vec::new(), acc: 0, pending: 0, len: 0 }
    }

    /// As [`BitPackedWriter::new`], with room for `entries`.
    pub fn with_capacity(width: u32, entries: u64) -> Self {
        let mut w = Self::new(width);
        w.buf.reserve((entries as usize * width as usize).div_ceil(8));
        w
    }

    /// Appends `v`, which must fit in `width` bits.
    #[inline]
    pub fn push(&mut self, v: u64) {
        debug_assert!(self.width == 64 || v >> self.width == 0, "{v} does not fit in {} bits", self.width);
        self.acc = (self.acc << self.width) | v as u128;
        self.pending += self.width;
        while self.pending >= 8 {
            self.pending -= 8;
            self.buf.push((self.acc >> self.pending) as u8);
        }
        self.acc &= (1u128 << self.pending) - 1;
        self.len += 1;
    }

    /// Appends a signed value as its two's-complement pattern; only widths 32
    /// and 64 can hold a negative one.
    #[inline]
    pub fn push_signed(&mut self, v: i64) {
        match self.width {
            64 => self.push(v as u64),
            32 => self.push(v as i32 as u32 as u64),
            _ => {
                debug_assert!(v >= 0, "a negative value needs width 32 or 64");
                self.push(v as u64)
            }
        }
    }

    /// Entries appended so far.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether nothing was appended.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Bits per entry.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The whole bytes made so far, taken: what a writer that streams its
    /// output writes out as it goes; [`BitPackedWriter::finish`] gives the rest.
    pub fn take_bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }

    /// Whole bytes made and not yet taken.
    pub fn pending_bytes(&self) -> usize {
        self.buf.len()
    }

    /// The finished bytes, the last zero-padded in its low bits.
    pub fn finish(mut self) -> Vec<u8> {
        if self.pending > 0 {
            self.buf.push((self.acc << (8 - self.pending)) as u8);
        }
        self.buf
    }

    /// Packs `values` at `width` bits.
    pub fn pack(values: &[u64], width: u32) -> Vec<u8> {
        let mut w = Self::with_capacity(width, values.len() as u64);
        for &v in values {
            w.push(v);
        }
        w.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: Vec<u8>, width: u32, len: u64) -> BitPacked {
        BitPacked::new(Data::from_vec(bytes), width as u64, len, "test").unwrap()
    }

    #[test]
    fn appendix_a_longs() {
        // literals/longs: 9000000000 in 35 bits, MSB-first, padded.
        let bytes = BitPackedWriter::pack(&[9_000_000_000], 35);
        assert_eq!(bytes, [0x43, 0x0e, 0x23, 0x40, 0x00]);
        assert_eq!(read(bytes, 35, 1).get(0), 9_000_000_000);
    }

    #[test]
    fn appendix_a_integers_are_twos_complement_at_width_32() {
        let mut w = BitPackedWriter::new(32);
        w.push_signed(-7);
        w.push_signed(42);
        let bytes = w.finish();
        assert_eq!(bytes, [0xff, 0xff, 0xff, 0xf9, 0x00, 0x00, 0x00, 0x2a]);
        let r = read(bytes, 32, 2);
        assert_eq!(r.get_signed(0), -7);
        assert_eq!(r.get_signed(1), 42);
    }

    #[test]
    fn appendix_a_datatypes_column() {
        // literals/datatypes, width 5: 2 2 2 2 2 2 2 6 9 8 2 6 7 2 2 2 2 2
        let v = [2, 2, 2, 2, 2, 2, 2, 6, 9, 8, 2, 6, 7, 2, 2, 2, 2, 2];
        let bytes = BitPackedWriter::pack(&v, 5);
        // From the reference file: 10 84 21 08 46 4a 04 63 88 42 10 80
        assert_eq!(bytes, [0x10, 0x84, 0x21, 0x08, 0x46, 0x4a, 0x04, 0x63, 0x88, 0x42, 0x10, 0x80]);
        let r = read(bytes, 5, 18);
        assert_eq!(r.iter().collect::<Vec<_>>(), v);
    }

    #[test]
    fn every_legal_width_round_trips() {
        let mut seed = 0x9E3779B97F4A7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for width in (1..=57).chain([64]) {
            for len in [0usize, 1, 2, 7, 8, 9, 63, 64, 65, 200] {
                let mask = if width == 64 { u64::MAX } else { (1 << width) - 1 };
                let values: Vec<u64> = (0..len).map(|_| next() & mask).collect();
                let bytes = BitPackedWriter::pack(&values, width);
                assert_eq!(bytes.len(), (len * width as usize).div_ceil(8));
                let r = read(bytes, width, len as u64);
                assert_eq!(r.iter().collect::<Vec<_>>(), values, "width {width}, {len} entries");
            }
        }
    }

    #[test]
    fn signed_extremes() {
        let mut w = BitPackedWriter::new(64);
        for v in [i64::MIN, -1, 0, 1, i64::MAX] {
            w.push_signed(v);
        }
        let r = read(w.finish(), 64, 5);
        assert_eq!((0..5).map(|i| r.get_signed(i)).collect::<Vec<_>>(), [i64::MIN, -1, 0, 1, i64::MAX]);

        let mut w = BitPackedWriter::new(32);
        for v in [i32::MIN as i64, -1, 0, i32::MAX as i64] {
            w.push_signed(v);
        }
        let r = read(w.finish(), 32, 4);
        assert_eq!((0..4).map(|i| r.get_signed(i)).collect::<Vec<_>>(), [i32::MIN as i64, -1, 0, i32::MAX as i64]);
    }

    #[test]
    fn illegal_widths_and_short_data_are_refused() {
        for w in [0u64, 58, 59, 63, 65, 1000] {
            assert!(BitPacked::new(Data::from_vec(vec![0; 64]), w, 1, "x").is_err(), "width {w}");
        }
        let e = BitPacked::new(Data::from_vec(vec![0; 3]), 5, 5, "/.BG/GSPO/Bo").unwrap_err();
        assert!(e.to_string().contains("/.BG/GSPO/Bo"), "{e}");
        assert!(BitPacked::new(Data::from_vec(vec![0; 4]), 5, 5, "x").is_ok());
    }
}
