//! SPARQL over HTTP: the SPARQL 1.1 Protocol's query operation, as the
//! reference answers it (`BGSparqlService` for a store, Fuseki for a
//! directory's metadata).
//!
//! A store's answers: `SELECT` and `ASK` in JSON, CSV or TSV when the
//! `Accept` header names one, XML otherwise; `CONSTRUCT` and `DESCRIBE` in
//! N-Triples or Turtle (Jena's streaming writer's, with the query's
//! prefixes), streamed, or JSON-LD and RDF/XML, held whole and so limited to
//! a million triples. Document-relative IRIs are resolved against
//! the URL the store is served from. A query over its time limit is answered
//! 503; an answer is kept, and given again to the same query, unless it may
//! change from run to run. An answer is held back until 16 KiB of it are
//! written, so that a failure in its first rows is still answered with a
//! status; past that it streams, and a failure ends the connection.

use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use spargebra::Query;

use super::http::{Exchange, Request, Response, STACK, Stream};
use super::rdfwrite::{self, Triple};
use super::{State, problem};
use crate::sparql::{Answer, Cancellation, QueryOptions, QueryResults, QueryResultsFormat, term_of, write_results};
use crate::term::Term;
use crate::{BeakGraph, Error};

/// What a response may hold back before it is sent: an error found while it
/// is held back is still answered with a status.
pub const COMMIT_THRESHOLD: usize = 16 * 1024;
/// The most triples of an answer in a format that must be held whole.
pub const CONSTRUCT_MAX_TRIPLES: u64 = 1_000_000;
/// The response header that says whether an answer came from the cache.
pub const CACHE_HEADER: &str = "X-BeakGraph-Cache";

/// An error as the reference's servlet container answers one (`sendError`,
/// Jetty's error handler): a page in HTML or plain text as the `Accept`
/// header allows, none when it allows neither, and none but for GET, POST
/// and HEAD.
pub fn send_error(req: &Request, status: u16, message: &str) -> Response {
    let base = super::lws::live_base(req, None);
    let uri = format!("{}{}{}", base.trim_end_matches('/'), req.path, req.query.as_deref().map(|q| format!("?{q}")).unwrap_or_default());
    send_error_at(req, status, message, &uri)
}

/// [`send_error`], the page naming `uri` as the request's.
pub fn send_error_at(req: &Request, status: u16, message: &str, uri: &str) -> Response {
    let response = Response::new(status).header("Cache-Control", "must-revalidate,no-cache,no-store");
    if !matches!(req.method.as_str(), "GET" | "POST" | "HEAD") {
        return response;
    }
    let escape = |s: &str| -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&apos;"),
                c => out.push(c),
            }
        }
        out
    };
    match error_page(req.header("Accept")) {
        Some(true) => {
            let m = escape(message);
            let body = format!(
                "<html>\n<head>\n<meta http-equiv=\"Content-Type\" content=\"text/html;charset=UTF-8\"/>\n<title>Error {status} {m}</title>\n</head>\n<body>\n<h2>HTTP ERROR {status} {m}</h2>\n<table>\n<tr><th>URI:</th><td>{}</td></tr>\n<tr><th>STATUS:</th><td>{status}</td></tr>\n<tr><th>MESSAGE:</th><td>{m}</td></tr>\n</table>\n\n</body>\n</html>\n",
                escape(uri)
            );
            response.bytes("text/html;charset=utf-8", body.into_bytes())
        }
        Some(false) => {
            // Java's %n after the first line: the platform's line end.
            let nl = if cfg!(windows) { "\r\n" } else { "\n" };
            let body = format!("HTTP ERROR {status} {}\nURI: {uri}{nl}STATUS: {status}{nl}MESSAGE: {message}{nl}", escape(message));
            response.bytes("text/plain;charset=utf-8", body.into_bytes())
        }
        None => response,
    }
}

/// The error page an `Accept` header takes: `Some(true)` HTML, `Some(false)` plain text, `None` neither.
fn error_page(accept: Option<&str>) -> Option<bool> {
    let Some(accept) = accept.filter(|a| !a.trim().is_empty()) else { return Some(true) };
    let mut ranges: Vec<(f64, usize, String)> = accept
        .split(',')
        .enumerate()
        .map(|(i, r)| {
            let mut parts = r.trim().split(';');
            let kind = parts.next().unwrap_or("").trim().to_ascii_lowercase();
            // One that is no number - `NaN` is one to Rust - is as none.
            let q = parts.filter_map(|p| p.trim().strip_prefix("q=")).find_map(|q| q.trim().parse().ok().filter(|q: &f64| q.is_finite()));
            let q = q.unwrap_or(1.0);
            (q, i, kind)
        })
        .collect();
    ranges.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    for (q, _, kind) in ranges {
        if q <= 0.0 {
            continue;
        }
        match kind.as_str() {
            "text/html" | "text/*" | "*/*" => return Some(true),
            "text/plain" | "application/json" | "text/json" => return Some(false),
            _ => {}
        }
    }
    None
}

