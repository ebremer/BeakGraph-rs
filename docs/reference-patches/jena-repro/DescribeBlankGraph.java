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
            qe.execDescribe().write(System.out, "N-TRIPLES");
        }
    }
}
