//! The served directory as read-only W3C Linked Web Storage, as the
//! reference serves it (`LWSStorageServlet`, LWS Protocol editor's draft of
//! 2026-11-09).
//!
//! - `<base>description` is the storage description, `application/lws+cid`;
//! - a container is listed as `application/lws+json` (also as JSON-LD,
//!   JSON, Turtle - plain or in the LWS profile - and HTML), five items a
//!   page, the pages linked by `Link` headers;
//! - a data resource is its file's bytes, whole or one range of them;
//! - `<resource>.meta` is its RFC 9264 linkset;
//! - every response has its validators, and conditional requests are
//!   answered (304, 412); errors are RFC 9457 problem details;
//! - a store answers SPARQL at its own URL, its relative IRIs resolved
//!   against that URL; the keys of a Zarr store are served for a reader of it;
//! - nothing is written: `PUT`, `PATCH`, `DELETE` and a `POST` that is not a
//!   query answer 405.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::http::{self, Body, Exchange, Request, Response, http_date_millis, millis, parse_http_date};
use super::meta::{self, CANONICAL_BASE, FORMAT, LWS, MODIFIED, Model, SIZE, ZARR_STORE_MEDIA_TYPE};
use super::rdfwrite::{self, Triple};
use super::sha256::Sha256;
use super::{State, service};
use crate::term::{Literal, Term, XSD};

/// The container representations, in the server's order of preference.
const CONTAINER_TYPES: [&str; 5] = ["text/html", LWS_JSON, "application/ld+json", "application/json", "text/turtle"];
/// The storage description's media types, `application/lws+cid` first.
const DESCRIPTION_TYPES: [&str; 3] = [LWS_CID, "application/ld+json", "application/json"];
const LWS_JSON: &str = "application/lws+json";
const LWS_CID: &str = "application/lws+cid";
const LWS_CONTEXT: &str = "https://www.w3.org/ns/lws/v1";
const CID_CONTEXT: &str = "https://www.w3.org/ns/cid/v1";
const LINKSET_JSON: &str = "application/linkset+json";
const STORAGE_PATH: &str = "description";
const SPARQL_SERVICE_TYPE: &str = "http://www.w3.org/ns/sparql-service-description#Service";
const ALLOW_READ: &str = "GET, HEAD, OPTIONS";
const ALLOW_QUERYABLE: &str = "GET, HEAD, OPTIONS, POST";
/// Items a page; a container with more is paginated.
pub const PAGE_SIZE: usize = 5;
/// The path alias of old deployments: `HalcyonStorage/x` names `x`.
const ALIAS: &str = "HalcyonStorage";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const AS: &str = "https://www.w3.org/ns/activitystreams#";

/// The base clients reach the server on, ending in `/`: the configured one,
/// else the request's ([`requested_base`]).
pub fn live_base(req: &Request, configured: Option<&str>) -> String {
    match configured {
        Some(base) => base.to_owned(),
        None => requested_base(req).unwrap_or_else(|| "http://localhost/".to_owned()),
    }
}

/// The request's scheme, host and port as a base ending in `/`, a proxy's
/// `Forwarded` or `X-Forwarded-*` headers honoured, a default port left out.
/// `None` where what one gives is no scheme, host or port; an empty value says nothing.
pub fn requested_base(req: &Request) -> Option<String> {
    let (own, own_port) = http::host_and_port(req.header("Host").unwrap_or("localhost"))?;
    let (mut scheme, mut host, mut port) = ("http".to_owned(), own.to_owned(), own_port);
    let first = |list: &str| list.split(',').next().unwrap_or("").trim().to_owned();
    if let Some(forwarded) = req.header("Forwarded") {
        for pair in first(forwarded).split(';') {
            let Some((name, value)) = pair.split_once('=') else { continue };
            let value = value.trim().trim_matches('"');
            if value.is_empty() {
                continue;
            }
            match name.trim().to_ascii_lowercase().as_str() {
                "proto" => scheme = value.to_ascii_lowercase(),
                // A host without a port keeps the request's own (Jetty's
                // ForwardedRequestCustomizer), as X-Forwarded-Host does not.
                "host" => {
                    let (forwarded, its_port) = http::host_and_port(value)?;
                    (host, port) = (forwarded.to_owned(), its_port.or(port));
                }
                _ => {}
            }
        }
    } else {
        let given = |name: &str| req.header(name).map(first).filter(|value| !value.is_empty());
        if let Some(value) = given("X-Forwarded-Proto") {
            scheme = value.to_ascii_lowercase();
        }
        if let Some(value) = given("X-Forwarded-Host") {
            let (forwarded, its_port) = http::host_and_port(&value)?;
            (host, port) = (forwarded.to_owned(), its_port);
        }
        if let Some(value) = given("X-Forwarded-Port") {
            port = Some(http::port(&value)?);
        }
    }
    let is_scheme =
        scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b));
    let default = if scheme == "https" { 443 } else { 80 };
    is_scheme.then(|| match port {
        Some(p) if p != default => format!("{scheme}://{host}:{p}/"),
        _ => format!("{scheme}://{host}/"),
    })
}

fn strip_alias(path: &str) -> &str {
    if path == ALIAS { "" } else { path.strip_prefix(ALIAS).and_then(|rest| rest.strip_prefix('/')).unwrap_or(path) }
}

fn resource_uri_of(path: &str) -> String {
    if path.is_empty() { CANONICAL_BASE.to_owned() } else { format!("{CANONICAL_BASE}/{path}") }
}

