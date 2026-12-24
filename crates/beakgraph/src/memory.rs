//! What a query holds in memory, counted as it allocates, and bounded.
//!
//! A query holds what it builds until it ends: the solutions of a sort, a
//! group, a join or a `DISTINCT`, and their texts. Its time limit bounds that
//! only by how fast it builds, which is gigabytes a second on all threads. So
//! what it allocates is counted, whichever part of the engine asks, and a
//! query over its bound ([`Cancellation::with_memory`]) stops, as one over
//! its time does.
//!
//! - **The count** is the global allocator's: a binary that wants one wraps
//!   the allocator it has in [`Metered`]. Each thread adds up what it takes
//!   and gives back, and tells the meter of the query it works for every
//!   `GRAIN` of it; a query split among threads has one meter for all.
//! - **The bound.** An allocator may neither fail nor unwind without ending
//!   the process, so passing the bound only raises a flag, which the query
//!   looks at as it goes (`sparql::limits`). Until then it may go over, by
//!   what it takes from one look to the next: one growth of a table, at worst.
//! - **What it leaves out** is what the store keeps for the next query: its
//!   caches, which have bounds of their own, and what is read of it once. What
//!   a cache takes in is taken off the query that made it, and what it drops
//!   put on the one that made it do so, which mostly frees it in the same
//!   moment - or holds it on, and is then rightly counted for it.
//!
//! [`Cancellation::with_memory`]: ../sparql/struct.Cancellation.html#method.with_memory
#![cfg_attr(not(feature = "sparql"), allow(dead_code))]

use std::alloc::{GlobalAlloc, Layout};
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

/// An allocator that counts what each thread takes of it, for a bound on what
/// a query holds: the binary's global one, around the one it would have.
///
/// ```
/// use std::alloc::System;
/// use beakgraph::memory::{self, Metered};
///
/// #[global_allocator]
/// static ALLOCATOR: Metered<System> = Metered(System);
///
/// assert!(memory::is_metered());
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct Metered<A>(pub A);

/// Whether this binary's global allocator is a [`Metered`]: without one
/// nothing is counted, and no query stops at a bound on its memory.
pub fn is_metered() -> bool {
    let before = TAKEN.get();
    let some = std::hint::black_box(Box::new([0u8; 64]));
    let counted = TAKEN.get() != before;
    drop(some);
    counted
}

/// What an allocation takes besides its size: about what allocators round it
/// up by and keep beside it. A query's are mostly short texts and rows.
const BESIDE: isize = 16;

/// The bytes a thread takes, or gives back, before it tells its meter.
const GRAIN: usize = 64 << 10;

/// What the threads of one query hold together.
#[derive(Debug)]
pub(crate) struct Meter {
    held: AtomicIsize,
    most: isize,
    over: AtomicBool,
}

impl Meter {
    /// A meter of at most `most` bytes.
    pub(crate) fn new(most: u64) -> Arc<Meter> {
        let most = isize::try_from(most).unwrap_or(isize::MAX);
        Arc::new(Meter { held: AtomicIsize::new(0), most, over: AtomicBool::new(false) })
    }

    fn add(&self, bytes: isize) {
        let held = self.held.fetch_add(bytes, Ordering::Relaxed).wrapping_add(bytes);
        if held > self.most {
            self.over.store(true, Ordering::Relaxed);
        }
    }

    /// Whether more than the most was held, now or before.
    pub(crate) fn is_over(&self) -> bool {
        self.over.load(Ordering::Relaxed)
    }

    /// The most it allows, in bytes.
    pub(crate) fn most(&self) -> u64 {
        self.most as u64
    }
}

thread_local! {
    // The allocator uses the first three: none has a destructor or is made
    // lazily, so they are there for as long as the thread allocates.
    /// The bytes this thread took and did not give back.
    static TAKEN: Cell<isize> = const { Cell::new(0) };
    /// What [`TAKEN`] was when the meter was told last.
    static SENT: Cell<isize> = const { Cell::new(0) };
    /// The meter of what this thread works for: null, or the one [`HELD`] has.
    static METER: Cell<*const Meter> = const { Cell::new(std::ptr::null()) };
    /// Keeps the meter [`METER`] points to.
    static HELD: Held = const { Held(RefCell::new(None)) };
}

struct Held(RefCell<Option<Arc<Meter>>>);

impl Drop for Held {
    fn drop(&mut self) {
        METER.set(std::ptr::null());
    }
}

