//! A read-only SPARQL endpoint over HTTP, as the reference's `-endpoint`
//! serves one (feature `endpoint`).
//!
//! For one store - an HDF5 file, a Zarr directory or a Zarr ZIP archive -
//! the SPARQL 1.1 Protocol at `/rdf` (`/rdf/query` too), the store's
//! relative IRIs resolved against the URL clients reach it on. For a
//! directory, the directory as W3C Linked Web Storage: every file and
//! directory a resource at its own URL, every store answering SPARQL there,
//! and `/rdf` the SPARQL endpoint of the metadata, which is cached in the
//! directory as `beakgraph.ttl.gz` and refreshed as the files change. A
//! query page at `/sparql/` in both.
//!
//! The server listens on every interface. Links and IRIs are minted on the
//! base each request reached the server on - a proxy's `Forwarded` and
//! `X-Forwarded-*` headers honoured - unless [`Config::base`] fixes one.
//!
//! ```no_run
//! use beakgraph::endpoint::{Config, Endpoint};
//!
//! let endpoint = Endpoint::start(Config::new("data.h5"))?;
//! println!("SPARQL at http://localhost:{}/rdf", endpoint.addr().port());
//! endpoint.wait();
//! # Ok::<_, beakgraph::Error>(())
//! ```

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::{Error, Result};

#[doc(hidden)]
pub mod http;
mod lws;
#[doc(hidden)]
pub mod meta;
mod names;
mod page;
mod rdfwrite;
mod service;
mod sha256;

use http::{Exchange, Handler, Request, Server};
#[doc(hidden)]
pub use lws::problem;
use meta::{Model, Refresher};
#[doc(hidden)]
pub use service::{CACHE_HEADER, COMMIT_THRESHOLD, CONSTRUCT_MAX_TRIPLES};

/// What to serve, and how.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Config {
    /// A store, or a directory of files and stores.
    pub path: PathBuf,
    /// The address to listen on: every interface unless set.
    pub bind: IpAddr,
    /// The port; 0 picks a free one.
    pub port: u16,
    /// The public base URL clients use, ending in `/`; `None` derives it from each request.
    pub base: Option<String>,
    /// The time a query may take; zero for no limit.
    pub timeout: Duration,
    /// The memory a query may hold, in bytes, on all its threads together; 0
    /// for no limit, as it is unless set. It is counted by the binary's
    /// allocator, which is to be a [`crate::memory::Metered`]: with a limit and
    /// without one, the endpoint does not start.
    pub memory_bytes: u64,
    /// How often a directory's metadata is checked against its files; zero for never (but on demand).
    pub refresh: Duration,
    /// Bytes of answers kept for queries asked again; 0 keeps none.
    pub cache_bytes: u64,
    /// The largest answer kept.
    pub cache_entry_bytes: u64,
    /// Read queries to a store as SPARQL-array (`-rdfarray true`,
    /// [`crate::BeakGraph::set_rdf_array`]); off, as SPARQL. A store's
    /// sequences are in its answers either way.
    pub rdf_array: bool,
}

impl Config {
    /// The reference's defaults for `path`: port 8888, 30 s a query, the
    /// metadata checked every 30 s, 256 MiB of answers kept (32 MiB at most
    /// one) - `BEAKGRAPH_RESULT_CACHE_MB` and `BEAKGRAPH_RESULT_CACHE_ENTRY_MB`
    /// change these two, `BEAKGRAPH_LWS_REFRESH_SECONDS` the check - and
    /// rdf-array off.
    pub fn new(path: impl Into<PathBuf>) -> Config {
        let env_u64 = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
        let total = env_u64("BEAKGRAPH_RESULT_CACHE_MB").unwrap_or(256) << 20;
        let entry = env_u64("BEAKGRAPH_RESULT_CACHE_ENTRY_MB").map(|m| m << 20).unwrap_or((total / 8).max(1 << 20));
        Config {
            path: path.into(),
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 8888,
            base: None,
            timeout: Duration::from_secs(30),
            memory_bytes: 0,
            refresh: Duration::from_secs(env_u64("BEAKGRAPH_LWS_REFRESH_SECONDS").unwrap_or(30)),
            cache_bytes: total,
            cache_entry_bytes: entry,
            rdf_array: false,
        }
    }
}

