# DESCRIBE fails with "null for graph name" when the resource is in a graph named by a blank node

**Component:** ARQ (`org.apache.jena.sparql.core.describe.DescribeBNodeClosure`)
**Version:** Jena 6.2.0 (Java 25)

## What happens

`DESCRIBE` of a resource that is the subject of a statement in a named graph whose name is a blank node
fails with `ARQException: null for graph name`. A dataset may name a graph with a blank node (TriG
`_:g { ... }`, RDF 1.1 Datasets). Fuseki answers such a query with HTTP 500.

## Reproduce

`d.trig`:

```
PREFIX : <http://example/>
:s :p :o .
_:g { :s :q "in a graph named by a blank node" . }
```

```
$ sparql --data d.trig "DESCRIBE <http://example/s>"
org.apache.jena.sparql.ARQException: null for graph name
	at org.apache.jena.sparql.core.DatasetImpl.checkGraphName(DatasetImpl.java:284)
	at org.apache.jena.sparql.core.DatasetImpl.getNamedModel(DatasetImpl.java:178)
	at org.apache.jena.sparql.core.describe.DescribeBNodeClosure.describe(DescribeBNodeClosure.java:77)
	at org.apache.jena.sparql.exec.QueryExecDataset.describe(QueryExecDataset.java:306)
	...
```

With `:g { ... }` (a graph named by an IRI) in place of `_:g { ... }`, the same command prints both
statements about `:s`.

The same in Java:

```java
import org.apache.jena.query.*;
import org.apache.jena.riot.*;

public class DescribeBlankGraph {
    public static void main(String... a) {
        Dataset ds = DatasetFactory.create();
        RDFParser.fromString("""
            PREFIX : <http://example/>
            :s :p :o .
            _:g { :s :q "in a graph named by a blank node" . }
            """, Lang.TRIG).parse(ds);
        try (QueryExecution qe = QueryExecution.dataset(ds).query("DESCRIBE <http://example/s>").build()) {
            qe.execDescribe().write(System.out, "N-TRIPLES");   // ARQException: null for graph name
        }
    }
}
```

## Cause

`DescribeBNodeClosure.describe` finds the graphs the resource is in with
`SELECT DISTINCT ?g { GRAPH ?g { ?s ?p ?o } }` and then takes each one by its URI:

```java
String gName = qs.getResource("g").getURI();   // null when ?g is a blank node
Model model = dataset.getNamedModel(gName);     // DatasetImpl.checkGraphName(null) throws
```

## Fix

Take the graph by its node; `Dataset.getNamedModel(Resource)` exists for this:

```java
Model model = dataset.getNamedModel(qs.getResource("g"));
```

## Related: a per-dataset describe registry is not consulted

An application cannot work around this for one dataset only: `QueryExecDataset.describe` reads the
global registry (`DescribeHandlerRegistry.get()`), and `DescribeHandlerRegistry.get(Context)` ignores
its argument. Once it has checked the argument for null, it returns the registry held in
`ARQ.getContext()`, not in the context it was given. So a registry set with
`DescribeHandlerRegistry.set(datasetContext, ...)` is never used.
