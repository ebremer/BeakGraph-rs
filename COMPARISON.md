# BeakGraph-rs against Java BeakGraph on the OKN and Wikidata store

Measured on 2026-12-14 on one machine (see "Setup"): the 114 example queries of the NSF Open Knowledge
Network's registry, asked of both endpoints over the same store, one after the other. Asked again of each
BeakGraph-rs since: "Progress" says where it started and where it is.

## Progress

The 114 queries, asked of BeakGraph-rs builds through the endpoint (best of two runs, its result cache
off), against Java's best of two on 2026-12-14 (its result cache off) - the same machine, store and Java
jar throughout. A query a build does not answer it refused (did not parse), or ran to the 300 s limit.

| | First, 2026-12-14 (`621a2c5`) | After the joins, 2026-12-14 (`e2bff4e` but its last fix) | 2026-12-15, noon (`ae4751e`) | 2026-12-15, evening (`5ef01f6`) | Night (`99b40f8`) | Late night (`567b0cd`) | Later (`8990c85`) | Streamed (`578f2ed`) | Concatenations (`3b27e5e`) | Cross products (`4b5259e`) | Tokens (`2b59c8a`) | Groups (`ef382e3`) | Term caches (`44bcf7f`) | Last (`aa27bf4`) |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| Answered by both | 90 | 107 | 108 | **108** | **108** | **108** | **108** | **108** | **108** | **108** | **108** | **108** | **108** | **108** |
| By Java alone | 18 | 1 | 0 | **0** | **0** | **0** | **0** | **0** | **0** | **0** | **0** | **0** | **0** | **0** |
| By neither | 6 | 6 | 6 | 6 | 6 | 6 | 6 | 6 | 6 | 6 | 6 | 6 | 6 | 6 |
| Rust faster by more than 10% | 51 | 60 | 71 | **78** | **91** | **95** | **96** | **97** | **99** | **98** | **100** | **99** | **101** | **100** |
| Within 10% | 21 | 20 | 19 | 16 | 13 | 11 | 9 | 9 | 8 | 9 | 7 | 8 | 7 | 8 |
| Java faster by more than 10% | 18 | 27 | 18 | **14** | **4** | **2** | **3** | **2** | **1** | **1** | **1** | **1** | **0** | **0** |
| Median of Java's time over Rust's | 1.17 | 1.16 | 1.33 | **1.80** | **2.00** | **2.00** | **3.00** | **2.90** | **3.10** | **3.00** | **3.00** | **3.23** | **3.33** | **3.55** |
| Rust's time, Java's, over the queries both answer | 529 s, 367 s | 895 s, 568 s | 495 s, 615 s | **255 s, 615 s** | **252 s, 615 s** | **206 s, 615 s** | **129 s, 615 s** | **82 s, 615 s** | **73 s, 615 s** | **49 s, 615 s** | **44 s, 615 s** | **34 s, 615 s** | **33.5 s, 615 s** | **28.6 s, 615 s** |
| What Java's faster queries cost Rust | 292 s | 473 s | 56 s | **2.7 s** | **2.1 s** | **0.07 s** | **0.13 s** | **0.13 s** | **0.07 s** | **0.08 s** | **0.08 s** | **0.13 s** | **0 s** | **0 s** |
| Rust over all 108 Java answers, one it does not answer at the 300 s limit (Java 615 s) | 5,929 s | 1,195 s | 495 s | **255 s** | **252 s** | **206 s** | **129 s** | **82 s** | **73 s** | **49 s** | **44 s** | **34 s** | **33.5 s** | **28.6 s** |
| Rust over the 90 both answered at first (Java 367 s) | 529 s | 570 s | 319 s | **153 s** | **152 s** | **130 s** | **80 s** | **48 s** | **47 s** | **24 s** | **22 s** | **20 s** | **19 s** | **15 s** |

