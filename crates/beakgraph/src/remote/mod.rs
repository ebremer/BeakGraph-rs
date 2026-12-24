//! Stores read over HTTP, in place, by range requests (SPEC §10.4), as the
//! reference reads them (`HTTPSeekableByteChannel`, `BG.getBeakGraph(URI)`).
//!
//! An HDF5 file is read by the ranges its metadata and the datasets a query
//! touches cover; a Zarr directory store by its keys - the root document,
//! whose consolidated metadata is the whole hierarchy, and each chunk as it
//! is read. A Zarr store in a ZIP archive is read from a local file only, as
//! the reference has it.
//!
//! Reads go through a cache of 128 KiB blocks, 256 of them, shared by every
//! object of a store and least recently used first out; a second miss right
//! after the previous one reads eight blocks in one request. A request that
//! fails for a reason that may pass - the connection, HTTP 429 or 5xx, a
//! short body - is tried again, five times in all, waiting longer each time
//! or as long as the server's `Retry-After` asks. The object's validator (a
//! strong `ETag`, else `Last-Modified`) is taken when it is first answered
//! and sent with every range as `If-Range`, so that an object replaced
//! while it is read is an error, not two versions mixed. Redirects are
//! followed when an object is first asked for, and its later ranges go
//! where they led, until that place redirects them or refuses them (403,
//! 404: a signed URL that has expired), when the way is asked again. None is
//! followed from `https:` to `http:`. The user and password a URL gives are
//! sent to its own server only, and are in no message.
//!
//! The readers take values out of a dataset without a `Result`, so a block
//! that cannot be read after every attempt unwinds, carrying the error
//! ([`ReadFailure`]), to the nearest [`caught`]: there it is the `Err` it is.
//! Every public call that reads a store is wrapped so and answers a failed
//! read with that error: opening it, a query and its results,
//! `quads_matching`, `count`, the exports, `verify`, the dictionary's
//! readers, and the id-level calls - `count_ids` and the like return a
//! `Result`, and `quad_ids`, `graph_ids` and the other iterators of ids yield
//! one ([`crate::Checked`]), the error their last item. The index's readers are
//! the crate's own; only the bit structures under them ([`crate::bits`]),
//! reached through `Index::levels`, still unwind, unless their caller runs
//! them inside [`caught`]. Opening a store reads its metadata, so a store
//! that does not answer fails to open.
//!
//! `https:` with the feature `https` ([`http`]): rustls, on graviola's
//! cryptography (pure Rust, x86_64 and aarch64), the server's certificate
//! checked against Mozilla's roots and those `SSL_CERT_FILE` or
//! [`http::trust`] adds. Without the feature an `https:` store fails to open.
//! A certificate refused, like an answer that is no HTTP, is not tried again.

use std::cell::Cell;
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use crate::io::Data;
use crate::{Error, Result};

pub mod http;

/// A block of a remote store that could not be read, unwinding to the
/// nearest [`caught`] (the readers take values without a `Result`).
#[derive(Debug)]
pub struct ReadFailure(pub Error);

thread_local! {
    /// How many [`caught`] calls this thread is inside.
    static CATCHING: Cell<u32> = const { Cell::new(0) };
}

/// Runs `f`, a remote read that fails in it its `Err`. Any other panic goes
/// on as it was.
pub fn caught<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    CATCHING.with(|c| c.set(c.get() + 1));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    CATCHING.with(|c| c.set(c.get() - 1));
    match result {
        Ok(result) => result,
        Err(payload) => match payload.downcast::<ReadFailure>() {
            Ok(failure) => Err(failure.0),
            Err(other) => std::panic::resume_unwind(other),
        },
    }
}

/// Whether a read that fails on this thread is caught.
pub(crate) fn is_catching() -> bool {
    CATCHING.with(Cell::get) > 0
}

/// Runs `f`, its panics given back; with `catching`, those of a read that
/// fails too, for whoever waits for it to raise again.
pub(crate) fn given_back<T>(catching: bool, f: impl FnOnce() -> T) -> std::thread::Result<T> {
    CATCHING.with(|c| c.set(c.get() + u32::from(catching)));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    CATCHING.with(|c| c.set(c.get() - u32::from(catching)));
    result
}

/// Fails a read: unwinds with `e` to the nearest [`caught`].
pub(crate) fn fail(e: Error) -> ! {
    std::panic::panic_any(ReadFailure(e))
}

