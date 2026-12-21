//! Front-coded string dictionaries (SPEC §5.5) and the compressed fragments
//! inside them (SPEC §5.4).
//!
//! Strings in blocks of `blockSize` (16): the first of a block whole, each
//! other as the length of the prefix it shares with the one before it - in
//! UTF-16 code units, a Java-ism the format keeps - and the rest. A fragment
//! of 64 UTF-8 bytes or more is stored as a zstd frame behind its length, at
//! the level the build asks for ([`super::zstd`]).

use std::sync::Arc;

use super::{BitPacked, BitPackedWriter, vbyte};
use crate::io::Data;
use crate::{Error, Result};

/// Entries per block, in every store ever written.
pub const BLOCK_SIZE: u32 = 16;
/// A fragment of at least this many UTF-8 bytes is compressed.
pub const COMPRESSION_THRESHOLD: u32 = 64;
/// The largest decoded size taken for one compressed fragment (one RDF term);
/// a header that claims more is corruption, refused before any allocation.
pub const MAX_FRAGMENT_BYTES: u32 = 256 << 20;
/// A fragment that declares up to this many bytes is decoded into room made
/// for them at once; a larger one into a buffer that grows as its frame is
/// decoded, so that a size the frame does not hold costs no memory.
const DECODED_AT_ONCE: u32 = 1 << 20;

/// Decoded blocks an [`Fcd`] keeps.
/// Blocks a dictionary keeps decoded, in weight (a string weighs 1, and 1
/// more for each 256 bytes): the reference's 4,096 blocks of 16 short strings.
const CACHED_WEIGHT: u64 = 4096 * 16;

/// The strings of one block, decoded.
type Block = Arc<[Arc<str>]>;

/// A front-coded dictionary, read where it lies.
pub struct Fcd {
    name: String,
    buffer: Data,
    /// One 8-byte big-endian offset into `buffer` a block.
    offsets: Data,
    compressed: Option<BitPacked>,
    block_size: u64,
    len: u64,
    /// Blocks decoded, kept for the next calls.
    cache: crate::cache::Cache<u64, Block>,
}

impl Fcd {
    /// A dictionary of `len` strings in blocks of `block_size`. `compressed`
    /// is the per-entry bit sequence, absent when no entry could be
    /// compressed. `name` is the group's path, for errors.
    pub fn new(name: &str, buffer: Data, offsets: Data, compressed: Option<BitPacked>, block_size: u64, len: u64) -> Result<Self> {
        if block_size < 2 {
            return Err(Error::format(format!("'{name}' declares blockSize {block_size}; it must be at least 2 (SPECIFICATIONS.md §5.5)")));
        }
        let blocks = len.div_ceil(block_size);
        if offsets.len() / 8 < blocks {
            return Err(Error::format(format!(
                "'{name}/offsets' holds {} entries where {len} strings in blocks of {block_size} need {blocks} (truncated?)",
                offsets.len() / 8
            )));
        }
        if let Some(c) = &compressed
            && c.len() < len
        {
            return Err(Error::format(format!("'{name}/compressed' holds {} bits for {len} strings", c.len())));
        }
        Ok(Fcd { name: name.to_owned(), buffer, offsets, compressed, block_size, len, cache: crate::cache::Cache::new(CACHED_WEIGHT) })
    }

    /// How many strings.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether there are no strings.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// String `n` (0-based).
    pub fn get(&self, n: u64) -> Result<Arc<str>> {
        if n >= self.len {
            return Err(Error::format(format!("string {n} of '{}', which holds {}", self.name, self.len)));
        }
        let block = self.block(n / self.block_size)?;
        Ok(block[(n % self.block_size) as usize].clone())
    }

    /// The strings of block `b`, decoded once and kept for the next calls.
    pub fn block(&self, b: u64) -> Result<Arc<[Arc<str>]>> {
        self.cache.get_or_try(
            &b,
            |block: &Block| block.iter().map(|s| crate::cache::weight_of_text(s.len())).sum(),
            || Ok(self.decode_block(b)?.into()),
        )
    }