**Overall: Rust went from 9.6 times Java's time on the queries Java answers (5,929 s against 615 s, a query
it could not answer counted at the limit) to 0.05 times it (28.6 s against 615 s)**, and from 18 queries it
could not answer to none. On the 90 it answered at first, its time fell from 529 s to 15 s, where Java's
is 367 s. In the last run Java is faster on none; the last query it was faster on,
`prokn/alzheimers_associated_genes`, takes 0.086 s (Java 0.14 s). The night's build fixed the
dictionaries' cache, which dropped each new entry once full - a small query after large ones read its
blocks again every time - and counts the rows a split query is cut by as the evaluator asks for them
(`sameday3/` in the data). The late night's reads less of the index a lookup - a graph's first run kept
by each thread, `select1` narrowed by samples of its directory - and runs a grouped or sorted subquery
before triples once, where the planner ran it whole again for each look at its first row
(`sockg/avg_soc_stock_by_state` 4.6 s to 2.0 s, `scales/booking-to-hearing` 17 s to 13 s); every answer
is the night's, in its order (`sameday4/`). The last column's writes JSON a row at a time (the
2.2 GB and 4.0 GB `scales` answers in 16 s and 24 s, from 32 s and 52 s) and takes a group's rows from
workers in one thread's order (the sockg changes of SOC in 5 s, from 15 s); its answers are the late
night's, in their order (`sameday5/`). Java is faster on 3: `sockg/location` (0.10 s, Rust 0.15 s), 2 ms
on a 10 ms query, and `prokn/alzheimers_associated_genes` (0.14 s, Rust 0.22 s in that run; 81 ms asked
alone, as the build before took, so the run's place in the order). The last column's streams a split
answer as the workers write it, each its runs as JSON (the `scales` ontology answers, 2.2 GB and 4.0 GB,
in 3.4 s and 5.0 s), and splits a query at a fast path's rows (`scales/case-duration`, 1.26 million
groups each run through lookups, in 3.9 s from 16.1 s); its answers are the last column's but one, in
their order (`sameday7/`). Java is faster on 2: `sockg/location` and, in that run,
`prokn/alzheimers_associated_genes`. The last column's looks a `MINUS` up once a row of its left side,
as a `FILTER NOT EXISTS`, where the two have the same rows
(`spoke-genelab/spaceflight-vs-ground-control-60day-deg` in 0.29 s from 9.6 s, Java 12.4 s), and
concatenates a group's strings, and filters on a string's start, on ids in workers (`sockg/location` in
0.02 s from 0.16 s, Java 0.10 s); every answer is the last but one's, byte for byte (`sameday8/`). The
last column's makes a grouped subquery joined on all its keys only for the keys the rows it is joined
with have, on ids from them (`scales/booking-to-hearing`, 2.2 of 23 million rows, in 3.3 s from 12.3 s,
Java 20.2 s), and runs each part of a block cut by a cross product once, hash-joined, where the order of
the answer is free (`prokn/lincs_kinase_perturbations`, which looked its 248,928 compounds up again for
each of 68 perturbations, in 2.2 s from 15.9 s, Java 142 s); every answer is the last but one's, byte for
byte (`sameday9/`). The last column's gives each worker of a split query a cancellation token of its own, where all
copied one shared token at every lookup and dropped the copy after, one counter written by 32 cores (the
sockg changes of SOC in 3.9 s from 5.0 s and 4.6 s, `prokn/lincs_kinase_perturbations` in 1.8 s from 2.2
s); every answer is the last but one's, byte for byte (`sameday10/`). The last column's groups a
`GROUP BY` over a cross product on the part its aggregates read, then joins the other parts'
distinct keys (the sockg changes of SOC, 2,840 samples by the irrigation of 774 treatments - 2.2
million rows for 18 groups - in 1.2 s from 3.9 s, Java 25 s); runs a group whose first pattern has
few rows on its own for 20 ms first, and where that is not enough splits it a run each of those rows
(`sawgraph/samples_longchain_biota`, 15 PFAS and 334,296 observations on one thread before, in 0.71 s
from 2.6 s, Java 6.0 s); and takes `SAMPLE`, and `MIN` and `MAX` of dates and date-times mixed, on
ids (`sockg/avg_temp_increase` in 2.5 s from 5.4 s, Java 13.1 s); every answer is the last but
one's, byte for byte (`sameday12/`; `sameday11/` the same code but the trial's cost on small groups,
since cut, 34 s too). The last column's keeps 1,048,576 terms in each of the dictionary's caches, where
it kept the reference's 65,536 - in a cache that keeps what came last, not what is asked for most, as
the reference's does - and a query that writes more terms than that found none of them kept on its next
run: `prokn/list_diseases` (54,291 diseases and their labels) in 0.18 s from 0.39 s, Java 0.56 s, and
`prokn/alzheimers_associated_genes`, whose filter reads every disease's label, in 0.086 s from 0.27 s
after the queries before it, Java 0.14 s; the endpoint's own memory after every query once, 1.67 GB
from 1.47 GB; every answer is the last but one's, byte for byte (`sameday13/`). The scales ontology
queries' answers, 4.0 GB and 2.2 GB of JSON (Java's 4.9 GB and 2.7 GB), are read by `curl` in 1.9 s
and 1.5 to 2.0 s: most of their 4.6 s and 3.1 s in the run is the Python client reading them. The last
column's splits among workers a join of groups worked out already and a block, where `spareval`
builds the join of the groups and probes it with the block - its rows then in their order, each with
the groups it matches; its optimizer picks the sides by its own estimates, and is run to see - and a
query whose first pattern has one row at the next: `scales/booking-to-hearing` (418,618 rows joined with
95,054 groups, on one thread before) in 1.0 s from 3.1 s, Java 20.2 s, and `sockg/avg_temp_increase`
(the one parameter labelled `air_temp_degc`, then 132,762 measurements of it) in 0.72 s from 2.5 s, Java
13.1 s; and sends a group's rows to the workers with each term once, not once a row
(`scales/case-duration`, 2.2 million groups, in 3.2 s from 3.7 s, Java 100 s); every answer is the last
but one's, byte for byte (`sameday15/`; `sameday14/` the split alone, 29.1 s).

The answers: 100 the same rows as Java's in the same order, 6 the same rows in another order, and the 2
known differences (the order `GROUP_CONCAT` joins in; which 100 groups a `LIMIT` keeps of a `GROUP BY`
without an order). The 6 neither answers: five call another endpoint (`SERVICE`), and
`scales/crim-civ-overlap` reaches the limit on both.

What changed (`CHANGELOG.md` has each, and why). To noon: prefixed names with dots apart read (14
queries); joins, filters and disjunctions run as the reference runs them; a join decided before a filter is
placed into its side; a read of several graphs only in those that hold its predicate and object; `MIN` and
`MAX` of dates on ids in workers. Since: a query's dates read once; a check looked up as soon as its
variables are set; answers written through a buffer; a join hashed where the answer is sorted and the
counts say so; a triple checked for a match where only its match matters; and a query split among workers,
its rows in the order one thread gives them.

The queries that changed most (best of two; *limit*: the 300 s limit reached; *refused*: not parsed):

