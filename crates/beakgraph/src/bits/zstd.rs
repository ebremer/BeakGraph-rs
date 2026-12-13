//! A Zstandard compressor (RFC 8878) for the fragments a front-coded
//! dictionary compresses (SPEC §5.4): strings of some tens of bytes to a few
//! kilobytes, each a frame of its own.
//!
//! What a frame of so few bytes needs is not what a stream does: the
//! headers and tables it carries weigh as much as its data. So a frame here
//! says its size and holds one segment; a block is raw, a run of one byte,
//! or compressed, whichever is the smallest; a compressed block's literals
//! are raw, a run, or Huffman-coded (the weights written directly), and its
//! sequences use the format's predefined tables, or a run where one code
//! repeats - what costs no table to describe. Matches are found by hash
//! chains, with one step of lazy matching, offsets written as new offsets.
//! Nothing is allocated past the frame's own bytes but small tables, and
//! the frames decode with any decoder: `tests` read each back with ruzstd.

/// The magic number of a frame.
const MAGIC: u32 = 0xFD2F_B528;
/// The largest block (RFC 8878 §3.1.1.2.3).
const MAX_BLOCK: usize = 128 * 1024;
/// The shortest match taken.
const MIN_MATCH: usize = 4;
/// The longest match a sequence can say (match length code 52: 65,539 + 2^16 - 1).
const MAX_MATCH: usize = 131_074;
/// Positions a hash chain is followed back.
const CHAIN: usize = 32;

/// Compresses `src` into one frame, appended to `out`.
pub fn compress(src: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&MAGIC.to_le_bytes());
    // Single segment, the content size said: no window descriptor.
    let n = src.len() as u64;
    let (flag, size): (u8, Vec<u8>) = if n < 256 {
        (0, vec![n as u8])
    } else if n < 65_536 + 256 {
        (1, ((n - 256) as u16).to_le_bytes().to_vec())
    } else if n <= u32::MAX as u64 {
        (2, (n as u32).to_le_bytes().to_vec())
    } else {
        (3, n.to_le_bytes().to_vec())
    };
    out.push((flag << 6) | 0x20);
    out.extend_from_slice(&size);
    if src.is_empty() {
        block_header(out, true, 0, 0);
        return;
    }
    let matches = Matcher::new(src);
    let mut start = 0;
    let mut m = matches;
    while start < src.len() {
        let end = (start + MAX_BLOCK).min(src.len());
        let last = end == src.len();
        let sequences = m.sequences(start, end);
        block(src, start, end, &sequences, last, out);
        start = end;
    }
}

/// A block header: last, type (0 raw, 1 run, 2 compressed), size.
fn block_header(out: &mut Vec<u8>, last: bool, kind: u32, size: usize) {
    let h = u32::from(last) | (kind << 1) | ((size as u32) << 3);
    out.extend_from_slice(&h.to_le_bytes()[..3]);
}

/// One block of `src[start..end]`: the smallest of raw, a run and compressed.
fn block(src: &[u8], start: usize, end: usize, sequences: &[Sequence], last: bool, out: &mut Vec<u8>) {
    let data = &src[start..end];
    if data.iter().all(|&b| b == data[0]) {
        block_header(out, last, 1, data.len());
        out.push(data[0]);
        return;
    }
    let mut body = Vec::new();
    compressed_block(src, start, end, sequences, &mut body);
    if body.len() < data.len() && body.len() < MAX_BLOCK {
        block_header(out, last, 2, body.len());
        out.extend_from_slice(&body);
    } else {
        block_header(out, last, 0, data.len());
        out.extend_from_slice(data);
    }
}

/// A match: the literals before it (from `lit_start`, `lit_len` of them), its offset and length.
#[derive(Clone, Copy, Debug)]
struct Sequence {
    lit_start: usize,
    lit_len: usize,
    offset: usize,
    len: usize,
}

/// Hash chains over the input: the earlier positions where the same four bytes start.
struct Matcher<'a> {
    src: &'a [u8],
    head: Vec<u32>,
    prev: Vec<u32>,
    bits: u32,
    /// Positions inserted up to here.
    filled: usize,
}

const NONE: u32 = u32::MAX;

impl<'a> Matcher<'a> {
    fn new(src: &'a [u8]) -> Self {
        let bits = (usize::BITS - src.len().leading_zeros()).clamp(8, 16);
        Matcher { src, head: vec![NONE; 1 << bits], prev: vec![NONE; src.len()], bits, filled: 0 }
    }

