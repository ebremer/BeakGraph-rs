# Patches and issue texts for defects found in the BeakGraph reference

These come from testing BeakGraph-rs against the Java reference. The defect descriptions are in
`TODO.md`, section "Defects found in the reference".

* **Base:** BeakGraph `master` at `6d58aa2` (0.20.0, format v6, stock Jena 6.2.0), Java 25,
  Maven 3.9, always offline (`mvn -o`).
* **On `f26edcf` (2026-12-20)** `b` applies as it is; `c` has to be made again.
* **Each patch is a `git diff` against `6d58aa2` and applies alone.** Every patch includes its JUnit
  test. Every patch was checked by `verify-patch.sh` (in this folder; its first argument a worktree of the
  reference), starting each time from a clean `6d58aa2` with `mvn -o -q clean`:
  1. apply only the test part (`git apply --include='src/test/*'`) and run the test, which must fail;
  2. apply the fix part (`git apply --exclude='src/test/*'`) and run it again, which must pass.


| file | what it is |
|---|---|
| `a-triple-pattern-five-variables.patch` | fix + test: a triple pattern binding more than four variables |
| `b-rdf-withholds-file-paths.patch` | fix + test: the directory endpoint's `/rdf` gave out server file paths |
| `c-one-literal-classification.patch` | fix + test: the writers and the reader classified some literals differently |
| `d-describe-blank-node-graph.patch` | workaround + test: DESCRIBE in a graph named by a blank node. No longer needed: the reference answers it since it is on stock Jena 6.4.0 |
| `verify-patch.sh` | the script that ran the before/after checks |
| `jena-describe-bnode-graph.md` | issue text for Jena (DESCRIBE) |
| `jena-ntriples-control-chars.md` | issue text for Jena (IRI control characters) |
| `spec-order-timeline.md` | spec text: `dateTime`/`time`/`gDay`/`gMonth`/`gMonthDay` on a timeline, format v9, as BeakGraph-rs reads and writes it |
| `jena-repro/` | the two Jena reproducers as runnable files, plus `d.trig` |
| `order-probes/` | the programs that produced the v7 order results quoted in the spec draft |

Every defect below was reproduced on `6d58aa2` before it was fixed.

---

## a. SPARQL: a triple pattern with more than four variables fails

**Defect.** `?r ex:says <<( ?s ex:says <<( ?a ?b ?c )>> )>>` binds five variables in one pattern. It
failed with `IllegalStateException: BindingNodeId layer holds at most 4 bindings ... chain a new layer
instead`, which the endpoint returns as HTTP 500.

