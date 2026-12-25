//! SPARQL 1.1 and 1.2 queries over a store (feature `sparql`).
//!
//! `spargebra` parses a query, `spareval` evaluates it and `sparesults` writes
//! its results. The evaluation runs on the store's ids: a term the query
//! names is looked up once, the indexes are scanned on ids, joins compare
//! ids, and a term is extracted from the dictionary only when an expression
//! or the results need it. A triple term's parts are read as ids from the
//! store's `tripleTerms`, so a pattern such as `<<( ?s ?p ?o )>>` binds the
//! terms the store holds, not copies of them rebuilt from their values.
//!
//! The dataset is the reference's (`BGDatasetGraph`, `QueryEngineBG.dynamicDataset`):
//!
//! - the default graph is the store's default graph, not the union of its graphs;
//! - `GRAPH ?g` ranges over the named graphs;
//! - [`UNION_GRAPH`] names the union of the named graphs, each triple once, in
//!   `GRAPH` and in `FROM`; [`DEFAULT_GRAPH`] names the default graph;
//! - `FROM` makes the default graph the merge of the graphs it lists, each
//!   triple once; `FROM NAMED` alone leaves it empty; with either clause the
//!   named graphs are the ones `FROM NAMED` lists and the store holds;
//! - the protocol's `default-graph-uri` and `named-graph-uri` ([`QueryOptions`])
//!   replace the query's clauses.
//!
//! Terms go out as the reference gives them: document-relative IRIs resolved
//! against the base if the store has one ([`BeakGraph::set_base`]) and as
//! stored if not, language tags in the case Jena gives them (`en-US`), in
//! results and in expressions alike - `LANG` is `"en-US"` - and a query's own
//! tags are given that case too, as Jena's parser does. A query's relative
//! IRIs are resolved against the base. A number an expression computes is
//! written as Jena writes one: a decimal with a point (`6.0`), a double with
//! an exponent (`3.0e0`), a float as Java does. Where Jena keeps the term it
//! was given or was written with - `MIN`, `MAX`, `SAMPLE`, `SUM` of one value,
//! `SUBJECT`, `PREDICATE`, `OBJECT`, `IF`, `COALESCE`, unary `+`, `+01`,
//! `STRDT`, a cast to a literal's own type, a cast by lexical form
//! (`xsd:double("+33.3300")`) - so does this module (`stored`).
//!
//! The evaluation is SPARQL's where `spareval`'s is not and the reference's
//! Jena follows the W3C suites (`scope`): `GRAPH ?g` evaluates its pattern in
//! each named graph, `?g` unbound inside; a zero-length path from a constant
//! gives the constant; `BNODE(str)` is one node for a string in a solution;
//! `GROUP_CONCAT` concatenates `STR` of its values. The parser's verdicts are
//! the grammar's where `spargebra`'s are not (`syntax`). `CONSTRUCT` builds
//! its triples as Jena's `TemplateLib` does, in the template's order;
//! `DESCRIBE` gives them in the order Jena's does. Where they differ:
//!
//! - literals of mixed types order otherwise; NaN is neither less than a number
//!   nor greater, as XPath has it, there greater than any; a product or a
//!   quotient of more than a million digits has no value;
//! - the fields of a date-time are numbers, as XPath has them: `MONTH` gives
//!   `5`, there `"05"^^xsd:integer`, as the literal has it; and at `24:00:00`
//!   they are the next day's, at hour 0, there the same day's, at hour 24;
//! - where Jena is not SPARQL, this module is: `BNODE(str)` is not a new node
//!   in each expression of a solution, and a zero-length path joins a term
//!   to itself whether it is in a triple or not;
//!
//! A collection in a query is an `rdf:first` / `rdf:rest` list, as SPARQL
//! has it, unless rdf-array is on ([`BeakGraph::set_rdf_array`]). On,
//! RDF-array sequences are SPARQL-array's (the reference's `RDFARRY.md`): a
//! collection in a pattern is a sequence pattern - constants, variables,
//! nested patterns, `undef`, the gaps `...` and `...?rest` - matched on ids
//! against the stored sequences; `UNNEST(s AS ?x AT ?i)`, `SEQ(...)`,
//! `SEQLEN`, `isSEQ`, `s[i]`, `s[m...n]`, `x IN s`, `=` and `sameTerm` on
//! sequences, `ORDER BY` in their order; a sequence in a `CONSTRUCT`
//! template. On or off, a store's sequences are terms a query finds,
//! compares and orders, and results give them in every format
//! ([`sequence_of`] reads one back from a solution). By `=` and `IN` two are
//! equal if they are the same terms, and one is unequal to anything else.
//! Where they differ from the reference: they come in the store's order, by
//! their elements' values, there by their lexical forms.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use oxrdf as ox;
use oxrdf::Variable;
pub use sparesults::QueryResultsFormat;
use sparesults::QueryResultsSerializer;
use spareval::{
    ExpressionTerm, InternalQuad, QueryDatasetSpecification, QueryEvaluationError, QueryEvaluator, QuerySolutionIter, QueryTripleIter,
    QueryableDataset,
};
pub use spareval::{QueryResults, QuerySolution};
pub use spargebra::Query;
use spargebra::SparqlParser;
use spargebra::algebra::{Expression, Function, GraphPattern};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

use crate::dict::IdSpace;
use crate::index::Bound;
use crate::javafmt;
use crate::memory::Meter;
use crate::rdf::format_language_tag;
use crate::store::{BeakGraph, QuadIds};
use crate::term::{DEFAULT_GRAPH, DEFAULT_GRAPH_NODE, Term, UNION_GRAPH};
use crate::{Error, Result};

mod array;
mod chain;
mod depth;
mod fast;
mod group;
pub(crate) mod limits;
mod numeric;
mod order;
mod parallel;
mod pattern;
#[cfg(feature = "endpoint")]
pub(crate) mod plain;
mod product;
mod range;
mod reorder;
pub(crate) use reorder::Planning;
mod results;
mod scope;
mod seq;
mod spatial;
mod steps;
mod stored;
mod syntax;
mod temporal;
mod timsort;
mod walk;
mod wide;

#[cfg(feature = "endpoint")]
pub(crate) use seq::term_of;
pub use seq::{SEQUENCE, sequence_of};

/// What a query reads besides its text: the SPARQL protocol's dataset
/// parameters, which replace the query's `FROM` and `FROM NAMED` when either
/// is given, and Jena's union default graph.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueryOptions {
    /// `default-graph-uri`: the graphs whose merge is the default graph.
    pub default_graphs: Vec<String>,
    /// `named-graph-uri`: the named graphs.
    pub named_graphs: Vec<String>,
    /// The default graph is the union of the named graphs (Jena's `unionDefaultGraph`).
    pub union_default_graph: bool,
    /// Evaluate as `spareval` plans a query alone: no aggregate or `DISTINCT`
    /// read off the index, no range filter read as a range of ids, no join
    /// order from the store's counts. The same answers, for comparison.
    pub plain: bool,
    /// Evaluate on the thread that asks only: no query split among workers.
    /// The same answers, in the same order.
    pub one_thread: bool,
    /// A switch that stops the evaluation: once it is thrown, the results end in an error.
    pub cancellation: Option<Cancellation>,
}

/// A query's stop switch, shared between the evaluation and whoever may stop
/// it: an endpoint's time limit, a client gone. Any two compare equal - a
/// switch is not part of what a query asks.
#[derive(Clone, Default)]
pub struct Cancellation(spareval::CancellationToken, Arc<Mutex<Vec<spareval::CancellationToken>>>, Arc<Steps>);

/// How many steps a [`Cancellation`] allows, and whether they were used up;
/// and what else it asks as they are taken.
#[derive(Default)]
struct Steps {
    most: Option<u64>,
    spent: std::sync::atomic::AtomicBool,
    check: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    memory: Option<Arc<Meter>>,
}

impl Cancellation {
    /// A switch not thrown.
    pub fn new() -> Self {
        Self::default()
    }

    /// A switch that throws itself once the thread that evaluates
    /// ([`BeakGraph::evaluate_then`]) has copied `most` terms from one
    /// solution to another, which an evaluation does whatever it computes:
    /// a bound on its work, and on what it may hold. A long text an
    /// expression reads or gives counts as one for each 64 bytes of it.
    pub fn after(most: u64) -> Self {
        Cancellation(spareval::CancellationToken::new(), Arc::default(), Arc::new(Steps { most: Some(most), ..Steps::default() }))
    }

    /// The switch, throwing itself once `check` says so, which the
    /// evaluation ([`BeakGraph::evaluate_then`]) asks as it goes, on each
    /// thread it runs on: at every 64 terms it copies, or 4 KiB of text. For a
    /// bound only who evaluates can tell, such as the memory a thread has
    /// taken. A clone made before does not ask.
    pub fn with_check(self, check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        let steps = Steps { check: Some(Arc::new(check)), ..self.asks() };
        Cancellation(self.0, self.1, Arc::new(steps))
    }

    /// The switch, throwing itself once the evaluation
    /// ([`BeakGraph::evaluate_then`]) holds more than `most` bytes of memory,
    /// on all the threads it runs on: what is counted by the binary's
    /// allocator, a [`Metered`](crate::memory::Metered) - without one
    /// ([`is_metered`](crate::memory::is_metered)) nothing is. It is looked at
    /// as the evaluation goes, which may be over by the last growth of one
    /// table. What the store keeps for other queries is not counted. A clone
    /// made before does not ask.
    pub fn with_memory(self, most: u64) -> Self {
        let steps = Steps { memory: Some(Meter::new(most)), ..self.asks() };
        Cancellation(self.0, self.1, Arc::new(steps))
    }

    /// What it asks, to be asked with more.
    fn asks(&self) -> Steps {
        Steps { most: self.2.most, spent: self.is_spent().into(), check: self.2.check.clone(), memory: self.2.memory.clone() }
    }

    /// Whether it has a check to ask ([`Cancellation::with_check`], [`Cancellation::with_memory`]).
    fn checks(&self) -> bool {
        self.2.check.is_some() || self.2.memory.is_some()
    }

    /// What its check says: `false` without one.
    fn check(&self) -> bool {
        self.is_over_memory() || self.2.check.as_ref().is_some_and(|check| check())
    }

    /// What counts the memory of what it stops, if it is limited.
    fn meter(&self) -> Option<&Arc<Meter>> {
        self.2.memory.as_ref()
    }

    /// Whether more memory was held than it allows ([`Cancellation::with_memory`]).
    pub fn is_over_memory(&self) -> bool {
        self.2.memory.as_ref().is_some_and(|m| m.is_over())
    }

    /// Whether it threw itself, its steps used up ([`Cancellation::after`]).
    pub fn is_spent(&self) -> bool {
        self.2.spent.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn steps(&self) -> Option<u64> {
        self.2.most
    }

    fn spend(&self) {
        self.2.spent.store(true, std::sync::atomic::Ordering::Relaxed);
        self.cancel();
    }

    /// Throws the switch: the evaluation stops at its next step, in every worker.
    pub fn cancel(&self) {
        self.0.cancel();
        for child in self.1.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            child.cancel();
        }
    }

    /// A token of a worker's own that the switch throws too. The evaluator
    /// clones its token at each lookup: workers sharing one would all count
    /// references on one cache line, which on 32 threads cost as much as the
    /// lookups themselves.
    pub(crate) fn child(&self) -> spareval::CancellationToken {
        let token = spareval::CancellationToken::new();
        self.1.lock().unwrap_or_else(|e| e.into_inner()).push(token.clone());
        // Thrown before it was listed: thrown now (`cancel` lists under the same lock after it throws).
        if self.is_cancelled() {
            token.cancel();
        }
        token
    }

    /// Whether the switch has been thrown.
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// The evaluator's token the switch throws.
    pub(crate) fn token(&self) -> spareval::CancellationToken {
        self.0.clone()
    }
}

impl std::fmt::Debug for Cancellation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Cancellation").field(&self.is_cancelled()).finish()
    }
}

impl PartialEq for Cancellation {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Cancellation {}

/// The IRIs of the functions the reference's SPARQL engine has, one a line:
/// Jena's global registry and BeakGraph's `geof:sfIntersects`, as
/// `testdata/java/ListFunctions.java` lists them from BeakGraph 0.20.0.
const JENA_FUNCTIONS: &str = include_str!("sparql/jena-functions.txt");

/// The functions `query` calls that the reference's Jena does not have
/// either. Jena binds such a call to nothing, so that each evaluation is an
/// error - a variable it binds left unbound, a filter on it false - where
/// spareval refuses the query; OKN's examples call GraphDB's `ofn:asDays`.
/// A function Jena has and this does not is still refused, so that no answer
/// differs from the reference's without a word.
fn unknown_functions(query: &mut Query) -> Vec<ox::NamedNode> {
    let known: HashSet<&str> = JENA_FUNCTIONS.lines().collect();
    let mut found: Vec<ox::NamedNode> = Vec::new();
    let mut note = |e: &mut Expression| {
        if let Expression::FunctionCall(Function::Custom(f), _) = e {
            let iri = f.as_str();
            // Ours (rewrites of the query) and Java's own classes are not Jena's registry's to say.
            let ours = iri.starts_with("urn:x-beakgraph:") || iri.starts_with("java:");
            if !ours && !known.contains(iri) && !found.contains(f) {
                found.push(f.clone());
            }
        }
    };
    walk::patterns(walk::pattern_of(query), &mut |p| walk::own_expressions(p, &mut |e| walk::expressions(e, &mut note)));
    found
}

/// `query`, parsed without a store, as `spargebra` reads what the SPARQL
/// grammar means by it: the dots of a prefixed name escaped where `spargebra`
/// would stop at them (see `syntax`). One too deep for `stack` bytes of stack
/// is an error, as [`BeakGraph::parse_query`] gives it.
#[cfg(feature = "endpoint")]
pub(crate) fn parse_plain(query: &str, stack: usize) -> Result<Query> {
    depth::check_text(query, stack)?;
    let escaped = syntax::dotted_names(query);
    let parsed = syntax::parse(&SparqlParser::new(), escaped.as_deref().unwrap_or(query)).map_err(Error::Query)?;
    depth::check(&parsed, false, stack)?;
    Ok(parsed)
}

/// The stack a store's queries have unless it is told otherwise
/// ([`BeakGraph::set_query_stack`]): what Rust gives a thread.
pub const QUERY_STACK: usize = 2 << 20;

/// The steps a stopped query may take again for its plan alone
/// ([`BeakGraph::explain`]): a moment's, where it computes without reading.
const PLAN_STEPS: u64 = 1 << 20;

/// What the endpoint keeps an answer to `query` under: the query spelled one
/// way whatever its comments and spacing, as the reference keeps it under
/// Jena's spelling of the query parsed (`ResultCache.key`). `spargebra`'s
/// spelling would not do: it names an aggregate's variable at random.
#[cfg(feature = "endpoint")]
pub(crate) fn query_key(query: &str) -> String {
    syntax::spelling(query).unwrap_or_else(|| query.to_owned())
}

/// The first `SERVICE` of `query` that names an endpoint and is not `SILENT`.
/// No other endpoint is called from here, so a query with one is refused as
/// it starts - where the evaluator would come to the `SERVICE` only once what
/// is before it has been evaluated, on one of OKN's examples for the whole of
/// the time limit. `SERVICE SILENT` is one solution that binds nothing, and a
/// `SERVICE ?endpoint` is an error only once it has a value.
fn called_service(query: &Query) -> Option<ox::NamedNode> {
    let mut query = query.clone();
    let mut found = None;
    walk::patterns(walk::pattern_of(&mut query), &mut |p| {
        if let GraphPattern::Service { name: NamedNodePattern::NamedNode(name), silent: false, .. } = p {
            found.get_or_insert_with(|| name.clone());
        }
    });
    found
}

impl BeakGraph {
    /// Parses a SPARQL 1.1 or 1.2 query, its relative IRIs resolved against
    /// the store's base if it has one; SPARQL-array with rdf-array on
    /// ([`BeakGraph::set_rdf_array`]). `SELECT *` lists its variables in the
    /// order Jena does, where they first bind, not sorted by name. A query too
    /// deep for the stack it has is an error ([`BeakGraph::set_query_stack`]).
    pub fn parse_query(&self, query: &str) -> Result<Query> {
        self.parse_query_as(query, self.rdf_array()).map_err(|e| match e {
            // SPARQL-array's syntax, and not merely a query that is wrong.
            Error::Query(why) if !self.rdf_array() && self.parse_query_as(query, true).is_ok() => {
                Error::Query(format!("{why} (this is SPARQL-array, and rdf-array is off)"))
            }
            e => e,
        })
    }

