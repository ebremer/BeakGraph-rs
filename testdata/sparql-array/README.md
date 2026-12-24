# SPARQL-array: the rdf-array contrib suite's SPARQL tests

For `crates/beakgraph/tests/sparql_array.rs`: the `sparql/` tests of
[rdf-array/rdf-tests-contrib](https://github.com/rdf-array/rdf-tests-contrib), branch `rdf-undef`,
commit `3f13149e`, copied unchanged by way of the copy in the reference's `rdfarray` branch
(`src/test/resources/rdf-array`), which takes them from Jena's `rdf-array` branch.

| Directory | Tests |
|---|---|
| `eval/` | 85 query evaluation tests: sequence patterns (constants, variables, nested patterns, `undef`, the gaps `...` and `...?rest`), `UNNEST`, the functions (`SEQ`, `SEQLEN`, `isSEQ`, `s[i]`, `s[m...n]`, `IN`), equality and order of sequences, `CONSTRUCT` with sequences, and rdf-undef's slots in each |
| `results/` | 6 tests of the results formats: sequences and slots in JSON, XML, CSV and TSV |
| `syntax-query/` | 106 syntax tests, 13 of them negative |

The update tests of the suite are not here: a store is read-only.

**The question.** For each evaluation test a store is built here from the test's data, and the query
is asked of it: the answer must be the expected one, term for term (blank nodes up to their labels,
rows in order where the query orders them), as the reference's `RdfArrayContribSuiteTest` holds the
reference, which passes every one. A results-format test holds what our writers write: CSV
byte for byte, TSV, JSON and XML as results (the reference writes a number in a sequence `1` in TSV,
where the suite's file has it in full; so do we). A positive syntax test must parse, a negative one must not.
All 197 pass.

**License.** Distributed under the W3C test-suite dual license, as the W3C suites are: see
`LICENSE.md`. Not covered by this repository's MIT license.