/// A `-base`: an absolute http(s) URL, given back ending in `/`; blank is none.
pub fn public_base(configured: Option<&str>) -> Result<Option<String>> {
    let Some(b) = configured.map(str::trim).filter(|b| !b.is_empty()) else { return Ok(None) };
    let lower = b.to_ascii_lowercase();
    let rest = lower.strip_prefix("http://").or_else(|| lower.strip_prefix("https://"));
    let host = rest.map(|r| r.split(['/', '?', '#']).next().unwrap_or(""));
    if host.is_none_or(|h| h.is_empty() || h.starts_with(':')) || b.contains(char::is_whitespace) {
        return Err(Error::invalid(format!("-base must be an absolute http(s) URL such as https://data.example.org/ (got {b})")));
    }
    Ok(Some(if b.ends_with('/') { b.to_owned() } else { format!("{b}/") }))
}

/// What is served.
enum Mode {
    /// One store, at `/rdf`.
    Single { path: PathBuf },
    /// A directory as storage.
    Directory { root: PathBuf, refresher: Arc<Refresher> },
}

/// What every request shares.
#[doc(hidden)]
pub struct State {
    mode: Mode,
    base: Option<String>,
    timeout: Duration,
    memory: u64,
    stores: service::Stores,
    cache: service::ResultCache,
    views: Mutex<HashMap<(u64, String), Arc<lws::ContainerView>>>,
    metadata: Mutex<Option<Arc<service::MetadataDataset>>>,
    init_time: i64,
}

impl State {
    /// The metadata snapshot of a served directory.
    fn model(&self) -> Option<Arc<Model>> {
        match &self.mode {
            Mode::Directory { refresher, .. } => Some(refresher.current()),
            Mode::Single { .. } => None,
        }
    }

    fn refresher(&self) -> Option<&Arc<Refresher>> {
        match &self.mode {
            Mode::Directory { refresher, .. } => Some(refresher),
            Mode::Single { .. } => None,
        }
    }

    fn storage_root(&self) -> Option<&Path> {
        match &self.mode {
            Mode::Directory { root, .. } => Some(root),
            Mode::Single { .. } => None,
        }
    }
}

impl Handler for State {
    fn handle(&self, req: &Request, ex: &mut Exchange<'_>) -> io::Result<()> {
        // Every link and IRI of an answer would begin with it.
        if self.base.is_none() && lws::requested_base(req).is_none() {
            return ex.send(service::send_error_at(req, 400, "Malformed Forwarded or X-Forwarded-* header", "/badMessage"));
        }
        if asks_user_profile(req) {
            return self.framed(req, ex);
        }
        self.route(req, ex)
    }
}

/// Whether a request asks for its SPARQL answer framed in the JSON-LD
/// `user-profile` profile (the reference's `ProfileInterceptorFilter`): its
/// `Accept` names `application/ld+json` and `profile=user-profile`, and it is
/// a SPARQL request - to `/rdf`, a `application/sparql-query` POST, or a
/// `query=` parameter.
fn asks_user_profile(req: &Request) -> bool {
    let accept = req.header("Accept").unwrap_or("");
    if !(accept.contains("application/ld+json") && accept.contains("profile=user-profile")) {
        return false;
    }
    let path = req.path.as_str();
    if path == "/rdf" || path.starts_with("/rdf/") {
        return true;
    }
    if req.method == "POST" && req.header("Content-Type").is_some_and(|ct| ct.to_ascii_lowercase().starts_with("application/sparql-query"))
    {
        return true;
    }
    req.query.as_deref().is_some_and(|q| q.starts_with("query=") || q.contains("&query="))
}

impl State {
    /// Answers `req` as for `Accept: application/ld+json`, and frames a JSON-LD
    /// answer with the `user-profile` frame before it is sent, as the
    /// reference's filter does: the whole answer held, framed when it succeeded
    /// and is not empty, its status and header fields kept.
    fn framed(&self, req: &Request, ex: &mut Exchange<'_>) -> io::Result<()> {
        let mut headers: Vec<(String, String)> = req.headers.iter().filter(|(n, _)| !n.eq_ignore_ascii_case("Accept")).cloned().collect();
        headers.push(("Accept".to_owned(), "application/ld+json".to_owned()));
        let narrowed = Request {
            method: req.method.clone(),
            path: req.path.clone(),
            query: req.query.clone(),
            http11: req.http11,
            headers,
            body: req.body.clone(),
        };
        let mut body = Vec::new();
        let captured = {
            let mut capture = Exchange::capturing(&mut body);
            self.route(&narrowed, &mut capture)?;
            capture.captured()
        };
        let Some((status, headers)) = captured else {
            return Ok(()); // no answer: the server's 500
        };
        let json_ld = headers.iter().any(|(n, v)| n.eq_ignore_ascii_case("Content-Type") && v.to_ascii_lowercase().contains("ld+json"));
        if status < 300 && json_ld && !body.is_empty() {
            // As much time and memory again as the query had.
            let watchdog = service::Watchdog::start(self, std::time::Instant::now());
            let framed = watchdog.over(|| crate::rdf::jsonld::frame::frame_user_profile(&body));
            body = match framed {
                Ok(framed) => framed,
                Err(e) => {
                    if let Some(stopped) = watchdog.stopped(req) {
                        return ex.send(stopped);
                    }
                    eprintln!("Failed to apply JSON-LD Frame: {e}");
                    return ex.send(service::send_error(req, 500, "Failed to apply JSON-LD Frame"));
                }
            };
        }
        let mut response = http::Response::new(status);
        response.headers = headers;
        response.body = http::Body::Bytes(body);
        ex.send(response)
    }