/// Ends what this thread computes: unwinds with `e` to the nearest
/// [`caught`], the panic hook not called; nothing where there is none.
#[cfg_attr(not(feature = "sparql"), allow(dead_code))]
pub(crate) fn stop(e: Error) {
    if CATCHING.with(Cell::get) > 0 {
        std::panic::resume_unwind(Box::new(ReadFailure(e)));
    }
}

/// Keeps the panic hook quiet for a [`ReadFailure`] that a [`caught`] will
/// catch; one that nothing catches is told, then given to the hook there was.
/// Installed once, when the first remote object is opened.
fn quiet_caught_failures() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let failure = info.payload().downcast_ref::<ReadFailure>();
            if failure.is_some() && CATCHING.with(Cell::get) > 0 {
                return;
            }
            if let Some(failure) = failure {
                eprintln!("reading a remote store: {}", failure.0);
            }
            previous(info);
        }));
    });
}

use http::{Client, Url};

/// Bytes a block holds.
pub const BLOCK_SIZE: u64 = 128 * 1024;
/// Blocks the cache of a store holds.
pub const CACHE_BLOCKS: usize = 256;
/// Blocks a read-ahead fetches in one request.
pub const READ_AHEAD_BLOCKS: u64 = 8;
const MAX_ATTEMPTS: u32 = 5;
const RETRY_BASE: Duration = Duration::from_millis(250);
const MAX_BACKOFF: Duration = Duration::from_secs(5);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Whether `path` is a URL this module reads: `http:` or `https:`.
pub fn is_url(path: &str) -> bool {
    let lower = path.get(..8).unwrap_or(path).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// The blocks a store's objects share, least recently used first out.
pub struct BlockCache {
    inner: Mutex<CacheInner>,
    capacity: usize,
}

/// An object's id and a block's index.
type BlockKey = (u64, u64);

/// A block read at its last use.
type CachedBlock = (Arc<[u8]>, u64);

/// The block one thread read last: its object, its index, its bytes.
type LastBlock = Option<(u64, u64, Arc<[u8]>)>;

struct CacheInner {
    blocks: HashMap<BlockKey, CachedBlock>,
    tick: u64,
}

impl BlockCache {
    /// A cache of `capacity` blocks.
    pub fn new(capacity: usize) -> Arc<BlockCache> {
        Arc::new(BlockCache { inner: Mutex::new(CacheInner { blocks: HashMap::new(), tick: 0 }), capacity: capacity.max(2) })
    }

    fn get(&self, key: (u64, u64)) -> Option<Arc<[u8]>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.tick += 1;
        let tick = inner.tick;
        inner.blocks.get_mut(&key).map(|(b, used)| {
            *used = tick;
            b.clone()
        })
    }

    fn put(&self, key: (u64, u64), block: Arc<[u8]>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.tick += 1;
        let tick = inner.tick;
        crate::memory::kept(block.len());
        if let Some((again, _)) = inner.blocks.insert(key, (block, tick)) {
            crate::memory::dropped(again.len());
        }
        while inner.blocks.len() > self.capacity {
            let oldest = inner.blocks.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| *k).expect("not empty");
            if let Some((block, _)) = inner.blocks.remove(&oldest) {
                crate::memory::dropped(block.len());
            }
        }
    }
}

/// What a store's objects share: the connections and the blocks.
#[derive(Clone)]
pub struct Session {
    client: Arc<Client>,
    cache: Arc<BlockCache>,
}

impl Default for Session {
    fn default() -> Self {
        Session { client: Arc::new(Client::new()), cache: BlockCache::new(CACHE_BLOCKS) }
    }
}

impl Session {
    /// Connections and a block cache of their own.
    pub fn new() -> Session {
        Session::default()
    }
}

/// A store's bytes as its caller reads them, a block at a time: content a
/// server keeps behind an interface of its own, say, which is neither a path
/// nor a URL ([`crate::BeakGraph::open_blocks`]). Blocks are asked for often
/// and again: what is worth keeping of them, the implementation keeps.
pub trait Blocks: Send + Sync {
    /// How many bytes there are.
    fn len(&self) -> u64;

    /// Whether there are none.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The bytes of every block but the last, which may be shorter; the same at every call.
    fn block_size(&self) -> u64;

