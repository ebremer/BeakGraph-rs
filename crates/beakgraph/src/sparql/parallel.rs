//! A query evaluated in parts, on several threads, its rows in the order one
//! thread gives them.
//!
//! Jena evaluates a query on the thread that asked it. A query whose rows
//! all come from its first triple pattern - each of that pattern's rows run
//! through the rest once, in turn: a sequence of lookups, filters, `BIND`s,
//! the left of a `MINUS` - is split at that pattern: its rows are cut into as
//! many consecutive runs as there are workers, and each worker evaluates the
//! whole query over its run alone, with a dataset and an evaluator of its
//! own (`spareval` is single-threaded). The runs' rows, put one after the
//! other, are the rows one thread gives, in their order; a `DISTINCT` at the
//! top keeps the first of equal rows across the runs, an `OFFSET` there is
//! taken of them all. Where the answer is sorted after (a top
//! `ORDER BY`, which breaks every tie), the order of the rows does not
//! matter, and a hash join or an `OPTIONAL` the first pattern is under is
//! split at it too.
//!
//! Not split: a query with an aggregate, a `UNION` or a `GRAPH` above its
//! first pattern, a `REDUCED`, a `LIMIT` (one thread stops at its last row:
//! OKN's `federation/articles-about-abdominal-cell-types`, 0.44 s, took 1.3 s
//! split); a query read by a fast path, the spatial index,
//! sequence patterns or escaped terms, whose evaluation keeps what was worked
//! out once; a query whose first pattern has too few rows to share. An
//! answer not sorted after is gathered whole, workers' runs held until they
//! are joined: past [`ROWS`] in all it is left to one thread, as it was.
//!
//! A `GROUP BY` that runs once, nothing set before it ([`group`]), takes its
//! rows from workers the same way - the first pattern of what it groups cut
//! into runs, each evaluated on its own - but streamed: the runs are taken in
//! their order, a few ahead, and fed to `spareval`'s own group on the thread
//! that asked, so that every aggregate - a total of doubles, a `SAMPLE`, a
//! `GROUP_CONCAT` - sees the rows one thread gives, in their order, and the
//! groups come in the order its map holds them. Its answer is a `VALUES`.
//!
//! Where the answer is written within the call ([`stream`], for
//! `BeakGraph::evaluate_then`), a query split whole is streamed the same way,
//! not gathered: its rows written as the runs come, in their order, however
//! many there are.

use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use oxrdf as ox;
use spareval::{
    QueryDatasetSpecification, QueryEvaluationError, QueryResults, QuerySolution, QuerySolutionIter, QueryableDataset, ServiceHandler,
};
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, GraphPattern, QueryDataset};
use spargebra::term::{GroundTerm, NamedNodePattern, TermPattern, TriplePattern, Variable};

use super::{Dataset, Node, QueryOptions, Recipe, functions, query_error, temporal, walk};
use crate::index::Bound;
use crate::{BeakGraph, Result};

/// The predicate a worker asks its run of the pattern the query was split at by.
pub(super) const PART: &str = "urn:x-beakgraph:part";
/// The rows of the first pattern each worker is given at the least.
const ROWS_EACH: usize = 32;
/// The workers a query is split among at the most: the endpoint answers several at a time.
const WORKERS: usize = 16;
/// The rows the workers may hold in all, for an answer not sorted after,
/// before the query is left to one thread.
const ROWS: usize = 2_000_000;

/// A worker's run of the pattern the query was split at: from `start`, `len`
/// of the rows of the pattern with `predicate`.
pub(super) struct Part {
    pub(super) predicate: Node,
    pub(super) start: usize,
    pub(super) len: usize,
}

/// A range the dataset narrows a predicate's objects to (`range`), by the predicate's id.
#[derive(Clone, Copy)]
enum Ranged {
    Object(u64, Bound),
    Predicate(u64, Bound),
}

