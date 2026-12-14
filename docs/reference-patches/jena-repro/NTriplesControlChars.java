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
        // Show control characters visibly: a raw one as [U+XXXX], an escape stays as written.
        StringBuilder sb = new StringBuilder();
        for (char c : out.toString(StandardCharsets.UTF_8).toCharArray()) {
            if (c < 0x20 && c != '\n') sb.append(String.format("[raw U+%04X]", (int) c)); else sb.append(c);
        }
        System.out.print(sb);
        // Read it back, strictly and with the default profile.
        for (boolean strict : new boolean[] {false, true}) {
            try {
                Graph back = GraphFactory.createDefaultGraph();
                RDFParser.fromString(out.toString(StandardCharsets.UTF_8), Lang.NTRIPLES).strict(strict).parse(back);
                System.out.println("read back (strict=" + strict + "): " + back.size() + " triples");
            } catch (RuntimeException e) {
                System.out.println("read back (strict=" + strict + "): " + e.getMessage());
            }
        }
    }
}