    /// The block `index`, whole: the bytes from `index * block_size()` on. An
    /// error is what the call that needed the block answers.
    fn block(&self, index: u64) -> io::Result<Arc<[u8]>>;
}

/// One object read by its ranges: an HDF5 file, a Zarr key.
pub struct RemoteFile {
    id: u64,
    /// The bytes as the caller reads them, instead of over HTTP.
    blocks: Option<Arc<dyn Blocks>>,
    block_size: u64,
    session: Session,
    original: Url,
    display: String,
    size: u64,
    /// A Zarr chunk the store may not hold, whose bytes are then zeros.
    absent_is_zero: bool,
    state: Mutex<State>,
}

struct State {
    target: Url,
    validator: Option<String>,
    /// Whether `validator` is of an answer to `HEAD`, not of one to a read.
    of_head: bool,
    seen: bool,
    absent: bool,
    last_miss: Option<u64>,
}

impl State {
    /// The target redirects: the next request follows. What `HEAD` was
    /// answered is not of where that leads, whose server may have another
    /// name for the same version.
    fn sent_on(&mut self) {
        self.seen = false;
        if std::mem::take(&mut self.of_head) {
            self.validator = None;
        }
    }
}

fn io_error(msg: impl Into<String>) -> Error {
    Error::Io(io::Error::other(msg.into()))
}

/// A strong `ETag`, else `Last-Modified`: what pins an object's ranges to one version of it.
fn validator_of(r: &http::Response<'_>) -> Option<String> {
    match r.header("ETag") {
        Some(e) if !e.starts_with("W/") => Some(e.to_owned()),
        _ => r.header("Last-Modified").map(str::to_owned),
    }
}

/// `bytes a-b/total` of a `Content-Range`.
fn content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes")?.trim();
    let (range, total) = rest.split_once('/')?;
    let (a, b) = range.split_once('-')?;
    let total = if total.trim() == "*" { None } else { Some(total.trim().parse().ok()?) };
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?, total))
}

fn retry_after(r: &http::Response<'_>) -> Option<Duration> {
    let v = r.header("Retry-After")?.trim();
    v.parse::<u64>().ok().map(|s| Duration::from_secs(s).min(MAX_RETRY_AFTER))
}

fn backoff(attempt: u32, server: Option<Duration>) {
    let wait = server.unwrap_or_else(|| (RETRY_BASE * 2u32.pow(attempt.saturating_sub(2))).min(MAX_BACKOFF));
    // A little jitter, so that clients do not retry in step.
    let jitter = Duration::from_millis(u64::from(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().subsec_millis() % 50,
    ));
    std::thread::sleep(wait + jitter);
}

impl RemoteFile {
    /// Opens the object at `url`, asking its size (a HEAD request, else a
    /// one-byte range for a server that refuses HEAD).
    pub fn open(session: &Session, url: &str) -> Result<Arc<RemoteFile>> {
        quiet_caught_failures();
        let parsed = Url::parse(url).ok_or_else(|| Error::invalid(format!("not an http(s) URL: {url}")))?;
        let display = parsed.without_query();
        let mut last = None;
        for attempt in 1..=MAX_ATTEMPTS {
            if attempt > 1 {
                backoff(attempt, None);
            }
            let probe = session.client.send("HEAD", &parsed, &[], true);
            let probe = match probe {
                Ok(r) => r,
                // What no attempt changes: no TLS here, a certificate refused, an answer that is no HTTP.
                Err(e) if matches!(e.kind(), io::ErrorKind::Unsupported | io::ErrorKind::InvalidData) => return Err(Error::Io(e)),
                Err(e) => {
                    last = Some(format!("{e}"));
                    continue;
                }
            };
            match probe.status {
                200 => {
                    let size = probe.header("Content-Length").and_then(|l| l.trim().parse::<u64>().ok());
                    let validator = validator_of(&probe);
                    let target = probe.url.clone();
                    let _ = probe.body(0);
                    if let Some(size) = size {
                        return Ok(Self::with(session, parsed, display, size, target, validator, true, true, false));
                    }
                    return Self::open_by_range(session, parsed, display);
                }
                404 => return Err(Error::Io(io::Error::new(io::ErrorKind::NotFound, format!("{display} is not there (HTTP 404)")))),
                403 | 405 | 501 => return Self::open_by_range(session, parsed, display),
                429 | 500..=599 => last = Some(format!("HTTP {}", probe.status)),
                s => return Err(io_error(format!("{display}: HTTP {s} asking its size"))),
            }
        }
        Err(io_error(format!("Cannot open {display}: {}", last.unwrap_or_default())))
    }

