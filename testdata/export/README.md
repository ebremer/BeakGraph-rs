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
| `src/sequences.ttl` | RDF-array sequences: nested, of booleans, doubles, integers and strings, with slots (a copy of `../arrays/sequences.ttl`) |
| `sequences.h5`, `sequences.ttl` | the v7 reference's store from `src/sequences.ttl`, and its `-export TTL` of it |
| `rich.trig`, `rich.base.trig` | the v7 reference's `-export TRIG` of `../rich/rich.h5`, its own store, without and with `-base http://example.org/base/doc` |

**Which reference.** Most of these stores and exports were made on 2026-12-12 with BeakGraph 0.20.0's
main line (`github.com/ebremer/BeakGraph` at `6d58aa2`, Jena 6.2.0, Falcon 0.3.0), which writes format v6.
Its export code is the v7 reference's line for line, but for JSON-LD (which refuses sequences there), and
both run Jena's `WriterStreamRDFBlocks`, whose classes (the writer, its node formatters, `NodeToLabel`,
`IndentedWriter`) are the same in Jena 6.2.0 and 6.3.0. A v6 store is read here like a v7 one.

The fixtures with sequences (`sequences.*`, `rich*.trig`) were made on 2026-12-14 by the v7 reference
itself: BeakGraph 0.20.0's `rdfarray` branch (built 2026-11-25, after its format-v8 work) on Jena's
`rdf-array` branch, `6.3.0-array-SNAPSHOT`, which writes an RDF-array sequence in Turtle as its N-Triples
writer does, with its elements in Turtle's forms.

To rebuild (with that jar as `$JAR`):

```
java -jar $JAR -src src/triples.ttl -dest triples.h5      # and quads, named, empty
java -jar $JAR -src triples.h5 -export TTL                # -> triples.ttl; TRIG -> triples.trig
java -jar $JAR -src triples.h5 -export TTL -base http://example.org/base/doc
java -jar $JAR -src ../gen/gen.src.nq.gz -dest gen.h5 && java -jar $JAR -src gen.h5 -export TRIG -compress
java -jar $JAR -rdfarray true -src src/sequences.ttl -dest sequences.h5 && java -jar $JAR -src sequences.h5 -export TTL
java -jar $JAR -src rich.h5 -export TRIG                  # a copy of ../rich/rich.h5; and with -base
```

An export is written next to its store under the store's name, so export a copy of each store in a
directory of its own and rename what it writes.