/// The query a request carries: the `query` parameter of a GET or a form, or the body of any other POST.
pub fn extract_query(req: &Request) -> Option<String> {
    match req.method.as_str() {
        "GET" | "HEAD" => {
            req.query.as_deref().and_then(|q| super::http::parse_form(q).into_iter().find(|(n, _)| n == "query").map(|(_, v)| v))
        }
        "POST" if req.is_form() => req.param("query"),
        "POST" => Some(String::from_utf8_lossy(&req.body).into_owned()),
        _ => None,
    }
}

/// Whether a request is a SPARQL query to a store (`isSparqlRequest`).
pub fn is_sparql_request(req: &Request) -> bool {
    match req.method.as_str() {
        "POST" => {
            let ct = req.header("Content-Type").map(str::to_ascii_lowercase).unwrap_or_default();
            ct.starts_with("application/sparql-query")
                || (ct.starts_with("application/x-www-form-urlencoded") && req.param("query").is_some())
        }
        "GET" | "HEAD" => req.param("query").is_some(),
        _ => false,
    }
}

/// The SPARQL Protocol's dataset: `default-graph-uri` and `named-graph-uri`, which replace the query's own.
fn protocol_dataset(req: &Request) -> (Vec<String>, Vec<String>) {
    (req.param_values("default-graph-uri"), req.param_values("named-graph-uri"))
}

/// A store's answer format for a query and an `Accept` header, lower-cased (`responseFormat`).
fn response_format(query: &Query, accept: &str) -> &'static str {
    match query {
        Query::Select { .. } | Query::Ask { .. } => {
            if accept.contains("json") {
                "json"
            } else if accept.contains("csv") {
                "csv"
            } else if accept.contains("tab-separated-values") {
                "tsv"
            } else {
                "xml"
            }
        }
        _ => {
            if accept.contains("n-triples") || accept.contains("ntriples") {
                "nt"
            } else if accept.contains("turtle") {
                "ttl"
            } else if accept.contains("json") {
                "jsonld"
            } else {
                "rdfxml"
            }
        }
    }
}

fn content_type(format: &str) -> &'static str {
    match format {
        "json" => "application/sparql-results+json",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "xml" => "application/sparql-results+xml",
        "nt" => "application/n-triples",
        "ttl" => "text/turtle",
        "jsonld" => "application/ld+json",
        _ => "application/rdf+xml",
    }
}

fn results_format(format: &str) -> QueryResultsFormat {
    match format {
        "json" => QueryResultsFormat::Json,
        "csv" => QueryResultsFormat::Csv,
        "tsv" => QueryResultsFormat::Tsv,
        _ => QueryResultsFormat::Xml,
    }
}

/// Whether the answer to a query may change from one run to the next: a
/// function of the clock or of chance, a fresh blank node, another endpoint.
fn unstable(query: &Query) -> bool {
    let text = query.to_string();
    ["NOW()", "RAND()", "UUID()", "STRUUID()", "BNODE(", "SERVICE"].iter().any(|f| text.contains(f))
}

/// Kept answers, the least used going first when they hold more than their limit.
pub struct ResultCache {
    total: u64,
    entry: u64,
    inner: Mutex<CacheInner>,
}

/// A kept answer: its content type and body.
type Kept = Arc<(String, Vec<u8>)>;

#[derive(Default)]
struct CacheInner {
    /// Each answer, and when it was last used.
    map: std::collections::HashMap<CacheKey, (Kept, u64)>,
    weight: u64,
    tick: u64,
}