/// Adds to what this thread took. It neither allocates nor unwinds.
#[inline]
fn count(bytes: isize) {
    let taken = TAKEN.get().wrapping_add(bytes);
    TAKEN.set(taken);
    if taken.wrapping_sub(SENT.get()).unsigned_abs() >= GRAIN {
        tell(taken);
    }
}

#[cold]
fn tell(taken: isize) {
    let bytes = taken.wrapping_sub(SENT.replace(taken));
    // SAFETY: the pointer is null or that of the meter this thread's `HELD` keeps: `put` sets it null
    // before it lets a meter go, and so does the end of `HELD`; and no other thread sees either.
    #[allow(unsafe_code)]
    if let Some(meter) = unsafe { METER.get().as_ref() } {
        meter.add(bytes);
    }
}

/// Counts for `meter` what this thread takes from now on, and gives back the meter it was counted for.
fn put(meter: Option<Arc<Meter>>) -> Option<Arc<Meter>> {
    tell(TAKEN.get());
    let to = meter.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
    // A thread that ends has no `HELD`, and counts for none.
    HELD.try_with(|held| {
        METER.set(std::ptr::null());
        let before = held.0.replace(meter);
        METER.set(to);
        before
    })
    .unwrap_or(None)
}

/// Counts what this thread takes for a meter, until it is dropped.
pub(crate) struct Counting(Option<Arc<Meter>>);

impl Counting {
    pub(crate) fn on(meter: Arc<Meter>) -> Counting {
        Counting(put(Some(meter)))
    }
}

impl Drop for Counting {
    fn drop(&mut self) {
        put(self.0.take());
    }
}

/// Runs `f`, which makes what outlives the query - a table read of the store
/// once - counted for none.
pub(crate) fn uncounted<T>(f: impl FnOnce() -> T) -> T {
    struct Back(Option<Arc<Meter>>, isize);
    impl Drop for Back {
        fn drop(&mut self) {
            put(self.0.take());
            TAKEN.set(self.1);
            SENT.set(self.1);
        }
    }
    let _back = Back(put(None), TAKEN.get());
    f()
}

/// What `f` made, and the bytes this thread took for it and has not given back.
pub(crate) fn measured<T>(f: impl FnOnce() -> T) -> (T, u32) {
    let before = TAKEN.get();
    let made = f();
    (made, u32::try_from(TAKEN.get().wrapping_sub(before).max(0)).unwrap_or(u32::MAX))
}

/// `bytes` of what this thread counts for are a cache's from now on.
#[inline]
pub(crate) fn kept(bytes: usize) {
    count((bytes as isize).wrapping_neg());
}

/// `bytes` a cache kept are its own no more: this thread's, which is about to
/// drop them, or whoever's still has them.
#[inline]
pub(crate) fn dropped(bytes: usize) {
    count(bytes as isize);
}