/// The answer of `query`, planned over `dataset` by `recipe`, from workers;
/// `None` when it is not split, or not taken from them (see the module's
/// documentation). `sorted`: its top `ORDER BY` was taken out, to sort it after.
pub(super) fn run<'a>(
    bg: &'a BeakGraph,
    query: &Query,
    dataset: &Dataset<'a>,
    recipe: &Recipe,
    options: &QueryOptions,
    sorted: bool,
) -> Option<Result<QueryResults<'a>>> {
    let state = &dataset.state;
    if options.plain
        || options.one_thread
        || recipe.sequences
        || !state.escaped.is_empty()
        || !state.spatial.borrow().is_empty()
        || state.seq.is_some()
        || !state.patterns.borrow().is_empty()
    {
        return None;
    }
    let threads = crate::par::threads(0).min(WORKERS);
    if threads < 2 {
        return None;
    }
    let ranges = state
        .ranges
        .borrow()
        .iter()
        .map(|(node, bound)| match node {
            Node::Object(id) => Some(Ranged::Object(*id, *bound)),
            Node::Predicate(id) => Some(Ranged::Predicate(*id, *bound)),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    // The top: an OFFSET, a DISTINCT, taken of all the runs.
    let mut split = query.clone();
    let Query::Select { pattern, .. } = &mut split else { return None };
    let mut p = pattern;
    let mut offset = 0;
    if let GraphPattern::Slice { inner, start, length } = p {
        // One thread stops at a LIMIT's last row; the workers would each read on to it.
        if length.is_some() {
            return None;
        }
        offset = std::mem::take(start);
        p = inner;
    }
    let distinct = match p {
        GraphPattern::Distinct { inner } => {
            p = inner;
            true
        }
        GraphPattern::Reduced { .. } => return None,
        _ => false,
    };
    let mut set = Vec::new();
    let first = first_triple(p, sorted, &mut set)?;
    let NamedNodePattern::NamedNode(predicate) = first.predicate.clone() else { return None };
    let rows = rows_of(dataset, first, &predicate, &set)?;
    let shared = shared_rows(dataset, &predicate, rows)?;
    let workers = threads.min(rows / ROWS_EACH);
    if workers < 2 {
        return None;
    }
    first.predicate = NamedNodePattern::NamedNode(ox::NamedNode::new_unchecked(PART));
    let each = rows.div_ceil(workers);
    let budget = if sorted { usize::MAX } else { ROWS / workers };
    let over = AtomicBool::new(false);
    let (split, ranges, over, shared) = (&split, &ranges, &over, shared.as_ref());
    type Job<'j> = Box<dyn FnOnce() -> Result<Option<Run>> + Send + 'j>;
    let jobs: Vec<Job<'_>> = (0..workers)
        .map(|i| {
            let predicate = predicate.clone();
            Box::new(move || worker(bg, split, options, recipe, ranges, &predicate, i * each, each, budget, over, shared)) as Job<'_>
        })
        .collect();
    let mut variables = None;
    let mut solutions = Vec::new();
    for run in crate::par::run_all(workers, jobs) {
        match run {
            Err(e) => return Some(Err(e)),
            // Past the rows it may hold: one thread, as before.
            Ok(None) => return None,
            Ok(Some((vars, rows))) => {
                variables.get_or_insert(vars);
                solutions.extend(rows);
            }
        }
    }
    let variables = variables?;
    if distinct {
        let mut seen = std::collections::HashSet::new();
        solutions.retain(|s| seen.insert(s.values().to_vec()));
    }
    let solutions = solutions.into_iter().skip(offset).map(Ok);
    Some(Ok(QueryResults::Solutions(QuerySolutionIter::new(variables, solutions))))
}

/// The service a group takes the workers' rows by ([`group`]).
const ROWS_SERVICE: &str = "urn:x-beakgraph:rows";
/// The rows of the first pattern below which a group is run here first, for
/// a while ([`Trial`]), before it is split: few, but each may lead to many
/// (OKN's sockg groups start from 3,863 units; `sawgraph/samples_longchain_biota`
/// from 15 PFAS, 334,296 observations of them).
const GROUP_ROWS: usize = 256;

/// A group's pattern run here for a while, where its first pattern has few rows ([`GROUP_ROWS`]).
pub(super) enum Trial {
    /// It got through its rows: the group over them, to run here.
    Rows(GraphPattern),
    /// It did not within the while: its rows many, the group split, a run each row of the first pattern.
    Slow,
    /// Its rows are none a `VALUES` holds: it runs here.
    Unheld,
}
/// The runs a group's first pattern is cut into, a worker: short runs keep
/// the workers busy while the group takes them in order (a worker reaches its
/// run in the index).
const RUNS_EACH: usize = 64;
/// The chunks of a group's rows that may wait, a worker: its rows are few
/// values each, the variables it reads.
const GROUP_WAITING_EACH: usize = if cfg!(test) { 1 } else { 64 };
/// The runs a worker may be ahead of the one the group takes rows from, a worker.
const AHEAD: usize = 4;
/// The rows a worker hands over at a time (a few in the unit tests, to wait often).
const CHUNK: usize = if cfg!(test) { 3 } else { 4_096 };
/// The chunks of rows that may wait to be taken, a worker: a worker ahead of
/// the run being taken waits past them (the one on that run never does).
const WAITING_EACH: usize = if cfg!(test) { 1 } else { 16 };
/// The runs a streamed query is cut into, a worker: many, each well within the
/// chunks that may wait - its rows may come from a few runs alone, those of
/// the values a filter keeps - so that every worker finishes runs ahead of the
/// one written (a worker reaches its run in the index, not row by row).
const STREAM_RUNS_EACH: usize = 1024;
/// The bytes of rows a worker of a stream writes before it hands them over.
const JSON_CHUNK: usize = if cfg!(test) { 64 } else { 1 << 18 };

/// What the workers of a group or a stream share with the thread that takes
/// their rows: the next run to take, the run it is at and the chunks waiting
/// for it, and whether it stopped.
struct Shared {
    next: AtomicUsize,
    /// The run the rows are taken from, and the chunks sent and not yet taken.
    at: Mutex<(usize, usize)>,
    moved: Condvar,
    stop: AtomicBool,
    /// The chunks that may wait.
    waiting: usize,
}

impl Shared {
    /// For `threads` workers, each of whose chunks may wait `waiting_each`.
    fn new(threads: usize, waiting_each: usize) -> Arc<Self> {
        Arc::new(Shared {
            next: AtomicUsize::new(0),
            at: Mutex::new((0, 0)),
            moved: Condvar::new(),
            stop: AtomicBool::new(false),
            waiting: waiting_each * threads,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (usize, usize)> {
        self.at.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until `run`'s worker may send a chunk, and counts it; `false` once stopped.
    fn may_send(&self, run: usize) -> bool {
        let mut at = self.lock();
        while run != at.0 && at.1 >= self.waiting && !self.stop.load(Ordering::Relaxed) {
            at = self.moved.wait(at).unwrap_or_else(|e| e.into_inner());
        }
        at.1 += 1;
        !self.stop.load(Ordering::Relaxed)
    }
}

/// A chunk of a run, or its failure; `true` once the run is done.
type Chunk<P> = (usize, std::result::Result<P, QueryEvaluationError>, bool);

/// What a worker gathers rows into before it hands them over.
trait Payload: Default + Send + 'static {
    fn add(&mut self, row: QuerySolution);
    /// Whether it is to be handed over.
    fn full(&self) -> bool;
}

impl Payload for Vec<QuerySolution> {
    fn add(&mut self, row: QuerySolution) {
        self.push(row);
    }

    fn full(&self) -> bool {
        self.len() >= CHUNK
    }
}

/// Rows written as the JSON results format writes them, a comma between
/// two, and how many: written by the worker that found them.
#[derive(Default)]
pub(super) struct JsonRows {
    bytes: Vec<u8>,
    rows: u64,
}

impl Payload for JsonRows {
    fn add(&mut self, row: QuerySolution) {
        if self.rows > 0 {
            self.bytes.push(b',');
        }
        let values: Vec<(&ox::Variable, &ox::Term)> = row.iter().collect();
        super::results::json_row(&mut self.bytes, &values);
        self.rows += 1;
    }

    fn full(&self) -> bool {
        self.bytes.len() >= JSON_CHUNK
    }
}

/// The workers' chunks, run after run in the runs' order.
struct InOrder<P> {
    from: Receiver<Chunk<P>>,
    shared: Arc<Shared>,
    runs: usize,
    at: usize,
    waiting: BTreeMap<usize, (VecDeque<P>, bool)>,
}

impl<P> InOrder<P> {
    fn new(from: Receiver<Chunk<P>>, shared: Arc<Shared>, runs: usize) -> Self {
        InOrder { from, shared, runs, at: 0, waiting: BTreeMap::new() }
    }

    /// The next chunk, in order; `None` after the last run's last.
    fn next_chunk(&mut self) -> Option<std::result::Result<P, QueryEvaluationError>> {
        loop {
            if self.at == self.runs {
                return None;
            }
            let (chunks, done) = self.waiting.entry(self.at).or_default();
            if let Some(chunk) = chunks.pop_front() {
                self.shared.lock().1 -= 1;
                self.shared.moved.notify_all();
                return Some(Ok(chunk));
            }
            if *done {
                self.waiting.remove(&self.at);
                self.at += 1;
                self.shared.lock().0 = self.at;
                self.shared.moved.notify_all();
                continue;
            }
            match self.from.recv() {
                Ok((run, Ok(chunk), done)) => {
                    let (chunks, finished) = self.waiting.entry(run).or_default();
                    chunks.push_back(chunk);
                    *finished |= done;
                }
                Ok((_, Err(e), _)) => return Some(Err(e)),
                Err(_) => return Some(Err(QueryEvaluationError::Service("a worker stopped".into()))),
            }
        }
    }
}

impl<P> Drop for InOrder<P> {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.moved.notify_all();
    }
}

/// The workers' rows, one after the other.
struct RowsInOrder {
    chunks: InOrder<Vec<QuerySolution>>,
    rows: std::vec::IntoIter<QuerySolution>,
}

impl Iterator for RowsInOrder {
    type Item = std::result::Result<QuerySolution, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(row) = self.rows.next() {
                return Some(Ok(row));
            }
            match self.chunks.next_chunk()? {
                Ok(rows) => self.rows = rows.into_iter(),
                Err(e) => return Some(Err(e)),
            }
        }
    }
}

/// The handler of [`ROWS_SERVICE`]: the workers' rows, once.
struct Rows(Mutex<Option<RowsInOrder>>);

impl ServiceHandler for Rows {
    type Error = QueryEvaluationError;

    fn handle(&self, _: &GraphPattern, _: Option<&oxiri::Iri<String>>) -> std::result::Result<QuerySolutionIter<'static>, Self::Error> {
        let rows = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        let rows = rows.ok_or_else(|| QueryEvaluationError::Service("the group's rows were taken".into()))?;
        Ok(QuerySolutionIter::new(Arc::from([]), rows))
    }
}

