//! Zstandard (RFC 8878), as the compressed fragments of the string
//! dictionaries (SPEC §5.4) and Zarr's sharded typed arrays use it: Multara's
//! encoder (`mzstd`, the frames zstd 1.6 writes) and decoder, pure Rust.
//!
//! The level is a build's choice ([`crate::convert::BuildOptions::zstd_level`],
//! `-zstd-level`): what it changes is how small the frames are and how long
//! they take to make, never what they decode to.

use std::ops::RangeInclusive;

use crate::{Error, Result};

/// The levels offered: zstd's own, from the fastest to the smallest.
pub const LEVELS: RangeInclusive<i32> = 1..=22;

/// The level a build uses unless told otherwise: zstd's default.
pub const DEFAULT_LEVEL: i32 = 3;

/// Checks that `level` is one of [`LEVELS`].
pub fn check_level(level: i32) -> Result<()> {
    if LEVELS.contains(&level) {
        return Ok(());
    }
    Err(Error::invalid(format!("zstd level {level}: the levels are {} to {}", LEVELS.start(), LEVELS.end())))
}

/// Compresses `src` into one frame, which says its size, appended to `out`.
pub fn compress(src: &[u8], level: i32, out: &mut Vec<u8>) -> Result<()> {
    check_level(level)?;
    multara_codecs::zstd::encode(src, level, false, out).map_err(|e| Error::format(e.message().to_owned()))
}

/// Decodes the frame `frame` into `out`, returning the bytes it holds; an
/// error if it is no frame, is damaged, or holds more than `out` has room for.
pub fn decompress_into(frame: &[u8], out: &mut [u8]) -> std::result::Result<usize, String> {
    multara_codecs::zstd::decode(frame, out).map_err(|e| e.message().to_owned())
}

/// Decodes the frame `frame`, of at most `most` bytes, into a buffer that
/// grows as it is decoded, so that a size the frame does not hold costs no memory.
pub fn decompress_capped(frame: &[u8], most: usize) -> std::result::Result<Vec<u8>, String> {
    multara_codecs::zstd::decode_to_vec(frame, most).map_err(|e| e.message().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_decode_to_what_was_compressed_at_every_level() {
        let text: Vec<u8> = (0..20_000u32).flat_map(|i| format!("http://example.org/{} ", i % 977).into_bytes()).collect();
        let mut sizes = Vec::new();
        for level in [1, DEFAULT_LEVEL, 9, 19, 22] {
            let mut frame = Vec::new();
            compress(&text, level, &mut frame).unwrap();
            let mut back = vec![0; text.len()];
            assert_eq!(decompress_into(&frame, &mut back), Ok(text.len()), "level {level}");
            assert_eq!(back, text);
            assert_eq!(decompress_capped(&frame, text.len()).unwrap(), text);
            sizes.push(frame.len());
        }
        assert!(sizes[4] < sizes[0], "the highest level is smaller than the lowest: {sizes:?}");
        for bad in [0, 23, -1] {
            assert!(compress(b"x", bad, &mut Vec::new()).is_err() && check_level(bad).is_err());
        }
        // More than there is room for, and no frame at all.
        let mut frame = Vec::new();
        compress(&text, DEFAULT_LEVEL, &mut frame).unwrap();
        assert!(decompress_into(&frame, &mut vec![0; text.len() - 1]).is_err());
        assert!(decompress_capped(&frame, text.len() - 1).is_err());
        assert!(decompress_into(b"not a frame", &mut [0; 16]).is_err());
    }
}