    fn parse_query_as(&self, query: &str, rdf_array: bool) -> Result<Query> {
        let mut parser = SparqlParser::new();
        if let Some(base) = self.base() {
            parser = parser.with_base_iri(base).map_err(|e| Error::invalid(format!("base <{base}>: {e}")))?;
        }
        let stack = self.query_stack();
        depth::check_text(query, stack)?;
        // Before a translation, which writes its tokens apart.
        let signed = syntax::signed_numbers(query);
        let query = signed.as_deref().unwrap_or(query);
        let translated = if rdf_array { array::translate(query)? } else { None };
        if let Some(translated) = &translated {
            depth::check_text(translated, stack)?;
        }
        let text = translated.as_deref().unwrap_or(query);
        let escaped = syntax::dotted_names(text);
        let text = escaped.as_deref().unwrap_or(text);
        let mut parsed = match syntax::parse(&parser, text) {
            Ok(parsed) => parsed,
            Err(e) => syntax::retry(&parser, text, stack).ok_or(Error::Query(e))?,
        };
        depth::check(&parsed, true, stack)?;
        syntax::check(text, &parsed)?;
        syntax::template_order(&parser, text, &mut parsed);
        if selects_star(query)
            && let Query::Select { pattern, .. } = &mut parsed
        {
            let toks = array::lex(text).unwrap_or_default();
            order_star(pattern, &syntax::labels(&toks));
        }
        Ok(parsed)
    }

    /// Parses and evaluates a SPARQL query over the store.
    ///
    /// ```
    /// use beakgraph::BeakGraph;
    /// use beakgraph::sparql::{QueryResults, QueryResultsFormat, write_results};
    ///
    /// let bg = BeakGraph::open("../../testdata/appendix_a/appendixA.h5")?;
    /// let QueryResults::Solutions(rows) = bg.query("SELECT ?o WHERE { <http://ex/s1> <http://ex/lang> ?o }")? else {
    ///     unreachable!("a SELECT")
    /// };
    /// assert_eq!(rows.count(), 4);
    ///
    /// let results = bg.query("SELECT ?s (COUNT(*) AS ?n) WHERE { ?s ?p ?o } GROUP BY ?s")?;
    /// write_results(results, QueryResultsFormat::Json, std::io::stdout().lock())?;
    /// # Ok::<_, beakgraph::Error>(())
    /// ```
    pub fn query(&self, query: &str) -> Result<QueryResults<'_>> {
        self.evaluate(&self.parse_query(query)?, &QueryOptions::default())
    }

    /// Evaluates a parsed query, over the dataset its clauses and `options`
    /// make. A remote store's read that fails is an error: of this call, or
    /// of the result being read, which is then the last.
    pub fn evaluate(&self, query: &Query, options: &QueryOptions) -> Result<QueryResults<'_>> {
        crate::remote::caught(|| self.evaluate_unguarded(query, options)).map(guarded)
    }

    fn evaluate_unguarded(&self, query: &Query, options: &QueryOptions) -> Result<QueryResults<'_>> {
        self.evaluate_with(query, options, Vec::new(), None).map(Answer::results)
    }

    /// [`BeakGraph::evaluate`], its answer handed to `then` within the call,
    /// to be written in `format`: a query split among workers may then be
    /// answered as [`Answer::Written`], its rows written by the workers that
    /// found them, in their order, put out as they come - an answer of
    /// millions of rows made and written on every thread. What `then`
    /// returns is returned. A cancellation in `options` stops what this
    /// thread computes too, not only what it reads, until the call ends.
    pub fn evaluate_then<R>(
        &self,
        query: &Query,
        options: &QueryOptions,
        format: Option<QueryResultsFormat>,
        then: impl FnOnce(Result<Answer<'_>>) -> R,
    ) -> R {
        let _watching = options.cancellation.as_ref().map(limits::within);
        std::thread::scope(|scope| {
            let streaming = format.map(|f| (scope, f));
            let answer = crate::remote::caught(|| self.evaluate_with(query, options, Vec::new(), streaming)).map(|answer| match answer {
                Answer::Results(results) => Answer::Results(guarded(results)),
                written => written,
            });
            then(answer)
        })
    }

    /// [`BeakGraph::evaluate`], the [`ESCAPED`] IRIs of `query` standing for
    /// the terms of `escaped`.
    fn evaluate_with<'e, 's>(
        &'e self,
        query: &Query,
        options: &QueryOptions,
        mut escaped: Vec<ox::Term>,
        streaming: Option<(&'s std::thread::Scope<'s, 'e>, QueryResultsFormat)>,
    ) -> Result<Answer<'e>> {
        depth::check(query, true, self.query_stack())?;
        if let Some(name) = called_service(query) {
            return Err(Error::Query(format!("The service {name} is not supported")));
        }
        if let Query::Describe { dataset, pattern, base_iri } = query {
            let select = Query::Select { dataset: dataset.clone(), pattern: pattern.clone(), base_iri: base_iri.clone() };
            return self.describe(&select, options).map(Answer::Results);
        }
        if matches!(query, Query::Construct { .. }) {
            return self.construct(query, options).map(Answer::Results);
        }
        // The top ORDER BY sorted as Jena sorts, after spareval (order.rs), and the
        // sub-SELECTs' each on its own, their solutions VALUES.
        let mut query = query.clone();
        self.sorted_subqueries(&mut query, options, &mut escaped)?;
        let top = order::take(&mut query);
        let sorting = top.as_ref().map(|t| Sorting { distinct_first: t.distinct_first() });
        let (query, dataset, evaluator, recipe) = self.plan(&query, options, escaped, sorting)?;
        // Parts of it in workers, where it can be split; the rows in their order, as one thread gives
        // them: streamed where they are read within the call and not sorted after, else gathered.
        limits::now();
        if let (Some((scope, format)), None) = (streaming, &top)
            && let Some(streamed) = parallel::stream(scope, self, &query, &dataset, &recipe, options, format)
        {
            return Ok(Answer::Written(Written(streamed)));
        }
        if let Some(results) = parallel::run(self, &query, &dataset, &recipe, options, sorting.is_some()) {
            return match (results?, top) {
                (results, Some(top)) => top.apply(results).map_err(query_error),
                (results, None) => Ok(results),
            }
            .map(Answer::Results);
        }
        limits::now();
        let mut prepared = evaluator.prepare(&query);
        // The dataset applies the clauses, by the reference's rules; spareval
        // would read a FROM list without removing what its graphs share.
        *prepared.dataset_mut() = QueryDatasetSpecification::new();
        let results = prepared.execute(dataset).map_err(query_error)?;
        match top {
            Some(top) => top.apply(results).map_err(query_error),
            None => Ok(results),
        }
        .map(Answer::Results)
    }

    /// Evaluates a parsed query to its end and describes how: the plan
    /// `spareval` ran, each step with the rows it gave and the time it took.
    /// For a `DESCRIBE`, the plan of its pattern. An evaluation that stops -
    /// cancelled, or an error - is described as far as it got, and why it
    /// stopped; one cancelled before its first row, as in a sort, by its plan
    /// alone. One cancelled while it is planned, which may take a few seconds
    /// of a large store, has no plan, and is the error.
    pub fn explain(&self, query: &Query, options: &QueryOptions) -> Result<String> {
        let _watching = options.cancellation.as_ref().map(limits::within);
        crate::remote::caught(|| self.explain_unguarded(query, options))
    }

    fn explain_unguarded(&self, query: &Query, options: &QueryOptions) -> Result<String> {
        depth::check(query, true, self.query_stack())?;
        let query = match query {
            Query::Describe { dataset, pattern, base_iri } => {
                Query::Select { dataset: dataset.clone(), pattern: pattern.clone(), base_iri: base_iri.clone() }
            }
            other => other.clone(),
        };
        let (query, dataset, evaluator, _) = self.plan(&query, options, Vec::new(), None)?;
        let evaluator = evaluator.compute_statistics();
        let explain = || {
            let mut prepared = evaluator.prepare(&query);
            *prepared.dataset_mut() = QueryDatasetSpecification::new();
            Ok(prepared.explain(dataset.clone()))
        };
        let (results, explanation) = match crate::remote::caught(explain) {
            Ok(begun) => begun,
            // A sort, or a join's table, is made before there is an explanation: it is asked for again
            // of a query that finds nothing to read. Should it compute on, it is stopped again.
            Err(e) if options.cancellation.as_ref().is_some_and(Cancellation::is_cancelled) => {
                dataset.state.reads_nothing.set(true);
                let _watching = limits::within(&Cancellation::after(PLAN_STEPS));
                return match crate::remote::caught(explain) {
                    Ok((_, plan)) => Ok(format!("{plan:?}\nstopped before its first row, its steps not counted: {e}")),
                    Err(_) => Err(e),
                };
            }
            Err(e) => return Err(e),
        };
        // What it computes may be stopped too, not only what it reads: the plan is told all the same.
        let stopped = crate::remote::caught(|| {
            match results {
                Ok(QueryResults::Solutions(mut solutions)) => solutions.find_map(std::result::Result::err),
                Ok(QueryResults::Graph(mut triples)) => triples.find_map(std::result::Result::err),
                Ok(QueryResults::Boolean(_)) => None,
                Err(e) => Some(e),
            }
            .map_or(Ok(()), |e| Err(query_error(e)))
        });
        Ok(match stopped {
            Ok(()) => format!("{explanation:?}"),
            Err(e) => format!("{explanation:?}\nstopped: {e}"),
        })
    }

    /// The query as it is evaluated, the dataset it reads, and the evaluator;
    /// `sorting` when its top `ORDER BY` was taken out, to sort its answer after.
    fn plan(
        &self,
        query: &Query,
        options: &QueryOptions,
        escaped: Vec<ox::Term>,
        sorting: Option<Sorting>,
    ) -> Result<(Query, Dataset<'_>, QueryEvaluator, Recipe)> {
        let mut query = query.clone();
        // Where spareval and Jena differ: before the rewrites below, which make the STR and DATATYPE these add exact.
        let bnode = scope::query(&mut query);
        let keeps = stored::query(&mut query, |datatype| self.dictionary().may_hold(datatype));
        let numeric = numeric::query(&mut query);
        let mut reads = rewrite::query(&mut query);
        reads.exact |= keeps.reads || numeric.sum;
        // SPARQL-array: sequence patterns made into matches, comparisons that may meet a sequence.
        let sequences = self.dictionary().num_sequences() > 0 || array::uses_sequences(&query);
        let patterns = array::finish(&mut query, sequences)?;
        let replaces = steps::query(&mut query)?;
        let mut dataset = Dataset::new(self, &query, options, reads, sequences)?;
        Rc::get_mut(&mut dataset.state).expect("a new dataset's state is its own").escaped = escaped;
        let names: Vec<ox::NamedNode> =
            dataset.state.named.iter().map(|(_, id)| ox::NamedNode::new_unchecked(format!("{NODE}{id}"))).collect();
        let is_graph = |name: &ox::NamedNode| {
            node_of(self, name.clone().into()).and_then(|node| dataset.contains_internal_graph_name(&node)).unwrap_or(false)
        };
        scope::subqueries(&mut query);
        scope::graphs(&mut query, &names, &is_graph)?;
        let compiled = patterns.iter().map(|p| dataset.compile(p)).collect::<Result<Vec<_>>>()?;
        *dataset.state.patterns.borrow_mut() = compiled;
        if !options.plain {
            // A group over a cross product grouped on one side: before the fast paths, which may then take that side.
            product::query(walk::pattern_of(&mut query));
            // Fast paths first: a pattern they answer is no other's.
            *dataset.state.fast.borrow_mut() = fast::query(&mut query, &dataset, options.cancellation.as_ref())?;
            for (predicate, values) in range::ranges(&query) {
                let numbers = self.dictionary().numbers_within(values.low.as_ref(), values.high.as_ref())?;
                let node = node_of(self, predicate.into())?;
                // The ids from the first number to the last; none when the range is empty.
                let bound = if numbers.is_empty() { Bound::Within(1, 0) } else { Bound::Within(numbers.start, numbers.end - 1) };
                dataset.state.ranges.borrow_mut().insert(node, bound);
            }
            // sfIntersects seeded from the spatial index: before the order, which puts the seed first.
            if spatial::available(self) {
                *dataset.state.spatial.borrow_mut() = spatial::query(&mut query).into_iter().map(|r| (r, None)).collect();
            }
        }
        let mut recipe = Recipe {
            reads,
            sequences,
            bnode,
            numeric: numeric.any,
            concats: keeps.concats,
            replaces,
            compared: Compared::default(),
            unknown: unknown_functions(&mut query),
        };
        let mut evaluator = functions(&dataset, &recipe);
        if !options.plain {
            // A pattern run once a row of what is before it is ordered against that row's values,
            // as the reference orders it against the first: the first row found by running what
            // is before it here, as far as its first row.
            let probe = |before: &GraphPattern| first_row(&evaluator, &dataset, before, options.cancellation.as_ref());
            let count = |pattern: &GraphPattern, cap: usize, limit: std::time::Duration| {
                rows_within(&evaluator, &dataset, pattern, options.cancellation.as_ref(), cap, limit)
            };
            let keep = |pattern: &GraphPattern| {
                let plain = !recipe.sequences && dataset.state.escaped.is_empty();
                plain.then(|| kept_rows(&evaluator, &dataset, pattern, options.cancellation.as_ref())).flatten()
            };
            // A group's rows from workers, its dates compared as the query will compare them.
            let from = match &query {
                Query::Select { dataset, .. } | Query::Ask { dataset, .. } | Query::Construct { dataset, .. } => dataset.clone(),
                Query::Describe { dataset, .. } => dataset.clone(),
            };
            let grouped = |pattern: &GraphPattern| {
                let mut group = Query::Select { dataset: None, pattern: pattern.clone(), base_iri: None };
                let compared = compare(&mut group).ok()?;
                chain::query(&mut group);
                let Query::Select { pattern: group, .. } = group else { unreachable!("made a SELECT") };
                let recipe = Recipe { compared, ..recipe.clone() };
                // Where its first pattern has few rows: run here for a while first, its groups kept where it gets through.
                let trial = || values_of(&evaluator, &dataset, pattern, options.cancellation.as_ref(), TRIAL_ROWS, TRIAL_TIME);
                parallel::group(self, &group, from.as_ref(), &dataset, &recipe, options, &trial)?.ok()
            };
            reorder::query(&mut query, &dataset, &probe, &count, &keep, &grouped, sorting)?;
        }
        // Last, so that the rewrites and plans above see the comparisons as written.
        recipe.compared = compare(&mut query)?;
        chain::query(&mut query);
        dataset.state.recording_temporal.set(recipe.compared.temporal);
        evaluator = comparing(evaluator, &dataset, recipe.compared);
        if let Some(c) = &options.cancellation {
            evaluator = evaluator.with_cancellation_token(c.0.clone());
        }
        Ok((query, dataset, evaluator, recipe))
    }
}

