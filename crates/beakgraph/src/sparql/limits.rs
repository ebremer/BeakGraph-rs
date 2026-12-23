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
//! The workers of a split query (`parallel`) are watched as well, for a stop:
//! one that builds a join keeps the errors its reads give and goes on. The
//! steps a switch allows are counted on the thread that asks only.

use std::cell::{Cell, RefCell};

use spareval::CancellationToken;

use super::Cancellation;
use crate::Error;

/// Steps from one look at the switch to the next.
const LOOK: u32 = 64;

/// Steps a pattern copied counts for: the evaluator then plans each copy,
/// which no switch stops.
const COPIED: u64 = 400;

struct Watched {
    /// Thrown to stop.
    token: CancellationToken,
    /// The steps left, if they are limited, and the switch they are of.
    left: Option<(u64, Cancellation)>,
}

thread_local! {
    /// Steps until the next look.
    static UNTIL: Cell<u32> = const { Cell::new(0) };
    /// The switch of the evaluation on this thread.
    static WATCHED: RefCell<Option<Watched>> = const { RefCell::new(None) };
}

/// One term copied.
#[inline]
pub(super) fn step() {
    UNTIL.with(|until| match until.get() {
        0 => look(until),
        n => until.set(n - 1),
    });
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
            && let Some((left, _)) = &mut w.left
        {
            *left = left.saturating_sub(steps);
        }
    });
}

#[cold]
fn look(until: &Cell<u32>) {
    let stop = WATCHED.with(|w| {
        let mut watched = w.borrow_mut();
        let Some(w) = watched.as_mut() else {
            until.set(u32::MAX);
            return false;
        };
        until.set(LOOK - 1);
        if let Some((left, cancel)) = &mut w.left {
            *left = left.saturating_sub(u64::from(LOOK));
            if *left == 0 {
                cancel.spend();
            }
        }
        w.token.is_cancelled()
    });
    if stop {
        crate::remote::stop(Error::Query("The SPARQL operation has been cancelled".into()));
    }
}

/// Watches `cancel` on this thread until the guard is dropped.
pub(super) fn within(cancel: &Cancellation) -> Watching {
    watch(Watched { token: cancel.token(), left: cancel.steps().map(|steps| (steps, cancel.clone())) })
}

/// Watches `token` on this thread, a worker's, until the guard is dropped.
pub(super) fn within_worker(token: &CancellationToken) -> Watching {
    watch(Watched { token: token.clone(), left: None })
}

fn watch(watched: Watched) -> Watching {
    let before = WATCHED.with(|w| w.borrow_mut().replace(watched));
    UNTIL.with(|until| until.set(LOOK - 1));
    Watching(before)
}

/// Puts back what the thread watched before.
pub(super) struct Watching(Option<Watched>);

impl Drop for Watching {
    fn drop(&mut self) {
        let before = self.0.take();
        WATCHED.with(|w| *w.borrow_mut() = before);
        UNTIL.with(|until| until.set(0));
    }
}
