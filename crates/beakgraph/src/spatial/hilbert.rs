//! The Hilbert curve the format's spatial index is laid on: two dimensions
//! of `bits` bits each, the index and its ranges bit for bit those of
//! `com.github.davidmoten:hilbert-curve` 0.2.3 (`SmallHilbertCurve`, after
//! John Skilling's transposed algorithm), as SPEC §10.2 requires.

/// A curve over `[0, 2^bits)` squared; the index has `2 * bits` bits.
#[derive(Clone, Copy, Debug)]
pub struct Curve {
    bits: u32,
}

/// An inclusive range of indices.
pub type Range = (u64, u64);

impl Curve {
    /// A curve of `bits` bits a dimension, 1 to 31.
    pub fn new(bits: u32) -> Self {
        assert!((1..=31).contains(&bits), "bits * dimensions must be at most 63");
        Curve { bits }
    }

    /// The index of the point `(x, y)` (`index(long...)`).
    pub fn index(&self, x: u64, y: u64) -> u64 {
        let t = transposed_index(self.bits, [x, y]);
        // Untranspose, big-endian: the high bit of each ordinate first.
        let length = self.bits * 2;
        let (mut b, mut at) = (0u64, length as i64 - 1);
        let mut mask = 1u64 << (self.bits - 1);
        for _ in 0..self.bits {
            for v in t {
                if v & mask != 0 {
                    b |= 1u64 << at;
                }
                at -= 1;
            }
            mask >>= 1;
        }
        b
    }

    /// The point of the index `index` (`point(long)`).
    pub fn point(&self, index: u64) -> [u64; 2] {
        let length = self.bits * 2;
        let mut x = [0u64; 2];
        for idx in 0..64u32 {
            if index & (1u64 << idx) != 0 {
                let dim = ((length as i64 - idx as i64 - 1).rem_euclid(2)) as usize;
                let shift = (idx / 2) % self.bits;
                x[dim] |= 1u64 << shift;
            }
        }
        transposed_index_to_point(self.bits, x)
    }

    /// The ranges of indices whose points lie in the box with corners `a`
    /// and `b`, ascending (`query(long[], long[])`, the perimeter algorithm:
    /// the indices of the box's perimeter, sorted, and where the curve leaves
    /// the box between two of them).
    pub fn query(&self, a: [u64; 2], b: [u64; 2]) -> Vec<Range> {
        let (mins, maxes) = ([a[0].min(b[0]), a[1].min(b[1])], [a[0].max(b[0]), a[1].max(b[1])]);
        let mut list: Vec<u64> = Vec::new();
        visit_perimeter(mins, maxes, |cell| list.push(self.index(cell[0], cell[1])));
        list.sort_unstable();
        let inside = |p: [u64; 2]| (0..2).all(|i| p[i] >= mins[i] && p[i] <= maxes[i]);
        let mut ranges = Vec::new();
        let (mut i, mut start): (usize, Option<u64>) = (0, None);
        while i < list.len() {
            let from = *start.get_or_insert(list[i]);
            while i < list.len() - 1 && list[i + 1] == list[i] + 1 {
                i += 1;
            }
            if i == list.len() - 1 {
                ranges.push((from, list[i]));
                break;
            }
            if inside(self.point(list[i] + 1)) {
                // Not on the perimeter, so inside the box: the curve goes on
                // inside until the next perimeter index, where it leaves.
                i += 1;
            } else {
                ranges.push((from, list[i]));
                start = None;
                i += 1;
            }
        }
        ranges
    }
}

/// Skilling's transform of a point to its transposed index.
fn transposed_index(bits: u32, point: [u64; 2]) -> [u64; 2] {
    let m = 1u64 << (bits - 1);
    let mut x = point;
    // Inverse undo.
    let mut q = m;
    while q > 1 {
        let p = q - 1;
        for i in 0..2 {
            if x[i] & q != 0 {
                x[0] ^= p; // invert
            } else {
                let t = (x[0] ^ x[i]) & p;
                x[0] ^= t;
                x[i] ^= t;
            }
        }
        q >>= 1;
    }
    // Gray encode.
    x[1] ^= x[0];
    let mut t = 0u64;
    let mut q = m;
    while q > 1 {
        if x[1] & q != 0 {
            t ^= q - 1;
        }
        q >>= 1;
    }
    x[0] ^= t;
    x[1] ^= t;
    x
}

