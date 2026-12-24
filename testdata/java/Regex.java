import java.util.Random;
import org.apache.jena.sparql.expr.ExprEvalException;
import org.apache.jena.sparql.expr.NodeValue;
import org.apache.jena.sparql.expr.nodevalue.XSDFuncOp;
import org.apache.jena.sys.JenaSystem;

/**
 * Prints what the reference's SPARQL {@code REPLACE} (Jena's
 * {@code XSDFuncOp.strReplace}) finds of patterns in texts, {@code REGEX}
 * reading its patterns the same way: one a line, a tab between the text, the
 * pattern, the flags and the text with each match in brackets, its first group
 * after a bar where there is one; {@code !} where it is an error. A backslash,
 * a tab, a carriage return and a line feed in one of them are {@code \\},
 * {@code \t}, {@code \r} and {@code \n}.
 *
 * <p>What the patterns are read otherwise in on purpose is left out: a
 * {@code \w}, {@code \d} or {@code \b} on a text that is not ASCII, a
 * {@code $} where a line may end before the end of the text, and a line that
 * ends with a carriage return where the flag {@code m} is given.
 *
 * <pre>
 * java -cp BeakGraph-0.20.0.jar Regex.java > testdata/java/regex.txt
 * java -cp BeakGraph-0.20.0.jar Regex.java 300000 1 > random.txt
 * </pre>
 */
public class Regex {
    static final String[] TEXTS = {"", "a", "aa", "ab", "abc", "abcabc", "aab b", "Ab aB", "a.b*c", "<a href=\"x\">", "x1_y 22", "a\nb", "a\r\nb",
        "\u00e9t\u00e9 \u0416\u0436", "a\u00a0b", " \t\u000b\f", "\u0001\u001bA", "a\n", "a\r\n", "a\n\n", "\ud83d\ude00\ud83d\ude00", "$&+-[]{}^~|\\", "(a)(b)", "xyzzy, xyzzy"};
    static final String[] PATTERNS = {
        // Look-around, back-references, atomic groups, possessive quantifiers.
        "a(?=b)", "a(?!b)", "(?<=a)b", "(?<!a)b", "(?<=a+)b", "(?<=(a))b", "(a)\\1", "(.)\\1", "(\\w+), \\1", "(a)(b)c\\1\\2", "(?<n>a)b?\\k<n>?", "(?>a+)b", "(?>a|ab)c",
        "a++b", "a*+a", "a?+a", "a{1,2}+b", "a{1,2}+a", "(?=.*b)a", "^(?!.*c).*b", "\\1(a)", "(a)|b\\1", "(a)\\2", "(?i)(a)\\1", "(a)\\10", "(?:\\1b|(a))+", "(?!)", "(?=)",
        // \Q...\E.
        "\\Qa.b\\E", "\\Qa.b", "\\Q*\\E+", "a\\Q\\E", "[\\Q.-*\\E]+", "\\Q\\\\E", "\\Q\\d\\E|\\d", "\\E", "\\Q \\E",
        // Escapes.
        "\\s", "\\S+", "[\\s]", "[^\\s]+", "[\\S]+", "[^\\S]", "\\h", "\\H+", "[\\h\\v]", "\\v", "\\V+", "\\R", "\\Rb", "a\\Z", "\\Z", "a\\z", "\\Aa", "\\Ga", "\\e", "\\cA", "\\01", "\\0101", "\\x41",
        "\\x{41}", "\\u0041", "\\ud83d\\ude00", "\\x{1F600}", "\\<a", "x\"\\>", "\\_", "\\-", "\\ ", "\\\u00e9", "\\t", "\\f", "\\a", "\\$", "[\\$\\&]", "\\y", "\\K", "\\g", "[\\b]", "[\\1]", "\\08",
        "\\p{L}+", "\\p{Lu}", "\\P{L}", "\\pL", "\\p{IsL}", "\\p{IsLatin}+", "\\p{IsCyrillic}", "\\p{Alpha}+", "\\p{Lower}+", "\\p{Upper}+", "\\p{Punct}+", "\\p{Alnum}+", "\\p{Digit}+", "\\p{XDigit}+", "\\p{Space}",
        "\\p{Blank}", "\\p{Cntrl}", "\\p{Graph}+", "\\p{Print}+", "\\p{ASCII}+", "\\P{Alpha}", "\\P{ASCII}", "[\\p{Punct}&&[^~]]+", "[^\\p{Alpha}]", "[\\P{Alpha}]", "\\p{Nope}", "\\p{", "\\p",
        // Classes.
        ".", ".+", "a.b", "(?s).+", "(?s)a.b", "(?s:a.)b", "(?-s)a.b", "(?d)a.", "[]a]+", "[^]a]+", "[a-c&&[^b]]+", "[a-c&&b]", "[ab[c]]+", "[+--]+", "[a--]", "[~~]", "[&&a]", "[a&b]", "[a", "a]", "[]", "[^]",
        "[a-]+", "[-a]+", "[.]", "[*+?{}()|$]", "[\\]\\[\\\\]", "[\\w-]+", "[^\\n]+", "[\\x61-\\x63]+",
        // Groups, flags, quantifiers.
        "(?i)AB", "(?i:a)b", "(?-i)a", "(?u)a", "(?U)a", "(?iu)A", "(?x) a b # c", "(?x: a b )c", "(?x)[a b]+", "(?x)a\\ b", "(?x)a\\Q \\Eb", "(?)a", "(?:)", "()", "(?z)a", "(?", "(", ")", "(?<n>a)", "(?<1>a)", "(?<n>a)(?<n>b)",
        "a{2}", "a{1,}", "a{0}", "a{,2}", "a{2", "{", "}", "a}", "a{2,1}", "*", "a|*", "a**", "a*?", "a+?b", "a??b", "a{1,2}?", "a|ab", "ab|a", "|a", "a|", "(a|b)+", "(a|ab)(c|bcd)?", "(?:a|b)*c", "^a", "^", "x*", "(a*)b", "b$|a$"};
    static final String[] FLAGS = {"", "i", "s", "x", "q", "im", "sx", "iq", "z"};