/// What [`BeakGraph::plan`] found a query to need of the dataset and the
/// evaluator, which a worker evaluating a part of it ([`parallel`]) makes again.
#[derive(Clone)]
struct Recipe {
    reads: rewrite::Reads,
    sequences: bool,
    bnode: bool,
    numeric: bool,
    /// The aggregates `GROUP_CONCAT(DISTINCT ...)`s were made into ([`stored::Uses::concats`]).
    concats: Vec<String>,
    replaces: bool,
    compared: Compared,
    /// The functions the reference's Jena does not have either.
    unknown: Vec<ox::NamedNode>,
}

/// What [`compare`] made of a query.
#[derive(Clone, Copy, Default)]
struct Compared {
    /// It compares dates, times and durations by `temporal`'s functions.
    temporal: bool,
    /// It calls `wide`'s functions.
    wide: bool,
}

/// Has the numbers `spareval` does not hold computed with and compared as Jena
/// does ([`wide`]), and dates, times and durations compared so ([`temporal`]).
fn compare(query: &mut Query) -> Result<Compared> {
    // The first copies operands with the comparisons in them, and the second then rewrites each.
    let wide = wide::query(query);
    Ok(Compared { temporal: temporal::query(query)?, wide })
}

/// `evaluator` with the functions of what [`compare`] made of a query over `dataset`.
fn comparing(evaluator: QueryEvaluator, dataset: &Dataset<'_>, compared: Compared) -> QueryEvaluator {
    let evaluator = if compared.wide { wide::with_functions(evaluator, &dataset.state.met) } else { evaluator };
    if compared.temporal { temporal::with_functions(evaluator, &dataset.state.temporal) } else { evaluator }
}

/// The evaluator with the functions `recipe` calls for over `dataset`, but
/// those of [`comparing`] and the cancellation.
fn functions(dataset: &Dataset<'_>, recipe: &Recipe) -> QueryEvaluator {
    // A function the reference's Jena does not have is an error where it is called, not a refusal:
    // registered first, so that the functions of ours registered after take their own IRIs.
    let mut evaluator = QueryEvaluator::new();
    for f in &recipe.unknown {
        evaluator = evaluator.with_custom_function(f.clone(), |_| None);
    }
    let mut evaluator = with_spatial_functions(evaluator);
    if let Some(slot) = &dataset.state.exact {
        evaluator = with_exact_functions(evaluator, slot);
        evaluator = stored::with_functions(evaluator, slot, &dataset.state.kept, &recipe.concats);
    }
    if recipe.numeric {
        evaluator = numeric::with_functions(evaluator, dataset.state.exact.as_ref(), &dataset.state.kept);
    }
    if recipe.bnode {
        evaluator = scope::with_bnode(evaluator);
    }
    if recipe.replaces {
        evaluator = steps::with_functions(evaluator);
    }
    if let Some(shared) = &dataset.state.seq {
        evaluator = seq::with_functions(evaluator, shared, &dataset.state.kept);
    } else if dataset.state.fast.borrow().iter().any(|f| matches!(f, fast::Fast::Rows(_) | fast::Fast::Given(_))) {
        // A group's values are given out of its tuple as a match's are.
        evaluator = seq::with_get(evaluator);
    }
    evaluator
}

/// How a query whose top `ORDER BY` was taken out ([`order::take`]) is
/// sorted after it is evaluated: what the planner may count on.
#[derive(Clone, Copy)]
pub(super) struct Sorting {
    /// Duplicates of the selected variables are removed before the sort ([`order::Top::distinct_first`]).
    pub(super) distinct_first: bool,
}

/// The prefix of the IRIs that stand for a blank node or a triple term in
/// the `VALUES` a sorted subquery is made into, numbered.
const ESCAPED: &str = "urn:x-beakgraph:escaped:";

impl BeakGraph {
    /// Each sub-SELECT of `query` with an `ORDER BY` - but under `SERVICE`,
    /// the right of `LATERAL` and in `EXISTS`, where it reads the solutions
    /// around it, and under `GRAPH ?g` but as the whole of it, which is the
    /// subquery in each named graph in turn - evaluated on its own, over the query's dataset,
    /// and sorted as Jena sorts ([`order`]), then made into the `VALUES` of
    /// its solutions, in their order: Jena evaluates it so, and `spareval`
    /// would sort it by its own order. A subquery inside it first. The terms
    /// `VALUES` cannot hold are given back, numbered as their [`ESCAPED`]
    /// IRIs are. Jena joins a subquery with modifiers to what is before it
    /// by a hash join that probes with the subquery's solutions
    /// (`JoinClassifier`: not linear), so they come first: its `VALUES` is
    /// put first in the join.
    fn sorted_subqueries(&self, query: &mut Query, options: &QueryOptions, escaped: &mut Vec<ox::Term>) -> Result<()> {
        let (dataset, base_iri) = match query {
            Query::Select { dataset, base_iri, .. } | Query::Ask { dataset, base_iri, .. } => (dataset.clone(), base_iri.clone()),
            _ => return Ok(()),
        };
        let mut p = walk::pattern_of(query);
        // The query's own modifiers are not a subquery's.
        if let GraphPattern::Slice { inner, .. } = p {
            p = inner;
        }
        if let GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } = p {
            p = inner;
        }
        if let GraphPattern::Project { inner, .. } = p {
            p = inner;
        }
        if let GraphPattern::OrderBy { inner, .. } = p {
            p = inner;
        }
        let outer = Query::Select { dataset, pattern: GraphPattern::Bgp { patterns: Vec::new() }, base_iri };
        self.subqueries(p, None, &outer, options, escaped)?;
        Ok(())
    }

    /// Says whether `p` was made into the `VALUES` of a sorted subquery.
    fn subqueries(
        &self,
        p: &mut GraphPattern,
        graph: Option<&ox::NamedNode>,
        outer: &Query,
        options: &QueryOptions,
        escaped: &mut Vec<ox::Term>,
    ) -> Result<bool> {
        if let Some(variables) = order::sorted_select(p) {
            let Query::Select { dataset, base_iri, .. } = outer else { unreachable!("made a SELECT") };
            let pattern = match graph {
                Some(g) => order::in_graph(p, g.clone().into()),
                None => p.clone(),
            };
            let sub = Query::Select { dataset: dataset.clone(), pattern, base_iri: base_iri.clone() };
            let QueryResults::Solutions(solutions) = self.evaluate_unguarded(&sub, options)? else {
                return Err(Error::Query("a subquery gave no solutions".into()));
            };
            let mut bindings = Vec::new();
            for solution in solutions {
                let solution = solution.map_err(query_error)?;
                bindings.push(variables.iter().map(|v| solution.get(v).map(|t| ground(t, escaped))).collect());
            }
            *p = GraphPattern::Values { variables, bindings };
            return Ok(true);
        }
        let mut go = |p: &mut GraphPattern, graph| self.subqueries(p, graph, outer, options, escaped);
        match p {
            GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Values { .. } | GraphPattern::Service { .. } => {}
            GraphPattern::Graph { name: NamedNodePattern::NamedNode(n), inner } => {
                let n = n.clone();
                go(inner, Some(&n))?;
            }
            GraphPattern::Graph { name: NamedNodePattern::Variable(name), inner } => {
                // A subquery in each named graph, graph after graph in the dataset's order.
                let Some(variables) = order::sorted_select(inner).filter(|v| !v.contains(name)) else { return Ok(false) };
                let Query::Select { dataset, base_iri, .. } = outer else { unreachable!("made a SELECT") };
                let ds = Dataset::new(self, outer, options, rewrite::Reads::default(), false)?;
                let graphs = ds.state.named.iter().map(|(node, _)| ds.ox_term(node)).collect::<Result<Vec<_>>>()?;
                let mut bindings = Vec::new();
                for g in graphs {
                    // A graph named by a blank node, by an escaped IRI of the query's own.
                    let (named, own) = match &g {
                        ox::Term::NamedNode(n) => (n.clone(), Vec::new()),
                        other => (ox::NamedNode::new_unchecked(format!("{ESCAPED}0")), vec![other.clone()]),
                    };
                    let pattern = order::in_graph(inner, named.into());
                    let sub = Query::Select { dataset: dataset.clone(), pattern, base_iri: base_iri.clone() };
                    let QueryResults::Solutions(solutions) = self.evaluate_with(&sub, options, own, None)?.results() else {
                        return Err(Error::Query("a subquery gave no solutions".into()));
                    };
                    for solution in solutions {
                        let solution = solution.map_err(query_error)?;
                        let mut row = vec![Some(ground(&g, escaped))];
                        row.extend(variables.iter().map(|v| solution.get(v).map(|t| ground(t, escaped))));
                        bindings.push(row);
                    }
                }
                let mut all = vec![name.clone()];
                all.extend(variables);
                *p = GraphPattern::Values { variables: all, bindings };
                return Ok(true);
            }
            GraphPattern::Lateral { left, .. } => {
                go(left, graph)?;
            }
            GraphPattern::Join { left, right } => {
                go(left, graph)?;
                if go(right, graph)? {
                    // Each of its solutions, then what is before it: a LATERAL where
                    // they share no variable (a cross product either way).
                    let mut shared = false;
                    walk::variables(left, &mut |v| shared |= walk::mentions(right, v));
                    std::mem::swap(left, right);
                    if !shared {
                        let (left, right) = (std::mem::take(left), std::mem::take(right));
                        *p = GraphPattern::Lateral { left, right };
                    }
                }
            }
            GraphPattern::Union { left, right } | GraphPattern::Minus { left, right } | GraphPattern::LeftJoin { left, right, .. } => {
                go(left, graph)?;
                go(right, graph)?;
            }
            GraphPattern::Filter { inner, .. }
            | GraphPattern::Extend { inner, .. }
            | GraphPattern::OrderBy { inner, .. }
            | GraphPattern::Group { inner, .. }
            | GraphPattern::Project { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. } => {
                go(inner, graph)?;
            }
        }
        Ok(false)
    }

    /// `DESCRIBE`, as Jena's default handler (`DescribeBNodeClosure`) answers
    /// it: every IRI and blank node the query's pattern gives (`select`) is
    /// described by its blank-node closure - the triples it is the subject
    /// of, and those of each blank node they lead to, on and on - in the
    /// store's default graph and in each of its named graphs; the dataset
    /// clauses choose what is described, not where (Jena's handler reads the
    /// whole dataset).
    fn describe(&self, select: &Query, options: &QueryOptions) -> Result<QueryResults<'_>> {
        let QueryResults::Solutions(solutions) = self.evaluate(select, options)? else {
            return Err(Error::Query("DESCRIBE's pattern gave no solutions".into()));
        };
        // Jena gathers the nodes the solutions hold in a java.util.HashSet, and describes them in its order.
        let mut described: Vec<ox::Term> = Vec::new();
        let mut held: HashSet<ox::Term> = HashSet::new();
        for solution in solutions {
            for (_, term) in &solution.map_err(query_error)? {
                if !held.contains(term) {
                    held.insert(term.clone());
                    if matches!(term, ox::Term::NamedNode(_) | ox::Term::BlankNode(_)) {
                        described.push(term.clone());
                    }
                }
            }
        }
        let nodes: Vec<Term> = described.iter().map(Term::from_oxrdf).collect();
        let described: Vec<ox::Term> =
            crate::export::hash_set_order(&nodes, held.len()).into_iter().map(|i| described[i].clone()).collect();
        let dataset = Dataset::new(self, select, &QueryOptions::default(), rewrite::Reads::default(), false)?;
        let mut graphs: Vec<u64> = self.default_graph_id()?.into_iter().collect();
        graphs.extend(self.named_graph_ids()?);
        let mut triples = indexmap::IndexSet::new();
        for term in described {
            limits::step();
            if let Node::Object(id) = node_of(self, term)?
                && id <= dataset.state.num_entities
            {
                for &graph in &graphs {
                    dataset.closure(graph, id, &mut triples)?;
                }
            }
        }
        // Added to Jena's default graph, given back in its order.
        let triples = crate::export::graph_mem_fast_order(triples)
            .into_iter()
            .map(|(s, p, o)| {
                limits::step();
                dataset.triple(s, p, o).map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
            })
            .collect::<Vec<_>>();
        Ok(QueryResults::Graph(QueryTripleIter::new(triples.into_iter())))
    }

    /// `CONSTRUCT`, as Jena builds its triples (`TemplateLib.calcTriples`): the
    /// template filled in with each solution of the pattern in turn, its
    /// triples in the order they are written, a new blank node for each of
    /// its blank nodes in each solution, a triple left out where a variable
    /// is unbound or a term cannot stand where it is. A triple two solutions
    /// make is given twice, as Jena gives it.
    fn construct(&self, query: &Query, options: &QueryOptions) -> Result<QueryResults<'_>> {
        let mut query = query.clone();
        // The template's language tags in Jena's case, as the pattern's are.
        rewrite::query(&mut query);
        let Query::Construct { mut template, dataset, pattern, base_iri } = query else {
            return Err(Error::Query("not a CONSTRUCT".into()));
        };
        // No projection around the pattern, as in Jena: the template reads all it binds.
        let pattern = array::construct_parts(&mut template, pattern);
        let select = Query::Select { dataset, pattern, base_iri };
        let QueryResults::Solutions(solutions) = self.evaluate(&select, options)? else {
            return Err(Error::Query("CONSTRUCT's pattern gave no solutions".into()));
        };
        Ok(QueryResults::Graph(QueryTripleIter::new(solutions.flat_map(move |solution| {
            let mut triples = Vec::new();
            match solution {
                Err(e) => triples.push(Err(e)),
                Ok(solution) => {
                    let mut blanks = HashMap::new();
                    for t in &template {
                        triples.extend(fill(t, &solution, &mut blanks).map(Ok));
                    }
                }
            }
            triples
        }))))
    }
}

