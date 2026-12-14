package com.ebremer.beakgraph.hdf5.writers;

import com.ebremer.beakgraph.hdf5.WritableGroup;
import com.ebremer.beakgraph.store.WritableStore;
import com.ebremer.beakgraph.store.Container;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

/**
 * The reference's /.BG/arrays for a store's sequence suffix, written by its
 * own SequenceArrays/RecordArrays and container writers (on Falcon 0.3.0).
 *
 * <pre>Oracle input out minRows minLeaves compress(0|1) timeUnit v8(0|1)</pre>
 *
 * input: one line per sequence row, in id order: objectId TAB flags TAB term,
 * flags holding 't' for an object of a quad (that no canonical sequence holds
 * back) and 's' for one whose leaves share the dictionary (v8). Writes
 * out/classes.txt (sequenceArrays), out/arrays.h5, out/arrays.zarr and
 * out/arrays.zarr.zip.
 */
public final class Oracle {
    public static void main(String[] args) throws Exception {
        Path input = Path.of(args[0]);
        Path out = Path.of(args[1]);
        SequenceArrays.Options options = new SequenceArrays.Options(Integer.parseInt(args[2]), Integer.parseInt(args[3]),
                args[4].equals("1"), SequenceArrays.TimeUnit.of(args[5]), args[6].equals("1"));
        List<Node> nodes = new ArrayList<>();
        Set<Node> top = java.util.Collections.newSetFromMap(new java.util.IdentityHashMap<>());
        Set<Long> sharing = new HashSet<>();
        long first = -1;
        for (String line : Files.readAllLines(input, StandardCharsets.UTF_8)) {
            if (line.isEmpty()) continue;
            String[] f = line.split("\t", 3);
            long id = Long.parseLong(f[0]);
            if (first < 0) first = id;
            if (id != first + nodes.size()) throw new IllegalStateException("ids not contiguous at " + id);
            Node n = new Parser(f[2]).term();
            nodes.add(n);
            if (f[1].contains("t")) top.add(n);
            if (f[1].contains("s")) sharing.add(id);
        }
        long maxEntityId = first - 1;
        SequenceArrays arrays = SequenceArrays.classify(nodes, maxEntityId, top::contains, options);
        Files.createDirectories(out);
        StringBuilder sb = new StringBuilder();
        for (long c : arrays.classes()) sb.append(c).append('\n');
        Files.writeString(out.resolve("classes.txt"), sb.toString());
        if (options.only()) {
            arrays.markShared(sharing::contains);
        }
        for (String name : new String[]{"arrays.h5", "arrays.zarr", "arrays.zarr.zip"}) {
            Path dest = out.resolve(name);
            try (WritableStore store = WritableStore.create(dest, Container.ofDestination(dest))) {
                WritableGroup bg = store.putGroup(".BG");
                if (!arrays.isEmpty()) arrays.write(bg, options.compress());
                store.commit();
            }
        }
        System.out.println(arrays.isEmpty() ? "empty" : "written");
    }

    /** The term syntax of the input: ( … ), undef, <iri>, "lex"^^<dt> / "lex"@tag / "lex", and ? for any other term. */
    static final class Parser {
        final String s;
        int at;

        Parser(String s) { this.s = s; }

        void ws() { while (at < s.length() && s.charAt(at) == ' ') at++; }

        Node term() {
            ws();
            char c = s.charAt(at);
            if (c == '(') {
                at++;
                List<Node> el = new ArrayList<>();
                while (true) {
                    ws();
                    if (s.charAt(at) == ')') { at++; return Node.seq(el); }
                    el.add(term());
                }
            }
            if (s.startsWith("undef", at)) { at += 5; return Node.UNDEF; }
            if (c == '?') { at++; return Node.OTHER; }
            if (c == '<') { int e = s.indexOf('>', at); String iri = s.substring(at + 1, e); at = e + 1; return Node.iri(iri); }
            if (c == '"') {
                at++;
                StringBuilder lex = new StringBuilder();
                while (s.charAt(at) != '"') {
                    char x = s.charAt(at++);
                    if (x == '\\') {
                        char y = s.charAt(at++);
                        switch (y) {
                            case 'n' -> lex.append('\n');
                            case 'r' -> lex.append('\r');
                            case 't' -> lex.append('\t');
                            case 'u' -> { lex.append((char) Integer.parseInt(s.substring(at, at + 4), 16)); at += 4; }
                            case 'U' -> { lex.appendCodePoint(Integer.parseInt(s.substring(at, at + 8), 16)); at += 8; }
                            default -> lex.append(y);
                        }
                    } else {
                        lex.append(x);
                    }
                }
                at++;
                if (s.startsWith("^^<", at)) {
                    int e = s.indexOf('>', at);
                    String dt = s.substring(at + 3, e);
                    at = e + 1;
                    return Node.literal(lex.toString(), dt, null);
                }
                if (at < s.length() && s.charAt(at) == '@') {
                    int e = at + 1;
                    while (e < s.length() && s.charAt(e) != ' ' && s.charAt(e) != ')') e++;
                    String tag = s.substring(at + 1, e);
                    at = e;
                    return Node.literal(lex.toString(), "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString", tag);
                }
                return Node.literal(lex.toString(), Node.X + "string", null);
            }
            throw new IllegalArgumentException("unexpected '" + c + "' at " + at + " in " + s);
        }
    }
}
