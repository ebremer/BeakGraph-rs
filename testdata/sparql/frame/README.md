# The JSON-LD `user-profile` frame

The reference endpoint's answers to `CONSTRUCT` and `DESCRIBE` queries asked for with
`Accept: application/ld+json;profile=user-profile`, for `tests/graph_answers.rs` and `tests/endpoint.rs`.
The reference answers such a request with its ordinary JSON-LD, then frames it with one constant frame -
a `geo:FeatureCollection`, with `geo` and `dct` prefixes and the terms `title` (`dct:title`) and
`publisher` (`dct:publisher`, of type `@id`) - by Titanium 1.7.0's `JsonLd.frame`, and writes the result
pretty-printed, with no line break at its end (`JenaShaper`, `SPARQLEndPoint.ProfileInterceptorFilter`).

| File | What it is |
|---|---|
| `fc.trig` | feature collections: one named by an IRI, one by a blank node, one inside another; features that share a geometry, point to each other, belong to two collections; titles in two languages, a publisher that is an IRI and one that is a literal; a boolean, a decimal, a double, a dateTime, a base direction, an `rdf:JSON` literal |
| `fc.h5` | the reference's store from `fc.trig` |
| `frame.rq` | 9 queries over `fc.h5`, blocks between lines `----`: every statement with and without prefixes, the collections alone, `DESCRIBE`, answers with no collection and with nothing, features typed as collections, a join with `OPTIONAL`, a collection made of a template's blank nodes |
| `halcyon.trig`, `halcyon.h5`, `halcyon.rq` | two collections of twelve features each, a geometry and a measurement each a blank node, as Halcyon writes them; its store; 3 queries |
| `NN.input.jsonld`, `hNN.input.jsonld` | the reference's plain JSON-LD answer to query `NN` (`Accept: application/ld+json`) |
| `NN.jsonld`, `hNN.jsonld` | its answer in the `user-profile` profile |

No subject has more than nine statements with literal objects: past nine, Jena's in-memory graph orders
a subject's statements by a hash that takes in a datatype object's identity hash, which changes from one
run of the reference to the next. Every answer here was recorded twice, the endpoint restarted between,
and came out the same.

Recorded on 2026-12-14 with the v7 reference (the `rdfarray` branch, Jena 6.3.0's `rdf-array` fork):

```
java -jar $JAR -src fc.trig -dest fc.h5
java -jar $JAR -endpoint fc.h5 -port 18435 &
# for each query: POST query=<it> to http://localhost:18435/rdf/query with each Accept, save the body
```