    fn route(&self, req: &Request, ex: &mut Exchange<'_>) -> io::Result<()> {
        let path = req.path.as_str();
        if path == "/rdf" || path.starts_with("/rdf/") {
            return match &self.mode {
                Mode::Single { path: store } => {
                    if req.method == "OPTIONS" {
                        // A servlet's own answer: the methods it takes.
                        return ex.send(http::Response::new(200).header("Allow", "GET, HEAD, POST, TRACE, OPTIONS"));
                    }
                    if !matches!(req.method.as_str(), "GET" | "HEAD" | "POST") {
                        return ex.send(service::send_error(req, 405, &format!("HTTP method {} is not supported by this URL", req.method)));
                    }
                    let base = format!("{}rdf", lws::live_base(req, self.base.as_deref()));
                    service::query_store(self, req, ex, store, &base, &[])
                }
                Mode::Directory { .. } => {
                    if !matches!(req.method.as_str(), "GET" | "HEAD" | "POST") {
                        return ex.send(service::send_error(req, 405, &format!("HTTP method {} is not supported by this URL", req.method)));
                    }
                    match path {
                        "/rdf" | "/rdf/" | "/rdf/query" | "/rdf/sparql" | "/rdf/get" | "/rdf/data" => {
                            service::query_metadata(self, req, ex)
                        }
                        _ => ex.send(service::send_error(req, 404, "Not Found")),
                    }
                }
            };
        }
        if path == "/sparql" || path.starts_with("/sparql/") {
            return page::serve(req, ex);
        }
        lws::serve(self, req, ex)
    }
}

/// A running endpoint.
pub struct Endpoint {
    server: Server,
    refreshing: Option<Refreshing>,
}

/// A directory's periodic scan, which ends with this.
struct Refreshing(Arc<Refresher>);

impl Drop for Refreshing {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Endpoint {
    /// Opens what `config` names and starts serving it. A directory that is
    /// not itself a Zarr store is served as storage; anything else must open
    /// as a store.
    pub fn start(config: Config) -> Result<Endpoint> {
        let path = std::path::absolute(&config.path)?;
        if !path.exists() {
            return Err(Error::invalid(format!("-endpoint does not exist: {}", config.path.display())));
        }
        let base = public_base(config.base.as_deref())?;
        if config.memory_bytes > 0 && !crate::memory::is_metered() {
            return Err(Error::invalid(
                "a limit on a query's memory needs an allocator that counts it: make beakgraph::memory::Metered this program's #[global_allocator]",
            ));
        }
        let directory = path.is_dir() && !meta::is_zarr_store_dir(&path);
        let (mode, refreshing) = if directory {
            let model = meta::load_or_generate(&path);
            let refresher = Refresher::new(&path, model);
            if refresher.refresh_if_changed() {
                eprintln!("Cached LWS metadata was out of date with {}; regenerated", path.display());
            }
            refresher.start(config.refresh);
            (Mode::Directory { root: path.clone(), refresher: refresher.clone() }, Some(Refreshing(refresher)))
        } else {
            // One store for the server's life: it must open now.
            crate::BeakGraph::open(&path)?;
            (Mode::Single { path: path.clone() }, None)
        };
        let state = Arc::new(State {
            mode,
            base,
            timeout: config.timeout,
            memory: config.memory_bytes,
            stores: service::Stores::new(config.rdf_array),
            cache: service::ResultCache::new(config.cache_bytes, config.cache_entry_bytes),
            views: Mutex::new(HashMap::new()),
            metadata: Mutex::new(None),
            init_time: http::millis(std::time::SystemTime::now()),
        });
        let server = Server::start(SocketAddr::new(config.bind, config.port), state)?;
        Ok(Endpoint { server, refreshing })
    }

    /// The address the endpoint listens on.
    pub fn addr(&self) -> SocketAddr {
        self.server.addr()
    }

    /// Stops the endpoint, as dropping it does.
    pub fn stop(mut self) {
        drop(self.refreshing.take());
        self.server.stop();
    }

    /// Serves until the process ends.
    pub fn wait(self) {
        let Endpoint { server, refreshing } = self;
        server.wait();
        drop(refreshing);
    }
}
