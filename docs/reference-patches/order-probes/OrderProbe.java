import com.ebremer.beakgraph.core.lib.NodeComparator;
import org.apache.jena.datatypes.xsd.XSDDatatype;
import org.apache.jena.graph.Node;
import org.apache.jena.graph.NodeFactory;

public class OrderProbe {
    static Node lit(String s) {
        String[] p = s.split("\\^\\^");
        XSDDatatype dt = switch (p[1]) {
            case "time" -> XSDDatatype.XSDtime; case "gDay" -> XSDDatatype.XSDgDay;
            case "gMonth" -> XSDDatatype.XSDgMonth; case "gMonthDay" -> XSDDatatype.XSDgMonthDay; case "date" -> XSDDatatype.XSDdate; case "dateTime" -> XSDDatatype.XSDdateTime; case "gYear" -> XSDDatatype.XSDgYear;
            default -> throw new IllegalArgumentException(p[1]); };
        return NodeFactory.createLiteralDT(p[0], dt);
    }
    public static void main(String... args) {
        org.apache.jena.sys.JenaSystem.init();
        for (String a : args) {
            String[] pr = a.split(" vs ");
            int c = NodeComparator.INSTANCE.compare(lit(pr[0]), lit(pr[1]));
            System.out.println(pr[0] + (c < 0 ? "  <  " : c > 0 ? "  >  " : "  =  ") + pr[1]);
        }
    }
}
