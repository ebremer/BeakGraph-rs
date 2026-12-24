import org.apache.jena.sparql.expr.ExprEvalException;
import org.apache.jena.sparql.expr.NodeValue;
import org.apache.jena.sparql.expr.nodevalue.XSDFuncOp;
import org.apache.jena.sys.JenaSystem;

/**
 * Prints what the reference's SPARQL {@code REPLACE} (Jena's
 * {@code XSDFuncOp.strReplace}) makes of texts, patterns and replacements:
 * one a line, a tab between the text, the pattern, the replacement and the
 * result, {@code !} where it is an error; a backslash, a tab and a line's end
 * in one of them as {@code \\}, {@code \t} and {@code \n}. The patterns are
 * such as Java's and Rust's regular expressions read alike: what differs is
 * how the replacement is read and where an empty match is replaced.
 *
 * <pre>
 * java -cp BeakGraph-0.20.0.jar Replace.java > testdata/java/replace.txt
 * </pre>
 */
public class Replace {
    static final String[] TEXTS = {"", "abab", "abcabc", "baac", "aaa", "caf\u00e9 \u0416\u0416", "x$y\\z", "line\nline", "0123456789ab"};
    static final String[] PATTERNS = {"b", "(a)", "(a)(b)?", "(b)|(a)", "", "a*", "z*", "a*?", "(?<n>[a-c])(?<m2>.)", "zzz", "^", "$", "\\$",
        "[^a]*", ".*", "\\b", "(a|b*)", "()", "(0)(1)(2)(3)(4)(5)(6)(7)(8)(9)(a)(b)"};
    static final String[] REPLACEMENTS = {"", "-", "$0", "$1", "$1x", "$1$2", "$12", "$123", "$2x", "$01", "$00", "$9", "$n", "${n}x", "${m2}${n}",
        "${1}x", "${}", "${n", "${n$m2}", "${no}", "$ {n}", "$$", "$$x", "x$", "\\$1x", "\\\\", "\\\\$1", "\\", "a\\", "\\n", "[$0]\\[", "$-1",
        "\u00e9$0\u0416", "\\\u00e9"};

    static String escaped(String s) {
        return s.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n");
    }

    public static void main(String[] args) {
        JenaSystem.init();
        StringBuilder out = new StringBuilder();
        for (String text : TEXTS) {
            for (String pattern : PATTERNS) {
                for (String replacement : REPLACEMENTS) {
                    String result;
                    try {
                        NodeValue made = XSDFuncOp.strReplace(NodeValue.makeString(text), NodeValue.makeString(pattern), NodeValue.makeString(replacement));
                        result = escaped(made.getString());
                    } catch (ExprEvalException e) {
                        result = "!";
                    }
                    out.append(escaped(text)).append('\t').append(escaped(pattern)).append('\t').append(escaped(replacement)).append('\t').append(result).append('\n');
                }
            }
        }
        System.out.write(out.toString().getBytes(java.nio.charset.StandardCharsets.UTF_8), 0, out.toString().getBytes(java.nio.charset.StandardCharsets.UTF_8).length);
        System.out.flush();
    }
}