/// A path percent-encoded for an href, as `new URI(null, null, path, null).toASCIIString()` encodes it.
pub fn encode_href(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if c.is_ascii_alphanumeric() || "_-!.~'()*,;:$&+=/@".contains(c) {
            out.push(c);
        } else {
            for b in super::names::bytes(c.encode_utf8(&mut [0u8; 4])) {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// The request's path below the base, decoded, without its first and last
/// `/`; `None` when it is malformed or climbs out of the root.
fn request_path(req: &Request) -> Option<String> {
    let decoded = super::http::percent_decode_strict(&req.path)?;
    let p = decoded.strip_prefix('/').unwrap_or(&decoded);
    let p = p.strip_suffix('/').unwrap_or(p);
    Some(p.to_owned())
}

fn to_live_uri(canonical: &str, base: &str) -> String {
    let rest = canonical.strip_prefix(CANONICAL_BASE).unwrap_or(canonical).trim_start_matches('/');
    format!("{base}{}", encode_href(rest))
}

fn parent_uri(uri: &str) -> Option<String> {
    if uri == CANONICAL_BASE || uri == format!("{CANONICAL_BASE}/") {
        return None;
    }
    match uri.rfind('/') {
        Some(i) if i > CANONICAL_BASE.len() - 1 => Some(uri[..i].to_owned()),
        _ => Some(CANONICAL_BASE.to_owned()),
    }
}

fn storage_uri(base: &str) -> String {
    format!("{base}{STORAGE_PATH}")
}

/// RFC 9110 negotiation: the offered type the `Accept` header rates highest,
/// a more specific range winning, ties to the order offered; the first when
/// there is no header; `None` when it accepts none.
pub fn negotiate<'o>(accept: Option<&str>, offered: &[&'o str]) -> Option<&'o str> {
    let accept = accept.filter(|a| !a.trim().is_empty());
    let Some(accept) = accept else { return offered.first().copied() };
    let mut ranges = Vec::new();
    for range in accept.split(',') {
        let mut parts = range.trim().split(';');
        let kind = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        if kind.is_empty() {
            continue;
        }
        let mut q = 1.0f64;
        for param in parts {
            let param = param.trim();
            if param.len() > 2 && (param.starts_with("q=") || param.starts_with("Q=")) {
                q = param[2..].trim().parse().unwrap_or(0.0);
            }
        }
        let specificity = if kind == "*/*" {
            0
        } else if kind.ends_with("/*") {
            1
        } else {
            2
        };
        ranges.push((kind, q, specificity));
    }
    let mut best = None;
    let mut best_q = 0.0;
    for &candidate in offered {
        let lower = candidate.to_ascii_lowercase();
        let mut q = 0.0;
        let mut matched = -1;
        for (kind, rq, specificity) in &ranges {
            let matches = *specificity == 0 || (*specificity == 1 && lower.starts_with(&kind[..kind.len() - 1])) || *kind == lower;
            if matches && *specificity > matched {
                matched = *specificity;
                q = *rq;
            }
        }
        if q > best_q {
            best_q = q;
            best = Some(candidate);
        }
    }
    best
}

/// Whether an `Accept` header asks for `media` in the LWS profile.
fn requests_lws_profile(accept: Option<&str>, media: &str) -> bool {
    let Some(accept) = accept else { return false };
    for range in accept.split(',') {
        let parts: Vec<&str> = range.trim().split(';').collect();
        if !parts[0].trim().eq_ignore_ascii_case(media) {
            continue;
        }
        let (mut profiled, mut excluded) = (false, false);
        for param in &parts[1..] {
            let Some((name, value)) = param.trim().split_once('=') else { continue };
            let mut value = value.trim();
            if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
                value = &value[1..value.len() - 1];
            }
            if name.trim().eq_ignore_ascii_case("profile") {
                profiled = value.split_whitespace().any(|v| v == LWS_CONTEXT);
            } else if name.trim().eq_ignore_ascii_case("q") {
                excluded = value.parse::<f64>().map_or(true, |q| q <= 0.0);
            }
        }
        if profiled && !excluded {
            return true;
        }
    }
    false
}

fn content_disposition(name: &str) -> String {
    let mut ascii = String::new();
    for c in name.chars() {
        if (c as u32) < 0x20 || (c as u32) > 0x7E {
            ascii.push('_');
            continue;
        }
        if c == '\\' || c == '"' {
            ascii.push('\\');
        }
        ascii.push(c);
    }
    let mut utf8 = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"._-".contains(&b) {
            utf8.push(b as char);
        } else {
            utf8.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{utf8}")
}

/// A request path under the root, or `None` when it would leave it - by
/// `..`, an absolute path, or a link inside that points outside.
pub fn resolve_within(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut resolved = root.to_owned();
    for part in rel.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            p if p.contains(':') => return None,
            p => resolved.push(super::names::file_name(p)),
        }
    }
    if resolved.exists() {
        let real = std::fs::canonicalize(&resolved).ok()?;
        let base = std::fs::canonicalize(root).ok()?;
        if !real.starts_with(base) {
            return None;
        }
    }
    Some(resolved)
}

/// One range of `bytes=`: `Some(Ok((start, end)))`, `Some(Err(()))` when it
/// cannot be satisfied, `None` when there is none to honour (absent,
/// malformed, several).
fn parse_range(header: Option<&str>, size: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = header?.strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start, end) = spec.trim().split_once('-')?;
    let (start, end) = (start.trim(), end.trim());
    if start.is_empty() {
        let suffix: u64 = end.parse().ok()?;
        if suffix == 0 || size == 0 {
            return Some(Err(()));
        }
        return Some(Ok((size.saturating_sub(suffix), size - 1)));
    }
    let start: u64 = start.parse().ok()?;
    if start >= size {
        return Some(Err(()));
    }
    let end: u64 = if end.is_empty() { size - 1 } else { end.parse().ok()? };
    if end < start {
        return None;
    }
    Some(Ok((start, end.min(size - 1))))
}