| Query | First | After the joins | Noon | Evening | Java |
|---|--:|--:|--:|--:|--:|
| `scales/booking-to-hearing` | 261.9 s | 261.2 s | 19.1 s | **17.4 s** | 20.2 s |
| `scales/case-duration` | limit | 21.0 s | 21.0 s | **20.5 s** | 100.2 s |
| `prokn/lincs_kinase_perturbations` | 40.6 s | 111.2 s | 112.1 s | **20.2 s** | 141.9 s |
| `federation/sawgraph-samples-near-PFAS-facilities` | limit | limit | 76.7 s | **6.6 s** | 46.9 s |
| `scales/ontology-and-nature-of-suit` | 89.0 s | 87.1 s | 81.9 s | **58.8 s** | 101.4 s |
| `scales/ontology-by-docket-entry` | 51.0 s | 51.3 s | 48.3 s | **35.7 s** | 64.5 s |
| `sockg/greatest_soc_increase` | refused | 88.0 s | 21.6 s | **20.9 s** | 24.7 s |
| `sockg/average_change_soc_stock` | refused | 85.6 s | 21.4 s | **20.3 s** | 25.1 s |
| `federation/sawgraph-spatial-hydrology-01` | refused | 62.5 s | 4.6 s | **4.6 s** | 11.4 s |
| `federation/sawgraph-hydrology-spatial_03` | refused | 38.3 s | 2.2 s | **0.49 s** | 9.3 s |
| `scales/jail-population` | 48.1 s | 29.0 s | 29.2 s | **0.45 s** | 6.6 s |
| `scales/drug-demographics` | 5.08 s | 5.30 s | 5.17 s | **1.57 s** | 6.79 s |
| `sawgraph/samples_longchain_biota` | limit | 2.9 s | 3.0 s | **3.1 s** | 6.0 s |
| `spoke-genelab/spaceflight-vs-ground-control-60day-deg` | limit | 13.4 s | 13.4 s | **13.4 s** | 12.4 s |
| `spoke-genelab/genes-expression-and-methylation-spaceflight-osd48` | 3.27 s | 1.08 s | 1.06 s | **0.55 s** | 1.93 s |
| `sockg/avg_soc_stock_by_state` | refused | 4.71 s | 4.74 s | **4.71 s** | 2.81 s |
| `prokn/list_diseases` | 3.48 s | 0.63 s | 0.62 s | **0.57 s** | 0.56 s |
| `prokn/alzheimers_associated_genes` | 3.37 s | 0.45 s | 0.45 s | **0.41 s** | 0.14 s |
| `federation/fio-spatial-facilities-in-state` | refused | 1.69 s | 0.34 s | **0.52 s** | 0.46 s |

**Asked of both the same day.** On 2026-12-15 Java was asked again, then Rust, one after the other on the same
port (`sameday/` in the data). Java was started without `-Dbeakgraph.result.cache.mb=0` this time, and its
result cache, which keeps an answer under the query as parsed, answered 31 of its second runs; so only first
runs compare. Leaving out the first query asked, where Java's run was 139 s of its starting up, over the 107
both answered: Java 671 s, Rust 500 s; Rust faster by more than 10% on 77, Java on 19; median 1.60. The
answers are those above.

The sections from here to "Asked again" are the first measurement, of `621a2c5`: where Rust started.

## Summary

- **Both answered 90 of the 114 queries; their answers are the same in all 90.** 84 come in the same order,
  4 in another order, and in 2 a `GROUP_CONCAT` joins the same values in another order.
- **Rust is faster on 51 of the 90, Java on 18, and 21 are within 10%.** The median query is 1.17 times
  faster on Rust.
- **Where Rust is faster it is typically twice as fast** (median 2.0×, middle half 1.4× to 3.5×). On the
  10 of those that take Java 100 ms or more, 1.3×: 317 s on Java, 187 s on Rust in all.
- **Where Java is faster, the 18 queries cost Rust 292 s more than Java**, 242 s of it
  `scales/booking-to-hearing` (20 s on Java, 262 s on Rust). So over the 90, Rust took 529 s and Java 367 s.
- **18 queries were answered by Java alone**: 14 that Rust cannot parse, because spargebra 0.4.9 refuses a
  prefixed name with two dots in its local part (`kwgr:administrativeRegion.USA.13`), and 4 that reached
  Rust's time limit of 300 s where Java answered in 6 to 100 s.
- **6 were answered by neither**: five call another endpoint (`SERVICE`), which Rust does not support and
  the machine's firewall mostly does not allow Java; one reaches the time limit on both.

## Setup

