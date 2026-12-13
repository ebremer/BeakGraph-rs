//! The primitive encodings everything in a store is built from (SPEC §5).
//!
//! They read their bytes ([`crate::io::Data`]) without a `Result`: over a
//! remote store, a block that cannot be read unwinds with
//! [`crate::remote::ReadFailure`], which [`crate::remote::caught`] turns
//! into the `Err` it is.

pub mod bitmap;
pub mod bitpacked;
pub mod blocked;
pub mod fcd;
pub mod vbyte;
pub mod zstd;

pub use bitmap::{Bitmap, RankDirectoryWriter};
pub use bitpacked::{BitPacked, BitPackedWriter};
pub use blocked::{Blocked, BlockedBytes, BlockedDone, BlockedEncoder, IdSeq};
pub use fcd::{Fcd, FcdBytes, FcdJoin, FcdWriter};

/// The number of bits needed to represent `x`: 1 for 0, else `64 - leading zeros` (SPEC §2).
#[inline]
pub fn min_bits(x: u64) -> u32 {
    if x == 0 { 1 } else { 64 - x.leading_zeros() }
}

/// `w` rounded up to a whole number of bytes, with a floor of 8 (SPEC §2).
#[inline]
pub fn byte_rounded(w: u32) -> u32 {
    w.div_ceil(8).max(1) * 8
}

/// Whether a bit-packed sequence may have this width: 1 to 57, or 64 (SPEC §5.1).
#[inline]
pub fn legal_width(w: u32) -> bool {
    (1..=57).contains(&w) || w == 64
}

/// The width a writer gives a column of non-negative values up to `max`:
/// `1 + MinBits(max)`, and 64 where that falls in the illegal 58..63 (SPEC §7.2).
#[inline]
pub fn column_width(max: u64) -> u32 {
    let w = 1 + min_bits(max);
    if w > 57 { 64 } else { w }
}

/// The first index in `lo..hi` for which `pred` is false, `pred` being true
/// on a prefix of the range and false on the rest.
#[inline]
pub fn partition_point(mut lo: u64, mut hi: u64, mut pred: impl FnMut(u64) -> bool) -> u64 {
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if pred(mid) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_bits_as_the_spec_lists_it() {
        assert_eq!(min_bits(0), 1);
        assert_eq!(min_bits(1), 1);
        assert_eq!(min_bits(2), 2);
        assert_eq!(min_bits(255), 8);
        assert_eq!(min_bits(256), 9);
        assert_eq!(min_bits(u64::MAX), 64);
    }

    #[test]
    fn byte_rounding_has_a_floor_of_eight() {
        assert_eq!(byte_rounded(0), 8);
        assert_eq!(byte_rounded(1), 8);
        assert_eq!(byte_rounded(8), 8);
        assert_eq!(byte_rounded(9), 16);
        assert_eq!(byte_rounded(57), 64);
    }

    #[test]
    fn partition_point_finds_the_boundary() {
        for n in 0..20u64 {
            for k in 0..=n {
                assert_eq!(partition_point(0, n, |i| i < k), k);
            }
        }
    }
}
