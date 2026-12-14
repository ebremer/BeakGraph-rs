//! The query page at `/sparql/`: the reference's, YASGUI, its files served
//! as the reference serves them (`SparqlWebPageServlet`), byte for byte -
//! `@zazuko/yasgui` 4.3.2 with BeakGraph's edits, its page and its logo
//! (`assets/sparql`, whose `THIRD-PARTY-NOTICES.md` holds the bundle's
//! licences). The page asks `/rdf`.

use std::io;

use super::http::{Exchange, Request, Response};

/// A file of the page: its name under `/sparql/`, its media type (the
/// reference's by the name's extension), its bytes.
const FILES: [(&str, &str, &[u8]); 9] = [
    ("index.html", "text/html", include_bytes!("../../assets/sparql/index.html")),
    ("yasgui.min.js", "application/javascript", include_bytes!("../../assets/sparql/yasgui.min.js")),
    ("yasgui.min.css", "text/css", include_bytes!("../../assets/sparql/yasgui.min.css")),
    ("yasgui.min.js.map", "application/octet-stream", include_bytes!("../../assets/sparql/yasgui.min.js.map")),
    ("yasgui.min.css.map", "application/octet-stream", include_bytes!("../../assets/sparql/yasgui.min.css.map")),
    ("beakgraph.png", "image/png", include_bytes!("../../assets/sparql/beakgraph.png")),
    // The bundle's licences, which its first line names; the reference does not serve them.
    ("yasgui.min.js.LICENSE.txt", "text/plain;charset=utf-8", include_bytes!("../../assets/sparql/yasgui.min.js.LICENSE.txt")),
    ("THIRD-PARTY-NOTICES.md", "text/markdown;charset=utf-8", include_bytes!("../../assets/sparql/THIRD-PARTY-NOTICES.md")),
    // The page as the LWS listing links it.
    ("", "text/html", include_bytes!("../../assets/sparql/index.html")),
];

/// Answers a request under `/sparql`.
pub fn serve(req: &Request, ex: &mut Exchange<'_>) -> io::Result<()> {
    if req.method != "GET" && req.method != "HEAD" {
        return ex.send(super::service::send_error(req, 405, &format!("HTTP method {} is not supported by this URL", req.method)));
    }
    if req.path == "/sparql" {
        // The page's files are relative to it: it is served as a directory.
        return ex.send(Response::new(302).header("Location", "/sparql/"));
    }
    let name = req.path.strip_prefix("/sparql/").unwrap_or("");
    match FILES.iter().find(|(file, _, _)| *file == name) {
        Some((_, media_type, bytes)) => ex.send(Response::new(200).bytes(media_type, bytes.to_vec())),
        None => ex.send(super::service::send_error(req, 404, "Not Found")),
    }
}