/// `t` as a `VALUES` term: a blank node or a triple term as an [`ESCAPED`]
/// IRI, numbered as it is put in `escaped`.
fn ground(t: &ox::Term, escaped: &mut Vec<ox::Term>) -> spargebra::term::GroundTerm {
    use spargebra::term::GroundTerm;
    match t {
        ox::Term::NamedNode(n) => GroundTerm::NamedNode(n.clone()),
        ox::Term::Literal(l) => GroundTerm::Literal(l.clone()),
        other => {
            escaped.push(other.clone());
            GroundTerm::NamedNode(ox::NamedNode::new_unchecked(format!("{ESCAPED}{}", escaped.len() - 1)))
        }
    }
}

/// `results`, a remote read that fails while they are read their error, and
/// their end.
fn guarded(results: QueryResults<'_>) -> QueryResults<'_> {
    match results {
        QueryResults::Solutions(solutions) => {
            let variables: Arc<[ox::Variable]> = solutions.variables().into();
            QueryResults::Solutions(QuerySolutionIter::new(variables, Guarded(Some(solutions))))
        }
        QueryResults::Graph(triples) => QueryResults::Graph(QueryTripleIter::new(Guarded(Some(triples)))),
        boolean => boolean,
    }
}

/// An iterator of results whose reads a failed remote read ends, as an error.
struct Guarded<I>(Option<I>);

impl<T, I: Iterator<Item = std::result::Result<T, QueryEvaluationError>>> Iterator for Guarded<I> {
    type Item = std::result::Result<T, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        let inner = self.0.as_mut()?;
        let next = || {
            limits::step();
            Ok(inner.next())
        };
        match crate::remote::caught(next) {
            Ok(item) => item,
            Err(e) => {
                self.0 = None;
                Some(Err(QueryEvaluationError::Dataset(Box::new(e))))
            }
        }
    }
}

/// A template's triple filled in with `solution`; `None` where it makes no triple.
fn fill(t: &TriplePattern, solution: &QuerySolution, blanks: &mut HashMap<String, ox::BlankNode>) -> Option<ox::Triple> {
    let subject = match fill_term(&t.subject, solution, blanks)? {
        ox::Term::NamedNode(n) => ox::NamedOrBlankNode::from(n),
        ox::Term::BlankNode(b) => b.into(),
        _ => return None,
    };
    let predicate = match &t.predicate {
        NamedNodePattern::NamedNode(n) => n.clone(),
        NamedNodePattern::Variable(v) => match solution.get(v)? {
            ox::Term::NamedNode(n) => n.clone(),
            _ => return None,
        },
    };
    Some(ox::Triple::new(subject, predicate, fill_term(&t.object, solution, blanks)?))
}

fn fill_term(t: &TermPattern, solution: &QuerySolution, blanks: &mut HashMap<String, ox::BlankNode>) -> Option<ox::Term> {
    Some(match t {
        TermPattern::NamedNode(n) => n.clone().into(),
        TermPattern::Literal(l) => l.clone().into(),
        TermPattern::BlankNode(b) => blanks.entry(b.as_str().to_owned()).or_default().clone().into(),
        TermPattern::Variable(v) => solution.get(v)?.clone(),
        TermPattern::Triple(t) => fill(t, solution, blanks)?.into(),
    })
}

/// An answer as [`BeakGraph::evaluate_then`] hands it over.
#[non_exhaustive]
pub enum Answer<'a> {
    /// Results, to be read.
    Results(QueryResults<'a>),
    /// Solutions written already, in the format asked for, by the workers that found them.
    Written(Written),
}

impl<'a> Answer<'a> {
    /// The results of an answer that cannot be written ahead: none was asked for.
    fn results(self) -> QueryResults<'a> {
        match self {
            Answer::Results(results) => results,
            Answer::Written(_) => unreachable!("written only where a format was given"),
        }
    }

    /// Writes the answer in `format` - for [`Answer::Written`], the one it was
    /// written in - as [`write_results`] writes results; returns how many
    /// solutions or triples there were.
    pub fn write(self, format: QueryResultsFormat, out: impl Write) -> Result<u64> {
        match self {
            Answer::Results(results) => write_results(results, format, out),
            Answer::Written(written) => written.write(out),
        }
    }
}

/// Solutions written by workers as they found them, in their order: put out
/// by [`Written::write`] as they come, the bytes [`write_results`] would write.
pub struct Written(parallel::Streamed);

impl Written {
    /// Puts the solutions out as they come; returns how many there were.
    pub fn write(self, out: impl Write) -> Result<u64> {
        self.0.write(out)
    }
}

/// Writes query results to `out`: solutions and booleans in `format`, the
/// triples of a `CONSTRUCT` or `DESCRIBE` as N-Triples whatever `format` is.
/// Returns how many solutions or triples there were (1 for a boolean).
pub fn write_results(results: QueryResults<'_>, format: QueryResultsFormat, mut out: impl Write) -> Result<u64> {
    use std::fmt::Write as _;
    let serializer = QueryResultsSerializer::from_format(format);
    match results {
        QueryResults::Boolean(value) => {
            serializer.serialize_boolean_to_writer(out, value)?.flush()?;
            Ok(1)
        }
        QueryResults::Solutions(solutions) => results::write_solutions(solutions, format, out),
        QueryResults::Graph(triples) => {
            let mut n = 0;
            let mut line = String::new();
            for triple in triples {
                let triple = triple.map_err(query_error)?;
                line.clear();
                let subject = Term::from_oxrdf(&triple.subject.into());
                let object = seq::term_of(&triple.object);
                writeln!(line, "{subject} {} {object} .", Term::iri(triple.predicate.as_str())).expect("a String takes any text");
                out.write_all(line.as_bytes())?;
                n += 1;
            }
            out.flush()?;
            Ok(n)
        }
    }
}

/// Whether the outer query of `text` is a `SELECT *`: its first keyword past
/// the prologue, comments and IRIs skipped.
fn selects_star(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut select = false;
    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'<' => {
                while i < bytes.len() && bytes[i] != b'>' {
                    i += 1;
                }
                i += 1;
            }
            b'*' => return select,
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'-' | b':' | b'.')) {
                    i += 1;
                }
                let word = &text[start..i];
                let is = |keyword: &str| word.eq_ignore_ascii_case(keyword);
                if is("SELECT") {
                    select = true;
                } else if select {
                    if !is("DISTINCT") && !is("REDUCED") {
                        return false;
                    }
                } else if is("ASK") || is("CONSTRUCT") || is("DESCRIBE") {
                    return false;
                }
            }
            b if b.is_ascii_whitespace() => i += 1,
            _ if select => return false,
            _ => i += 1,
        }
    }
    false
}

/// Lists the variables of a `SELECT *` in Jena's order (`Query.findAndAddNamedVars`):
/// a walk of the pattern that takes each element's variables after those of
/// what it contains - a triple pattern's subject, predicate, object, then
/// those of the `[ ... ]` or `( ... )` its object is, `GRAPH ?g` after its
/// group, a `BIND` after what precedes it. `written` is the blank node labels
/// the query writes ([`syntax::labels`]).
fn order_star(pattern: &mut GraphPattern, written: &HashSet<&str>) {
    match pattern {
        GraphPattern::Slice { inner, .. } | GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } => {
            order_star(inner, written)
        }
        GraphPattern::Project { inner, variables } => {
            let mut order: Vec<Variable> = Vec::with_capacity(variables.len());
            jena_order(inner, written, &mut |v| {
                if variables.contains(v) && !order.contains(v) {
                    order.push(v.clone());
                }
            });
            for v in variables.iter() {
                if !order.contains(v) {
                    order.push(v.clone());
                }
            }
            *variables = order;
        }
        _ => {}
    }
}

fn jena_order(pattern: &GraphPattern, written: &HashSet<&str>, f: &mut dyn FnMut(&Variable)) {
    /// The patterns a join is of, in their order.
    fn joined<'p>(pattern: &'p GraphPattern, out: &mut Vec<&'p GraphPattern>) {
        match pattern {
            GraphPattern::Join { left, right } => {
                joined(left, out);
                joined(right, out);
            }
            other => out.push(other),
        }
    }
    fn term(t: &TermPattern, f: &mut dyn FnMut(&Variable)) {
        match t {
            TermPattern::Variable(v) => f(v),
            TermPattern::Triple(t) => triple(t, f),
            _ => {}
        }
    }
    fn triple(t: &TriplePattern, f: &mut dyn FnMut(&Variable)) {
        term(&t.subject, f);
        if let NamedNodePattern::Variable(v) = &t.predicate {
            f(v);
        }
        term(&t.object, f);
    }
    match pattern {
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Join { .. } => {
            // The triples written one after the other, a path's among them, which spargebra
            // joins to them: a nested triple comes before the one that holds it, as Jena has not.
            let mut triples: Vec<TriplePattern> = Vec::new();
            let written_so_far = |triples: &mut Vec<TriplePattern>, f: &mut dyn FnMut(&Variable)| {
                syntax::jena_order(triples, written).into_iter().for_each(|i| triple(&triples[i], f));
                triples.clear();
            };
            let mut parts = Vec::new();
            joined(pattern, &mut parts);
            for part in parts {
                match part {
                    GraphPattern::Bgp { patterns } => triples.extend(patterns.iter().cloned()),
                    GraphPattern::Path { subject, object, .. } => triples.push(TriplePattern {
                        subject: subject.clone(),
                        predicate: ox::NamedNode::new_unchecked("urn:x-beakgraph:path").into(),
                        object: object.clone(),
                    }),
                    other => {
                        written_so_far(&mut triples, f);
                        jena_order(other, written, f);
                    }
                }
            }
            written_so_far(&mut triples, f);
        }
        GraphPattern::LeftJoin { left, right, .. } | GraphPattern::Union { left, right } | GraphPattern::Lateral { left, right } => {
            jena_order(left, written, f);
            jena_order(right, written, f);
        }
        GraphPattern::Graph { name, inner } => {
            jena_order(inner, written, f);
            if let NamedNodePattern::Variable(v) = name {
                f(v);
            }
        }
        GraphPattern::Extend { inner, variable, .. } => {
            jena_order(inner, written, f);
            f(variable);
        }
        GraphPattern::Minus { left, .. } => jena_order(left, written, f),
        GraphPattern::Values { variables, .. } | GraphPattern::Project { variables, .. } => variables.iter().for_each(&mut *f),
        GraphPattern::Filter { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Service { inner, .. } => jena_order(inner, written, f),
        other => other.on_in_scope_variable(f),
    }
}

/// The function `DATATYPE(?v)` is made into: the datatype of the stored
/// literal `?v` was read from, which `spareval` has as a value (`"1"^^xsd:int`
/// is the integer 1 there, and `DATATYPE` would be `xsd:integer`).
const EXACT_DATATYPE: &str = "urn:x-beakgraph:datatype";

/// The function `STR(?v)` is made into: the lexical form of the stored
/// literal `?v` was read from, not that of its value (`"1.5"^^xsd:double`
/// is `"1.5"`, as in Jena, not `"1.5E0"`).
const EXACT_STR: &str = "urn:x-beakgraph:str";

const XSD_DOUBLE: &str = "http://www.w3.org/2001/XMLSchema#double";
const XSD_FLOAT: &str = "http://www.w3.org/2001/XMLSchema#float";
const XSD_DECIMAL: &str = "http://www.w3.org/2001/XMLSchema#decimal";

/// The last literal or triple term an expression was given, by the value it
/// was given as and as stored. `DATATYPE(?v)` and `STR(?v)` read their
/// argument right after it was given.
type ExactSlot = Arc<Mutex<Option<(ExpressionTerm, ox::Term)>>>;

/// The stored term behind `arg`, when `arg` is the value the last literal or
/// triple term given to an expression was given as.
fn exact_term(slot: &ExactSlot, arg: &ox::Term) -> Option<ox::Term> {
    let last = slot.lock().ok()?;
    let (value, term) = last.as_ref()?;
    // Most terms are stored as their values are written, and need no reading again.
    (term == arg || *value == ExpressionTerm::from(arg.clone())).then(|| term.clone())
}

/// The stored literal behind `arg`, as [`exact_term`].
fn exact_literal(slot: &ExactSlot, arg: &ox::Term) -> Option<ox::Literal> {
    match exact_term(slot, arg)? {
        ox::Term::Literal(l) => Some(l),
        _ => None,
    }
}

/// `evaluator` with [`EXACT_DATATYPE`] and [`EXACT_STR`], reading the stored
/// literal from `slot`; of any other expression `stored` reads them.
fn with_exact_functions(evaluator: QueryEvaluator, slot: &ExactSlot) -> QueryEvaluator {
    let last = Arc::clone(slot);
    let evaluator = evaluator.with_custom_function(ox::NamedNode::new_unchecked(EXACT_DATATYPE), move |args| {
        let [arg] = args else { return None };
        // A sequence has no datatype, nor a lexical form below.
        if seq::handle_of(arg).is_some() {
            return None;
        }
        match (exact_literal(&last, arg), arg) {
            (Some(stored), _) => Some(stored.datatype().into_owned().into()),
            (None, ox::Term::Literal(l)) => Some(l.datatype().into_owned().into()),
            (None, _) => None,
        }
    });
    let last = Arc::clone(slot);
    evaluator.with_custom_function(ox::NamedNode::new_unchecked(EXACT_STR), move |args| {
        let [arg] = args else { return None };
        if seq::handle_of(arg).is_some() {
            return None;
        }
        let lexical = match exact_term(&last, arg) {
            Some(ox::Term::Literal(stored)) => stored.destruct().0,
            Some(stored) => stored::lexical(&seq::term_of(&stored))?,
            None => stored::lexical(&seq::term_of(arg))?,
        };
        Some(ox::Literal::new_simple_literal(lexical).into())
    })
}

/// The term of a value an expression computed, a number written as Jena writes it.
fn rendered(value: ExpressionTerm) -> ox::Term {
    let (lexical, datatype) = match value {
        ExpressionTerm::DoubleLiteral(v) => (javafmt::jena_double(f64::from(v)), XSD_DOUBLE),
        ExpressionTerm::FloatLiteral(v) => (javafmt::xsd_float(f32::from(v)), XSD_FLOAT),
        ExpressionTerm::DecimalLiteral(v) => (javafmt::jena_decimal(&v.to_string()), XSD_DECIMAL),
        other => return other.into(),
    };
    ox::Literal::new_typed_literal(lexical, ox::NamedNode::new_unchecked(datatype)).into()
}