fn quoted_hex(digest: [u8; 32]) -> String {
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// A strong tag over a representation's bytes and media type.
fn content_etag(content_type: &str, body: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(content_type.to_ascii_lowercase().as_bytes());
    h.update(&[0]);
    h.update(body);
    quoted_hex(h.finish())
}

/// A container listing's tag for one of its media types.
fn representation_etag(listing: &str, content_type: &str) -> String {
    let mut h = Sha256::new();
    h.update(listing.as_bytes());
    h.update(&[0]);
    h.update(content_type.to_ascii_lowercase().as_bytes());
    quoted_hex(h.finish())
}

/// Milliseconds of an ISO instant (`2026-12-12T17:58:36.640Z`), its fraction past the millisecond dropped.
fn parse_instant(s: &str) -> Option<i64> {
    let s = s.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-');
    let (y, m, day) = (d.next()?.parse::<i64>().ok()?, d.next()?.parse::<u32>().ok()?, d.next()?.parse::<u32>().ok()?);
    let (hms, fraction) = time.split_once('.').unwrap_or((time, ""));
    let mut t = hms.split(':');
    let (h, mi, se) = (t.next()?.parse::<i64>().ok()?, t.next()?.parse::<i64>().ok()?, t.next()?.parse::<i64>().ok()?);
    let ms: i64 = if fraction.is_empty() {
        0
    } else {
        let digits: String = fraction.chars().chain(std::iter::repeat('0')).take(3).collect();
        digits.parse().ok()?
    };
    Some((super::http::days_from_civil(y, m, day) * 86_400 + h * 3600 + mi * 60 + se) * 1000 + ms)
}

/// An RFC 9457 problem: the shape of every error the storage raises.
pub fn problem(req: &Request, status: u16, detail: Option<&str>) -> Response {
    let _ = req;
    let mut m = Map::new();
    m.insert("type".into(), json!("about:blank"));
    m.insert("title".into(), json!(super::http::reason(status)));
    m.insert("status".into(), json!(status));
    if let Some(d) = detail {
        m.insert("detail".into(), json!(d));
    }
    Response::new(status).bytes("application/problem+json", serde_json::to_vec(&Value::Object(m)).expect("JSON"))
}

fn with_headers(mut response: Response, headers: &[(String, String)]) -> Response {
    let mut all = headers.to_vec();
    all.append(&mut response.headers);
    response.headers = all;
    response
}

/// Sets a response's validators and evaluates the request's conditions
/// (RFC 9110 §13.2.2): the response that answers it, if they do.
fn preconditions(req: &Request, headers: &mut Vec<(String, String)>, etag: &str, last_modified: i64) -> Option<Response> {
    headers.push(("ETag".into(), etag.to_owned()));
    headers.push(("Last-Modified".into(), http_date_millis(last_modified)));
    headers.push(("Cache-Control".into(), "no-cache".into()));
    let if_match: Vec<&str> = req.header_values("If-Match").collect();
    if !if_match.is_empty() {
        let matches = if_match.iter().flat_map(|v| v.split(',')).map(str::trim).any(|t| t == "*" || (!t.starts_with("W/") && t == etag));
        if !matches {
            return Some(with_headers(problem(req, 412, Some("If-Match names no current representation")), headers));
        }
    } else if let Some(since) = req.header("If-Unmodified-Since").and_then(parse_http_date)
        && last_modified / 1000 > since / 1000
    {
        return Some(with_headers(problem(req, 412, Some("Modified since If-Unmodified-Since")), headers));
    }
    let if_none_match: Vec<&str> = req.header_values("If-None-Match").collect();
    let current = if !if_none_match.is_empty() {
        let strong = etag.strip_prefix("W/").unwrap_or(etag);
        if_none_match
            .iter()
            .flat_map(|v| v.split(','))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .any(|t| t == "*" || t.strip_prefix("W/").unwrap_or(t) == strong)
    } else {
        req.header("If-Modified-Since").and_then(parse_http_date).is_some_and(|since| last_modified / 1000 <= since / 1000)
    };
    if current {
        let mut r = Response::new(304);
        r.headers = headers.clone();
        return Some(r);
    }
    None
}

/// A container's listing for one snapshot: items sorted, its tag and time computed once.
pub struct ContainerView {
    items: Vec<String>,
    etag: String,
    last_modified: i64,
}

/// What the listing reports of a data resource: from its file when there is one.
struct LiveItem {
    size: Option<u64>,
    modified: Option<String>,
}

/// One request, with what it needs of the server.
struct Ctx<'s> {
    state: &'s State,
    model: Arc<Model>,
    root: Option<&'s Path>,
}

impl Ctx<'_> {
    /// The resource `uri`, if the snapshot has it - after a scan, if its file
    /// is on disk and the snapshot does not list it.
    fn lookup(&mut self, uri: &str) -> bool {
        if self.model.contains(uri) {
            return true;
        }
        if let (Some(refresher), Some(root)) = (self.state.refresher(), self.root)
            && let Some(rel) = uri.strip_prefix(CANONICAL_BASE)
            && let Some(file) = resolve_within(root, rel.trim_start_matches('/'))
            && file.exists()
        {
            // Known under its own name, it is not what `uri` says: a slash too many, say.
            let own = meta::http_uri(root, &file);
            refresher.refresh_on_demand(&file, |m| m.contains(uri) || m.contains(&own));
            self.model = refresher.current();
            return self.model.contains(uri);
        }
        false
    }

    fn live_item(&self, uri: &str) -> LiveItem {
        let mut size = self.model.text(uri, SIZE).and_then(|s| s.parse().ok());
        let mut modified = self.model.text(uri, MODIFIED);
        if let (Some(root), Some(rel)) = (self.root, uri.strip_prefix(CANONICAL_BASE))
            && !self.model.is_container(uri)
            && let Some(resource) = resolve_within(root, rel.trim_start_matches('/'))
        {
            let store = resource.is_dir() && meta::is_store(&resource);
            let file = if store { resource.join("zarr.json") } else { resource.clone() };
            if let Some(m) = std::fs::metadata(&file).ok().filter(|m| m.is_file()) {
                let live = meta::iso_instant(m.modified().unwrap_or(std::time::UNIX_EPOCH));
                // A scan reads a link itself, not what it leads to: it would find no change.
                if (size != Some(m.len()) || modified.as_deref() != Some(live.as_str()))
                    && !resource.is_symlink()
                    && let Some(r) = self.state.refresher()
                {
                    r.refresh_on_demand(&resource, |now| {
                        now.text(uri, SIZE).as_deref() == Some(m.len().to_string().as_str())
                            && now.text(uri, MODIFIED).as_deref() == Some(live.as_str())
                    });
                }
                size = Some(m.len());
                modified = Some(live);
            }
        }
        LiveItem { size, modified }
    }

    fn view(&self, uri: &str) -> Arc<ContainerView> {
        let key = (self.model.generation, uri.to_owned());
        let mut views = self.state.views.lock().unwrap_or_else(|e| e.into_inner());
        views.retain(|(g, _), _| *g == self.model.generation);
        if let Some(v) = views.get(&key) {
            return v.clone();
        }
        let items = self.model.items(uri);
        let mut h = Sha256::new();
        h.update(uri.as_bytes());
        h.update(PAGE_SIZE.to_string().as_bytes());
        h.update(items.len().to_string().as_bytes());
        if let Some(m) = self.model.text(uri, MODIFIED) {
            h.update(m.as_bytes());
        }
        let mut best = self.model.text(uri, MODIFIED).and_then(|m| parse_instant(&m)).unwrap_or(-1);
        for it in &items {
            h.update(it.as_bytes());
            if let Some(m) = self.model.text(it, MODIFIED) {
                h.update(m.as_bytes());
                best = best.max(parse_instant(&m).unwrap_or(-1));
            }
            // A listing says each file's media type: one typed anew is another listing.
            if let Some(f) = self.model.text(it, FORMAT) {
                h.update(f.as_bytes());
            }
        }
        let view = Arc::new(ContainerView {
            items,
            etag: quoted_hex(h.finish()),
            last_modified: if best > 0 { best } else { self.state.init_time },
        });
        views.insert(key, view.clone());
        view
    }

    fn last_modified_of(&self, modified: Option<&str>) -> i64 {
        modified.and_then(parse_instant).filter(|&m| m > 0).unwrap_or(self.state.init_time)
    }
}

