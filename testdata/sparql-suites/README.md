# SPARQL query test suites, and what the reference answers

The W3C SPARQL test suites, for `crates/beakgraph/tests/sparql_suites.rs`: 1,090 tests, 602 of them
queries over data, the rest syntax tests.

| Directory | From | What is used |
|---|---|---|
| `sparql10/` | W3C [rdf-tests](https://github.com/w3c/rdf-tests), `sparql/sparql10` | all of it: query evaluation and syntax |
| `sparql11/` | `sparql/sparql11` | the query language (`manifest-sparql11-query.ttl` and the directories it names) and the results formats (`csv-tsv-res/`, `json-res/`); not updates, federation, entailment or the protocols |
| `sparql12/` | `sparql/sparql12` | all of it but the update tests in it, which are skipped |

Copied unchanged from rdf-tests commit `5a757a56` (2026-12-08), but for `sparql10/template.haml`,
`sparql12/template.haml` and `sparql12/reports/`, left out.

**The question.** For each query evaluation test the store is built here, by this repository's
parsers and writer, from the test's dataset. The `qt:data` documents make the default graph, each
`qt:graphData` document a named graph named by the document's IRI, and each document that a `FROM`
or `FROM NAMED` of the query names makes a named graph too, for the query to choose. Documents are
read against the IRIs they are published under, `https://w3c.github.io/rdf-tests/sparql/...`. Then
the store is asked the query, and the answer is held to three others:

- **the suite's expected results.** Terms are compared as RDF terms, blank nodes up to their
  labels, language tags in any case, and rows in order only where the query orders them. Two things
  make a right answer look different, and an answer that differs only by them passes "by value"
  (`VALUE`). The store keeps `xsd:int`, `xsd:long`, `xsd:float` and `xsd:double` literals by value
  (SPEC §9.3), so `"1.0e0"^^xsd:double` comes back as `"1.0"`. And a number a query computes is
  written as Jena writes it, `6.0` and `3.0e0`, where the suites write some as XSD 1.1 does, `6`.
- **spareval's answer** over its own in-memory dataset of the same documents. A test it fails with
  the same answer is the evaluator's (`ENGINE`), not the store's.
- **the reference endpoint's answer** (`reference.json`): the same terms, written as the reference
  writes them, language tags in its case.

`expected.txt` lists every test whose outcome is not a pass that the reference shares, with the
reason. As of this writing there are 60:

- 7 the store's keeping of numbers by value, which the reference shares;
- 5 collections, sequences in rdf-array: 4 tests over data the v6 reference cannot read, which pass
  here, and a collection as a template's subject, which a sequence may not be;
- 27 spareval's (GRAPH scoping, `VALUES` and subqueries inside `GRAPH`, zero-length paths over an
  empty dataset, `GROUP_CONCAT`'s language tag, `BNODE(str)`, and seven parser verdicts);
- 21 Jena's ways where ours follow the suites. Some are defects of the reference, listed in
  `TODO.md`; the others are values it writes another way, such as a cast keeping its lexical form.

Of the 602 queries, 553 are answered as the reference answers them, 40 otherwise; the reference fails 6
that are answered here, and spargebra refuses 3 that the reference answers. Held to the suites
themselves, the reference answers 576 of the 598 it has stores for as they say; this repository, 571
of 602.

**Which reference.** As for `../sparql` and `../export`: the main line of BeakGraph 0.20.0
(`6d58aa2`, Jena 6.2.0, format v6), since the v7 build needs a Jena snapshot not at hand. A v6
build does not read the v7 stores written here, so it builds its own, from each test's dataset as
N-Quads written by our export. It cannot read the four datasets that hold a sequence.

To record `reference.json` again (with that jar as `$JAR`, `$OUT` an empty directory):

```
BEAKGRAPH_SUITE_DUMP=$OUT cargo test -p beakgraph --features sparql --test sparql_suites
java -jar $JAR -src $OUT/data -dest $OUT/ref
java -jar $JAR -endpoint $OUT/ref -port 18433 &
python make_reference.py $OUT/corpus.json http://localhost:18433/ reference.json
```

The dump writes `data/<n>.nq` (an empty dataset as a comment line, which the reference builds an
empty store from, where it passes an empty file over) and `corpus.json`: each test's key, store and
query, with a `BASE` naming the query's published IRI. Served as a directory, every store answers
SPARQL at its own URL. The endpoint writes a `logs/` directory where it is started: start it
somewhere else, or remove it.

**License.** The suites are distributed under the W3C test-suite dual license (the W3C Test Suite
License and the W3C 3-clause BSD License): see `LICENSE.md` and `sparql10/LICENSE`. They are not
covered by this repository's MIT license.
