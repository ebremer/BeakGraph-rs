//! Work spread over threads, on the standard library's scoped threads.
//!
//! What a writer makes in parallel is what it makes on one thread, byte for
//! byte: the merge sort here makes the sequential sort's merges, in parallel
//! where they are independent, so its result is the same even for a
//! comparison that is not a total order; the other helpers keep the order of
//! their inputs.

use std::hash::{BuildHasherDefault, Hasher};

/// The threads a build uses when it is asked for `requested`: all the
/// processors for 0.
pub fn threads(requested: usize) -> usize {
    if requested > 0 { requested } else { std::thread::available_parallelism().map_or(1, |n| n.get()) }
}

/// What a thread's work runs under, for the threads it is spread over: the
/// limits of the query it is part of, if it is part of one, and whether a
/// read that fails is caught.
#[derive(Clone)]
pub(crate) struct Here {
    catching: bool,
    #[cfg(feature = "sparql")]
    watched: Option<crate::sparql::limits::Here>,
}

impl Here {
    /// What this thread runs under.
    pub(crate) fn now() -> Here {
        Here {
            catching: crate::remote::is_catching(),
            #[cfg(feature = "sparql")]
            watched: crate::sparql::limits::here(),
        }
    }

    /// Runs `f`, on another thread, under the same: its panics given back,
    /// those of a query stopped and of a read that failed too, to be raised
    /// again where its result is waited for.
    pub(crate) fn run<T>(&self, f: impl FnOnce() -> T) -> std::thread::Result<T> {
        #[cfg(feature = "sparql")]
        let _watching = self.watched.as_ref().map(crate::sparql::limits::Here::within);
        crate::remote::given_back(self.catching, f)
    }
}

/// A step of long work that is not the evaluator's, such as an answer's
/// writing: a query past its limits stops there.
#[inline]
pub(crate) fn step() {
    #[cfg(feature = "sparql")]
    crate::sparql::limits::step();
}