/// How long the first row of what is before a pattern is looked for, to
/// order the pattern against it; past it, the pattern is ordered by its
/// counts alone, as when what is before it has no row.
const FIRST_ROW: std::time::Duration = std::time::Duration::from_secs(2);

/// The first solution of `pattern` - its variables' values - as `evaluator`
/// gives it over `dataset`: the row the reference orders a pattern after it
/// against. `None` when it has none, or none comes within [`FIRST_ROW`], or
/// the query is stopped meanwhile.
fn first_row(
    evaluator: &QueryEvaluator,
    dataset: &Dataset<'_>,
    pattern: &GraphPattern,
    cancel: Option<&Cancellation>,
) -> Option<HashMap<Variable, ox::Term>> {
    let row = alone(evaluator, dataset, pattern, cancel, FIRST_ROW, |mut solutions| solutions.next().and_then(std::result::Result::ok))?;
    Some(row.iter().map(|(v, t)| (v.clone(), t.clone())).collect())
}

/// The rows [`kept_rows`] keeps at most.
const KEPT_ROWS: usize = 1_000_000;
/// How long a group whose first pattern has few rows runs here before it is
/// split among workers ([`parallel::Trial`]), and the groups it may make.
const TRIAL_TIME: std::time::Duration = std::time::Duration::from_millis(20);
const TRIAL_ROWS: usize = 20_000;

/// The solutions of `pattern`, run on its own to the last as the query runs
/// it - its dates and numbers compared as [`compare`] has them, the rewrite
/// the query has once planned - as the `VALUES` of them, in their order. `None`
/// past [`KEPT_ROWS`] rows, with a blank node or a triple term among them
/// (no `VALUES` holds one), or the query stopped meanwhile.
fn kept_rows(
    evaluator: &QueryEvaluator,
    dataset: &Dataset<'_>,
    pattern: &GraphPattern,
    cancel: Option<&Cancellation>,
) -> Option<GraphPattern> {
    match values_of(evaluator, dataset, pattern, cancel, KEPT_ROWS, std::time::Duration::MAX) {
        parallel::Trial::Rows(values) => Some(values),
        parallel::Trial::Slow | parallel::Trial::Unheld => None,
    }
}

/// The solutions of `pattern` as [`kept_rows`] makes them, `cap` of them at
/// most, within `limit`: [`parallel::Trial::Slow`] past either, or where an
/// error or the query's stop ends them; [`parallel::Trial::Unheld`] with a
/// blank node or a triple term among them.
fn values_of(
    evaluator: &QueryEvaluator,
    dataset: &Dataset<'_>,
    pattern: &GraphPattern,
    cancel: Option<&Cancellation>,
    cap: usize,
    limit: std::time::Duration,
) -> parallel::Trial {
    use spargebra::term::GroundTerm;
    let mut query = Query::Select { dataset: None, pattern: pattern.clone(), base_iri: None };
    let Ok(compared) = compare(&mut query) else { return parallel::Trial::Slow };
    let Query::Select { pattern, .. } = query else { unreachable!("made a SELECT") };
    let evaluator = comparing(evaluator.clone(), dataset, compared);
    let recording = dataset.state.recording_temporal.replace(compared.temporal);
    let rows = alone(&evaluator, dataset, &pattern, cancel, limit, |solutions| {
        let variables = solutions.variables().to_vec();
        let mut bindings = Vec::new();
        for solution in solutions {
            let solution = solution.ok()?;
            if bindings.len() == cap {
                return Some(parallel::Trial::Slow);
            }
            let row = variables.iter().map(|v| match solution.get(v) {
                None => Some(None),
                Some(ox::Term::NamedNode(n)) => Some(Some(GroundTerm::NamedNode(n.clone()))),
                Some(ox::Term::Literal(l)) => Some(Some(GroundTerm::Literal(l.clone()))),
                Some(_) => None,
            });
            match row.collect::<Option<Vec<_>>>() {
                Some(row) => bindings.push(row),
                None => return Some(parallel::Trial::Unheld),
            }
        }
        Some(parallel::Trial::Rows(GraphPattern::Values { variables, bindings }))
    });
    dataset.state.recording_temporal.set(recording);
    rows.unwrap_or(parallel::Trial::Slow)
}

/// How many solutions `pattern` has, counted up to `cap`, as `evaluator`
/// gives them over `dataset`: `None` when they are not all counted within
/// `limit` (or `cap` reached), or the query is stopped meanwhile.
fn rows_within(
    evaluator: &QueryEvaluator,
    dataset: &Dataset<'_>,
    pattern: &GraphPattern,
    cancel: Option<&Cancellation>,
    cap: usize,
    limit: std::time::Duration,
) -> Option<usize> {
    alone(evaluator, dataset, pattern, cancel, limit, |solutions| {
        let mut n = 0;
        for solution in solutions {
            solution.ok()?;
            n += 1;
            if n >= cap {
                return None;
            }
        }
        Some(n)
    })
}

/// `read` of the solutions of `pattern` run on its own, stopped after
/// `limit` or when the query is.
fn alone<R>(
    evaluator: &QueryEvaluator,
    dataset: &Dataset<'_>,
    pattern: &GraphPattern,
    cancel: Option<&Cancellation>,
    limit: std::time::Duration,
    read: impl FnOnce(QuerySolutionIter<'_>) -> Option<R>,
) -> Option<R> {
    let token = spareval::CancellationToken::new();
    let _watched = watch::Watched::new(token.clone(), cancel.cloned(), limit);
    let mut query = Query::Select { dataset: None, pattern: pattern.clone(), base_iri: None };
    chain::query(&mut query);
    let evaluator = evaluator.clone().with_cancellation_token(token);
    let mut prepared = evaluator.prepare(&query);
    *prepared.dataset_mut() = QueryDatasetSpecification::new();
    match prepared.execute(dataset.clone()) {
        Ok(QueryResults::Solutions(solutions)) => read(solutions),
        _ => None,
    }
}

/// The time limits of the patterns run on their own ([`alone`]): one thread
/// watches them all, rather than one each - a thread started for each of a
/// small query's probes cost a tenth of a millisecond or more of a few.
mod watch {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, Once};
    use std::time::{Duration, Instant};

    use super::Cancellation;

    /// How often the thread looks at the queries' switches, while any is watched.
    const TICK: Duration = Duration::from_millis(20);

    struct Watch {
        token: spareval::CancellationToken,
        query: Option<Cancellation>,
        until: Option<Instant>,
        done: Arc<AtomicBool>,
    }

    static WATCHED: Mutex<Vec<Watch>> = Mutex::new(Vec::new());
    static WAKE: Condvar = Condvar::new();

    /// A pattern watched while this lives: its token thrown past its limit,
    /// or once the query's switch is.
    pub(super) struct Watched(Arc<AtomicBool>);

    impl Watched {
        pub(super) fn new(token: spareval::CancellationToken, query: Option<Cancellation>, limit: Duration) -> Self {
            static STARTED: Once = Once::new();
            STARTED.call_once(|| {
                let _ = std::thread::Builder::new().name("probes".into()).spawn(watch);
            });
            let done = Arc::new(AtomicBool::new(false));
            let until = Instant::now().checked_add(limit);
            WATCHED.lock().unwrap_or_else(|e| e.into_inner()).push(Watch { token, query, until, done: Arc::clone(&done) });
            WAKE.notify_one();
            Watched(done)
        }
    }

    impl Drop for Watched {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    fn watch() {
        let mut watched = WATCHED.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            watched.retain(|w| {
                if w.done.load(Ordering::Relaxed) {
                    return false;
                }
                if w.until.is_some_and(|until| now >= until) || w.query.as_ref().is_some_and(Cancellation::is_cancelled) {
                    w.token.cancel();
                    return false;
                }
                true
            });
            // Until the first limit, a tick at the most: a query's switch is looked at each tick.
            let next = watched.iter().filter_map(|w| w.until).min().map_or(TICK, |until| until.saturating_duration_since(now).min(TICK));
            watched = if watched.is_empty() {
                WAKE.wait(watched).unwrap_or_else(|e| e.into_inner())
            } else {
                WAKE.wait_timeout(watched, next).unwrap_or_else(|e| e.into_inner()).0
            };
        }
    }
}

fn query_error(e: QueryEvaluationError) -> Error {
    Error::Query(e.to_string())
}

/// A term as the evaluator holds it: by id when the store holds it, else the
/// term itself. One RDF term has one node - a term the store holds outside
/// the predicates section is its object-space id in a predicate position too -
/// so that equal terms are equal nodes, which is what joins compare.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Node {
    /// An object-space id: an entity (an IRI, a blank node), a literal, a
    /// triple term or a sequence.
    Object(u64),
    /// The id of an IRI the store holds as a predicate only.
    Predicate(u64),
    /// A term the store does not hold, its language tags in Jena's case.
    Other(Rc<ox::Term>),
    /// A sequence the store does not hold: its elements' nodes, `None` a slot.
    Seq(Rc<[Option<Node>]>),
    /// A match of a sequence pattern or a member of `UNNEST`: the values it
    /// binds, `None` where it binds nothing (see `seq`).
    Tuple(Rc<[Option<Node>]>),
}

impl Clone for Node {
    /// A copy, which is a step of the evaluation (see `limits`).
    #[inline]
    fn clone(&self) -> Self {
        limits::step();
        match self {
            Node::Object(id) => Node::Object(*id),
            Node::Predicate(id) => Node::Predicate(*id),
            Node::Other(t) => Node::Other(t.clone()),
            Node::Seq(s) => Node::Seq(s.clone()),
            Node::Tuple(t) => Node::Tuple(t.clone()),
        }
    }
}

/// A region `geof:sfIntersects` is seeded with, and its candidates once found (see `spatial`).
type Seeded = (String, Option<Rc<Vec<u64>>>);

/// How many of the terms expressions were last given are remembered, to
/// rebuild exactly a triple term made of them.
const RECENT: usize = 4;

/// How many decoded stored terms are kept.
const DECODED: usize = 4;

/// The store as `spareval` sees it, for one query.
#[derive(Clone)]
struct Dataset<'a> {
    bg: &'a BeakGraph,
    state: Rc<State>,
}

struct State {
    num_entities: u64,
    /// The stored graphs whose merge is the default graph.
    default: Vec<u64>,
    /// The named graphs: the node each is named by, and its id.
    named: Rc<[(Node, u64)]>,
    named_ids: HashMap<Node, u64>,
    union_name: Node,
    default_names: [Node; 2],
    /// Entity id to predicate id, for an IRI in a predicate position.
    predicate_ids: RefCell<HashMap<u64, Option<u64>>>,
    /// Predicate id to node.
    predicate_nodes: RefCell<HashMap<u64, Node>>,
    /// The parts of the triple term an expression was last given, with their
    /// ids: `spareval` matches a triple-term pattern by taking a term apart
    /// and handing its parts back, subject first, and gets them back exact.
    parts: RefCell<VecDeque<(ExpressionTerm, Node)>>,
    /// The terms expressions were last given, when the query has triple
    /// terms: `spareval` builds a triple term out of bound variables from
    /// their values, which can lose a datatype (`"1"^^xsd:int` is the integer
    /// 1); the store's term is found again here.
    recent: Option<RefCell<VecDeque<(ExpressionTerm, Node)>>>,
    /// The stored terms decoded last, by node: an expression reads a node
    /// again soon (the keys of `ORDER BY`, a variable used twice).
    decoded: RefCell<VecDeque<(Node, ox::Term)>>,
    /// The nodes decoded last that were not kept: a node is kept once it is
    /// asked for again, so a term asked for once (most of a scan's) costs no copy.
    missed: RefCell<VecDeque<Node>>,
    /// The last literal given to an expression, as stored, when the query
    /// reads one with `DATATYPE(?v)` or `STR(?v)`.
    exact: Option<ExactSlot>,
    /// The objects a range filter narrows a predicate's to, by the
    /// predicate's node (see `range`).
    ranges: RefCell<HashMap<Node, Bound>>,
    /// The fast paths, by the index their reserved predicate names (see `fast`).
    fast: RefCell<Vec<fast::Fast>>,
    /// The regions of `geof:sfIntersects` seeded from the spatial index, by
    /// the index their reserved predicate names, and their candidates once
    /// found (see `spatial`).
    spatial: RefCell<Vec<Seeded>>,
    /// The sequence values the query's functions share, when it may meet a
    /// sequence (see `seq`).
    seq: Option<seq::Shared>,
    /// The query's sequence patterns, by the number their reserved predicate names.
    patterns: RefCell<Vec<seq::Compiled>>,
    /// The match last given to an expression.
    tuple: RefCell<Option<Rc<[Option<Node>]>>>,
    /// The nodes of `UNNEST`'s indexes.
    index_nodes: RefCell<HashMap<usize, Node>>,
    /// The stored terms `MIN`, `MAX`, `SAMPLE` and casts gave (see `stored`).
    kept: stored::Kept,
    /// The dates, times and durations expressions were given last, as
    /// stored, when the query compares them as Jena does (see `temporal`).
    temporal: temporal::Recent,
    /// Whether an expression was given a number `spareval` does not hold (see `wide`).
    met: wide::Met,
    /// The terms [`ESCAPED`] IRIs stand for in the `VALUES` a sorted
    /// subquery was made into: blank nodes and triple terms, which `VALUES`
    /// cannot hold.
    escaped: Vec<ox::Term>,
    recording_temporal: std::cell::Cell<bool>,
    /// The value each stored term was given to expressions as, by its id, with
    /// the term and, while dates are compared as Jena compares them, what
    /// `temporal` records of it: a filter reads the same values row after row,
    /// and a hit costs a count, not a copy of the value and the term.
    expressions: RefCell<HashMap<u64, Rc<Expressed>, crate::par::FastBuild>>,
    /// The rows a worker reads of the pattern the query was split at ([`parallel`]).
    part: Option<parallel::Part>,
    /// A worker's rows go to a group by their ids ([`ids_mark`]), not their terms.
    send_ids: bool,
    /// While a group takes the rows of the workers, an id they send is read as the node it is.
    take_ids: std::cell::Cell<bool>,
    /// Whether no pattern finds anything, for a plan alone ([`BeakGraph::explain`]).
    reads_nothing: std::cell::Cell<bool>,
    /// The rows the next scan of one graph is to pass over unread, set for a
    /// worker's run ([`parallel::Part`]), and how many it did.
    skip: std::cell::Cell<usize>,
    skipped: std::cell::Cell<usize>,
}