    fn hash(&self, at: usize) -> usize {
        let v = u32::from_le_bytes(self.src[at..at + 4].try_into().expect("4 bytes"));
        (v.wrapping_mul(2_654_435_761) >> (32 - self.bits)) as usize
    }

    /// Inserts every position before `to` that starts four bytes.
    fn fill(&mut self, to: usize) {
        while self.filled < to {
            let at = self.filled;
            if at + 4 <= self.src.len() {
                let h = self.hash(at);
                self.prev[at] = self.head[h];
                self.head[h] = at as u32;
            }
            self.filled += 1;
        }
    }

    /// The longest match at `at`, ending by `end`: (offset, length), length 0 for none.
    fn longest(&mut self, at: usize, end: usize) -> (usize, usize) {
        if at + MIN_MATCH > end {
            return (0, 0);
        }
        self.fill(at);
        let (mut best_len, mut best_off) = (0, 0);
        let mut candidate = self.head[self.hash(at)];
        let max = (end - at).min(MAX_MATCH);
        for _ in 0..CHAIN {
            if candidate == NONE {
                break;
            }
            let c = candidate as usize;
            let len = self.src[c..].iter().zip(&self.src[at..at + max]).take_while(|(a, b)| a == b).count();
            if len > best_len {
                best_len = len;
                best_off = at - c;
                if len == max {
                    break;
                }
            }
            candidate = self.prev[c];
        }
        if best_len >= MIN_MATCH { (best_off, best_len) } else { (0, 0) }
    }

    /// The sequences of the block `start..end`, its last literals after the last.
    fn sequences(&mut self, start: usize, end: usize) -> Vec<Sequence> {
        let mut out = Vec::new();
        let (mut at, mut lit_start) = (start, start);
        while at < end {
            let (off, len) = self.longest(at, end);
            if len == 0 {
                at += 1;
                continue;
            }
            // One step of lazy matching: a longer match one byte on wins.
            let (off2, len2) = if at + 1 < end { self.longest(at + 1, end) } else { (0, 0) };
            let (at_match, off, len) = if len2 > len + 1 { (at + 1, off2, len2) } else { (at, off, len) };
            out.push(Sequence { lit_start, lit_len: at_match - lit_start, offset: off, len });
            at = at_match + len;
            lit_start = at;
        }
        out
    }
}