/// Runs `a` and `b`, on two threads when `threads` allows.
pub(crate) fn join<A, B, RA, RB>(threads: usize, a: A, b: B) -> (RA, RB)
where
    A: FnOnce() -> RA + Send,
    B: FnOnce() -> RB + Send,
    RA: Send,
    RB: Send,
{
    if threads <= 1 {
        return (a(), b());
    }
    std::thread::scope(|s| {
        let hb = s.spawn(b);
        let ra = a();
        (ra, hb.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
    })
}

/// Runs each of `jobs` once, on up to `threads` threads, and gives back their
/// results in the order of the jobs. They run under what this thread does
/// ([`Here`]); one that panics is the last begun, and its panic this thread's.
pub(crate) fn run_all<R: Send>(threads: usize, jobs: Vec<Box<dyn FnOnce() -> R + Send + '_>>) -> Vec<R> {
    run_all_on(threads, std::thread::Builder::new, jobs)
}

/// [`run_all`], each thread as `builder` makes it.
pub(crate) fn run_all_on<R: Send>(
    threads: usize,
    builder: impl Fn() -> std::thread::Builder,
    jobs: Vec<Box<dyn FnOnce() -> R + Send + '_>>,
) -> Vec<R> {
    if threads <= 1 || jobs.len() <= 1 {
        return jobs.into_iter().map(|job| job()).collect();
    }
    let n = jobs.len();
    let queue = std::sync::Mutex::new(jobs.into_iter().enumerate().collect::<Vec<_>>().into_iter());
    let results: Vec<std::sync::Mutex<Option<std::thread::Result<R>>>> = (0..n).map(|_| std::sync::Mutex::new(None)).collect();
    let (here, failed) = (Here::now(), std::sync::atomic::AtomicBool::new(false));
    let work = || {
        loop {
            let next = queue.lock().unwrap_or_else(|e| e.into_inner()).next();
            let Some((i, job)) = next.filter(|_| !failed.load(std::sync::atomic::Ordering::Relaxed)) else { break };
            let r = here.run(job);
            failed.fetch_or(r.is_err(), std::sync::atomic::Ordering::Relaxed);
            *results[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        }
    };
    std::thread::scope(|s| {
        let made = (0..threads.min(n)).take_while(|_| builder().spawn_scoped(s, work).is_ok()).count();
        if made == 0 {
            work(); // no thread to be had but this one
        }
    });
    let results: Vec<_> = results.into_iter().map(|r| r.into_inner().unwrap_or_else(|e| e.into_inner())).collect();
    if failed.into_inner() {
        let payload = results.into_iter().flatten().find_map(std::thread::Result::err).expect("one failed");
        std::panic::resume_unwind(payload);
    }
    results.into_iter().map(|r| r.and_then(std::thread::Result::ok).expect("each job ran")).collect()
}

/// `f` over each of `items`, in order, on up to `threads` threads.
pub(crate) fn map<T: Sync, U: Send>(threads: usize, items: &[T], f: impl Fn(&T) -> U + Sync) -> Vec<U> {
    if threads <= 1 || items.len() < 2048 {
        return items.iter().map(f).collect();
    }
    let per = items.len().div_ceil(threads);
    let f = &f;
    let parts: Vec<Vec<U>> = std::thread::scope(|s| {
        let handles: Vec<_> = items.chunks(per).map(|chunk| s.spawn(move || chunk.iter().map(f).collect::<Vec<U>>())).collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    });
    let mut out = Vec::with_capacity(items.len());
    parts.into_iter().for_each(|p| out.extend(p));
    out
}

/// Merges the sorted runs `src[..mid]` and `src[mid..]` into `dst`, stably:
/// an item of the right run goes first only if it is less.
fn merge_into<T: Copy>(src: &[T], mid: usize, dst: &mut [T], less: &impl Fn(&T, &T) -> bool) {
    let (end, mut i, mut j, mut k) = (src.len(), 0, mid, 0);
    while i < mid && j < end {
        if less(&src[j], &src[i]) {
            dst[k] = src[j];
            j += 1;
        } else {
            dst[k] = src[i];
            i += 1;
        }
        k += 1;
    }
    dst[k..k + mid - i].copy_from_slice(&src[i..mid]);
    k += mid - i;
    dst[k..k + end - j].copy_from_slice(&src[j..end]);
}

/// One bottom-up pass at `width` over `src` into `dst`: each segment of
/// `2 * width` items, its two halves merged.
fn pass<T: Copy + Send + Sync>(src: &[T], dst: &mut [T], width: usize, threads: usize, less: &(impl Fn(&T, &T) -> bool + Sync)) {
    let segment = 2 * width;
    let merge = |s: &[T], d: &mut [T]| merge_into(s, width.min(s.len()), d, less);
    let segments = src.len().div_ceil(segment);
    if threads <= 1 || segments <= 1 {
        src.chunks(segment).zip(dst.chunks_mut(segment)).for_each(|(s, d)| merge(s, d));
        return;
    }
    // Whole segments to each thread.
    let per = segments.div_ceil(threads) * segment;
    std::thread::scope(|scope| {
        for (s, d) in src.chunks(per).zip(dst.chunks_mut(per)) {
            scope.spawn(move || s.chunks(segment).zip(d.chunks_mut(segment)).for_each(|(s, d)| merge(s, d)));
        }
    });
}

/// A stable bottom-up merge sort of `items` by `less`, which need not be an
/// order: the merges are those of a sort on one thread, widths 1, 2, 4, ...,
/// each segment's halves merged as one thread merges them, so the result is
/// that sort's for every `threads`. Blocks of a power of two items are sorted
/// apart first (the passes below their size never cross them), then each pass
/// above merges its segments in parallel.
pub(crate) fn merge_sort<T: Copy + Send + Sync>(items: &mut Vec<T>, threads: usize, less: &(impl Fn(&T, &T) -> bool + Sync)) {
    let n = items.len();
    if n < 2 {
        return;
    }
    let mut scratch = items.clone();
    let mut width = 1;
    if threads > 1 && n >= 8192 {
        // Blocks small enough that there are several a thread.
        let mut block = 2;
        while block * threads * 4 < n {
            block *= 2;
        }
        let passes = block.trailing_zeros();
        let per = n.div_ceil(threads).div_ceil(block) * block;
        std::thread::scope(|scope| {
            for (a, b) in items.chunks_mut(per).zip(scratch.chunks_mut(per)) {
                scope.spawn(move || {
                    for (a, b) in a.chunks_mut(block).zip(b.chunks_mut(block)) {
                        let mut w = 1;
                        for p in 0..passes {
                            if p % 2 == 0 {
                                pass(a, b, w, 1, less);
                            } else {
                                pass(b, a, w, 1, less);
                            }
                            w *= 2;
                        }
                    }
                });
            }
        });
        if passes % 2 == 1 {
            std::mem::swap(items, &mut scratch);
        }
        width = block;
    }
    while width < n {
        pass(items, &mut scratch, width, threads, less);
        std::mem::swap(items, &mut scratch);
        width *= 2;
    }
}

/// Sorts `items`, whose order is total and whose equal items are the same,
/// so that any sort gives one result: in pieces on up to `threads` threads,
/// then merged.
pub(crate) fn sort_unstable<T: Copy + Ord + Send + Sync>(items: &mut Vec<T>, threads: usize) {
    let n = items.len();
    if threads <= 1 || n < 65536 {
        items.sort_unstable();
        return;
    }
    // Runs of a power of two, so that the merges above are a merge sort's.
    let mut run = 1;
    while run * threads < n {
        run *= 2;
    }
    std::thread::scope(|scope| {
        for chunk in items.chunks_mut(run) {
            scope.spawn(move || chunk.sort_unstable());
        }
    });
    let mut scratch = items.clone();
    let mut width = run;
    while width < n {
        pass(items, &mut scratch, width, threads, &|a: &T, b: &T| a < b);
        std::mem::swap(items, &mut scratch);
        width *= 2;
    }
}

/// The comparison `cmp` as the "less than" the sorts here take.
#[cfg(test)]
pub(crate) fn less_of<T>(cmp: impl Fn(&T, &T) -> std::cmp::Ordering) -> impl Fn(&T, &T) -> bool {
    move |a, b| cmp(a, b) == std::cmp::Ordering::Less
}

/// A fast hash for the writer's own tables (FxHash's: a word at a time,
/// rotate, xor, multiply). Not proof against chosen collisions, which a
/// build of a store does not need to be.
#[derive(Default, Clone, Copy)]
pub(crate) struct FastHasher(u64);

const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl FastHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for &word in words {
            self.add(u64::from_le_bytes(word));
        }
        if !rest.is_empty() {
            let mut word = [0u8; 8];
            word[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(i as u64);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

/// [`FastHasher`] for `HashMap`s.
pub(crate) type FastBuild = BuildHasherDefault<FastHasher>;

#[cfg(test)]
mod tests {
    use super::*;

    /// The merge sort on one thread, as the writer has always made it.
    fn sequential(items: &mut Vec<u32>, less: &impl Fn(&u32, &u32) -> bool) {
        let n = items.len();
        let mut scratch = items.clone();
        let mut width = 1;
        while width < n {
            for start in (0..n).step_by(2 * width) {
                let (mid, end) = ((start + width).min(n), (start + 2 * width).min(n));
                merge_into(&items[start..end], mid - start, &mut scratch[start..end], less);
            }
            std::mem::swap(items, &mut scratch);
            width *= 2;
        }
    }

    #[test]
    fn the_parallel_sort_is_the_sequential_one_even_without_an_order() {
        // Rock, paper, scissors: no order, so only the same merges give the same result.
        let beats = |a: &u32, b: &u32| match (a % 3, b % 3) {
            (x, y) if x == y => a < b,
            (0, 1) | (1, 2) | (2, 0) => true,
            _ => false,
        };
        for n in [0usize, 1, 2, 3, 100, 8191, 8192, 8193, 50_000, 100_003] {
            let input: Vec<u32> = (0..n as u32).map(|i| i.wrapping_mul(2_654_435_761) % 1_000_003).collect();
            let mut expected = input.clone();
            sequential(&mut expected, &beats);
            for threads in [1, 2, 3, 8] {
                let mut got = input.clone();
                merge_sort(&mut got, threads, &beats);
                assert_eq!(got, expected, "n {n}, {threads} threads");
            }
        }
    }

    #[test]
    fn tuples_sort_as_on_one_thread() {
        let input: Vec<[u64; 2]> = (0..200_000u64).map(|i| [i.wrapping_mul(0x9e37_79b9) % 997, i % 13]).collect();
        let mut expected = input.clone();
        expected.sort_unstable();
        for threads in [2, 5, 8] {
            let mut got = input.clone();
            sort_unstable(&mut got, threads);
            assert_eq!(got, expected);
        }
    }

    #[test]
    fn maps_and_jobs_keep_their_order() {
        let items: Vec<u32> = (0..10_000).collect();
        assert_eq!(map(4, &items, |x| x * 2), items.iter().map(|x| x * 2).collect::<Vec<_>>());
        let jobs: Vec<Box<dyn FnOnce() -> usize + Send>> =
            (0..9usize).map(|i| Box::new(move || i * i) as Box<dyn FnOnce() -> usize + Send>).collect();
        assert_eq!(run_all(3, jobs), (0..9).map(|i| i * i).collect::<Vec<_>>());
    }
}
