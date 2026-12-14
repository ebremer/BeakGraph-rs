# IRI writer escapes control characters only below decimal 20: U+0014 to U+001F are written raw

**Component:** RIOT output (`org.apache.jena.riot.out.quoted.QuotedURI`)
**Version:** Jena 6.2.0 (Java 25)

## What happens

When Jena writes an IRI between `<` and `>`, it escapes a control character as `\uXXXX` only if the
character is below **decimal** 20 (U+0014). The characters U+0014 to U+001F go out raw. The N-Triples,
N-Quads and Turtle writers all do this. Their grammars exclude `#x00-#x20` from `IRIREF`:

```
IRIREF ::= '<' ([^#x00-#x20<>"{}|^`\] | UCHAR)* '>'
```

So the output is not N-Triples (or N-Quads, or Turtle). A parser that follows the grammar refuses it.
Jena's own parser reads it back, so a round trip through Jena does not show the problem. The space
(U+0020) is escaped, because the writer handles it separately.

## Reproduce

```java
import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import org.apache.jena.graph.*;
import org.apache.jena.riot.*;
import org.apache.jena.sparql.graph.GraphFactory;

public class NTriplesControlChars {
    public static void main(String... a) {
        Graph g = GraphFactory.createDefaultGraph();
        Node p = NodeFactory.createURI("http://example/p");
        for (char c : new char[] {0x13, 0x14, 0x1F, 0x20}) {
            g.add(NodeFactory.createURI("http://example/s" + Integer.toHexString(c) + "-" + c + "-"), p, p);
        }
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        RDFDataMgr.write(out, g, RDFFormat.NTRIPLES);
        // Show raw control characters visibly; escapes stay as written.
        StringBuilder sb = new StringBuilder();
        for (char c : out.toString(StandardCharsets.UTF_8).toCharArray()) {
            if (c < 0x20 && c != '\n') sb.append(String.format("[raw U+%04X]", (int) c)); else sb.append(c);
        }
        System.out.print(sb);
    }
}
```

Output with Jena 6.2.0:

```
<http://example/s20- -> <http://example/p> <http://example/p> .
<http://example/s1f-[raw U+001F]-> <http://example/p> <http://example/p> .
<http://example/s14-[raw U+0014]-> <http://example/p> <http://example/p> .
<http://example/s13-\u0013-> <http://example/p> <http://example/p> .
```

U+0013 is escaped. U+0014 and U+001F are not. With `RDFFormat.NQUADS` and `RDFFormat.TURTLE` the
output is the same.

## Cause

`QuotedURI.isControlChar` compares against decimal 20. The compiled class in jena-arq 6.2.0
(`javap -c -p org.apache.jena.riot.out.quoted.QuotedURI`) has:

```
private static boolean isControlChar(char);
     0: iload_0
     1: bipush        20
     3: if_icmpge     10
     6: iconst_1
     7: goto          11
    10: iconst_0
    11: ireturn
```

That is `return c < 20;`. `driverWriteBadChars`, which `writeUnicodeEscapeBadChars` and the N-Triples
formatter use (`NodeFormatterNT.formatURI` -> `QuotedURI.writeURI` -> `systemWriteUnicodeURI`), escapes
a character when `isControlChar(c)` is true, or when it is one of space, `"`, `<`, `>`, `\`, `^`,
`` ` ``, `{`, `|`, `}` or DEL. Every other character is written as it is. The same predicate also
decides which characters the warning text displays as escapes (`writeDisplayUnicodeControlChars`).

## Fix

One line in `QuotedURI.isControlChar`: compare against hexadecimal 20.

```java
private static boolean isControlChar(char c) { return c < 0x20; }
```

(Space is already in the writer's own list of characters to escape, so `0x20` itself needs no further
change.)
