# Turtle and TriG export

The reference's `-export TTL` and `-export TRIG` of stores it built, for `tests/turtle_export.rs`.

| File | What it is |
|---|---|
| `src/triples.ttl` | statements in the default graph only: `rdf:type`, literals Turtle writes bare and ones it does not, subjects and predicates about the columns where the layout changes (some with characters outside the BMP, which count twice), an escaped IRI, blank nodes in triple terms, relative IRIs |
| `src/quads.trig` | the default graph and named graphs: one named by a blank node, one by a relative IRI, blank nodes shared across graphs, a graph named `urn:x-arq:DefaultGraphNode` (the reference puts its statements in the default graph) |
| `src/named.trig` | named graphs and no default graph |
| `src/empty.ttl` | no statement |
| `<name>.h5` | the reference's store from `src/<name>.*` |
| `triples.ttl`, `triples.trig` | its `-export TTL` and `-export TRIG` of `triples.h5` |
| `triples.base.ttl`, `triples.base.trig` | the same with `-base http://example.org/base/doc` |
| `quads.trig`, `quads.base.trig`, `named.trig` | its `-export TRIG` (or `TTL`: the same file, upgraded) of `quads.h5` and `named.h5` |
| `empty.ttl` | its export of `empty.h5`: no byte |
| `gen.trig.gz` | its `-export TRIG -compress` of its store from `../gen/gen.src.nq.gz`; the test compares it with an export of `../gen/gen.h5` |

**Which reference.** The v7 reference (BeakGraph 0.20.0, branch `rdfarray`, that built the other stores
under `testdata/`) needs a build of Jena's `rdf-array` branch (`6.3.0-array-SNAPSHOT`) that was not at
hand on 2026-12-12. These stores and exports were made with BeakGraph 0.20.0's main line instead
(`github.com/ebremer/BeakGraph` at `6d58aa2`, Jena 6.2.0, Falcon 0.3.0), which writes format v6. Its
export code is the v7 reference's line for line, but for JSON-LD (which refuses sequences there), and
both run Jena's `WriterStreamRDFBlocks`, whose classes (the writer, its node formatters, `NodeToLabel`,
`IndentedWriter`) are the same in Jena 6.2.0 and 6.3.0. A v6 store is read here like a v7 one.

What the main line cannot check is how the v7 reference writes an RDF-array sequence in Turtle: stock
Jena has no sequence term. Ours writes one as the reference's N-Triples does, with its elements in
Turtle's forms, and the test reads it back.

To rebuild (with that jar as `$JAR`):

```
java -jar $JAR -src src/triples.ttl -dest triples.h5      # and quads, named, empty
java -jar $JAR -src triples.h5 -export TTL                # -> triples.ttl; TRIG -> triples.trig
java -jar $JAR -src triples.h5 -export TTL -base http://example.org/base/doc
java -jar $JAR -src ../gen/gen.src.nq.gz -dest gen.h5 && java -jar $JAR -src gen.h5 -export TRIG -compress
```

An export is written next to its store under the store's name, so export a copy of each store in a
directory of its own and rename what it writes.