/// The store instance, the query spelled one way with its dataset, the base, the format.
type CacheKey = (u64, String, String, &'static str);

impl ResultCache {
    /// A cache of at most `total` bytes, no answer over `entry` bytes; a total of 0 keeps nothing.
    pub fn new(total: u64, entry: u64) -> Self {
        ResultCache { total, entry: entry.min(total), inner: Mutex::new(CacheInner::default()) }
    }

    fn weight(key: &CacheKey, body: &[u8]) -> u64 {
        body.len() as u64 + 2 * key.1.len() as u64 + 2 * key.2.len() as u64 + 64
    }

    fn get(&self, key: &CacheKey) -> Option<Kept> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.tick += 1;
        let tick = inner.tick;
        inner.map.get_mut(key).map(|(entry, used)| {
            *used = tick;
            entry.clone()
        })
    }

    fn put(&self, key: CacheKey, content_type: String, body: Vec<u8>) {
        if self.total == 0 || body.len() as u64 > self.entry {
            return;
        }
        let weight = Self::weight(&key, &body);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.tick += 1;
        let tick = inner.tick;
        if let Some((old, _)) = inner.map.insert(key.clone(), (Arc::new((content_type, body)), tick)) {
            inner.weight -= Self::weight(&key, &old.1);
        }
        inner.weight += weight;
        if inner.weight > self.total {
            let mut by_use: Vec<(u64, CacheKey)> = inner.map.iter().map(|(k, (_, used))| (*used, k.clone())).collect();
            by_use.sort();
            for (_, k) in by_use {
                if inner.weight <= self.total {
                    break;
                }
                if let Some((e, _)) = inner.map.remove(&k) {
                    inner.weight -= Self::weight(&k, &e.1);
                }
            }
        }
    }

    /// Whether answers are kept at all.
    fn on(&self) -> bool {
        self.total > 0
    }

    /// The largest answer kept, in bytes.
    fn entry_limit(&self) -> u64 {
        self.entry
    }
}

/// A response body held back up to [`COMMIT_THRESHOLD`] bytes, then streamed;
/// a copy kept for the cache while it is small enough.
struct Committer<'e, 'a> {
    sink: Sink<'e, 'a>,
    headers: Vec<(String, String)>,
    capture: Option<Vec<u8>>,
    capture_limit: u64,
    client_failed: bool,
}

enum Sink<'e, 'a> {
    Pending(&'e mut Exchange<'a>, Vec<u8>),
    Streaming(Stream<'e, 'a>),
    Gone,
}

impl<'e, 'a> Committer<'e, 'a> {
    fn new(ex: &'e mut Exchange<'a>, headers: Vec<(String, String)>, capture_limit: Option<u64>) -> Self {
        Committer {
            sink: Sink::Pending(ex, Vec::new()),
            headers,
            capture: capture_limit.map(|_| Vec::new()),
            capture_limit: capture_limit.unwrap_or(0),
            client_failed: false,
        }
    }

    fn committed(&self) -> bool {
        matches!(self.sink, Sink::Streaming(_))
    }

    /// The response sent whole (if it was held back) or finished; the body kept, if it may be.
    fn finish(self) -> io::Result<Option<Vec<u8>>> {
        let Committer { sink, headers, capture, .. } = self;
        match sink {
            Sink::Pending(ex, buf) => {
                let mut response = Response::new(200);
                response.headers = headers;
                response.body = super::http::Body::Bytes(buf);
                ex.send(response)?;
            }
            Sink::Streaming(stream) => stream.finish()?,
            Sink::Gone => return Err(io::Error::other("response gone")),
        }
        Ok(capture)
    }

    /// The response failed: answered with `error` if nothing was sent yet;
    /// else the connection is to be closed (`Err`).
    fn fail(self, error: Response) -> io::Result<()> {
        match self.sink {
            Sink::Pending(ex, _) => ex.send(error),
            Sink::Streaming(stream) => {
                drop(stream);
                Err(io::Error::other("the response failed after it began"))
            }
            Sink::Gone => Err(io::Error::other("response gone")),
        }
    }
}

impl Write for Committer<'_, '_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Some(c) = &mut self.capture {
            if c.len() as u64 + data.len() as u64 > self.capture_limit {
                self.capture = None;
            } else {
                c.extend_from_slice(data);
            }
        }
        if let Sink::Pending(_, buf) = &mut self.sink {
            buf.extend_from_slice(data);
            if buf.len() < COMMIT_THRESHOLD {
                return Ok(data.len());
            }
            let Sink::Pending(ex, buf) = std::mem::replace(&mut self.sink, Sink::Gone) else { unreachable!() };
            let mut stream = match ex.stream(200, &self.headers) {
                Ok(s) => s,
                Err(e) => {
                    self.client_failed = true;
                    return Err(e);
                }
            };
            if let Err(e) = stream.write_all(&buf) {
                self.client_failed = true;
                return Err(e);
            }
            self.sink = Sink::Streaming(stream);
            return Ok(data.len());
        }
        match &mut self.sink {
            Sink::Streaming(s) => s.write_all(data).map(|()| data.len()).inspect_err(|_| self.client_failed = true),
            _ => Err(io::Error::other("response gone")),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        // A flush does not commit what is held back.
        Ok(())
    }
}

