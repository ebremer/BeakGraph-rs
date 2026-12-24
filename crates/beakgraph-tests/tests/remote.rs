//! Stores read over HTTP by range requests (`beakgraph::remote`): every
//! container our endpoint serves, read in place and exported to the bytes
//! of the same store read locally; retries, redirects, a server that
//! ignores ranges, a store replaced while it is read and one whose server
//! stops answering, each an error and no panic; and, with
//! `BEAKGRAPH_REF_JAR` set, stores served by the reference's endpoint.
#![cfg(feature = "endpoint")]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use beakgraph::BeakGraph;
use beakgraph::endpoint::http::{Body, Exchange, Handler, Request, Response, Server};
use beakgraph::endpoint::{Config, Endpoint};
use beakgraph::export::write_lines;
use beakgraph::sparql::QueryResults;

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("remote-{}", std::process::id())).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// Every quad of a store as N-Quads, relative IRIs resolved against `base`.
fn nquads(bg: &BeakGraph, base: &str) -> String {
    let mut out = Vec::new();
    write_lines(bg, &mut out, true, Some(base)).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn every_container_reads_in_place() {
    let dir = scratch("served");
    std::fs::copy(testdata("export/quads.h5"), dir.join("quads.h5")).unwrap();
    std::fs::copy(testdata("rich/rich.h5"), dir.join("rich.h5")).unwrap();
    std::fs::copy(testdata("gen/gen.h5"), dir.join("gen.h5")).unwrap();
    copy_dir(&testdata("rich/rich.zarr"), &dir.join("rich.zarr"));
    copy_dir(&testdata("gen/gen.zarr"), &dir.join("gen.zarr"));
    std::fs::copy(testdata("rich/rich.zarr.zip"), dir.join("rich.zarr.zip")).unwrap();
    let mut config = Config::new(&dir);
    config.port = 0;
    config.refresh = Duration::ZERO;
    let endpoint = Endpoint::start(config).unwrap();
    let port = endpoint.addr().port();
    for store in ["quads.h5", "rich.h5", "gen.h5", "rich.zarr", "gen.zarr"] {
        let url = format!("http://127.0.0.1:{port}/{store}");
        let remote = BeakGraph::open(&url).unwrap();
        let local = BeakGraph::open(dir.join(store)).unwrap();
        // The store's base is its URL.
        assert_eq!(remote.base(), Some(url.as_str()), "{store}");
        assert_eq!(nquads(&remote, &url), nquads(&local, &url), "{store}");
        assert_eq!(remote.num_quads(), local.num_quads());
        let q = "SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }";
        let (r, l) = (remote.query(q).unwrap(), local.query(q).unwrap());
        let (mut a, mut b) = (Vec::new(), Vec::new());
        beakgraph::sparql::write_results(r, beakgraph::sparql::QueryResultsFormat::Csv, &mut a).unwrap();
        beakgraph::sparql::write_results(l, beakgraph::sparql::QueryResultsFormat::Csv, &mut b).unwrap();
        assert_eq!(a, b, "{store}");
    }
    // Relative IRIs come out resolved against where the store is served from.
    let url = format!("http://127.0.0.1:{port}/quads.h5");
    let remote = BeakGraph::open(&url).unwrap();
    let rows = remote.query("SELECT ?o WHERE { <> ?p ?o }").unwrap();
    let mut csv = Vec::new();
    beakgraph::sparql::write_results(rows, beakgraph::sparql::QueryResultsFormat::Csv, &mut csv).unwrap();
    assert!(String::from_utf8(csv).unwrap().contains(&format!("http://127.0.0.1:{port}/sib.png")));
    // An archive is read from a local file; what is not there is not there.
    let zip = BeakGraph::open(format!("http://127.0.0.1:{port}/rich.zarr.zip")).unwrap_err().to_string();
    assert!(zip.contains("read from a local file"), "{zip}");
    let missing = BeakGraph::open(format!("http://127.0.0.1:{port}/missing.h5")).unwrap_err().to_string();
    assert!(missing.contains("HTTP 404"), "{missing}");
    endpoint.stop();
}

/// The shape and the chunks the metadata of the Zarr store `store` gives the array `key`.
fn declare(store: &Path, key: &str, len: u64, chunk: u64) {
    let edit = |file: PathBuf, at: &dyn Fn(&mut serde_json::Value) -> &mut serde_json::Value| {
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        at(&mut json)["shape"] = serde_json::json!([len]);
        at(&mut json)["chunk_grid"]["configuration"]["chunk_shape"] = serde_json::json!([chunk]);
        std::fs::write(&file, serde_json::to_vec(&json).unwrap()).unwrap();
    };
    edit(store.join(key).join("zarr.json"), &|j| j);
    edit(store.join("zarr.json"), &|j| &mut j["consolidated_metadata"]["metadata"][key]);
}

/// What the metadata says of an array's length is no more believed over HTTP
/// than of a store on disk: chunks of any length and number, there or not, are
/// an error, soon.
#[test]
fn a_zarr_array_is_no_longer_than_its_server_has_it() {
    let dir = scratch("lengths");
    let key = ".BG/GSPO/So";
    let stores = [
        ("there.zarr", 1 << 62, 1 << 62, true, "changed while it was read: 4611686018427387904 bytes at open, now 184"),
        ("absent.zarr", u64::MAX, 1 << 63, false, "is not there (HTTP 404)"),
        ("many.zarr", 1 << 62, 1, true, "in more chunks than are read over HTTP"),
    ];
    for (name, len, chunk, there, _) in stores {
        copy_dir(&testdata("rich/rich.zarr"), &dir.join(name));
        declare(&dir.join(name), key, len, chunk);
        if !there {
            std::fs::remove_dir_all(dir.join(name).join(key).join("c")).unwrap();
        }
    }
    let mut config = Config::new(&dir);
    config.port = 0;
    config.refresh = Duration::ZERO;
    let endpoint = Endpoint::start(config).unwrap();
    let port = endpoint.addr().port();
    for (name, _, _, _, why) in stores {
        let url = format!("http://127.0.0.1:{port}/{name}");
        let read = BeakGraph::open(&url).and_then(|bg| write_lines(&bg, &mut Vec::new(), true, Some(&url)));
        let e = read.unwrap_err().to_string();
        assert!(e.contains(why), "{name}: {e}");
    }
    endpoint.stop();
}

/// Serves one file by ranges, with a validator, as a misbehaving server would when told to.
struct Flaky {
    bytes: Arc<std::sync::Mutex<Vec<u8>>>,
    etag: Arc<std::sync::Mutex<String>>,
    requests: AtomicUsize,
    /// Every n-th request fails with 503 (0: none).
    fail_every: usize,
    /// Ranges are ignored: the whole file, 200.
    no_ranges: bool,
    /// `/moved.h5` redirects here.
    redirects: AtomicUsize,
    /// Every request fails with 503.
    down: AtomicBool,
    /// The requests answered before every one fails with 404.
    gone_after: AtomicUsize,
}

impl Handler for Flaky {
    fn handle(&self, req: &Request, ex: &mut Exchange<'_>) -> io::Result<()> {
        if req.path == "/moved.h5" {
            self.redirects.fetch_add(1, Ordering::SeqCst);
            return ex.send(Response::new(302).header("Location", "/store.h5"));
        }
        let n = self.requests.fetch_add(1, Ordering::SeqCst) + 1;
        if self.down.load(Ordering::SeqCst) || (self.fail_every > 0 && n.is_multiple_of(self.fail_every)) {
            return ex.send(Response::new(503).header("Retry-After", "0"));
        }
        if n > self.gone_after.load(Ordering::SeqCst) {
            return ex.send(Response::new(404));
        }
        let bytes = self.bytes.lock().unwrap().clone();
        let etag = self.etag.lock().unwrap().clone();
        let size = bytes.len() as u64;
        let range = req
            .header("Range")
            .and_then(|r| r.strip_prefix("bytes="))
            .and_then(|r| r.split_once('-'))
            .and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?.min(size - 1))));
        let current = req.header("If-Range").is_none_or(|v| v == etag);
        let mut r = match range {
            Some((a, b)) if !self.no_ranges && current => {
                let mut r = Response::new(206).header("Content-Range", format!("bytes {a}-{b}/{size}"));
                r.body = Body::Bytes(bytes[a as usize..=b as usize].to_vec());
                r
            }
            _ => {
                let mut r = Response::new(200);
                r.body = Body::Bytes(bytes);
                r
            }
        };
        r.headers.push(("ETag".into(), etag));
        r.headers.push(("Accept-Ranges".into(), "bytes".into()));
        ex.send(r)
    }
}

