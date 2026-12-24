//! A small HTTP/1.1 server on the standard library: what the endpoint needs
//! and no more. A thread a connection, persistent connections, request
//! bodies by length or in chunks, responses whole or streamed in chunks, and
//! limits on everything a client sends.

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The longest request line or header line taken.
const MAX_LINE: usize = 64 * 1024;
/// The most header bytes taken, all lines together.
const MAX_HEAD: usize = 64 * 1024;
/// The most header fields taken.
const MAX_HEADERS: usize = 200;
/// The most empty lines passed over before a request.
const MAX_EMPTY_LINES: usize = 16;
/// The largest request body taken: a SPARQL query is small.
pub const MAX_BODY: usize = 1 << 20;
/// Connections served at once; one more is answered 503 and closed.
const MAX_CONNECTIONS: usize = 512;
/// Connections turned away that are heard at once until their clients have gone
/// ([`let_go`]); one more is closed as soon as it is answered.
const MAX_LEAVING: usize = 64;
/// The stack of the thread that hears one of them.
const LEAVING_STACK: usize = 256 << 10;
/// The stack of a connection's thread, which parses and evaluates its
/// queries: they are held to it ([`crate::BeakGraph::set_query_stack`]).
/// What of it is not used is address space alone.
pub(super) const STACK: usize = 16 << 20;
/// How long a client is waited for.
const PATIENCE: Patience = Patience {
    idle: Duration::from_secs(30),
    request: Duration::from_secs(60),
    answer: Duration::from_secs(120),
    pace: 1024,
    linger: Duration::from_secs(1),
};
/// The most given to a client at once: its time is counted anew after each.
const PIECE: usize = 64 * 1024;

/// An HTTP request, its body read.
#[derive(Debug)]
pub struct Request {
    /// `GET`, `POST`, ...
    pub method: String,
    /// The request target's path, as sent: not decoded.
    pub path: String,
    /// The request target's query, as sent, without its `?`.
    pub query: Option<String>,
    /// HTTP/1.1 (or later): true; HTTP/1.0: false.
    pub http11: bool,
    /// The header fields in the order sent; names as sent.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl Request {
    /// The first value of the header field `name`, compared without case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Every value of the header field `name`.
    pub fn header_values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers.iter().filter(move |(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The content type, lower-cased, without parameters.
    pub fn content_type(&self) -> Option<String> {
        self.header("Content-Type").map(|ct| ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
    }

    /// Whether the body is a form.
    pub fn is_form(&self) -> bool {
        self.header("Content-Type").is_some_and(|ct| ct.to_ascii_lowercase().starts_with("application/x-www-form-urlencoded"))
    }

    /// The request's parameters, as a servlet container gives them: those of
    /// the URL's query, then those of a form's body.
    pub fn params(&self) -> Vec<(String, String)> {
        let mut params = self.query.as_deref().map(parse_form).unwrap_or_default();
        if self.method == "POST" && self.is_form() {
            params.extend(parse_form(&String::from_utf8_lossy(&self.body)));
        }
        params
    }

    /// The first value of the parameter `name`.
    pub fn param(&self, name: &str) -> Option<String> {
        self.params().into_iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    /// Every value of the parameter `name`.
    pub fn param_values(&self, name: &str) -> Vec<String> {
        self.params().into_iter().filter(|(n, _)| n == name).map(|(_, v)| v).collect()
    }

    /// Whether this is a HEAD request: a response without its body.
    pub fn is_head(&self) -> bool {
        self.method == "HEAD"
    }
}

/// `a=1&b=two+words`: names and values decoded, `+` a space.
pub fn parse_form(text: &str) -> Vec<(String, String)> {
    text.split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode_lossy(&name.replace('+', " ")), percent_decode_lossy(&value.replace('+', " ")))
        })
        .collect()
}

/// Percent-decoding as UTF-8, a malformed escape kept as written and bytes
/// that are not UTF-8 replaced.
pub fn percent_decode_lossy(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Strict percent-decoding of a path: `None` for a malformed escape. Bytes
/// that are not UTF-8 are as the module `names` has them.
pub fn percent_decode_strict(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let h = hex(*bytes.get(i + 1)?)?;
            let l = hex(*bytes.get(i + 2)?)?;
            out.push(h * 16 + l);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(super::names::text(&out))
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The reason phrase of a status code.
pub fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        431 => "Request Header Fields Too Large",
        // Jetty 12's phrase.
        500 => "Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

/// A response's body.
pub enum Body {
    /// None.
    Empty,
    /// These bytes.
    Bytes(Vec<u8>),
    /// `len` bytes of a file from `start`.
    File {
        /// The file.
        file: File,
        /// Where its bytes begin.
        start: u64,
        /// How many.
        len: u64,
    },
}

/// A response to send whole.
pub struct Response {
    /// The status code.
    pub status: u16,
    /// Header fields; `Date`, `Content-Length` and `Connection` are the server's.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Body,
}

impl Response {
    /// A response of `status`, no header, no body.
    pub fn new(status: u16) -> Self {
        Response { status, headers: Vec::new(), body: Body::Empty }
    }

    /// The response with a header field added.
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }

    /// The response with these bytes as its body, of `content_type`.
    pub fn bytes(mut self, content_type: &str, body: Vec<u8>) -> Self {
        self.headers.push(("Content-Type".into(), content_type.into()));
        self.body = Body::Bytes(body);
        self
    }

    /// A plain-text error, as a servlet container's `sendError` answers.
    pub fn error(status: u16, message: &str) -> Self {
        Response::new(status).bytes("text/plain;charset=utf-8", format!("Error {status}: {message}\n").into_bytes())
    }
}

/// A media type with the charset the reference's container adds to it when
/// none is given (Jetty's `encoding.properties`): UTF-8 for HTML and XML,
/// ISO-8859-1 for plain text.
fn with_inferred_charset(content_type: String) -> String {
    if content_type.to_ascii_lowercase().contains("charset=") {
        return content_type;
    }
    let charset = match content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "text/html" | "text/xml" | "application/xhtml+xml" => "utf-8",
        "text/plain" => "iso-8859-1",
        _ => return content_type,
    };
    format!("{content_type};charset={charset}")
}

/// A response's status and header fields.
pub type Head = (u16, Vec<(String, String)>);

/// One request's exchange: the response is sent through it, whole or streamed.
pub struct Exchange<'a> {
    out: &'a mut dyn Write,
    head: bool,
    http11: bool,
    keep_alive: bool,
    sent: bool,
    close: bool,
    /// A capturing exchange keeps the status and header fields here, and writes the body to `out`.
    captured: Option<Option<Head>>,
}

