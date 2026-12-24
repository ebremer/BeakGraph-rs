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
//! A join of groups found already - a fast path's rows, which every worker is
//! given whole - and of what the first pattern is in is split at that
//! pattern too, where `spareval` builds the join of the groups and probes it
//! with the other side, whose rows then come in their order, each with the
//! groups it matches: its optimizer chooses which side by its own estimates,
//! and is asked ([`split_in_order`]). First patterns of one row each are
//! bound as a `VALUES` of it, and the query split at the next.
//!
//! Not split: a query with an aggregate, a `UNION` or a `GRAPH` above its
//! first pattern, a `REDUCED`, a `LIMIT` (one thread stops at its last row:
//! OKN's `federation/articles-about-abdominal-cell-types`, 0.44 s, took 1.3 s
//! split); a query read by the spatial index,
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
    CancellationToken, QueryDatasetSpecification, QueryEvaluationError, QueryResults, QuerySolution, QuerySolutionIter, QueryableDataset,
    ServiceHandler,
};
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, GraphPattern, QueryDataset};
use spargebra::term::{GroundTerm, NamedNodePattern, TermPattern, TriplePattern, Variable};

use super::{Dataset, Node, QueryOptions, Recipe, functions, limits, query_error, temporal, walk};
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
    limits::now();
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
    let ones = one_rows_bound(&mut *p, sorted, dataset)?;
    let Query::Select { pattern: whole, .. } = query else { return None };
    if !sorted && !split_in_order(whole, p, &ones) {
        return None;
    }
    let first = first_triple(p, sorted, &mut set, &mut false)?;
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
            let run = move || worker(bg, split, options, recipe, ranges, &predicate, i * each, each, budget, over, shared);
            Box::new(|| crate::remote::caught(run)) as Job<'_>
        })
        .collect();
    let mut variables = None;
    let mut solutions = Vec::new();
    for run in crate::par::run_all_on(workers, || thread(bg), jobs) {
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
    /// It got through: its groups, as the `VALUES` of them.
    Rows(GraphPattern),
    /// It did not within the while: its rows many, the group split, a run each row of the first pattern.
    Slow,
    /// Its groups are none a `VALUES` holds: it runs here.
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

/// A worker's thread: with the stack this store's queries were measured
/// against ([`super::depth`]), and what Rust gives one at the least.
fn thread(bg: &BeakGraph) -> std::thread::Builder {
    std::thread::Builder::new().name("query-worker".into()).stack_size(bg.query_stack().max(super::QUERY_STACK))
}

/// A worker's token, which the query's switch throws, if it has one.
fn child(options: &QueryOptions) -> CancellationToken {
    options.cancellation.as_ref().map_or_else(CancellationToken::new, super::Cancellation::child)
}

/// What the workers of a group or a stream share with the thread that takes
/// their rows: the next run to take, the run it is at and the chunks waiting
/// for it, and whether it stopped.
struct Shared {
    next: AtomicUsize,
    /// The run the rows are taken from, and the chunks sent and not yet taken.
    at: Mutex<(usize, usize)>,
    moved: Condvar,
    stop: AtomicBool,
    /// The workers' own, thrown to stop what they compute and read.
    tokens: Mutex<Vec<CancellationToken>>,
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
            tokens: Mutex::default(),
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

    /// Stops the workers, those that wait woken. Set under the lock they wait
    /// with: a worker that has looked at `stop` and not yet begun to wait
    /// would otherwise sleep through the only call that wakes it.
    fn end(&self) {
        let at = self.lock();
        self.stop.store(true, Ordering::Relaxed);
        drop(at);
        self.moved.notify_all();
        self.tokens.lock().unwrap_or_else(|e| e.into_inner()).iter().for_each(CancellationToken::cancel);
    }

    /// A worker's token, which both the query's switch and the end of its answer throw.
    fn token(&self, options: &QueryOptions) -> CancellationToken {
        let token = child(options);
        let mut tokens = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        tokens.push(token.clone());
        if self.stop.load(Ordering::Relaxed) {
            token.cancel(); // ended before it was listed
        }
        token
    }
}

/// Why a worker's run ended before its last row.
enum Failure {
    /// The evaluation failed: cancelled, a read of a remote store, an expression.
    Error(QueryEvaluationError),
    /// It panicked: what it unwound with, for the thread that takes the rows.
    Panic(Box<dyn std::any::Any + Send>),
}

/// A chunk of a run, or its failure; `true` once the run is done.
type Chunk<P> = (usize, std::result::Result<P, Failure>, bool);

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

    /// The next chunk, in order; `None` after the last run's last, and after
    /// an error: `spareval`'s `GROUP BY` keeps an error and asks for the next
    /// row, which no worker will send. A worker's panic goes on here.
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
                Ok((_, Err(Failure::Error(e)), _)) => {
                    self.end();
                    return Some(Err(e));
                }
                Ok((_, Err(Failure::Panic(payload)), _)) => {
                    self.end();
                    std::panic::resume_unwind(payload);
                }
                Err(_) => {
                    self.end();
                    return Some(Err(QueryEvaluationError::Service("a worker stopped".into())));
                }
            }
        }
    }

    /// No chunk after this: the workers stopped, what they sent dropped.
    fn end(&mut self) {
        self.at = self.runs;
        self.waiting.clear();
        self.shared.end();
    }
}

