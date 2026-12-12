import com.ebremer.beakgraph.BG;
import com.ebremer.beakgraph.core.BeakGraph;
import java.net.URI;
import org.apache.jena.query.QueryExecution;
import org.apache.jena.query.ResultSet;

/**
 * Opens a store over HTTP with the reference reader (BeakGraph 0.20.0's
 * {@code BG.getBeakGraph(URI)}, which reads by range requests: an HDF5 file
 * by its bytes, a Zarr store by its keys) and prints, for each query given,
 * the value of its first variable in its first row - for the endpoint test
 * to hold to what the store says read locally.
 *
 * <pre>java -cp BeakGraph-0.20.0.jar RemoteOpen.java http://host:port/store.h5 "SELECT (COUNT(*) AS ?n) {...}" ...</pre>
 */
public class RemoteOpen {
    public static void main(String[] args) throws Exception {
        try (BeakGraph bg = BG.getBeakGraph(URI.create(args[0]))) {
            for (int i = 1; i < args.length; i++) {
                try (QueryExecution qe = QueryExecution.dataset(bg.getDataset()).query(args[i]).build()) {
                    ResultSet rs = qe.execSelect();
                    String var = rs.getResultVars().get(0);
                    System.out.println(rs.hasNext() ? rs.next().get(var).asNode().getLiteralLexicalForm() : "");
                }
            }
        }
    }
}
