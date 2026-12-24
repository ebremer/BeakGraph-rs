//! `https:` URLs, from a TLS server of the test's own (`testdata/tls`): a
//! store read in place by range requests, and JSON-LD contexts fetched with
//! `-jsonLdRemote`. One test: which certificates are trusted is the
//! process's, so the steps go in order.

#![cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use beakgraph::BeakGraph;
use beakgraph::export::write_lines;
use beakgraph::rdf::Syntax;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

fn testdata(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

/// A file the server serves: its path, bytes, media type, and extra header lines.
struct File {
    path: &'static str,
    body: Vec<u8>,
    media_type: &'static str,
    headers: &'static str,
}

/// A TLS server on a port of its own: GET and HEAD, ranges, an entity tag,
/// connections kept; a path `/to/x` redirects to `/x`, and `/plain/x` to `/x` over `http:`.
fn serve(files: Vec<File>) -> u16 {
    let certs = CertificateDer::pem_file_iter(testdata("tls/server.pem")).unwrap().collect::<Result<Vec<_>, _>>().unwrap();
    let key = PrivateKeyDer::from_pem_file(testdata("tls/server.key")).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls_graviola::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap();
    let config = Arc::new(config);
    let files = Arc::new(files);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (config, files) = (Arc::clone(&config), Arc::clone(&files));
            std::thread::spawn(move || {
                let Ok(connection) = rustls::ServerConnection::new(config) else { return };
                let mut reader = BufReader::new(rustls::StreamOwned::new(connection, stream));
                // One request after another, until the client goes.
                loop {
                    let mut lines = Vec::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let line = line.trim_end().to_owned();
                        if line.is_empty() {
                            break;
                        }
                        lines.push(line);
                    }
                    let mut first = lines[0].split(' ');
                    let (method, path) = (first.next().unwrap_or("").to_owned(), first.next().unwrap_or("").to_owned());
                    let range = lines.iter().find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(str::to_owned));
                    let out = reader.get_mut();
                    if let Some(target) = path.strip_prefix("/to") {
                        let _ = write!(out, "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\n\r\n");
                        let _ = out.flush();
                        continue;
                    }
                    if let Some(target) = path.strip_prefix("/plain") {
                        let _ = write!(out, "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}{target}\r\nContent-Length: 0\r\n\r\n");
                        let _ = out.flush();
                        continue;
                    }
                    let Some(file) = files.iter().find(|f| f.path == path) else {
                        let _ = out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                        let _ = out.flush();
                        continue;
                    };
                    let len = file.body.len();
                    let (status, from, to) = match range.as_deref().and_then(|r| r.split_once('-')) {
                        Some((a, b)) => {
                            let a: usize = a.parse().unwrap_or(0);
                            let b: usize = b.parse().map_or(len - 1, |b: usize| b.min(len - 1));
                            ("206 Partial Content", a, b + 1)
                        }
                        None => ("200 OK", 0, len),
                    };
                    let mut head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {}\r\nContent-Length: {}\r\nETag: \"v1\"\r\nAccept-Ranges: bytes\r\n{}",
                        file.media_type,
                        to - from,
                        file.headers
                    );
                    if status.starts_with("206") {
                        head.push_str(&format!("Content-Range: bytes {from}-{}/{len}\r\n", to - 1));
                    }
                    head.push_str("\r\n");
                    let _ = out.write_all(head.as_bytes());
                    if method != "HEAD" {
                        let _ = out.write_all(&file.body[from..to]);
                    }
                    let _ = out.flush();
                }
            });
        }
    });
    port
}

