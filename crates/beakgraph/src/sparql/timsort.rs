//! `java.util.TimSort`, the sort `Arrays.sort(Object[], Comparator)` runs,
//! step for step: a comparator that is not a total order - Jena's
//! `ORDER BY` compares some values by value and others of the same space by
//! their syntax - leaves the elements where Java's sort leaves them only if
//! the sort makes the same comparisons in the same order. Where Java notices
//! that the comparator breaks its contract and throws, [`sort`] is a
//! [`Violation`].

use std::cmp::Ordering;

const MIN_MERGE: usize = 32;
const MIN_GALLOP: isize = 7;
/// The deepest the stack of runs gets for an array of 2^31 elements.
const MAX_STACK: usize = 49;

/// "Comparison method violates its general contract!"
#[derive(Debug)]
pub(super) struct Violation;

type Cmp<'c, T> = dyn FnMut(&T, &T) -> Ordering + 'c;

/// Sorts `a` as `Arrays.sort(a, c)` does.
pub(super) fn sort<T: Copy>(a: &mut [T], c: &mut Cmp<'_, T>) -> Result<(), Violation> {
    let (mut lo, hi) = (0, a.len());
    let mut remaining = hi - lo;
    if remaining < 2 {
        return Ok(());
    }
    if remaining < MIN_MERGE {
        let run = count_run_and_make_ascending(a, lo, hi, c);
        binary_sort(a, lo, hi, lo + run, c);
        return Ok(());
    }
    let mut ts = TimSort { min_gallop: MIN_GALLOP, tmp: Vec::new(), run_base: [0; MAX_STACK], run_len: [0; MAX_STACK], stack: 0 };
    let min_run = min_run_length(remaining);
    loop {
        let mut run = count_run_and_make_ascending(a, lo, hi, c);
        if run < min_run {
            let force = remaining.min(min_run);
            binary_sort(a, lo, lo + force, lo + run, c);
            run = force;
        }
        ts.push_run(lo, run);
        ts.merge_collapse(a, c)?;
        lo += run;
        remaining -= run;
        if remaining == 0 {
            break;
        }
    }
    ts.merge_force_collapse(a, c)
}

/// Insertion sort of `a[lo..hi]`, `a[lo..start]` already sorted, each place
/// found by binary search.
fn binary_sort<T: Copy>(a: &mut [T], lo: usize, hi: usize, mut start: usize, c: &mut Cmp<'_, T>) {
    if start == lo {
        start += 1;
    }
    while start < hi {
        let pivot = a[start];
        let (mut left, mut right) = (lo, start);
        while left < right {
            let mid = (left + right) >> 1;
            if c(&pivot, &a[mid]) == Ordering::Less {
                right = mid;
            } else {
                left = mid + 1;
            }
        }
        a.copy_within(left..start, left + 1);
        a[left] = pivot;
        start += 1;
    }
}

/// The length of the run at `lo`, made ascending: a strictly descending one is reversed.
fn count_run_and_make_ascending<T: Copy>(a: &mut [T], lo: usize, hi: usize, c: &mut Cmp<'_, T>) -> usize {
    let mut run_hi = lo + 1;
    if run_hi == hi {
        return 1;
    }
    let descending = c(&a[run_hi], &a[lo]) == Ordering::Less;
    run_hi += 1;
    if descending {
        while run_hi < hi && c(&a[run_hi], &a[run_hi - 1]) == Ordering::Less {
            run_hi += 1;
        }
        a[lo..run_hi].reverse();
    } else {
        while run_hi < hi && c(&a[run_hi], &a[run_hi - 1]) != Ordering::Less {
            run_hi += 1;
        }
    }
    run_hi - lo
}

fn min_run_length(mut n: usize) -> usize {
    let mut r = 0;
    while n >= MIN_MERGE {
        r |= n & 1;
        n >>= 1;
    }
    n + r
}