| | |
|---|---|
| Machine | a cloud VM: 32 cores (AMD EPYC 9V74), 251 GB of memory, Ubuntu 26.04 |
| Store | one HDF5 file, 684 GB, format v6, the registry's 48 graphs and Wikidata, each a named graph `https://purl.org/okn/frink/kg/<name>`, built by BeakGraph 0.20.0, with VoID statistics (230,693 triples in `urn:x-beakgraph:void`; this said "without" until 2026-12-14) |
| Java | BeakGraph 0.20.0, GraalVM, `-Xmx32g`, its result cache off (`-Dbeakgraph.result.cache.mb=0`), started for the test |
| Rust | BeakGraph-rs at commit `621a2c5`, the endpoint serving the store publicly |
| Both | `-endpoint <store> -base <the public URL> -timeout 300`, run as the same unprivileged user under the same firewall (its ports reachable on loopback only, outgoing connections only to UniProt's SPARQL endpoint) |

The queries are the registry's examples for 24 of its graphs, as kept for these runs: each names its
graph with `FROM <https://purl.org/okn/frink/kg/<name>>`, or the union of the graphs, so that it runs on
the combined store as written for the graph's own endpoint.

## How

A client on the same machine (`compare_okn.py`) asked each query of each endpoint over HTTP on loopback - a form POST
to `/rdf/query`, `Accept: application/sparql-results+json` - twice, the endpoints taking turns and the one
asked first changing from query to query. A run that failed was not repeated. The client gave each request
330 s; the endpoints stop a query at 300 s.

- A time is the client's, from the request to the last byte of the answer: it includes HTTP and writing the
  results, and is measured to the millisecond.
- **best** is the faster of the two runs, **first** the first. The comparison takes the best: see "How far
  to trust these".
- No answer came from a cache. Java's was off; Rust's keeps answers by the query's text, and each request
  carried a comment of its own.
- Answers were compared row by row: as a set of rows, and in order, blank nodes without their labels.

## Speed

On the 90 queries both answered, by the ratio of their best times:

| | Queries |
|---|--:|
| Rust faster by more than 10% | 51 |
| Within 10% | 21 |
| Java faster by more than 10% | 18 |

### Where Rust is faster

| | Queries | Median speed-up | Java | Rust |
|---|--:|--:|--:|--:|
| Java takes 100 ms or more | 10 | 1.3× | 317.0 s | 187.3 s |
| Java takes less than 100 ms | 41 | 2.0× | 0.49 s | 0.20 s |

The ten larger ones:

| Query | Java | Rust | Speed-up |
|---|--:|--:|--:|
| `prokn/lincs_kinase_perturbations` | 141.9 s | 40.6 s | 3.5× |
| `scales/ontology-and-nature-of-suit` | 101.4 s | 89.0 s | 1.1× |
| `scales/ontology-by-docket-entry` | 64.5 s | 51.0 s | 1.3× |
| `scales/drug-demographics` | 6.789 s | 5.077 s | 1.3× |
| `fiokg/fio-facilities-by-NAICS-Subsector` | 0.997 s | 0.683 s | 1.5× |
| `medical-device-kg/device-profile-by-product-code` | 0.369 s | 0.256 s | 1.4× |
| `evoweb/group-with-most-connections` | 0.265 s | 0.093 s | 2.8× |
| `medical-device-kg/510k-records-by-product-code` | 0.265 s | 0.224 s | 1.2× |
| `nde/dataset-count-by-agent` | 0.257 s | 0.224 s | 1.1× |
| `nde/nde-influenza-studies` | 0.172 s | 0.136 s | 1.3× |

The 41 small ones mostly take 2 to 8 ms on Java and 1 to 5 ms on Rust; at a resolution of a millisecond
their ratios (up to 71×) say little more than that.

### Where Java is faster

The 18 cost Rust 292.3 s more than Java, nearly all of it in four:

| Query | Java | Rust | Rust slower by |
|---|--:|--:|--:|
| `scales/booking-to-hearing` | 20.2 s | 261.9 s | 13× |
| `scales/jail-population` | 6.592 s | 48.1 s | 7.3× |
| `prokn/list_diseases` | 0.557 s | 3.484 s | 6.3× |
| `prokn/alzheimers_associated_genes` | 0.144 s | 3.371 s | 23× |
| `spoke-genelab/genes-expression-and-methylation-spaceflight-osd48` | 1.932 s | 3.271 s | 1.7× |
| `federation/nde-diseases-mondo-parents` | 0.096 s | 0.551 s | 5.7× |
| `spoke-genelab/human-ortholog-of-model-gene` | 0.157 s | 0.456 s | 2.9× |
| `ncipidkg/list-all-labeled-interactions` | 0.630 s | 0.852 s | 1.4× |
| ten more, each under 0.25 s on Rust | | | 1.2× to 3.0× |

## Answers

Of the 90 queries both answered:

- **84: the same rows in the same order.**
- **4: the same rows in another order**: `scales/booking-to-hearing`, `scales/drug-demographics`,
  `federation/nde-diseases-mondo-parents`, `sockg/field_location`.
- **2: the same values, a `GROUP_CONCAT` joining them in another order**:
  `federation/nde-study-mondo-xrefs` (one row, the same cross-references in another order) and
  `oard-kg/rank-diseases-given-phenotypes` (100 rows, the same once each concatenation is read as a set; rows
  of equal score also come in another order).

None of these orders is one SPARQL defines; `TODO.md` lists where Rust's solution order still differs from
the reference's.

## Not answered

**By Java only (18).**

- **14: Rust cannot parse them.** spargebra 0.4.9's rule for a prefixed name's local part takes one run of
  dots, so `kwgr:administrativeRegion.USA.13` stops at its second dot ("expected OPTIONAL"). The name is
  valid SPARQL. Seven of sockg's, three of spatialkg's, three federation queries and one of fiokg's.
- **4: Rust reached the time limit** where Java answered:

  | Query | Java | Rust |
  |---|--:|---|
  | `scales/case-duration` | 100.2 s | its answer cut off at 300 s |
  | `federation/sawgraph-samples-near-PFAS-facilities` | 46.8 s | 503 at 300 s |
  | `spoke-genelab/spaceflight-vs-ground-control-60day-deg` | 12.4 s | 503 at 310 s |
  | `sawgraph/samples_longchain_biota` | 6.008 s | no answer in 330 s |

  `samples_longchain_biota` has a pattern after a `MINUS`. The reference runs it as its `MinusJoin` rewrites
  it, once a row of the pattern before the `MINUS`; Rust takes that join's order but not its evaluation.

**By neither (6).**

- **5 call another endpoint with `SERVICE`.** Rust does not support it, and says so. Java's firewall lets it
  reach UniProt only: four `prokn` queries call other OKN endpoints and Java refuses them at once;
  `evoweb/protein-group-associated-organisms` calls UniProt and reached Java's time limit. Rust refused two
  at once and two after 2.5 s and 107 s, and reached the time limit on `prokn/protein_variant_sdoh`: it
  evaluates the rest of the pattern before it comes to the `SERVICE`.
- **1, `scales/crim-civ-overlap`**, reached the time limit on both, its answer cut off.

## How far to trust these

- **One machine, one pass.** Each query was asked twice of each endpoint, at one sitting. Nothing else used
  the machine meanwhile: its other processes used about 1% of a core, and nginx logged no public request to
  the endpoint in the hour checked.
- **The two endpoints share the operating system's file cache.** They read the same 684 GB file, of which
  about 163 GB was cached. The first to read a part of it loads it for the other, which is why the order
  changed from query to query, and why the comparison takes each one's better run.
- **First runs favour Rust a little.** Java's JVM was started just before the test; Rust's endpoint had been
  running for half an hour and had answered the first 23 queries in the attempts that were stopped (the
  first with Java's cache still on).
- **Small times are at the client's resolution.** Below about 10 ms, ratios are rough.
- **Rust's timed-out query may have run on.** `samples_longchain_biota` gave the client no answer by 330 s,
  so it may have overlapped the next query by up to half a minute.

## Every query

Times in seconds; a failure as it happened. **Java ÷ Rust** is the ratio of the best times: above 1, Rust
is faster.

- *parse error*: Rust cannot parse the query (above).
- *`SERVICE` refused*: Rust does not support `SERVICE`; Java's connection to that endpoint is not allowed.
- *time limit*: the endpoint answered 503 at 300 s.
- *cut off at the limit*: the answer was being sent when the limit came, and ended there.
- *no answer in 330 s*: the client stopped waiting.

| Query | Java best | Java first | Rust best | Rust first | Java ÷ Rust | Answers |
|---|--:|--:|--:|--:|--:|---|
| `biobricks-ice/assays-from-invitrodb` | 0.008 | 0.015 | 0.001 | 0.014 | 8.00× | same |
| `biobricks-ice/names-of-chemical-entities` | 0.024 | 0.363 | 0.004 | 0.009 | 6.00× | same |
| `cognitive-kb/citation_identifiers` | 0.005 | 0.022 | 0.001 | 0.001 | 5.00× | same |
| `cognitive-kb/concept_mappings` | 0.004 | 0.006 | 0.001 | 0.001 | 4.00× | same |
| `cognitive-kb/cross_graph_obo` | 0.006 | 0.010 | 0.001 | 0.001 | 6.00× | same |
| `dreamkg/services-available-weekend` | 0.004 | 0.021 | 0.001 | 0.001 | 4.00× | same |
| `dreamkg/services-in-more-than-one-language` | 0.005 | 0.029 | 0.001 | 0.001 | 5.00× | same |
| `evoweb/accessions-associated-with-group` | 0.004 | 0.006 | 0.001 | 0.004 | 4.00× | same |
| `evoweb/connections-to-group` | 0.004 | 0.024 | 0.001 | 0.001 | 4.00× | same |
| `evoweb/group-associated-with-gene` | 0.032 | 0.508 | 0.011 | 0.012 | 2.91× | same |
| `evoweb/group-containing-specific-accession` | 0.003 | 0.012 | 0.001 | 0.001 | 3.00× | same |
| `evoweb/group-with-most-connections` | 0.265 | 0.446 | 0.093 | 0.095 | 2.85× | same |
| `evoweb/protein-group-associated-organisms` | time limit |  | `SERVICE` refused |  |  |  |
| `evoweb/second-level-connections-to-group` | 0.003 | 0.007 | 0.001 | 0.001 | 3.00× | same |
| `federation/articles-about-abdominal-cell-types` | 0.026 | 5.726 | 0.023 | 0.050 | 1.13× | same |
| `federation/fio-spatial-facilities-in-state` | 0.456 | 2.167 | parse error |  |  |  |
| `federation/list-things-and-their-labels` | 0.004 | 0.040 | 0.001 | 0.002 | 4.00× | same |
| `federation/nde-diseases-mondo-parents` | 0.096 | 0.129 | 0.551 | 0.616 | 0.17× | same rows, other order |
| `federation/nde-study-mondo-xrefs` | 0.005 | 0.036 | 0.002 | 0.002 | 2.50× | same, but `GROUP_CONCAT` order |
| `federation/one-hundred-triples` | 0.003 | 0.012 | 0.001 | 0.003 | 3.00× | same |
| `federation/sawgraph-hydrology-spatial-04` | 0.046 | 0.281 | 0.088 | 0.115 | 0.52× | same |
| `federation/sawgraph-hydrology-spatial_03` | 9.332 | 9.505 | parse error |  |  |  |
| `federation/sawgraph-samples-near-PFAS-facilities` | 46.8 | 48.2 | time limit |  |  |  |
| `federation/sawgraph-spatial-hydrology-01` | 11.4 | 11.9 | parse error |  |  |  |
| `fiokg/fio-NAICS-classification-for-facility` | 0.003 | 0.007 | parse error |  |  |  |
| `fiokg/fio-facilities-by-NAICS-Subsector` | 0.997 | 1.327 | 0.683 | 0.789 | 1.46× | same |
| `hydrologykg/sawgraph-hydrology-02` | 0.008 | 0.015 | 0.005 | 0.014 | 1.60× | same |
| `hydrologykg/sawgraph-hydrology-04` | 0.007 | 0.009 | 0.003 | 0.039 | 2.33× | same |
| `medical-device-kg/510k-records-by-product-code` | 0.265 | 0.764 | 0.224 | 0.258 | 1.18× | same |
| `medical-device-kg/device-profile-by-product-code` | 0.369 | 0.412 | 0.256 | 0.286 | 1.44× | same |
| `medical-device-kg/maude-device-problems-by-product-code` | 0.082 | 0.103 | 0.249 | 0.259 | 0.33× | same |
| `medical-device-kg/recognized-standards-by-product-code` | 0.079 | 0.108 | 0.214 | 0.222 | 0.37× | same |
| `nasa-gesdisc-kg/count-publications-use-each-dataset` | 0.010 | 0.021 | 0.011 | 0.015 | 0.91× | same |
| `nasa-gesdisc-kg/datasets-science-keywords` | 0.002 | 0.016 | 0.001 | 0.006 | 2.00× | same |
| `nasa-gesdisc-kg/frequent-sciencekeywords-wikidata` | 0.072 | 0.108 | 0.015 | 0.017 | 4.80× | same |
| `nasa-gesdisc-kg/frequent-sciencekeywords` | 0.071 | 0.071 | 0.001 | 0.001 | 71.00× | same |
| `nasa-gesdisc-kg/publications-datasets-used` | 0.002 | 0.003 | 0.001 | 0.001 | 2.00× | same |
| `nasa-gesdisc-kg/publications-using-dataset-wikidata` | 0.002 | 0.002 | 0.001 | 0.013 | 2.00× | same |
| `nasa-gesdisc-kg/pubs-by-year-title` | 0.004 | 0.027 | 0.006 | 0.008 | 0.67× | same |
| `ncipidkg/list-all-hdac1-neighbors` | 0.002 | 0.003 | 0.001 | 0.015 | 2.00× | same |
| `ncipidkg/list-all-labeled-interactions` | 0.630 | 0.892 | 0.852 | 0.977 | 0.74× | same |
| `ncipidkg/list-all-labeled-proteins` | 0.019 | 0.022 | 0.019 | 0.030 | 1.00× | same |
| `nde/dataset-count-by-agent` | 0.257 | 0.412 | 0.224 | 0.236 | 1.15× | same |
| `nde/nde-influenza-studies` | 0.172 | 0.189 | 0.136 | 0.161 | 1.26× | same |
| `nde/nde-resources-by-count` | 0.049 | 0.080 | 0.024 | 0.024 | 2.04× | same |
| `nestkg/enriched-systems` | 0.008 | 0.013 | 0.004 | 0.007 | 2.00× | same |
| `nestkg/subsystems` | 0.004 | 0.006 | 0.003 | 0.006 | 1.33× | same |
| `nestkg/systems-for-protein` | 0.004 | 0.008 | 0.002 | 0.003 | 2.00× | same |
| `oard-kg/diseases-associated-with-phenotype` | 0.024 | 0.129 | 0.021 | 0.055 | 1.14× | same |
| `oard-kg/oard-ubergraph-concordance` | 0.018 | 0.044 | 0.019 | 0.024 | 0.95× | same |
| `oard-kg/phenotypes-associated-with-disease` | 0.018 | 0.030 | 0.019 | 0.037 | 0.95× | same |
| `oard-kg/rank-diseases-given-phenotypes` | 0.032 | 0.074 | 0.020 | 0.047 | 1.60× | same, but `GROUP_CONCAT` order |
| `pankgraph/non-acinar-cell-adhesion-regulation` | 0.002 | 0.003 | 0.001 | 0.002 | 2.00× | same |
| `prokn/alzheimers_associated_genes` | 0.144 | 0.508 | 3.371 | 3.432 | 0.04× | same |
| `prokn/gene_properties_relationships` | 0.007 | 0.021 | 0.006 | 0.008 | 1.17× | same |
| `prokn/kinase_inhibition_phosphosites` | 0.021 | 0.052 | 0.018 | 0.138 | 1.17× | same |
| `prokn/lincs_kinase_perturbations` | 141.9 | 141.9 | 40.6 | 40.8 | 3.49× | same |
| `prokn/list_diseases` | 0.557 | 0.586 | 3.484 | 3.484 | 0.16× | same |
| `prokn/protein_disease` | `SERVICE` refused |  | `SERVICE` refused |  |  |  |
| `prokn/protein_kinases` | 0.050 | 0.082 | 0.054 | 0.212 | 0.93× | same |
| `prokn/protein_opioid_abuse` | `SERVICE` refused |  | `SERVICE` refused |  |  |  |
| `prokn/protein_properties_relationships` | 0.031 | 0.040 | 0.030 | 0.042 | 1.03× | same |
| `prokn/protein_variant_disease` | `SERVICE` refused |  | `SERVICE` refused |  |  |  |
| `prokn/protein_variant_sdoh` | `SERVICE` refused |  | time limit |  |  |  |
| `ruralkg/find_nibrs_justice_topics_to_variables` | 0.011 | 0.014 | 0.005 | 0.011 | 2.20× | same |
| `ruralkg/find_nsduh_variables_that_mention_substances` | 0.016 | 0.020 | 0.023 | 0.033 | 0.70× | same |
| `ruralkg/list-providers` | 0.052 | 0.287 | 0.143 | 0.209 | 0.36× | same |
| `ruralkg/list-substances` | 0.002 | 0.003 | 0.001 | 0.001 | 2.00× | same |
| `ruralkg/mental_health_service_categories` | 0.002 | 0.003 | 0.002 | 0.002 | 1.00× | same |
| `ruralkg/rural_counties_rucc_7_9` | 0.011 | 0.013 | 0.010 | 0.015 | 1.10× | same |
| `ruralkg/telehealth_treatment_providers` | 0.041 | 0.041 | 0.072 | 0.077 | 0.57× | same |
| `sawgraph/samples_longchain_biota` | 6.008 | 6.115 | no answer in 330 s |  |  |  |
| `scales/booking-to-hearing` | 20.2 | 22.9 | 261.9 | 261.9 | 0.08× | same rows, other order |
| `scales/case-duration` | 100.2 | 134.0 | cut off at the limit |  |  |  |
| `scales/crim-civ-overlap` | cut off at the limit |  | cut off at the limit |  |  |  |
| `scales/distinct-judges` | 0.002 | 0.006 | 0.002 | 0.035 | 1.00× | same |
| `scales/drug-demographics` | 6.789 | 7.079 | 5.077 | 5.077 | 1.34× | same rows, other order |
| `scales/ifp-data` | 3.840 | 4.351 | 3.496 | 3.854 | 1.10× | same |
| `scales/jail-population` | 6.592 | 7.092 | 48.1 | 48.1 | 0.14× | same |
| `scales/ontology-and-nature-of-suit` | 101.4 | 103.7 | 89.0 | 89.0 | 1.14× | same |
| `scales/ontology-by-docket-entry` | 64.5 | 64.5 | 51.0 | 51.0 | 1.26× | same |
| `scales/scales-ontology-event-labels` | 0.002 | 0.007 | 0.001 | 0.004 | 2.00× | same |
| `securechainkg/ffmpeg-dependencies` | 0.002 | 0.008 | 0.002 | 0.004 | 1.00× | same |
| `securechainkg/ffmpeg-vulnerabilities` | 0.001 | 0.002 | 0.001 | 0.011 | 1.00× | same |
| `sockg/average_change_soc_stock` | 25.1 | 25.4 | parse error |  |  |  |
| `sockg/average_soc_stock_0_30cm` | 5.958 | 5.996 | parse error |  |  |  |
| `sockg/avg_soc_stock_by_state` | 2.808 | 2.823 | parse error |  |  |  |
| `sockg/avg_temp_increase` | 13.1 | 14.8 | 13.2 | 13.5 | 0.99× | same |
| `sockg/biomassCarbohydrate` | 0.354 | 0.371 | 0.355 | 0.537 | 1.00× | same |
| `sockg/field_location` | 0.004 | 0.008 | 0.003 | 0.050 | 1.33× | same rows, other order |
| `sockg/fields_in_texas` | 0.002 | 0.003 | 0.002 | 0.003 | 1.00× | same |
| `sockg/fields_on_sites` | 0.003 | 0.005 | 0.003 | 0.009 | 1.00× | same |
| `sockg/greatest_soc_increase` | 24.7 | 25.3 | parse error |  |  |  |
| `sockg/harvest_fraction` | 0.916 | 0.991 | 0.968 | 0.968 | 0.95× | same |
| `sockg/location` | 0.101 | 0.126 | 0.202 | 0.209 | 0.50× | same |
| `sockg/soc_stock` | 0.410 | 0.412 | parse error |  |  |  |
| `sockg/sock_stock_for_treatmnent_id` | 0.410 | 0.412 | parse error |  |  |  |
| `sockg/soilBiologicalSample` | 0.163 | 0.168 | 0.178 | 0.180 | 0.92× | same |
| `sockg/soil_samples` | 0.073 | 0.076 | parse error |  |  |  |
| `sockg/water_sample` | 0.028 | 0.032 | 0.033 | 0.034 | 0.85× | same |
| `sockg/who_works_agcros` | 0.005 | 0.015 | 0.006 | 0.093 | 0.83× | same |
| `spatialkg/sawgraph-spatial-01` | 1.696 | 1.782 | parse error |  |  |  |
| `spatialkg/sawgraph-spatial-02` | 0.003 | 0.006 | parse error |  |  |  |
| `spatialkg/sawgraph-spatial-03` | 0.002 | 0.003 | 0.001 | 0.007 | 2.00× | same |
| `spatialkg/sawgraph-spatial-04` | 0.016 | 0.017 | parse error |  |  |  |
| `spoke-genelab/genes-expression-and-methylation-spaceflight-osd48` | 1.932 | 1.932 | 3.271 | 3.564 | 0.59× | same |
| `spoke-genelab/human-ortholog-of-model-gene` | 0.157 | 0.917 | 0.456 | 0.553 | 0.34× | same |
| `spoke-genelab/spaceflight-vs-ground-control-60day-deg` | 12.4 | 12.5 | time limit |  |  |  |
| `spoke-okn/compounds-downregulating-alzheimers-genes` | 0.003 | 0.008 | 0.003 | 0.019 | 1.00× | same |
| `spoke-okn/compounds-treating-rheumatoid-arthritis` | 0.002 | 0.003 | 0.002 | 0.006 | 1.00× | same |
| `spoke-okn/drugs-for-sdoh-associated-diseases` | 0.003 | 0.010 | 0.002 | 0.003 | 1.50× | same |
| `ubergraph/abdominal-cell-types` | 0.011 | 0.013 | 0.008 | 0.036 | 1.38× | same |
| `ubergraph/adrenal-gland` | 0.002 | 0.004 | 0.001 | 0.002 | 2.00× | same |
| `ubergraph/processes-that-output-glucose` | 0.001 | 0.002 | 0.001 | 0.011 | 1.00× | same |

## Asked again, 2026-12-14, after the joins were made the reference's

The same 114 queries, asked twice each of BeakGraph-rs built after `b6d079c` with what `CHANGELOG.md`
lists since (joins and their order as the reference runs them, filters placed and disjunctions run as
Jena's optimizer places and runs them, `SERVICE` refused at once, the result cache off) on a test
endpoint on the same machine, against Java's runs above.

| | Before | After |
|---|--:|--:|
| Answered by both | 90 | 107 |
| By Java alone | 18 | 1 |
| By neither | 6 | 6 |
| Rust faster by more than 10% | 51 | 60 |
| Within 10% | 21 | 20 |
| Java faster by more than 10% | 18 | 27 |
| Median, Java ÷ Rust | 1.17 | 1.16 |

Of the 107: 99 the same rows in the same order, 6 the same rows in another, and the 2 that differed
before - a `GROUP_CONCAT` order, and which 100 groups a `LIMIT` keeps of a `GROUP BY` without an order.

- **Now answered** (Java, Rust): `scales/case-duration` 100.2 s, 21.0 s; `sawgraph/samples_longchain_biota`
  6.0 s, 2.9 s; `spoke-genelab/spaceflight-vs-ground-control-60day-deg` 12.4 s, 13.4 s; the 14 that Rust
  could not parse, among them `sockg/average_soc_stock_0_30cm` 6.0 s, 4.5 s,
  `federation/fio-spatial-facilities-in-state` 0.46 s, 1.7 s, and slower than Java
  `federation/sawgraph-spatial-hydrology-01` 11.4 s, 62.5 s, `federation/sawgraph-hydrology-spatial_03`
  9.3 s, 38.3 s, `sockg/greatest_soc_increase` 24.7 s, 88.0 s, `sockg/average_change_soc_stock` 25.1 s,
  85.6 s.
- **Faster than before**: `prokn/list_diseases` 3.5 s to 0.63 s (Java 0.56 s),
  `prokn/alzheimers_associated_genes` 3.4 s to 0.45 s (0.14 s), `scales/jail-population` 48 s to 29 s
  (6.6 s), `spoke-genelab/genes-expression-and-methylation-spaceflight-osd48` 3.3 s to 1.1 s (1.9 s).
- **Slower than before**: `prokn/lincs_kinase_perturbations` 40.6 s to 111 s (Java 142 s): Jena runs its
  `UNION` and the pattern after it once a row of what is before them, 583,124 rows, and so does Rust
  now; a hash join, as before, computed the pattern once.
- **Still Java's alone**: `federation/sawgraph-samples-near-PFAS-facilities` (47 s), at Rust's 300 s limit:
  its order is the reference's, its cost the rows' (all before a sort).
- **Still the most Rust loses**: `scales/booking-to-hearing` 20 s, 261 s: its subquery, a `MIN` of dates
  grouped by 365,026 keys, takes 253 s of it.

Over the 107, Rust took 895 s and Java 568 s; over the 90 answered before, Rust took 570 s, 529 s before.

**Since, 2026-12-15**: `sockg/greatest_soc_increase` and `sockg/average_change_soc_stock` answer in 21.3 s
each, from 84 s (Java 24.7 s, 25.1 s), the same rows in the same order: a join Jena hashes was run once a
row once a filter had been placed into its side, its grouped subquery evaluated 18 times. Asked again from
the command line, the 114 give the answers above, query for query. A build with fat LTO, one codegen unit
and `x86-64-v4` was 1 to 2% faster on 18 of them, and is not used.

**Then, profiled** (`perf` on the same machine): the union graph's reads made an index lookup in each of the 49
graphs once a row, where the reference looks only in the graphs that hold the pattern's predicate and
object; and `MIN` of dates was left to the evaluator, where the reference's `GroupOnIds` takes it on ids in
workers. Both are the reference's now (`CHANGELOG.md`). From the command line, the same answers as above,
query for query, and PFAS answered with Java's rows in Java's order:

| Query | Rust before | Rust now | Java |
|---|--:|--:|--:|
| `scales/booking-to-hearing` | 261 s | 19.0 s | 20.2 s |
| `federation/sawgraph-spatial-hydrology-01` | 62.5 s | 5.0 s | 11.4 s |
| `federation/sawgraph-hydrology-spatial_03` | 38.3 s | 2.6 s | 9.3 s |
| `federation/sawgraph-samples-near-PFAS-facilities` | past 300 s | 77.4 s | 46.9 s |
| `federation/fio-spatial-facilities-in-state` | 1.7 s | 0.83 s | 0.46 s |
| `federation/nde-diseases-mondo-parents` | 0.77 s | 0.42 s | 0.10 s |

Both answer 108. Taking these and the sockg two from the command line (which adds some 0.4 s of start-up
to each) and the rest from the endpoint as above: Rust faster by more than 10% on 64, Java on 23, 21
within; Rust took 504 s, Java 615 s; the median of Java's time over Rust's is 1.21. Of Java's 57 s ahead
on its 23, PFAS is 30.5 s and `scales/jail-population` 22.4 s (dates parsed in its filters once a row).

## The data

On the machine the runs were made on, not in this repository, in a working directory `okn-compare/`:
`runs.tsv` the first asking (one line a run: query, endpoint,
run, status, seconds, rows, digests of the rows as a set and in order), every answer under `java/` and
`rust/`; `new6/runs.tsv` the second; `sameday/java/` and `sameday/rust/` the third, with their answers, and
`sameday/log` how the endpoints were started; `sameday2/rust/` to `sameday15/rust/` the later builds
alone (`sameday6/` a build since fixed); the queries as asked, `q/`. The clients,
`compare_okn.py` and `compare_any.py` (any number of endpoints), `sameday.sh`, which ran the third,
`rustonly.sh`, and `colstats.py`, which makes a column of the progress table from a run and Java's
times (`okn-compare/progress.tsv`), are beside it.