fn flaky(fail_every: usize, no_ranges: bool) -> (Server, Arc<Flaky>) {
    let handler = Arc::new(Flaky {
        bytes: Arc::new(std::sync::Mutex::new(std::fs::read(testdata("gen/gen.h5")).unwrap())),
        etag: Arc::new(std::sync::Mutex::new("\"v1\"".into())),
        requests: AtomicUsize::new(0),
        fail_every,
        no_ranges,
        redirects: AtomicUsize::new(0),
        down: AtomicBool::new(false),
        gone_after: AtomicUsize::new(usize::MAX),
    });
    let server = Server::start("127.0.0.1:0".parse().unwrap(), handler.clone()).unwrap();
    (server, handler)
}

#[test]
fn transient_failures_are_tried_again() {
    let (server, handler) = flaky(3, false);
    let url = format!("http://127.0.0.1:{}/store.h5", server.addr().port());
    let remote = BeakGraph::open(&url).unwrap();
    let local = BeakGraph::open(testdata("gen/gen.h5")).unwrap();
    assert_eq!(nquads(&remote, &url), nquads(&local, &url));
    assert!(handler.requests.load(Ordering::SeqCst) >= 3);
}

#[test]
fn redirects_are_followed_once() {
    let (server, handler) = flaky(0, false);
    let url = format!("http://127.0.0.1:{}/moved.h5", server.addr().port());
    let remote = BeakGraph::open(&url).unwrap();
    let local = BeakGraph::open(testdata("gen/gen.h5")).unwrap();
    assert_eq!(nquads(&remote, &url), nquads(&local, &url));
    // Asked at open, and by the first range of each object: the later ones go where those led.
    assert!(handler.redirects.load(Ordering::SeqCst) <= 2, "{}", handler.redirects.load(Ordering::SeqCst));
}