impl<P> Drop for InOrder<P> {
    fn drop(&mut self) {
        self.shared.end();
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
    limits::now();
    let mut set = Vec::new();
    let ones = one_rows_bound(&mut split, false, dataset)?;
    if !split_in_order(inner, &split, &ones) {
        return None;
    }
    let first = first_triple(&mut split, false, &mut set, &mut false)?;
    let NamedNodePattern::NamedNode(predicate) = first.predicate.clone() else { return None };
    if predicate.as_str().starts_with(super::fast::FAST_PREDICATE) {
        return None;
    }
    let rows = rows_of(dataset, first, &predicate, &set)?;
    let sent = shared_rows(dataset, &predicate, rows)?;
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
    let runs = runs_given(runs, threads, rows, sent.as_ref());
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
    let (split, ranges, shared, sent) = (&split, &ranges, &shared, sent.as_ref());
    std::thread::scope(|scope| {
        for _ in 0..threads.min(runs) {
            let (to, predicate) = (to.clone(), predicate.clone());
            let made = thread(bg).spawn_scoped(scope, move || {
                runs_worker::<Vec<QuerySolution>>(
                    bg, split, options, recipe, ranges, &predicate, runs, each, threads, shared, &to, true, sent,
                )
            });
            if made.is_err() {
                break; // those there are take every run; none, and the rows are an error
            }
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
        shared.end();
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
        limits::step();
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
/// a worker ahead of the run they are taken from. A run that fails, or
/// panics, is sent as its failure, whatever waits, and is the worker's last:
/// it ends the answer.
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
    let made = Made::default();
    let token = shared.token(options);
    let _watching = limits::within_worker(&token, options.cancellation.as_ref());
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
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::remote::caught(|| {
                one_run::<P>(bg, query, options, recipe, ranges, predicate, run * each, each, shared, &token, to, run, ids, sent, &made)
            })
        }));
        let failure = match ran {
            Ok(Ok(true)) => continue,
            Ok(Ok(false)) => return,
            Ok(Err(e)) => Failure::Error(QueryEvaluationError::Service(Box::new(e))),
            Err(payload) => Failure::Panic(payload),
        };
        let _ = to.send((run, Err(failure), true));
        return;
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
    token: &CancellationToken,
    to: &Sender<Chunk<P>>,
    run: usize,
    ids: bool,
    sent: Option<&SentRows>,
    made: &Made,
) -> Result<bool> {
    let mut dataset = Dataset::new(bg, query, options, recipe.reads, recipe.sequences)?;
    let predicate = dataset.internalize_term(predicate.clone().into())?;
    let start = given(&dataset, sent, made, start, len);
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
    evaluator = evaluator.with_cancellation_token(token.clone());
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
    limits::now();
    let Query::Select { pattern, .. } = &mut split else { return None };
    let GraphPattern::Project { variables, .. } = &*pattern else { return None };
    let variables: Arc<[ox::Variable]> = variables.clone().into();
    let mut set = Vec::new();
    let ones = one_rows_bound(pattern, false, dataset)?;
    let Query::Select { pattern: whole, .. } = query else { return None };
    if !split_in_order(whole, pattern, &ones) {
        return None;
    }
    let first = first_triple(pattern, false, &mut set, &mut false)?;
    let NamedNodePattern::NamedNode(predicate) = first.predicate.clone() else { return None };
    let rows = rows_of(dataset, first, &predicate, &set)?;
    let sent = shared_rows(dataset, &predicate, rows)?;
    let runs = runs_given((threads * STREAM_RUNS_EACH).min(rows / ROWS_EACH), threads, rows, sent.as_ref());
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
        let made = thread(bg).spawn_scoped(scope, move || {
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
        if made.is_err() {
            break; // as in a group
        }
    }
    drop(to);
    Some(Streamed { variables, chunks: InOrder::new(rows_in, shared, runs) })
}

/// Gives a worker's `dataset` the fast paths' rows ([`shared_rows`]): of the
/// one the query is split at, those of its run, `len` from `start` - the run
/// then starts at its first - and of the others, all, made into nodes once a
/// thread (`made`). The run's start where it is not split at one.
fn given(dataset: &Dataset<'_>, sent: Option<&SentRows>, made: &Made, start: usize, len: usize) -> usize {
    let Some(sent) = sent else { return start };
    let mut made = made.borrow_mut();
    made.resize(sent.paths.len(), None);
    let nodes = |rows: &[(Sent, Sent)]| {
        let mut terms = Terms::default();
        rows.iter().map(|(s, o)| (s.node(&mut terms), o.node(&mut terms))).collect::<Vec<_>>()
    };
    let fast = sent
        .paths
        .iter()
        .zip(made.iter_mut())
        .enumerate()
        .map(|(i, (rows, made))| {
            super::fast::Fast::Given(if sent.split == Some(i) {
                Rc::new(nodes(&rows[start.min(rows.len())..(start + len).min(rows.len())]))
            } else {
                Rc::clone(made.get_or_insert_with(|| Rc::new(nodes(rows))))
            })
        })
        .collect();
    *dataset.state.fast.borrow_mut() = fast;
    if sent.split.is_some() { 0 } else { start }
}

/// A worker thread's nodes of the fast paths given whole, made at its first run ([`given`]).
type Made = std::cell::RefCell<Vec<Option<Rc<Vec<(Node, Node)>>>>>;

/// The runs a query is cut into at the most where fast paths are given
/// whole: each run builds them again, the left of the join it is split under
/// ([`given_only`]), so a run has a quarter of their rows at the least - or
/// one run a worker.
fn runs_given(runs: usize, threads: usize, rows: usize, sent: Option<&SentRows>) -> usize {
    let Some(sent) = sent else { return runs };
    let whole: usize = sent.paths.iter().enumerate().filter(|(i, _)| sent.split != Some(*i)).map(|(_, p)| p.len()).sum();
    if whole == 0 {
        return runs;
    }
    runs.min(threads.max(rows.saturating_mul(4) / whole))
}

/// A node of a fast path's rows as a worker is given it: without an `Rc`.
enum Sent {
    Object(u64),
    Predicate(u64),
    Term(Arc<ox::Term>),
    Tuple(Vec<Option<Sent>>),
}

/// The terms of nodes made into [`Sent`]s, or back, by the node they were
/// made of: one a term however many rows hold it - a fast path's unit, a
/// group's count (OKN's `scales/case-duration`, 2.2 million groups) - each
/// copied once.
struct Terms<F, T>(std::collections::HashMap<*const F, T, crate::par::FastBuild>);

impl<F, T> Default for Terms<F, T> {
    fn default() -> Self {
        Terms(std::collections::HashMap::default())
    }
}

impl Sent {
    /// `node` to give a worker; `None` for one no worker can be given.
    fn of(node: &Node, terms: &mut Terms<ox::Term, Arc<ox::Term>>) -> Option<Sent> {
        Some(match node {
            Node::Object(id) => Sent::Object(*id),
            Node::Predicate(id) => Sent::Predicate(*id),
            Node::Other(t) => Sent::Term(Arc::clone(terms.0.entry(Rc::as_ptr(t)).or_insert_with(|| Arc::new((**t).clone())))),
            Node::Tuple(values) => Sent::Tuple(
                values
                    .iter()
                    .map(|v| match v {
                        None => Some(None),
                        Some(n) => Sent::of(n, terms).map(Some),
                    })
                    .collect::<Option<_>>()?,
            ),
            Node::Seq(_) => return None,
        })
    }

    fn node(&self, terms: &mut Terms<ox::Term, Rc<ox::Term>>) -> Node {
        match self {
            Sent::Object(id) => Node::Object(*id),
            Sent::Predicate(id) => Node::Predicate(*id),
            Sent::Term(t) => Node::Other(Rc::clone(terms.0.entry(Arc::as_ptr(t)).or_insert_with(|| Rc::new((**t).clone())))),
            Sent::Tuple(values) => Node::Tuple(values.iter().map(|v| v.as_ref().map(|n| n.node(terms))).collect()),
        }
    }
}

/// The rows of the fast paths - (subject, object) - worked out once and
/// shared by the workers: each path's, and the one the query is split at, if
/// it is, whose run each worker is given.
struct Given {
    paths: Vec<Vec<(Sent, Sent)>>,
    split: Option<usize>,
}

type SentRows = Arc<Given>;

/// The fast paths' state of a query split at `predicate`, its first pattern
/// having `rows` rows: none, or their rows to share. Where the query is split
/// at a fast path's pattern, its rows are all of that path's (no place of the
/// pattern narrowing them) - a `GROUP BY` answered on ids, its groups each run
/// through the rest (OKN's `scales/case-duration`, 1.26 million groups, each
/// then run through three lookups); the others are given whole - the groups
/// a join builds of, its right split (`scales/booking-to-hearing`,
/// `sockg/avg_temp_increase`). `None` where workers could not be given what
/// it needs: a value no worker can be given.
fn shared_rows(dataset: &Dataset<'_>, predicate: &ox::NamedNode, rows: usize) -> Option<Option<SentRows>> {
    let fast = dataset.state.fast.borrow().clone();
    let split = match predicate.as_str().strip_prefix(super::fast::FAST_PREDICATE) {
        Some(n) => Some(n.parse::<usize>().ok()?),
        None => None,
    };
    if fast.is_empty() {
        return split.is_none().then_some(None);
    }
    let mut paths = Vec::with_capacity(fast.len());
    for (i, path) in fast.iter().enumerate() {
        let pairs = path.rows(dataset).ok()?;
        if split == Some(i) && pairs.len() != rows {
            return None;
        }
        let mut terms = Terms::default();
        paths.push(pairs.iter().map(|(s, o)| Some((Sent::of(s, &mut terms)?, Sent::of(o, &mut terms)?))).collect::<Option<Vec<_>>>()?);
    }
    Some(Some(Arc::new(Given { paths, split })))
}

/// A worker's answer: its variables and rows.
type Run = (Arc<[ox::Variable]>, Vec<QuerySolution>);

/// The first triple pattern of `p`, if every row of `p` is one of its rows
/// run through the rest in turn, in their order (or, `free`, in any order);
/// the values a row before it sets - a `VALUES` of one row, constants a
/// `BIND` over it gives - put in `set`. Not one that a `BIND` before it sets
/// by an expression: its rows could not be counted.
fn first_triple<'p>(
    p: &'p mut GraphPattern,
    free: bool,
    set: &mut Vec<(Variable, GroundTerm)>,
    joined: &mut bool,
) -> Option<&'p mut TriplePattern> {
    let GraphPattern::Bgp { patterns } = first_bgp(p, free, set, joined)? else { unreachable!("a pattern of one triple") };
    Some(&mut patterns[0])
}