impl<'a> Exchange<'a> {
    fn new(out: &'a mut dyn Write, head: bool, http11: bool, keep_alive: bool, close: bool) -> Self {
        Exchange { out, head, http11, keep_alive, sent: false, close, captured: None }
    }

    /// An exchange that keeps the response rather than sending it: the body is
    /// written to `out`, whole and unchunked, and [`Exchange::captured`] gives
    /// the status and header fields - for a response that is to be rewritten.
    pub fn capturing(out: &'a mut dyn Write) -> Self {
        Exchange { out, head: false, http11: false, keep_alive: false, sent: false, close: false, captured: Some(None) }
    }

    /// The status and header fields of a capturing exchange's response, if one was made.
    pub fn captured(self) -> Option<Head> {
        self.captured.flatten()
    }

    /// Whether a response has been sent, or begun.
    pub fn committed(&self) -> bool {
        self.sent
    }

    /// Sends a whole response.
    pub fn send(&mut self, response: Response) -> io::Result<()> {
        assert!(!self.sent, "one response a request");
        self.sent = true;
        let len = match &response.body {
            Body::Empty => 0,
            Body::Bytes(b) => b.len() as u64,
            Body::File { len, .. } => *len,
        };
        self.write_head(response.status, &response.headers, Some(len))?;
        if !self.head && response.status != 304 && response.status >= 200 {
            match response.body {
                Body::Empty => {}
                Body::Bytes(b) => self.out.write_all(&b)?,
                Body::File { mut file, start, len } => {
                    file.seek(SeekFrom::Start(start))?;
                    let copied = io::copy(&mut (&mut file).take(len), &mut *self.out)?;
                    if copied < len {
                        // The file shrank while it was served: the client must not take this for the whole.
                        self.close = true;
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "file shrank while it was served"));
                    }
                }
            }
        }
        self.out.flush()
    }

    /// Begins a response whose length is not known: its body follows in
    /// chunks (HTTP/1.1) or up to the connection's end (HTTP/1.0). If the
    /// writer is dropped without [`Stream::finish`], the connection is closed
    /// mid-body - what a client must see of a response that failed after it began.
    pub fn stream(&mut self, status: u16, headers: &[(String, String)]) -> io::Result<Stream<'_, 'a>> {
        assert!(!self.sent, "one response a request");
        self.sent = true;
        if !self.http11 {
            self.keep_alive = false;
        }
        self.write_head(status, headers, None)?;
        let chunked = self.http11 && !self.head;
        Ok(Stream { ex: self, buf: Vec::with_capacity(32 * 1024), chunked, done: false })
    }

    fn write_head(&mut self, status: u16, headers: &[(String, String)], len: Option<u64>) -> io::Result<()> {
        if let Some(captured) = &mut self.captured {
            *captured = Some((status, headers.to_vec()));
            return Ok(());
        }
        let mut head = format!("HTTP/1.1 {status} {}\r\nDate: {}\r\n", reason(status), http_date(SystemTime::now()));
        for (name, value) in headers {
            // A value with a line break would be a header of the client's making.
            let mut value: String = value.chars().map(|c| if c == '\r' || c == '\n' { ' ' } else { c }).collect();
            if name.eq_ignore_ascii_case("Content-Type") {
                value = with_inferred_charset(value);
            }
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        match len {
            Some(len) if status != 304 && status >= 200 && status != 204 => head.push_str(&format!("Content-Length: {len}\r\n")),
            Some(_) => {}
            None if self.http11 => head.push_str("Transfer-Encoding: chunked\r\n"),
            None => {}
        }
        if !self.keep_alive || self.close {
            head.push_str("Connection: close\r\n");
        }
        head.push_str("\r\n");
        self.out.write_all(head.as_bytes())
    }
}

/// The body of a streamed response.
pub struct Stream<'e, 'a> {
    ex: &'e mut Exchange<'a>,
    buf: Vec<u8>,
    chunked: bool,
    done: bool,
}

impl Stream<'_, '_> {
    fn emit(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        if !self.ex.head {
            if self.chunked {
                write!(self.ex.out, "{:x}\r\n", self.buf.len())?;
                self.ex.out.write_all(&self.buf)?;
                self.ex.out.write_all(b"\r\n")?;
            } else {
                self.ex.out.write_all(&self.buf)?;
            }
        }
        self.buf.clear();
        Ok(())
    }

    /// Ends the body: the response is complete.
    pub fn finish(mut self) -> io::Result<()> {
        self.emit()?;
        if self.chunked {
            self.ex.out.write_all(b"0\r\n\r\n")?;
        }
        self.done = true;
        self.ex.out.flush()
    }
}

impl Write for Stream<'_, '_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= 32 * 1024 {
            self.emit()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.emit()?;
        self.ex.out.flush()
    }
}

impl Drop for Stream<'_, '_> {
    fn drop(&mut self) {
        if !self.done {
            self.ex.close = true;
            self.ex.keep_alive = false;
        }
    }
}

/// What serves requests.
pub trait Handler: Send + Sync + 'static {
    /// Answers `request` through `exchange`. A handler that returns without
    /// answering has the request answered 500, and so has one that panics; one
    /// that fails after its response began has the connection closed.
    fn handle(&self, request: &Request, exchange: &mut Exchange<'_>) -> io::Result<()>;
}

/// A running server.
pub struct Server {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    accept: Vec<std::thread::JoinHandle<()>>,
    listening: Vec<SocketAddr>,
}

/// The sockets to listen on for `addr`: the address itself, or for every
/// interface both IPv6's and IPv4's - a client that tries `::1` first gets
/// an answer at once, not after its fallback to `127.0.0.1`.
fn bind(addr: SocketAddr) -> io::Result<Vec<TcpListener>> {
    if !addr.ip().is_unspecified() {
        return Ok(vec![TcpListener::bind(addr)?]);
    }
    let v6 = TcpListener::bind(SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, addr.port())));
    match v6 {
        Ok(v6) => {
            let port = v6.local_addr()?.port();
            match TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], port))) {
                Ok(v4) => Ok(vec![v4, v6]),
                // The IPv6 socket takes IPv4 too (a dual-stack system).
                Err(e) if e.kind() == io::ErrorKind::AddrInUse => Ok(vec![v6]),
                Err(e) => Err(e),
            }
        }
        Err(_) => Ok(vec![TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], addr.port())))?]),
    }
}

/// How long is waited after a connection could not be accepted.
const ACCEPT_AGAIN: Duration = Duration::from_millis(100);