/// Where `key` goes in `a[base..base + len]`, before any equal to it, the
/// search started at `hint`.
fn gallop_left<T: Copy>(key: T, a: &[T], base: usize, len: usize, hint: usize, c: &mut Cmp<'_, T>) -> usize {
    let (base, len, hint) = (base as isize, len as isize, hint as isize);
    let at = |i: isize| a[i as usize];
    let (mut last_ofs, mut ofs) = (0isize, 1isize);
    if c(&key, &at(base + hint)) == Ordering::Greater {
        let max_ofs = len - hint;
        while ofs < max_ofs && c(&key, &at(base + hint + ofs)) == Ordering::Greater {
            last_ofs = ofs;
            ofs = (ofs << 1) + 1;
        }
        ofs = ofs.min(max_ofs);
        last_ofs += hint;
        ofs += hint;
    } else {
        let max_ofs = hint + 1;
        while ofs < max_ofs && c(&key, &at(base + hint - ofs)) != Ordering::Greater {
            last_ofs = ofs;
            ofs = (ofs << 1) + 1;
        }
        ofs = ofs.min(max_ofs);
        (last_ofs, ofs) = (hint - ofs, hint - last_ofs);
    }
    last_ofs += 1;
    while last_ofs < ofs {
        let m = last_ofs + ((ofs - last_ofs) >> 1);
        if c(&key, &at(base + m)) == Ordering::Greater {
            last_ofs = m + 1;
        } else {
            ofs = m;
        }
    }
    ofs as usize
}

/// Where `key` goes in `a[base..base + len]`, after any equal to it.
fn gallop_right<T: Copy>(key: T, a: &[T], base: usize, len: usize, hint: usize, c: &mut Cmp<'_, T>) -> usize {
    let (base, len, hint) = (base as isize, len as isize, hint as isize);
    let at = |i: isize| a[i as usize];
    let (mut last_ofs, mut ofs) = (0isize, 1isize);
    if c(&key, &at(base + hint)) == Ordering::Less {
        let max_ofs = hint + 1;
        while ofs < max_ofs && c(&key, &at(base + hint - ofs)) == Ordering::Less {
            last_ofs = ofs;
            ofs = (ofs << 1) + 1;
        }
        ofs = ofs.min(max_ofs);
        (last_ofs, ofs) = (hint - ofs, hint - last_ofs);
    } else {
        let max_ofs = len - hint;
        while ofs < max_ofs && c(&key, &at(base + hint + ofs)) != Ordering::Less {
            last_ofs = ofs;
            ofs = (ofs << 1) + 1;
        }
        ofs = ofs.min(max_ofs);
        last_ofs += hint;
        ofs += hint;
    }
    last_ofs += 1;
    while last_ofs < ofs {
        let m = last_ofs + ((ofs - last_ofs) >> 1);
        if c(&key, &at(base + m)) == Ordering::Less {
            ofs = m;
        } else {
            last_ofs = m + 1;
        }
    }
    ofs as usize
}

struct TimSort<T> {
    min_gallop: isize,
    tmp: Vec<T>,
    run_base: [usize; MAX_STACK],
    run_len: [usize; MAX_STACK],
    stack: usize,
}

impl<T: Copy> TimSort<T> {
    fn push_run(&mut self, base: usize, len: usize) {
        self.run_base[self.stack] = base;
        self.run_len[self.stack] = len;
        self.stack += 1;
    }

    fn merge_collapse(&mut self, a: &mut [T], c: &mut Cmp<'_, T>) -> Result<(), Violation> {
        while self.stack > 1 {
            let mut n = self.stack - 2;
            let len = &self.run_len;
            if (n > 0 && len[n - 1] <= len[n] + len[n + 1]) || (n > 1 && len[n - 2] <= len[n] + len[n - 1]) {
                if len[n - 1] < len[n + 1] {
                    n -= 1;
                }
            } else if len[n] > len[n + 1] {
                break;
            }
            self.merge_at(n, a, c)?;
        }
        Ok(())
    }

    fn merge_force_collapse(&mut self, a: &mut [T], c: &mut Cmp<'_, T>) -> Result<(), Violation> {
        while self.stack > 1 {
            let mut n = self.stack - 2;
            if n > 0 && self.run_len[n - 1] < self.run_len[n + 1] {
                n -= 1;
            }
            self.merge_at(n, a, c)?;
        }
        Ok(())
    }

    fn merge_at(&mut self, i: usize, a: &mut [T], c: &mut Cmp<'_, T>) -> Result<(), Violation> {
        let (mut base1, mut len1) = (self.run_base[i], self.run_len[i]);
        let (base2, mut len2) = (self.run_base[i + 1], self.run_len[i + 1]);
        self.run_len[i] = len1 + len2;
        if i + 3 == self.stack {
            self.run_base[i + 1] = self.run_base[i + 2];
            self.run_len[i + 1] = self.run_len[i + 2];
        }
        self.stack -= 1;
        let k = gallop_right(a[base2], a, base1, len1, 0, c);
        base1 += k;
        len1 -= k;
        if len1 == 0 {
            return Ok(());
        }
        len2 = gallop_left(a[base1 + len1 - 1], a, base2, len2, len2 - 1, c);
        if len2 == 0 {
            return Ok(());
        }
        self.tmp.clear();
        if len1 <= len2 {
            self.tmp.extend_from_slice(&a[base1..base1 + len1]);
            merge_lo(a, &self.tmp, &mut self.min_gallop, base1, len1, base2, len2, c)
        } else {
            self.tmp.extend_from_slice(&a[base2..base2 + len2]);
            merge_hi(a, &self.tmp, &mut self.min_gallop, base1, len1, base2, len2, c)
        }
    }
}