    fn open_by_range(session: &Session, url: Url, display: String) -> Result<Arc<RemoteFile>> {
        let r = session
            .client
            .send("GET", &url, &[("Range", "bytes=0-0".into())], true)
            .map_err(|e| io_error(format!("Cannot open {display}: {e}")))?;
        let total = match r.status {
            206 => r.header("Content-Range").and_then(content_range).and_then(|(_, _, t)| t),
            200 => r.header("Content-Length").and_then(|l| l.trim().parse().ok()),
            s => return Err(io_error(format!("Cannot open {display}: HTTP {s}"))),
        };
        let Some(size) = total else {
            return Err(io_error(format!("Cannot open {display}: the server does not say how long it is")));
        };
        let (target, validator) = (r.url.clone(), validator_of(&r));
        let _ = r.body(1);
        Ok(Self::with(session, url, display, size, target, validator, false, true, false))
    }

    /// The object at `url` of `size` bytes, asked nothing until it is read
    /// (a Zarr chunk, whose length the array's metadata says). When
    /// `absent_is_zero`, an object the server does not have reads as zeros.
    pub fn sized(session: &Session, url: Url, size: u64, absent_is_zero: bool) -> Arc<RemoteFile> {
        let (display, target) = (url.without_query(), url.clone());
        Self::with(session, url, display, size, target, None, false, false, absent_is_zero)
    }

    #[allow(clippy::too_many_arguments)]
    fn with(
        session: &Session,
        original: Url,
        display: String,
        size: u64,
        target: Url,
        validator: Option<String>,
        of_head: bool,
        seen: bool,
        absent_is_zero: bool,
    ) -> Arc<RemoteFile> {
        Arc::new(RemoteFile {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            blocks: None,
            block_size: BLOCK_SIZE,
            session: session.clone(),
            original,
            display,
            size,
            absent_is_zero,
            state: Mutex::new(State { target, validator, of_head, seen, absent: false, last_miss: None }),
        })
    }

    /// The bytes `blocks` gives; `name` is for messages.
    pub fn from_blocks(blocks: Arc<dyn Blocks>, name: &str) -> Result<Arc<RemoteFile>> {
        quiet_caught_failures();
        let (size, block_size) = (blocks.len(), blocks.block_size());
        if block_size == 0 {
            return Err(Error::invalid("blocks of 0 bytes"));
        }
        // Never asked: every read goes through `blocks`.
        let url = Url::parse("http://localhost/").ok_or_else(|| Error::invalid("not a URL"))?;
        let file = Self::with(&Session::new(), url.clone(), name.to_owned(), size, url, None, false, true, false);
        let mut file = Arc::into_inner(file).expect("made just now");
        file.blocks = Some(blocks);
        file.block_size = block_size;
        Ok(Arc::new(file))
    }

    /// How many bytes the object holds.
    pub fn len(&self) -> u64 {
        self.size
    }

    /// Whether the object is empty.
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    /// The object's URL without its query: what it is called in messages.
    pub fn display(&self) -> &str {
        &self.display
    }

    /// Bytes `start..end` of the object.
    pub fn read(&self, start: u64, end: u64) -> Result<Vec<u8>> {
        if start > end || end > self.size {
            return Err(Error::format(format!("bytes {start}..{end} lie outside {} of {} bytes", self.display, self.size)));
        }
        let mut out = Vec::with_capacity((end - start) as usize);
        let mut at = start;
        while at < end {
            let index = at / self.block_size;
            let block = self.block(index)?;
            let within = (at - index * self.block_size) as usize;
            let n = ((block.len() - within) as u64).min(end - at) as usize;
            out.extend_from_slice(&block[within..within + n]);
            at += n as u64;
        }
        Ok(out)
    }