impl Server {
    /// Listens on `addr` (port 0: one the system picks) and serves with
    /// `handler`, each connection on a thread of its own.
    pub fn start(addr: SocketAddr, handler: Arc<dyn Handler>) -> io::Result<Server> {
        Server::serving(addr, handler, MAX_CONNECTIONS, PATIENCE)
    }

    /// [`Server::start`], with no more than `most` connections served at once.
    fn serving(addr: SocketAddr, handler: Arc<dyn Handler>, most: usize, patience: Patience) -> io::Result<Server> {
        let listeners = bind(addr)?;
        let local = listeners[0].local_addr()?;
        let addr = SocketAddr::new(addr.ip(), local.port());
        let listening = listeners.iter().filter_map(|l| l.local_addr().ok()).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let (active, leaving) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let mut accept = Vec::new();
        for listener in listeners {
            let (stopping, active, leaving, handler) = (stop.clone(), active.clone(), leaving.clone(), handler.clone());
            accept.push(std::thread::Builder::new().name("http-accept".into()).spawn(move || {
                for stream in listener.incoming() {
                    if stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    let stream = match stream {
                        Ok(stream) => stream,
                        // The client went before it was accepted: the next one may be there already.
                        Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset) => continue,
                        // No file descriptor is left, or no memory: the connections open have to end first.
                        Err(_) => {
                            std::thread::sleep(ACCEPT_AGAIN);
                            continue;
                        }
                    };
                    if active.load(Ordering::SeqCst) >= most {
                        turn_away(stream, &leaving, patience.linger);
                        continue;
                    }
                    let handler = handler.clone();
                    let counted = Counted::new(&active);
                    // No thread for it: the connection is dropped, and its place with it.
                    let _ = std::thread::Builder::new().name("http-conn".into()).stack_size(STACK).spawn(move || {
                        let _counted = counted;
                        let _ = serve_connection(stream, &*handler, patience);
                    });
                }
            })?);
        }
        Ok(Server { addr, stop, accept, listening })
    }

    /// The address listened on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stops accepting connections; those open finish what they are doing.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake each accepting thread with a connection of our own.
        for addr in &self.listening {
            let wake = match addr.ip() {
                ip if !ip.is_unspecified() => *addr,
                std::net::IpAddr::V4(_) => SocketAddr::from(([127, 0, 0, 1], addr.port())),
                std::net::IpAddr::V6(_) => SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, addr.port())),
            };
            let _ = TcpStream::connect_timeout(&wake, Duration::from_secs(1));
        }
        for t in self.accept.drain(..) {
            let _ = t.join();
        }
    }

    /// Blocks until the server stops.
    pub fn wait(mut self) {
        for t in self.accept.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if !self.accept.is_empty() {
            self.stop();
        }
    }
}

/// A connection's place among those there may be at once, given back when it is
/// dropped: however the connection's thread ends.
struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn new(active: &Arc<AtomicUsize>) -> Self {
        active.fetch_add(1, Ordering::SeqCst);
        Counted(active.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How long a client is waited for, as a connection reads and writes.
#[derive(Clone, Copy)]
struct Patience {
    /// How long a connection may stay idle: before a request, or within one.
    idle: Duration,
    /// How long a request may take to arrive, from its first byte to its last:
    /// a [`MAX_BODY`] at some 18 KB a second.
    request: Duration,
    /// How long a client may keep its answer waiting, in all...
    answer: Duration,
    /// ...but for a second it gains with every so many bytes it takes: one that
    /// takes as many a second, whatever its answer's length, is served to the end.
    pace: u32,
    /// How long one that may still be sending is heard after it was refused.
    linger: Duration,
}

/// A connection read until a time that is set for a whole request, not for
/// each read: a byte now and then does not hold the connection.
struct Timed<'s> {
    stream: &'s TcpStream,
    idle: Duration,
    until: Instant,
}

impl Read for Timed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left.min(self.idle)))?;
        self.stream.read(buf)
    }
}

/// A connection written to as long as its client takes what it is sent: the
/// time each write waits is taken from what is left to it, and what it takes
/// gives some back, to no more than it had. A few bytes now and then do not
/// hold the connection, and what an answer holds with it.
struct Paced<'s> {
    stream: &'s TcpStream,
    patience: Patience,
    left: Duration,
}

impl Write for Paced<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_write_timeout(Some(self.left))?;
        let asked = Instant::now();
        let taken = self.stream.write(&data[..data.len().min(PIECE)]);
        self.left = self.left.saturating_sub(asked.elapsed());
        match taken {
            Ok(n) => {
                let gained = Duration::from_secs_f64(n as f64 / f64::from(self.patience.pace));
                self.left = (self.left + gained).min(self.patience.answer);
                Ok(n)
            }
            // What a socket's write past its time is called depends on the system.
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {
                self.left = Duration::ZERO;
                Err(io::ErrorKind::TimedOut.into())
            }
            Err(e) => Err(e),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Why a request could not be read.
enum Refused {
    /// The client closed the connection, or asked nothing in time.
    Gone,
    /// What to answer before closing the connection.
    Status(u16, &'static str),
}

impl From<io::Error> for Refused {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            // What a socket's read past its time is called depends on the system.
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Refused::Status(408, "The request took too long to arrive"),
            _ => Refused::Gone,
        }
    }
}

fn serve_connection(stream: TcpStream, handler: &dyn Handler, patience: Patience) -> io::Result<()> {
    stream.set_nodelay(true)?;
    // One file for both: the system lets a process have only so many.
    let stream = &stream;
    let mut reader = BufReader::new(Timed { stream, idle: patience.idle, until: Instant::now() });
    let mut out = BufWriter::with_capacity(PIECE, Paced { stream, patience, left: patience.answer });
    loop {
        // A request's time is counted from its first byte.
        reader.get_mut().until = Instant::now() + patience.idle;
        if !reader.fill_buf().is_ok_and(|sent| !sent.is_empty()) {
            return Ok(());
        }
        reader.get_mut().until = Instant::now() + patience.request;
        out.get_mut().left = patience.answer;
        let request = match read_request(&mut reader, &mut out) {
            Ok(r) => r,
            Err(Refused::Gone) => return Ok(()),
            Err(Refused::Status(status, message)) => {
                let mut ex = Exchange::new(&mut out, false, true, false, true);
                if ex.send(Response::error(status, message)).is_ok() && out.flush().is_ok() {
                    let_go(stream, patience.linger);
                }
                return Ok(());
            }
        };
        let connection = request.header("Connection").map(str::to_ascii_lowercase).unwrap_or_default();
        let keep_alive = if request.http11 { !connection.contains("close") } else { connection.contains("keep-alive") };
        let mut ex = Exchange::new(&mut out, request.is_head(), request.http11, keep_alive, false);
        // A handler that panics has failed: 500, if it had not answered yet, and the connection closed.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler.handle(&request, &mut ex))).unwrap_or_else(|_| {
            eprintln!("{} {} was not answered: the panic above", request.method, request.path);
            Err(io::Error::other("the handler panicked"))
        });
        if !ex.sent {
            let failed = result.is_err();
            let _ = ex.send(Response::error(500, if failed { "Server error" } else { "No response" }));
        }
        if result.is_err() || ex.close || !ex.keep_alive {
            let _ = out.flush();
            let _ = out.get_ref().stream.shutdown(std::net::Shutdown::Both);
            return Ok(());
        }
    }
}