/// Merges the run `a[base1..base1 + len1]`, copied to `tmp`, with the run
/// after it, from the left.
#[allow(clippy::too_many_arguments)]
fn merge_lo<T: Copy>(
    a: &mut [T],
    tmp: &[T],
    gallop: &mut isize,
    base1: usize,
    mut len1: usize,
    base2: usize,
    mut len2: usize,
    c: &mut Cmp<'_, T>,
) -> Result<(), Violation> {
    {
        let (mut cursor1, mut cursor2, mut dest) = (0usize, base2, base1);
        a[dest] = a[cursor2];
        dest += 1;
        cursor2 += 1;
        len2 -= 1;
        if len2 == 0 {
            a[dest..dest + len1].copy_from_slice(&tmp[cursor1..cursor1 + len1]);
            return Ok(());
        }
        if len1 == 1 {
            a.copy_within(cursor2..cursor2 + len2, dest);
            a[dest + len2] = tmp[cursor1];
            return Ok(());
        }
        let mut min_gallop = *gallop;
        'outer: loop {
            let (mut count1, mut count2) = (0isize, 0isize);
            loop {
                if c(&a[cursor2], &tmp[cursor1]) == Ordering::Less {
                    a[dest] = a[cursor2];
                    dest += 1;
                    cursor2 += 1;
                    count2 += 1;
                    count1 = 0;
                    len2 -= 1;
                    if len2 == 0 {
                        break 'outer;
                    }
                } else {
                    a[dest] = tmp[cursor1];
                    dest += 1;
                    cursor1 += 1;
                    count1 += 1;
                    count2 = 0;
                    len1 -= 1;
                    if len1 == 1 {
                        break 'outer;
                    }
                }
                if (count1 | count2) >= min_gallop {
                    break;
                }
            }
            loop {
                count1 = gallop_right(a[cursor2], tmp, cursor1, len1, 0, c) as isize;
                if count1 != 0 {
                    let n = count1 as usize;
                    a[dest..dest + n].copy_from_slice(&tmp[cursor1..cursor1 + n]);
                    dest += n;
                    cursor1 += n;
                    len1 -= n;
                    if len1 <= 1 {
                        break 'outer;
                    }
                }
                a[dest] = a[cursor2];
                dest += 1;
                cursor2 += 1;
                len2 -= 1;
                if len2 == 0 {
                    break 'outer;
                }
                count2 = gallop_left(tmp[cursor1], a, cursor2, len2, 0, c) as isize;
                if count2 != 0 {
                    let n = count2 as usize;
                    a.copy_within(cursor2..cursor2 + n, dest);
                    dest += n;
                    cursor2 += n;
                    len2 -= n;
                    if len2 == 0 {
                        break 'outer;
                    }
                }
                a[dest] = tmp[cursor1];
                dest += 1;
                cursor1 += 1;
                len1 -= 1;
                if len1 == 1 {
                    break 'outer;
                }
                min_gallop -= 1;
                if !(count1 >= MIN_GALLOP || count2 >= MIN_GALLOP) {
                    break;
                }
            }
            min_gallop = min_gallop.max(0) + 2;
        }
        *gallop = min_gallop.max(1);
        if len1 == 1 {
            a.copy_within(cursor2..cursor2 + len2, dest);
            a[dest + len2] = tmp[cursor1];
        } else if len1 == 0 {
            return Err(Violation);
        } else {
            a[dest..dest + len1].copy_from_slice(&tmp[cursor1..cursor1 + len1]);
        }
        Ok(())
    }
}