/// Skilling's transform of a transposed index back to its point.
fn transposed_index_to_point(bits: u32, mut x: [u64; 2]) -> [u64; 2] {
    let n = 2u64 << (bits - 1);
    // Gray decode by H ^ (H/2).
    let t = x[1] >> 1;
    x[1] ^= x[0];
    x[0] ^= t;
    // Undo excess work.
    let mut q = 2u64;
    while q != n {
        let p = q - 1;
        for i in (0..2).rev() {
            if x[i] & q != 0 {
                x[0] ^= p; // invert
            } else {
                let t = (x[0] ^ x[i]) & p;
                x[0] ^= t;
                x[i] ^= t;
            }
        }
        q <<= 1;
    }
    x
}

/// The cells of the box's perimeter, in the order `Box.visitPerimeter` visits them.
fn visit_perimeter(mins: [u64; 2], maxes: [u64; 2], mut visit: impl FnMut([u64; 2])) {
    for special in (0..2usize).rev() {
        visit_side(mins, maxes, mins, special, &mut visit);
        if mins[special] != maxes[special] {
            let mut y = mins;
            y[special] = maxes[special];
            visit_side(mins, maxes, y, special, &mut visit);
        } else {
            break;
        }
    }
}

/// `Box.visitPerimeter(mins, maxes, x, specialIndex, visitor)`.
fn visit_side(mins: [u64; 2], maxes: [u64; 2], x: [u64; 2], special: usize, visit: &mut impl FnMut([u64; 2])) {
    let mut y = x;
    for i in special + 1..2 {
        if mins[i] as i128 >= maxes[i] as i128 - 1 {
            return;
        }
        y[i] = mins[i] + 1;
    }
    visit(y);
    loop {
        let mut i = 1i64;
        loop {
            if i < 0 {
                break;
            }
            let k = i as usize;
            if k > special {
                // Right of the special index only min + 1 ..= max - 1.
                if y[k] == maxes[k] - 1 {
                    y[k] = mins[k] + 1;
                } else {
                    y[k] += 1;
                    break;
                }
            } else if k < special {
                if y[k] == maxes[k] {
                    if k == 0 {
                        return;
                    }
                    y[k] = mins[k];
                } else {
                    y[k] += 1;
                    break;
                }
            } else if k == 0 {
                return;
            }
            i -= 1;
        }
        visit(y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_and_point_are_inverse() {
        for bits in [1u32, 2, 3, 5, 31] {
            let c = Curve::new(bits);
            let max = (1u64 << bits) - 1;
            let mut seed = 99u64;
            for _ in 0..2000 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let (x, y) = ((seed >> 7) & max, (seed >> 37) & max);
                assert_eq!(c.point(c.index(x, y)), [x, y], "bits {bits}: ({x}, {y})");
            }
        }
        // The curve's first steps on 2 bits: (0,0) (1,0) (1,1) (0,1) (0,2) ...
        let c = Curve::new(2);
        let order: Vec<[u64; 2]> = (0..16).map(|i| c.point(i)).collect();
        for w in order.windows(2) {
            let d = w[0][0].abs_diff(w[1][0]) + w[0][1].abs_diff(w[1][1]);
            assert_eq!(d, 1, "neighbours on the curve are neighbours in the plane: {order:?}");
        }
    }

    #[test]
    fn a_box_s_ranges_hold_its_cells_and_no_other() {
        let c = Curve::new(5);
        for (a, b) in [([0, 0], [31, 31]), ([3, 4], [10, 7]), ([5, 5], [5, 5]), ([0, 9], [31, 9]), ([12, 0], [12, 31]), ([7, 20], [8, 21])]
        {
            let ranges = c.query(a, b);
            let mut covered: Vec<u64> = ranges.iter().flat_map(|&(l, h)| l..=h).collect();
            covered.sort_unstable();
            let mut cells: Vec<u64> = Vec::new();
            for x in a[0]..=b[0] {
                for y in a[1]..=b[1] {
                    cells.push(c.index(x, y));
                }
            }
            cells.sort_unstable();
            assert_eq!(covered, cells, "{a:?}..{b:?}: {ranges:?}");
            assert!(ranges.windows(2).all(|w| w[0].1 + 1 < w[1].0), "ascending, apart");
        }
    }
}