/// Answers a connection there is no place for. What its client sends is heard on
/// a thread of its own, since the next connection waits to be accepted.
fn turn_away(mut stream: TcpStream, leaving: &Arc<AtomicUsize>, linger: Duration) {
    const FULL: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    // As short as this, it is taken at once: nothing was sent before it.
    if stream.write_all(FULL).is_err() || leaving.load(Ordering::SeqCst) >= MAX_LEAVING {
        return;
    }
    let counted = Counted::new(leaving);
    // No thread for it: the connection is closed.
    let _ = std::thread::Builder::new().name("http-leave".into()).stack_size(LEAVING_STACK).spawn(move || {
        let _counted = counted;
        let_go(&stream, linger);
    });
}

/// Ends the answer to a client that may still be sending, and hears it for
/// `linger` more (RFC 9112 §9.6). What arrives at a connection that is closed,
/// or was not read when it was, resets it, and a client on Windows then loses
/// the answer, if it has not read it yet.
fn let_go(stream: &TcpStream, linger: Duration) {
    if stream.shutdown(std::net::Shutdown::Write).is_err() {
        return;
    }
    let mut rest = Timed { stream, idle: linger, until: Instant::now() + linger };
    let mut unread = [0; 4096];
    while rest.read(&mut unread).is_ok_and(|n| n > 0) {}
}

/// White space in a header line (RFC 9110 §5.6.3): no other is, to any reader.
const BLANK: [char; 2] = [' ', '\t'];

/// Whether `s` is a token (RFC 9110 §5.6.2), as a method and a header field's name are.
fn is_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// The port written `digits`, if it is one.
pub(super) fn port(digits: &str) -> Option<u16> {
    // Digits alone: `parse` would take a sign.
    digits.bytes().all(|b| b.is_ascii_digit()).then(|| digits.parse().ok())?.filter(|&p| p != 0)
}

/// The host of `authority`, which a `Host` field gives, and its port if it
/// names one (RFC 9110 §7.2, RFC 3986 §3.2): `None` for what is no host and
/// port. No host is no host here, and neither is one with a comma in it, which
/// is what a proxy makes of two `Host` fields: the reference refuses both.
pub(super) fn host_and_port(authority: &str) -> Option<(&str, Option<u16>)> {
    let (host, digits) = match authority.rfind(':') {
        Some(i) if !authority[i..].contains(']') => (&authority[..i], &authority[i + 1..]),
        _ => (authority, ""),
    };
    let is_name = |name: &str| {
        let mut bytes = name.bytes();
        while let Some(b) = bytes.next() {
            let taken = match b {
                b'%' => [bytes.next(), bytes.next()].iter().all(|b| b.is_some_and(|b| b.is_ascii_hexdigit())),
                b => b.is_ascii_alphanumeric() || b"-._~!$&'()*+;=".contains(&b),
            };
            if !taken {
                return false;
            }
        }
        !name.is_empty()
    };
    let is_host = match host.strip_prefix('[') {
        Some(ip) => ip.strip_suffix(']').is_some_and(|ip| ip.parse::<std::net::Ipv6Addr>().is_ok()),
        None => is_name(host),
    };
    if !is_host {
        return None;
    }
    // The port may be left out behind its colon.
    if digits.is_empty() { Some((host, None)) } else { Some((host, Some(port(digits)?))) }
}

/// Which line ends are taken.
#[derive(Clone, Copy, PartialEq)]
enum End {
    /// CR LF, or LF alone (RFC 9112 §2.2).
    Any,
    /// CR LF alone: what a chunked body's lines end with.
    CrLf,
}

/// A line without its line end; `None` at the end of the stream before any byte.
fn read_line(reader: &mut impl BufRead, limit: usize, end: End) -> Result<Option<String>, Refused> {
    let mut line = Vec::new();
    let n = reader.by_ref().take(limit as u64 + 1).read_until(b'\n', &mut line)?;
    if n == 0 {
        return Ok(None);
    }
    if !line.ends_with(b"\n") {
        return Err(if line.len() > limit { Refused::Status(431, "Request header too large") } else { Refused::Gone });
    }
    line.pop();
    if line.ends_with(b"\r") {
        line.pop();
    } else if end == End::CrLf {
        return Err(Refused::Status(400, "Malformed chunk"));
    }
    // A reader before this one may have taken either for a line's end.
    if line.contains(&b'\r') || line.contains(&0) {
        return Err(Refused::Status(400, "A control character in the request's header"));
    }
    String::from_utf8(line).map(Some).map_err(|_| Refused::Status(400, "Request header is not UTF-8"))
}

/// How a request's body is delimited.
enum Framing {
    /// By its length, 0 for no body.
    Length(u64),
    /// In chunks.
    Chunked,
}

/// How the body of `request` is delimited, if that can be read in one way
/// only (RFC 9112 §6.3): behind a proxy that reads it in the other, a request
/// could be hidden in a body.
fn framing(request: &Request) -> Result<Framing, Refused> {
    let values = |name| request.header_values(name).flat_map(|v| v.split(',')).map(|v| v.trim_matches(BLANK)).collect::<Vec<_>>();
    let (codings, lengths) = (values("Transfer-Encoding"), values("Content-Length"));
    if let Some((last, others)) = codings.split_last() {
        if !lengths.is_empty() {
            return Err(Refused::Status(400, "Both Transfer-Encoding and Content-Length"));
        }
        if !request.http11 {
            return Err(Refused::Status(400, "Transfer-Encoding in an HTTP/1.0 request"));
        }
        let chunked = |coding: &str| coding.eq_ignore_ascii_case("chunked");
        if !chunked(last) || others.iter().any(|c| chunked(c)) {
            return Err(Refused::Status(400, "Transfer-Encoding without chunked at its end, and only there"));
        }
        if !others.is_empty() {
            return Err(Refused::Status(501, "Transfer encoding not supported"));
        }
        return Ok(Framing::Chunked);
    }
    let Some(length) = lengths.first() else { return Ok(Framing::Length(0)) };
    // Digits alone: `parse` would take a sign.
    if length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Refused::Status(400, "Malformed Content-Length"));
    }
    if lengths.iter().any(|l| l != length) {
        return Err(Refused::Status(400, "More than one Content-Length"));
    }
    Ok(Framing::Length(length.parse().unwrap_or(u64::MAX)))
}