    /// The block `index`, from the cache or fetched (with the next ones, when reads run in order).
    fn block(&self, index: u64) -> Result<Arc<[u8]>> {
        if let Some(blocks) = &self.blocks {
            let start = index.checked_mul(self.block_size).filter(|s| *s < self.size);
            let want = start.map(|s| self.block_size.min(self.size - s));
            let block = blocks.block(index).map_err(Error::Io)?;
            if want != Some(block.len() as u64) {
                return Err(io_error(format!("{}: block {index} holds {} bytes, not {want:?}", self.display, block.len())));
            }
            return Ok(block);
        }
        if let Some(b) = self.session.cache.get((self.id, index)) {
            return Ok(b);
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // Another thread may have fetched it while this one waited.
        if let Some(b) = self.session.cache.get((self.id, index)) {
            return Ok(b);
        }
        let blocks = self.size.div_ceil(BLOCK_SIZE);
        let sequential = state.last_miss == Some(index.wrapping_sub(1));
        let count = if sequential { READ_AHEAD_BLOCKS.min(blocks - index).max(1) } else { 1 };
        let start = index * BLOCK_SIZE;
        let end = (start + count * BLOCK_SIZE).min(self.size);
        let bytes = if state.absent { vec![0; (end - start) as usize] } else { self.fetch(&mut state, start, end)? };
        state.last_miss = Some(index + count - 1);
        drop(state);
        let mut asked = None;
        for i in 0..count {
            let from = (i * BLOCK_SIZE) as usize;
            if from >= bytes.len() {
                break;
            }
            let to = (from + BLOCK_SIZE as usize).min(bytes.len());
            let block: Arc<[u8]> = Arc::from(&bytes[from..to]);
            self.session.cache.put((self.id, index + i), block.clone());
            if i == 0 {
                asked = Some(block);
            }
        }
        asked.ok_or_else(|| Error::format(format!("block {index} lies outside {}", self.display)))
    }

    /// Bytes `start..end` by a range request, tried again while the failure may pass.
    fn fetch(&self, state: &mut State, start: u64, end: u64) -> Result<Vec<u8>> {
        let expected = end - start;
        let mut last = String::new();
        let mut wait = None;
        for attempt in 1..=MAX_ATTEMPTS {
            if attempt > 1 {
                backoff(attempt, wait.take());
            }
            let mut headers = vec![("Range", format!("bytes={start}-{}", end - 1))];
            if let Some(v) = &state.validator {
                headers.push(("If-Range", v.clone()));
            }
            // Once it is known where the object is, a redirect is news ([`State::sent_on`]).
            let follow = !state.seen;
            let response = match self.session.client.send("GET", &state.target, &headers, follow) {
                Ok(r) => r,
                // What no attempt changes: no TLS here, a certificate refused, an answer that is no HTTP.
                Err(e) if matches!(e.kind(), io::ErrorKind::Unsupported | io::ErrorKind::InvalidData) => return Err(Error::Io(e)),
                Err(e) => {
                    last = e.to_string();
                    continue;
                }
            };
            // A redirect target that has expired (a presigned URL): back to the original, once.
            if matches!(response.status, 403 | 404) && state.target != self.original && state.seen {
                state.target = self.original.clone();
                state.seen = false;
                last = format!("HTTP {} at the redirect target", response.status);
                continue;
            }
            match response.status {
                206 => {
                    let Some((a, b, total)) = response.header("Content-Range").and_then(content_range) else {
                        return Err(io_error(format!("{}: a 206 without a Content-Range for bytes {start}-{}", self.display, end - 1)));
                    };
                    if let Some(total) = total
                        && total != self.size
                    {
                        return Err(io_error(format!(
                            "{} changed while it was read: {} bytes at open, now {total}",
                            self.display, self.size
                        )));
                    }
                    if (a, b) != (start, end - 1) {
                        return Err(io_error(format!(
                            "{}: bytes {start}-{} answered with Content-Range bytes {a}-{b}",
                            self.display,
                            end - 1
                        )));
                    }
                    if let (Some(pinned), Some(now)) = (&state.validator, response.header("ETag"))
                        && pinned.starts_with('"')
                        && !now.starts_with("W/")
                        && now != pinned
                    {
                        return Err(io_error(format!("{} changed while it was read: ETag {pinned} at open, now {now}", self.display)));
                    }
                    let first = !state.seen;
                    let (validator, target) = (validator_of(&response), response.url.clone());
                    match response.body(expected) {
                        Ok(body) if body.len() as u64 == expected => {
                            if first {
                                state.seen = true;
                                state.validator = validator;
                                state.of_head = false;
                                state.target = target;
                            }
                            return Ok(body);
                        }
                        Ok(body) => last = format!("a body of {} bytes for {expected}", body.len()),
                        Err(e) => last = e.to_string(),
                    }
                }
                200 if start == 0 && self.size <= expected && state.validator.is_none() => {
                    // The whole object is the range asked for.
                    let body = response.body(expected).map_err(|e| io_error(format!("{}: {e}", self.display)))?;
                    if body.len() as u64 == expected {
                        state.seen = true;
                        return Ok(body);
                    }
                    last = format!("a body of {} bytes for {expected}", body.len());
                }
                200 => {
                    let now = validator_of(&response);
                    if state.validator.is_some() && now != state.validator {
                        return Err(io_error(format!(
                            "{} changed while it was read: If-Range {} no longer matches",
                            self.display,
                            state.validator.as_deref().unwrap_or("")
                        )));
                    }
                    return Err(io_error(format!(
                        "{} does not support HTTP range requests (bytes {start}-{} answered with 200)",
                        self.display,
                        end - 1
                    )));
                }
                // It answered `HEAD` itself and sends those who read elsewhere, or has moved it since.
                s @ (301 | 302 | 303 | 307 | 308) if state.seen => {
                    state.sent_on();
                    wait = Some(Duration::ZERO);
                    last = format!("HTTP {s}");
                }
                404 if !state.seen && self.absent_is_zero => {
                    state.absent = true;
                    let _ = response.body(1 << 16);
                    return Ok(vec![0; expected as usize]);
                }
                404 if !state.seen => {
                    return Err(Error::Io(io::Error::new(io::ErrorKind::NotFound, format!("{} is not there (HTTP 404)", self.display))));
                }
                416 => {
                    return Err(io_error(format!(
                        "{}: bytes {start}-{} cannot be read (HTTP 416): shorter than {} bytes",
                        self.display,
                        end - 1,
                        self.size
                    )));
                }
                s @ (429 | 500..=599) => {
                    wait = retry_after(&response);
                    last = format!("HTTP {s}");
                }
                s => return Err(io_error(format!("{}: HTTP {s} reading bytes {start}-{}", self.display, end - 1))),
            }
        }
        Err(io_error(format!("{}: bytes {start}-{} could not be read after {MAX_ATTEMPTS} attempts: {last}", self.display, end - 1)))
    }

    /// The byte at `at`, which must lie inside the object; fails ([`fail`])
    /// when it cannot be read.
    pub(crate) fn byte(&self, at: u64) -> u8 {
        let index = at / self.block_size;
        let block = self.block_or_fail(index);
        block[(at - index * self.block_size) as usize]
    }

    /// Bytes `at..at + out.len()`; fails ([`fail`]) when they cannot be read.
    pub(crate) fn fill(&self, at: u64, out: &mut [u8]) {
        let mut pos = at;
        let mut done = 0;
        while done < out.len() {
            let index = pos / self.block_size;
            let block = self.block_or_fail(index);
            let within = (pos - index * self.block_size) as usize;
            let n = (block.len() - within).min(out.len() - done);
            out[done..done + n].copy_from_slice(&block[within..within + n]);
            done += n;
            pos += n as u64;
        }
    }

    fn block_or_fail(&self, index: u64) -> Arc<[u8]> {
        thread_local! {
            static LAST: std::cell::RefCell<LastBlock> = const { std::cell::RefCell::new(None) };
        }
        if let Some(b) = LAST.with(|l| l.borrow().as_ref().filter(|(id, i, _)| *id == self.id && *i == index).map(|(_, _, b)| b.clone())) {
            return b;
        }
        match self.block(index) {
            Ok(b) => {
                LAST.with(|l| *l.borrow_mut() = Some((self.id, index, b.clone())));
                b
            }
            Err(e) => fail(e),
        }
    }
}

impl std::fmt::Debug for RemoteFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RemoteFile({}, {} bytes)", self.display, self.size)
    }
}