fn common_links(headers: &mut Vec<(String, String)>, base: &str, uri: &str, container: bool) {
    headers.push(("Link".into(), format!("<{}.meta>; rel=\"linkset\"; type=\"{LINKSET_JSON}\"", to_live_uri(uri, base))));
    headers.push(("Link".into(), format!("<{}>; rel=\"{LWS}storage\"", storage_uri(base))));
    let kind = if container { "Container" } else { "DataResource" };
    headers.push(("Link".into(), format!("<{LWS}{kind}>; rel=\"type\"")));
    if let Some(up) = parent_uri(uri) {
        headers.push(("Link".into(), format!("<{}>; rel=\"up\"", to_live_uri(&up, base))));
    }
}

fn linkset_json(anchor: &str, kind: &str, up: Option<&str>, linkset: &str, storage: &str) -> Vec<u8> {
    let mut link = Map::new();
    link.insert("anchor".into(), json!(anchor));
    link.insert("type".into(), json!([{ "href": kind }]));
    if let Some(up) = up {
        link.insert("up".into(), json!([{ "href": up }]));
    }
    link.insert("linkset".into(), json!([{ "href": linkset, "type": LINKSET_JSON }]));
    link.insert(format!("{LWS}storage"), json!([{ "href": storage }]));
    serde_json::to_vec(&json!({ "linkset": [Value::Object(link)] })).expect("JSON")
}

fn description_json(base: &str) -> Vec<u8> {
    let doc = json!({
        "@context": [CID_CONTEXT, LWS_CONTEXT],
        "id": storage_uri(base),
        "type": "Storage",
        "service": [
            { "type": "StorageRoot", "serviceEndpoint": base },
            { "type": SPARQL_SERVICE_TYPE, "serviceEndpoint": format!("{base}rdf") }
        ]
    });
    serde_json::to_vec(&doc).expect("JSON")
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Answers a request to the storage.
pub fn serve(state: &State, req: &Request, ex: &mut Exchange<'_>) -> io::Result<()> {
    let model = state.model().unwrap_or_else(|| Arc::new(Model::empty()));
    let root = state.storage_root();
    let mut ctx = Ctx { state, model, root };
    match req.method.as_str() {
        "GET" | "HEAD" => get(&mut ctx, req, ex),
        "POST" => post(&mut ctx, req, ex),
        "OPTIONS" => {
            let allow = allow_for(&mut ctx, req);
            ex.send(Response::new(200).header("Allow", allow))
        }
        "PUT" | "DELETE" | "PATCH" | "TRACE" => method_not_allowed(&mut ctx, req, ex),
        other => ex.send(Response::error(501, &format!("Method {other} is not implemented by this servlet for this URI"))),
    }
}

fn method_not_allowed(ctx: &mut Ctx<'_>, req: &Request, ex: &mut Exchange<'_>) -> io::Result<()> {
    let allow = allow_for(ctx, req);
    let detail = format!("This storage is read-only; {} is not supported", req.method);
    ex.send(with_headers(
        problem(req, 405, Some(&detail)),
        &[("X-Content-Type-Options".into(), "nosniff".into()), ("Allow".into(), allow.into())],
    ))
}

fn allow_for(ctx: &mut Ctx<'_>, req: &Request) -> &'static str {
    if let (Some(path), Some(root)) = (request_path(req), ctx.root) {
        let rel = strip_alias(&path).to_owned();
        if resolve_within(root, &rel).is_some_and(|f| meta::is_store(&f)) && ctx.lookup(&resource_uri_of(&rel)) {
            return ALLOW_QUERYABLE;
        }
    }
    ALLOW_READ
}

/// The file of a Zarr store's key a request names, in a store the listing has.
fn zarr_key(ctx: &mut Ctx<'_>, path: &str) -> Option<PathBuf> {
    let root = ctx.root?;
    let segments: Vec<&str> = path.split('/').collect();
    for i in 0..segments.len().saturating_sub(1) {
        if !segments[i].to_ascii_lowercase().ends_with(".zarr") {
            continue;
        }
        let store = segments[..=i].join("/");
        let key = segments[i + 1..].join("/");
        if !is_zarr_key(&key) {
            return None;
        }
        let store_dir = resolve_within(root, &store)?;
        if !meta::is_store(&store_dir) || !ctx.lookup(&resource_uri_of(&store)) {
            return None;
        }
        let file = resolve_within(root, path)?;
        return file.is_file().then_some(file);
    }
    None
}

/// `(?:[^/]+/)*zarr\.json|(?:[^/]+/)+c(?:/\d+)+`: a node's document, or a chunk.
fn is_zarr_key(key: &str) -> bool {
    let parts: Vec<&str> = key.split('/').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return false;
    }
    if parts.last() == Some(&"zarr.json") {
        return true;
    }
    match parts.iter().position(|p| *p == "c") {
        Some(_) => {
            // Some c, at index >= 1, followed by one or more digit segments to the end.
            (1..parts.len())
                .any(|i| parts[i] == "c" && i + 1 < parts.len() && parts[i + 1..].iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())))
        }
        None => false,
    }
}