fn read_request(reader: &mut impl BufRead, out: &mut impl Write) -> Result<Request, Refused> {
    // Empty lines before a request are allowed (RFC 9112 §2.2).
    let mut empty = 0;
    let line = loop {
        match read_line(reader, MAX_LINE, End::Any) {
            Ok(Some(l)) if l.is_empty() && empty < MAX_EMPTY_LINES => empty += 1,
            Ok(Some(l)) if l.is_empty() => return Err(Refused::Status(400, "Empty lines and no request")),
            Ok(Some(l)) => break l,
            Ok(None) => return Err(Refused::Gone),
            Err(Refused::Status(431, _)) => return Err(Refused::Status(414, "URI too long")),
            Err(e) => return Err(e),
        }
    };
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(Refused::Status(400, "Malformed request line"));
    };
    let http11 = match version {
        "HTTP/1.1" => true,
        "HTTP/1.0" => false,
        v if v.starts_with("HTTP/") => return Err(Refused::Status(505, "HTTP version not supported")),
        _ => return Err(Refused::Status(400, "Malformed request line")),
    };
    if !is_token(method) {
        return Err(Refused::Status(400, "Malformed method"));
    }
    let mut headers = Vec::new();
    let mut head_bytes = line.len();
    loop {
        let Some(line) = read_line(reader, MAX_LINE, End::Any)? else { return Err(Refused::Gone) };
        if line.is_empty() {
            break;
        }
        head_bytes += line.len();
        if head_bytes > MAX_HEAD || headers.len() >= MAX_HEADERS {
            return Err(Refused::Status(431, "Request header too large"));
        }
        if line.starts_with(BLANK) {
            return Err(Refused::Status(400, "Folded header line"));
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(Refused::Status(400, "Malformed header line"));
        };
        if !is_token(name) {
            return Err(Refused::Status(400, "Malformed header name"));
        }
        headers.push((name.to_owned(), value.trim_matches(BLANK).to_owned()));
    }
    // One `Host`, and a host in it (RFC 9112 §3.2), whatever the target says.
    let mut hosts = headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("host"));
    match (hosts.next(), hosts.next()) {
        (None, _) if http11 => return Err(Refused::Status(400, "No Host")),
        (Some(_), Some(_)) => return Err(Refused::Status(400, "More than one Host")),
        (Some((_, host)), None) if host_and_port(host).is_none() => return Err(Refused::Status(400, "Malformed Host")),
        _ => {}
    }
    // The target: origin form, or absolute form whose path is what is asked for.
    let mut target = target.to_owned();
    for scheme in ["http://", "https://"] {
        if target.len() > scheme.len() && target.get(..scheme.len()).is_some_and(|s| s.eq_ignore_ascii_case(scheme)) {
            let rest = &target[scheme.len()..];
            let path = rest.find(['/', '?']).map_or("/".to_owned(), |i| {
                let p = &rest[i..];
                if p.starts_with('?') { format!("/{p}") } else { p.to_owned() }
            });
            let host = rest[..rest.find(['/', '?']).unwrap_or(rest.len())].to_owned();
            if host_and_port(&host).is_none() {
                return Err(Refused::Status(400, "Malformed host in the request's target"));
            }
            headers.retain(|(n, _)| !n.eq_ignore_ascii_case("host"));
            headers.push(("Host".into(), host));
            target = path;
        }
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_owned(), Some(q.to_owned())),
        None => (target.clone(), None),
    };
    let mut request = Request { method: method.to_owned(), path, query, http11, headers, body: Vec::new() };

    const TOO_LARGE: Refused = Refused::Status(413, "SPARQL query body exceeds 1048576 bytes");
    let framing = framing(&request)?;
    if matches!(framing, Framing::Length(length) if length > MAX_BODY as u64) {
        return Err(TOO_LARGE);
    }
    if request.header("Expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) && !matches!(framing, Framing::Length(0)) {
        out.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        out.flush()?;
    }
    match framing {
        Framing::Length(length) => {
            request.body = vec![0; length as usize];
            reader.read_exact(&mut request.body)?;
        }
        Framing::Chunked => loop {
            let Some(line) = read_line(reader, 1024, End::CrLf)? else { return Err(Refused::Gone) };
            let size = line.split(';').next().unwrap_or("").trim_end_matches(BLANK);
            if size.is_empty() || !size.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Refused::Status(400, "Malformed chunk"));
            }
            let size = usize::from_str_radix(size, 16).unwrap_or(usize::MAX);
            if size == 0 {
                read_trailers(reader)?;
                break;
            }
            let start = request.body.len();
            if size > MAX_BODY - start {
                return Err(TOO_LARGE);
            }
            request.body.resize(start + size, 0);
            reader.read_exact(&mut request.body[start..])?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf)?;
            if &crlf != b"\r\n" {
                return Err(Refused::Status(400, "Malformed chunk"));
            }
        },
    }
    Ok(request)
}

/// Passes over the trailers of a chunked body, up to the empty line that ends them.
fn read_trailers(reader: &mut impl BufRead) -> Result<(), Refused> {
    let (mut lines, mut bytes) = (0, 0);
    while let Some(line) = read_line(reader, MAX_LINE, End::CrLf)? {
        if line.is_empty() {
            return Ok(());
        }
        (lines, bytes) = (lines + 1, bytes + line.len());
        if lines > MAX_HEADERS || bytes > MAX_HEAD {
            return Err(Refused::Status(431, "Request trailers too large"));
        }
    }
    Err(Refused::Gone)
}

/// A request read from `bytes` as the server reads one from a connection:
/// the request, or the status and reason it would be refused with (0 for a
/// connection that ends first). For tests and the fuzzer.
pub fn parse_request(bytes: &[u8]) -> std::result::Result<Request, (u16, String)> {
    let mut reader = std::io::BufReader::new(bytes);
    read_request(&mut reader, &mut std::io::sink()).map_err(|e| match e {
        Refused::Status(status, reason) => (status, reason.to_owned()),
        Refused::Gone => (0, "the connection ended".to_owned()),
    })
}

