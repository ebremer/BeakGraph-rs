# Format v8: sequences held only in the arrays

The reference's stores with `-arrays-only` (SPEC §7.6e), for `crates/beakgraph/tests/arrays_only.rs`, and
its N-Quads exports of them. Made on 2026-12-14 by the v7 reference: BeakGraph 0.20.0's `rdfarray` branch
(built 2026-11-25, after its format-v8 work) on Jena's `rdf-array` branch (`6.3.0-array-SNAPSHOT`) and
Falcon 0.3.0.

| Store | Source | Flags, after `-arrays -arrays-only -arrays-min-rows 3 -seqindex` |
|---|---|---|
| `sequences.zarr` | `../arrays/sequences.ttl` | |
| `records.zarr` | `../arrays/records.ttl` | |
| `rich.zarr` | `../rich/rich.trig` | |
| `sequences-compressed.zarr` | `../arrays/sequences.ttl` | `-arrays-min 3 -arrays-compress` |

`sequences.nq`, `records.nq` and `rich.nq` are the reference's `-export NQ -base http://example.org/base/`
of the first three; its export of `sequences-compressed.zarr` is `sequences.nq` too.

To rebuild (with the jar as `$JAR`, the sources copied here first, since a store is written beside them):

```
java -jar $JAR -rdfarray true -src sequences.ttl -dest sequences.zarr -arrays -arrays-only -arrays-min-rows 3 -seqindex
java -jar $JAR -rdfarray true -src sequences.ttl -dest sequences-compressed.zarr -arrays -arrays-only -arrays-min-rows 3 -seqindex -arrays-min 3 -arrays-compress
java -jar $JAR -src sequences.zarr -export NQ -base http://example.org/base/
```

The reference writes a `logs/` directory where it runs: remove it.
