//! A small HTTP/1.1 client on the standard library, for range requests:
//! persistent connections kept per host, bodies by length or in chunks, a
//! body read only when the caller wants it, redirects followed.
//!
//! `https:` with the feature `https`: TLS 1.2 and 1.3 by rustls on graviola's
//! cryptography, the server's certificate checked against Mozilla's roots
//! (`webpki-roots`), those in the PEM file `SSL_CERT_FILE` names, and those
//! [`trust`] adds. Graviola needs a CPU with AES and AVX2 (x86_64) or AES and
//! SHA-2 (aarch64): without one an `https:` URL is an error.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const IO_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_HEAD: usize = 64 * 1024;
const MAX_REDIRECTS: usize = 5;

/// An `http:` URL, taken apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    /// `http` or `https`.
    pub scheme: String,
    /// The host, as written (an IPv6 address without its brackets).
    pub host: String,
    /// The port, the scheme's when the URL gives none.
    pub port: u16,
    /// The path and query, `/` when empty.
    pub target: String,
}

impl Url {
    /// Parses an absolute `http:` or `https:` URL.
    pub fn parse(url: &str) -> Option<Url> {
        let (scheme, rest) = url.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => return None,
        };
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..end];
        let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let mut target = rest[end..].split('#').next().unwrap_or("").to_owned();
        if !target.starts_with('/') {
            target.insert(0, '/');
        }
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (h, after) = v6.split_once(']')?;
            let port = match after.strip_prefix(':') {
                Some(p) if !p.is_empty() => p.parse().ok()?,
                _ => default_port,
            };
            (h.to_owned(), port)
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) if !p.is_empty() => (h.to_owned(), p.parse().ok()?),
                Some((h, _)) => (h.to_owned(), default_port),
                None => (authority.to_owned(), default_port),
            }
        };
        if host.is_empty() {
            return None;
        }
        Some(Url { scheme, host, port, target })
    }

    /// The URL written out.
    pub fn as_string(&self) -> String {
        let default = if self.scheme == "https" { 443 } else { 80 };
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == default {
            format!("{}://{host}{}", self.scheme, self.target)
        } else {
            format!("{}://{host}:{}{}", self.scheme, self.port, self.target)
        }
    }

    /// The URL without its query: what messages, and a store's identity, name it by.
    pub fn without_query(&self) -> String {
        let mut u = self.clone();
        if let Some(i) = u.target.find('?') {
            u.target.truncate(i);
        }
        u.as_string()
    }

    /// `location` resolved against this URL.
    pub fn join(&self, location: &str) -> Option<Url> {
        if location.contains("://") {
            return Url::parse(location);
        }
        let mut u = self.clone();
        if let Some(rest) = location.strip_prefix("//") {
            return Url::parse(&format!("{}://{rest}", self.scheme));
        }
        if location.starts_with('/') {
            u.target = location.to_owned();
        } else {
            let path = self.target.split('?').next().unwrap_or("/");
            let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
            u.target = format!("{dir}{location}");
        }
        Some(u)
    }

    fn host_header(&self) -> String {
        let default = if self.scheme == "https" { 443 } else { 80 };
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == default { host } else { format!("{host}:{}", self.port) }
    }
}

/// A response whose body has not been read yet.
pub struct Response<'c> {
    /// The status code.
    pub status: u16,
    /// The header fields.
    pub headers: Vec<(String, String)>,
    /// The URL that answered, after redirects.
    pub url: Url,
    conn: Option<Conn>,
    client: &'c Client,
    head: bool,
}

impl Response<'_> {
    /// The first value of a header field.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The body, all of it - at most `max` bytes, or an error.
    pub fn body(mut self, max: u64) -> io::Result<Vec<u8>> {
        let mut conn = self.conn.take().expect("a connection until the body is read");
        let (body, reusable) = read_body(&mut conn.reader, self.status, &self.headers, self.head, max)?;
        if reusable {
            self.client.release(conn);
        }
        Ok(body)
    }
}

/// The first value of the header field `name`.
fn header<'h>(headers: &'h [(String, String)], name: &str) -> Option<&'h str> {
    headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// A response's body after its head - at most `max` bytes, or an error - and
/// whether the connection may be used again.
fn read_body(reader: &mut impl BufRead, status: u16, headers: &[(String, String)], head: bool, max: u64) -> io::Result<(Vec<u8>, bool)> {
    if head || status == 204 || status == 304 || (100..200).contains(&status) {
        return Ok((Vec::new(), true));
    }
    let chunked = header(headers, "Transfer-Encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
    let length = header(headers, "Content-Length").and_then(|l| l.trim().parse::<u64>().ok());
    let close = header(headers, "Connection").is_some_and(|c| c.eq_ignore_ascii_case("close"));
    let mut body = Vec::new();
    if chunked {
        loop {
            let line = read_line(reader)?;
            let size = u64::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "malformed chunk size"))?;
            if size == 0 {
                while !read_line(reader)?.is_empty() {}
                break;
            }
            if size > max.saturating_sub(body.len() as u64) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a body of more than {max} bytes")));
            }
            let start = body.len();
            body.resize(start + size as usize, 0);
            reader.read_exact(&mut body[start..])?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf)?;
        }
    } else if let Some(length) = length {
        if length > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a body of {length} bytes, more than {max}")));
        }
        body.resize(length as usize, 0);
        let mut got = 0;
        while got < body.len() {
            let n = reader.read(&mut body[got..])?;
            if n == 0 {
                body.truncate(got);
                return Ok((body, false)); // the caller sees a short body
            }
            got += n;
        }
    } else {
        reader.take(max.saturating_add(1)).read_to_end(&mut body)?;
        if body.len() as u64 > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a body of more than {max} bytes")));
        }
        return Ok((body, false)); // read to the connection's end: it cannot be used again
    }
    Ok((body, !close))
}