**Cause.** `TripleTermMatcher.matchAndBind` already chains a new `BindingNodeId` layer when one fills,
and its callers bind the quad's own variables before it. The exception is `BGIteratorPOS` (P bound,
O a triple-term pattern). It binds the **subject after** the matcher, so that a variable shared
between the two is checked. When the matcher has just filled the layer, the subject's
`putCompatible` overflows it. I checked the other row builders (`BGIteratorSO`, `BGIteratorSPO_All`,
`BGIteratorOS`, and `BGIteratorMaster`'s graph-in-predicate path): none binds into a layer the matcher
may have filled.

**Fix** (`BGIteratorPOS.computeNext`, 3 lines): after the matcher, if a subject variable is still to
bind and the layer is full, chain a new layer. That is what the matcher itself does.

**Test.** New file `FiveVariablePatternTest`, three tests:
* five variables in the default graph;
* six variables with `GRAPH ?g`;
* five variables with the predicate free. This one passes before and after the fix (route
  `BGIteratorSPO_All`); it guards that route.

**Commands and outcome:**

```
verify-patch.sh <worktree> a-triple-pattern-five-variables.patch FiveVariablePatternTest a
  test only:   mvn -o test -Dtest=FiveVariablePatternTest  -> Tests run: 3, Failures: 0, Errors: 2   (BUILD FAILURE)
  test + fix:  mvn -o test -Dtest=FiveVariablePatternTest  -> Tests run: 3, Failures: 0, Errors: 0   (exit 0)
regression (branch with the patch):
  mvn -o test -Dtest='FiveVariablePatternTest,RDF12TripleTermTest,TripleTermOnlyObjectsTest,RepeatedVariablePatternTest,BGIteratorConcreteSubjectTest,GraphSkippingTest,InputBindingShapeTest,AlgebraShapeParityTest,RoundTripPatternTest,RoundTripQuadPatternTest,VariableGraphScanTest,GraphVariableWalkTest'
      -> Tests run: 96, Failures: 0, Errors: 0
  mvn -o test -Dtest=W3CSparql12SuiteTest  -> Tests run: 269, Failures: 0, Errors: 0, Skipped: 3
```

---

## b. The directory endpoint's `/rdf` tells every client where the server keeps its files

**Defect.** In directory mode, Fuseki serves `/rdf` over the LWS metadata model. That model links
each resource to its file with `owl:sameAs <file:///C:/...>`. `LWSStorageServlet` withholds those
statements (`exposableToClient`: "server-local URIs must never leave the server"), but `/rdf` returned
them whole. On `6d58aa2`, `SELECT ?r ?f { ?r owl:sameAs ?f }` listed every absolute path, and an
`ASK` with a guessed path answered `true`.

**Fix.** The Fuseki dataset in `SPARQLEndPoint` is a `CurrentModelGraph`, a `GraphWrapper` over the
refresher's current snapshot. It now leaves out every triple whose object is a `file:` URI:
* in `find(Triple)` and `find(s, p, o)`, which also covers `stream`, DESCRIBE and CONSTRUCT;
* in `contains`, so a guessed path is not confirmed;
* in `size`.

The rule stays in one place: `LWSStorageServlet.exposableToClient` gains a `Node` overload, and the
`RDFNode` version calls it. The servlet reads the refresher's model directly, so it is unaffected.

**Test.** New method `rdfWithholdsTheServersFilePaths` in the existing
`SPARQLEndPointDirectoryModeTest`. It checks, over HTTP:
* the `owl:sameAs` SELECT;
* a SELECT for any `file:` object;
* a DESCRIBE of `data.h5`, which keeps its other statements;
* an `ASK` with the real path, which must be `false`.

On the base, the ASK alone also fails (run with the
other assertions removed), so each check is meaningful.

**Commands and outcome:**

```
verify-patch.sh <worktree> b-rdf-withholds-file-paths.patch 'SPARQLEndPointDirectoryModeTest#rdfWithholdsTheServersFilePaths' b
  test only:   -> Tests run: 1, Failures: 1  ("a server path left through /rdf: ... file:///C:/Users/.../storage/f11.txt")
  test + fix:  -> Tests run: 1, Failures: 0, Errors: 0
regression (branch with the patch):
  mvn -o test -Dtest='SPARQLEndPointDirectoryModeTest,LWSStorageServletTest,LWSSparqlEndpointTest,LWSMetadataRefreshTest,LWSReadComplianceTest,SPARQLEndPointReadOnlyTest,LWSLiveBaseTest,SPARQLEndPointSingleFileTest'
      -> Tests run: 76, Failures: 0, Errors: 0
```

---

## c. The writers and the reader classify some literals differently

**Defect, reproduced.** Jena's validator accepts some literals whose numbers its own date/time parser
cannot read into an `int`:
* `"2020-01-02T03:04:05.12345678912Z"^^xsd:dateTime`, `"03:04:05.12345678912Z"^^xsd:time` (a fraction
  of more than nine digits);
* `"P1DT3000000000S"^^xsd:duration` (seconds past 2^31);
* `"PT.5S"^^xsd:duration`.

For these, `LiteralLabel.isWellFormed()` throws `NumberFormatException`. The writers' sort key
(`NodeComparator.keyValue`, through `NodeValues.of`) catches it and files the literal as unparseable.
The reader's comparator (`NodeComparator.nodeValue`, which was `NodeValue.makeNode`) reads the same
literal as a value. Jena's Turtle parser fails on these literals; its N-Triples parser does not check
them, so the test feeds N-Triples. On `6d58aa2`:
* methods 0 and 2 fail their own build with `Cannot resolve Object (not in dictionary):
  "03:04:05.12345678912Z"^^xsd:time`;
* methods 1, 3, 4 and 5 write a store in which that literal cannot be found.

**Which side changes.** The reader now follows the writers. This keeps every store byte for byte as it
is: stores the reference has already written become searchable, and new stores are unchanged. It is
also what SPECIFICATIONS.md §6.4 says ("if building a literal's value fails with an exception, that
literal alone is classified the same way — against every partner"), what the comparator's own comment
intends (BG-19), and what the Rust implementation does. Changing the writers instead would change the
bytes of new stores and still leave old ones unsearchable.

**Fix: one classification, `NodeComparator.keyValue`** (now public). It is used by:
* `NodeComparator.nodeValue`, the default hook of the reader's comparator (was `NodeValue.makeNode`);
* `NodeSorter.adjacentOrder`, the writers' check walk (was `NodeValues.of` plus the fallback, the same
  result, now the same call);
* `MultiTypeDictionaryReader.buildTieredIndex`, the memo of the reader's sampled tier (was
  `NodeValue.makeNode`).

The reader's subclasses (`ProbeComparator`) and the writers' `TermKey` already went through these.

