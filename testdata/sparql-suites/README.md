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
reason. As of this writing there are 19:

- 7 the store's keeping of numbers by value, which the reference shares;
- 1 a cast to the datatype a literal has, which gives the literal itself, as in the reference;
- 3 Jena's ways taken here on purpose: `+` joins two strings (2), and a string with a language is a condition,
  as SPARQL 1.1 has it and the draft of SPARQL 1.2 has not (1);
- 1, with rdf-array on, a collection as a template's subject: a sequence, which may not be a subject, so
  no triple, in the reference too;
- 7 Jena's ways where ours follow the suites. Some are defects of the reference, listed in
  `TODO.md`; the others are values it writes another way.

None is spareval's any longer: where its semantics or spargebra's verdicts differ from SPARQL's, the
query is rewritten (`crates/beakgraph/src/sparql/scope.rs`, `syntax.rs`).

Of the 602 queries, 595 are answered as the reference answers them and 7 otherwise; the reference
fails none. Held to the suites themselves, the reference answers 586 of the 598 that are not CSV
tests as they say; this repository, 590 of 602.

**Which reference.** The v7 reference, recorded on 2026-12-14: BeakGraph 0.20.0's `rdfarray` branch
(built 2026-11-25) on Jena's `rdf-array` branch, `6.3.0-array-SNAPSHOT`. It builds its own store from
each test's dataset, as N-Quads written by our export, and reads all 602. (Recorded before with the
main line, `6d58aa2`, Jena 6.2.0, format v6, which could not read the four datasets with a sequence,
refused a `VALUES` variable in a grouped `SELECT` and took a literal as `TRIPLE()`'s subject: Jena
6.3.0 does neither.)

**RDF-array on and off.** The test runs the suites twice: with rdf-array off, the default, and on, when
a collection in the data or in a query is a sequence. `reference.json` was recorded with it on.
`reference-off.json` has the answers that are others with it off: one, the collection in a template
above, which is then a list, as the suite has it. (Recorded on 2026-12-20 with BeakGraph 0.20.0 of
2026-12-18, on Jena 6.4.0, whose answers with rdf-array on are those of `reference.json`. Asked again on
2026-12-24 of the reference of `f26edcf`, on stock Jena 6.4.0: every answer the same, with it on and off.)

To record `reference.json` again (with that jar as `$JAR`, `$OUT` an empty directory; for the other
file, `off` and `false`, and the answers that differ kept):

```
BEAKGRAPH_SUITE_DUMP=$OUT cargo test -p beakgraph-tests --test sparql_suites
java -jar $JAR -rdfarray true -src $OUT/on/data -dest $OUT/on/ref
java -jar $JAR -rdfarray true -endpoint $OUT/on/ref -port 18433 &
python make_reference.py $OUT/on/corpus.json http://localhost:18433/ reference.json
```

The dump writes, in `on/` and in `off/`, `data/<n>.nq` (an empty dataset as a comment line, which the reference builds an
empty store from, where it passes an empty file over) and `corpus.json`: each test's key, store and
query, with a `BASE` naming the query's published IRI. Served as a directory, every store answers
SPARQL at its own URL. The endpoint writes a `logs/` directory where it is started: start it
somewhere else, or remove it.

**License.** The suites are distributed under the W3C test-suite dual license (the W3C Test Suite
License and the W3C 3-clause BSD License): see `LICENSE.md` and `sparql10/LICENSE`. They are not
covered by this repository's MIT license.