/// The answer of `group`, a `GROUP BY` that runs once in its query, nothing
/// set before it, as the `VALUES` of its rows; its rows - those of what it
/// groups - from workers, its aggregates on this thread over them in the
/// order one thread gives them (see the module's documentation). `from`: the
/// query's dataset; `recipe`: what the group needs, its dates compared as
/// [`temporal`] compares them if `recipe` says so (the group rewritten so).
/// `None` when it is not split: too few rows to share, a first pattern that
/// is not one, a blank node or a triple term among the groups.
pub(super) fn group<'a>(
    bg: &'a BeakGraph,
    group: &GraphPattern,
    from: Option<&QueryDataset>,
    dataset: &Dataset<'a>,
    recipe: &Recipe,
    options: &QueryOptions,
    trial: &dyn Fn() -> Trial,
) -> Option<Result<GraphPattern>> {
    let state = &dataset.state;
    if options.plain
        || options.one_thread
        || recipe.sequences
        || !state.escaped.is_empty()
        || !state.spatial.borrow().is_empty()
        || state.seq.is_some()
        || !state.patterns.borrow().is_empty()
    {
        return None;
    }
    let GraphPattern::Group { inner, variables, aggregates } = group else { return None };
    let threads = crate::par::threads(0).min(WORKERS);
    if threads < 2 {
        return None;
    }
    let ranges = state
        .ranges
        .borrow()
        .iter()
        .map(|(node, bound)| match node {
            Node::Object(id) => Some(Ranged::Object(*id, *bound)),
            Node::Predicate(id) => Some(Ranged::Predicate(*id, *bound)),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let mut split = (**inner).clone();
    let mut set = Vec::new();
    let first = first_triple(&mut split, false, &mut set)?;
    let NamedNodePattern::NamedNode(predicate) = first.predicate.clone() else { return None };
    if predicate.as_str().starts_with(super::fast::FAST_PREDICATE) {
        return None;
    }
    let rows = rows_of(dataset, first, &predicate, &set)?;
    // Few rows, each of which may lead to many: run here for a while first, and where that is
    // not enough, a run each row.
    let runs = if rows >= GROUP_ROWS {
        (threads * RUNS_EACH).min(rows / ROWS_EACH)
    } else if rows < 2 {
        return None;
    } else {
        match trial() {
            Trial::Rows(group) => return Some(Ok(group)),
            Trial::Slow => (threads * RUNS_EACH).min(rows),
            Trial::Unheld => return None,
        }
    };
    first.predicate = NamedNodePattern::NamedNode(ox::NamedNode::new_unchecked(PART));
    let each = rows.div_ceil(runs);
    // The group reads its keys and its aggregates' variables only: the workers' rows are cut to
    // them - fewer values made and handed over a row - but under COUNT(DISTINCT *), which compares
    // whole rows.
    let mut read = variables.clone();
    let mut whole = false;
    for (_, aggregate) in aggregates {
        match aggregate {
            AggregateExpression::CountSolutions { distinct } => whole |= *distinct,
            AggregateExpression::FunctionCall { expr, .. } => walk::expression_variables(expr, &mut |v| {
                if !read.contains(v) {
                    read.push(v.clone());
                }
            }),
        }
    }
    let split = if whole { split } else { GraphPattern::Project { inner: Box::new(split), variables: read } };
    let split = Query::Select { dataset: from.cloned(), pattern: split, base_iri: None };
    let shared = Shared::new(threads, GROUP_WAITING_EACH);
    let (to, rows_in) = channel::<Chunk<Vec<QuerySolution>>>();
    let in_order = RowsInOrder { chunks: InOrder::new(rows_in, Arc::clone(&shared), runs), rows: Vec::new().into_iter() };
    let grouped = GraphPattern::Group {
        inner: Box::new(GraphPattern::Service {
            name: NamedNodePattern::NamedNode(ox::NamedNode::new_unchecked(ROWS_SERVICE)),
            inner: inner.clone(),
            silent: false,
        }),
        variables: variables.clone(),
        aggregates: aggregates.clone(),
    };
    let (split, ranges, shared) = (&split, &ranges, &shared);
    std::thread::scope(|scope| {
        for _ in 0..threads.min(runs) {
            let (to, predicate) = (to.clone(), predicate.clone());
            scope.spawn(move || {
                runs_worker::<Vec<QuerySolution>>(
                    bg, split, options, recipe, ranges, &predicate, runs, each, threads, shared, &to, true, None,
                )
            });
        }
        drop(to);
        let mut evaluator = functions(dataset, recipe);
        if recipe.temporal {
            evaluator = temporal::with_functions(evaluator, &dataset.state.temporal);
        }
        if let Some(c) = &options.cancellation {
            evaluator = evaluator.with_cancellation_token(c.child());
        }
        let evaluator = evaluator.with_service_handler(ox::NamedNode::new_unchecked(ROWS_SERVICE), Rows(Mutex::new(Some(in_order))));
        let recording = dataset.state.recording_temporal.replace(recipe.temporal);
        dataset.state.take_ids.set(true);
        let answer = grouped_values(&evaluator, dataset, grouped);
        dataset.state.take_ids.set(false);
        dataset.state.recording_temporal.set(recording);
        // The workers stop, if the group did before their last run.
        shared.stop.store(true, Ordering::Relaxed);
        shared.moved.notify_all();
        answer
    })
}

/// The rows of `grouped` evaluated over `dataset`, as a `VALUES`; `None`
/// with a blank node or a triple term among them.
fn grouped_values(evaluator: &spareval::QueryEvaluator, dataset: &Dataset<'_>, grouped: GraphPattern) -> Option<Result<GraphPattern>> {
    let query = Query::Select { dataset: None, pattern: grouped, base_iri: None };
    let mut prepared = evaluator.prepare(&query);
    *prepared.dataset_mut() = QueryDatasetSpecification::new();
    let solutions = match prepared.execute(dataset.clone()) {
        Ok(QueryResults::Solutions(solutions)) => solutions,
        Ok(_) => return None,
        Err(e) => return Some(Err(query_error(e))),
    };
    let variables = solutions.variables().to_vec();
    let mut bindings = Vec::new();
    for solution in solutions {
        let solution = match solution {
            Ok(s) => s,
            Err(e) => return Some(Err(query_error(e))),
        };
        let row = variables.iter().map(|v| match solution.get(v) {
            None => Some(None),
            Some(ox::Term::NamedNode(n)) => Some(Some(GroundTerm::NamedNode(n.clone()))),
            Some(ox::Term::Literal(l)) => Some(Some(GroundTerm::Literal(l.clone()))),
            Some(_) => None,
        });
        bindings.push(row.collect::<Option<Vec<_>>>()?);
    }
    Some(Ok(GraphPattern::Values { variables, bindings }))
}

/// A worker of a group or a stream: run after run of `runs` (of `each` rows
/// of the split pattern), each taken in turn and evaluated with a dataset of
/// its own, its rows sent - by their ids, `ids` - no more than [`AHEAD`] runs
/// a worker ahead of the run they are taken from.
#[allow(clippy::too_many_arguments)]
fn runs_worker<P: Payload>(
    bg: &BeakGraph,
    query: &Query,
    options: &QueryOptions,
    recipe: &Recipe,
    ranges: &[Ranged],
    predicate: &ox::NamedNode,
    runs: usize,
    each: usize,
    threads: usize,
    shared: &Shared,
    to: &Sender<Chunk<P>>,
    ids: bool,
    sent: Option<&SentRows>,
) {
    loop {
        let run = shared.next.fetch_add(1, Ordering::Relaxed);
        if run >= runs {
            return;
        }
        {
            let mut at = shared.lock();
            while run >= at.0 + AHEAD * threads && !shared.stop.load(Ordering::Relaxed) {
                at = shared.moved.wait(at).unwrap_or_else(|e| e.into_inner());
            }
        }
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let sent = match one_run::<P>(bg, query, options, recipe, ranges, predicate, run * each, each, shared, to, run, ids, sent) {
            Ok(sent) => sent,
            Err(e) => shared.may_send(run) && to.send((run, Err(QueryEvaluationError::Service(Box::new(e))), true)).is_ok(),
        };
        if !sent {
            return;
        }
    }
}

/// One run of a worker: its rows sent a [`CHUNK`] at a time; `false` once
/// the rows are no longer taken.
#[allow(clippy::too_many_arguments)]
fn one_run<P: Payload>(
    bg: &BeakGraph,
    query: &Query,
    options: &QueryOptions,
    recipe: &Recipe,
    ranges: &[Ranged],
    predicate: &ox::NamedNode,
    start: usize,
    len: usize,
    shared: &Shared,
    to: &Sender<Chunk<P>>,
    run: usize,
    ids: bool,
    sent: Option<&SentRows>,
) -> Result<bool> {
    let mut dataset = Dataset::new(bg, query, options, recipe.reads, recipe.sequences)?;
    let predicate = dataset.internalize_term(predicate.clone().into())?;
    let start = given(&dataset, sent, start, len);
    {
        let state = Rc::get_mut(&mut dataset.state).expect("a new dataset's state is its own");
        state.part = Some(Part { predicate, start, len });
        state.send_ids = ids;
    }
    for range in ranges {
        let (node, bound) = match *range {
            Ranged::Object(id, bound) => (Node::Object(id), bound),
            Ranged::Predicate(id, bound) => (Node::Predicate(id), bound),
        };
        dataset.state.ranges.borrow_mut().insert(node, bound);
    }
    dataset.state.recording_temporal.set(recipe.temporal);
    let mut evaluator = functions(&dataset, recipe);
    if recipe.temporal {
        evaluator = temporal::with_functions(evaluator, &dataset.state.temporal);
    }
    if let Some(c) = &options.cancellation {
        evaluator = evaluator.with_cancellation_token(c.child());
    }
    let mut prepared = evaluator.prepare(query);
    *prepared.dataset_mut() = QueryDatasetSpecification::new();
    let QueryResults::Solutions(solutions) = prepared.execute(dataset).map_err(query_error)? else {
        return Ok(shared.may_send(run) && to.send((run, Ok(P::default()), true)).is_ok());
    };
    let mut rows = P::default();
    for solution in solutions {
        rows.add(solution.map_err(query_error)?);
        if rows.full() && !(shared.may_send(run) && to.send((run, Ok(std::mem::take(&mut rows)), false)).is_ok()) {
            return Ok(false);
        }
    }
    Ok(shared.may_send(run) && to.send((run, Ok(rows), true)).is_ok())
}

/// An answer streamed from workers: its variables, and its rows as the
/// workers wrote them, run after run in their order ([`stream`]).
pub(super) struct Streamed {
    variables: Arc<[ox::Variable]>,
    chunks: InOrder<JsonRows>,
}

impl Streamed {
    /// Writes the answer in the JSON results format - the bytes the one
    /// thread's writer writes - as the runs come; returns how many rows.
    pub(super) fn write(mut self, mut out: impl std::io::Write) -> Result<u64> {
        let mut head = Vec::new();
        super::results::json_head(&mut head, &self.variables);
        out.write_all(&head)?;
        let mut rows = 0;
        while let Some(chunk) = self.chunks.next_chunk() {
            let chunk = chunk.map_err(query_error)?;
            if chunk.rows == 0 {
                continue;
            }
            if rows > 0 {
                out.write_all(b",")?;
            }
            out.write_all(&chunk.bytes)?;
            rows += chunk.rows;
        }
        out.write_all(super::results::JSON_TAIL)?;
        out.flush()?;
        Ok(rows)
    }
}

/// The answer of `query`, as [`run`] splits it, streamed in the JSON
/// results format: workers spawned in `scope`, which outlives the answer's
/// writing, each writing the rows of its runs as JSON, the runs taken in
/// their order as the answer is written - however many rows, none gathered
/// first, and no row's terms handed from thread to thread. `None` where
/// [`run`] would not split it, in another format, with a `DISTINCT` or an
/// `OFFSET` at the top (taken across the runs), or for an answer sorted
/// after (gathered whole anyway).
pub(super) fn stream<'s, 'e>(
    scope: &'s std::thread::Scope<'s, 'e>,
    bg: &'e BeakGraph,
    query: &Query,
    dataset: &Dataset<'e>,
    recipe: &Recipe,
    options: &QueryOptions,
    format: sparesults::QueryResultsFormat,
) -> Option<Streamed> {
    let state = &dataset.state;
    if format != sparesults::QueryResultsFormat::Json
        || options.plain
        || options.one_thread
        || recipe.sequences
        || !state.escaped.is_empty()
        || !state.spatial.borrow().is_empty()
        || state.seq.is_some()
        || !state.patterns.borrow().is_empty()
    {
        return None;
    }
    let threads = crate::par::threads(0).min(WORKERS);
    if threads < 2 {
        return None;
    }
    let ranges = state
        .ranges
        .borrow()
        .iter()
        .map(|(node, bound)| match node {
            Node::Object(id) => Some(Ranged::Object(*id, *bound)),
            Node::Predicate(id) => Some(Ranged::Predicate(*id, *bound)),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let mut split = query.clone();
    let Query::Select { pattern, .. } = &mut split else { return None };
    let GraphPattern::Project { variables, .. } = &*pattern else { return None };
    let variables: Arc<[ox::Variable]> = variables.clone().into();
    let mut set = Vec::new();
    let first = first_triple(pattern, false, &mut set)?;
    let NamedNodePattern::NamedNode(predicate) = first.predicate.clone() else { return None };
    let rows = rows_of(dataset, first, &predicate, &set)?;
    let sent = shared_rows(dataset, &predicate, rows)?;
    let runs = (threads * STREAM_RUNS_EACH).min(rows / ROWS_EACH);
    if runs < 2 {
        return None;
    }
    first.predicate = NamedNodePattern::NamedNode(ox::NamedNode::new_unchecked(PART));
    let each = rows.div_ceil(runs);
    let shared = Shared::new(threads, WAITING_EACH);
    let (to, rows_in) = channel::<Chunk<JsonRows>>();
    let (split, recipe, options, ranges) = (Arc::new(split), Arc::new(recipe.clone()), Arc::new(options.clone()), Arc::new(ranges));
    for _ in 0..threads.min(runs) {
        let (split, recipe, options, ranges) = (Arc::clone(&split), Arc::clone(&recipe), Arc::clone(&options), Arc::clone(&ranges));
        let (shared, to, predicate, sent) = (Arc::clone(&shared), to.clone(), predicate.clone(), sent.clone());
        scope.spawn(move || {
            runs_worker::<JsonRows>(
                bg,
                &split,
                &options,
                &recipe,
                &ranges,
                &predicate,
                runs,
                each,
                threads,
                &shared,
                &to,
                false,
                sent.as_ref(),
            )
        });
    }
    drop(to);
    Some(Streamed { variables, chunks: InOrder::new(rows_in, shared, runs) })
}

/// Gives a worker's `dataset` the rows of its run, `len` from `start`, as
/// its fast path, where the query is split at one ([`shared_rows`]): the run
/// then starts at its first. The run's start otherwise.
fn given(dataset: &Dataset<'_>, sent: Option<&SentRows>, start: usize, len: usize) -> usize {
    let Some(sent) = sent else { return start };
    let run = &sent[start.min(sent.len())..(start + len).min(sent.len())];
    let rows = run.iter().map(|(s, o)| (s.node(), o.node())).collect();
    *dataset.state.fast.borrow_mut() = vec![super::fast::Fast::Given(Rc::new(rows))];
    0
}

/// A node of a fast path's rows as a worker is given it: without an `Rc`.
enum Sent {
    Object(u64),
    Predicate(u64),
    Term(ox::Term),
    Tuple(Vec<Option<Sent>>),
}

impl Sent {
    /// `node` to give a worker; `None` for one no worker can be given.
    fn of(node: &Node) -> Option<Sent> {
        Some(match node {
            Node::Object(id) => Sent::Object(*id),
            Node::Predicate(id) => Sent::Predicate(*id),
            Node::Other(t) => Sent::Term((**t).clone()),
            Node::Tuple(values) => Sent::Tuple(
                values
                    .iter()
                    .map(|v| match v {
                        None => Some(None),
                        Some(n) => Sent::of(n).map(Some),
                    })
                    .collect::<Option<_>>()?,
            ),
            Node::Seq(_) => return None,
        })
    }

    fn node(&self) -> Node {
        match self {
            Sent::Object(id) => Node::Object(*id),
            Sent::Predicate(id) => Node::Predicate(*id),
            Sent::Term(t) => Node::Other(Rc::new(t.clone())),
            Sent::Tuple(values) => Node::Tuple(values.iter().map(|v| v.as_ref().map(Sent::node)).collect()),
        }
    }
}

/// The rows of a fast path - (subject, object) - worked out once and shared
/// by the workers of a query split at its reserved pattern, each given its
/// run's as its own fast path.
type SentRows = Arc<Vec<(Sent, Sent)>>;

/// The fast paths' state of a query split at `predicate`, its first pattern
/// having `rows` rows: none, or, where its one fast path is the one
/// `predicate` reserves and those rows are all of that path's (no place of
/// the pattern narrowing them), its rows to share - a `GROUP BY` answered on
/// ids (OKN's `scales/case-duration`, 1.26 million groups, each then run
/// through three lookups). `None` where workers could not be given what it
/// needs: another fast path, a value no worker can be given.
fn shared_rows(dataset: &Dataset<'_>, predicate: &ox::NamedNode, rows: usize) -> Option<Option<SentRows>> {
    let fast = dataset.state.fast.borrow().clone();
    match (fast.as_slice(), predicate.as_str().strip_prefix(super::fast::FAST_PREDICATE)) {
        ([], None) => Some(None),
        ([only], Some("0")) => {
            let pairs = only.rows(dataset).ok()?;
            if pairs.len() != rows {
                return None;
            }
            let sent = pairs.iter().map(|(s, o)| Some((Sent::of(s)?, Sent::of(o)?))).collect::<Option<Vec<_>>>()?;
            Some(Some(Arc::new(sent)))
        }
        _ => None,
    }
}

/// A worker's answer: its variables and rows.
type Run = (Arc<[ox::Variable]>, Vec<QuerySolution>);

/// The first triple pattern of `p`, if every row of `p` is one of its rows
/// run through the rest in turn, in their order (or, `free`, in any order);
/// the values a row before it sets - a `VALUES` of one row, constants a
/// `BIND` over it gives - put in `set`. Not one that a `BIND` before it sets
/// by an expression: its rows could not be counted.
fn first_triple<'p>(p: &'p mut GraphPattern, free: bool, set: &mut Vec<(Variable, GroundTerm)>) -> Option<&'p mut TriplePattern> {
    let mut computed = Vec::new();
    let t = first_of(p, free, set, &mut computed)?;
    let reads = |term: &TermPattern| matches!(term, TermPattern::Variable(v) if computed.contains(v));
    (!reads(&t.subject) && !reads(&t.object)).then_some(t)
}

/// Whether `p` is one row - a `VALUES` of one or no pattern, `BIND`s over it - its values
/// put in `set`, or, set by an expression, in `computed`.
fn one_row(p: &GraphPattern, set: &mut Vec<(Variable, GroundTerm)>, computed: &mut Vec<Variable>) -> bool {
    match p {
        GraphPattern::Values { variables, bindings } if bindings.len() == 1 => {
            set.extend(variables.iter().zip(&bindings[0]).filter_map(|(v, t)| Some((v.clone(), t.clone()?))));
            true
        }
        GraphPattern::Bgp { patterns } => patterns.is_empty(),
        GraphPattern::Extend { inner, variable, expression } => {
            if !one_row(inner, set, computed) {
                return false;
            }
            match expression {
                spargebra::algebra::Expression::NamedNode(n) => set.push((variable.clone(), GroundTerm::NamedNode(n.clone()))),
                spargebra::algebra::Expression::Literal(l) => set.push((variable.clone(), GroundTerm::Literal(l.clone()))),
                _ => computed.push(variable.clone()),
            }
            true
        }
        _ => false,
    }
}

fn first_of<'p>(
    p: &'p mut GraphPattern,
    free: bool,
    set: &mut Vec<(Variable, GroundTerm)>,
    computed: &mut Vec<Variable>,
) -> Option<&'p mut TriplePattern> {
    match p {
        GraphPattern::Bgp { patterns } if patterns.len() == 1 => {
            let t = &mut patterns[0];
            match &t.predicate {
                // A store's predicate, or a fast path's groups found already ([`shared_rows`]).
                NamedNodePattern::NamedNode(n)
                    if !n.as_str().starts_with("urn:x-beakgraph:") || n.as_str().starts_with(super::fast::FAST_PREDICATE) =>
                {
                    Some(t)
                }
                _ => None,
            }
        }
        GraphPattern::Project { inner, .. }
        | GraphPattern::Filter { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::Minus { left: inner, .. } => first_of(inner, free, set, computed),
        // One row before the rest - a VALUES of one, BINDs over it: its row with each of theirs.
        GraphPattern::Lateral { left, right } if one_row(left, &mut Vec::new(), &mut Vec::new()) => {
            one_row(left, set, computed);
            first_of(right, free, set, computed)
        }
        GraphPattern::Lateral { left, .. } => first_of(left, free, set, computed),
        GraphPattern::Join { left, .. } | GraphPattern::LeftJoin { left, .. } if free => first_of(left, free, set, computed),
        _ => None,
    }
}

/// How many rows the triple pattern `t` (its predicate `predicate`) has in
/// the default graph of `dataset`, its variables in `set` the values given
/// there - the rows the evaluator asks for; `None` for one of a blank node or
/// a triple term.
fn rows_of(dataset: &Dataset<'_>, t: &TriplePattern, predicate: &ox::NamedNode, set: &[(Variable, GroundTerm)]) -> Option<usize> {
    let node = |term: &TermPattern| -> Option<Option<Node>> {
        match term {
            TermPattern::Variable(v) => match set.iter().find(|(w, _)| w == v) {
                Some((_, GroundTerm::NamedNode(n))) => dataset.internalize_term(n.clone().into()).ok().map(Some),
                Some((_, GroundTerm::Literal(l))) => dataset.internalize_term(l.clone().into()).ok().map(Some),
                Some(_) => None,
                None => Some(None),
            },
            TermPattern::NamedNode(n) => dataset.internalize_term(n.clone().into()).ok().map(Some),
            TermPattern::Literal(l) => dataset.internalize_term(l.clone().into()).ok().map(Some),
            _ => None,
        }
    };
    let (s, o) = (node(&t.subject)?, node(&t.object)?);
    let p = dataset.internalize_term(predicate.clone().into()).ok()?;
    Some(dataset.internal_quads_for_pattern(s.as_ref(), Some(&p), o.as_ref(), Some(None)).count())
}

/// The rows of `query` a worker gives - its run of `len` rows of the split
/// pattern from `start` - with a dataset and an evaluator of its own;
/// `None` past `budget` rows, or once another worker is past its own.
#[allow(clippy::too_many_arguments)]
fn worker(
    bg: &BeakGraph,
    query: &Query,
    options: &QueryOptions,
    recipe: &Recipe,
    ranges: &[Ranged],
    predicate: &ox::NamedNode,
    start: usize,
    len: usize,
    budget: usize,
    over: &AtomicBool,
    sent: Option<&SentRows>,
) -> Result<Option<Run>> {
    let mut dataset = Dataset::new(bg, query, options, recipe.reads, recipe.sequences)?;
    let predicate = dataset.internalize_term(predicate.clone().into())?;
    let start = given(&dataset, sent, start, len);
    Rc::get_mut(&mut dataset.state).expect("a new dataset's state is its own").part = Some(Part { predicate, start, len });
    for range in ranges {
        let (node, bound) = match *range {
            Ranged::Object(id, bound) => (Node::Object(id), bound),
            Ranged::Predicate(id, bound) => (Node::Predicate(id), bound),
        };
        dataset.state.ranges.borrow_mut().insert(node, bound);
    }
    dataset.state.recording_temporal.set(recipe.temporal);
    let mut evaluator = functions(&dataset, recipe);
    if recipe.temporal {
        evaluator = temporal::with_functions(evaluator, &dataset.state.temporal);
    }
    if let Some(c) = &options.cancellation {
        evaluator = evaluator.with_cancellation_token(c.child());
    }
    let mut prepared = evaluator.prepare(query);
    *prepared.dataset_mut() = QueryDatasetSpecification::new();
    let QueryResults::Solutions(solutions) = prepared.execute(dataset).map_err(query_error)? else {
        return Ok(None);
    };
    let variables: Arc<[ox::Variable]> = solutions.variables().into();
    let mut rows = Vec::new();
    for solution in solutions {
        if over.load(Ordering::Relaxed) {
            return Ok(None);
        }
        rows.push(solution.map_err(query_error)?);
        if rows.len() > budget {
            over.store(true, Ordering::Relaxed);
            return Ok(None);
        }
    }
    Ok(Some((variables, rows)))
}

#[cfg(test)]
mod tests {
    use super::*;

    use sparesults::QueryResultsFormat;

    fn rows(results: QueryResults<'_>) -> Vec<Vec<Option<ox::Term>>> {
        let QueryResults::Solutions(solutions) = results else { panic!("solutions") };
        solutions.map(|s| s.unwrap().values().to_vec()).collect()
    }

    /// Split among workers, a query gives the rows one thread gives, in their
    /// order: lookups after the first pattern, filters, `BIND`, `OPTIONAL`, `MINUS`,
    /// `EXISTS`, a `VALUES` of one row before, `BIND`s first, `DISTINCT`, `OFFSET`. A `LIMIT` is
    /// not split. Groups found already on ids (`GroupOnIds`), each run through the
    /// rest. Streamed as JSON (`evaluate_then`), the bytes one thread writes.
    #[test]
    fn split_among_workers_the_rows_are_one_threads_in_their_order() {
        let store = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/gen/gen.h5");
        let bg = BeakGraph::open(store).unwrap();
        let p = "PREFIX p: <http://example.org/prop/> ";
        let queries = [
            "SELECT * WHERE { ?s p:link0 ?o . ?o p:name1 ?n }",
            "SELECT ?s ?v WHERE { ?s p:value0 ?v FILTER(?v > 100) BIND(?v * 2 AS ?w) }",
            "SELECT * WHERE { ?s p:link0 ?o OPTIONAL { ?o p:name1 ?n } }",
            "SELECT * WHERE { ?s p:link0 ?o MINUS { ?s p:tag0 ?t } }",
            "SELECT * WHERE { ?s p:link0 ?o FILTER EXISTS { ?o p:name1 ?n } }",
            "SELECT * WHERE { VALUES ?k { 1 } ?s p:value0 ?v }",
            "SELECT * WHERE { VALUES ?o { <http://example.org/item/04336> } ?s p:link0 ?o }",
            "SELECT DISTINCT ?o WHERE { ?s p:link0 ?o . ?o p:name1 ?n }",
            "SELECT ?s ?o WHERE { ?s p:link0 ?o } OFFSET 17",
            "SELECT ?s ?o WHERE { ?s p:link0 ?o } OFFSET 17 LIMIT 41",
            "SELECT * WHERE { BIND(2 AS ?k) BIND(STR(?k) AS ?t) ?s p:link0 ?o . ?o p:name1 ?n }",
            "SELECT * WHERE { { SELECT ?s (COUNT(?o) AS ?n) WHERE { ?s p:link0 ?o } GROUP BY ?s } ?s p:value0 ?v }",
            "SELECT * WHERE { { SELECT ?s ?o (COUNT(*) AS ?c) WHERE { ?s p:link0 ?o } GROUP BY ?s ?o } ?o p:name1 ?n }",
        ];
        let (mut split, mut streams) = (0, 0);
        for q in queries {
            let query = bg.parse_query(&format!("{p}{q}")).unwrap();
            let options = QueryOptions::default();
            let one = rows(bg.evaluate(&query, &QueryOptions { one_thread: true, ..Default::default() }).unwrap());
            let (planned, dataset, _, recipe) = bg.plan(&query, &options, Vec::new(), None).unwrap();
            if let Some(results) = run(&bg, &planned, &dataset, &recipe, &options, false) {
                split += 1;
                assert_eq!(rows(results.unwrap()), one, "{q}");
            }
            assert_eq!(rows(bg.evaluate(&query, &options).unwrap()), one, "{q}");
            // Streamed as JSON as it is written, the chunks a few rows each, the workers
            // waiting on the writer: one thread's writer's bytes.
            let json = |results| {
                let mut out = Vec::new();
                crate::sparql::write_results(results, QueryResultsFormat::Json, &mut out).unwrap();
                out
            };
            let one_json = json(bg.evaluate(&query, &QueryOptions { one_thread: true, ..Default::default() }).unwrap());
            let streamed = std::thread::scope(|scope| {
                let (planned, dataset, _, recipe) = bg.plan(&query, &options, Vec::new(), None).unwrap();
                stream(scope, &bg, &planned, &dataset, &recipe, &options, QueryResultsFormat::Json).map(|s| {
                    let mut out = Vec::new();
                    s.write(&mut out).unwrap();
                    out
                })
            });
            if let Some(streamed) = streamed {
                assert_eq!(String::from_utf8(streamed).unwrap(), String::from_utf8(one_json.clone()).unwrap(), "streamed: {q}");
                streams += 1;
            }
            let answered = bg.evaluate_then(&query, &options, Some(QueryResultsFormat::Json), |answer| {
                let mut out = Vec::new();
                answer.unwrap().write(QueryResultsFormat::Json, &mut out).unwrap();
                out
            });
            assert_eq!(answered, one_json, "{q}");
        }
        // All but the LIMIT, and the pattern whose object the VALUES sets: two rows to share.
        if crate::par::threads(0) >= 2 {
            assert!(split == queries.len() - 2, "{split} of {} split", queries.len());
            // All but those with a DISTINCT or an OFFSET at the top.
            assert_eq!(streams, split - 2, "streamed as split");
        }
    }

    /// The rows the first pattern is counted by are those the evaluator asks
    /// for: its variables a `VALUES` of one row before it sets, set (OKN's
    /// oard-kg examples, 224 rows, were split as 2.3 million, and every worker
    /// but the first found its run past their end).
    #[test]
    fn the_first_patterns_rows_are_counted_with_the_values_before_it() {
        let store = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/gen/gen.h5");
        let bg = BeakGraph::open(store).unwrap();
        let count = |q: &str| {
            let query = bg.parse_query(&format!("PREFIX p: <http://example.org/prop/> {q}")).unwrap();
            let (mut planned, dataset, _, _) = bg.plan(&query, &QueryOptions::default(), Vec::new(), None).unwrap();
            let Query::Select { pattern, .. } = &mut planned else { panic!("a SELECT") };
            let mut set = Vec::new();
            let first = first_triple(pattern, false, &mut set).expect("a first pattern").clone();
            let NamedNodePattern::NamedNode(predicate) = first.predicate.clone() else { panic!("a predicate") };
            rows_of(&dataset, &first, &predicate, &set).unwrap()
        };
        assert_eq!(count("SELECT * WHERE { ?s p:link0 ?o }"), 344);
        assert_eq!(count("SELECT * WHERE { VALUES ?o { <http://example.org/item/04336> } ?s p:link0 ?o }"), 2);
    }
}
