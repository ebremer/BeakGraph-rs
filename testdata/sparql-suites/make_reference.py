"""Record the reference endpoint's answers to the W3C SPARQL suites' queries.

    python make_reference.py <corpus.json> <endpoint URL> [<reference.json>]

<corpus.json> is what `tests/sparql_suites.rs` writes with
BEAKGRAPH_SUITE_DUMP=<dir>: for each query evaluation test, its key, the
store its dataset was converted to, and the query, with the base it is read
against. <endpoint URL> is the reference serving the converted stores as a
directory (`java -jar BeakGraph-0.20.0.jar -endpoint <dir>/ref -port <n>`,
URL http://localhost:<n>/): each store answers SPARQL at its own URL. Writes
reference.json (or the path given): for each test, {"srj": ...} for SELECT and
ASK (application/sparql-results+json), {"nt": "..."} for CONSTRUCT and DESCRIBE
(application/n-triples), {"error": "..."} when the endpoint refused the query
or has no store for the test (its dataset the reference could not read).
"""

import json
import sys
import urllib.error
import urllib.parse
import urllib.request


def answer(url, entry):
    graph = entry['form'] in ('construct', 'describe')
    accept = 'application/n-triples' if graph else 'application/sparql-results+json'
    data = urllib.parse.urlencode({'query': entry['query']}).encode('utf-8')
    request = urllib.request.Request(url.rstrip('/') + '/' + entry['store'], data=data,
                                     headers={'Accept': accept, 'Content-Type': 'application/x-www-form-urlencoded'})
    try:
        with urllib.request.urlopen(request, timeout=120) as r:
            body = r.read().decode('utf-8')
    except urllib.error.HTTPError as e:
        return {'error': f'HTTP {e.code}'}
    if graph:
        return {'nt': body}
    try:
        return {'srj': json.loads(body)}
    except ValueError:
        return {'error': 'not SPARQL JSON results: ' + body[:200]}


def main():
    corpus, url = sys.argv[1], sys.argv[2]
    out = sys.argv[3] if len(sys.argv) > 3 else 'reference.json'
    entries = json.load(open(corpus, encoding='utf-8'))
    answers = {e['key']: answer(url, e) for e in entries}
    with open(out, 'w', encoding='utf-8', newline='\n') as f:
        f.write('{\n' + ',\n'.join(json.dumps(k, ensure_ascii=False) + ':' + json.dumps(v, ensure_ascii=False, separators=(',', ':'))
                                   for k, v in sorted(answers.items())) + '\n}\n')
    errors = sum('error' in a for a in answers.values())
    print(f'{len(answers)} answers ({errors} errors) -> {out}')


if __name__ == '__main__':
    main()