/// The pattern of one triple [`first_triple`] finds.
fn first_bgp<'p>(
    p: &'p mut GraphPattern,
    free: bool,
    set: &mut Vec<(Variable, GroundTerm)>,
    joined: &mut bool,
) -> Option<&'p mut GraphPattern> {
    let mut computed = Vec::new();
    let bgp = first_of(p, free, set, &mut computed, joined)?;
    let GraphPattern::Bgp { patterns } = &*bgp else { unreachable!("a pattern of one triple") };
    let reads = |term: &TermPattern| matches!(term, TermPattern::Variable(v) if computed.contains(v));
    (!reads(&patterns[0].subject) && !reads(&patterns[0].object)).then_some(bgp)
}

/// The first patterns of `p` that have one row each made into a `VALUES` of
/// that row, its values set before the rest as a `BIND` of a constant sets
/// them: the rest is then split at the next ([`first_triple`]), which may have
/// many (OKN's `sockg/avg_temp_increase`: the one parameter labelled
/// `air_temp_degc`, then 132,762 measurements of it). The rows are the same,
/// in the same order. Returns the patterns bound; `None` for a row of a
/// blank node or a triple term.
fn one_rows_bound(p: &mut GraphPattern, free: bool, dataset: &Dataset<'_>) -> Option<Vec<TriplePattern>> {
    let mut bound = Vec::new();
    for _ in 0..ONE_ROWS {
        let mut set = Vec::new();
        let Some(bgp) = first_bgp(p, free, &mut set, &mut false) else { break };
        let GraphPattern::Bgp { patterns } = &*bgp else { unreachable!("a pattern of one triple") };
        let t = patterns[0].clone();
        let NamedNodePattern::NamedNode(predicate) = &t.predicate else { break };
        if predicate.as_str().starts_with(super::fast::FAST_PREDICATE) || rows_of(dataset, &t, predicate, &set)? != 1 {
            break;
        }
        let (s, o) = (pattern_node(dataset, &t.subject, &set)?, pattern_node(dataset, &t.object, &set)?);
        let p = dataset.internalize_term(predicate.clone().into()).ok()?;
        let quad = dataset.internal_quads_for_pattern(s.as_ref(), Some(&p), o.as_ref(), Some(None)).next()?.ok()?;
        let (mut variables, mut row) = (Vec::new(), Vec::new());
        for (place, node) in [(&t.subject, quad.subject), (&t.object, quad.object)] {
            let TermPattern::Variable(v) = place else { continue };
            if set.iter().any(|(w, _)| w == v) || variables.contains(v) {
                continue;
            }
            row.push(Some(match dataset.externalize_term(node).ok()? {
                ox::Term::NamedNode(n) => GroundTerm::NamedNode(n),
                ox::Term::Literal(l) => GroundTerm::Literal(l),
                _ => return None,
            }));
            variables.push(v.clone());
        }
        *bgp = GraphPattern::Values { variables, bindings: vec![row] };
        bound.push(t);
    }
    Some(bound)
}