fn get(ctx: &mut Ctx<'_>, req: &Request, ex: &mut Exchange<'_>) -> io::Result<()> {
    let base = live_base(req, ctx.state.base.as_deref());
    let mut headers: Vec<(String, String)> = vec![("X-Content-Type-Options".into(), "nosniff".into())];
    let Some(path) = request_path(req) else {
        // The container refuses such a URI before the storage sees it.
        return ex.send(service::send_error_at(req, 400, "Bad Request", "/badMessage"));
    };
    // A stored entry named "<x>.meta" is that entry; otherwise it is <x>'s linkset.
    if path.ends_with(".meta") && !ctx.lookup(&resource_uri_of(strip_alias(&path))) {
        let base_path = strip_alias(&path[..path.len() - 5]).to_owned();
        if base_path == STORAGE_PATH {
            return storage_linkset(ctx, req, ex, &base, headers);
        }
        return linkset(ctx, req, ex, &base, &resource_uri_of(&base_path), headers);
    }
    if path == STORAGE_PATH {
        return storage_description(ctx, req, ex, &base, headers);
    }
    let path = strip_alias(&path).to_owned();
    if let Some(file) = zarr_key(ctx, &path) {
        let media = if file.file_name().is_some_and(|n| n == "zarr.json") { ZARR_STORE_MEDIA_TYPE } else { "application/octet-stream" };
        return serve_bytes(req, ex, &file, media, headers);
    }
    let uri = resource_uri_of(&path);
    if !ctx.lookup(&uri) {
        return ex.send(with_headers(problem(req, 404, Some("No resource at this URI")), &headers));
    }
    let local = ctx.root.and_then(|root| resolve_within(root, &path));
    if let Some(file) = local.as_ref().filter(|f| meta::is_store(f))
        && service::is_sparql_request(req)
    {
        return service::query_store(ctx.state, req, ex, file, &format!("{base}{}", encode_href(&path)), &headers);
    }
    let container = ctx.model.is_container(&uri);
    common_links(&mut headers, &base, &uri, container);
    headers.push(("Vary".into(), "Accept".into()));
    let format_param = req.param("format").map(|f| f.to_ascii_lowercase());
    let force_turtle = format_param.as_deref() == Some("turtle");
    let force_jsonld = format_param.as_deref() == Some("jsonld");
    let accept = req.header("Accept");
    let chosen = if force_turtle {
        Some("text/turtle")
    } else if force_jsonld {
        Some("application/ld+json")
    } else {
        negotiate(accept, &CONTAINER_TYPES)
    };
    if container {
        return container_get(ctx, req, ex, &base, &path, &uri, chosen, force_turtle || force_jsonld, headers);
    }
    if force_turtle || force_jsonld {
        let mut triples = Vec::new();
        let live = to_live_uri(&uri, &base);
        for (p, o) in ctx.model.properties(&uri) {
            if let Some(o) = exposable(o, &base) {
                triples.push((Term::iri(live.as_str()), p.clone(), o));
            }
        }
        let (content_type, body) = if force_turtle {
            let mut out = Vec::new();
            rdfwrite::write_turtle(&mut out, &[], &mut triples.into_iter().map(Ok))?;
            ("text/turtle", out)
        } else {
            // The reference's: a default model of the triples, no prefixes, written as JSON-LD.
            let mut out = Vec::new();
            crate::export::write_graph_jsonld(&triples, &[], &mut out).map_err(io::Error::other)?;
            ("application/ld+json", out)
        };
        let lm = ctx.last_modified_of(ctx.live_item(&uri).modified.as_deref());
        if let Some(r) = preconditions(req, &mut headers, &content_etag(content_type, &body), lm) {
            return ex.send(r);
        }
        return ex.send(with_headers(Response::new(200).bytes(content_type, body), &headers));
    }
    let Some(root) = ctx.root else {
        return ex.send(with_headers(problem(req, 500, Some("No storage root is configured")), &headers));
    };
    let Some(mut file) = resolve_within(root, &path) else {
        return ex.send(with_headers(problem(req, 403, None), &headers));
    };
    if file.is_dir() && meta::is_store(&file) {
        // A Zarr store is a directory: a GET of it is the document it is opened from.
        file = file.join("zarr.json");
    }
    if !file.exists() || file.is_dir() {
        return ex.send(with_headers(problem(req, 404, Some("No resource at this URI")), &headers));
    }
    let media = ctx
        .model
        .text(&uri, FORMAT)
        .filter(|m| !m.trim().is_empty())
        .or_else(|| meta::probe_content_type(&file.file_name().unwrap_or_default().to_string_lossy()).map(str::to_owned))
        .unwrap_or_else(|| "application/octet-stream".into());
    serve_bytes(req, ex, &file, &media, headers)
}

/// An object as a client may see it: a server path withheld, a canonical IRI on the live base.
fn exposable(o: &Term, base: &str) -> Option<Term> {
    match o {
        Term::Iri(i) if i.starts_with("file:") => None,
        Term::Iri(i) if i.starts_with(CANONICAL_BASE) => Some(Term::iri(to_live_uri(i, base))),
        other => Some(other.clone()),
    }
}

