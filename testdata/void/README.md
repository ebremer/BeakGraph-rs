# VoID statistics fixtures

`crates/beakgraph/tests/void.rs` holds the statistics graph (`urn:x-beakgraph:void`, SPEC §10.1) of
stores built here to the one BeakGraph 0.20.0 writes.

- `void.trig` - the source: classes, a multi-typed entity, a typed blank node, a repeated
  statement, numbers equal by value, relative IRIs (subject, predicate, class, graph name), a graph
  named by a blank node, language tags with and without a base direction, a triple term.
- `void.reference.nt` - the reference's statistics graph for it:
  `java -jar BeakGraph-0.20.0.jar -src void.trig -dest ref.h5 -void`, read back with
  `beakgraph -src ref.h5 -query "CONSTRUCT { ?s ?p ?o } WHERE { GRAPH <urn:x-beakgraph:void> { ?s ?p ?o } }"`.
- `void-base.reference.nt` - the same with `-voidbase http://example.org/my-dataset`.
- `sketch.reference.nt` - with `-voidsketch`, for the 140,000 quads the test writes (the generator
  is in the test): past 65,536 distinct nodes a counter, the reference's HyperLogLog estimates
  (69,666 objects, 69,127 and 69,882 subjects, 69,882 entities), which ours equal.

Blank node labels are the stores' and mean nothing: the test compares each graph as the tree it is
under its `sd:Dataset`.