/// A response's status line and header fields.
fn read_head(reader: &mut impl BufRead) -> io::Result<(u16, Vec<(String, String)>)> {
    let status_line = read_line(reader)?;
    head_after(reader, &status_line)
}

/// The status of `status_line`, and the header fields after it.
fn head_after(reader: &mut impl BufRead, status_line: &str) -> io::Result<(u16, Vec<(String, String)>)> {
    let status: u16 = status_line
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("not an HTTP response: {status_line}")))?;
    let mut headers = Vec::new();
    loop {
        let line = read_line(reader)?;
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    Ok((status, headers))
}

/// A response as [`parse_response`] reads it: status, header fields, body.
pub type Parsed = (u16, Vec<(String, String)>, Vec<u8>);

/// A response read from `bytes` as the client reads one: its status, header
/// fields and body (at most `max` bytes). For tests and the fuzzer.
pub fn parse_response(bytes: &[u8], max: u64) -> io::Result<Parsed> {
    let mut reader = BufReader::new(bytes);
    let (status, headers) = read_head(&mut reader)?;
    let (body, _) = read_body(&mut reader, status, &headers, false, max)?;
    Ok((status, headers, body))
}

/// What a connection reads and writes: TCP, or TLS over TCP.
enum Stream {
    Plain(TcpStream),
    #[cfg(feature = "https")]
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            #[cfg(feature = "https")]
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            #[cfg(feature = "https")]
            Stream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            #[cfg(feature = "https")]
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// Scheme, host and port: what a kept connection can be used again for.
type Key = (String, String, u16);

struct Conn {
    key: Key,
    reader: BufReader<Stream>,
}

/// Connections kept open, a few per host.
#[derive(Default)]
pub struct Client {
    idle: Mutex<HashMap<Key, Vec<Conn>>>,
}

#[cfg(feature = "https")]
mod tls {
    use std::sync::{Arc, Mutex};

    /// Certificates trusted besides Mozilla's roots and `SSL_CERT_FILE`'s.
    static TRUSTED: Mutex<Vec<rustls::pki_types::CertificateDer<'static>>> = Mutex::new(Vec::new());
    /// The client configuration, made when first asked for and again after [`super::trust`].
    static CONFIG: Mutex<Option<Arc<rustls::ClientConfig>>> = Mutex::new(None);

    pub(super) fn trust(pem: &[u8]) -> std::io::Result<usize> {
        use rustls::pki_types::{CertificateDer, pem::PemObject};
        let certificates = CertificateDer::pem_slice_iter(pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("not PEM certificates: {e:?}")))?;
        let n = certificates.len();
        TRUSTED.lock().unwrap_or_else(|e| e.into_inner()).extend(certificates);
        *CONFIG.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(n)
    }

    pub(super) fn config() -> std::io::Result<Arc<rustls::ClientConfig>> {
        if !graviola::util::is_cpu_supported() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "https: this CPU lacks what the TLS cryptography needs (AES and AVX2 on x86_64, AES and SHA-2 on aarch64)",
            ));
        }
        let mut config = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = config.as_ref() {
            return Ok(Arc::clone(c));
        }
        let mut roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        if let Some(file) = std::env::var_os("SSL_CERT_FILE") {
            use rustls::pki_types::{CertificateDer, pem::PemObject};
            let pem = std::fs::read(&file)?;
            for c in CertificateDer::pem_slice_iter(&pem).flatten() {
                let _ = roots.add(c);
            }
        }
        for c in TRUSTED.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let _ = roots.add(c.clone());
        }
        let made = rustls::ClientConfig::builder_with_provider(Arc::new(rustls_graviola::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| std::io::Error::other(format!("https: {e}")))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let made = Arc::new(made);
        *config = Some(Arc::clone(&made));
        Ok(made)
    }
}

/// Trusts the certificates of the PEM text `pem` as roots for `https:` URLs,
/// besides Mozilla's; says how many there were. Without the feature `https`
/// there is no TLS to trust them for, and nothing is done.
pub fn trust(pem: &[u8]) -> io::Result<usize> {
    #[cfg(feature = "https")]
    return tls::trust(pem);
    #[cfg(not(feature = "https"))]
    {
        let _ = pem;
        Ok(0)
    }
}

