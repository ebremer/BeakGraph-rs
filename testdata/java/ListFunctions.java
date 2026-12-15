import org.apache.jena.sparql.function.FunctionRegistry;
import org.apache.jena.sys.JenaSystem;

/**
 * Prints, one a line and sorted, the IRI of every function the reference's
 * SPARQL engine has: Jena's global function registry, as BeakGraph 0.20.0's
 * endpoint starts it, and the one function BeakGraph adds to its own copy of
 * it, {@code geof:sfIntersects} ({@code BGDatasetGraph.BGFunctions}). A call
 * of any other IRI is bound to nothing: an error in its expression.
 *
 * <pre>
 * java -cp BeakGraph-0.20.0.jar ListFunctions.java > crates/beakgraph/src/sparql/jena-functions.txt
 * </pre>
 */
public class ListFunctions {
    public static void main(String[] args) {
        JenaSystem.init();
        java.util.TreeSet<String> uris = new java.util.TreeSet<>();
        FunctionRegistry.get().keys().forEachRemaining(uris::add);
        uris.add("http://www.opengis.net/def/function/geosparql/sfIntersects");
        StringBuilder out = new StringBuilder();
        uris.forEach(u -> out.append(u).append('\n'));
        System.out.print(out);
    }
}