/// The limits of a query, on its time and its memory: its switch is thrown past either.
pub struct Watchdog {
    cancel: Cancellation,
    done: Option<mpsc::Sender<()>>,
    started: Instant,
    limit: Duration,
    memory: u64,
}

impl Watchdog {
    /// The limits `state` has, for what began at `started`.
    pub fn start(state: &State, started: Instant) -> Watchdog {
        let (limit, memory) = (state.timeout, state.memory);
        let mut cancel = Cancellation::new();
        if memory > 0 {
            cancel = cancel.with_memory(memory);
        }
        let (tx, rx) = mpsc::channel::<()>();
        if !limit.is_zero() {
            let left = limit.saturating_sub(started.elapsed());
            if left.is_zero() {
                cancel.cancel();
            } else {
                let switch = cancel.clone();
                let _ = std::thread::Builder::new().name("query-timeout".into()).spawn(move || {
                    if let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(left) {
                        switch.cancel();
                    }
                });
            }
        }
        Watchdog { cancel, done: Some(tx), started, limit, memory }
    }

    /// Runs `f`, no query but work on its answer, within the limits.
    pub fn over<T>(&self, f: impl FnOnce() -> crate::Result<T>) -> crate::Result<T> {
        let _watching = crate::sparql::limits::within(&self.cancel);
        crate::remote::caught(f)
    }

    /// The answer of a query stopped at a limit, if this one was.
    pub fn stopped(&self, req: &Request) -> Option<Response> {
        let why = if self.cancel.is_over_memory() {
            let most = self.memory.div_ceil(1 << 20);
            format!("Query stopped: it held more than {most} MB of memory (server limit; adjustable with -memoryMB)")
        } else if self.cancel.is_cancelled() {
            format!("Query timed out after {}s (server limit; adjustable with -timeout)", self.limit.as_secs())
        } else {
            return None;
        };
        Some(send_error(req, 503, &why))
    }

    fn within_limit(&self) -> bool {
        self.limit.is_zero() || self.started.elapsed() < self.limit
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        drop(self.done.take());
    }
}

/// Answers a SPARQL request to the store at `path`, its relative IRIs resolved against `base`.
pub fn query_store(
    state: &State,
    req: &Request,
    ex: &mut Exchange<'_>,
    path: &Path,
    base: &str,
    extra: &[(String, String)],
) -> io::Result<()> {
    let mut answered = Extra { ex, extra };
    query_store_inner(state, req, &mut answered, path, base)
}

/// An exchange whose responses all carry some headers more.
struct Extra<'x, 'e, 'a> {
    ex: &'x mut Exchange<'e>,
    extra: &'a [(String, String)],
}

impl<'x, 'e, 'a> Extra<'x, 'e, 'a> {
    fn send(&mut self, mut r: Response) -> io::Result<()> {
        let mut headers = self.extra.to_vec();
        headers.append(&mut r.headers);
        r.headers = headers;
        self.ex.send(r)
    }
}

fn query_store_inner(state: &State, req: &Request, ex: &mut Extra<'_, '_, '_>, path: &Path, base: &str) -> io::Result<()> {
    let Some(text) = extract_query(req).filter(|q| !q.trim().is_empty()) else {
        return ex.send(send_error(req, 400, "No SPARQL query provided"));
    };
    // The time to open the store and to read the query counts too.
    let started = Instant::now();
    let (bg, store_id) = match state.stores.get(path, base) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("SPARQL query handling failed for {}: {e}", path.display());
            return ex.send(send_error(req, 500, "Query execution failed"));
        }
    };
    let query = match bg.parse_query(&text) {
        Ok(q) => q,
        Err(e) => return ex.send(send_error(req, 400, &format!("Query parse error: {e}"))),
    };
    let accept = req.header("Accept").unwrap_or("").to_ascii_lowercase();
    let format = response_format(&query, &accept);
    let (default_graphs, named_graphs) = protocol_dataset(req);
    let key = (state.cache.on() && !unstable(&query))
        // The query whatever its comments and spacing, as the reference keys it.
        .then(|| (store_id, format!("{}\n{default_graphs:?}\n{named_graphs:?}", crate::sparql::query_key(&text)), base.to_owned(), format));
    if let Some(kept) = key.as_ref().and_then(|k| state.cache.get(k)) {
        let (content_type, body) = &*kept;
        return ex.send(Response::new(200).header(CACHE_HEADER, "hit").bytes(content_type, body.clone()));
    }
    let cached = if key.is_some() { "miss" } else { "bypass" };
    let mut headers = ex.extra.to_vec();
    headers.push((CACHE_HEADER.to_owned(), cached.to_owned()));
    headers.push(("Content-Type".to_owned(), content_type(format).to_owned()));
    let watchdog = Watchdog::start(state, started);
    if let Some(stopped) = watchdog.stopped(req) {
        return ex.send(stopped.header(CACHE_HEADER, cached));
    }
    let options = QueryOptions { default_graphs, named_graphs, cancellation: Some(watchdog.cancel.clone()), ..Default::default() };
    // Within the call, so that an answer split among workers is written as their rows come.
    bg.evaluate_then(&query, &options, Some(results_format(format)), |results| {
        let results = match results {
            Ok(r) => r,
            Err(e) => return ex.send(evaluation_error(req, &e, &watchdog).header(CACHE_HEADER, cached)),
        };
        let extra = ex.extra.to_vec();
        let mut out = Committer::new(ex.ex, headers, key.is_some().then(|| state.cache.entry_limit()));
        let written = write_buffered(req, results, format, &text, &watchdog, &mut out);
        match written {
            Ok(None) => {
                let kept = out.finish()?;
                if let (Some(key), Some(body)) = (key, kept)
                    && watchdog.within_limit()
                {
                    state.cache.put(key, content_type(format).to_owned(), body);
                }
                Ok(())
            }
            Ok(Some(refusal)) => out.fail(prepend(extra, refusal.header(CACHE_HEADER, cached))),
            Err(e) => {
                if out.client_failed {
                    return Ok(()); // the client went away: nothing more to say
                }
                let committed = out.committed();
                let response = prepend(extra, evaluation_error(req, &e, &watchdog).header(CACHE_HEADER, cached));
                if !committed && response.status == 500 {
                    eprintln!("SPARQL query execution failed: {e}");
                }
                out.fail(response)
            }
        }
    })
}

