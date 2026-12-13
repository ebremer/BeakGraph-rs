import java.nio.file.*;
import java.util.*;
import org.apache.jena.rdf.model.*;
import org.apache.jena.riot.*;
import org.apache.jena.riot.lang.LabelToNode;

/** Each NN.nt in a directory written by Jena's pretty Turtle writer as NN.ref.ttl; prefixes from "# prefix p: <iri>" lines. */
public class Pretty {
    public static void main(String[] args) throws Exception {
        try (var files = Files.list(Path.of(args[0]))) {
            for (Path nt : files.filter(p -> p.toString().endsWith(".nt")).sorted().toList()) {
                Model m = ModelFactory.createDefaultModel();
                RDFParser.source(nt).lang(Lang.NTRIPLES).labelToNode(LabelToNode.createUseLabelAsGiven()).parse(m.getGraph());
                for (String line : Files.readAllLines(nt)) {
                    if (line.startsWith("# prefix ")) {
                        String rest = line.substring(9);
                        int colon = rest.indexOf(": <");
                        m.setNsPrefix(rest.substring(0, colon), rest.substring(colon + 3, rest.length() - 1));
                    }
                }
                Path out = Path.of(nt.toString().replace(".nt", ".ref.ttl"));
                try (var o = Files.newOutputStream(out)) {
                    RDFDataMgr.write(o, m, RDFFormat.TURTLE_PRETTY);
                }
            }
        }
    }
}