/// A key's segment in a URL path: what a segment may not hold, percent-encoded.
fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A Zarr directory store over HTTP: its keys are URLs below the store's.
pub struct RemoteKeys {
    session: Session,
    base: Url,
    display: String,
}

impl RemoteKeys {
    /// The store at `url` (no trailing `/` needed).
    pub fn new(session: &Session, url: &str) -> Result<RemoteKeys> {
        let parsed = Url::parse(url).ok_or_else(|| Error::invalid(format!("not an http(s) URL: {url}")))?;
        let (path, query) = match parsed.target.split_once('?') {
            Some((p, q)) => (p.to_owned(), Some(q.to_owned())),
            None => (parsed.target.clone(), None),
        };
        // Keys go below the store's path; a query (a signature) would not survive that.
        if query.is_some() {
            return Err(Error::unsupported(format!("{}: a Zarr store's URL with a query cannot address its keys", parsed.without_query())));
        }
        let mut base = parsed.clone();
        base.target = path.trim_end_matches('/').to_owned();
        Ok(RemoteKeys { session: session.clone(), base, display: parsed.without_query() })
    }

    fn key_url(&self, key: &str) -> Url {
        let encoded: Vec<String> = key.split('/').map(encode_segment).collect();
        let mut url = self.base.clone();
        url.target = format!("{}/{}", self.base.target, encoded.join("/"));
        url
    }
}