fn prepend(mut headers: Vec<(String, String)>, mut r: Response) -> Response {
    headers.append(&mut r.headers);
    r.headers = headers;
    r
}

fn evaluation_error(req: &Request, e: &Error, watchdog: &Watchdog) -> Response {
    if let Some(stopped) = watchdog.stopped(req) {
        return stopped;
    }
    match e {
        Error::Query(m) | Error::Invalid(m) | Error::Unsupported(m) => send_error(req, 400, &format!("Query error: {m}")),
        _ => send_error(req, 500, "Query execution failed"),
    }
}

/// [`write_answer`] through a buffer of [`COMMIT_THRESHOLD`] bytes: the
/// writers write a token at a time, and each write to the response is a
/// check of what is held back and kept, which made a large answer half again
/// as slow to send as to write to a file (OKN's
/// `scales/ontology-by-docket-entry`, 2.2 GB: 46 s, 29 s). What is buffered is
/// passed on when the answer is whole, and dropped when it fails or is
/// refused, which is then answered as before.
fn write_buffered(
    req: &Request,
    results: Answer<'_>,
    format: &str,
    text: &str,
    watchdog: &Watchdog,
    out: &mut Committer<'_, '_>,
) -> crate::Result<Option<Response>> {
    let mut buffered = io::BufWriter::with_capacity(COMMIT_THRESHOLD, out);
    match write_answer(req, results, format, text, watchdog, &mut buffered) {
        Ok(None) => {
            buffered.flush()?;
            Ok(None)
        }
        other => {
            let _ = buffered.into_parts();
            other
        }
    }
}

/// Writes an answer; `Ok(Some(response))` when it is refused instead.
fn write_answer(
    req: &Request,
    answer: Answer<'_>,
    format: &str,
    text: &str,
    watchdog: &Watchdog,
    out: &mut dyn Write,
) -> crate::Result<Option<Response>> {
    let results = match answer {
        // Solutions the workers wrote already, in the format asked for.
        Answer::Written(written) => {
            written.write(out)?;
            return Ok(None);
        }
        Answer::Results(results) => results,
    };
    match results {
        QueryResults::Graph(triples) => {
            let mut triples = triples.map(|t| {
                t.map(|t| {
                    let object = term_of(&t.object);
                    (Term::from_oxrdf(&t.subject.into()), Term::iri(t.predicate.as_str()), object)
                })
                .map_err(|e| io::Error::other(Error::Query(e.to_string())))
            });
            write_graph(req, &mut triples, format, &rdfwrite::query_prefixes(text), watchdog, out)
        }
        QueryResults::Boolean(b) if format == "csv" || format == "tsv" => {
            // Jena's form: a header of its own, then the value.
            let text = if format == "csv" { format!("_askResult\r\n{b}\r\n") } else { format!("?_askResult\n{b}\n") };
            out.write_all(text.as_bytes())?;
            Ok(None)
        }
        other => {
            write_results(other, results_format(format), out)?;
            Ok(None)
        }
    }
}

