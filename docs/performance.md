# Performance

BeakGraph-rs against the Java reference on a real workload: the 114 example queries of the NSF Open
Knowledge Network (OKN) registry, over one store of OKN's 48 graphs and Wikidata. The full record, run
by run, with every change and what it did, is
[`COMPARISON.md`](https://github.com/ebremer/BeakGraph-rs/blob/main/COMPARISON.md).

## Where it stands

Over the 108 queries both answer (2026-12-16):

| | |
|---|--:|
| BeakGraph-rs's time, Java's | **44 s, 615 s** |
| BeakGraph-rs faster by more than 10% | 100 |
| Within 10% | 7 |
| Java faster by more than 10% | 1 |
| Median of Java's time over BeakGraph-rs's | 3.0 |

The one query Java is faster on takes 0.22 s in the run and 0.08 s asked alone, against Java's 0.14 s:
its place in the order of the run.

Where the difference is largest:

| Query | BeakGraph-rs | Java |
|---|--:|--:|
| `prokn/lincs_kinase_perturbations` | 1.8 s | 141.9 s |
| `scales/ontology-and-nature-of-suit` | 4.4 s | 101.4 s |
| `scales/case-duration` | 3.9 s | 100.2 s |
| `scales/ontology-by-docket-entry` | 2.8 s | 64.5 s |
| `federation/sawgraph-samples-near-PFAS-facilities` | 3.5 s | 46.8 s |
| `sockg/average_change_soc_stock` | 3.9 s | 25.1 s |
| `sockg/greatest_soc_increase` | 3.9 s | 24.7 s |
| `scales/booking-to-hearing` | 3.4 s | 20.2 s |
| `spoke-genelab/spaceflight-vs-ground-control-60day-deg` | 0.3 s | 12.4 s |

The answers are the reference's: of the 108, 100 are the same rows in the same order and 6 the same rows
in another order; the other 2 differ only where the query leaves the result open (the order
`GROUP_CONCAT` joins in, and which 100 groups a `LIMIT` keeps of a `GROUP BY` without an order). The
6 queries neither answers call another endpoint (`SERVICE`, five) or reach the 300 s limit on both.

## Where it started

The first build that ran the workload, on 2026-12-14, took 9.6 times Java's time (5,929 s against 615 s,
counting a query it could not answer at the 300 s limit) and could not answer 18 of the queries. The
gains since came from the planning and the evaluation, not from the format, which is unchanged:

- index lookups that read less of the index, and a dictionary cache that keeps what it is given;
- the reference's join order from the store's statistics, filters placed where it places them, joins
  hashed where that is cheaper, a read of several graphs only in those that hold a pattern's predicate;
- aggregates over joins computed on the stored ids, on every core (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`,
  `GROUP_CONCAT`), and a grouped subquery made only for the keys it is joined with;
- a query split among workers at its first pattern's rows, its answer streamed as they write it;
- rewrites that keep the answer and its order but do less: a `MINUS` checked once a row as a `NOT
  EXISTS` where the two agree, each part of a pattern cut by a cross product run once.

None is specific to this data: each is a general rewrite or plan, tested on small synthetic stores against
the answers the unplanned evaluation gives. Which shapes got a fast path first was decided by which of
these queries were slow, and the limits were tuned on this machine.

## How it was measured

| | |
|---|---|
| Machine | an Azure VM: 32 cores (AMD EPYC 9V74), 251 GB of memory, Ubuntu 26.04 |
| Store | 684 GB, BeakGraph format v6, OKN's 48 graphs and Wikidata, each a named graph, built by BeakGraph 0.20.0 with VoID statistics |
| Java | BeakGraph 0.20.0, GraalVM, `-Xmx32g` |
| Both | `-endpoint <store> -timeout 300`, the result cache off, on the same machine and store |

Each query was asked of each endpoint over HTTP on loopback, `Accept: application/sparql-results+json`,
twice; the time is the faster of the two, to the last byte of the answer. Java's times are its best of two
on 2026-12-14; BeakGraph-rs's are of the build named in the last column of the record.