/// Whether the rows of `split`, the pattern a query is split at ([`first_triple`]),
/// come in the order one thread gives them, its first pattern's in turn: so
/// unless it is found under a join, which `spareval`'s optimizer orders by its
/// own estimates - its smaller side built, the other probed, or run once a
/// row of the side before it - and where it is, so if that pattern is found
/// once, on the side probed in order of every join, in what one thread runs
/// (`whole`) and what the workers run (`split`). `ones`: patterns of one row
/// ([`one_rows_bound`]), a lateral's left that gives its right's rows in order.
fn split_in_order(whole: &GraphPattern, split: &GraphPattern, ones: &[TriplePattern]) -> bool {
    let mut joined = false;
    let Some(t) = first_triple(&mut split.clone(), false, &mut Vec::new(), &mut joined).cloned() else { return true };
    if !joined {
        return true;
    }
    let sparopt = |t: &TriplePattern| SparoptPattern::from(&GraphPattern::Bgp { patterns: vec![t.clone()] });
    let (t, ones) = (sparopt(&t), ones.iter().map(sparopt).collect::<Vec<_>>());
    [whole, split].into_iter().all(|p| {
        let planned = sparopt::Optimizer::optimize_graph_pattern(SparoptPattern::from(p));
        limits::now();
        occurrences(&planned, &t) == 1 && probed(&planned, &t, &ones)
    })
}

