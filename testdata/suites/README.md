# RDF syntax test suites, and what the reference makes of each file

3,628 documents, copied unchanged:

| Directory | From | Files |
|---|---|---|
| `rdf11-turtle/`, `rdf11-trig/`, `rdf11-nt/`, `rdf11-nq/` | W3C [rdf-tests](https://github.com/w3c/rdf-tests), `rdf/rdf11/rdf-turtle`, `rdf-trig`, `rdf-n-triples`, `rdf-n-quads` | 317 `.ttl`, 358 `.trig`, 72 `.nt`, 89 `.nq` |
| `rdf12-turtle/`, `rdf12-trig/`, `rdf12-nt/`, `rdf12-nq/` | W3C rdf-tests, `rdf/rdf12/` likewise | 110 `.ttl`, 62 `.trig`, 110 `.nt`, 108 `.nq` |
| `rdf11-xml/`, `rdf12-xml/` | W3C rdf-tests, `rdf/rdf11/rdf-xml` and `rdf/rdf12/rdf-xml` | 173 and 31 `.rdf` |
| `jsonld-api/` | W3C [json-ld-api](https://github.com/w3c/json-ld-api), `tests/`: every `.jsonld` file - inputs, contexts, frames, expected outputs and manifests alike, each of them a JSON-LD document | 2,143 `.jsonld` |
| `array-turtle/`, `array-trig/`, `array-nt/`, `array-nq/` | [rdf-array/rdf-tests-contrib](https://github.com/rdf-array/rdf-tests-contrib), branch `rdf-undef`, commit `3f13149e` | 32 `.ttl`, 6 `.trig`, 12 `.nt`, 5 `.nq` |

All but `jsonld-api/` by way of the copies in the Jena the reference builds against (Jena's
`rdf-array` branch, `jena-arq/testing/`); `jsonld-api/` from its repository, as of 2026-12-11. In the Turtle, TriG and RDF/XML directories only the inputs are here; the
suites' expected N-Triples are not, because the question asked of these files is another one.

**The question.** Not "is this valid Turtle", but "what does BeakGraph do with it". The reference
reads Turtle with a Jena that implements rdf-array, in its lenient mode, and then applies its own
ingest rules; so it stores a collection as one sequence term, accepts a few documents the W3C
suite calls invalid, and refuses a few it calls valid (a sequence as a subject, for one).
`expected.txt` records, for every file, what BeakGraph 0.20.0 did with it:

```
### <path> STORE        and then the reference's `-export NQ -base http://example.org/base/doc.ttl` of the store
### <path> REJECTED     the conversion failed
### <path> SKIPPED      an empty file: passed over
```

2,967 stores, 657 rejections, 4 skipped. `crates/beakgraph/tests/syntax_suites.rs` holds our parsers
to every line of it: the same files refused, and for the others a store whose export is the same
bytes - the same terms, and the same order of blank nodes.

To regenerate: convert the tree with the reference (`-src suites -dest out`), export it
(`-src out -export NQ -base http://example.org/base/doc.ttl`), and collect the results with
`../make_expected.py`.

**License.** These suites are distributed under the W3C test-suite dual license (the W3C Test
Suite License and the W3C 3-clause BSD License): see `LICENSE.md`. They are not covered by this
repository's MIT license.
