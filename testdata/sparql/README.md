# SPARQL

The reference endpoint's answers to SPARQL queries, for `tests/sparql.rs`.

| File | What it is |
|---|---|
| `src.trig` | people with `xsd:int`, `xsd:long`, `xsd:integer`, `xsd:double` and `xsd:decimal` values, language tags in mixed case, a blank node, an IRI both subject and predicate, triple terms (nested, with `xsd:int` objects), a reified triple, and four named graphs - one named by a blank node - that share triples |
| `sq.h5` | the reference's store from `src.trig` |
| `sq.rq` | 219 queries over `sq.h5`: patterns of every shape, `GRAPH`, the union and default graph names, `FROM`, `FROM NAMED`, the protocol's `default-graph-uri` and `named-graph-uri`, triple-term patterns, the SPARQL 1.2 functions, `DESCRIBE`, `CONSTRUCT`, aggregates, paths, `MINUS`, `EXISTS`, `VALUES`, `DATATYPE` and `STR` of stored literals; `MIN`, `MAX`, `SAMPLE`, `SUM`, casts and unary `+` of stored terms, `GRAPH` around `VALUES`, a subquery, `MINUS` and another `GRAPH`, zero-length paths from a constant, `GROUP_CONCAT` of numbers and IRIs, `TRUE`, a `SELECT` expression naming an earlier one, a `CONSTRUCT` with `GROUP BY`; dates, times, `g*` values and durations sorted, compared, `MIN` and `MAX` (sorts of 120 values, which Jena's comparator does not order, and Java's sort leaves); sub-SELECTs sorted, limited, joined, under `GRAPH ?g`; casts read through `IF`, `COALESCE`, `+` and `xsd:string`, constants' `STR`; `ORDER BY` under a `LIMIT` of less than 1000, which Jena sorts as a top N (`REDUCED` made `DISTINCT` there, times and `gDay`s in several time zones, where the top N is not a full sort's first N) |
| `sq.expected.json` | the endpoint's answer to each, in order |
| `relative.rq` | 16 queries over `../export/quads.h5`, whose IRIs are partly document-relative, with the base the endpoint serves it under |
| `relative.expected.json` | the endpoint's answers |
| `make_expected.py` | writes `<set>.expected.json` from a running endpoint |
| `graphs/` | the endpoint's `CONSTRUCT` and `DESCRIBE` answers, byte for byte, in N-Triples and JSON-LD (`tests/graph_answers.rs`; see `graphs/README.md`) |

A block of a query set may open with lines that say how it is checked:

- `#known: <why>` - our answer differs from the reference's for a reason given there (one left: a
  zero-length path, where Jena is not SPARQL). The query is run and
  compared: an answer that has become the reference's fails the test, so that the line goes.
- `#reference-fails: <how>` - the reference answers with an error (`HTTP 500`); ours must answer.
- `#default-graph-uri: <iri>`, `#named-graph-uri: <iri>` - the protocol's dataset.
- `#base: <url>` (once, in `relative.rq`) - the base the test gives the store.

An answer the reference refused and no line explains (a query that is not SPARQL) must be refused here too.
Blank nodes are compared without their labels, rows as a multiset unless the query orders them.

**Which reference.** Recorded with the main line of BeakGraph 0.20.0 (`6d58aa2`, Jena 6.2.0, format
v6), and checked again on 2026-12-14 with the v7 reference (the `rdfarray` branch on Jena 6.3.0's
`rdf-array` fork) serving the same stores: every answer the same, `graphs/` byte for byte, but the
nested triple-term pattern of five variables, which the main line failed (HTTP 500) and the v7
reference answers - its answer is the one here now. Nothing here has a sequence.

To rebuild (with that jar as `$JAR`):

```
java -jar $JAR -src src.trig -dest sq.h5
java -jar $JAR -endpoint sq.h5 -port 18431 &
python make_expected.py sq.rq http://localhost:18431/rdf/query
java -jar $JAR -endpoint ../export/quads.h5 -port 18432 &
python make_expected.py relative.rq http://localhost:18432/rdf/query
```

The endpoint writes a `logs/` directory where it is started: start it somewhere else, or remove it.
