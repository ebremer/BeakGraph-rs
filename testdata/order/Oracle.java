import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import org.apache.jena.graph.Node;
import org.apache.jena.graph.Triple;
import org.apache.jena.riot.Lang;
import org.apache.jena.riot.RDFParser;
import org.apache.jena.riot.system.StreamRDFBase;
import org.apache.jena.sparql.expr.NodeValue;
import org.apache.jena.sparql.expr.ValueSpace;
import com.ebremer.beakgraph.core.lib.NodeComparator;
import com.ebremer.beakgraph.core.lib.NodeValues;

/**
 * The reference's term order, asked directly: reads N-Triples (one statement a line; the objects
 * are the terms), and writes one line a term - the value space the reference gives it, then its
 * comparison with every later term as a string of '<', '=' and '>'.
 */
public class Oracle {
    public static void main(String[] a) throws Exception {
        List<String> lines = Files.readAllLines(Paths.get(a[0]), StandardCharsets.UTF_8);
        List<Node> nodes = new ArrayList<>();
        for (String line : lines) {
            if (line.isBlank() || line.startsWith("VERSION") || line.startsWith("#")) continue;
            RDFParser.fromString(line, Lang.NT).parse(new StreamRDFBase() {
                @Override public void triple(Triple t) { nodes.add(t.getObject()); }
            });
        }
        try (PrintWriter out = new PrintWriter(new OutputStreamWriter(new FileOutputStream(a[1]), StandardCharsets.UTF_8))) {
            for (int i = 0; i < nodes.size(); i++) {
                Node n = nodes.get(i);
                String space;
                try {
                    NodeValue nv = NodeValues.of(n);
                    space = ValueSpace.valueSpace(nv).toString() + "/" + nv.getClass().getSimpleName();
                } catch (RuntimeException e) {
                    space = "THROWS/" + e.getClass().getSimpleName();
                }
                StringBuilder sb = new StringBuilder(space).append(' ');
                for (int j = i + 1; j < nodes.size(); j++) {
                    int c;
                    try { c = NodeComparator.INSTANCE.compare(n, nodes.get(j)); } catch (RuntimeException e) { sb.append('!'); continue; }
                    sb.append(c < 0 ? '<' : c > 0 ? '>' : '=');
                }
                out.println(sb);
            }
        }
        System.out.println(nodes.size() + " terms");
    }
}
