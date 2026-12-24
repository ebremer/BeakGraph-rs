# SPARQL

The reference endpoint's answers to SPARQL queries, for `tests/sparql.rs`.

| File | What it is |
|---|---|
| `src.trig` | people with `xsd:int`, `xsd:long`, `xsd:integer`, `xsd:double` and `xsd:decimal` values, language tags in mixed case, a blank node, an IRI both subject and predicate, triple terms (nested, with `xsd:int` objects), a reified triple, and four named graphs - one named by a blank node - that share triples |
| `sq.h5` | the reference's store from `src.trig` |
| `sq.rq` | 223 queries over `sq.h5`: patterns of every shape, `GRAPH`, the union and default graph names, `FROM`, `FROM NAMED`, the protocol's `default-graph-uri` and `named-graph-uri`, triple-term patterns, the SPARQL 1.2 functions, `DESCRIBE`, `CONSTRUCT`, aggregates, paths, `MINUS`, `EXISTS`, `VALUES`, `DATATYPE` and `STR` of stored literals; `MIN`, `MAX`, `SAMPLE`, `SUM`, casts and unary `+` of stored terms, `GRAPH` around `VALUES`, a subquery, `MINUS` and another `GRAPH`, zero-length paths from a constant, `GROUP_CONCAT` of numbers and IRIs, `TRUE`, a `SELECT` expression naming an earlier one, a `CONSTRUCT` with `GROUP BY`; dates, times, `g*` values and durations sorted, compared, `MIN` and `MAX` (sorts of 120 values, which Jena's comparator does not order, and Java's sort leaves); sub-SELECTs sorted, limited, joined, under `GRAPH ?g`; casts read through `IF`, `COALESCE`, `+` and `xsd:string`, constants' `STR`; `ORDER BY` under a `LIMIT` of less than 1000, which Jena sorts as a top N (`REDUCED` made `DISTINCT` there, times and `gDay`s in several time zones, where the top N is not a full sort's first N); functions the reference does not have either, an error where they are called |
| `sq.expected.json` | the endpoint's answer to each, in order |
| `sq-void.h5` | the reference's store from `src.trig` built with `-void`: VoID statistics, by which the reference orders a pattern's triples by its counts (without them, by Jena's fixed weights) |
| `order.rq` | 55 queries whose rows the reference gives in an order its join order decides: patterns the two rules order apart, filters placed between triples, a filter equating a variable with a term, `OPTIONAL` with and without a condition, `BIND`, `VALUES` before and after a pattern, `LATERAL`, `MINUS` before a pattern, `UNION`, `GRAPH`, blank nodes, triple terms; disjunctions of equalities and `IN`, which Jena runs as a branch a term, in turn; filters placed through a `BIND`, an `OPTIONAL`, a `UNION` and a `VALUES` |
| `order.expected.json`, `order-void.expected.json` | the endpoint's answers over `sq.h5` and over `sq-void.h5`, rows in the order it gave them (`tests/sparql.rs` holds ours to that order) |
| `first.trig` | 30 subjects with a date and a unit, one that starts: its date held by 3 subjects, its unit by 2, where a date is held by about 1 on average and a unit by 15 |
| `first.h5`, `first-void.h5` | the reference's stores from `first.trig`, without and with `-void` |
| `first.rq` | 7 queries whose rows the reference gives in an order the first row of what is before a pattern decides: with statistics it orders the pattern against that row's values - after a filter's cut, an `OPTIONAL`, a `LATERAL`, a `VALUES` before and after |
| `first.expected.json`, `first-void.expected.json` | the endpoint's answers over `first.h5` and `first-void.h5`, in its order |
| `terms.ttl`, `terms.h5` | one subject with an `xsd:int`, an `xsd:integer` `007`, a decimal, a tagged string and a sequence, and the reference's store from it, with rdf-array on |
| `terms.rq` | 209 queries over `terms.h5`, answered with rdf-array on: the terms expressions give, written as they were given - signs, `STRDT`, casts, `IF`, `COALESCE`, `OBJECT`, `s[i]`, and what `STR`, `DATATYPE`, `sameTerm`, `SEQ` and the aggregates make of them - and sequences in triple terms: bound, compared, grouped, ordered, taken apart, in a `CONSTRUCT` |
| `terms.expected.json` | the endpoint's answer to each, in order |
| `values.ttl`, `values.h5` | subjects with numbers of one value in several forms, literals of every kind a cast takes, sequences, and the reference's store from it, with rdf-array on |
| `values.rq` | 389 queries over `values.h5`, answered with rdf-array on: sequences and triple terms that hold them compared by `=`, `!=`, `IN` and `NOT IN`, in filters, conditions, `HAVING`; `DISTINCT` in every aggregate; `COUNT` of what errors in some rows; casts to the types derived from `xsd:integer`, to durations, dates and times, to `xsd:anyURI`; `YEAR` to `TZ` of durations and of the `g*` types; the boolean value of strings with a language, and sums of strings |
| `values.expected.json` | the endpoint's answer to each, in order |
| `wide.ttl`, `wide.h5` | subjects with integers past 64 bits, decimals past 18 digits after the point, doubles, NaN, literals out of the range of their datatypes, and what none of them compares with, and the reference's store from it |
| `wide.rq` | 147 queries over `wide.h5`, answered with rdf-array on: such numbers, constants and stored, computed with, compared, cast, rounded, tested, added up by group, sorted and joined on; 59 expressions made at random of all of these, each over 14 pairs of values |
| `wide.expected.json` | the endpoint's answer to each, in order |
| `literals.ttl`, `literals.h5` | subjects with numbers that are none of their type, floats, doubles, durations, texts and patterns, and the reference's store from it, with rdf-array on |
| `literals.rq` | 341 queries over `literals.h5`, answered with rdf-array on: numbers written in a query that are none of their type, floats cast to doubles and decimals and compared, durations times and by numbers and by one another, patterns of `REGEX` and `REPLACE` that look around and back, written in the query and stored; patterns, flags and replacements that are none |
| `literals.expected.json` | the endpoint's answer to each, in order |
| `relative.rq` | 16 queries over `../export/quads.h5`, whose IRIs are partly document-relative, with the base the endpoint serves it under |
| `relative.expected.json` | the endpoint's answers |
| `make_expected.py` | writes `<set>.expected.json`, or the file named third, from a running endpoint |
| `graphs/` | the endpoint's `CONSTRUCT` and `DESCRIBE` answers, byte for byte, in N-Triples and JSON-LD (`tests/graph_answers.rs`; see `graphs/README.md`) |

A block of a query set may open with lines that say how it is checked:

- `#known: <why>` - our answer differs from the reference's for a reason given there (in `sq.rq` one: a
  zero-length path, where Jena is not SPARQL; in `terms.rq` 5, in `values.rq` 13, in `wide.rq` 2 and in `literals.rq` 35, open items of `TODO.md`,
  Phase 18, or kept on purpose, as the line says). The query is run and
  compared: an answer that has become the reference's fails the test, so that the line goes.
- `#known-order: <why>` (in `order.rq`) - our rows are the reference's, in another order, for a reason
  given there; rows that have come into the reference's order fail the test, so that the line goes.
- `#reference-fails: <how>` - the reference answers with an error (`HTTP 500`); ours must answer.
- `#default-graph-uri: <iri>`, `#named-graph-uri: <iri>` - the protocol's dataset.
- `#base: <url>` (once, in `relative.rq`) - the base the test gives the store.

An answer the reference refused and no line explains (a query that is not SPARQL) must be refused here too.
Blank nodes are compared without their labels, rows as a multiset unless the query orders them.

**Which reference.** Recorded with the main line of BeakGraph 0.20.0 (`6d58aa2`, Jena 6.2.0, format
v6), and checked again on 2026-12-14 with the v7 reference (the `rdfarray` branch on Jena 6.3.0's
`rdf-array` fork) serving the same stores: every answer the same, `graphs/` byte for byte, but the
nested triple-term pattern of five variables, which the main line failed (HTTP 500) and the v7
reference answers - its answer is the one here now. `terms.expected.json` and `values.expected.json` are the
v7 reference's, recorded on 2026-12-23, `wide.expected.json` and
`literals.expected.json`, on 2026-12-24; nothing else here has a sequence.

Asked again on 2026-12-24 of the reference on stock Jena 6.4.0 (a jar built of `f26edcf`), which answers all
but 13 of them the same. Four are its answers now: three of `REPLACE`, whose replacement it has read as XPath
does since, and a `DESCRIBE` it failed. The nine others, in `terms.rq`, write or order a sequence in a triple
term, which that reference refuses (`TODO.md`, "Defects found in the reference"): the older one's answers are
kept. The last 104 of `values.rq` and the last 61 of `literals.rq` were recorded with it.

To rebuild (with that jar as `$JAR`):

```
java -jar $JAR -src src.trig -dest sq.h5
java -jar $JAR -endpoint sq.h5 -port 18431 &
python make_expected.py sq.rq http://localhost:18431/rdf/query
java -jar $JAR -rdfarray true -src terms.ttl -dest terms.h5
java -jar $JAR -rdfarray true -endpoint terms.h5 -port 18451 &
python make_expected.py terms.rq http://localhost:18451/rdf/query
java -jar $JAR -rdfarray true -src values.ttl -dest values.h5
java -jar $JAR -rdfarray true -endpoint values.h5 -port 18452 &
python make_expected.py values.rq http://localhost:18452/rdf/query
java -jar $JAR -rdfarray true -src wide.ttl -dest wide.h5
java -jar $JAR -rdfarray true -endpoint wide.h5 -port 18453 &
python make_expected.py wide.rq http://localhost:18453/rdf/query
java -jar $JAR -rdfarray true -src literals.ttl -dest literals.h5
java -jar $JAR -rdfarray true -endpoint literals.h5 -port 18454 &
python make_expected.py literals.rq http://localhost:18454/rdf/query
java -jar $JAR -endpoint ../export/quads.h5 -port 18432 &
python make_expected.py relative.rq http://localhost:18432/rdf/query
python make_expected.py order.rq http://localhost:18431/rdf/query
java -jar $JAR -src src.trig -dest sq-void.h5 -void
java -jar $JAR -endpoint sq-void.h5 -port 18433 &
python make_expected.py order.rq http://localhost:18433/rdf/query order-void.expected.json
java -jar $JAR -src first.trig -dest first.h5
java -jar $JAR -src first.trig -dest first-void.h5 -void
java -jar $JAR -endpoint first.h5 -port 18441 &
java -jar $JAR -endpoint first-void.h5 -port 18443 &
python make_expected.py first.rq http://localhost:18441/rdf/query
python make_expected.py first.rq http://localhost:18443/rdf/query first-void.expected.json
```

`order.rq`, `sq-void.h5`, `first.*` and their answers were recorded on 2026-12-14 with the v7 reference (the
`rdfarray` branch, Jena 6.3.0's `rdf-array` fork).

The endpoint writes a `logs/` directory where it is started: start it somewhere else, or remove it.