#[allow(clippy::too_many_arguments)]
fn container_get(
    ctx: &mut Ctx<'_>,
    req: &Request,
    ex: &mut Exchange<'_>,
    base: &str,
    path: &str,
    uri: &str,
    chosen: Option<&'static str>,
    forced: bool,
    mut headers: Vec<(String, String)>,
) -> io::Result<()> {
    let Some(chosen) = chosen else {
        return ex.send(with_headers(
            problem(
                req,
                406,
                Some("A container is available as application/lws+json, application/ld+json, application/json, text/turtle or text/html"),
            ),
            &headers,
        ));
    };
    let accept = req.header("Accept");
    let profile = !forced && ["application/ld+json", "text/turtle"].contains(&chosen) && requests_lws_profile(accept, chosen);
    let content_type = if profile { format!("{chosen}; profile=\"{LWS_CONTEXT}\"") } else { chosen.to_owned() };
    let view = ctx.view(uri);
    let total = view.items.len();
    let mut page = 1usize;
    let mut paginated = total > PAGE_SIZE;
    if let Some(asked) = req.param("page") {
        match asked.trim().parse::<i64>() {
            Ok(p) if p >= 1 => page = usize::try_from(p).unwrap_or(usize::MAX),
            Ok(_) => return ex.send(with_headers(problem(req, 400, Some("'page' must be >= 1")), &headers)),
            Err(_) => return ex.send(with_headers(problem(req, 400, Some(&format!("Invalid 'page' parameter: {asked}"))), &headers)),
        }
        paginated = true;
        let start = (page as u64 - 1).saturating_mul(PAGE_SIZE as u64);
        if (start >= total as u64 && total > 0) || (total == 0 && page > 1) {
            return ex.send(with_headers(problem(req, 404, Some(&format!("The container has no page {page}"))), &headers));
        }
    }
    let mut page_items: &[String] = &view.items;
    let mut nav: [Option<String>; 4] = [None, None, None, None];
    let pages = total.div_ceil(PAGE_SIZE).max(1);
    if paginated {
        let start = ((page - 1) * PAGE_SIZE).min(total);
        page_items = &view.items[start..(start + PAGE_SIZE).min(total)];
        let page_uri = |n: usize| format!("{base}{}?page={n}", encode_href(path));
        nav[0] = Some(page_uri(1));
        nav[1] = Some(page_uri(pages));
        if page < pages {
            nav[2] = Some(page_uri(page + 1));
        }
        if page > 1 {
            nav[3] = Some(page_uri(page - 1));
        }
        for (rel, target) in ["first", "last", "next", "prev"].iter().zip(&nav) {
            if let Some(t) = target {
                headers.push(("Link".into(), format!("<{t}>; rel=\"{rel}\"")));
            }
        }
    }
    if let Some(r) = preconditions(req, &mut headers, &representation_etag(&view.etag, &content_type), view.last_modified) {
        return ex.send(r);
    }
    let live_self = to_live_uri(uri, base);
    if chosen == "text/html" {
        let safe_path = escape_html(&super::names::shown(path));
        let mut out = String::new();
        out.push_str(&format!("<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>LWS Storage – /{safe_path}</title>\n"));
        out.push_str(
            "<style>body{font-family:sans-serif;margin:40px} ul{list-style:none;padding:0} a{color:#0066cc}</style></head><body>\n",
        );
        out.push_str(&format!("<h1>Linked Web Storage: /{safe_path}</h1>\n<p>\n"));
        if let Some(up) = parent_uri(uri) {
            out.push_str(&format!("<a href=\"{}\">&#8679; Parent</a> | \n", escape_html(&to_live_uri(&up, base))));
        }
        out.push_str(&format!("<a href=\"{}\">Storage Description</a> | \n", escape_html(&storage_uri(base))));
        out.push_str("<a href=\"?format=turtle\">Turtle</a> | <a href=\"?format=jsonld\">JSON-LD</a> | \n");
        out.push_str("<a href=\"/sparql/index.html\" target=\"_blank\">SPARQL Endpoint</a></p><hr>\n");
        if page_items.is_empty() {
            out.push_str("<p><em>Empty container.</em></p>\n");
        } else {
            out.push_str("<ul>\n");
            for item in page_items {
                let mut name = item[CANONICAL_BASE.len()..].to_owned();
                if name.is_empty() {
                    name = "(root)".into();
                }
                let link = if name.starts_with('/') { name.clone() } else { format!("/{name}") };
                out.push_str(&format!(
                    "<li><a href=\"{}\">{}</a></li>\n",
                    escape_html(&encode_href(&link)),
                    escape_html(&super::names::shown(&name))
                ));
            }
            out.push_str("</ul>\n");
        }
        if paginated {
            out.push_str("<hr><p>\n");
            if page > 1 {
                out.push_str(&format!("<a href=\"?page={}\">&laquo; Prev</a> \n", page - 1));
            }
            out.push_str(&format!("Page {page} of {pages} ({total} items)\n"));
            if page < pages {
                out.push_str(&format!(" <a href=\"?page={}\">Next &raquo;</a>\n", page + 1));
            }
            out.push_str("</p>\n");
        }
        out.push_str("</body></html>\n");
        return ex.send(with_headers(Response::new(200).bytes("text/html;charset=utf-8", out.into_bytes()), &headers));
    }
    let listed: Vec<(String, bool, Option<String>, LiveItem)> = page_items
        .iter()
        .map(|it| {
            let is_container = ctx.model.is_container(it);
            let format = (!is_container).then(|| ctx.model.text(it, FORMAT).unwrap_or_else(|| "application/octet-stream".into()));
            (to_live_uri(it, base), is_container, format, ctx.live_item(it))
        })
        .collect();
    if chosen.ends_with("json") {
        let items: Vec<Value> = listed
            .iter()
            .map(|(id, c, format, live)| {
                let mut o = Map::new();
                o.insert("id".into(), json!(id));
                o.insert("type".into(), json!(if *c { "Container" } else { "DataResource" }));
                if let Some(f) = format {
                    o.insert("format".into(), json!(f));
                }
                if let Some(s) = live.size {
                    o.insert("size".into(), json!(s));
                }
                if let Some(m) = &live.modified {
                    o.insert("modified".into(), json!(m));
                }
                Value::Object(o)
            })
            .collect();
        let doc = json!({ "@context": LWS_CONTEXT, "id": live_self, "type": "Container", "totalItems": total, "items": items });
        return ex.send(with_headers(Response::new(200).bytes(&content_type, serde_json::to_vec(&doc).expect("JSON")), &headers));
    }
    // Turtle: in the LWS profile exactly what the JSON says; otherwise the model's statements, live.
    let iri = |s: &str| Term::iri(s);
    let typed = |v: String, dt: &str| Term::Literal(Literal::typed(v, format!("{XSD}{dt}")));
    let mut triples: Vec<Triple> = Vec::new();
    let me = iri(&live_self);
    let (prefixes, size_type) = if profile {
        triples.push((me.clone(), iri(RDF_TYPE), iri(&format!("{LWS}Container"))));
        triples.push((me.clone(), iri(&format!("{LWS}totalItems")), typed(total.to_string(), "integer")));
        let prefixes = vec![
            ("lws".to_owned(), LWS.to_owned()),
            ("dcterms".to_owned(), "http://purl.org/dc/terms/".to_owned()),
            ("schema".to_owned(), "https://schema.org/".to_owned()),
            ("xsd".to_owned(), XSD.to_owned()),
        ];
        (prefixes, "long")
    } else {
        for (p, o) in ctx.model.properties(uri) {
            if p.as_iri() == Some(&format!("{LWS}items")) {
                continue;
            }
            if let Some(o) = exposable(o, base) {
                triples.push((me.clone(), p.clone(), o));
            }
        }
        for (local, target) in ["first", "last", "next", "prev"].iter().zip(&nav) {
            if let Some(t) = target {
                triples.push((me.clone(), iri(&format!("{AS}{local}")), iri(t)));
            }
        }
        (Vec::new(), "integer")
    };
    for (id, _, _, _) in &listed {
        triples.push((me.clone(), iri(&format!("{LWS}items")), iri(id)));
    }
    for ((id, c, format, live), canonical) in listed.iter().zip(page_items) {
        let it = iri(id);
        if profile {
            triples.push((it.clone(), iri(RDF_TYPE), iri(&format!("{LWS}{}", if *c { "Container" } else { "DataResource" }))));
            if let Some(f) = format {
                triples.push((it.clone(), iri(FORMAT), Term::Literal(Literal::simple(f.as_str()))));
            }
        } else {
            for (p, o) in ctx.model.properties(canonical) {
                if p.as_iri() == Some(SIZE) || p.as_iri() == Some(MODIFIED) {
                    continue;
                }
                if let Some(o) = exposable(o, base) {
                    triples.push((it.clone(), p.clone(), o));
                }
            }
        }
        if let Some(s) = live.size {
            triples.push((it.clone(), iri(SIZE), typed(s.to_string(), size_type)));
        }
        if let Some(m) = &live.modified {
            triples.push((it.clone(), iri(MODIFIED), typed(m.clone(), "dateTime")));
        }
    }
    let mut out = Vec::new();
    rdfwrite::write_turtle(&mut out, &prefixes, &mut triples.into_iter().map(Ok))?;
    ex.send(with_headers(Response::new(200).bytes(&content_type, out), &headers))
}