**A second change, needed to avoid a regression.** With the reader fixed, a range FILTER against such
a literal (`?o > "2020-01-02T03:04:05.12345678912Z"^^xsd:dateTime`) would locate the constant among
the unparseable literals. ARQ compares it as a dateTime, so the narrowed id range would drop the rows
ARQ accepts. On the base the answer happened to be right, because the reader located the constant by
value. So `FilterBounds.orderAgreesWithArq` now also refuses to narrow around a literal that `keyValue`
files as unparseable and that `NodeValue.makeNode` values (`unvaluedInTheOrderOnly`). Without this
gate, the test's filter checks fail for all six engines:
`expected: <[http://ex.org/b]> but was: <[]>`.

**Test.** New file `UnvaluedLiteralOrderTest`:
* the reader's `NodeComparator.INSTANCE` must agree with `NodeSorter.parallelSort` on every adjacent
  pair;
* for each of the six engines (`WriterEngines.all()`): the store builds, every literal is found, and
  `FILTER(?o > c)` and `FILTER(?o >= c)` with c the long-fraction dateTime answer as an in-memory Jena
  dataset does.

**Commands and outcome:**

```
verify-patch.sh <worktree> c-one-literal-classification.patch UnvaluedLiteralOrderTest c
  test only:   -> Tests run: 7, Failures: 5, Errors: 2
                  (comparator disagrees with the writers' sort; method0/method2: IllegalStateException
                   "Cannot resolve Object"; method1/3/4/5: "03:04:05.12345678912Z"^^xsd:time not found)
  test + fix:  -> Tests run: 7, Failures: 0, Errors: 0
regression (branch with the patch):
  mvn -o test -Dtest='UnvaluedLiteralOrderTest,CdtBlankNodeGuardTest,DefaultGraphSentinelTest,DictionaryContractTest,DictionaryOrderGuardTest,DirLangSpillCodecTest,DurationPushdownParityTest,FilterBoundsValueSpaceTest,FilterPlacementAfterReorderTest,NodeComparator*Test,NodeSorterTest,NodeValuesFirstUseTest,NumericTotalOrderTest,ParallelWriterParityTest,PreV4CompositeStoreGateTest,ReaderProfileAndInvariantsTest,RowValueTest,TemporalTotalOrderTest,TermKeyTest,TermSpillBudgetTest,TripleTermOnlyObjectsTest,UltraSorterProviderTest,UltraTermSpillBudgetTest,VerifyCommandTest,MalformedLiteralRoundTripTest,RangePushdownParityTest,ValueClusterFilterTest,FilterPushdownNonComparisonTest,PositionalDictionaryReaderTest,NumericCanonicalizationTest,NumericEdgeCasesTest,TermFidelityTest'
      -> Tests run: 194, Failures: 0, Errors: 1
         the one error is RowValueTest.aValueMadeHereIsTheValueJenaMakes, which fails the same way on the
         unpatched base: mvn -o test -Dtest=RowValueTest on 6d58aa2 -> Tests run: 2, Errors: 1. Jena's own NodeValue.makeNode throws for one of the test's
         ill-formed numeric terms (NumberFormatException "abc", or ClassCastException in NVFactory.doubleMaker,
         depending on Jena's cache state). It is not caused by this patch.
```

**Not fixed here (it was there before the patch, and the patch does not change it).** A stored literal
of this kind lies in the unparseable cluster, so a range narrowed around a *well-formed* constant
misses it. On the base and with the patch, `FILTER(?o < "2020-06-01T00:00:00Z"^^xsd:dateTime)` over the
store answers `ex:c` where Jena answers `ex:a ex:c`. Repairing that means scanning the unparseable
cluster as well when narrowing, or valuing these literals in the writers (which changes stores).

---

## d. SPARQL: DESCRIBE fails on a resource with statements in a graph named by a blank node

**Defect, reproduced.** Jena's `DescribeBNodeClosure` takes each graph that holds the resource by
`getURI()`, which is null for a blank node, and calls `Dataset.getNamedModel(null)`. The result is
`ARQException: null for graph name` (HTTP 500 at the endpoint). The same happens with plain Jena
6.2.0 and no BeakGraph (`jena-repro/`; `arq.sparql --data d.trig "DESCRIBE <http://example/s>"`).

**Workaround in the reference (patch d).** It is clean but global. Jena 6.2's
`QueryExecDataset.describe` reads only the **global** `DescribeHandlerRegistry`, and
`DescribeHandlerRegistry.get(Context)` ignores its argument (checked with `javap`), so a handler scoped
to BeakGraph datasets is impossible. The patch adds `core/DescribeClosure`, which is Jena's handler
rebuilt from the bytecode with one change: `dataset.getNamedModel(qs.getResource("g"))`, taking the
graph by its node. A static initializer in `BGDatasetGraph` swaps it in for Jena's
`DescribeBNodeClosureFactory` in the global registry, once. Other registered handlers are kept. For
every dataset in the JVM, describing is unchanged except that the crash is gone. Remove the class once
Jena is fixed. If the maintainers prefer not to touch a Jena global from a library, skip patch d and
wait for Jena; the issue text stands on its own.