impl RemoteKeys {
    /// The value of `key`, read whole; `None` when the server has none.
    fn fetch(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let parsed = self.key_url(key);
        let mut last = String::new();
        for attempt in 1..=MAX_ATTEMPTS {
            if attempt > 1 {
                backoff(attempt, None);
            }
            match self.session.client.send("GET", &parsed, &[], true) {
                Ok(r) if r.status == 200 => match r.body(256 << 20) {
                    Ok(body) => return Ok(Some(body)),
                    Err(e) => last = e.to_string(),
                },
                Ok(r) if r.status == 404 => return Ok(None),
                Ok(r) if r.status == 429 || r.status >= 500 => last = format!("HTTP {}", r.status),
                Ok(r) => return Err(io_error(format!("{}/{key}: HTTP {}", self.display, r.status))),
                // What no attempt changes: no TLS here, a certificate refused, an answer that is no HTTP.
                Err(e) if matches!(e.kind(), io::ErrorKind::Unsupported | io::ErrorKind::InvalidData) => return Err(Error::Io(e)),
                Err(e) => last = e.to_string(),
            }
        }
        Err(io_error(format!("{}/{key} could not be read: {last}", self.display)))
    }

    /// The chunk `key` of an array whose chunks hold `len` bytes, read as it
    /// is used, without asking first; zeros where the server has none, when
    /// `fill_is_zero`.
    pub(crate) fn get_chunk(&self, key: &str, len: u64, fill_is_zero: bool) -> Result<Data> {
        let file = RemoteFile::sized(&self.session, self.key_url(key), len, fill_is_zero);
        Ok(Data::remote(file))
    }
}

impl std::fmt::Debug for RemoteKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RemoteKeys({})", self.display)
    }
}

/// The store's keys as Multara reads them: each value read whole when it is
/// asked for (documents, and the chunks of typed arrays); nothing listed.
impl multara_zarr::Store for RemoteKeys {
    fn get(&self, key: &str) -> multara_core::Result<Option<Arc<dyn multara_io::ReadAt>>> {
        match self.fetch(key) {
            Ok(Some(body)) => Ok(Some(Arc::new(body))),
            Ok(None) => Ok(None),
            Err(e) => Err(multara_core::Error::from(io::Error::other(e.to_string()))),
        }
    }

    fn list(&self, _prefix: &str) -> multara_core::Result<Option<Vec<String>>> {
        Ok(None)
    }

    fn describe(&self) -> String {
        self.display.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_ranges_come_apart() {
        assert_eq!(content_range("bytes 0-99/1000"), Some((0, 99, Some(1000))));
        assert_eq!(content_range("bytes 5-9/*"), Some((5, 9, None)));
        assert_eq!(content_range("items 1-2/3"), None);
        assert!(is_url("HTTP://x/y") && is_url("https://x") && !is_url("C:/data/x.h5") && !is_url("x"));
    }

    #[test]
    fn the_cache_forgets_the_least_used() {
        let c = BlockCache::new(2);
        c.put((1, 0), Arc::from(&[0u8][..]));
        c.put((1, 1), Arc::from(&[1u8][..]));
        assert!(c.get((1, 0)).is_some());
        c.put((1, 2), Arc::from(&[2u8][..]));
        assert!(c.get((1, 0)).is_some() && c.get((1, 1)).is_none() && c.get((1, 2)).is_some());
    }
}