fn linkset(
    ctx: &mut Ctx<'_>,
    req: &Request,
    ex: &mut Exchange<'_>,
    base: &str,
    uri: &str,
    mut headers: Vec<(String, String)>,
) -> io::Result<()> {
    if !ctx.lookup(uri) {
        return ex.send(with_headers(problem(req, 404, Some("No resource has this linkset")), &headers));
    }
    let container = ctx.model.is_container(uri);
    let anchor = to_live_uri(uri, base);
    let kind = format!("{LWS}{}", if container { "Container" } else { "DataResource" });
    let up = parent_uri(uri).map(|u| to_live_uri(&u, base));
    let body = linkset_json(&anchor, &kind, up.as_deref(), &format!("{anchor}.meta"), &storage_uri(base));
    headers.push(("Allow".into(), ALLOW_READ.into()));
    headers.push(("Link".into(), format!("<{}>; rel=\"{LWS}storage\"", storage_uri(base))));
    let modified = if container { ctx.model.text(uri, MODIFIED) } else { ctx.live_item(uri).modified };
    if let Some(r) = preconditions(req, &mut headers, &content_etag(LINKSET_JSON, &body), ctx.last_modified_of(modified.as_deref())) {
        return ex.send(r);
    }
    ex.send(with_headers(Response::new(200).bytes(LINKSET_JSON, body), &headers))
}

fn storage_description(
    ctx: &mut Ctx<'_>,
    req: &Request,
    ex: &mut Exchange<'_>,
    base: &str,
    mut headers: Vec<(String, String)>,
) -> io::Result<()> {
    if !ctx.lookup(CANONICAL_BASE) {
        return ex.send(with_headers(problem(req, 404, Some("No storage is served here")), &headers));
    }
    let content_type = negotiate(req.header("Accept"), &DESCRIPTION_TYPES).unwrap_or(LWS_CID);
    let body = description_json(base);
    headers.push(("Link".into(), format!("<{}>; rel=\"{LWS}storage\"", storage_uri(base))));
    headers.push(("Link".into(), format!("<{}.meta>; rel=\"linkset\"; type=\"{LINKSET_JSON}\"", storage_uri(base))));
    headers.push(("Link".into(), format!("<{LWS}Storage>; rel=\"type\"")));
    headers.push(("Vary".into(), "Accept".into()));
    if let Some(r) = preconditions(req, &mut headers, &content_etag(content_type, &body), ctx.state.init_time) {
        return ex.send(r);
    }
    ex.send(with_headers(Response::new(200).bytes(content_type, body), &headers))
}

fn storage_linkset(
    ctx: &mut Ctx<'_>,
    req: &Request,
    ex: &mut Exchange<'_>,
    base: &str,
    mut headers: Vec<(String, String)>,
) -> io::Result<()> {
    if !ctx.lookup(CANONICAL_BASE) {
        return ex.send(with_headers(problem(req, 404, Some("No storage is served here")), &headers));
    }
    let storage = storage_uri(base);
    let body = linkset_json(&storage, &format!("{LWS}Storage"), None, &format!("{storage}.meta"), &storage);
    headers.push(("Allow".into(), ALLOW_READ.into()));
    headers.push(("Link".into(), format!("<{storage}>; rel=\"{LWS}storage\"")));
    if let Some(r) = preconditions(req, &mut headers, &content_etag(LINKSET_JSON, &body), ctx.state.init_time) {
        return ex.send(r);
    }
    ex.send(with_headers(Response::new(200).bytes(LINKSET_JSON, body), &headers))
}

/// A file's bytes as `media`: whole, or the one range asked for, with the validators a reader by ranges pins.
fn serve_bytes(req: &Request, ex: &mut Exchange<'_>, path: &Path, media: &str, mut headers: Vec<(String, String)>) -> io::Result<()> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return ex.send(with_headers(problem(req, 404, Some("No resource at this URI")), &headers)),
    };
    let size = file.metadata()?.len();
    let mut last_modified = std::fs::metadata(path).and_then(|m| m.modified()).map(millis).unwrap_or(0);
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(size) != size {
        last_modified = millis(std::time::SystemTime::now());
    }
    let etag = format!("\"{size}-{last_modified}\"");
    headers.push(("Accept-Ranges".into(), "bytes".into()));
    if let Some(r) = preconditions(req, &mut headers, &etag, last_modified) {
        return ex.send(r);
    }
    headers.push(("Content-Type".into(), media.to_owned()));
    headers.push(("Content-Disposition".into(), content_disposition(&path.file_name().unwrap_or_default().to_string_lossy())));
    let mut range = if req.is_head() { None } else { parse_range(req.header("Range"), size) };
    if range.is_some() && req.header("If-Range").is_some_and(|v| v != etag) {
        range = None;
    }
    match range {
        Some(Err(())) => {
            headers.push(("Content-Range".into(), format!("bytes */{size}")));
            let mut r = Response::new(416);
            r.headers = headers;
            ex.send(r)
        }
        Some(Ok((start, end))) => {
            headers.push(("Content-Range".into(), format!("bytes {start}-{end}/{size}")));
            let mut r = Response::new(206);
            r.headers = headers;
            r.body = Body::File { file, start, len: end - start + 1 };
            ex.send(r)
        }
        None => {
            let mut r = Response::new(200);
            r.headers = headers;
            r.body = Body::File { file, start: 0, len: size };
            ex.send(r)
        }
    }
}

