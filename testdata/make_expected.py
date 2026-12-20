"""Records what the reference did with each document of a tree of test sources.

    python make_expected.py [-off] <tree> <run> [<run> ...]

<tree> is a directory of this repository's test data (suites/, probes/); each <run> a
directory where the reference converted a copy of some of it:

    <run>/suite or <run>/src   the sources, in the tree's layout
    <run>/ref.log              the output of  java -jar BeakGraph.jar -rdfarray true -src <sources> -dest <run>/ref
    <run>/ref/**/*.nq          then            java -jar BeakGraph.jar -src <run>/ref -export NQ
                                                   -base http://example.org/base/doc.ttl

Writes <tree>/expected.txt: for every source of the tree, in the order of their paths,

    ### <path> STORE        and the lines of the reference's export of the store it built
    ### <path> REJECTED     the conversion failed
    ### <path> SKIPPED      an empty file: passed over

With -off, for runs with rdf-array off (-rdfarray false, the reference's default), writes
<tree>/expected-off.txt: only the sources the reference treated otherwise than expected.txt says.
"""
import os, sys

off = sys.argv[1] == '-off'
tree, runs = sys.argv[1 + off], sys.argv[2 + off:]
NOT_SOURCES = ('README.md', 'LICENSE.md', 'expected.txt', 'expected-off.txt')

results = {}
for run in runs:
    sources = next(d for d in ('suite', 'src') if os.path.isdir(os.path.join(run, d)))
    failed = set()
    for line in open(os.path.join(run, 'ref.log'), encoding='utf-8', errors='replace'):
        if 'Failed to convert ' in line:
            path = line.split('Failed to convert ', 1)[1].strip().replace('\\', '/')
            failed.add(path.split(sources + '/', 1)[1])
    for root, _, files in os.walk(os.path.join(run, sources)):
        for name in files:
            if name in NOT_SOURCES or name.endswith('.py'):
                continue
            rel = os.path.relpath(os.path.join(root, name), os.path.join(run, sources)).replace('\\', '/')
            store = os.path.join(run, 'ref', rel.rsplit('.', 1)[0])
            if rel in failed:
                assert not os.path.exists(store + '.h5'), rel
                results[rel] = ('REJECTED', '')
            elif os.path.getsize(os.path.join(root, name)) == 0:
                assert not os.path.exists(store + '.h5'), rel
                results[rel] = ('SKIPPED', '')
            else:
                assert os.path.exists(store + '.nq'), rel
                results[rel] = ('STORE', open(store + '.nq', encoding='utf-8', newline='').read())

entries, counts = [], {'STORE': 0, 'REJECTED': 0, 'SKIPPED': 0}
for root, _, files in os.walk(tree):
    for name in files:
        if name in NOT_SOURCES or name.endswith('.py'):
            continue
        rel = os.path.relpath(os.path.join(root, name), tree).replace('\\', '/')
        assert rel in results, 'no run converted ' + rel
        status, body = results[rel]
        assert not any(line.startswith('### ') for line in body.split('\n')), rel
        counts[status] += 1
        entries.append((rel, f'### {rel} {status}\n{body}'))
entries.sort()
print(counts, sum(counts.values()))
if off:
    on = open(os.path.join(tree, 'expected.txt'), encoding='utf-8', newline='').read()
    on = {'### ' + entry for entry in on.split('### ')[1:]}
    entries = [(rel, text) for rel, text in entries if text not in on]
    print(len(entries), 'otherwise than with rdf-array on')
with open(os.path.join(tree, 'expected-off.txt' if off else 'expected.txt'), 'w', encoding='utf-8', newline='\n') as out:
    out.write(''.join(text for _, text in entries))