// SAFETY: each call is the wrapped allocator's own, with what it was given; what is counted beside it
// neither allocates nor unwinds.
#[allow(unsafe_code)]
unsafe impl<A: GlobalAlloc> GlobalAlloc for Metered<A> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let made = unsafe { self.0.alloc(layout) };
        if !made.is_null() {
            count(layout.size() as isize + BESIDE);
        }
        made
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let made = unsafe { self.0.alloc_zeroed(layout) };
        if !made.is_null() {
            count(layout.size() as isize + BESIDE);
        }
        made
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { self.0.dealloc(ptr, layout) };
        count(-(layout.size() as isize + BESIDE));
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let made = unsafe { self.0.realloc(ptr, layout, size) };
        if !made.is_null() {
            count(size as isize - layout.size() as isize);
        }
        made
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[global_allocator]
    static ALLOCATOR: Metered<std::alloc::System> = Metered(std::alloc::System);

    const MB: usize = 1 << 20;

    fn held(meter: &Meter) -> isize {
        meter.held.load(Ordering::Relaxed)
    }

    /// Whether `bytes` are held, give or take what the threads have not told yet.
    fn about(meter: &Meter, bytes: usize) -> bool {
        held(meter).abs_diff(bytes as isize) < 8 * GRAIN
    }

    #[test]
    fn what_a_thread_takes_is_counted_while_it_works_for_a_meter() {
        assert!(is_metered());
        let meter = Meter::new(3 * MB as u64);
        let before = vec![1u8; 2 * MB];
        let counting = Counting::on(Arc::clone(&meter));
        let mut some = vec![1u8; 2 * MB];
        assert!(about(&meter, 2 * MB) && !meter.is_over(), "{}", held(&meter));
        some.reserve_exact(4 * MB);
        assert!(about(&meter, 6 * MB) && meter.is_over());
        drop(some);
        assert!(about(&meter, 0) && meter.is_over(), "over once is over");
        // Another's within it, and back.
        let inner = Meter::new(1);
        let more = {
            let _counting = Counting::on(Arc::clone(&inner));
            vec![1u8; MB]
        };
        assert!(about(&inner, MB) && about(&meter, 0));
        let lasting = uncounted(|| vec![1u8; 5 * MB]);
        assert!(about(&meter, 0), "{}", held(&meter));
        drop(counting);
        drop((before, more, lasting));
        assert!(about(&meter, 0) && about(&inner, MB), "nothing is counted after");
    }

    /// A meter goes with the thread that counts for it, and out of any order.
    #[test]
    fn a_meter_outlives_what_points_to_it() {
        std::thread::spawn(|| {
            let first = Counting::on(Meter::new(1));
            let second = Counting::on(Meter::new(1));
            drop(first);
            drop(vec![1u8; MB]);
            drop(second);
            drop(vec![1u8; MB]);
            std::mem::forget(Counting::on(Meter::new(1)));
            drop(vec![1u8; MB]);
        })
        .join()
        .unwrap();
    }

    /// The threads work is spread over count for the meter of the one that spreads it.
    #[cfg(feature = "sparql")]
    #[test]
    fn work_spread_over_threads_is_one_querys() {
        let cancel = crate::sparql::Cancellation::new().with_memory(6 * MB as u64);
        let of = |megabytes: usize| {
            let jobs: Vec<Box<dyn FnOnce() -> Vec<u8> + Send>> =
                (0..8).map(|_| Box::new(move || vec![1u8; megabytes * MB / 8]) as Box<dyn FnOnce() -> Vec<u8> + Send>).collect();
            let _watching = crate::sparql::limits::within(&cancel);
            crate::remote::caught(|| {
                let made = crate::par::run_all(4, jobs);
                (0..100).for_each(|_| crate::par::step());
                Ok(made.len())
            })
        };
        assert_eq!(of(4).unwrap(), 8);
        assert!(!cancel.is_over_memory());
        let why = of(8).unwrap_err().to_string();
        assert!(why.contains("more than the 6291456 bytes of memory"), "{why}");
        assert!(cancel.is_over_memory() && cancel.is_cancelled());
        // A thread the work is spread over stops too, and its stop is that of the one that waits.
        let cancel = crate::sparql::Cancellation::new().with_memory(1);
        let _watching = crate::sparql::limits::within(&cancel);
        let endless = || loop {
            std::hint::black_box(vec![1u8; MB]);
            crate::par::step();
        };
        let jobs: Vec<Box<dyn FnOnce() + Send>> = vec![Box::new(endless), Box::new(endless)];
        let why = crate::remote::caught(|| Ok(crate::par::run_all(2, jobs))).unwrap_err().to_string();
        assert!(why.contains("bytes of memory"), "{why}");
    }

    /// What a cache holds is its own; what it lets go is counted for who holds it still.
    #[test]
    fn what_a_cache_keeps_is_no_querys() {
        let cache: crate::cache::Cache<u64, Arc<[u8]>> = crate::cache::Cache::new(64);
        let made = || Ok::<Arc<[u8]>, ()>(vec![1u8; MB / 8].into());
        let meter = Meter::new(u64::MAX);
        let _counting = Counting::on(Arc::clone(&meter));
        for i in 0..1000 {
            cache.get_or_try(&i, |_| 1, made).unwrap();
        }
        assert!(about(&meter, 0), "{}", held(&meter));
        // Held here too, all but the last few after the cache let them go.
        let mine: Vec<_> = (2000..2200).map(|i| cache.get_or_try(&i, |_| 1, made).unwrap()).collect();
        let (all, cached) = (200 * MB / 8, 64 * MB / 8);
        assert!((all - cached - MB..all).contains(&(held(&meter) as usize)), "{}", held(&meter));
        cache.clear();
        assert!(about(&meter, all), "{}", held(&meter));
        drop(mine);
        assert!(about(&meter, 0), "{}", held(&meter));
    }
}