/// Merges the run `a[base1..base1 + len1]` with the run after it, copied to
/// `tmp`, from the right.
#[allow(clippy::too_many_arguments)]
fn merge_hi<T: Copy>(
    a: &mut [T],
    tmp: &[T],
    gallop: &mut isize,
    base1: usize,
    mut len1: usize,
    base2: usize,
    mut len2: usize,
    c: &mut Cmp<'_, T>,
) -> Result<(), Violation> {
    {
        // Cursors run down, the first to one before the run (-1 at most).
        let mut cursor1 = (base1 + len1) as isize - 1;
        let mut cursor2 = len2 as isize - 1;
        let mut dest = (base2 + len2) as isize - 1;
        let u = |i: isize| i as usize;
        a[u(dest)] = a[u(cursor1)];
        dest -= 1;
        cursor1 -= 1;
        len1 -= 1;
        if len1 == 0 {
            let start = u(dest) + 1 - len2;
            a[start..start + len2].copy_from_slice(&tmp[..len2]);
            return Ok(());
        }
        if len2 == 1 {
            dest -= len1 as isize;
            cursor1 -= len1 as isize;
            a.copy_within(u(cursor1 + 1)..u(cursor1 + 1) + len1, u(dest + 1));
            a[u(dest)] = tmp[u(cursor2)];
            return Ok(());
        }
        let mut min_gallop = *gallop;
        'outer: loop {
            let (mut count1, mut count2) = (0isize, 0isize);
            loop {
                if c(&tmp[u(cursor2)], &a[u(cursor1)]) == Ordering::Less {
                    a[u(dest)] = a[u(cursor1)];
                    dest -= 1;
                    cursor1 -= 1;
                    count1 += 1;
                    count2 = 0;
                    len1 -= 1;
                    if len1 == 0 {
                        break 'outer;
                    }
                } else {
                    a[u(dest)] = tmp[u(cursor2)];
                    dest -= 1;
                    cursor2 -= 1;
                    count2 += 1;
                    count1 = 0;
                    len2 -= 1;
                    if len2 == 1 {
                        break 'outer;
                    }
                }
                if (count1 | count2) >= min_gallop {
                    break;
                }
            }
            loop {
                count1 = (len1 - gallop_right(tmp[u(cursor2)], a, base1, len1, len1 - 1, c)) as isize;
                if count1 != 0 {
                    dest -= count1;
                    cursor1 -= count1;
                    len1 -= count1 as usize;
                    a.copy_within(u(cursor1 + 1)..u(cursor1 + 1 + count1), u(dest + 1));
                    if len1 == 0 {
                        break 'outer;
                    }
                }
                a[u(dest)] = tmp[u(cursor2)];
                dest -= 1;
                cursor2 -= 1;
                len2 -= 1;
                if len2 == 1 {
                    break 'outer;
                }
                count2 = (len2 - gallop_left(a[u(cursor1)], tmp, 0, len2, len2 - 1, c)) as isize;
                if count2 != 0 {
                    dest -= count2;
                    cursor2 -= count2;
                    len2 -= count2 as usize;
                    let n = count2 as usize;
                    a[u(dest + 1)..u(dest + 1) + n].copy_from_slice(&tmp[u(cursor2 + 1)..u(cursor2 + 1) + n]);
                    if len2 <= 1 {
                        break 'outer;
                    }
                }
                a[u(dest)] = a[u(cursor1)];
                dest -= 1;
                cursor1 -= 1;
                len1 -= 1;
                if len1 == 0 {
                    break 'outer;
                }
                min_gallop -= 1;
                if !(count1 >= MIN_GALLOP || count2 >= MIN_GALLOP) {
                    break;
                }
            }
            min_gallop = min_gallop.max(0) + 2;
        }
        *gallop = min_gallop.max(1);
        if len2 == 1 {
            dest -= len1 as isize;
            cursor1 -= len1 as isize;
            a.copy_within(u(cursor1 + 1)..u(cursor1 + 1) + len1, u(dest + 1));
            a[u(dest)] = tmp[u(cursor2)];
        } else if len2 == 0 {
            return Err(Violation);
        } else {
            let start = u(dest) + 1 - len2;
            a[start..start + len2].copy_from_slice(&tmp[..len2]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stable sort under a consistent comparator, whatever the length.
    #[test]
    fn sorts_stably() {
        for n in [0usize, 1, 2, 5, 31, 32, 33, 64, 100, 257, 1000, 5000] {
            let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ n as u64;
            let keys: Vec<u64> = (0..n)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    state % 50
                })
                .collect();
            let mut idx: Vec<usize> = (0..n).collect();
            sort(&mut idx, &mut |a: &usize, b: &usize| keys[*a].cmp(&keys[*b])).unwrap();
            let mut expected: Vec<usize> = (0..n).collect();
            expected.sort_by_key(|i| keys[*i]);
            assert_eq!(idx, expected, "n = {n}");
        }
    }
}
