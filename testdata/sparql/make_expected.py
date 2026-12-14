"""Record the reference's answers to a set of SPARQL queries.

    python make_expected.py <queries.rq> <endpoint query URL> [<answers.json>]

The endpoint is the reference's (`java -jar BeakGraph-0.20.0.jar -endpoint
<store> -port <n>`, URL http://localhost:<n>/rdf/query). Writes
<queries>.expected.json, or the file named third: one entry a query, in order - {"srj": ...} for the
results of SELECT and ASK (application/sparql-results+json), {"nt": "..."} for
CONSTRUCT and DESCRIBE (application/n-triples), {"error": "..."} when the
endpoint refused the query. See sq.rq for the format of a query set.
"""

import json
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

DIRECTIVE = re.compile(r'^#(known|reference-fails|default-graph-uri|named-graph-uri|base):\s*(.*)$')


def blocks(path):
    text = open(path, encoding='utf-8').read()
    return [b.strip('\n') for b in text.split('\n----\n') if b.strip()]


def directives(block):
    found = {}
    for line in block.splitlines():
        m = DIRECTIVE.match(line.strip())
        if m:
            found.setdefault(m.group(1), []).append(m.group(2).strip())
    return found


def is_graph(query):
    body = '\n'.join(l for l in query.splitlines() if not l.lstrip().startswith('#'))
    body = re.sub(r'(?is)^\s*((PREFIX\s+\S*\s*<[^>]*>|BASE\s*<[^>]*>)\s*)*', '', body)
    return re.match(r'(?i)(CONSTRUCT|DESCRIBE)\b', body) is not None


def answer(url, query, found):
    params = [('query', query)]
    params += [('default-graph-uri', g) for g in found.get('default-graph-uri', [])]
    params += [('named-graph-uri', g) for g in found.get('named-graph-uri', [])]
    graph = is_graph(query)
    accept = 'application/n-triples' if graph else 'application/sparql-results+json'
    request = urllib.request.Request(url, data=urllib.parse.urlencode(params).encode(),
                                     headers={'Accept': accept, 'Content-Type': 'application/x-www-form-urlencoded'})
    try:
        with urllib.request.urlopen(request, timeout=120) as r:
            body = r.read().decode('utf-8')
    except urllib.error.HTTPError as e:
        return {'error': f'HTTP {e.code}'}
    return {'nt': body} if graph else {'srj': json.loads(body)}


def main():
    path, url = sys.argv[1], sys.argv[2]
    entries = [answer(url, block, directives(block)) for block in blocks(path)]
    out = sys.argv[3] if len(sys.argv) > 3 else re.sub(r'\.rq$', '', path) + '.expected.json'
    with open(out, 'w', encoding='utf-8', newline='\n') as f:
        f.write('[\n' + ',\n'.join(json.dumps(e, ensure_ascii=False, separators=(',', ':')) for e in entries) + '\n]\n')
    print(f'{len(entries)} answers -> {out}')


if __name__ == '__main__':
    main()