fn read_line(r: &mut impl BufRead) -> io::Result<String> {
    let mut line = Vec::new();
    let n = r.by_ref().take(MAX_HEAD as u64).read_until(b'\n', &mut line)?;
    if n == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the connection closed"));
    }
    while line.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
        line.pop();
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

impl Client {
    /// A client with no connection yet.
    pub fn new() -> Client {
        Client::default()
    }

    fn connect(&self, url: &Url) -> io::Result<Conn> {
        let key = (url.scheme.clone(), url.host.clone(), url.port);
        if let Some(conn) = self.idle.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&key).and_then(Vec::pop) {
            return Ok(conn);
        }
        #[cfg(feature = "https")]
        let tls = if url.scheme == "https" { Some(tls::config()?) } else { None };
        #[cfg(not(feature = "https"))]
        if url.scheme != "http" {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "{}: https needs TLS, which this build was made without (the feature `https`); serve the store over http",
                    url.as_string()
                ),
            ));
        }
        let mut last = io::Error::new(io::ErrorKind::NotFound, format!("{}: no address", url.host));
        for addr in (url.host.as_str(), url.port).to_socket_addrs()? {
            match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
                Ok(stream) => {
                    stream.set_read_timeout(Some(IO_TIMEOUT))?;
                    stream.set_write_timeout(Some(IO_TIMEOUT))?;
                    stream.set_nodelay(true)?;
                    #[cfg(feature = "https")]
                    if let Some(config) = &tls {
                        let name = rustls::pki_types::ServerName::try_from(url.host.clone())
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{}: {e}", url.host)))?;
                        let mut connection = rustls::ClientConnection::new(std::sync::Arc::clone(config), name)
                            .map_err(|e| io::Error::other(format!("{}: {e}", url.as_string())))?;
                        // The handshake now: a certificate refused is this URL's error, and no attempt changes it.
                        let mut stream = stream;
                        while connection.is_handshaking() {
                            connection
                                .complete_io(&mut stream)
                                .map_err(|e| io::Error::new(e.kind(), format!("{}: TLS: {e}", url.as_string())))?;
                        }
                        let stream = Stream::Tls(Box::new(rustls::StreamOwned::new(connection, stream)));
                        return Ok(Conn { key, reader: BufReader::new(stream) });
                    }
                    return Ok(Conn { key, reader: BufReader::new(Stream::Plain(stream)) });
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn release(&self, conn: Conn) {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        let slot = idle.entry(conn.key.clone()).or_default();
        if slot.len() < 8 {
            slot.push(conn);
        }
    }

    /// Sends a request and reads the response's head; redirects followed when `follow`.
    pub fn send(&self, method: &str, url: &Url, headers: &[(&str, String)], follow: bool) -> io::Result<Response<'_>> {
        let mut url = url.clone();
        for _ in 0..=MAX_REDIRECTS {
            let response = self.once(method, &url, headers)?;
            let redirect = matches!(response.status, 301 | 302 | 303 | 307 | 308);
            if follow
                && redirect
                && let Some(next) = response.header("Location").and_then(|l| url.join(l.trim()))
            {
                // The redirect's body, if any, is not wanted.
                let _ = response.body(1 << 20);
                url = next;
                continue;
            }
            return Ok(response);
        }
        Err(io::Error::other(format!("{}: more than {MAX_REDIRECTS} redirects", url.as_string())))
    }

    fn once(&self, method: &str, url: &Url, headers: &[(&str, String)]) -> io::Result<Response<'_>> {
        let mut request = format!(
            "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: beakgraph-rs\r\nAccept-Encoding: identity\r\n",
            url.target,
            url.host_header()
        );
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");
        // A kept connection the server has closed fails on first use: then once more on a new one.
        for attempt in 0..2 {
            let mut conn = self.connect(url)?;
            let sent = conn.reader.get_mut().write_all(request.as_bytes()).and_then(|()| conn.reader.get_mut().flush());
            let head = sent.and_then(|()| read_line(&mut conn.reader));
            let status_line = match head {
                Ok(l) => l,
                Err(e) if attempt == 0 => {
                    let _ = e;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let (status, headers) = head_after(&mut conn.reader, &status_line)?;
            return Ok(Response { status, headers, url: url.clone(), conn: Some(conn), client: self, head: method == "HEAD" });
        }
        unreachable!("the loop returns")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_come_apart() {
        let u = Url::parse("http://user:pw@example.org:8080/a/b.h5?sig=1#f").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.target.as_str()), ("example.org", 8080, "/a/b.h5?sig=1"));
        assert_eq!(u.without_query(), "http://example.org:8080/a/b.h5");
        assert_eq!(Url::parse("http://[::1]/x").unwrap().host, "::1");
        assert_eq!(Url::parse("http://h").unwrap().target, "/");
        assert!(Url::parse("ftp://h/x").is_none());
        assert_eq!(u.join("c.h5").unwrap().as_string(), "http://example.org:8080/a/c.h5");
        assert_eq!(u.join("/z").unwrap().as_string(), "http://example.org:8080/z");
        assert_eq!(u.join("http://o/p").unwrap().as_string(), "http://o/p");
    }
}