/// Writes a graph answer in `format`: streamed, or held whole and limited.
fn write_graph(
    req: &Request,
    triples: &mut dyn Iterator<Item = io::Result<Triple>>,
    format: &str,
    prefixes: &[(String, String)],
    watchdog: &Watchdog,
    out: &mut dyn Write,
) -> crate::Result<Option<Response>> {
    let unwrap = |e: io::Error| -> Error {
        match e.downcast::<Error>() {
            Ok(inner) => inner,
            Err(e) => Error::Io(e),
        }
    };
    match format {
        "nt" => {
            rdfwrite::write_ntriples(out, triples).map_err(unwrap)?;
        }
        "ttl" => {
            crate::export::write_turtle_stream(out, prefixes, triples).map_err(unwrap)?;
        }
        _ => {
            let mut held = Vec::new();
            for t in triples {
                held.push(t.map_err(unwrap)?);
                if held.len() as u64 > CONSTRUCT_MAX_TRIPLES {
                    return Ok(Some(send_error(
                        req,
                        413,
                        &format!(
                            "Result exceeds {CONSTRUCT_MAX_TRIPLES} triples, the limit for a response format that must be held in memory; \
                             request text/turtle or application/n-triples, which are streamed"
                        ),
                    )));
                }
            }
            if held.iter().any(rdfwrite::needs_rdf12) {
                return Ok(Some(send_error(
                    req,
                    400,
                    "Result contains RDF 1.2 triple terms or RDF-array sequences, which this response format cannot represent; request text/turtle",
                )));
            }
            let body = if format == "jsonld" {
                let mut body = Vec::new();
                crate::export::write_graph_jsonld(&held, prefixes, &mut body)?;
                body
            } else {
                let mut body = Vec::new();
                if let Err(e) = crate::remote::caught(|| crate::export::write_graph_rdfxml(&held, prefixes, &mut body)) {
                    if watchdog.stopped(req).is_some() {
                        return Err(e);
                    }
                    // What Jena's writer throws on: a bare 500, as the reference's endpoint sends it.
                    return Ok(Some(Response::new(500).header("Cache-Control", "must-revalidate,no-cache,no-store")));
                }
                body
            };
            out.write_all(&body)?;
        }
    }
    Ok(None)
}

/// The formats Fuseki offers for solutions, and for graphs, in its order of preference.
const SOLUTION_TYPES: [&str; 6] = [
    "application/sparql-results+json",
    "application/sparql-results+xml",
    "text/csv",
    "text/tab-separated-values",
    "application/json",
    "application/xml",
];

/// Fuseki's content type for a format of its own choosing.
fn fuseki_content_type(chosen: &str) -> &'static str {
    match chosen {
        "json" => "application/sparql-results+json; charset=utf-8",
        "application/json" => "application/json;charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "tsv" => "text/tab-separated-values; charset=utf-8",
        "application/xml" => "application/xml",
        other => content_type(other),
    }
}
const GRAPH_TYPES: [&str; 4] = ["text/turtle", "application/n-triples", "application/ld+json", "application/rdf+xml"];

/// The format of a metadata answer, and its content type: the `format` or
/// `output` parameter, else the `Accept` header, else Fuseki's default -
/// XML for a request without one.
fn metadata_format(query: &Query, req: &Request) -> (&'static str, &'static str) {
    let (format, as_asked) = metadata_choice(query, req);
    (format, fuseki_content_type(as_asked))
}

fn metadata_choice(query: &Query, req: &Request) -> (&'static str, &'static str) {
    let solutions = matches!(query, Query::Select { .. } | Query::Ask { .. });
    if let Some(asked) = req.param("format").or_else(|| req.param("output")) {
        let asked = asked.to_ascii_lowercase();
        let by_name = match asked.as_str() {
            "json" | "srj" => Some("json"),
            "xml" | "srx" => Some("xml"),
            "csv" => Some("csv"),
            "tsv" => Some("tsv"),
            "ttl" | "turtle" => Some("ttl"),
            "nt" | "ntriples" | "n-triples" => Some("nt"),
            "jsonld" | "json-ld" => Some("jsonld"),
            "rdfxml" | "rdf/xml" | "xml-rdf" => Some("rdfxml"),
            _ => None,
        };
        if let Some(f) = by_name {
            return (f, f);
        }
    }
    if solutions && req.header("Accept").is_none() {
        return ("xml", "xml");
    }
    let offered: &[&str] = if solutions { &SOLUTION_TYPES } else { &GRAPH_TYPES };
    let chosen = super::lws::negotiate(req.header("Accept"), offered);
    match chosen {
        Some("application/sparql-results+json") => ("json", "json"),
        Some("application/json") => ("json", "application/json"),
        Some("application/sparql-results+xml") => ("xml", "xml"),
        Some("application/xml") => ("xml", "application/xml"),
        Some("text/csv") => ("csv", "csv"),
        Some("text/tab-separated-values") => ("tsv", "tsv"),
        Some("application/n-triples") => ("nt", "nt"),
        Some("application/ld+json") => ("jsonld", "jsonld"),
        Some("application/rdf+xml") => ("rdfxml", "rdfxml"),
        Some(_) => ("ttl", "ttl"),
        None if solutions => ("json", "json"),
        None => ("ttl", "ttl"),
    }
}