    fn decode_block(&self, b: u64) -> Result<Vec<Arc<str>>> {
        let first = b * self.block_size;
        let count = self.block_size.min(self.len - first) as usize;
        let start = self.offsets.u64_be(b * 8);
        if start > self.buffer.len() {
            return Err(self.corrupt(format!("block {b} starts at byte {start}, past the buffer's {}", self.buffer.len())));
        }
        // A block is read from its start to wherever its last entry ends; the
        // next block's offset bounds it when there is one.
        let end = if (b + 1) * 8 + 8 <= self.offsets.len() && first + self.block_size < self.len {
            self.offsets.u64_be((b + 1) * 8).clamp(start, self.buffer.len())
        } else {
            self.buffer.len()
        };
        let bytes = self.buffer.bytes(start..end)?;
        let buf: &[u8] = &bytes;
        let mut pos = 0usize;
        let mut out: Vec<Arc<str>> = Vec::with_capacity(count);
        let mut prev: Vec<u8> = Vec::new();
        for j in 0..count {
            let prefix_units = if j == 0 { 0 } else { vbyte::decode(buf, &mut pos)? as usize };
            let frag_len = vbyte::decode(buf, &mut pos)? as usize;
            let Some(payload) = pos.checked_add(frag_len).and_then(|e| buf.get(pos..e)) else {
                return Err(self.corrupt(format!("entry {} runs past the end of its block", first + j as u64)));
            };
            pos += frag_len;
            let keep = utf16_prefix_len(&prev, prefix_units).ok_or_else(|| {
                self.corrupt(format!(
                    "entry {} shares {prefix_units} UTF-16 units with an entry that has fewer, or cuts a character",
                    first + j as u64
                ))
            })?;
            prev.truncate(keep);
            let is_compressed = self.compressed.as_ref().is_some_and(|c| c.get(first + j as u64) == 1);
            if is_compressed {
                decompress_fragment(payload, &mut prev).map_err(|e| self.corrupt(format!("entry {}: {e}", first + j as u64)))?;
            } else {
                prev.extend_from_slice(payload);
            }
            let s = std::str::from_utf8(&prev).map_err(|_| self.corrupt(format!("entry {} is not UTF-8", first + j as u64)))?;
            out.push(s.into());
        }
        Ok(out)
    }

    fn corrupt(&self, what: String) -> Error {
        Error::format(format!("'{}': {what} (SPECIFICATIONS.md §5.5)", self.name))
    }
}

impl std::fmt::Debug for Fcd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Fcd({}, {} strings)", self.name, self.len)
    }
}

/// The UTF-8 byte length of the first `units` UTF-16 code units of `s`, which
/// is valid UTF-8. `None` when `s` is shorter, or when the cut would fall
/// inside a character.
fn utf16_prefix_len(s: &[u8], units: usize) -> Option<usize> {
    // Up to a first non-ASCII byte, a byte is a unit.
    let ascii = s.iter().take(units).take_while(|b| b.is_ascii()).count();
    if ascii == units {
        return Some(units);
    }
    let (mut i, mut u) = (ascii, ascii);
    while u < units {
        let b = *s.get(i)?;
        let (bytes, width) = match b {
            0x00..=0x7F => (1, 1),
            0xC0..=0xDF => (2, 1),
            0xE0..=0xEF => (3, 1),
            _ => (4, 2),
        };
        i += bytes;
        u += width;
    }
    (u == units && i <= s.len()).then_some(i)
}

/// Appends the decoded bytes of a compressed fragment (SPEC §5.4) to `out`:
/// a 4-byte big-endian length, then a zstd frame of that many bytes.
pub fn decompress_fragment(payload: &[u8], out: &mut Vec<u8>) -> std::result::Result<(), String> {
    let Some((head, frame)) = payload.split_first_chunk::<4>() else {
        return Err("a compressed fragment is shorter than its 4-byte length".into());
    };
    let declared = u32::from_be_bytes(*head);
    if declared > MAX_FRAGMENT_BYTES {
        return Err(format!("a compressed fragment declares {declared} bytes, more than the {MAX_FRAGMENT_BYTES} a term may take"));
    }
    let before = out.len();
    // One byte more than declared, so that a frame holding more is seen.
    let room = declared as usize + 1;
    let got = if declared <= DECODED_AT_ONCE {
        out.resize(before + room, 0);
        super::zstd::decompress_into(frame, &mut out[before..])
    } else {
        super::zstd::decompress_capped(frame, room).map(|bytes| {
            out.extend_from_slice(&bytes);
            bytes.len()
        })
    };
    let got = got.map_err(|e| {
        out.truncate(before);
        format!("a zstd frame does not decode: {e}")
    })?;
    out.truncate(before + got);
    if got != declared as usize {
        out.truncate(before);
        return Err(format!(
            "a compressed fragment declares {declared} bytes and decodes to {}",
            if got > declared as usize { "more".to_owned() } else { got.to_string() }
        ));
    }
    Ok(())
}