type SparoptPattern = sparopt::algebra::GraphPattern;

/// Whether `t` is in `p` on the side probed of each join above it - a hash
/// join's right, a lateral's, an `OPTIONAL`'s or a `MINUS`'s left, or a
/// lateral's right after one row at the most (`ones`, patterns of one row) -
/// and under nothing that orders, groups or unites rows.
fn probed(p: &SparoptPattern, t: &SparoptPattern, ones: &[SparoptPattern]) -> bool {
    match p {
        SparoptPattern::QuadPattern { .. } => p == t,
        SparoptPattern::Join { left, right, .. } => occurrences(left, t) == 0 && probed(right, t, ones),
        SparoptPattern::Lateral { left, right } if occurrences(left, t) == 0 && one_row_at_most(left, ones) => probed(right, t, ones),
        SparoptPattern::Lateral { left, right }
        | SparoptPattern::LeftJoin { left, right, .. }
        | SparoptPattern::Minus { left, right, .. } => occurrences(right, t) == 0 && probed(left, t, ones),
        SparoptPattern::Filter { inner, .. }
        | SparoptPattern::Extend { inner, .. }
        | SparoptPattern::Project { inner, .. }
        | SparoptPattern::Distinct { inner }
        | SparoptPattern::Slice { inner, .. } => probed(inner, t, ones),
        _ => false,
    }
}

/// Whether `p` gives one row at the most: a `VALUES` of one, a pattern of `ones`, and what is
/// made of them alone.
fn one_row_at_most(p: &SparoptPattern, ones: &[SparoptPattern]) -> bool {
    match p {
        SparoptPattern::QuadPattern { .. } => ones.contains(p),
        SparoptPattern::Values { bindings, .. } => bindings.len() <= 1,
        SparoptPattern::Join { left, right, .. } | SparoptPattern::Lateral { left, right } => {
            one_row_at_most(left, ones) && one_row_at_most(right, ones)
        }
        SparoptPattern::Filter { inner, .. }
        | SparoptPattern::Extend { inner, .. }
        | SparoptPattern::Project { inner, .. }
        | SparoptPattern::Distinct { inner } => one_row_at_most(inner, ones),
        _ => false,
    }
}