#[test]
fn stores_and_contexts_over_https() {
    let store = std::fs::read(testdata("export/quads.h5")).unwrap();
    let context = br#"{ "@context": { "name": "http://ex/name", "knows": { "@id": "http://ex/knows", "@type": "@id" } } }"#.to_vec();
    let port = serve(vec![
        File { path: "/quads.h5", body: store, media_type: "application/vnd.hdfgroup.hdf5", headers: "" },
        File { path: "/ctx.jsonld", body: context, media_type: "application/ld+json", headers: "" },
        File {
            path: "/page",
            body: b"<html></html>".to_vec(),
            media_type: "text/html",
            headers: "Link: </ctx.jsonld>; rel=\"alternate\"; type=\"application/ld+json\"\r\n",
        },
        File { path: "/text", body: b"{}".to_vec(), media_type: "text/plain", headers: "" },
    ]);
    let url = format!("https://127.0.0.1:{port}/quads.h5");

    // The server's certificate is no root's: refused, until its CA is trusted.
    let refused = BeakGraph::open(&url).map(|_| ()).expect_err("an unknown certificate").to_string();
    assert!(refused.to_ascii_lowercase().contains("certificate"), "{refused}");
    let trusted = beakgraph::remote::http::trust(&std::fs::read(testdata("tls/ca.pem")).unwrap()).unwrap();
    assert_eq!(trusted, 1);

    // The store, read in place, exports what its local copy exports.
    let local = BeakGraph::open(testdata("export/quads.h5")).unwrap();
    let remote = BeakGraph::open(&url).unwrap();
    let (mut a, mut b) = (Vec::new(), Vec::new());
    write_lines(&local, &mut a, true, Some(&url)).unwrap();
    write_lines(&remote, &mut b, true, Some(&url)).unwrap();
    assert!(!a.is_empty());
    assert_eq!(a, b);
    assert_eq!(remote.count(None, None, None, None).unwrap(), local.count(None, None, None, None).unwrap());

    // Through a redirect too, but for one that would read on in the clear.
    assert_eq!(BeakGraph::open(format!("https://127.0.0.1:{port}/to/quads.h5")).unwrap().num_quads(), local.num_quads());
    let refused = BeakGraph::open(format!("https://127.0.0.1:{port}/plain/quads.h5")).map(|_| ()).expect_err("read over http").to_string();
    assert!(refused.contains("none is followed from https to http"), "{refused}");

    // A remote context: refused unless allowed; then fetched, through a redirect and a Link too.
    let statements = |reference: &str| {
        let doc = format!(r#"{{ "@context": "{reference}", "@id": "http://ex/s", "name": "x", "knows": "http://ex/o" }}"#);
        let mut out = Vec::new();
        beakgraph::rdf::read_bytes(Syntax::JsonLd, doc.as_bytes(), "http://ex/base/", Path::new("doc.jsonld"), &Default::default(), |st| {
            out.push(format!("{} {} {}", st.subject, st.predicate, st.object));
            Ok(())
        })
        .map(|()| out)
        .map_err(|e| e.to_string())
    };
    let base = format!("https://127.0.0.1:{port}");
    let refused = statements(&format!("{base}/ctx.jsonld")).expect_err("remote contexts are off");
    assert!(refused.contains("remote contexts are disabled"), "{refused}");
    beakgraph::rdf::jsonld::allow_remote_contexts(true);
    let expected = vec!["<http://ex/s> <http://ex/knows> <http://ex/o>".to_owned(), "<http://ex/s> <http://ex/name> \"x\"".to_owned()];
    let mut got = statements(&format!("{base}/ctx.jsonld")).unwrap();
    got.sort();
    assert_eq!(got, expected);
    let mut got = statements(&format!("{base}/to/ctx.jsonld")).unwrap();
    got.sort();
    assert_eq!(got, expected, "through a redirect");
    let mut got = statements(&format!("{base}/page")).unwrap();
    got.sort();
    assert_eq!(got, expected, "through a Link to an alternate");
    let wrong = statements(&format!("{base}/text")).expect_err("not JSON");
    assert!(wrong.contains("Unsupported content-type"), "{wrong}");
    let missing = statements(&format!("{base}/none.jsonld")).expect_err("not there");
    assert!(missing.contains("Unexpected response code [404]"), "{missing}");
    beakgraph::rdf::jsonld::allow_remote_contexts(false);
}
