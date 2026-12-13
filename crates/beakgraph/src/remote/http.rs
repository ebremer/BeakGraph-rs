//! A small HTTP/1.1 client on the standard library, for range requests:
//! persistent connections kept per host, bodies by length or in chunks, a
//! body read only when the caller wants it, redirects followed.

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
        if self.head || self.status == 204 || self.status == 304 || (100..200).contains(&self.status) {
            self.client.release(conn);
            return Ok(Vec::new());
        }
        let chunked = self.header("Transfer-Encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
        let length = self.header("Content-Length").and_then(|l| l.trim().parse::<u64>().ok());
        let close = self.header("Connection").is_some_and(|c| c.eq_ignore_ascii_case("close"));
        let mut body = Vec::new();
        if chunked {
            loop {
                let line = read_line(&mut conn.reader)?;
                let size = u64::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "malformed chunk size"))?;
                if size == 0 {
                    while !read_line(&mut conn.reader)?.is_empty() {}
                    break;
                }
                if body.len() as u64 + size > max {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a body of more than {max} bytes")));
                }
                let start = body.len();
                body.resize(start + size as usize, 0);
                conn.reader.read_exact(&mut body[start..])?;
                let mut crlf = [0u8; 2];
                conn.reader.read_exact(&mut crlf)?;
            }
        } else if let Some(length) = length {
            if length > max {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a body of {length} bytes, more than {max}")));
            }
            body.resize(length as usize, 0);
            let mut got = 0;
            while got < body.len() {
                let n = conn.reader.read(&mut body[got..])?;
                if n == 0 {
                    body.truncate(got);
                    return Ok(body); // the caller sees a short body
                }
                got += n;
            }
        } else {
            (&mut conn.reader).take(max + 1).read_to_end(&mut body)?;
            if body.len() as u64 > max {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a body of more than {max} bytes")));
            }
            return Ok(body); // read to the connection's end: it cannot be used again
        }
        if !close {
            self.client.release(conn);
        }
        Ok(body)
    }
}

struct Conn {
    key: (String, u16),
    reader: BufReader<TcpStream>,
}

/// Connections kept open, a few per host.
#[derive(Default)]
pub struct Client {
    idle: Mutex<HashMap<(String, u16), Vec<Conn>>>,
}

fn read_line(r: &mut BufReader<TcpStream>) -> io::Result<String> {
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
        let key = (url.host.clone(), url.port);
        if let Some(conn) = self.idle.lock().expect("not poisoned").get_mut(&key).and_then(Vec::pop) {
            return Ok(conn);
        }
        if url.scheme != "http" {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "{}: https needs TLS, which this build does not have (pure Rust, no C library); serve the store over http",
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
                    return Ok(Conn { key, reader: BufReader::new(stream) });
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn release(&self, conn: Conn) {
        let mut idle = self.idle.lock().expect("not poisoned");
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
            if follow && redirect {
                if let Some(next) = response.header("Location").and_then(|l| url.join(l.trim())) {
                    // The redirect's body, if any, is not wanted.
                    let _ = response.body(1 << 20);
                    url = next;
                    continue;
                }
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
            let status: u16 = status_line
                .split(' ')
                .nth(1)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("not an HTTP response: {status_line}")))?;
            let mut headers = Vec::new();
            loop {
                let line = read_line(&mut conn.reader)?;
                if line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    headers.push((k.trim().to_owned(), v.trim().to_owned()));
                }
            }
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