/// How many times `t` is a pattern of `p`'s, not counting those in its expressions.
fn occurrences(p: &SparoptPattern, t: &SparoptPattern) -> usize {
    match p {
        SparoptPattern::QuadPattern { .. } => usize::from(p == t),
        SparoptPattern::Join { left, right, .. }
        | SparoptPattern::Lateral { left, right }
        | SparoptPattern::LeftJoin { left, right, .. }
        | SparoptPattern::Minus { left, right, .. } => occurrences(left, t) + occurrences(right, t),
        SparoptPattern::Union { inner } => inner.iter().map(|q| occurrences(q, t)).sum(),
        SparoptPattern::Filter { inner, .. }
        | SparoptPattern::Extend { inner, .. }
        | SparoptPattern::OrderBy { inner, .. }
        | SparoptPattern::Project { inner, .. }
        | SparoptPattern::Distinct { inner }
        | SparoptPattern::Reduced { inner }
        | SparoptPattern::Slice { inner, .. }
        | SparoptPattern::Group { inner, .. }
        | SparoptPattern::Service { inner, .. } => occurrences(inner, t),
        SparoptPattern::Path { .. } | SparoptPattern::Graph { .. } | SparoptPattern::Values { .. } => 0,
    }
}

/// The first patterns of one row each that [`one_rows_bound`] binds at the most.
const ONE_ROWS: usize = 4;

/// Whether `p` reads nothing but fast paths' rows, worked out already and
/// given to every worker whole ([`shared_rows`]), and constants: the left of
/// a join whose right a query may be split at, which each worker then builds
/// on its own, the same rows in the same order.
fn given_only(p: &GraphPattern) -> bool {
    match p {
        GraphPattern::Bgp { patterns } => patterns
            .iter()
            .all(|t| matches!(&t.predicate, NamedNodePattern::NamedNode(n) if n.as_str().starts_with(super::fast::FAST_PREDICATE))),
        GraphPattern::Values { .. } => true,
        GraphPattern::Project { inner, .. } | GraphPattern::Extend { inner, .. } => given_only(inner),
        GraphPattern::Filter { inner, expr } => !super::reorder::has_exists(expr) && given_only(inner),
        _ => false,
    }
}

