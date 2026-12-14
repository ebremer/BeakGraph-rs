package org.apache.jena.vocabulary;
/** Oracle stub of Jena's vocabulary: the IRIs alone. */
public final class XSD {
    public record R(String getURI) { }
    static R x(String local) { return new R("http://www.w3.org/2001/XMLSchema#" + local); }
    public static final R xdouble = x("double"), xfloat = x("float"), integer = x("integer"), xlong = x("long"),
            xint = x("int"), xboolean = x("boolean"), xstring = x("string"), dateTime = x("dateTime"), date = x("date");
    public static String getURI() { return "http://www.w3.org/2001/XMLSchema#"; }
}