/// The high 64 bits of the blank node by which a stored term crosses from a
/// worker to the group it feeds ([`parallel::group`]), its id the low 64:
/// neither decoded nor looked up, and held without an allocation (a blank
/// node made from a number). Its last bit is 0 for an object id, 1 for a
/// predicate's. Drawn each run, so that no blank node of a query's is one.
fn ids_mark() -> u64 {
    static MARK: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MARK.get_or_init(|| {
        use std::hash::{BuildHasher, Hasher};
        std::collections::hash_map::RandomState::new().build_hasher().finish() & !1
    })
}

/// A stored term as an expression reads it ([`State::expressions`]).
#[derive(Clone)]
struct Expressed {
    value: ExpressionTerm,
    term: ox::Term,
    recorded: Option<Arc<temporal::Recorded>>,
}

/// The ids [`State::expressions`] keeps at most; it starts again when full.
const EXPRESSIONS: usize = 1 << 16;

impl<'a> Dataset<'a> {
    fn new(bg: &'a BeakGraph, query: &Query, options: &QueryOptions, reads: rewrite::Reads, sequences: bool) -> Result<Self> {
        let iris = |names: &mut dyn Iterator<Item = &str>| names.map(Term::iri).collect::<Vec<_>>();
        let (from, from_named) = if !options.default_graphs.is_empty() || !options.named_graphs.is_empty() {
            (iris(&mut options.default_graphs.iter().map(String::as_str)), Some(iris(&mut options.named_graphs.iter().map(String::as_str))))
        } else if let Some(clauses) = query.dataset() {
            (iris(&mut clauses.default.iter().map(|g| g.as_str())), Some(iris(&mut clauses.named.iter().flatten().map(|g| g.as_str()))))
        } else {
            (Vec::new(), None)
        };
        let is = |t: &Term, name: &str| t.as_iri() == Some(name);
        let is_default = |t: &Term| is(t, DEFAULT_GRAPH) || is(t, DEFAULT_GRAPH_NODE);
        let default_id = bg.default_graph_id()?;
        let all_named = bg.named_graph_ids()?;
        let graphs: HashSet<u64> = bg.graph_ids_raw().collect();
        // A graph the dataset names, by its stored id: an absent one adds nothing.
        let graph_id = |t: &Term| -> Result<Option<u64>> {
            if is_default(t) {
                return Ok(default_id);
            }
            Ok(bg.dictionary().locate(IdSpace::Entity, &bg.to_storage(t)?)?.filter(|g| graphs.contains(g)))
        };

        // QueryEngineBG.defaultGraphFor.
        let default: Vec<u64> = if options.union_default_graph || from.iter().any(|t| is(t, UNION_GRAPH)) {
            if from.iter().any(|t| is(t, DEFAULT_GRAPH)) {
                default_id.into_iter().chain(all_named.iter().copied()).collect()
            } else {
                all_named.clone()
            }
        } else if from_named.is_none() {
            default_id.into_iter().collect()
        } else {
            let mut ids = Vec::new();
            for t in &from {
                if let Some(id) = graph_id(t)?
                    && !ids.contains(&id)
                {
                    ids.push(id);
                }
            }
            ids
        };
        let named: Vec<(Node, u64)> = match from_named {
            None => all_named.iter().map(|&g| (Node::Object(g), g)).collect(),
            Some(list) => {
                let mut named: Vec<(Node, u64)> = Vec::new();
                // Neither the union graph's name nor the default graph's makes a
                // named graph (the reference's GRAPH ?g does not see them).
                for t in list.iter().filter(|t| !is(t, UNION_GRAPH) && !is_default(t)) {
                    if let Some(id) = graph_id(t)? {
                        let name = node_of_term(bg, t)?;
                        if !named.iter().any(|(n, _)| *n == name) {
                            named.push((name, id));
                        }
                    }
                }
                named
            }
        };
        let seq = sequences.then(seq::Shared::default);
        let state = State {
            num_entities: bg.dictionary().num_entities(),
            default,
            named_ids: named.iter().cloned().collect(),
            named: named.into(),
            union_name: node_of_term(bg, &Term::iri(UNION_GRAPH))?,
            default_names: [node_of_term(bg, &Term::iri(DEFAULT_GRAPH))?, node_of_term(bg, &Term::iri(DEFAULT_GRAPH_NODE))?],
            predicate_ids: RefCell::default(),
            predicate_nodes: RefCell::default(),
            parts: RefCell::default(),
            recent: reads.triple_terms.then(RefCell::default),
            exact: reads.exact.then(ExactSlot::default),
            decoded: RefCell::new(VecDeque::with_capacity(DECODED)),
            missed: RefCell::new(VecDeque::with_capacity(DECODED)),
            ranges: RefCell::default(),
            fast: RefCell::default(),
            spatial: RefCell::default(),
            patterns: RefCell::default(),
            tuple: RefCell::default(),
            index_nodes: RefCell::default(),
            kept: stored::Kept::new(seq.as_ref()),
            seq,
            temporal: temporal::Recent::default(),
            met: wide::Met::default(),
            recording_temporal: std::cell::Cell::new(false),
            expressions: RefCell::new(HashMap::default()),
            escaped: Vec::new(),
            part: None,
            send_ids: false,
            take_ids: std::cell::Cell::new(false),
            reads_nothing: std::cell::Cell::new(false),
            skip: std::cell::Cell::new(0),
            skipped: std::cell::Cell::new(0),
        };
        Ok(Dataset { bg, state: Rc::new(state) })
    }

    /// The ids of a pattern's subject, predicate and object; `None` when one
    /// of them cannot be in that position, so that nothing matches.
    fn pattern(&self, subject: Option<&Node>, predicate: Option<&Node>, object: Option<&Node>) -> Result<Option<[Option<u64>; 3]>> {
        let entities = self.state.num_entities;
        let subject = match subject {
            None => None,
            Some(Node::Object(id)) if *id <= entities => Some(*id),
            Some(_) => return Ok(None),
        };
        let predicate = match predicate {
            None => None,
            Some(Node::Predicate(id)) => Some(*id),
            Some(Node::Object(id)) if *id <= entities => match self.predicate_id(*id)? {
                Some(id) => Some(id),
                None => return Ok(None),
            },
            Some(_) => return Ok(None),
        };
        let object = match object {
            None => None,
            Some(Node::Object(id)) => Some(*id),
            Some(_) => return Ok(None),
        };
        Ok(Some([subject, predicate, object]))
    }

    /// The predicate id of the IRI with entity id `entity`, if it is a predicate too.
    fn predicate_id(&self, entity: u64) -> Result<Option<u64>> {
        if let Some(id) = self.state.predicate_ids.borrow().get(&entity) {
            return Ok(*id);
        }
        let dictionary = self.bg.dictionary();
        let term = dictionary.entity(entity)?;
        let id = match term {
            Term::Iri(_) => dictionary.locate(IdSpace::Predicate, &term)?,
            _ => None,
        };
        self.state.predicate_ids.borrow_mut().insert(entity, id);
        Ok(id)
    }

    /// The node of the predicate with id `id`.
    fn predicate_node(&self, id: u64) -> Result<Node> {
        if let Some(node) = self.state.predicate_nodes.borrow().get(&id) {
            return Ok(node.clone());
        }
        let dictionary = self.bg.dictionary();
        let node = match dictionary.locate(IdSpace::Entity, &dictionary.predicate(id)?)? {
            Some(entity) => Node::Object(entity),
            None => Node::Predicate(id),
        };
        self.state.predicate_nodes.borrow_mut().insert(id, node.clone());
        Ok(node)
    }

    /// The quads a pattern matches in `graphs` - their merge when there are
    /// several - each given the graph name `name`.
    fn scan(
        &self,
        graphs: Vec<u64>,
        (s, p, o): (Option<u64>, Option<u64>, Bound),
        predicate: Option<Node>,
        name: Option<Node>,
    ) -> Box<dyn Iterator<Item = Result<InternalQuad<Node>>> + 'a> {
        let ids: Box<dyn Iterator<Item = QuadIds> + 'a> = match graphs.as_slice() {
            [] => return Box::new(std::iter::empty()),
            [g] => {
                let mut ids = self.bg.quad_ids_within_raw(*g, s, p, o);
                let skip = self.state.skip.replace(0);
                if skip > 0 {
                    let left = ids.skip_rows(skip as u64) as usize;
                    self.state.skipped.set(skip - left);
                }
                Box::new(ids)
            }
            _ => Box::new(self.bg.union_quad_ids_within_raw(graphs, s, p, o)),
        };
        let this = self.clone();
        Box::new(ids.map(move |q| {
            Ok(InternalQuad {
                subject: Node::Object(q.subject),
                predicate: match &predicate {
                    Some(node) => node.clone(),
                    None => this.predicate_node(q.predicate)?,
                },
                object: Node::Object(q.object),
                graph_name: name.clone(),
            })
        }))
    }

    fn quads(
        &self,
        subject: Option<&Node>,
        predicate: Option<&Node>,
        object: Option<&Node>,
        graph: Option<Option<&Node>>,
    ) -> Box<dyn Iterator<Item = Result<InternalQuad<Node>>> + 'a> {
        if self.state.reads_nothing.get() {
            return Box::new(std::iter::empty());
        }
        if let Some(n) = predicate.and_then(fast::index_of) {
            return self.fast(n, subject, predicate, object, graph);
        }
        if let (Some(part), Some(Node::Other(p))) = (&self.state.part, predicate)
            && matches!(&**p, ox::Term::NamedNode(iri) if iri.as_str() == parallel::PART)
        {
            // This worker's rows of the pattern the query was split at, as the pattern's.
            let marker = Node::Other(Rc::clone(p));
            // The rows before the run passed over in the index where the scan can, the rest one by one.
            self.state.skip.set(part.start);
            let rows = self.quads(subject, Some(&part.predicate), object, graph);
            self.state.skip.set(0);
            let rows = rows.skip(part.start - self.state.skipped.replace(0)).take(part.len);
            return Box::new(rows.map(move |q| q.map(|q| InternalQuad { predicate: marker.clone(), ..q })));
        }
        if let Some(Node::Other(p)) = predicate
            && let ox::Term::NamedNode(iri) = &**p
            && let Some(n) = iri.as_str().strip_prefix(spatial::NS).and_then(|n| n.parse::<usize>().ok())
        {
            return self.spatial_seed(n, subject, predicate, object, graph);
        }
        if let Some(Node::Other(p)) = predicate
            && let ox::Term::NamedNode(iri) = &**p
            && iri.as_str().starts_with(seq::NS)
        {
            return match self.sequence_quads(iri.as_str(), subject, predicate, object, graph) {
                Ok(quads) => Box::new(quads.into_iter().map(Ok)),
                Err(e) => Box::new(std::iter::once(Err(e))),
            };
        }
        let pattern = match self.pattern(subject, predicate, object) {
            Ok(Some([s, p, o])) => {
                let o = match (o, predicate.and_then(|p| self.state.ranges.borrow().get(p).copied())) {
                    (None, Some(range)) => range,
                    (o, _) => o.into(),
                };
                (s, p, o)
            }
            Ok(None) => return Box::new(std::iter::empty()),
            Err(e) => return Box::new(std::iter::once(Err(e))),
        };
        // A bound predicate's node is the one asked with.
        let predicate = predicate.cloned();
        let state = &self.state;
        match graph {
            Some(None) => self.scan(state.default.clone(), pattern, predicate, None),
            Some(Some(name)) if *name == state.union_name => {
                self.scan(state.named.iter().map(|(_, g)| *g).collect(), pattern, predicate, Some(name.clone()))
            }
            Some(Some(name)) if state.default_names.contains(name) => {
                self.scan(state.default.clone(), pattern, predicate, Some(name.clone()))
            }
            Some(Some(name)) => match state.named_ids.get(name) {
                Some(&g) => self.scan(vec![g], pattern, predicate, Some(name.clone())),
                None => Box::new(std::iter::empty()),
            },
            None => {
                let this = self.clone();
                let named = Rc::clone(&state.named);
                Box::new((0..named.len()).flat_map(move |i| {
                    let (name, g) = &named[i];
                    this.scan(vec![*g], pattern, predicate.clone(), Some(name.clone()))
                }))
            }
        }
    }

    /// The quads of a reserved predicate of `seq`: a sequence pattern's
    /// matches (`MATCH` and its number), or `UNNEST`'s members, each a tuple,
    /// in every graph asked for, since they belong to none.
    fn sequence_quads(
        &self,
        iri: &str,
        subject: Option<&Node>,
        predicate: Option<&Node>,
        object: Option<&Node>,
        graph: Option<Option<&Node>>,
    ) -> Result<Vec<InternalQuad<Node>>> {
        let predicate = predicate.cloned().expect("a reserved predicate is bound");
        let mut tuples: Vec<(Node, Vec<Option<Node>>)> = Vec::new();
        if let Some(k) = iri.strip_prefix(seq::MATCH) {
            let k: usize = k.parse().map_err(|_| Error::Query(format!("no sequence pattern {k}")))?;
            let patterns = self.state.patterns.borrow();
            let pattern = patterns.get(k).ok_or_else(|| Error::Query(format!("no sequence pattern {k}")))?;
            let subjects: Vec<Node> = match subject {
                Some(s) => vec![s.clone()],
                None => self.candidates(pattern)?.into_iter().map(Node::Object).collect(),
            };
            for s in subjects {
                for row in self.matches(pattern, &s)? {
                    tuples.push((s.clone(), row));
                }
            }
        } else if iri == seq::UNNEST {
            // A member a row: the element, a slot leaving it unbound, and its index from 1.
            let Some(s) = subject else { return Ok(Vec::new()) };
            if let Some(elements) = self.elements_of(s)? {
                for (i, e) in elements.into_iter().enumerate() {
                    tuples.push((s.clone(), vec![e, Some(self.index_node(i + 1)?)]));
                }
            }
        }
        let names: Vec<Option<Node>> = match graph {
            Some(None) => vec![None],
            Some(Some(g)) => vec![Some(g.clone())],
            None => self.state.named.iter().map(|(name, _)| Some(name.clone())).collect(),
        };
        let mut quads = Vec::with_capacity(tuples.len() * names.len());
        for (s, values) in tuples {
            let tuple = Node::Tuple(values.into());
            if object.is_some_and(|o| *o != tuple) {
                continue;
            }
            for name in &names {
                quads.push(InternalQuad {
                    subject: s.clone(),
                    predicate: predicate.clone(),
                    object: tuple.clone(),
                    graph_name: name.clone(),
                });
            }
        }
        Ok(quads)
    }

    /// The rows of fast path `n`, in the default graph, that match the bound
    /// subject and object.
    fn fast(
        &self,
        n: usize,
        subject: Option<&Node>,
        predicate: Option<&Node>,
        object: Option<&Node>,
        graph: Option<Option<&Node>>,
    ) -> Box<dyn Iterator<Item = Result<InternalQuad<Node>>> + 'a> {
        let Some(fast) = self.state.fast.borrow().get(n).cloned() else {
            return Box::new(std::iter::empty());
        };
        if graph != Some(None) {
            return Box::new(std::iter::empty());
        }
        let rows = match fast.rows(self) {
            Ok(rows) => rows,
            Err(e) => return Box::new(std::iter::once(Err(e))),
        };
        let (subject, predicate, object) = (subject.cloned(), predicate.cloned().expect("a fast path's predicate"), object.cloned());
        Box::new(
            rows.into_iter()
                .filter(move |(s, o)| subject.as_ref().is_none_or(|x| x == s) && object.as_ref().is_none_or(|x| x == o))
                .map(move |(s, o)| Ok(InternalQuad { subject: s, predicate: predicate.clone(), object: o, graph_name: None })),
        )
    }

    /// The rows of seeded region `n` (see `spatial`), in the default graph:
    /// (candidate subject, unit).
    fn spatial_seed(
        &self,
        n: usize,
        subject: Option<&Node>,
        predicate: Option<&Node>,
        object: Option<&Node>,
        graph: Option<Option<&Node>>,
    ) -> Box<dyn Iterator<Item = Result<InternalQuad<Node>>> + 'a> {
        if graph != Some(None) {
            return Box::new(std::iter::empty());
        }
        let found = {
            let mut regions = self.state.spatial.borrow_mut();
            let Some((region, kept)) = regions.get_mut(n) else { return Box::new(std::iter::empty()) };
            match kept {
                Some(found) => Rc::clone(found),
                None => match spatial::candidates(self.bg, region) {
                    Ok(found) => Rc::clone(kept.insert(Rc::new(found))),
                    Err(e) => return Box::new(std::iter::once(Err(e))),
                },
            }
        };
        let unit = match node_of(self.bg, ox::NamedNode::new_unchecked(fast::FAST_UNIT).into()) {
            Ok(unit) => unit,
            Err(e) => return Box::new(std::iter::once(Err(e))),
        };
        if object.is_some_and(|o| *o != unit) {
            return Box::new(std::iter::empty());
        }
        let (subject, predicate) = (subject.cloned(), predicate.cloned().expect("a seeded pattern's predicate"));
        Box::new((0..found.len()).filter_map(move |i| {
            let s = Node::Object(found[i]);
            subject
                .as_ref()
                .is_none_or(|x| *x == s)
                .then(|| Ok(InternalQuad { subject: s, predicate: predicate.clone(), object: unit.clone(), graph_name: None }))
        }))
    }

    /// Adds to `triples` the blank-node closure of `subject` in `graph`: its
    /// triples, and those of the blank nodes they lead to (Jena's `Closure`).
    fn closure(&self, graph: u64, subject: u64, triples: &mut indexmap::IndexSet<(u64, u64, u64)>) -> Result<()> {
        // Jena's Closure.closure: a blank node's statements right after the statement that leads to it.
        let entities = self.bg.dictionary().entities();
        let mut visited = HashSet::from([subject]);
        let statements = |s: u64| self.bg.quad_ids_raw(graph, Some(s), None, None).collect::<Vec<_>>();
        let mut stack = vec![(statements(subject), 0usize)];
        while let Some((quads, next)) = stack.last_mut() {
            let Some(q) = quads.get(*next).copied() else {
                stack.pop();
                continue;
            };
            *next += 1;
            limits::step();
            triples.insert((q.subject, q.predicate, q.object));
            let blank = q.object <= self.state.num_entities
                && entities.map(|e| e.data_type(q.object)).transpose()? == Some(crate::dict::DataType::Bnode);
            if blank && visited.insert(q.object) {
                stack.push((statements(q.object), 0));
            }
        }
        Ok(())
    }

    /// The triple of ids `s`, `p`, `o`, as it goes out.
    fn triple(&self, s: u64, p: u64, o: u64) -> Result<ox::Triple> {
        let subject = match self.ox_term(&Node::Object(s))? {
            ox::Term::NamedNode(n) => ox::NamedOrBlankNode::from(n),
            ox::Term::BlankNode(b) => b.into(),
            other => return Err(Error::format(format!("a subject is an IRI or a blank node: {other}"))),
        };
        let predicate = match self.ox_term(&Node::Predicate(p))? {
            ox::Term::NamedNode(n) => n,
            other => return Err(Error::format(format!("a predicate is an IRI: {other}"))),
        };
        Ok(ox::Triple::new(subject, predicate, self.ox_term(&Node::Object(o))?))
    }

    /// The term with id `id`, as it goes out: resolved against the base.
    fn term(&self, space: IdSpace, id: u64) -> Result<Term> {
        // Within the evaluation's guard of remote reads (`guarded`).
        Ok(self.bg.to_absolute(self.bg.dictionary().term_raw(space, id)?))
    }

    /// The term of `node` as it goes out: resolved against the base, its
    /// language tag in Jena's case.
    fn ox_term(&self, node: &Node) -> Result<ox::Term> {
        if matches!(node, Node::Object(_) | Node::Predicate(_)) {
            if let Some((_, term)) = self.state.decoded.borrow().iter().find(|(n, _)| n == node) {
                return Ok(term.clone());
            }
            let term = self.decode(node)?;
            let mut missed = self.state.missed.borrow_mut();
            if let Some(at) = missed.iter().position(|n| n == node) {
                missed.remove(at);
                let mut decoded = self.state.decoded.borrow_mut();
                if decoded.len() == DECODED {
                    decoded.pop_front();
                }
                decoded.push_back((node.clone(), term.clone()));
            } else {
                if missed.len() == DECODED {
                    missed.pop_front();
                }
                missed.push_back(node.clone());
            }
            return Ok(term);
        }
        self.decode(node)
    }

    fn decode(&self, node: &Node) -> Result<ox::Term> {
        let term = match node {
            Node::Object(id) => self.term(IdSpace::Object, *id)?,
            Node::Predicate(id) => self.term(IdSpace::Predicate, *id)?,
            Node::Other(t) => return Ok((**t).clone()),
            Node::Seq(_) => {
                let term = self.sequence_term(node)?.expect("a sequence node");
                return seq::spelled(&term);
            }
            Node::Tuple(_) => return Err(Error::Query("a match of a sequence pattern has no term".into())),
        };
        // A sequence goes out spelled out, a literal of the datatype `SEQUENCE`.
        seq::spelled(&term)
    }

    /// The `oxrdf` term of an expression value, exact where the value is one
    /// expressions were given lately, a triple term rebuilt part by part: one a
    /// pattern makes of the values its variables are bound to, given just now.
    fn exact(&self, term: ExpressionTerm) -> Result<ox::Term> {
        let known = self
            .state
            .recent
            .as_ref()
            .and_then(|recent| recent.borrow().iter().rev().find(|(e, _)| *e == term).map(|(_, node)| node.clone()));
        if let Some(node) = known {
            return self.ox_term(&node);
        }
        Ok(match term {
            ExpressionTerm::Triple(t) => {
                let t = *t;
                let subject = match self.exact(t.subject.into())? {
                    ox::Term::NamedNode(n) => ox::NamedOrBlankNode::from(n),
                    ox::Term::BlankNode(b) => b.into(),
                    other => return Err(Error::Query(format!("a triple term's subject is an IRI or a blank node: {other}"))),
                };
                let predicate = match self.exact(ExpressionTerm::NamedNode(t.predicate))? {
                    ox::Term::NamedNode(n) => n,
                    other => return Err(Error::Query(format!("a triple term's predicate is an IRI: {other}"))),
                };
                ox::Triple::new(subject, predicate, self.exact(t.object)?).into()
            }
            other => rendered(other),
        })
    }
}