/// Whether `p` is one row - a `VALUES` of one or no pattern, `BIND`s over it, two such
/// joined - its values put in `set`, or, set by an expression, in `computed`.
fn one_row(p: &GraphPattern, set: &mut Vec<(Variable, GroundTerm)>, computed: &mut Vec<Variable>) -> bool {
    match p {
        GraphPattern::Values { variables, bindings } if bindings.len() == 1 => {
            set.extend(variables.iter().zip(&bindings[0]).filter_map(|(v, t)| Some((v.clone(), t.clone()?))));
            true
        }
        GraphPattern::Bgp { patterns } => patterns.is_empty(),
        GraphPattern::Lateral { left, right } | GraphPattern::Join { left, right } => {
            one_row(left, &mut Vec::new(), &mut Vec::new())
                && one_row(right, &mut Vec::new(), &mut Vec::new())
                && one_row(left, set, computed)
                && one_row(right, set, computed)
        }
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
    joined: &mut bool,
) -> Option<&'p mut GraphPattern> {
    if let GraphPattern::Bgp { patterns } = &*p {
        // A store's predicate, or a fast path's groups found already ([`shared_rows`]).
        let one = patterns.len() == 1
            && matches!(&patterns[0].predicate, NamedNodePattern::NamedNode(n)
                if !n.as_str().starts_with("urn:x-beakgraph:") || n.as_str().starts_with(super::fast::FAST_PREDICATE));
        return one.then_some(p);
    }
    match p {
        // A join is built of one side and gives the other's rows in their order, each with the
        // built side's it matches: where every worker builds the same side, the other is split -
        // where `spareval` builds that one ([`split_in_order`]).
        GraphPattern::Join { left, right } if given_only(left) || given_only(right) || free => {
            if !given_only(left) && !given_only(right) {
                return first_of(left, free, set, computed, joined);
            }
            *joined = true;
            let other = if given_only(left) { right } else { left };
            first_of(other, free, set, computed, joined)
        }
        GraphPattern::Project { inner, .. }
        | GraphPattern::Filter { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::Minus { left: inner, .. } => first_of(inner, free, set, computed, joined),
        // One row before the rest - a VALUES of one, BINDs over it: its row with each of theirs.
        GraphPattern::Lateral { left, right } if one_row(left, &mut Vec::new(), &mut Vec::new()) => {
            one_row(left, set, computed);
            first_of(right, free, set, computed, joined)
        }
        GraphPattern::Lateral { left, .. } => first_of(left, free, set, computed, joined),
        GraphPattern::LeftJoin { left, .. } if free => first_of(left, free, set, computed, joined),
        _ => None,
    }
}

/// How many rows the triple pattern `t` (its predicate `predicate`) has in
/// the default graph of `dataset`, its variables in `set` the values given
/// there - the rows the evaluator asks for; `None` for one of a blank node or
/// a triple term.
fn rows_of(dataset: &Dataset<'_>, t: &TriplePattern, predicate: &ox::NamedNode, set: &[(Variable, GroundTerm)]) -> Option<usize> {
    let (s, o) = (pattern_node(dataset, &t.subject, set)?, pattern_node(dataset, &t.object, set)?);
    // A group's rows found already, each its unit and its values: as many as there are groups,
    // not made to be counted.
    if let Some(n) = predicate.as_str().strip_prefix(super::fast::FAST_PREDICATE).and_then(|n| n.parse::<usize>().ok())
        && let Some(super::fast::Fast::Rows(rows)) = dataset.state.fast.borrow().get(n)
    {
        let unit = super::node_of(dataset.bg, ox::NamedNode::new_unchecked(super::fast::FAST_UNIT).into()).ok()?;
        if o.is_none() && s.as_ref().is_none_or(|s| *s == unit) {
            return Some(rows.len());
        }
    }
    let p = dataset.internalize_term(predicate.clone().into()).ok()?;
    Some(dataset.internal_quads_for_pattern(s.as_ref(), Some(&p), o.as_ref(), Some(None)).count())
}

/// The node a place of a triple pattern is bound to - a constant, or a variable `set` gives a
/// value - or `Some(None)` for a free one; `None` for a blank node or a triple term.
fn pattern_node(dataset: &Dataset<'_>, term: &TermPattern, set: &[(Variable, GroundTerm)]) -> Option<Option<Node>> {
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
    let start = given(&dataset, sent, &Made::default(), start, len);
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
    let token = child(options);
    let _watching = limits::within_worker(&token, options.cancellation.as_ref());
    evaluator = evaluator.with_cancellation_token(token);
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

    /// A join built of groups found already gives its right's rows in their
    /// order, each with the groups it matches: every worker given the groups
    /// whole, the right is split (OKN's `scales/booking-to-hearing`). A first
    /// pattern of one row is bound as a `VALUES` of it, and the query split at
    /// the next (`sockg/avg_temp_increase`), a group's rows from workers too.
    /// The rows one thread gives, in its order.
    #[test]
    fn a_join_of_groups_found_already_and_a_first_pattern_of_one_row_are_split_past() {
        let store = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/gen/gen.h5");
        let bg = BeakGraph::open(store).unwrap();
        let p = "PREFIX p: <http://example.org/prop/> ";
        let one_thread = QueryOptions { one_thread: true, ..Default::default() };
        let options = QueryOptions::default();
        let threads = crate::par::threads(0) >= 2;
        // Two patterns of one row each, the second one row once the first is bound.
        let item = "BIND(<http://example.org/item/03458> AS ?n) ?k p:name0 ?n . ?k p:name0 ?m .";
        let group = "{ SELECT ?s (COUNT(*) AS ?c) WHERE { ?s p:value0 ?w } GROUP BY ?s }";
        let split = [
            format!("SELECT DISTINCT ?s ?q ?c WHERE {{ ?s p:link0 ?o . ?o ?q ?z . {group} FILTER(?c > 0) }}"),
            format!("SELECT * WHERE {{ {item} ?s p:link0 ?o . ?o ?q ?z }}"),
            format!("SELECT ?s ?q ?c WHERE {{ {item} ?s p:link0 ?o . ?o ?q ?z . {group} }}"),
        ];
        for q in &split {
            let query = bg.parse_query(&format!("{p}{q}")).unwrap();
            let want = rows(bg.evaluate(&query, &one_thread).unwrap());
            assert!(!want.is_empty(), "{q}");
            let (planned, dataset, _, recipe) = bg.plan(&query, &options, Vec::new(), None).unwrap();
            match run(&bg, &planned, &dataset, &recipe, &options, false) {
                Some(results) => assert_eq!(rows(results.unwrap()), want, "{q}"),
                None => assert!(!threads, "split: {q}"),
            }
            assert_eq!(rows(bg.evaluate(&query, &options).unwrap()), want, "{q}");
            let json = |options: &QueryOptions| {
                bg.evaluate_then(&query, options, Some(QueryResultsFormat::Json), |answer| {
                    let mut out = Vec::new();
                    answer.unwrap().write(QueryResultsFormat::Json, &mut out).unwrap();
                    out
                })
            };
            assert_eq!(json(&options), json(&one_thread), "streamed: {q}");
        }
        // A join that spareval builds of the block and probes with the groups: their order, not
        // the block's - the block is not split.
        let built = "SELECT ?s ?o ?c WHERE { ?s p:link0 ?o . { SELECT ?s (COUNT(*) AS ?c) WHERE { ?s ?q ?w } GROUP BY ?s } }";
        let query = bg.parse_query(&format!("{p}{built}")).unwrap();
        let want = rows(bg.evaluate(&query, &one_thread).unwrap());
        assert!(want.len() > 100, "{built}");
        let (planned, dataset, _, recipe) = bg.plan(&query, &options, Vec::new(), None).unwrap();
        assert!(run(&bg, &planned, &dataset, &recipe, &options, false).is_none(), "{built}");
        assert_eq!(rows(bg.evaluate(&query, &options).unwrap()), want, "{built}");
        // Aggregates of expressions, which no group on ids takes: their rows from workers.
        let grouped = [
            format!(
                "SELECT ?g (MAX(STRLEN(STR(?z))) AS ?l) (SAMPLE(?q) AS ?e) WHERE {{ {item} ?s p:link0 ?o . ?o ?q ?z }} GROUP BY (STR(?o) AS ?g)"
            ),
            format!(
                "SELECT ?g (MAX(STRLEN(STR(?z))) AS ?l) (SAMPLE(?q) AS ?e) (SUM(?c) AS ?t) \
                 WHERE {{ {item} ?s p:link0 ?o . ?s ?q ?z . {group} }} GROUP BY (STR(?s) AS ?g)"
            ),
        ];
        for q in &grouped {
            let query = bg.parse_query(&format!("{p}{q}")).unwrap();
            let want = rows(bg.evaluate(&query, &one_thread).unwrap());
            assert!(!want.is_empty(), "{q}");
            assert_eq!(rows(bg.evaluate(&query, &options).unwrap()), want, "{q}");
            if threads {
                let plan = bg.explain(&query, &options).unwrap();
                assert!(plan.contains("StaticBindings") && !plan.contains("Aggregate"), "{q}\n{plan}");
            }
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
            let first = first_triple(pattern, false, &mut set, &mut false).expect("a first pattern").clone();
            let NamedNodePattern::NamedNode(predicate) = first.predicate.clone() else { panic!("a predicate") };
            rows_of(&dataset, &first, &predicate, &set).unwrap()
        };
        assert_eq!(count("SELECT * WHERE { ?s p:link0 ?o }"), 344);
        assert_eq!(count("SELECT * WHERE { VALUES ?o { <http://example.org/item/04336> } ?s p:link0 ?o }"), 2);
    }

    /// A run that fails is the last chunk taken, and one that panics panics
    /// where the rows are taken; the workers that wait - to send what is ahead
    /// of the run being taken, to begin a run - are woken by either.
    #[test]
    fn a_failed_run_is_the_last_and_wakes_the_workers() {
        for panics in [false, true] {
            let shared = Shared::new(1, 1);
            let (to, from) = channel::<Chunk<Vec<QuerySolution>>>();
            let mut in_order = InOrder::new(from, Arc::clone(&shared), 9);
            let stopped = std::thread::scope(|scope| {
                let waiting: Vec<_> = (1..4)
                    .map(|run| {
                        let (shared, to) = (&shared, to.clone());
                        // As many as may wait, then one more: it waits for the rows before.
                        scope.spawn(move || {
                            while shared.may_send(run) {
                                to.send((run, Ok(Vec::new()), false)).unwrap();
                            }
                        })
                    })
                    .collect();
                let failure = if panics { Failure::Panic(Box::new("a worker's")) } else { Failure::Error(QueryEvaluationError::Cancelled) };
                to.send((0, Err(failure), true)).unwrap();
                let taken = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| in_order.next_chunk()));
                match taken {
                    Ok(chunk) => assert!(!panics && matches!(chunk, Some(Err(QueryEvaluationError::Cancelled)))),
                    Err(payload) => assert!(panics && payload.downcast_ref::<&str>() == Some(&"a worker's")),
                }
                assert!(in_order.next_chunk().is_none(), "nothing after it");
                waiting.into_iter().map(|w| w.join().unwrap()).count()
            });
            assert_eq!(stopped, 3);
        }
    }
}
