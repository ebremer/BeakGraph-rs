//! Stopping an evaluation that computes past its time, or past how much it
//! may build.
//!
//! `spareval` looks at its cancellation token where it reads a quad, so a
//! query that computes without reading - a product of `VALUES` blocks, a join
//! built between two reads - runs on after its switch is thrown, for hours,
//! and an `ORDER BY` over it holds every solution. But each solution it builds
//! is made of copies of the nodes it binds. So a copy of a [`Node`](super::Node)
//! is a step: every [`LOOK`] steps the thread's switch is looked at, and once
//! it is thrown, or the steps it allows are used up, the copy unwinds to the
//! nearest [`caught`](crate::remote::caught), as a read that fails does, which
//! gives an error. A thread evaluating under no switch counts and does nothing.
//!
//! Planning is counted too. It reads a query's patterns over and over, some
//! of them twice as often for each pattern around them, and it copies them:
//! `GRAPH ?g { P }` may be made into `P` in each named graph, of which a store
//! of a slide has thousands, so that a few in one another are more patterns
//! than memory holds. So a pattern visited is a step, and one copied is
//! [`COPIED`] of them.
//!
//! A term's text is copied too, where an expression reads it and where its
//! result is bound: `BIND(CONCAT(?a, ?a) AS ?b)`, and `?c` of `?b` so, double
//! it each time, 64 GB after thirty. So a long one is a step for each
//! [`EACH`] bytes of it, and one a query makes is no longer than a store holds
//! ([`LONGEST`]).
//!
//! The workers of a split query (`parallel`) are watched as well, for a stop:
//! one that builds a join keeps the errors its reads give and goes on. So is
//! any other thread a query's work is spread over ([`Here`]). The steps a
//! switch allows are counted on the thread that asks only; the check it may
//! have ([`Cancellation::with_check`]) is asked on each, and what each takes is
//! counted for the bound on the query's memory ([`Cancellation::with_memory`]).

use std::cell::{Cell, RefCell};

use spareval::CancellationToken;

use super::Cancellation;
use crate::Error;
use crate::memory::{Counting, Meter};

/// Steps from one look at the switch to the next.
const LOOK: u32 = 64;

/// Steps a pattern copied counts for: the evaluator then plans each copy,
/// which no switch stops.
const COPIED: u64 = 400;

/// Bytes of text copied that count for a step.
const EACH: usize = 64;

/// The longest text a query may make: what a term of a store may take
/// (`bits::fcd::MAX_FRAGMENT_BYTES`), so that no longer one could be stored.
const LONGEST: usize = 256 << 20;

#[derive(Clone)]
struct Watched {
    /// Thrown to stop.
    token: CancellationToken,
    /// The switch, if it has more to ask than whether it was thrown.
    switch: Option<Cancellation>,
    /// The steps left, if they are limited.
    left: Option<u64>,
}

thread_local! {
    /// Steps until the next look.
    static UNTIL: Cell<u32> = const { Cell::new(0) };
    /// The switch of the evaluation on this thread.
    static WATCHED: RefCell<Option<Watched>> = const { RefCell::new(None) };
}

/// One term copied.
#[inline]
pub(crate) fn step() {
    UNTIL.with(|until| match until.get() {
        0 => look(until),
        n => until.set(n - 1),
    });
}

/// `bytes` of a term's text copied.
#[inline]
pub(super) fn text(bytes: usize) {
    if bytes >= EACH {
        long(bytes / EACH);
    }
}

fn long(steps: usize) {
    UNTIL.with(|until| {
        if let Some(left) = u32::try_from(steps).ok().and_then(|n| until.get().checked_sub(n)) {
            until.set(left);
        } else {
            spend(steps as u64);
            look(until);
        }
    });
}

/// A text of `bytes` bytes made, or as much of one: past [`LONGEST`] the
/// evaluation stops.
#[inline]
pub(super) fn made(bytes: usize) {
    if bytes > LONGEST {
        crate::remote::stop(Error::Query(format!("a text of {bytes} bytes, more than the {LONGEST} a term may take")));
    }
}

