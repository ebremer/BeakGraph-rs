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

pub mod http;
mod lws;
pub mod meta;
mod page;
mod rdfwrite;
mod service;
mod sha256;

use http::{Exchange, Handler, Request, Server};
pub use lws::problem;
use meta::{Model, Refresher};
pub use service::{CACHE_HEADER, COMMIT_THRESHOLD, CONSTRUCT_MAX_TRIPLES};

/// What to serve, and how.
#[derive(Clone, Debug)]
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
    /// How often a directory's metadata is checked against its files; zero for never (but on demand).
    pub refresh: Duration,
    /// Bytes of answers kept for queries asked again; 0 keeps none.
    pub cache_bytes: u64,
    /// The largest answer kept.
    pub cache_entry_bytes: u64,
}

impl Config {
    /// The reference's defaults for `path`: port 8888, 30 s a query, the
    /// metadata checked every 30 s, 256 MiB of answers kept (32 MiB at most
    /// one) - `BEAKGRAPH_RESULT_CACHE_MB` and `BEAKGRAPH_RESULT_CACHE_ENTRY_MB`
    /// change these two, `BEAKGRAPH_LWS_REFRESH_SECONDS` the check.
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
            refresh: Duration::from_secs(env_u64("BEAKGRAPH_LWS_REFRESH_SECONDS").unwrap_or(30)),
            cache_bytes: total,
            cache_entry_bytes: entry,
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
pub struct State {
    mode: Mode,
    base: Option<String>,
    timeout: Duration,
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
    refresher: Option<Arc<Refresher>>,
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
        let directory = path.is_dir() && !meta::is_zarr_store_dir(&path);
        let (mode, refresher) = if directory {
            let model = meta::load_or_generate(&path);
            let refresher = Refresher::new(&path, model);
            if refresher.refresh_if_changed() {
                eprintln!("Cached LWS metadata was out of date with {}; regenerated", path.display());
            }
            refresher.start(config.refresh);
            (Mode::Directory { root: path.clone(), refresher: refresher.clone() }, Some(refresher))
        } else {
            // One store for the server's life: it must open now.
            crate::BeakGraph::open(&path)?;
            (Mode::Single { path: path.clone() }, None)
        };
        let state = Arc::new(State {
            mode,
            base,
            timeout: config.timeout,
            stores: service::Stores::default(),
            cache: service::ResultCache::new(config.cache_bytes, config.cache_entry_bytes),
            views: Mutex::new(HashMap::new()),
            metadata: Mutex::new(None),
            init_time: http::millis(std::time::SystemTime::now()),
        });
        let server = Server::start(SocketAddr::new(config.bind, config.port), state)?;
        Ok(Endpoint { server, refresher })
    }

    /// The address the endpoint listens on.
    pub fn addr(&self) -> SocketAddr {
        self.server.addr()
    }

    /// Stops the endpoint.
    pub fn stop(mut self) {
        if let Some(r) = self.refresher.take() {
            r.close();
        }
        self.server.stop();
    }

    /// Serves until the process ends.
    pub fn wait(self) {
        let Endpoint { server, .. } = self;
        server.wait();
    }
}
