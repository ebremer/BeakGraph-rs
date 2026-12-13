# Graph answers

The reference endpoint's answers to `CONSTRUCT` and `DESCRIBE` queries over `../sq.h5`, for
`tests/graph_answers.rs`: each byte for byte, in N-Triples (the order Jena gives the triples), in
Turtle (Jena's streaming blocks writer, given the query's prefixes) and in JSON-LD (Jena's writer: the
triples in a `GraphMemValue`, Titanium's compaction against the query's prefixes, the context last).

| File | What it is |
|---|---|
| `graphs.rq` | 41 queries, blocks between lines `----`. 1-15: templates of one and two triples, the empty prefix as `@vocab`, prefixes that do not end a namespace, two prefixes for one IRI, a prefix that is a whole IRI, an empty answer, `CONSTRUCT WHERE`, `DESCRIBE` of one resource, of three, of a pattern's. 16-27: the order of a template's triples - nested `[ ... ]` as object and as subject, `[]`, annotations `{| ... |}` with and without a reifier `~`, a reifier written as a term, reified triples `<< ... >>`, labelled blank nodes, `rdf:reifies` written out. 28-41: Turtle's prefixes - `rdf:` declared, two prefixes for one IRI, prefixes that are no namespace, local names Turtle cannot write bare, long subjects and predicates, prefixes whose order Java's hash maps decide, literals of every kind |
| `NN.nt` | the answer to the NN-th query as `application/n-triples`; where the template makes blank nodes, which Jena labels at random, labelled `_:b1`, `_:b2`, ... in the order they come |
| `NN.ttl` | the answer as `text/turtle` |
| `NN.jsonld` | the answer as `application/ld+json`: not for a template's blank nodes, whose labels order the graph, nor a graph with a triple term, which the reference refuses in JSON-LD |
| `NN.rdf` | the answer as `application/rdf+xml` (Jena's pretty writer), its lines ended with a line feed - the reference ends them with Java's `line.separator`, `\r\n` on Windows: for every answer the reference gives the same each time (a `BIND(RAND() AS ?x)` added, so that its cache does not answer), but 33, whose predicates no element name can spell (the reference: 500) |
| `rdfxml/` | `rx.trig`, a dataset of what the pretty writer treats apart - the OWL and RDFS types it writes first, `rdf:_n` as `rdf:li`, `rdf:first`/`rdf:rest` lists of resources and of a literal, blank and IRI cycles, a blank node two statements share, nested typed blank nodes, an `rdf:XMLLiteral` well-formed and not, a base direction (`its:dir`), characters to escape, lines past 60 columns, local names that split oddly; `rx.h5`, its store built by the reference; `rx.rq`, 15 queries of it, among them prefixes for one IRI, the empty prefix, `rdf:` under another name, `j.0`, `xml...` and an illegal prefix; and `NN.rdf`, the reference's answers |

To record again, with the reference serving `../sq.h5` (see `../README.md`), each query sent with
`Accept: application/n-triples`, `text/turtle` and then `application/ld+json`:

```
curl -s -H 'Accept: application/ld+json' --data-urlencode "query=$Q" http://localhost:18431/rdf/query
```