const FUSEKI_VARY: &str = "Accept,Accept-Encoding,Accept-Charset,Origin,Access-Control-Request-Method,Access-Control-Request-Headers";

/// The metadata of a served directory as a dataset: its model the default graph.
pub struct MetadataDataset {
    generation: u64,
    dataset: oxrdf::Dataset,
}

/// Answers a SPARQL request to a directory's metadata (`/rdf`, `/rdf/query`, `/rdf/sparql`):
/// the model the default graph, read-only.
pub fn query_metadata(state: &State, req: &Request, ex: &mut Exchange<'_>) -> io::Result<()> {
    let Some(model) = state.model() else {
        return ex.send(problem(req, 404, Some("No resource at this URI")));
    };
    let dataset = {
        let mut held = state.metadata.lock().unwrap_or_else(|e| e.into_inner());
        if held.as_ref().is_none_or(|d| d.generation != model.generation) {
            let mut dataset = oxrdf::Dataset::new();
            for (s, p, o) in model.triples() {
                // The server's own paths stay on the server.
                if o.as_iri().is_some_and(|i| i.starts_with("file:")) {
                    continue;
                }
                if let (Ok(s), Ok(p), Ok(o)) = (s.to_oxrdf(), p.to_oxrdf(), o.to_oxrdf())
                    && let (Ok(s), oxrdf::Term::NamedNode(p)) = (oxrdf::NamedOrBlankNode::try_from(s), p)
                {
                    dataset.insert(&oxrdf::Quad::new(s, p, o, oxrdf::GraphName::DefaultGraph));
                }
            }
            *held = Some(Arc::new(MetadataDataset { generation: model.generation, dataset }));
        }
        held.clone().expect("set above")
    };
    let Some(text) = extract_query(req).filter(|q| !q.trim().is_empty()) else {
        if req.method == "GET" || req.method == "HEAD" {
            return graph_store_read(req, ex, &dataset.dataset);
        }
        return ex.send(send_error(req, 400, "No SPARQL query provided"));
    };
    let started = Instant::now();
    let query = match crate::sparql::parse_plain(&text, STACK) {
        Ok(q) => q,
        Err(e) => return ex.send(send_error(req, 400, &format!("Parse error: {e}"))),
    };
    let (format, content_type) = metadata_format(&query, req);
    let watchdog = Watchdog::start(state, started);
    if let Some(stopped) = watchdog.stopped(req) {
        return ex.send(stopped);
    }
    crate::sparql::plain::evaluate(&dataset.dataset, query, &watchdog.cancel, |results| {
        let results = match results {
            Ok(r) => r,
            Err(e) => {
                return ex.send(watchdog.stopped(req).unwrap_or_else(|| send_error(req, 400, &format!("Query error: {e}"))));
            }
        };
        let headers = vec![("Vary".to_owned(), FUSEKI_VARY.to_owned()), ("Content-Type".to_owned(), content_type.to_owned())];
        let mut out = Committer::new(ex, headers, None);
        match write_buffered(req, Answer::Results(results), format, &text, &watchdog, &mut out) {
            Ok(None) => out.finish().map(|_| ()),
            Ok(Some(refusal)) => out.fail(refusal),
            Err(_) if out.client_failed => Ok(()),
            Err(e) => out.fail(watchdog.stopped(req).unwrap_or_else(|| send_error(req, 400, &format!("Query error: {e}")))),
        }
    })
}