/// A fragment as SPEC §5.4 stores it compressed: its length, then one
/// Zstandard frame of `level` (one of [`super::zstd::LEVELS`]).
pub fn compress_fragment(raw: &[u8], level: i32) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len() / 2 + 16);
    out.extend_from_slice(&(raw.len() as u32).to_be_bytes());
    super::zstd::compress(raw, level, &mut out)?;
    Ok(out)
}

/// The datasets and attributes of a finished FCD group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FcdBytes {
    /// Dataset `stringbuffer`.
    pub stringbuffer: Vec<u8>,
    /// Dataset `offsets`: one 8-byte big-endian offset a block. Its `numEntries` is `num_blocks`.
    pub offsets: Vec<u8>,
    /// Dataset `compressed`: one bit an entry (width 1, `numEntries` = `num_entries`).
    pub compressed: Vec<u8>,
    /// Attribute `numEntries`.
    pub num_entries: u64,
    /// Attribute `numBlocks`.
    pub num_blocks: u64,
}

impl FcdBytes {
    /// Reads the dictionary back.
    pub fn reader(&self, name: &str) -> Result<Fcd> {
        let compressed = if self.num_entries == 0 {
            None
        } else {
            Some(BitPacked::new(Data::from_vec(self.compressed.clone()), 1, self.num_entries, name)?)
        };
        Fcd::new(
            name,
            Data::from_vec(self.stringbuffer.clone()),
            Data::from_vec(self.offsets.clone()),
            compressed,
            BLOCK_SIZE as u64,
            self.num_entries,
        )
    }
}

/// Builds a front-coded dictionary from strings given in their section's order.
#[derive(Debug)]
pub struct FcdWriter {
    buffer: Vec<u8>,
    offsets: Vec<u8>,
    compressed: BitPackedWriter,
    prev: String,
    len: u64,
    /// The zstd level of the compressed fragments.
    level: i32,
}

impl Default for FcdWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl FcdWriter {
    /// An empty dictionary, its fragments compressed at zstd's default level.
    pub fn new() -> Self {
        FcdWriter {
            buffer: Vec::new(),
            offsets: Vec::new(),
            compressed: BitPackedWriter::new(1),
            prev: String::new(),
            len: 0,
            level: super::zstd::DEFAULT_LEVEL,
        }
    }

    /// An empty dictionary whose fragments are compressed at zstd `level`; an
    /// error unless it is one of [`super::zstd::LEVELS`].
    pub fn with_level(level: i32) -> Result<Self> {
        super::zstd::check_level(level)?;
        Ok(FcdWriter { level, ..FcdWriter::new() })
    }

    /// Strings appended so far: the index the next one gets.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether nothing was appended.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Appends `s`.
    pub fn push(&mut self, s: &str) {
        let fragment = if self.len.is_multiple_of(BLOCK_SIZE as u64) {
            self.offsets.extend_from_slice(&(self.buffer.len() as u64).to_be_bytes());
            s.as_bytes()
        } else {
            let (bytes, units) = common_prefix(&self.prev, s);
            vbyte::encode(units as u64, &mut self.buffer);
            &s.as_bytes()[bytes..]
        };
        if fragment.len() >= COMPRESSION_THRESHOLD as usize {
            let packed = compress_fragment(fragment, self.level).expect("a level checked when the writer was made");
            vbyte::encode(packed.len() as u64, &mut self.buffer);
            self.buffer.extend_from_slice(&packed);
            self.compressed.push(1);
        } else {
            vbyte::encode(fragment.len() as u64, &mut self.buffer);
            self.buffer.extend_from_slice(fragment);
            self.compressed.push(0);
        }
        self.prev.clear();
        self.prev.push_str(s);
        self.len += 1;
    }

    /// The group of `strings`, in their order, encoded on up to `threads`
    /// threads at zstd's default level: each block starts afresh (SPEC
    /// §5.5), so runs of blocks are encoded apart and joined, their offsets
    /// moved by the bytes before them. The same bytes as pushing each string in turn.
    pub fn encode(strings: &[&str], threads: usize) -> FcdBytes {
        Self::encode_at(strings, threads, super::zstd::DEFAULT_LEVEL).expect("the default level")
    }

