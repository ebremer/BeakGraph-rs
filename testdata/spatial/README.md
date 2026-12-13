# The spatial index and `geof:sfIntersects`

| File | What it is |
|---|---|
| `geo.trig` | 35 geometries as `geo:wktLiteral`s: polygons small and large, with a hole, a multipolygon of two far parts, points (one on a grid line), lines (one vertical), multipoints in both JTS forms, nested collections, negative space and past 2^31, a CRS prefix, Z, M and the old third number, lowercase, an exponent and a `d` suffix, trailing text, a bow tie, a three-point ring, empty geometries, and what JTS refuses (an unclosed ring, a one-point line, an unknown type); a blank node subject, one in a named graph, one literal not typed as WKT |
| `geo.h5` | The reference's store of `geo.trig`, built with `-spatial` by its main line (format v6): its `urn:x-beakgraph:Spatial` graph holds the `hal:hilbertCell{s}` cells the test compares with ours (and the viewer's pyramid and tiles, which are not written here) |
| `sf.rq` | 15 `geof:sfIntersects` queries, one a line |
| `sf.expected.json` | The reference endpoint's answer to each, serving `geo.h5`: its variables, and its rows with each term written as `<iri>`, `_:` or a JSON string with `^^<datatype>` |

`crates/beakgraph/tests/spatial.rs` holds the reference's cells to ours, and its answers to ours over our
store, seeded from the index and without it.

To build `geo.h5` again: `java -jar BeakGraph-0.20.0.jar -src geo.trig -dest geo.h5 -spatial`. To record
`sf.expected.json` again: serve it (`-endpoint geo.h5 -port 18433`), ask each query of `sf.rq` with
`Accept: application/sparql-results+json`, and write the rows as above.
