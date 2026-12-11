//! Variable-length unsigned integers, in HDT's convention (SPEC §5.2).
//!
//! Seven bits a byte, least significant group first. The high bit is *clear*
//! on every byte but the last and *set* on the last - the opposite of LEB128.

use crate::{Error, Result};

/// Appends `v` to `out`.
pub fn encode(mut v: u64, out: &mut Vec<u8>) {
    while v > 0x7F {
        out.push((v & 0x7F) as u8);
        v >>= 7;
    }
    out.push(v as u8 | 0x80);
}

/// Reads one value from `buf` at `*pos`, and moves `*pos` past it.
pub fn decode(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let mut v = 0u64;
    let mut shift = 0u32;
    loop {
        let Some(&b) = buf.get(*pos) else {
            return Err(Error::format("a VByte value runs past the end of its buffer"));
        };
        *pos += 1;
        if shift > 63 || (shift == 63 && (b & 0x7F) > 1) {
            return Err(Error::format("a VByte value does not fit in 64 bits"));
        }
        v |= ((b & 0x7F) as u64) << shift;
        if b & 0x80 != 0 {
            return Ok(v);
        }
        shift += 7;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        encode(v, &mut out);
        out
    }

    #[test]
    fn the_spec_examples() {
        assert_eq!(enc(0), [0x80]);
        assert_eq!(enc(300), [0x2C, 0x82]);
        assert_eq!(enc(14), [0x8E]);
        assert_eq!(enc(127), [0xFF]);
        assert_eq!(enc(128), [0x00, 0x81]);
    }

    #[test]
    fn round_trip() {
        let values = [0, 1, 127, 128, 300, 16383, 16384, u32::MAX as u64, u64::MAX / 3, u64::MAX];
        let mut buf = Vec::new();
        for &v in &values {
            encode(v, &mut buf);
        }
        let mut pos = 0;
        for &v in &values {
            assert_eq!(decode(&buf, &mut pos).unwrap(), v);
        }
        assert_eq!(pos, buf.len());
    }

    #[test]
    fn truncated_and_oversized_values_are_errors() {
        assert!(decode(&[0x01, 0x02], &mut 0).is_err());
        assert!(decode(&[], &mut 0).is_err());
        // Eleven groups: more than 64 bits.
        let long = [0u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x81];
        assert!(decode(&long, &mut 0).is_err());
    }
}