#[test]
fn a_server_without_ranges_is_refused() {
    let (server, _) = flaky(0, true);
    let url = format!("http://127.0.0.1:{}/store.h5", server.addr().port());
    let e = BeakGraph::open(&url).unwrap_err().to_string();
    assert!(e.contains("does not support HTTP range requests"), "{e}");
}

#[test]
fn a_store_replaced_while_it_is_read_is_an_error() {
    let (server, handler) = flaky(0, false);
    let url = format!("http://127.0.0.1:{}/store.h5", server.addr().port());
    let remote = BeakGraph::open(&url).unwrap();
    *handler.etag.lock().unwrap() = "\"v2\"".into();
    // Reading on asks for blocks not read yet: the server's answer is the whole new version.
    let mut out = Vec::new();
    let message =
        write_lines(&remote, &mut out, true, Some(&url)).map(|_| ()).expect_err("a replaced store was read to the end").to_string();
    assert!(message.contains("changed while it was read"), "{message}");
}

#[test]
fn a_store_whose_server_stops_answering_is_an_error() {
    let (server, handler) = flaky(0, false);
    let url = format!("http://127.0.0.1:{}/store.h5", server.addr().port());
    // Each opened while the server answers, read after it stops: the blocks not read yet fail.
    let opened = || {
        handler.down.store(false, Ordering::SeqCst);
        let bg = BeakGraph::open(&url).unwrap();
        handler.down.store(true, Ordering::SeqCst);
        bg
    };
    let bg = opened();
    let message = write_lines(&bg, &mut Vec::new(), true, Some(&url)).map(|_| ()).expect_err("the export ended").to_string();
    assert!(message.contains("could not be read after"), "{message}");
    let bg = opened();
    let failed = match bg.query("SELECT * WHERE { ?s ?p ?o }") {
        Err(_) => true,
        Ok(QueryResults::Solutions(solutions)) => solutions.into_iter().any(|s| s.is_err()),
        Ok(_) => false,
    };
    assert!(failed, "the query read to the end");
    let bg = opened();
    let failed = match bg.quads_matching(None, None, None, None) {
        Err(_) => true,
        Ok(quads) => quads.into_iter().any(|q| q.is_err()),
    };
    assert!(failed, "the quads were read to the end");
    // The id-level calls: whether a block they need was read before the server stopped
    // depends on what opening read, so only this holds either way: no panic, and an
    // iterator's error, if it has one, is its last item.
    let bg = opened();
    let graphs: Vec<_> = bg.graph_ids().collect();
    assert!(last_or_none(&graphs), "an error before the end");
    for g in graphs.into_iter().flatten() {
        let ids: Vec<_> = bg.quad_ids(g, None, None, None).collect();
        assert!(last_or_none(&ids), "an error before the end");
    }
    let ids: Vec<_> = bg.all_quad_ids().collect();
    assert!(last_or_none(&ids), "an error before the end");
    let _ = (bg.count_ids(None, None, None, None), bg.distinct_subjects(1), bg.dictionary().entity(1));
    handler.down.store(false, Ordering::SeqCst);
}