    /// [`FcdWriter::encode`] at zstd `level`; an error unless it is one of [`super::zstd::LEVELS`].
    pub fn encode_at(strings: &[&str], threads: usize, level: i32) -> Result<FcdBytes> {
        super::zstd::check_level(level)?;
        // A run of blocks a job: enough that the jobs outnumber the threads.
        let block = BLOCK_SIZE as usize;
        let per = (strings.len().div_ceil(threads.max(1) * 8)).div_ceil(block).max(64) * block;
        if threads <= 1 || strings.len() <= per {
            let mut w = FcdWriter::with_level(level)?;
            strings.iter().for_each(|s| w.push(s));
            return Ok(w.finish());
        }
        type Job<'j> = Box<dyn FnOnce() -> FcdWriter + Send + 'j>;
        let jobs: Vec<Job<'_>> = strings
            .chunks(per)
            .map(|chunk| {
                Box::new(move || {
                    let mut w = FcdWriter { level, ..FcdWriter::new() };
                    chunk.iter().for_each(|s| w.push(s));
                    w
                }) as Job<'_>
            })
            .collect();
        let parts = crate::par::run_all(threads, jobs);
        let (mut join, mut stringbuffer) = (FcdJoin::new(Vec::new(), Vec::new()), Vec::new());
        for part in parts {
            join.append(part, &mut stringbuffer).expect("a Vec takes any bytes");
        }
        let (offsets, compressed, num_entries) = join.finish().expect("a Vec takes any bytes");
        Ok(FcdBytes { stringbuffer, offsets, compressed, num_entries, num_blocks: num_entries.div_ceil(BLOCK_SIZE as u64) })
    }

    /// The finished group.
    pub fn finish(self) -> FcdBytes {
        FcdBytes {
            num_blocks: self.len.div_ceil(BLOCK_SIZE as u64),
            num_entries: self.len,
            stringbuffer: self.buffer,
            offsets: self.offsets,
            compressed: self.compressed.finish(),
        }
    }
}

/// Joins dictionaries built apart into one group, as each is finished: each
/// but the last of a whole number of blocks, so that every block starts
/// afresh in its own. Its string buffer goes to a writer as it comes; the
/// block offsets and the compression flags to `O` and `C`.
pub struct FcdJoin<O: std::io::Write, C: std::io::Write> {
    offsets: O,
    flags: C,
    bits: BitPackedWriter,
    bytes: u64,
    len: u64,
}

impl<O: std::io::Write, C: std::io::Write> FcdJoin<O, C> {
    /// A join writing its offsets to `offsets` and its flags to `flags`.
    pub fn new(offsets: O, flags: C) -> Self {
        FcdJoin { offsets, flags, bits: BitPackedWriter::new(1), bytes: 0, len: 0 }
    }

    /// Strings joined so far.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether nothing was joined.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Appends `part`, its string buffer written to `buffer`.
    pub fn append(&mut self, part: FcdWriter, buffer: &mut impl std::io::Write) -> std::io::Result<()> {
        debug_assert!(self.len.is_multiple_of(BLOCK_SIZE as u64), "parts before the last are whole blocks");
        for offset in part.offsets.as_chunks::<8>().0 {
            let o = u64::from_be_bytes(*offset);
            self.offsets.write_all(&(self.bytes + o).to_be_bytes())?;
        }
        buffer.write_all(&part.buffer)?;
        self.bytes += part.buffer.len() as u64;
        // The flags, one bit an entry, first entry in the high bit.
        let flags = part.compressed.finish();
        for i in 0..part.len as usize {
            self.bits.push(u64::from(flags[i / 8] >> (7 - i % 8) & 1));
        }
        if self.bits.pending_bytes() >= 1 << 16 {
            self.flags.write_all(&self.bits.take_bytes())?;
        }
        self.len += part.len;
        Ok(())
    }

    /// The offsets' and flags' writers, and the strings joined.
    pub fn finish(mut self) -> std::io::Result<(O, C, u64)> {
        self.flags.write_all(&self.bits.finish())?;
        Ok((self.offsets, self.flags, self.len))
    }
}