impl<'a> QueryableDataset<'a> for Dataset<'a> {
    type InternalTerm = Node;
    type Error = Error;

    fn internal_quads_for_pattern(
        &self,
        subject: Option<&Node>,
        predicate: Option<&Node>,
        object: Option<&Node>,
        graph_name: Option<Option<&Node>>,
    ) -> impl Iterator<Item = Result<InternalQuad<Node>>> + use<'a> {
        self.quads(subject, predicate, object, graph_name)
    }

    fn internal_named_graphs(&self) -> impl Iterator<Item = Result<Node>> + use<'a> {
        let named = Rc::clone(&self.state.named);
        (0..named.len()).map(move |i| Ok(named[i].0.clone()))
    }

    fn contains_internal_graph_name(&self, graph_name: &Node) -> Result<bool> {
        let state = &self.state;
        Ok(*graph_name == state.union_name || state.default_names.contains(graph_name) || state.named_ids.contains_key(graph_name))
    }

    fn internalize_term(&self, term: ox::Term) -> Result<Node> {
        limits::step();
        if let (true, ox::Term::BlankNode(b)) = (self.state.take_ids.get(), &term)
            && let Some(n) = b.as_ref().unique_id()
        {
            let (high, id) = ((n >> 64) as u64, n as u64);
            if high & !1 == ids_mark() {
                return Ok(if high & 1 == 0 { Node::Object(id) } else { Node::Predicate(id) });
            }
        }
        if let ox::Term::NamedNode(n) = &term
            && let Some(i) = n.as_str().strip_prefix(ESCAPED).and_then(|i| i.parse::<usize>().ok())
            && let Some(escaped) = self.state.escaped.get(i)
        {
            return self.internal(escaped.clone());
        }
        // What an expression is before it is evaluated: `IF(false, 1 + 1, 01)` is the literal it was
        // written with (see `stored`).
        if stored::Kept::stands_in(&term) {
            return self.value_node(self.state.kept.given(&term));
        }
        self.internal(term)
    }

    fn externalize_term(&self, node: Node) -> Result<ox::Term> {
        if self.state.send_ids {
            let (kind, id) = match node {
                Node::Object(id) => (0, id),
                Node::Predicate(id) => (1, id),
                _ => return self.ox_term(&node),
            };
            return Ok(ox::BlankNode::new_from_unique_id((u128::from(ids_mark() | kind) << 64) | u128::from(id)).into());
        }
        self.ox_term(&node)
    }

    fn externalize_expression_term(&self, node: Node) -> Result<ExpressionTerm> {
        // A sequence goes to an expression as a handle, a match as which of its values are bound.
        match &node {
            Node::Tuple(values) => return Ok(ExpressionTerm::from(self.tuple_literal(values))),
            Node::Seq(_) => {
                let shared = self.state.seq.as_ref().ok_or_else(|| Error::Query("a sequence where none was expected".into()))?;
                return Ok(ExpressionTerm::from(self.handle(shared, &node)?));
            }
            Node::Object(id) if self.bg.dictionary().is_sequence(*id) => {
                if let Some(shared) = &self.state.seq {
                    return Ok(ExpressionTerm::from(self.handle(shared, &node)?));
                }
            }
            _ => {}
        }
        let recording = self.state.recording_temporal.get();
        let id = match node {
            Node::Object(id) => Some(id),
            _ => None,
        };
        let cached = id.and_then(|id| self.state.expressions.borrow().get(&id).cloned());
        let expressed = match cached {
            // Kept before dates were recorded (while the planner looked for a first row): recorded now.
            Some(e) if recording && e.recorded.is_none() => match &e.term {
                ox::Term::Literal(l) => match temporal::recorded(&e.value, l) {
                    Some(r) => {
                        let e = Rc::new(Expressed { recorded: Some(r), ..(*e).clone() });
                        self.state.expressions.borrow_mut().insert(id.expect("kept by id"), Rc::clone(&e));
                        e
                    }
                    None => e,
                },
                _ => e,
            },
            Some(e) => e,
            None => {
                let term = self.ox_term(&node)?;
                // A sequence in a triple term as its handle.
                let value = numeric::read(self.value_of(term.clone())?);
                // Once for a term that is kept: what it is noted in is kept as long.
                wide::notice(&self.state.met, &value);
                let recorded = match &term {
                    ox::Term::Literal(l) if recording => temporal::recorded(&value, l),
                    _ => None,
                };
                let e = Rc::new(Expressed { value, term, recorded });
                if let Some(id) = id {
                    let mut kept = self.state.expressions.borrow_mut();
                    if kept.len() >= EXPRESSIONS {
                        kept.clear();
                    }
                    kept.insert(id, Rc::clone(&e));
                }
                e
            }
        };
        limits::text(text_of(&expressed.value));
        let expression = expressed.value.clone();
        let stored = match (&self.state.exact, &expressed.term) {
            (Some(_), term @ (ox::Term::Literal(_) | ox::Term::Triple(_))) => Some(term.clone()),
            _ => None,
        };
        if let (true, Some(r)) = (recording, expressed.recorded.clone()) {
            temporal::record(&self.state.temporal, r);
        }
        if let Some(slot) = &self.state.exact
            && let Ok(mut last) = slot.lock()
        {
            *last = stored.map(|l| (expression.clone(), l));
        }
        {
            let mut parts = self.state.parts.borrow_mut();
            parts.clear();
            if let (ExpressionTerm::Triple(t), Node::Object(id)) = (&expression, &node)
                && let Some([s, p, o]) = self.bg.dictionary().triple_term_ids(*id)?
            {
                parts.push_back((t.subject.clone().into(), Node::Object(s)));
                parts.push_back((ExpressionTerm::NamedNode(t.predicate.clone()), self.predicate_node(p)?));
                parts.push_back((t.object.clone(), Node::Object(o)));
            }
        }
        if let Some(recent) = &self.state.recent {
            let mut recent = recent.borrow_mut();
            if recent.len() == RECENT {
                recent.pop_front();
            }
            recent.push_back((expression.clone(), node));
        }
        Ok(expression)
    }

    fn internalize_expression_term(&self, term: ExpressionTerm) -> Result<Node> {
        let text = text_of(&term);
        limits::made(text);
        limits::text(text);
        // The term it stands in for: the one an expression gives, and not its value (see `stored`).
        if matches!(term, ExpressionTerm::OtherTypedLiteral { .. } | ExpressionTerm::Triple(_)) {
            let made = ox::Term::from(term.clone());
            if stored::Kept::stands_in(&made) {
                return self.value_node(self.state.kept.given(&made));
            }
        }
        // A value of the tuple last given to an expression: a sequence pattern's match, or a group's.
        if let ExpressionTerm::NamedNode(n) = &term
            && let Some(node) = self.part(n.as_str())
        {
            return node;
        }
        {
            // A part of the triple term last given: spareval asks for them one after the other,
            // subject first, when it matches a pattern. Asked for in any other order, it is a value
            // computed that happens to be one's.
            let mut parts = self.state.parts.borrow_mut();
            if parts.front().is_some_and(|(part, _)| *part == term) {
                return Ok(parts.pop_front().expect("a part was found").1);
            }
            parts.clear();
        }
        self.value_node(match term {
            ExpressionTerm::Triple(_) => self.exact(term)?,
            other => rendered(other),
        })
    }
}