/// A forward bit writer, the low bits first, as the format's streams are written.
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn new() -> Self {
        Bits { out: Vec::new(), acc: 0, n: 0 }
    }

    fn put(&mut self, v: u64, bits: u32) {
        if bits == 0 {
            return;
        }
        debug_assert!(bits <= 57 && (bits == 64 || v >> bits == 0));
        self.acc |= v << self.n;
        self.n += bits;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    /// The end mark - a 1 bit, then zeros to the byte - and the bytes.
    fn close(mut self) -> Vec<u8> {
        self.put(1, 1);
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

/// A compressed block's literals section and sequences section.
fn compressed_block(src: &[u8], start: usize, end: usize, sequences: &[Sequence], out: &mut Vec<u8>) {
    let mut literals = Vec::new();
    for s in sequences {
        literals.extend_from_slice(&src[s.lit_start..s.lit_start + s.lit_len]);
    }
    let tail = sequences.last().map_or(start, |s| s.lit_start + s.lit_len + s.len);
    literals.extend_from_slice(&src[tail..end]);
    literals_section(&literals, out);
    sequences_section(sequences, out);
}

/// The header of raw or run literals (type 0 or 1) of `size`.
fn literals_header(out: &mut Vec<u8>, kind: u32, size: usize) {
    if size < 32 {
        out.push((kind | ((size as u32) << 3)) as u8);
    } else if size < 4096 {
        out.extend_from_slice(&((kind | (1 << 2) | ((size as u32) << 4)) as u16).to_le_bytes());
    } else {
        out.extend_from_slice(&(kind | (3 << 2) | ((size as u32) << 4)).to_le_bytes()[..3]);
    }
}

fn literals_section(lits: &[u8], out: &mut Vec<u8>) {
    if !lits.is_empty() && lits.iter().all(|&b| b == lits[0]) {
        literals_header(out, 1, lits.len());
        out.push(lits[0]);
        return;
    }
    if let Some(huffman) = huffman_literals(lits) {
        let raw_size = lits.len()
            + if lits.len() < 32 {
                1
            } else if lits.len() < 4096 {
                2
            } else {
                3
            };
        if huffman.len() < raw_size {
            out.extend_from_slice(&huffman);
            return;
        }
    }
    literals_header(out, 0, lits.len());
    out.extend_from_slice(lits);
}

/// Huffman code lengths for `counts`, none longer than `limit` bits, the
/// code complete (its Kraft sum one, as the format's weights need): the
/// tree by two queues, then lengths past the limit cut to it and the code
/// made whole again, the longest codes lengthened, then the deepest shortened.
fn code_lengths(counts: &[u64], limit: u32) -> Vec<u32> {
    let mut lengths = vec![0u32; counts.len()];
    let mut leaves: Vec<(u64, usize)> = (0..counts.len()).filter(|&s| counts[s] > 0).map(|s| (counts[s], s)).collect();
    if leaves.len() < 2 {
        return lengths;
    }
    leaves.sort_unstable();
    // Nodes: the leaves, then the inner nodes in the order they are made; each one's parent.
    let n = leaves.len();
    let mut weight: Vec<u64> = leaves.iter().map(|l| l.0).collect();
    let mut parent = vec![usize::MAX; 2 * n - 1];
    let (mut leaf, mut inner) = (0usize, n);
    for made in n..2 * n - 1 {
        let mut take = || {
            let from_leaf = leaf < n && (inner >= made || weight[leaf] <= weight[inner]);
            if from_leaf {
                leaf += 1;
                leaf - 1
            } else {
                inner += 1;
                inner - 1
            }
        };
        let (a, b) = (take(), take());
        weight.push(weight[a] + weight[b]);
        parent[a] = made;
        parent[b] = made;
    }
    let mut depth = vec![0u32; 2 * n - 1];
    for i in (0..2 * n - 2).rev() {
        depth[i] = depth[parent[i]] + 1;
    }
    let mut lens: Vec<u32> = (0..n).map(|i| depth[i]).collect();
    if lens.iter().any(|&l| l > limit) {
        // Kraft sum in units of 2^-limit: at most 2^limit.
        lens.iter_mut().for_each(|l| *l = (*l).min(limit));
        let full = 1u64 << limit;
        let kraft = |lens: &[u32]| lens.iter().map(|&l| 1u64 << (limit - l)).sum::<u64>();
        let mut k = kraft(&lens);
        // Too much: lengthen the longest codes below the limit (the rarest symbols come first).
        while k > full {
            let i = (0..n).filter(|&i| lens[i] < limit).max_by_key(|&i| (lens[i], std::cmp::Reverse(i))).expect("a code to lengthen");
            k -= 1u64 << (limit - lens[i] - 1);
            lens[i] += 1;
        }
        // Too little: shorten what fits, the most frequent first.
        while k < full {
            let i = (0..n).rev().find(|&i| lens[i] > 1 && k + (1u64 << (limit - lens[i])) <= full).expect("a code to shorten");
            k += 1u64 << (limit - lens[i]);
            lens[i] -= 1;
        }
    }
    for (i, &(_, s)) in leaves.iter().enumerate() {
        lengths[s] = lens[i];
    }
    lengths
}

/// Literals as a compressed literals block (type 2), when Huffman codes can
/// say them: two symbols or more, the weights written directly (so the
/// greatest symbol below 129).
fn huffman_literals(lits: &[u8]) -> Option<Vec<u8>> {
    if lits.len() < 8 {
        return None;
    }
    let mut counts = [0u64; 256];
    lits.iter().for_each(|&b| counts[b as usize] += 1);
    let max_symbol = (0..256).rev().find(|&s| counts[s] > 0)?;
    if max_symbol > 128 {
        return None;
    }
    let lengths = code_lengths(&counts[..=max_symbol], 11);
    let max_bits = *lengths.iter().max()?;
    if max_bits == 0 {
        return None;
    }
    // Weights: max_bits + 1 - length; the last symbol's is left for the decoder.
    let weights: Vec<u32> = lengths.iter().map(|&l| if l == 0 { 0 } else { max_bits + 1 - l }).collect();
    // Codes, as the decoder assigns them: by weight, then by symbol, the code
    // shifted right where the weight grows.
    let mut order: Vec<usize> = (0..=max_symbol).filter(|&s| weights[s] > 0).collect();
    order.sort_by_key(|&s| (weights[s], s));
    let mut codes = vec![(0u64, 0u32); max_symbol + 1];
    let (mut code, mut weight) = (0u64, 0u32);
    for &s in &order {
        if weights[s] != weight {
            code >>= weights[s] - weight;
            weight = weights[s];
        }
        codes[s] = (code, max_bits + 1 - weight);
        code += 1;
    }
    let mut table = Vec::new();
    let written = &weights[..max_symbol];
    table.push((127 + written.len()) as u8);
    for pair in written.chunks(2) {
        let (a, b) = (pair[0], pair.get(1).copied().unwrap_or(0));
        table.push(((a << 4) | b) as u8);
    }
    let stream = |data: &[u8]| -> Vec<u8> {
        let mut bits = Bits::new();
        for &b in data.iter().rev() {
            let (code, len) = codes[b as usize];
            bits.put(code, len);
        }
        bits.close()
    };
    let regenerated = lits.len();
    let one = stream(lits);
    let mut body = table.clone();
    let (format, streams) = if regenerated <= 1023 && table.len() + one.len() <= 1023 {
        body.extend_from_slice(&one);
        (0u32, 1)
    } else {
        let split = regenerated.div_ceil(4);
        let parts: Vec<Vec<u8>> = (0..4).map(|i| stream(&lits[(i * split).min(regenerated)..((i + 1) * split).min(regenerated)])).collect();
        for p in &parts[..3] {
            if p.len() > u16::MAX as usize {
                return None;
            }
            body.extend_from_slice(&(p.len() as u16).to_le_bytes());
        }
        parts.iter().for_each(|p| body.extend_from_slice(p));
        (
            if regenerated <= 1023 && body.len() <= 1023 {
                1
            } else if regenerated < 16_384 && body.len() < 16_384 {
                2
            } else {
                3
            },
            4,
        )
    };
    let _ = streams;
    let compressed = body.len();
    let mut out = Vec::with_capacity(compressed + 5);
    match format {
        0 | 1 => {
            let h = 2 | (format << 2) | ((regenerated as u32) << 4) | ((compressed as u32) << 14);
            out.extend_from_slice(&h.to_le_bytes()[..3]);
        }
        2 => {
            let h = 2 | (2 << 2) | ((regenerated as u32) << 4) | ((compressed as u32) << 18);
            out.extend_from_slice(&h.to_le_bytes());
        }
        _ => {
            if regenerated >= 1 << 18 || compressed >= 1 << 18 {
                return None;
            }
            let h = 2u64 | (3 << 2) | ((regenerated as u64) << 4) | ((compressed as u64) << 22);
            out.extend_from_slice(&h.to_le_bytes()[..5]);
        }
    }
    out.extend_from_slice(&body);
    Some(out)
}

/// A symbol's encoding states of an FSE table: each one's interval and bits.
#[derive(Clone, Copy, Debug)]
struct State {
    baseline: usize,
    bits: u32,
    index: usize,
}

/// An FSE encoding table built from a normalized distribution.
struct Fse {
    states: Vec<Vec<State>>,
    log: u32,
}

impl Fse {
    fn new(dist: &[i32], log: u32) -> Fse {
        let size = 1usize << log;
        let mut states: Vec<Vec<State>> = vec![Vec::new(); dist.len()];
        let mut high = size - 1;
        for (s, &p) in dist.iter().enumerate() {
            if p == -1 {
                states[s].push(State { baseline: 0, bits: log, index: high });
                high -= 1;
            }
        }
        let mut idx = 0;
        for (s, &p) in dist.iter().enumerate() {
            for _ in 0..p.max(0) {
                states[s].push(State { baseline: 0, bits: 0, index: idx });
                loop {
                    idx = (idx + (size >> 1) + (size >> 3) + 3) & (size - 1);
                    if idx <= high {
                        break;
                    }
                }
            }
        }
        for (s, &p) in dist.iter().enumerate() {
            if p <= 0 {
                continue;
            }
            let p = p as u32;
            let st = &mut states[s];
            st.sort_by_key(|x| x.index);
            let p_log = if p.is_power_of_two() { p.ilog2() } else { p.ilog2() + 1 };
            let doubles = (1u32 << p_log) - p;
            let singles = p - doubles;
            let bits = log - p_log;
            let mut baseline = (singles as usize * (1 << bits)) % size;
            for (i, x) in st.iter_mut().enumerate() {
                let b = if (i as u32) < doubles { bits + 1 } else { bits };
                x.baseline = baseline;
                x.bits = b;
                baseline += 1 << b;
                if (i as u32) < doubles {
                    baseline %= size;
                }
            }
            st.sort_by_key(|x| x.baseline);
        }
        Fse { states, log }
    }

    fn start(&self, symbol: u8) -> State {
        self.states[symbol as usize][0]
    }

    /// The state that encodes `symbol` from state index `at`.
    fn next(&self, symbol: u8, at: usize) -> State {
        *self.states[symbol as usize]
            .iter()
            .find(|x| x.baseline <= at && at < x.baseline + (1 << x.bits))
            .expect("an interval holds every index")
    }
}

const LL_DIST: [i32; 36] = [4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, -1, -1, -1, -1];
const ML_DIST: [i32; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, -1, -1, -1, -1, -1, -1, -1,
];
const OF_DIST: [i32; 29] = [1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1];

/// Literal length codes past 15: (baseline, extra bits).
const LL_CODES: [(u32, u32); 20] = [
    (16, 1),
    (18, 1),
    (20, 1),
    (22, 1),
    (24, 2),
    (28, 2),
    (32, 3),
    (40, 3),
    (48, 4),
    (64, 6),
    (128, 7),
    (256, 8),
    (512, 9),
    (1024, 10),
    (2048, 11),
    (4096, 12),
    (8192, 13),
    (16384, 14),
    (32768, 15),
    (65536, 16),
];
/// Match length codes past 31: (baseline, extra bits).
const ML_CODES: [(u32, u32); 21] = [
    (35, 1),
    (37, 1),
    (39, 1),
    (41, 1),
    (43, 2),
    (47, 2),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 5),
    (131, 7),
    (259, 8),
    (515, 9),
    (1027, 10),
    (2051, 11),
    (4099, 12),
    (8195, 13),
    (16387, 14),
    (32771, 15),
    (65539, 16),
];

/// A literal length's code and extra bits: (code, value, bits).
fn ll_code(ll: usize) -> (u8, u64, u32) {
    if ll < 16 {
        return (ll as u8, 0, 0);
    }
    let i = LL_CODES.iter().rposition(|&(base, _)| base as usize <= ll).expect("a code");
    (16 + i as u8, (ll - LL_CODES[i].0 as usize) as u64, LL_CODES[i].1)
}

fn ml_code(ml: usize) -> (u8, u64, u32) {
    if ml < 35 {
        return ((ml - 3) as u8, 0, 0);
    }
    let i = ML_CODES.iter().rposition(|&(base, _)| base as usize <= ml).expect("a code");
    (32 + i as u8, (ml - ML_CODES[i].0 as usize) as u64, ML_CODES[i].1)
}

/// An offset as a new offset (value offset + 3): (code, value, bits).
fn of_code(offset: usize) -> (u8, u64, u32) {
    let v = offset as u64 + 3;
    let code = 63 - v.leading_zeros();
    (code as u8, v - (1 << code), code)
}

fn sequences_section(sequences: &[Sequence], out: &mut Vec<u8>) {
    let n = sequences.len();
    if n < 128 {
        out.push(n as u8);
    } else if n < 0x7F00 {
        out.push(((n >> 8) + 0x80) as u8);
        out.push(n as u8);
    } else {
        out.push(0xFF);
        out.extend_from_slice(&((n - 0x7F00) as u16).to_le_bytes());
    }
    if n == 0 {
        return;
    }
    let codes: Vec<[(u8, u64, u32); 3]> = sequences.iter().map(|s| [ll_code(s.lit_len), of_code(s.offset), ml_code(s.len)]).collect();
    // A stream whose codes are all one is a run (mode 1); else the predefined table (mode 0).
    let run = |k: usize| codes.iter().all(|c| c[k].0 == codes[0][k].0);
    let modes = [run(0), run(1), run(2)];
    out.push(((modes[0] as u8) << 6) | ((modes[1] as u8) << 4) | ((modes[2] as u8) << 2));
    for k in 0..3 {
        if modes[k] {
            out.push(codes[0][k].0);
        }
    }
    // The predefined tables, built once.
    static TABLES: std::sync::OnceLock<[Fse; 3]> = std::sync::OnceLock::new();
    let tables = TABLES.get_or_init(|| [Fse::new(&LL_DIST, 6), Fse::new(&OF_DIST, 5), Fse::new(&ML_DIST, 6)]);
    let mut bits = Bits::new();
    let last = codes[n - 1];
    let mut states = [tables[0].start(last[0].0), tables[1].start(last[1].0), tables[2].start(last[2].0)];
    // The last sequence's extra bits: literal length, match length, offset.
    bits.put(last[0].1, last[0].2);
    bits.put(last[2].1, last[2].2);
    bits.put(last[1].1, last[1].2);
    for c in codes[..n - 1].iter().rev() {
        // Offset, match length, literal length states.
        for k in [1usize, 2, 0] {
            if modes[k] {
                continue;
            }
            let next = tables[k].next(c[k].0, states[k].index);
            bits.put((states[k].index - next.baseline) as u64, next.bits);
            states[k] = next;
        }
        bits.put(c[0].1, c[0].2);
        bits.put(c[2].1, c[2].2);
        bits.put(c[1].1, c[1].2);
    }
    // The final states: match length, offset, literal length.
    for k in [2usize, 1, 0] {
        if !modes[k] {
            bits.put(states[k].index as u64, tables[k].log);
        }
    }
    out.extend_from_slice(&bits.close());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(frame: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut d = ruzstd::decoding::StreamingDecoder::new(frame).expect("a frame header");
        std::io::Read::read_to_end(&mut d, &mut out).expect("a frame that decodes");
        out
    }

    #[test]
    fn every_frame_decodes_to_its_input() {
        let mut inputs: Vec<Vec<u8>> = vec![
            Vec::new(),
            b"a".to_vec(),
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_vec(),
            b"310 270, 898 806, 363 828, 298 48, 356 266, 772 83, 310 270, 898 806, 363 828".to_vec(),
            "caf\u{e9} \u{1F600} r\u{e9}sum\u{e9} na\u{ef}ve caf\u{e9} \u{1F600} r\u{e9}sum\u{e9}".as_bytes().to_vec(),
            (0..=255u8).collect(),
        ];
        let mut seed = 1u64;
        for len in [7usize, 64, 100, 255, 256, 300, 1023, 1024, 4095, 4096, 20_000, 70_000, 140_000, 300_000] {
            let mut v = Vec::with_capacity(len);
            for i in 0..len {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1442695040888963407);
                // Text-like: words of a small alphabet, and now and then a repeat.
                let b = if i % 97 < 40 && i > 50 { v[i - 37] } else { b"abcdefgh ,0123456789"[(seed >> 59) as usize % 20] };
                v.push(b);
            }
            inputs.push(v.clone());
            let random: Vec<u8> = (0..len).map(|i| ((seed >> (i % 50)) as u8).wrapping_add((i as u8).wrapping_mul(31))).collect();
            inputs.push(random);
        }
        for input in &inputs {
            let mut frame = Vec::new();
            compress(input, &mut frame);
            assert_eq!(&decoded(&frame), input, "{} bytes", input.len());
        }
    }

    #[test]
    fn deep_codes_are_cut_to_eleven_bits_and_decode() {
        // Fibonacci counts make a Huffman tree as deep as it has symbols.
        let (mut a, mut b) = (1usize, 1usize);
        let mut input = Vec::new();
        for s in 0..24u8 {
            input.extend(std::iter::repeat_n(b'A' + s, a));
            (a, b) = (b, a + b);
        }
        let mut counts = [0u64; 128];
        input.iter().for_each(|&c| counts[c as usize] += 1);
        let lengths = code_lengths(&counts, 11);
        assert!(lengths.iter().all(|&l| l <= 11));
        assert_eq!(lengths.iter().filter(|&&l| l > 0).map(|&l| 1u64 << (11 - l)).sum::<u64>(), 1 << 11, "complete");
        let mut frame = Vec::new();
        compress(&input, &mut frame);
        assert_eq!(decoded(&frame), input);
    }

    #[test]
    fn small_text_frames_are_small() {
        let text = b"310 270, 898 806, 363 828, 298 48, 356 266, 772 83, 105 931, 404 22, 618 700, 92 13, 555 0, 1 2";
        let mut ours = Vec::new();
        compress(text, &mut ours);
        let mut theirs = Vec::new();
        ruzstd::encoding::compress(&text[..], &mut theirs, ruzstd::encoding::CompressionLevel::Fastest);
        assert!(ours.len() < theirs.len(), "ours {} bytes, ruzstd's {}", ours.len(), theirs.len());
        assert!(ours.len() < text.len());
    }
}