fn post(ctx: &mut Ctx<'_>, req: &Request, ex: &mut Exchange<'_>) -> io::Result<()> {
    let base = live_base(req, ctx.state.base.as_deref());
    let headers: Vec<(String, String)> = vec![("X-Content-Type-Options".into(), "nosniff".into())];
    let Some(path) = request_path(req) else {
        return ex.send(service::send_error_at(req, 400, "Bad Request", "/badMessage"));
    };
    let path = strip_alias(&path).to_owned();
    if zarr_key(ctx, &path).is_some() {
        return method_not_allowed(ctx, req, ex);
    }
    let uri = resource_uri_of(&path);
    if !ctx.lookup(&uri) {
        return ex.send(with_headers(problem(req, 404, Some("No resource at this URI")), &headers));
    }
    let local = if ctx.model.is_container(&uri) { None } else { ctx.root.and_then(|root| resolve_within(root, &path)) };
    let Some(file) = local.filter(|f| meta::is_store(f)) else {
        return method_not_allowed(ctx, req, ex);
    };
    if service::is_sparql_request(req) {
        return service::query_store(ctx.state, req, ex, &file, &format!("{base}{}", encode_href(&path)), &headers);
    }
    let mut headers = headers;
    headers.push(("Allow".into(), ALLOW_QUERYABLE.into()));
    if req.is_form() {
        ex.send(with_headers(problem(req, 400, Some("No SPARQL query provided")), &headers))
    } else {
        ex.send(with_headers(
            problem(
                req,
                415,
                Some("A store takes a SPARQL query: application/sparql-query, or application/x-www-form-urlencoded with a query parameter"),
            ),
            &headers,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiation_weighs_and_breaks_ties_by_offer() {
        let offered = &CONTAINER_TYPES;
        assert_eq!(negotiate(None, offered), Some("text/html"));
        assert_eq!(negotiate(Some("*/*"), offered), Some("text/html"));
        assert_eq!(negotiate(Some("application/json"), offered), Some("application/json"));
        assert_eq!(negotiate(Some("application/ld+json;q=0.5, application/json"), offered), Some("application/json"));
        assert_eq!(negotiate(Some("text/*;q=0.5, application/lws+json"), offered), Some(LWS_JSON));
        assert_eq!(negotiate(Some("image/png"), offered), None);
        assert_eq!(negotiate(Some("text/html;q=0"), offered), None);
    }

    #[test]
    fn a_base_is_the_requests_or_its_proxys() {
        let base = |headers: &str| {
            let request = http::parse_request(format!("GET / HTTP/1.1\r\n{headers}\r\n").as_bytes()).unwrap();
            requested_base(&request)
        };
        for (headers, expected) in [
            ("Host: h\r\n", "http://h/"),
            ("Host: h:80\r\n", "http://h/"),
            ("Host: h:0080\r\n", "http://h/"),
            ("Host: [::1]:81\r\n", "http://[::1]:81/"),
            ("Host: h:81\r\nX-Forwarded-Host: g\r\n", "http://g/"),
            ("Host: h\r\nX-Forwarded-Host: g:82, i\r\nX-Forwarded-Proto: HTTPS, http\r\n", "https://g:82/"),
            ("Host: h:81\r\nX-Forwarded-Proto: https\r\nX-Forwarded-Port: 443\r\n", "https://h/"),
            ("Host: h:81\r\nForwarded: for=1.2.3.4\r\n", "http://h:81/"),
            ("Host: h:81\r\nForwarded: proto=https; host=g, host=i\r\n", "https://g:81/"),
            ("Host: h:81\r\nForwarded: host=\"g:82\"\r\nX-Forwarded-Host: i\r\n", "http://g:82/"),
            // What is empty says nothing.
            ("Host: h:81\r\nForwarded: host=;proto=\"\"\r\n", "http://h:81/"),
            ("Host: h:81\r\nX-Forwarded-Host:\r\nX-Forwarded-Port:\r\nX-Forwarded-Proto:\r\n", "http://h:81/"),
        ] {
            assert_eq!(base(headers).as_deref(), Some(expected), "{headers:?}");
        }
        for headers in [
            "X-Forwarded-Host: a b<>",
            "X-Forwarded-Host: u@g",
            "X-Forwarded-Host: g/x",
            "X-Forwarded-Port: x",
            "X-Forwarded-Port: 0",
            "X-Forwarded-Port: 70000",
            "X-Forwarded-Proto: a b",
            "X-Forwarded-Proto: 1",
            "Forwarded: host=\"g:x\"",
            "Forwarded: proto=<",
        ] {
            assert_eq!(base(&format!("Host: h\r\n{headers}\r\n")), None, "{headers}");
        }
    }

    #[test]
    fn profiles_ranges_and_names() {
        assert!(requests_lws_profile(Some("text/turtle;profile=\"https://www.w3.org/ns/lws/v1\""), "text/turtle"));
        assert!(!requests_lws_profile(Some("text/turtle;profile=\"https://www.w3.org/ns/lws/v1\";q=0"), "text/turtle"));
        assert_eq!(parse_range(Some("bytes=0-9"), 100), Some(Ok((0, 9))));
        assert_eq!(parse_range(Some("bytes=-10"), 100), Some(Ok((90, 99))));
        assert_eq!(parse_range(Some("bytes=95-"), 100), Some(Ok((95, 99))));
        assert_eq!(parse_range(Some("bytes=100-"), 100), Some(Err(())));
        assert_eq!(parse_range(Some("bytes=0-1,3-4"), 100), None);
        assert_eq!(encode_href("my slides/a#b?.ttl"), "my%20slides/a%23b%3F.ttl");
        assert_eq!(encode_href("é"), "%C3%A9");
        assert_eq!(content_disposition("a \"b\".ttl"), "attachment; filename=\"a \\\"b\\\".ttl\"; filename*=UTF-8''a%20%22b%22.ttl");
        assert!(is_zarr_key("zarr.json") && is_zarr_key("a/zarr.json") && is_zarr_key("a/c/0/1"));
        assert!(!is_zarr_key("c/0") && !is_zarr_key("a/c") && !is_zarr_key("a/x"));
        assert_eq!(parse_instant("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(parent_uri(&format!("{CANONICAL_BASE}/a/b")).as_deref(), Some(&*format!("{CANONICAL_BASE}/a")));
        assert_eq!(parent_uri(&format!("{CANONICAL_BASE}/a")).as_deref(), Some(CANONICAL_BASE));
        assert_eq!(parent_uri(CANONICAL_BASE), None);
    }
}