/// The longest prefix `a` and `b` share, cut at a character boundary: its
/// length in UTF-8 bytes and in UTF-16 code units (SPEC §5.5.3).
fn common_prefix(a: &str, b: &str) -> (usize, usize) {
    let mut bytes = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    // Two different characters can share leading bytes: back off to a boundary.
    while !b.is_char_boundary(bytes) {
        bytes -= 1;
    }
    let prefix = &b[..bytes];
    let units = if prefix.is_ascii() { bytes } else { prefix.chars().map(char::len_utf16).sum() };
    (bytes, units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_in_parts_is_encoded_in_turn() {
        let owned: Vec<String> = (0..5000)
            .map(|i| {
                if i % 7 == 0 {
                    format!("http://example.org/{i:06}/{}", "long tail ".repeat(i % 13))
                } else {
                    format!("http://example.org/{i:06}")
                }
            })
            .collect();
        let strings: Vec<&str> = owned.iter().map(String::as_str).collect();
        let one = FcdWriter::encode(&strings, 1);
        for threads in [2, 3, 8] {
            assert_eq!(FcdWriter::encode(&strings, threads), one, "{threads} threads");
        }
        // At another level: other frames, the same strings, the same on any number of threads.
        let high = FcdWriter::encode_at(&strings, 1, 19).unwrap();
        assert_eq!(FcdWriter::encode_at(&strings, 4, 19).unwrap(), high);
        assert_eq!(read_all(&high), owned);
        assert!(FcdWriter::encode_at(&strings, 1, 23).is_err() && FcdWriter::with_level(0).is_err());
    }

    fn build(strings: &[&str]) -> FcdBytes {
        let mut w = FcdWriter::new();
        for s in strings {
            w.push(s);
        }
        w.finish()
    }

    fn read_all(f: &FcdBytes) -> Vec<String> {
        let r = f.reader("test").unwrap();
        (0..r.len()).map(|i| r.get(i).unwrap().to_string()).collect()
    }

    #[test]
    fn the_spec_micro_example() {
        // SPEC §5.5.6: the start of Appendix A's literals/strings.
        let f = build(&["in-bnode-graph", "plain", "typed", "hello", "hello", "hello", "hello", "3.14"]);
        let expected: Vec<u8> = [
            &[0x8e][..],
            b"in-bnode-graph",
            &[0x80, 0x85],
            b"plain",
            &[0x80, 0x85],
            b"typed",
            &[0x80, 0x85],
            b"hello",
            &[0x85, 0x80],
            &[0x85, 0x80],
            &[0x85, 0x80],
            &[0x80, 0x84],
            b"3.14",
        ]
        .concat();
        assert_eq!(f.stringbuffer, expected);
        assert_eq!(f.offsets, 0u64.to_be_bytes());
        assert_eq!(f.compressed, [0x00]);
        assert_eq!((f.num_entries, f.num_blocks), (8, 1));
        assert_eq!(read_all(&f), ["in-bnode-graph", "plain", "typed", "hello", "hello", "hello", "hello", "3.14"]);
    }

    #[test]
    fn appendix_a_entities_iri() {
        // SPEC Appendix A.3: 96 "urn:x-arq:DefaultGraph" · 80 80 ("") · 80 8c "http://ex/g1" · 8a 82 "o1" ...
        let f = build(&[
            "urn:x-arq:DefaultGraph",
            "",
            "http://ex/g1",
            "http://ex/o1",
            "http://ex/s1",
            "http://ex/s2",
            "http://ex/s3",
            "sib.png",
        ]);
        let expected: Vec<u8> = [
            &[0x96][..],
            b"urn:x-arq:DefaultGraph",
            &[0x80, 0x80],
            &[0x80, 0x8c],
            b"http://ex/g1",
            &[0x8a, 0x82],
            b"o1",
            &[0x8a, 0x82],
            b"s1",
            &[0x8b, 0x81],
            b"2",
            &[0x8b, 0x81],
            b"3",
            &[0x80, 0x87],
            b"sib.png",
        ]
        .concat();
        assert_eq!(f.stringbuffer, expected);
    }

    #[test]
    fn blocks_restart_every_sixteen() {
        let strings: Vec<String> = (0..50).map(|i| format!("http://example.org/item/{i:04}")).collect();
        let refs: Vec<&str> = strings.iter().map(String::as_str).collect();
        let f = build(&refs);
        assert_eq!(f.num_blocks, 4);
        assert_eq!(f.offsets.len(), 32);
        assert_eq!(read_all(&f), strings);
        // Random access lands in the right block.
        let r = f.reader("t").unwrap();
        for i in [49u64, 0, 16, 15, 33, 48, 31, 32] {
            assert_eq!(&*r.get(i).unwrap(), strings[i as usize]);
        }
        assert!(r.get(50).is_err());
    }

    #[test]
    fn prefix_lengths_count_utf16_units() {
        // é is 2 bytes and 1 unit; 😀 is 4 bytes and 2 units; ！ (U+FF01) is 3 bytes and 1 unit.
        let f = build(&["é😀a", "é😀b", "é😁", "é！"]);
        // head: len 7. Then: prefix "é😀" = 3 units, rest "b"; prefix "é" = 1 unit (the two
        // emoji share three leading bytes, which are not a shared character), rest "😁".
        let expected: Vec<u8> =
            [&[0x87][..], "é😀a".as_bytes(), &[0x83, 0x81], b"b", &[0x81, 0x84], "😁".as_bytes(), &[0x81, 0x83], "！".as_bytes()].concat();
        assert_eq!(f.stringbuffer, expected);
        assert_eq!(read_all(&f), ["é😀a", "é😀b", "é😁", "é！"]);
    }

    #[test]
    fn long_fragments_are_compressed_and_flagged() {
        let long = "x".repeat(63);
        let longer = "y".repeat(64);
        let wkt = format!("POLYGON (({}))", (0..200).map(|i| format!("{i} {}", i * 2)).collect::<Vec<_>>().join(", "));
        let shared = format!("{wkt} tail");
        let strings = [long.as_str(), longer.as_str(), wkt.as_str(), shared.as_str()];
        let f = build(&strings);
        // 63 bytes stay raw; 64 are compressed whatever that gains; a short suffix of a long string stays raw.
        assert_eq!(f.compressed, [0b0110_0000]);
        assert_eq!(read_all(&f), strings);
        // The second entry, after the head (VByte + 63 bytes) and its own prefix length (0):
        // VByte(stored length), 4-byte raw length, then a zstd frame.
        assert_eq!(f.stringbuffer[1 + 63], 0x80);
        let mut pos = 1 + 63 + 1;
        let stored = vbyte::decode(&f.stringbuffer, &mut pos).unwrap() as usize;
        assert_eq!(&f.stringbuffer[pos..pos + 4], &64u32.to_be_bytes());
        assert_eq!(&f.stringbuffer[pos + 4..pos + 8], &[0x28, 0xB5, 0x2F, 0xFD], "zstd magic");
        assert!(stored >= 8);
    }

    #[test]
    fn an_empty_dictionary() {
        let f = build(&[]);
        assert_eq!((f.num_entries, f.num_blocks), (0, 0));
        assert!(f.stringbuffer.is_empty() && f.offsets.is_empty() && f.compressed.is_empty());
        assert!(f.reader("t").unwrap().is_empty());
    }

    #[test]
    fn damage_is_an_error_not_a_panic() {
        let f = build(&["alpha", "alphabet", "beta"]);
        // A prefix longer than the previous string.
        let mut bad = f.clone();
        bad.stringbuffer[6] = 0x80 | 60;
        assert!(bad.reader("t").unwrap().get(1).is_err());
        // A fragment that runs off the end.
        let mut bad = f.clone();
        let last = bad.stringbuffer.len() - 5;
        bad.stringbuffer[last] = 0x80 | 100;
        assert!(bad.reader("t").unwrap().get(2).is_err());
        // A compressed bit on bytes that are no frame.
        let mut bad = f.clone();
        bad.compressed = vec![0b1000_0000];
        assert!(bad.reader("t").unwrap().get(0).is_err());
        // A fragment that claims more than a term may take.
        let mut out = Vec::new();
        assert!(decompress_fragment(&[0xFF, 0xFF, 0xFF, 0xFF, 0x28, 0xB5, 0x2F, 0xFD], &mut out).is_err());
        assert!(out.is_empty());
    }

    #[test]
    fn fragments_round_trip_through_zstd() {
        // Past the size decoded at once, too.
        for len in [0usize, 1, 64, 65, 1000, 100_000, (DECODED_AT_ONCE + 5) as usize] {
            let raw: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
            for level in [1, super::super::zstd::DEFAULT_LEVEL, 19] {
                let packed = compress_fragment(&raw, level).unwrap();
                let mut out = vec![9u8];
                decompress_fragment(&packed, &mut out).unwrap();
                assert_eq!(&out[1..], &raw[..], "{len} bytes at level {level}");
                // A length that is not the frame's, either way: an error, and nothing added.
                for declared in [len as u32 + 1, (len as u32).saturating_sub(1)].into_iter().filter(|&d| d != len as u32) {
                    let mut wrong = packed.clone();
                    wrong[..4].copy_from_slice(&declared.to_be_bytes());
                    let mut out = vec![9u8];
                    assert!(decompress_fragment(&wrong, &mut out).is_err(), "{len} bytes declared as {declared}");
                    assert_eq!(out, [9]);
                }
            }
        }
        assert!(compress_fragment(b"x", 0).is_err());
    }
}
