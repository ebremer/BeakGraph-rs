import com.ebremer.beakgraph.core.lib.NodeComparator;
import java.util.*;
import org.apache.jena.datatypes.xsd.XSDDatatype;
import org.apache.jena.graph.Node;
import org.apache.jena.graph.NodeFactory;

public class CycleSearchDates {
    public static void main(String... args) {
        org.apache.jena.sys.JenaSystem.init();
        String[] tzs = {"", "Z", "+02:00", "-02:00", "+14:00", "-14:00"};
        Map<String, List<Node>> kinds = new LinkedHashMap<>();
        List<Node> days = new ArrayList<>(), months = new ArrayList<>(), mds = new ArrayList<>(), times = new ArrayList<>();
        for (String tz : tzs) {
            for (String d : new String[] {"01", "02", "15", "28", "30", "31"}) days.add(NodeFactory.createLiteralDT("---" + d + tz, XSDDatatype.XSDgDay));
            for (String m : new String[] {"01", "02", "06", "11", "12"}) months.add(NodeFactory.createLiteralDT("--" + m + tz, XSDDatatype.XSDgMonth));
            for (String md : new String[] {"01-01", "01-31", "02-01", "02-28", "02-29", "03-01", "12-01", "12-31"}) mds.add(NodeFactory.createLiteralDT("--" + md + tz, XSDDatatype.XSDgMonthDay));
            for (String t : new String[] {"00:00:00", "01:00:00", "12:00:00", "22:00:00", "23:00:00", "24:00:00"}) times.add(NodeFactory.createLiteralDT(t + tz, XSDDatatype.XSDtime));
        }
        List<Node> dates = new ArrayList<>(), dts = new ArrayList<>(), years = new ArrayList<>();
        for (String tz : new String[] {"", "Z", "+02:00", "-02:00", "+12:00", "-12:00", "+14:00", "-14:00", "+13:00", "-11:00"}) {
            for (String d : new String[] {"2019-12-31", "2020-01-01", "2020-01-02", "2020-01-03"}) {
                dates.add(NodeFactory.createLiteralDT(d + tz, XSDDatatype.XSDdate));
                for (String t : new String[] {"T00:00:00", "T12:00:00", "T23:00:00", "T24:00:00"}) dts.add(NodeFactory.createLiteralDT(d + t + tz, XSDDatatype.XSDdateTime));
            }
            for (String y : new String[] {"2019", "2020", "2021"}) years.add(NodeFactory.createLiteralDT(y + tz, XSDDatatype.XSDgYear));
        }
        kinds.put("date", dates); kinds.put("dateTime", dts); kinds.put("gYear", years);
        NodeComparator c = NodeComparator.INSTANCE;
        for (var e : kinds.entrySet()) {
            List<Node> l = e.getValue();
            int found = 0;
            outer:
            for (Node a : l) for (Node b : l) {
                if (c.compare(a, b) >= 0) continue;
                for (Node x : l) {
                    if (c.compare(b, x) < 0 && c.compare(x, a) < 0) {
                        System.out.println(e.getKey() + " cycle: " + a.getLiteralLexicalForm() + " < " + b.getLiteralLexicalForm() + " < " + x.getLiteralLexicalForm() + " < " + a.getLiteralLexicalForm());
                        if (++found >= 4) break outer;
                    }
                }
            }
            if (found == 0) System.out.println(e.getKey() + ": no cycle among " + l.size());
        }
    }
}