/// A query split among workers whose store stops being served at any point
/// of it ends, with the read's error: a group's rows, rows written as they
/// come, rows gathered to be sorted. The workers that wait for the rows
/// before theirs to be taken are not waited for in turn.
#[test]
fn a_split_query_whose_reads_fail_midway_ends() {
    let (server, handler) = flaky(0, false);
    let url = format!("http://127.0.0.1:{}/store.h5", server.addr().port());
    let p = "PREFIX p: <http://example.org/prop/>";
    let queries = [
        format!("{p} SELECT ?g (MAX(STRLEN(STR(?z))) AS ?l) WHERE {{ ?s p:link0 ?o . ?o ?q ?z }} GROUP BY (STR(?o) AS ?g)"),
        format!("{p} SELECT * WHERE {{ ?s p:link0 ?o . ?o ?q ?z }}"),
        format!("{p} SELECT * WHERE {{ ?s p:link0 ?o . ?o ?q ?z }} ORDER BY ?z"),
    ];
    let (done, answers) = std::sync::mpsc::channel();
    let asking = std::thread::spawn(move || {
        for query in queries {
            let (mut failed, mut asked) = (0, 0);
            // Served for one request more each time, until that is enough.
            loop {
                handler.gone_after.store(usize::MAX, Ordering::SeqCst);
                let bg = BeakGraph::open(&url).unwrap();
                handler.gone_after.store(handler.requests.load(Ordering::SeqCst) + asked, Ordering::SeqCst);
                let answer = bg.parse_query(&query).and_then(|parsed| {
                    let json = beakgraph::sparql::QueryResultsFormat::Json;
                    bg.evaluate_then(&parsed, &Default::default(), Some(json), |a| a.and_then(|a| a.write(json, io::sink())))
                });
                done.send(()).unwrap();
                match answer {
                    Ok(rows) => {
                        assert!(rows > 0, "{query}");
                        break;
                    }
                    Err(e) => assert!(e.to_string().contains("HTTP 404"), "{query}: {e}"),
                }
                (failed, asked) = (failed + 1, asked + 1);
            }
            assert!(failed > 1, "{query}: failed {failed} times");
        }
    });
    // Each ends within the time of many: one that hangs is told from one that is done.
    loop {
        match answers.recv_timeout(Duration::from_secs(60)) {
            Ok(()) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break asking.join().unwrap(),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("a query whose reads failed has not ended"),
        }
    }
}

/// A free port: one the system gave and took back.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[test]
fn stores_served_by_the_reference_read_as_local_ones() {
    let Some(jar) = std::env::var_os("BEAKGRAPH_REF_JAR") else {
        eprintln!("BEAKGRAPH_REF_JAR is not set: stores were not read from the reference's endpoint");
        return;
    };
    let dir = scratch("reference-served");
    std::fs::copy(testdata("export/quads.h5"), dir.join("quads.h5")).unwrap();
    std::fs::copy(testdata("gen/gen.h5"), dir.join("gen.h5")).unwrap();
    // A Zarr store the reference (format v6) can serve and read, built by it.
    let java_dir = scratch("reference-java");
    let built = std::process::Command::new("java")
        .current_dir(&java_dir)
        .arg("-jar")
        .arg(&jar)
        .arg("-src")
        .arg(testdata("sparql/src.trig"))
        .arg("-dest")
        .arg(dir.join("sq6.zarr"))
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let port = free_port();
    let mut child = std::process::Command::new("java")
        .current_dir(&java_dir)
        .arg("-jar")
        .arg(&jar)
        .arg("-endpoint")
        .arg(&dir)
        .args(["-port", &port.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(started.elapsed() < Duration::from_secs(60), "the reference endpoint did not start");
        std::thread::sleep(Duration::from_millis(250));
    }
    std::thread::sleep(Duration::from_secs(1));
    let result = std::panic::catch_unwind(|| {
        for store in ["quads.h5", "gen.h5", "sq6.zarr"] {
            let url = format!("http://127.0.0.1:{port}/{store}");
            let remote = BeakGraph::open(&url).unwrap_or_else(|e| panic!("{store}: {e}"));
            let local = BeakGraph::open(dir.join(store)).unwrap();
            assert_eq!(nquads(&remote, &url), nquads(&local, &url), "{store}");
        }
    });
    let _ = child.kill();
    let _ = child.wait();
    if let Err(p) = result {
        std::panic::resume_unwind(p);
    }
}

/// Whether `items` has no error, or one as its last item.
fn last_or_none<T>(items: &[Result<T, beakgraph::Error>]) -> bool {
    items.iter().position(|q| q.is_err()).is_none_or(|i| i + 1 == items.len())
}