const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// The civil date of a day counted from 1970-01-01 (Howard Hinnant's algorithm).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The day counted from 1970-01-01 of a civil date.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Milliseconds since 1970 of a time, negative before.
pub fn millis(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(e) => -(e.duration().as_millis() as i64),
    }
}

/// An HTTP date (IMF-fixdate) of a time.
pub fn http_date(t: SystemTime) -> String {
    http_date_millis(millis(t))
}

/// An HTTP date of milliseconds since 1970.
pub fn http_date_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        DAYS[days.rem_euclid(7) as usize],
        d,
        MONTHS[m as usize - 1],
        y,
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Milliseconds since 1970 of an HTTP date in any of its three forms; `None`
/// for anything else.
pub fn parse_http_date(s: &str) -> Option<i64> {
    let s = s.trim();
    let month = |m: &str| MONTHS.iter().position(|x| x.eq_ignore_ascii_case(m)).map(|i| i as u32 + 1);
    let time = |t: &str| -> Option<i64> {
        let mut p = t.split(':');
        let (h, mi, se) = (p.next()?.parse::<i64>().ok()?, p.next()?.parse::<i64>().ok()?, p.next()?.parse::<i64>().ok()?);
        (p.next().is_none() && h < 24 && mi < 60 && se < 61).then_some(h * 3600 + mi * 60 + se)
    };
    let fields: Vec<&str> = s.split_whitespace().collect();
    let (y, m, d, t) = if fields.len() == 6 && fields[0].ends_with(',') && fields[5] == "GMT" {
        // Sun, 06 Nov 1994 08:49:37 GMT
        (fields[3].parse::<i64>().ok()?, month(fields[2])?, fields[1].parse::<u32>().ok()?, time(fields[4])?)
    } else if fields.len() == 4 && fields[0].ends_with(',') && fields[3] == "GMT" {
        // Sunday, 06-Nov-94 08:49:37 GMT
        let mut p = fields[1].split('-');
        let (d, m, y) = (p.next()?.parse::<u32>().ok()?, month(p.next()?)?, p.next()?.parse::<i64>().ok()?);
        let y = if y < 100 { if y < 70 { 2000 + y } else { 1900 + y } } else { y };
        (y, m, d, time(fields[2])?)
    } else if fields.len() == 5 {
        // Sun Nov  6 08:49:37 1994
        (fields[4].parse::<i64>().ok()?, month(fields[1])?, fields[2].parse::<u32>().ok()?, time(fields[3])?)
    } else {
        return None;
    };
    if !(1..=31).contains(&d) {
        return None;
    }
    Some((days_from_civil(y, m, d) * 86_400 + t) * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_go_both_ways() {
        assert_eq!(http_date_millis(784_111_777_000), "Sun, 06 Nov 1994 08:49:37 GMT");
        for s in ["Sun, 06 Nov 1994 08:49:37 GMT", "Sunday, 06-Nov-94 08:49:37 GMT", "Sun Nov  6 08:49:37 1994"] {
            assert_eq!(parse_http_date(s), Some(784_111_777_000), "{s}");
        }
        assert_eq!(parse_http_date("yesterday"), None);
        assert_eq!(http_date_millis(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(days_from_civil(2000, 2, 29), 11016);
        assert_eq!(civil_from_days(11016), (2000, 2, 29));
    }

    #[test]
    fn forms_are_decoded() {
        assert_eq!(
            parse_form("query=SELECT+*+%7B%7D&x=%E2%82%AC&y"),
            vec![("query".to_owned(), "SELECT * {}".to_owned()), ("x".to_owned(), "€".to_owned()), ("y".to_owned(), String::new())]
        );
        assert_eq!(percent_decode_lossy("100%"), "100%");
        assert_eq!(percent_decode_strict("a%2"), None);
        assert_eq!(percent_decode_strict("my%20slides").as_deref(), Some("my slides"));
    }
    /// What `head` and `body` are answered, 0 for a request that is read.
    fn status(head: &str, body: &str) -> u16 {
        let version = if head.contains("HTTP/1.0") { "" } else { "POST /rdf/query HTTP/1.1\r\nHost: h\r\n" };
        parse_request(format!("{version}{head}\r\n{body}").as_bytes()).map_or_else(|(status, _)| status, |_| 0)
    }

    #[test]
    fn a_length_read_two_ways_is_refused() {
        let chunks = "3\r\nabc\r\n0\r\n\r\n";
        for (head, body) in [
            ("Content-Length: 3\r\n", "abc"),
            ("Content-Length: 3\r\nContent-Length: 3\r\n", "abc"),
            ("Content-Length: 3, 3\r\n", "abc"),
            ("Transfer-Encoding: chunked\r\n", chunks),
            ("transfer-encoding:\tChunked \r\n", chunks),
            ("Transfer-Encoding: chunked\r\n", "3;a=b\r\nabc\r\n00\r\nT: 1\r\n\r\n"),
            ("Transfer-Encoding: chunked\r\n", "3  \r\nabc\r\n0\r\n\r\n"),
        ] {
            assert_eq!(status(head, body), 0, "{head:?} {body:?}");
        }
        for (head, body) in [
            ("Content-Length: 3\r\nContent-Length: 4\r\n", "abcd"),
            ("Content-Length: 3, 4\r\n", "abcd"),
            ("Content-Length: 3,\r\n", "abc"),
            ("Content-Length: +3\r\n", "abc"),
            ("Content-Length: -3\r\n", "abc"),
            ("Content-Length: 0x3\r\n", "abc"),
            ("Content-Length: \u{b}3\r\n", "abc"),
            ("Content-Length:\r\n", "abc"),
            ("Content-Length : 3\r\n", "abc"),
            ("Content-Length\u{b}: 3\r\n", "abc"),
            ("X: a\rContent-Length: 3\r\n", "abc"),
            ("X: a\0\r\n", ""),
            ("Content-Length: 3\r\nTransfer-Encoding: chunked\r\n", chunks),
            ("Transfer-Encoding: chunked\r\nContent-Length: 3\r\n", chunks),
            ("Transfer-Encoding: chunked, chunked\r\n", chunks),
            ("Transfer-Encoding: chunked\r\nTransfer-Encoding: identity\r\n", chunks),
            ("Transfer-Encoding: chunked, gzip\r\n", chunks),
            ("Transfer-Encoding: gzip\r\n", chunks),
            ("Transfer-Encoding:\r\n", chunks),
            ("POST / HTTP/1.0\r\nTransfer-Encoding: chunked\r\n", chunks),
            ("Transfer-Encoding: chunked\r\n", "+3\r\nabc\r\n0\r\n\r\n"),
            ("Transfer-Encoding: chunked\r\n", " 3\r\nabc\r\n0\r\n\r\n"),
            ("Transfer-Encoding: chunked\r\n", "3\nabc\r\n0\r\n\r\n"),
            ("Transfer-Encoding: chunked\r\n", "3;a\nabc\r\n0\r\n\r\n"),
            ("Transfer-Encoding: chunked\r\n", "3;a\rb\r\nabc\r\n0\r\n\r\n"),
            ("Transfer-Encoding: chunked\r\n", "3\r\nabcd\r\n0\r\n\r\n"),
            ("Transfer-Encoding: chunked\r\n", "3\r\nabc\r\n0\r\n\n"),
        ] {
            assert_eq!(status(head, body), 400, "{head:?} {body:?}");
        }
        assert_eq!(status("Transfer-Encoding: gzip, chunked\r\n", chunks), 501);
        assert_eq!(status("Content-Length: 99999999999999999999999\r\n", ""), 413);
        assert_eq!(status("Transfer-Encoding: chunked\r\n", "fffffffffffffffffffff\r\n"), 413);
    }

    #[test]
    fn a_host_is_one_and_a_host() {
        for (host, name, port) in [
            ("localhost", "localhost", None),
            ("H:8080", "H", Some(8080)),
            ("h:", "h", None),
            ("h:0080", "h", Some(80)),
            ("h:65535", "h", Some(65535)),
            ("127.0.0.1:80", "127.0.0.1", Some(80)),
            ("[::1]", "[::1]", None),
            ("[::ffff:1.2.3.4]:81", "[::ffff:1.2.3.4]", Some(81)),
            ("a_b.example.", "a_b.example.", None),
            ("%C3%A9!$&'()*+;=~", "%C3%A9!$&'()*+;=~", None),
        ] {
            assert_eq!(host_and_port(host), Some((name, port)), "{host}");
        }
        let bad = [
            "",
            ":80",
            "a b",
            "a b<>",
            "<h>",
            "h:x",
            "h:-1",
            "h:+1",
            "h:0",
            "h:65536",
            "h:80:90",
            "::1",
            "[::1",
            "[]",
            "[x]",
            "[1.2.3.4]",
            "[::1]x",
            "[::1%eth0]",
            "[::1]:x",
            "h/p",
            "h?q",
            "h#f",
            "u@h",
            "a,b",
            "é",
            "h%",
            "h%4",
            "h%zz",
            "h\\x",
            "{h}",
            "h\tx",
        ];
        for host in bad {
            assert_eq!(host_and_port(host), None, "{host}");
            let asked = |version: &str| parse_request(format!("GET / HTTP/{version}\r\nHost: {host}\r\n\r\n").as_bytes()).map(|_| ());
            assert_eq!((asked("1.1").unwrap_err().0, asked("1.0").unwrap_err().0), (400, 400), "{host}");
        }
        let host = |head: &str| parse_request(head.as_bytes()).map(|r| r.header("Host").map(str::to_owned)).map_err(|(status, _)| status);
        assert_eq!(host("GET / HTTP/1.1\r\n\r\n"), Err(400));
        assert_eq!(host("GET / HTTP/1.0\r\n\r\n"), Ok(None));
        assert_eq!(host("GET / HTTP/1.1\r\nHost: h\r\nhost: h\r\n\r\n"), Err(400));
        // The target's own is taken, and a `Host` must be there all the same.
        assert_eq!(host("GET http://g:81/x HTTP/1.1\r\nHost: h\r\n\r\n"), Ok(Some("g:81".to_owned())));
        assert_eq!(host("GET http://g:81/x HTTP/1.1\r\n\r\n"), Err(400));
        assert_eq!(host("GET http://g/x HTTP/1.1\r\nHost: a b\r\n\r\n"), Err(400));
        assert_eq!(host("GET http://u@g/x HTTP/1.1\r\nHost: h\r\n\r\n"), Err(400));
        assert_eq!(host("GET http:///x HTTP/1.1\r\nHost: h\r\n\r\n"), Err(400));
    }

    #[test]
    fn empty_lines_and_trailers_end() {
        let asked = |lines: usize| parse_request(format!("{}GET / HTTP/1.0\r\n\r\n", "\r\n".repeat(lines)).as_bytes());
        assert!(asked(MAX_EMPTY_LINES).is_ok());
        assert_eq!(asked(MAX_EMPTY_LINES + 1).unwrap_err().0, 400);
        let trailers = |n: usize| status("Transfer-Encoding: chunked\r\n", &format!("0\r\n{}\r\n", "T: 1\r\n".repeat(n)));
        assert_eq!((trailers(MAX_HEADERS), trailers(MAX_HEADERS + 1)), (0, 431));
        let long = format!("T: {}\r\n", "x".repeat(MAX_HEAD / 2));
        assert_eq!(status("Transfer-Encoding: chunked\r\n", &format!("0\r\n{long}{long}\r\n")), 431);
    }

    /// The body it was sent, whatever is asked.
    struct Echo;

    impl Handler for Echo {
        fn handle(&self, request: &Request, exchange: &mut Exchange<'_>) -> io::Result<()> {
            exchange.send(Response::new(200).bytes("text/plain", request.body.clone()))
        }
    }

    /// What a server of `patience` sends a client that sends each of `parts`
    /// `every` so often, and how long it holds the connection.
    fn talk(patience: Patience, parts: &[&str], every: Duration) -> (String, Duration) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (served, _) = listener.accept().unwrap();
        let server = std::thread::spawn(move || {
            let started = Instant::now();
            let _ = serve_connection(served, &Echo, patience);
            started.elapsed()
        });
        let mut sender = client.try_clone().unwrap();
        let parts: Vec<String> = parts.iter().map(|&p| p.to_owned()).collect();
        let sending = std::thread::spawn(move || {
            for part in parts {
                if sender.write_all(part.as_bytes()).is_err() {
                    break;
                }
                std::thread::sleep(every);
            }
        });
        // Read as it comes: on Windows a connection that is reset loses what was not.
        let mut answer = Vec::new();
        let _ = client.read_to_end(&mut answer);
        let held = server.join().unwrap();
        sending.join().unwrap();
        (String::from_utf8(answer).unwrap(), held)
    }

    /// So many bytes, whole or streamed as `/stream` asks.
    struct Long(usize);

    impl Handler for Long {
        fn handle(&self, request: &Request, exchange: &mut Exchange<'_>) -> io::Result<()> {
            if request.path == "/stream" {
                let mut out = exchange.stream(200, &[])?;
                for _ in 0..self.0 / 1024 {
                    out.write_all(&[7; 1024])?;
                }
                return out.finish();
            }
            exchange.send(Response::new(200).bytes("text/plain", vec![7; self.0]))
        }
    }

    /// How many bytes a client gets of `path` that reads 64 KB at most `every` so
    /// often, for as long as `most`, and how long a server of `patience` that has
    /// `long` bytes for it holds the connection.
    fn read_slowly(patience: Patience, long: usize, path: &str, every: Duration, most: Duration) -> (usize, Duration) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (served, _) = listener.accept().unwrap();
        let server = std::thread::spawn(move || {
            let started = Instant::now();
            let _ = serve_connection(served, &Long(long), patience);
            started.elapsed()
        });
        client.write_all(format!("GET {path} HTTP/1.1\r\nHost: h\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
        let (started, mut read, mut buf) = (Instant::now(), 0, vec![0; 64 * 1024]);
        while started.elapsed() < most {
            match client.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => read += n,
            }
            std::thread::sleep(every);
        }
        drop(client);
        (read, server.join().unwrap())
    }

    #[test]
    fn a_client_that_reads_a_little_now_and_then_does_not_hold_a_connection() {
        let ms = Duration::from_millis;
        // More than the system keeps for a connection, which it takes at once.
        const LONG: usize = 64 << 20;
        let quick = Patience { idle: ms(400), request: ms(1000), answer: ms(700), pace: 1 << 30, linger: ms(300) };
        for path in ["/", "/stream"] {
            // Some 640 KB a second, each read in good time, where a gigabyte is asked for.
            let (read, held) = read_slowly(quick, LONG, path, ms(100), ms(8000));
            assert!(read < LONG && held >= ms(600) && held < ms(5000), "{path}: {read} bytes, {held:?}");
            // The same where little is asked for: held until the client goes.
            let (_, held) = read_slowly(Patience { pace: 1024, ..quick }, LONG, path, ms(100), ms(3000));
            assert!(held > ms(2900), "{path}: {held:?}");
            // And one that reads as it can has all of it, however busy the machine is with other things.
            let (read, _) = read_slowly(Patience { answer: ms(10_000), ..quick }, LONG, path, ms(0), ms(60_000));
            assert!(read > LONG, "{path}: {read} bytes");
        }
    }

    #[test]
    fn one_connection_too_many_is_told_so() {
        let ms = Duration::from_millis;
        // Heard for longer than the test takes: nothing may wait for it.
        let patience = Patience { linger: ms(20_000), ..PATIENCE };
        let mut server = Server::serving("127.0.0.1:0".parse().unwrap(), Arc::new(Echo), 1, patience).unwrap();
        let connect = || {
            let client = TcpStream::connect(server.addr()).unwrap();
            client.set_read_timeout(Some(ms(10_000))).unwrap();
            client
        };
        let ask = |mut client: &TcpStream| client.write_all(b"POST / HTTP/1.1\r\nHost: h\r\nContent-Length: 2\r\n\r\nok");
        let served = |mut client: &TcpStream| {
            let mut answer = [0; 512];
            let n = client.read(&mut answer).unwrap_or(0);
            answer[..n].starts_with(b"HTTP/1.1 200 ")
        };
        let first = connect();
        ask(&first).unwrap();
        assert!(served(&first));
        // Its request comes when it has been answered, and it reads the answer after that: a connection that is
        // closed by then refuses the second part, and on Windows has lost the answer with the first.
        let mut second = connect();
        for part in ["GET / HTTP/1.1\r\n", "Host: h\r\n\r\n"] {
            std::thread::sleep(ms(100));
            second.write_all(part.as_bytes()).unwrap();
        }
        std::thread::sleep(ms(100));
        let mut answer = String::new();
        let whole = second.read_to_string(&mut answer);
        assert!(whole.is_ok() && answer.starts_with("HTTP/1.1 503 ") && answer.contains("Retry-After: 1"), "{whole:?}: {answer:?}");
        // More of them than are heard at once: each is told, and none waits for another.
        let started = Instant::now();
        let mut others: Vec<TcpStream> = (0..100).map(|_| connect()).collect();
        for other in &mut others {
            let mut answer = String::new();
            other.read_to_string(&mut answer).unwrap();
            assert!(answer.starts_with("HTTP/1.1 503 "), "{answer:?}");
        }
        assert!(started.elapsed() < ms(9_000), "{:?}", started.elapsed());
        // The one that is served still is, and its place is another's once it goes.
        ask(&first).unwrap();
        assert!(served(&first));
        drop((first, second, others));
        let started = Instant::now();
        while !{
            let next = connect();
            ask(&next).is_ok() && served(&next)
        } {
            assert!(started.elapsed() < ms(9_000), "no place is given back");
            std::thread::sleep(ms(20));
        }
        server.stop();
    }

    #[test]
    fn a_byte_now_and_then_does_not_hold_a_connection() {
        let ms = Duration::from_millis;
        let patience = Patience { idle: ms(400), request: ms(1000), linger: ms(300), ..PATIENCE };
        // In the head, in the body, in a chunk's: each byte in good time, the request not.
        let slow = vec!["x"; 30];
        for start in [
            "GET / HTTP/1.1\r\nHost: h\r\nX: ",
            "POST / HTTP/1.1\r\nHost: h\r\nContent-Length: 1000\r\n\r\n",
            "POST / HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n3e8\r\n",
        ] {
            let parts: Vec<&str> = std::iter::once(start).chain(slow.iter().copied()).collect();
            let (answer, held) = talk(patience, &parts, ms(100));
            assert!(answer.starts_with("HTTP/1.1 408 "), "{start:?}: {answer:?}");
            assert!(held >= ms(900) && held < ms(2500), "{start:?}: {held:?}");
        }
        // One that stops is not waited for to the end; one that asks nothing is not answered.
        let (answer, held) = talk(patience, &["GET / HTTP/1.1\r\n"], ms(0));
        assert!(answer.starts_with("HTTP/1.1 408 ") && held < ms(900), "{held:?}: {answer:?}");
        let (answer, held) = talk(patience, &[""], ms(0));
        assert!(answer.is_empty() && held < ms(900), "{held:?}: {answer:?}");
        // Each request has its time anew: five of 300 ms each.
        let asked = ["POST / HTTP/1.1\r\nHost: h\r\n", "Content-Length: 2\r\n\r\n", "ok"].repeat(5);
        let (answer, held) = talk(patience, &asked, ms(100));
        assert_eq!(answer.matches("HTTP/1.1 200 ").count(), 5, "{answer}");
        assert!(held > ms(1400), "{held:?}");
    }
}
