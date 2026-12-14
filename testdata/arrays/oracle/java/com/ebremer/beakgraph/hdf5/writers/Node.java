package com.ebremer.beakgraph.hdf5.writers;

import java.util.List;
import java.util.regex.Pattern;

/**
 * Oracle stand-in for the forked Jena's Node: what SequenceArrays and
 * RecordArrays ask of a term. getLiteralValue follows Jena 6.2.0 for the
 * datatypes they read (a value, or an exception for an ill-typed form).
 */
public final class Node {
    enum K { SEQ, UNDEF, IRI, LIT, OTHER }

    final K k;
    final List<Node> seq;
    final String text;
    final String datatype;
    final String lang;

    private Node(K k, List<Node> seq, String text, String datatype, String lang) {
        this.k = k;
        this.seq = seq;
        this.text = text;
        this.datatype = datatype;
        this.lang = lang;
    }

    public static Node seq(List<Node> elements) { return new Node(K.SEQ, List.copyOf(elements), null, null, null); }
    public static final Node UNDEF = new Node(K.UNDEF, null, null, null, null);
    public static final Node OTHER = new Node(K.OTHER, null, null, null, null);
    public static Node iri(String iri) { return new Node(K.IRI, null, iri, null, null); }
    public static Node literal(String lex, String datatype, String lang) { return new Node(K.LIT, null, lex, datatype, lang); }

    public boolean isNodeSeq() { return k == K.SEQ; }
    public List<Node> getSeq() { return seq; }
    public boolean isNodeUndef() { return k == K.UNDEF; }
    public boolean isLiteral() { return k == K.LIT; }
    public boolean isURI() { return k == K.IRI; }
    public String getURI() { return text; }
    public String getLiteralDatatypeURI() { return datatype; }
    public String getLiteralLexicalForm() { return text; }
    public String getLiteralLanguage() { return lang == null ? "" : lang; }

    static final String X = "http://www.w3.org/2001/XMLSchema#";
    static final Pattern DECIMAL_FP = Pattern.compile("[+-]?([0-9]+(\\.[0-9]*)?|\\.[0-9]+)([Ee][+-]?[0-9]+)?");
    static final Pattern INTEGER = Pattern.compile("[+-]?[0-9]+");

    public Object getLiteralValue() {
        String lex = text;
        switch (datatype) {
            case X + "double":
                if (lex.equals("INF") || lex.equals("+INF")) return Double.POSITIVE_INFINITY;
                if (lex.equals("-INF")) return Double.NEGATIVE_INFINITY;
                if (lex.equals("NaN")) return Double.NaN;
                if (DECIMAL_FP.matcher(lex).matches()) return Double.parseDouble(lex);
                throw new IllegalArgumentException("ill-typed " + lex);
            case X + "float":
                if (lex.equals("INF") || lex.equals("+INF")) return Float.POSITIVE_INFINITY;
                if (lex.equals("-INF")) return Float.NEGATIVE_INFINITY;
                if (lex.equals("NaN")) return Float.NaN;
                if (DECIMAL_FP.matcher(lex).matches()) return Float.parseFloat(lex);
                throw new IllegalArgumentException("ill-typed " + lex);
            case X + "long":
                if (INTEGER.matcher(lex).matches()) return Long.parseLong(lex);
                throw new IllegalArgumentException("ill-typed " + lex);
            case X + "int":
                if (INTEGER.matcher(lex).matches()) return Integer.parseInt(lex);
                throw new IllegalArgumentException("ill-typed " + lex);
            case X + "integer":
                if (INTEGER.matcher(lex).matches()) return new java.math.BigInteger(lex);
                throw new IllegalArgumentException("ill-typed " + lex);
            case X + "boolean":
                if (lex.equals("true") || lex.equals("1")) return Boolean.TRUE;
                if (lex.equals("false") || lex.equals("0")) return Boolean.FALSE;
                throw new IllegalArgumentException("ill-typed " + lex);
            default:
                return lex;
        }
    }
}
