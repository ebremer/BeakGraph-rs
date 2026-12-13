# JSON-LD export fixtures

`crates/beakgraph/tests/jsonld_export.rs` holds `-export JSON-LD` here to the reference's, byte for byte.

Each `<name>.h5` is the store BeakGraph 0.20.0's main line (format 6) built from `src/<name>.*`, and
`<name>.jsonld` its `-export JSON-LD` of that store; `named.jsonld` and `empty.jsonld` are its exports of
`../named.h5` and `../empty.h5`. `base/` holds exports made with `-base http://base.example/`
(`collide.h5`: two spellings of one IRI, one relative, which the base makes one).

| Source | What it asks |
|---|---|
| `basic.nq` | literals of every kind (language tags in mixed case, base directions, typed, escapes), `rdf:type`, blank nodes, `rdf:nil`, a subject with seventeen statements |
| `big.nq` | 60 subjects, some with forty statements: the order of Jena's in-memory graph past sixteen |
| `graphs.nq` | seventeen named graphs and two named by blank nodes: the hash order of their names; a graph that is also a subject |
| `json.nq` | `rdf:JSON` literals: numbers as Java prints them (`1E+2`), members in their order, empty objects and arrays |
| `lists.nq` | `rdf:first`/`rdf:rest` lists made into `@list`, and those that are not (an extra property, two uses); nested; the empty list |
| `relative.ttl`, `rel2.ttl` | relative IRIs: kept, but `<>` written `"@id": null` and a relative predicate dropped |
| `onlynamed.trig`, `single.nq`, `typepos.nq` | the document's shape for one node; where `@type` falls |
| `sentinel.trig` | a graph named `urn:x-arq:DefaultGraphNode`, which is the default graph |
| `emptyinlist.nq` | a list whose element is the empty list: the reference's export fails (Titanium's `fromRdf` asks a removed list node for its id), and so does ours |

To rebuild: `java -jar BeakGraph-0.20.0.jar -src src/<name>.<ext> -dest <name>.h5`, then
`java -jar BeakGraph-0.20.0.jar -src <name>.h5 -export JSON-LD`.

A one-off sweep on 2026-12-12: of the 2,969 stores the reference builds from `../../suites`, it exports
2,789 to JSON-LD and refuses 180 (triple terms, sequences, and that failure of Titanium's), and the export
here of each of the 2,969 is the same - the same 2,789 files, byte for byte, and the same 180 refused.