/// Looks at the switch at once: between two parts of the work that take no
/// steps, each of which may take as much memory again as is held, such as a
/// query that holds the groups it found being copied.
pub(super) fn now() {
    UNTIL.with(look);
}

/// `patterns` patterns about to be copied, each `times` times.
pub(super) fn copying(patterns: usize, times: usize) {
    spend((patterns as u64).saturating_mul(times as u64).saturating_mul(COPIED));
    UNTIL.with(look);
}

/// Takes `steps` from what the switch on this thread allows.
fn spend(steps: u64) {
    WATCHED.with(|w| {
        if let Some(w) = w.borrow_mut().as_mut()
            && let Some(left) = &mut w.left
        {
            *left = left.saturating_sub(steps);
        }
    });
}

#[cold]
fn look(until: &Cell<u32>) {
    let stopped = WATCHED.with(|w| {
        let mut watched = w.borrow_mut();
        let Some(w) = watched.as_mut() else {
            until.set(u32::MAX);
            return None;
        };
        until.set(LOOK - 1);
        if let Some(left) = &mut w.left {
            *left = left.saturating_sub(u64::from(LOOK));
        }
        if let Some(switch) = &w.switch
            && !w.token.is_cancelled()
        {
            if w.left == Some(0) {
                switch.spend();
            } else if switch.check() {
                switch.cancel();
            }
        }
        w.token.is_cancelled().then(|| match w.switch.as_ref().filter(|s| s.is_over_memory()).and_then(Cancellation::meter) {
            Some(meter) => Error::Query(format!("The query held more than the {} bytes of memory it may", meter.most())),
            None => Error::Query("The SPARQL operation has been cancelled".into()),
        })
    });
    if let Some(why) = stopped {
        crate::remote::stop(why);
    }
}

/// Watches `cancel` on this thread until the guard is dropped.
pub(crate) fn within(cancel: &Cancellation) -> Watching {
    let left = cancel.steps();
    let switch = (left.is_some() || cancel.checks()).then(|| cancel.clone());
    watch(Watched { token: cancel.token(), switch, left }, cancel.meter())
}

/// Watches `token` on this thread, a worker's, until the guard is dropped;
/// `cancel` is the query's switch, which throws it.
pub(super) fn within_worker(token: &CancellationToken, cancel: Option<&Cancellation>) -> Watching {
    watch(
        Watched { token: token.clone(), switch: cancel.filter(|c| c.checks()).cloned(), left: None },
        cancel.and_then(Cancellation::meter),
    )
}

fn watch(watched: Watched, meter: Option<&std::sync::Arc<Meter>>) -> Watching {
    let before = WATCHED.with(|w| w.borrow_mut().replace(watched));
    UNTIL.with(|until| until.set(LOOK - 1));
    Watching(before, meter.cloned().map(Counting::on))
}

/// What this thread watches, for the threads its work is spread over; the
/// steps they take are not counted.
#[derive(Clone)]
pub(crate) struct Here(Watched);

/// What this thread watches, if it watches anything.
pub(crate) fn here() -> Option<Here> {
    WATCHED.with(|w| w.borrow().as_ref().map(|w| Here(Watched { left: None, ..w.clone() })))
}

impl Here {
    /// Watches the same on this thread until the guard is dropped.
    pub(crate) fn within(&self) -> Watching {
        watch(self.0.clone(), self.0.switch.as_ref().and_then(Cancellation::meter))
    }
}

/// Puts back what the thread watched before, and what its memory was counted for.
pub(crate) struct Watching(Option<Watched>, #[allow(dead_code)] Option<Counting>);

impl Drop for Watching {
    fn drop(&mut self) {
        let before = self.0.take();
        WATCHED.with(|w| *w.borrow_mut() = before);
        UNTIL.with(|until| until.set(0));
    }
}