    static String escaped(String s) {
        return s.replace("\\", "\\\\").replace("\t", "\\t").replace("\r", "\\r").replace("\n", "\\n");
    }

    static final StringBuilder OUT = new StringBuilder();

    static void row(String text, String pattern, String flags) {
        boolean ascii = text.chars().allMatch(c -> c < 128);
        boolean quoted = flags.contains("q");
        if (!quoted && !ascii && pattern.matches("(?s).*\\\\[wWdDbB].*")
            || !quoted && pattern.contains("$") && !pattern.contains("\\$") && text.matches("(?s).*[\n\r]")
            || !quoted && flags.contains("m") && pattern.contains("^") && text.matches("(?s).*[\n\r].*")) {
            return;
        }
        String result = null;
        for (String replacement : new String[] {"[$0|$1]", "[$0]"}) {
            try {
                NodeValue made = XSDFuncOp.strReplace(NodeValue.makeString(text), NodeValue.makeString(pattern), NodeValue.makeString(replacement), NodeValue.makeString(flags));
                result = escaped(made.getString());
                break;
            } catch (ExprEvalException e) {
                result = "!";
            } catch (IndexOutOfBoundsException e) {
                // No such group.
                result = "!";
            }
        }
        OUT.append(escaped(text)).append('\t').append(escaped(pattern)).append('\t').append(flags).append('\t').append(result).append('\n');
    }

    static final String[] ATOMS = {"a", "b", "c", ".", "\\s", "\\S", "\\w", "\\W", "\\d", "[ab]", "[^a]", "[a-c&&[^b]]", "[^\\s]", "\\R", "\\h", "\\v", "\\p{Alpha}", "\\p{Punct}", "\\Q.\\E", " ", "1", "-", "\\n", "\\r"};
    static final String[] PLACES = {"\\b", "\\B", "^", "\\A", "\\z", "\\Z"};

    static String pattern(Random r, int depth, int[] groups) {
        StringBuilder s = new StringBuilder();
        for (int branch = r.nextInt(5) == 0 ? 2 : 1; branch > 0; branch--) {
            for (int n = 1 + r.nextInt(3); n > 0; n--) {
                int kind = r.nextInt(12);
                if (kind == 0) {
                    s.append(PLACES[r.nextInt(PLACES.length)]);
                    continue;
                } else if (kind == 1 && groups[0] > 0) {
                    s.append('\\').append(1 + r.nextInt(groups[0]));
                } else if (kind <= 5 && depth > 0) {
                    String begun = new String[] {"(", "(", "(?:", "(?=", "(?!", "(?<=", "(?<!", "(?>", "(?i:", "(?s:"}[r.nextInt(10)];
                    boolean looks = begun.contains("=") || begun.contains("!");
                    if (begun.startsWith("(?<")) {
                        // One with a longest match, as Java asks.
                        s.append(begun).append(ATOMS[r.nextInt(ATOMS.length)]).append(r.nextBoolean() ? "" : "?").append(')');
                        continue;
                    }
                    if (begun.equals("(")) {
                        String inner = pattern(r, depth - 1, groups);
                        s.append(begun).append(inner).append(')');
                        // Named by its number once it has ended.
                        groups[0]++;
                    } else {
                        s.append(begun).append(pattern(r, depth - 1, groups)).append(')');
                    }
                    if (looks) {
                        continue;
                    }
                } else {
                    s.append(ATOMS[r.nextInt(ATOMS.length)]);
                }
                s.append(new String[] {"", "", "", "", "*", "+", "?", "{1,2}", "*?", "+?", "??", "*+", "++", "?+", "{2}", "{1,2}+"}[r.nextInt(16)]);
            }
            if (branch > 1) {
                s.append('|');
            }
        }
        return s.toString();
    }

    public static void main(String[] args) {
        JenaSystem.init();
        if (args.length == 0) {
            for (String pattern : PATTERNS) {
                for (String flags : FLAGS) {
                    for (int i = 0; i < TEXTS.length; i++) {
                        // Every text with no flag; with one, those of a pattern in turn.
                        if (flags.isEmpty() || (i + pattern.length()) % 6 == 0) {
                            row(TEXTS[i], pattern, flags);
                        }
                    }
                }
            }
        } else {
            Random r = new Random(Long.parseLong(args[1]));
            String chars = "aaabbbccAB  \n\r1_-.\t";
            for (int n = Integer.parseInt(args[0]); n > 0; n--) {
                StringBuilder text = new StringBuilder();
                for (int len = r.nextInt(9); len > 0; len--) {
                    text.append(chars.charAt(r.nextInt(chars.length())));
                }
                row(text.toString(), pattern(r, 2, new int[1]), new String[] {"", "", "i", "s", "x"}[r.nextInt(5)]);
            }
        }
        byte[] out = OUT.toString().getBytes(java.nio.charset.StandardCharsets.UTF_8);
        System.out.write(out, 0, out.length);
        System.out.flush();
    }
}
