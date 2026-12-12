//! The query page at `/sparql/`: a form that asks `/rdf` and shows the answer.
//! The reference serves YASGUI there; this page is our own, and needs nothing
//! but the browser.

use std::io;

use super::http::{Exchange, Request, Response};

const PAGE: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>BeakGraph SPARQL</title>
<style>
body { font-family: sans-serif; margin: 2em; color: #222; }
textarea { width: 100%; height: 14em; font-family: monospace; font-size: 14px; }
table { border-collapse: collapse; margin-top: 1em; font-size: 14px; }
th, td { border: 1px solid #ccc; padding: 4px 8px; text-align: left; vertical-align: top; }
th { background: #f3f3f3; }
pre { background: #f7f7f7; padding: 1em; overflow: auto; }
#status { margin-left: 1em; color: #666; }
</style>
</head>
<body>
<h1>BeakGraph SPARQL</h1>
<form id="f">
<textarea id="q" spellcheck="false">SELECT ?s ?p ?o
WHERE { ?s ?p ?o }
LIMIT 25</textarea>
<p>
<label>Answer as
<select id="fmt">
<option value="application/sparql-results+json">table (JSON)</option>
<option value="application/sparql-results+xml">XML</option>
<option value="text/csv">CSV</option>
<option value="text/tab-separated-values">TSV</option>
<option value="text/turtle">Turtle (CONSTRUCT, DESCRIBE)</option>
<option value="application/n-triples">N-Triples (CONSTRUCT, DESCRIBE)</option>
</select></label>
<button type="submit">Run</button><span id="status"></span>
</p>
</form>
<div id="out"></div>
<script>
const form = document.getElementById('f');
const out = document.getElementById('out');
const status = document.getElementById('status');
function cell(term) {
  if (!term) return '';
  if (term.type === 'uri') return '<' + term.value + '>';
  if (term.type === 'bnode') return '_:' + term.value;
  if (term.type === 'literal') {
    let s = JSON.stringify(term.value);
    if (term['xml:lang']) s += '@' + term['xml:lang'];
    else if (term.datatype && term.datatype !== 'http://www.w3.org/2001/XMLSchema#string') s += '^^<' + term.datatype + '>';
    return s;
  }
  return JSON.stringify(term.value);
}
form.addEventListener('submit', async (e) => {
  e.preventDefault();
  const accept = document.getElementById('fmt').value;
  status.textContent = 'running...';
  out.textContent = '';
  const started = performance.now();
  try {
    const r = await fetch('../rdf', {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded', 'Accept': accept },
      body: 'query=' + encodeURIComponent(document.getElementById('q').value)
    });
    const text = await r.text();
    const ms = Math.round(performance.now() - started);
    const type = r.headers.get('Content-Type') || '';
    if (r.ok && type.includes('sparql-results+json')) {
      const data = JSON.parse(text);
      if ('boolean' in data) {
        out.innerHTML = '<pre></pre>';
        out.firstChild.textContent = String(data.boolean);
      } else {
        const table = document.createElement('table');
        const head = table.insertRow();
        for (const v of data.head.vars) { const th = document.createElement('th'); th.textContent = '?' + v; head.appendChild(th); }
        for (const b of data.results.bindings) {
          const row = table.insertRow();
          for (const v of data.head.vars) row.insertCell().textContent = cell(b[v]);
        }
        out.appendChild(table);
        status.textContent = data.results.bindings.length + ' rows, ' + ms + ' ms';
        return;
      }
    } else {
      out.innerHTML = '<pre></pre>';
      out.firstChild.textContent = text;
    }
    status.textContent = r.status + ' ' + r.statusText + ', ' + ms + ' ms';
  } catch (err) {
    status.textContent = String(err);
  }
});
</script>
</body>
</html>
"#;

/// Answers a request under `/sparql`.
pub fn serve(req: &Request, ex: &mut Exchange<'_>) -> io::Result<()> {
    if req.method != "GET" && req.method != "HEAD" {
        return ex.send(super::service::send_error(req, 405, &format!("HTTP method {} is not supported by this URL", req.method)));
    }
    match req.path.as_str() {
        // The page's links are relative: it is served as a directory.
        "/sparql" => ex.send(Response::new(302).header("Location", "/sparql/")),
        "/sparql/" | "/sparql/index.html" => ex.send(Response::new(200).bytes("text/html", PAGE.as_bytes().to_vec())),
        _ => ex.send(super::service::send_error(req, 404, "Not Found")),
    }
}