/// A graph store read of the metadata: `?default`, or no parameter (the dataset, its one graph); a named graph is not there.
fn graph_store_read(req: &Request, ex: &mut Exchange<'_>, dataset: &oxrdf::Dataset) -> io::Result<()> {
    if req.param("graph").is_some() {
        return ex.send(send_error(req, 404, "No such graph"));
    }
    let chosen =
        super::lws::negotiate(req.header("Accept"), &["application/trig", "text/turtle", "application/n-quads", "application/n-triples"]);
    let content_type = chosen.unwrap_or("application/trig");
    let mut triples = dataset.iter().map(|q| {
        let q = oxrdf::Quad::from(q);
        Ok((Term::from_oxrdf(&q.subject.into()), Term::iri(q.predicate.as_str()), Term::from_oxrdf(&q.object)))
    });
    let mut body = Vec::new();
    if content_type == "text/turtle" || content_type == "application/trig" {
        rdfwrite::write_turtle(&mut body, &super::meta::prefixes(), &mut triples)?;
    } else {
        rdfwrite::write_ntriples(&mut body, &mut triples)?;
    }
    ex.send(Response::new(200).header("Vary", FUSEKI_VARY).bytes(content_type, body))
}

/// Opened stores, each opened once whatever the bases it is asked with, and
/// again when its file changes.
pub struct Stores {
    open: Mutex<std::collections::HashMap<std::path::PathBuf, Opened>>,
    next_id: std::sync::atomic::AtomicU64,
    /// Whether their queries are read as SPARQL-array.
    rdf_array: bool,
}

struct Opened {
    /// Without a base: a client names a host as it likes, and each name is another base.
    bg: BeakGraph,
    id: u64,
    signature: Option<(u64, std::time::SystemTime)>,
    used: Instant,
}

/// Stores kept open at once.
const MAX_OPEN: usize = 64;

/// What tells a store's file has been replaced: the size and time of the file, or of a Zarr store's `zarr.json`.
fn signature(path: &Path) -> Option<(u64, std::time::SystemTime)> {
    let file = if path.is_dir() { path.join("zarr.json") } else { path.to_owned() };
    let meta = std::fs::metadata(file).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

impl Stores {
    /// No store opened yet; `rdf_array` for those to come ([`BeakGraph::set_rdf_array`]).
    pub fn new(rdf_array: bool) -> Stores {
        Stores { open: Mutex::new(std::collections::HashMap::new()), next_id: std::sync::atomic::AtomicU64::new(1), rdf_array }
    }

    /// The store at `path` with `base`, and the number of this opening of it.
    pub fn get(&self, path: &Path, base: &str) -> crate::Result<(BeakGraph, u64)> {
        let (bg, id) = self.opened(path)?;
        Ok((bg.with_base(base)?, id))
    }

    fn opened(&self, path: &Path) -> crate::Result<(BeakGraph, u64)> {
        let now = signature(path);
        let kept = |open: &mut std::collections::HashMap<std::path::PathBuf, Opened>| {
            let o = open.get_mut(path).filter(|o| o.signature == now)?;
            o.used = Instant::now();
            Some((o.bg.clone(), o.id))
        };
        if let Some(found) = kept(&mut self.open.lock().unwrap_or_else(|e| e.into_inner())) {
            return Ok(found);
        }
        let bg = BeakGraph::open(path)?.with_rdf_array(self.rdf_array).with_query_stack(STACK);
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        // Opened by another request in the meantime.
        if let Some(found) = kept(&mut open) {
            return Ok(found);
        }
        let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if open.len() >= MAX_OPEN
            && !open.contains_key(path)
            && let Some(oldest) = open.iter().min_by_key(|(_, o)| o.used).map(|(k, _)| k.clone())
        {
            open.remove(&oldest);
        }
        open.insert(path.to_owned(), Opened { bg: bg.clone(), id, signature: now, used: Instant::now() });
        Ok((bg, id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client names a host as it likes: each name opened the store again, with caches of its own.
    #[test]
    fn a_store_is_opened_once_whatever_its_bases() {
        let testdata = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
        let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("stores-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.h5");
        std::fs::copy(testdata.join("export/quads.h5"), &path).unwrap();
        let stores = Stores::new(false);
        let (first, id) = stores.get(&path, "http://h0/a.h5").unwrap();
        for i in 1..200 {
            let base = format!("http://h{i}/a.h5");
            let (bg, again) = stores.get(&path, &base).unwrap();
            assert_eq!((again, bg.base()), (id, Some(base.as_str())));
            assert!(std::ptr::eq(bg.dictionary(), first.dictionary()), "{base}");
        }
        assert_eq!((first.base(), stores.open.lock().unwrap().len()), (Some("http://h0/a.h5"), 1));
        assert!(stores.get(&path, "no base").is_err());
        // A file replaced, as its time tells, is another store.
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1)).unwrap();
        let (bg, replaced) = stores.get(&path, "http://h0/a.h5").unwrap();
        assert!(replaced != id && !std::ptr::eq(bg.dictionary(), first.dictionary()));
        assert_eq!(stores.open.lock().unwrap().len(), 1);
        drop((first, bg, stores));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