**Test.** New file `DescribeInBlankNodeGraphTest`: `DESCRIBE ex:s` over a store with `ex:s` in the
default graph, in `ex:g` and in `_:bg` must return all three statements.

**Commands and outcome:**

```
verify-patch.sh <worktree> d-describe-blank-node-graph.patch DescribeInBlankNodeGraphTest d
  test only:   -> Tests run: 1, Failures: 0, Errors: 1   (ARQException: null for graph name)
  test + fix:  -> Tests run: 1, Failures: 0, Errors: 0
regression (branch with the patch):
  mvn -o test -Dtest='DescribeInBlankNodeGraphTest,AlgebraShapeParityTest,LWSSparqlEndpointTest,ResultCacheTest,DistinctTermFastPathTest,EmptyStoreEntryPointsTest,ReaderProfileAndInvariantsTest,ContainerParityTest,SPARQLEndPointSingleFileTest,W3CSparql12SuiteTest,GraphVariableWalkTest,UnionGraphAndDetachTest'
      -> Tests run: 416, Failures: 0, Errors: 0, Skipped: 3
```

**Issue for Jena:** `jena-describe-bnode-graph.md`. It contains the command-line and Java
reproducers (both run here against Jena 6.2.0 jars: same exception), the one-line fix, and a note that
`DescribeHandlerRegistry.get(Context)` ignores its context.

---

## Jena's N-Triples writer escapes IRI control characters only below decimal 20

There is no reference patch: the reference must keep Jena's output byte for byte.

**Confirmed with javap** on `org.apache.jena.riot.out.quoted.QuotedURI` (jena-arq 6.2.0):
`isControlChar(char)` is `bipush 20; if_icmpge`, which is `c < 20`. The N-Triples path is
`NodeFormatterNT.formatURI` -> `QuotedURI.writeURI` -> `writeUnicodeEscapeBadChars` ->
`driverWriteBadChars`. That method escapes a character when `isControlChar` is true or when it is one
of space, `"`, `<`, `>`, `\`, `^`, the backtick, `{`, `|`, `}` and DEL; it writes everything else raw.

**Run:** `java -cp <jena 6.2.0 jars> NTriplesControlChars.java` (in `jena-repro/`). U+0013 is written
`\u0013`, and U+0014 and U+001F are written raw. N-Quads and Turtle give the same. Jena's own parser
reads the output back, strict or not. By the grammar (`IRIREF` excludes `#x00-#x20`) the output is not
N-Triples.

**Issue text:** `jena-ntriples-control-chars.md`, with the one-line fix `return c < 0x20;`.

---

## The order is not transitive for timezoned `xsd:time`, `gMonth`, `gMonthDay` and `gDay`

This is spec text only: `spec-order-timeline.md`. BeakGraph-rs reads and writes the format it describes
since 2026-12-24. It contains:
* the replacement wording for §6.2 rule 3, plus a new §6.2.1 that defines the point on the timeline
  (XSD 1.1 `timeOnTimeline` fill, missing timezone pinned to +00:00, the offset subtracted with carry,
  hour 24 as the end of its day);
* the §4.1 row for format **v9**, and the writer's stamping rule: 9 only when the v7 order puts three
  literals of the dictionary in a circle, and how a writer finds one;
* what readers of each version do;
* a needed §10.4 addition (no range narrowing around these constants, because ARQ keeps Jena's
  wrapping);
* worked examples. The TODO's cycle `"01:00:00+02:00"` < `"23:00:00+02:00"` < `"22:00:00Z"` <
  `"01:00:00+02:00"` comes out as A < B < C.

What it says of v7 was checked with the 0.20.0 comparator (`order-probes/`:
`OrderProbe.java`, `CycleSearch.java` and `CycleSearchDates.java`, run with the worktree's
`target/classes` and the reference's dependencies on the class path):
* every v7 result it quotes;
* the 3-cycles it quotes for gDay, gMonth, gMonthDay and time, including one with hour 24;
* no 3-cycle among 160 dateTimes, 40 dates and 30 gYears.

The two 3-cycles of dateTime, with hour 24 at the turn of a year whose text sorts late and with second
60, were found later, with BeakGraph-rs's copy of the comparison (`order/zones.rs`), and dateTime was
added to the kinds.

The comparator's date order turned out not to be the timeline order for dates whose offsets are more
than 24 h apart, though it is transitive. The text therefore leaves date, gYear and gYearMonth as they
are and says so. What was decided, and why, is at its end.
