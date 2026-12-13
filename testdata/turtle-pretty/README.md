# Jena's pretty Turtle

Each `NN.nt` is a small graph in N-Triples, its prefixes in `# prefix p: <iri>` lines; `NN.ttl` is
the text Jena's pretty Turtle writer gives it - `RDFDataMgr.write(out, model, RDFFormat.TURTLE_PRETTY)`,
the writer the reference's directory endpoint writes its Turtle with - for a default model the file's
triples were put in, in order, their blank node labels as given (so that the model's hash order, which
decides the order of subjects, is the same each run).

`tests/turtle_pretty.rs` writes each graph with `export::write_turtle_pretty` and checks the bytes.

To record them again, with the reference's jar (which carries Jena) on the class path and Java 25:

```
java -cp BeakGraph-0.20.0.jar Pretty.java testdata/turtle-pretty
```

writes `NN.ref.ttl` beside each `NN.nt`; rename them to `NN.ttl`.

| Probe | What it asks |
|---|---|
| 01 | a blank node one statement points at, written in place |
| 02 | blank nodes nested two deep, `rdf:type` inside |
| 03 | lists: of a literal, an IRI and a blank node; `rdf:nil` as `()` |
| 04 | a blank node no statement points at (`[ ... ] .`), and one two statements point at |
| 05 | a list no statement points at; a predicate past 30 columns, a subject past 20 |
| 06 | the predicate order (`rdf:type`, the RDF and RDFS namespaces, the rest); an empty `[]` |
| 07 | lists of blank nodes, a list in a list; no prefixes |
| 08 | a list two statements point at (Jena's indent goes below zero), an ill-formed list |