/// How long the text of a value is, its own or of the parts it has.
fn text_of(value: &ExpressionTerm) -> usize {
    match value {
        ExpressionTerm::NamedNode(n) => n.as_str().len(),
        ExpressionTerm::StringLiteral(value)
        | ExpressionTerm::LangStringLiteral { value, .. }
        | ExpressionTerm::DirLangStringLiteral { value, .. }
        | ExpressionTerm::OtherTypedLiteral { value, .. } => value.len(),
        ExpressionTerm::Triple(t) => text_of(&t.object),
        _ => 0,
    }
}

/// The node of `term`: its id if the store holds it.
fn node_of(bg: &BeakGraph, term: ox::Term) -> Result<Node> {
    let known = seq::term_of(&term);
    Ok(match stored(bg, &known)? {
        Some(node) => node,
        // A triple term as `node_of_term` makes it: one with a sequence in it spelled one way.
        None if matches!(known, Term::Triple(_)) => Node::Other(Rc::new(seq::spelled(&known)?)),
        None => Node::Other(Rc::new(jena_case(term))),
    })
}

fn node_of_term(bg: &BeakGraph, term: &Term) -> Result<Node> {
    Ok(match stored(bg, term)? {
        Some(node) => node,
        None => Node::Other(Rc::new(seq::spelled(term)?)),
    })
}

/// The prefix of an IRI that names a stored entity by its id: how
/// `scope::graphs` names a named graph, which may be a blank node.
const NODE: &str = "urn:x-beakgraph:node:";

/// The node of `term` if the store holds it, as the store would hold it
/// (see [`BeakGraph::set_base`]).
fn stored(bg: &BeakGraph, term: &Term) -> Result<Option<Node>> {
    if let Some(id) = term.as_iri().and_then(|iri| iri.strip_prefix(NODE)).and_then(|id| id.parse::<u64>().ok())
        && (1..=bg.dictionary().num_entities()).contains(&id)
    {
        return Ok(Some(Node::Object(id)));
    }
    let term = bg.to_storage(term)?;
    let dictionary = bg.dictionary();
    Ok(match term {
        Term::Iri(_) | Term::Blank(_) => match dictionary.locate(IdSpace::Entity, &term)? {
            Some(id) => Some(Node::Object(id)),
            None => dictionary.locate(IdSpace::Predicate, &term)?.map(Node::Predicate),
        },
        _ => dictionary.locate(IdSpace::Object, &term)?.map(Node::Object),
    })
}

/// `term` with its language tags in the case Jena gives them.
fn jena_case(term: ox::Term) -> ox::Term {
    match term {
        ox::Term::Literal(l) => jena_literal(l).into(),
        ox::Term::Triple(t) => {
            let t = *t;
            ox::Triple::new(t.subject, t.predicate, jena_case(t.object)).into()
        }
        other => other,
    }
}

/// `literal` with its language tag in the case Jena gives it (`en-US`).
fn jena_literal(literal: ox::Literal) -> ox::Literal {
    let Some(tag) = literal.language() else {
        return literal;
    };
    let formatted = format_language_tag(tag);
    if formatted == tag {
        return literal;
    }
    let (value, _, _, direction) = literal.destruct();
    match direction {
        Some(d) => ox::Literal::new_directional_language_tagged_literal_unchecked(value, formatted, d),
        None => ox::Literal::new_language_tagged_literal_unchecked(value, formatted),
    }
}

/// What a query is made into before it is evaluated: its language tags given
/// the case Jena's parser gives them, which `spargebra` lowers - what
/// expressions compare them with is in that case, and `LANG("x"@en-us)` is
/// `"en-US"` - and `DATATYPE(?v)` and `STR(?v)` made into [`EXACT_DATATYPE`]
/// and [`EXACT_STR`].
mod rewrite {
    use spargebra::Query;
    use spargebra::algebra::{AggregateExpression, Expression, Function, GraphPattern, OrderExpression};
    use spargebra::term::{GroundTerm, TermPattern, TriplePattern};

    /// What a rewritten query reads.
    #[derive(Clone, Copy, Debug, Default)]
    pub(super) struct Reads {
        /// A stored literal, with [`super::EXACT_DATATYPE`] or [`super::EXACT_STR`].
        pub exact: bool,
        /// Triple terms: it has a triple-term pattern or builds one with `TRIPLE`.
        pub triple_terms: bool,
    }

    /// Rewrites `query`, and says what it reads.
    pub(super) fn query(query: &mut Query) -> Reads {
        let mut rewriter = Rewriter::default();
        match query {
            Query::Select { pattern, .. } | Query::Describe { pattern, .. } | Query::Ask { pattern, .. } => rewriter.pattern(pattern),
            Query::Construct { template, pattern, .. } => {
                template.iter_mut().for_each(|t| rewriter.triple(t));
                rewriter.pattern(pattern);
            }
        }
        rewriter.reads
    }

    fn literal(l: &mut oxrdf::Literal) {
        if l.language().is_some() {
            let taken = std::mem::replace(l, oxrdf::Literal::new_simple_literal(""));
            *l = super::jena_literal(taken);
        }
    }

    fn ground(t: &mut GroundTerm) {
        match t {
            GroundTerm::Literal(l) => literal(l),
            GroundTerm::Triple(t) => ground(&mut t.object),
            GroundTerm::NamedNode(_) => {}
        }
    }

    #[derive(Default)]
    struct Rewriter {
        reads: Reads,
    }

    impl Rewriter {
        fn term(&mut self, t: &mut TermPattern) {
            match t {
                TermPattern::Literal(l) => literal(l),
                TermPattern::Triple(t) => {
                    self.reads.triple_terms = true;
                    self.triple(t);
                }
                _ => {}
            }
        }

        fn triple(&mut self, t: &mut TriplePattern) {
            self.term(&mut t.subject);
            self.term(&mut t.object);
        }

        fn expression(&mut self, e: &mut Expression) {
            match e {
                Expression::Literal(l) => literal(l),
                Expression::Or(a, b)
                | Expression::And(a, b)
                | Expression::Equal(a, b)
                | Expression::SameTerm(a, b)
                | Expression::Greater(a, b)
                | Expression::GreaterOrEqual(a, b)
                | Expression::Less(a, b)
                | Expression::LessOrEqual(a, b)
                | Expression::Add(a, b)
                | Expression::Subtract(a, b)
                | Expression::Multiply(a, b)
                | Expression::Divide(a, b) => {
                    self.expression(a);
                    self.expression(b);
                }
                Expression::In(a, list) => {
                    self.expression(a);
                    list.iter_mut().for_each(|e| self.expression(e));
                }
                Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => self.expression(a),
                Expression::If(a, b, c) => {
                    self.expression(a);
                    self.expression(b);
                    self.expression(c);
                }
                // Of a constant literal, the lexical form and the datatype as written:
                // spareval would read the value and give its canonical form.
                Expression::FunctionCall(Function::Str, args) if matches!(args.as_slice(), [Expression::Literal(_)]) => {
                    let [Expression::Literal(l)] = args.as_slice() else { unreachable!("matched") };
                    *e = Expression::Literal(oxrdf::Literal::new_simple_literal(l.value()));
                }
                Expression::FunctionCall(Function::Datatype, args) if matches!(args.as_slice(), [Expression::Literal(l)] if l.language().is_none()) =>
                {
                    let [Expression::Literal(l)] = args.as_slice() else { unreachable!("matched") };
                    *e = Expression::NamedNode(l.datatype().into_owned());
                }
                Expression::FunctionCall(f @ (Function::Datatype | Function::Str), args)
                    if matches!(args.as_slice(), [Expression::Variable(_)]) =>
                {
                    let name = if matches!(f, Function::Datatype) { super::EXACT_DATATYPE } else { super::EXACT_STR };
                    *f = Function::Custom(oxrdf::NamedNode::new_unchecked(name));
                    self.reads.exact = true;
                }
                Expression::FunctionCall(Function::Triple, list) => {
                    self.reads.triple_terms = true;
                    list.iter_mut().for_each(|e| self.expression(e));
                }
                Expression::Coalesce(list) | Expression::FunctionCall(_, list) => list.iter_mut().for_each(|e| self.expression(e)),
                Expression::Exists(p) => self.pattern(p),
                Expression::NamedNode(_) | Expression::Variable(_) | Expression::Bound(_) => {}
            }
        }

        fn pattern(&mut self, p: &mut GraphPattern) {
            match p {
                GraphPattern::Bgp { patterns } => patterns.iter_mut().for_each(|t| self.triple(t)),
                GraphPattern::Path { subject, object, .. } => {
                    self.term(subject);
                    self.term(object);
                }
                GraphPattern::Join { left, right }
                | GraphPattern::Union { left, right }
                | GraphPattern::Minus { left, right }
                | GraphPattern::Lateral { left, right } => {
                    self.pattern(left);
                    self.pattern(right);
                }
                GraphPattern::LeftJoin { left, right, expression } => {
                    self.pattern(left);
                    self.pattern(right);
                    if let Some(e) = expression {
                        self.expression(e);
                    }
                }
                GraphPattern::Filter { expr, inner } => {
                    self.expression(expr);
                    self.pattern(inner);
                }
                GraphPattern::Extend { inner, expression, .. } => {
                    self.pattern(inner);
                    self.expression(expression);
                }
                GraphPattern::Values { bindings, .. } => {
                    for value in bindings.iter_mut().flatten().flatten() {
                        self.reads.triple_terms |= matches!(value, GroundTerm::Triple(_));
                        ground(value);
                    }
                }
                GraphPattern::OrderBy { inner, expression } => {
                    self.pattern(inner);
                    for o in expression {
                        match o {
                            OrderExpression::Asc(e) | OrderExpression::Desc(e) => self.expression(e),
                        }
                    }
                }
                GraphPattern::Group { inner, aggregates, .. } => {
                    self.pattern(inner);
                    for (_, a) in aggregates {
                        if let AggregateExpression::FunctionCall { expr, .. } = a {
                            self.expression(expr);
                        }
                    }
                }
                GraphPattern::Graph { inner, .. }
                | GraphPattern::Project { inner, .. }
                | GraphPattern::Distinct { inner }
                | GraphPattern::Reduced { inner }
                | GraphPattern::Slice { inner, .. }
                | GraphPattern::Service { inner, .. } => self.pattern(inner),
            }
        }
    }
}

/// `geof:sfIntersects` (`crate::spatial`): two WKT literals, whether they
/// share a point; an error for anything else, or a geometry that cannot be read.
fn with_spatial_functions(evaluator: QueryEvaluator) -> QueryEvaluator {
    evaluator.with_custom_function(ox::NamedNode::new_unchecked(crate::spatial::SF_INTERSECTS), |args| {
        let [ox::Term::Literal(a), ox::Term::Literal(b)] = args else { return None };
        let wkt = |l: &ox::Literal| (l.datatype().as_str() == crate::spatial::WKT_LITERAL).then(|| l.value().to_owned());
        let answer = crate::spatial::sf_intersects(&wkt(a)?, &wkt(b)?)?;
        Some(ox::Literal::from(answer).into())
    })
}

#[cfg(test)]
mod tests {
    use super::{BeakGraph, Cancellation, QueryOptions, QueryResultsFormat};

    /// A query that reads nothing stops when its switch is thrown, and one
    /// whose steps are limited by itself.
    #[test]
    fn computing_stops_as_reading_does() {
        let bg = BeakGraph::open("../../testdata/appendix_a/appendixA.h5").unwrap();
        let block = |i: usize| format!("VALUES ?v{i} {{ {} }}", (0..300).map(|n| n.to_string()).collect::<Vec<_>>().join(" "));
        let product: String = (0..5).map(block).collect();
        for text in [format!("SELECT (COUNT(*) AS ?n) {{ {product} }}"), format!("SELECT * {{ {product} }} ORDER BY ?v3")] {
            let query = bg.parse_query(&text).unwrap();
            let run = |cancel: &Cancellation| {
                let options = QueryOptions { one_thread: true, cancellation: Some(cancel.clone()), ..Default::default() };
                bg.evaluate_then(&query, &options, None, |answer| answer?.write(QueryResultsFormat::Json, std::io::sink()))
            };
            let began = std::time::Instant::now();
            let switch = Cancellation::new();
            let thrown = switch.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(200));
                thrown.cancel();
            });
            assert!(run(&switch).is_err() && !switch.is_spent(), "{text:.40}");
            let few = Cancellation::after(1_000_000);
            assert!(run(&few).is_err() && few.is_spent() && few.is_cancelled(), "{text:.40}");
            assert!(began.elapsed() < std::time::Duration::from_secs(20), "{:?}", began.elapsed());
        }
        // Planned into more patterns than there is room for, over a store of few graphs.
        let nested = format!("SELECT * {{ {}{} }}", "?s ?p ?o FILTER NOT EXISTS { ?s ?p 9 } GRAPH ?g { ".repeat(6), "}".repeat(6));
        let graphs: String = (0..20).map(|i| format!("<http://ex/g{i}> {{ <http://ex/s> <http://ex/p> {i} }}\n")).collect();
        let dir = std::env::temp_dir().join(format!("beakgraph-limits-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.trig"), graphs).unwrap();
        crate::convert::convert_with(&[&dir.join("a.trig")], None, &dir.join("a.h5"), None, &Default::default()).unwrap();
        let many = BeakGraph::open(dir.join("a.h5")).unwrap();
        let query = many.parse_query(&nested).unwrap();
        for (steps, spent) in [(50_000, true), (1_000_000_000, false)] {
            let few = Cancellation::after(steps);
            let options = QueryOptions { one_thread: true, cancellation: Some(few.clone()), ..Default::default() };
            let why = many.evaluate_then(&query, &options, None, |answer| answer.map(drop)).unwrap_err().to_string();
            assert!(few.is_spent() == spent && why.contains("its GRAPH ?g within one another") != spent, "{why}");
        }
        drop(many);
        std::fs::remove_dir_all(&dir).unwrap();
        // Enough steps, and after a stop: evaluation goes on as ever.
        let enough = QueryOptions { cancellation: Some(Cancellation::after(1_000_000)), ..Default::default() };
        let query = bg.parse_query("SELECT * { ?s ?p ?o }").unwrap();
        let n = bg.evaluate_then(&query, &enough, None, |answer| answer?.write(QueryResultsFormat::Json, std::io::sink())).unwrap();
        assert!(n > 0 && !enough.cancellation.unwrap().is_spent());
    }

    /// A worker's token is thrown with the switch, whether it was made before the switch was thrown or after.
    #[test]
    fn a_workers_token_is_thrown_with_the_switch() {
        let switch = Cancellation::new();
        let (before, other) = (switch.child(), switch.child());
        assert!(!before.is_cancelled() && !other.is_cancelled());
        switch.cancel();
        assert!(switch.is_cancelled() && before.is_cancelled() && other.is_cancelled());
        assert!(switch.child().is_cancelled());
        // A clone throws the same switch.
        let (switch, clone) = (Cancellation::new(), Cancellation::new());
        let shared = switch.clone();
        let child = switch.child();
        shared.cancel();
        assert!(child.is_cancelled() && !clone.is_cancelled());
    }
}
