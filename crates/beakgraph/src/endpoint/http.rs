//! A small HTTP/1.1 server on the standard library: what the endpoint needs
//! and no more. A thread a connection, persistent connections, request
//! bodies by length or in chunks, responses whole or streamed in chunks, and
//! limits on everything a client sends.

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The longest request line or header line taken.
const MAX_LINE: usize = 64 * 1024;
/// The most header bytes taken, all lines together.
const MAX_HEAD: usize = 64 * 1024;
/// The most header fields taken.
const MAX_HEADERS: usize = 200;
/// The largest request body taken: a SPARQL query is small.
pub const MAX_BODY: usize = 1 << 20;
/// Connections served at once; one more is answered 503 and closed.
const MAX_CONNECTIONS: usize = 512;
/// The stack of a connection's thread, which parses and evaluates its
/// queries: they are held to it ([`crate::BeakGraph::set_query_stack`]).
/// What of it is not used is address space alone.
pub(super) const STACK: usize = 16 << 20;
/// How long a connection may stay idle, or a client take to send a request.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a client may take to read what it is sent.
const WRITE_TIMEOUT: Duration = Duration::from_secs(120);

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

/// Strict percent-decoding of a path: `None` for a malformed escape.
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
    Some(String::from_utf8_lossy(&out).into_owned())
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

impl Server {
    /// Listens on `addr` (port 0: one the system picks) and serves with
    /// `handler`, each connection on a thread of its own.
    pub fn start(addr: SocketAddr, handler: Arc<dyn Handler>) -> io::Result<Server> {
        let listeners = bind(addr)?;
        let local = listeners[0].local_addr()?;
        let addr = SocketAddr::new(addr.ip(), local.port());
        let listening = listeners.iter().filter_map(|l| l.local_addr().ok()).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
        let mut accept = Vec::new();
        for listener in listeners {
            let (stopping, active, handler) = (stop.clone(), active.clone(), handler.clone());
            accept.push(std::thread::Builder::new().name("http-accept".into()).spawn(move || {
                for stream in listener.incoming() {
                    if stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                        let mut s = stream;
                        let _ = s.write_all(
                            b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        continue;
                    }
                    let handler = handler.clone();
                    let counted = Counted::new(&active);
                    // No thread for it: the connection is dropped, and its place with it.
                    let _ = std::thread::Builder::new().name("http-conn".into()).stack_size(STACK).spawn(move || {
                        let _counted = counted;
                        let _ = serve_connection(stream, &*handler);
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

/// A connection's place among those served at once, given back when it is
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

/// Why a request could not be read.
enum Refused {
    /// The client closed the connection, or sent nothing in time.
    Gone,
    /// What to answer before closing the connection.
    Status(u16, &'static str),
}

impl From<io::Error> for Refused {
    fn from(_: io::Error) -> Self {
        Refused::Gone
    }
}

fn serve_connection(stream: TcpStream, handler: &dyn Handler) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    stream.set_nodelay(true)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut out = BufWriter::with_capacity(64 * 1024, stream);
    loop {
        let request = match read_request(&mut reader, &mut out) {
            Ok(r) => r,
            Err(Refused::Gone) => return Ok(()),
            Err(Refused::Status(status, message)) => {
                let mut ex = Exchange::new(&mut out, false, true, false, true);
                let _ = ex.send(Response::error(status, message));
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
            let _ = out.get_ref().shutdown(std::net::Shutdown::Both);
            return Ok(());
        }
    }
}

/// A line without its line end; `None` at the end of the stream before any byte.
fn read_line(reader: &mut impl BufRead, limit: usize) -> Result<Option<String>, Refused> {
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
    }
    String::from_utf8(line).map(Some).map_err(|_| Refused::Status(400, "Request header is not UTF-8"))
}

fn read_request(reader: &mut impl BufRead, out: &mut impl Write) -> Result<Request, Refused> {
    // Empty lines before a request are allowed (RFC 9112 §2.2).
    let line = loop {
        match read_line(reader, MAX_LINE) {
            Ok(Some(l)) if l.is_empty() => continue,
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
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)) {
        return Err(Refused::Status(400, "Malformed method"));
    }
    let mut headers = Vec::new();
    let mut head_bytes = line.len();
    loop {
        let Some(line) = read_line(reader, MAX_LINE)? else { return Err(Refused::Gone) };
        if line.is_empty() {
            break;
        }
        head_bytes += line.len();
        if head_bytes > MAX_HEAD || headers.len() >= MAX_HEADERS {
            return Err(Refused::Status(431, "Request header too large"));
        }
        if line.starts_with([' ', '\t']) {
            return Err(Refused::Status(400, "Folded header line"));
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(Refused::Status(400, "Malformed header line"));
        };
        if name.is_empty() || name.contains([' ', '\t']) {
            return Err(Refused::Status(400, "Malformed header name"));
        }
        headers.push((name.to_owned(), value.trim().to_owned()));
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
            headers.retain(|(n, _)| !n.eq_ignore_ascii_case("host"));
            headers.push(("Host".into(), host));
            target = path;
        }
    }
    if http11 && !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("host")) {
        return Err(Refused::Status(400, "No Host"));
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_owned(), Some(q.to_owned())),
        None => (target.clone(), None),
    };
    let mut request = Request { method: method.to_owned(), path, query, http11, headers, body: Vec::new() };

    // The body: in chunks, or of a length.
    let chunked = request.header("Transfer-Encoding").map(|te| te.to_ascii_lowercase());
    let length = request.header("Content-Length").map(str::trim).map(str::to_owned);
    if request.header("Expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue"))
        && (chunked.is_some() || length.as_deref().is_some_and(|l| l != "0"))
    {
        if length.as_deref().and_then(|l| l.parse::<u64>().ok()).is_some_and(|l| l > MAX_BODY as u64) {
            return Err(Refused::Status(413, "SPARQL query body exceeds 1048576 bytes"));
        }
        out.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        out.flush()?;
    }
    if let Some(te) = chunked {
        if te.trim() != "chunked" {
            return Err(Refused::Status(501, "Transfer encoding not supported"));
        }
        let mut body = Vec::new();
        loop {
            let Some(size_line) = read_line(reader, 1024)? else { return Err(Refused::Gone) };
            let size_text = size_line.split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(size_text, 16).map_err(|_| Refused::Status(400, "Malformed chunk"))?;
            if size == 0 {
                // Trailers, up to the empty line.
                while let Some(l) = read_line(reader, MAX_LINE)? {
                    if l.is_empty() {
                        break;
                    }
                }
                break;
            }
            if size > MAX_BODY - body.len() {
                return Err(Refused::Status(413, "SPARQL query body exceeds 1048576 bytes"));
            }
            let start = body.len();
            body.resize(start + size, 0);
            reader.read_exact(&mut body[start..])?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf)?;
            if &crlf != b"\r\n" {
                return Err(Refused::Status(400, "Malformed chunk"));
            }
        }
        request.body = body;
    } else if let Some(length) = length {
        let length: u64 = length.parse().map_err(|_| Refused::Status(400, "Malformed Content-Length"))?;
        if length > MAX_BODY as u64 {
            return Err(Refused::Status(413, "SPARQL query body exceeds 1048576 bytes"));
        }
        let mut body = vec![0; length as usize];
        reader.read_exact(&mut body)?;
        request.body = body;
    }
    Ok(request)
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
}
