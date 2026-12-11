# Probes: small sources, each a question to the reference

The W3C suites (`../suites/`) say what a parser must take and what it must refuse. They do not say
what BeakGraph does with an entity from a document type declaration, an `xml:lang` that is no
language tag, an `rdf:about` with a space in it, a file called `run#3.nq`, or a ZIP archive with two
documents in it. These files ask.

`make_probes.py <directory>` writes them all (the directories `rdfxml/`, `jsonld/` and `sources/`):

| Directory | What | Asks about |
|---|---|---|
| `rdfxml/` | 306 RDF/XML documents | XML itself - entities of the internal subset, attribute defaults, encodings, line ends, CDATA, what is not well-formed; the ways of Jena's RDF/XML parser (the head of `crates/beakgraph/src/rdf/rdfxml.rs` lists them); what is white space to Java; language tags and base directions; which IRIs and hosts Jena takes; XML literals; the limits of the Java runtime's XML parser |
| `jsonld/` | 144 JSON-LD documents | which JSON numbers are integers and which doubles, and how each is written - in a literal of its own and inside an `rdf:JSON` literal; JSON itself (a name written twice, text after the document, encodings, half a surrogate pair, nesting); contexts by reference (`ctx/`: from the tree, never from the network); where Titanium reads a context its own way; what `java.net.URI` makes of an IRI; language tags; the order blank nodes come in |
| `sources/` | 39 sources | IRIs in Turtle that are none; a `#` in a file name; which entry of a ZIP archive is the document, and which syntax it is read as |

`expected.txt` records what BeakGraph 0.20.0 did with each (`../make_expected.py`; the format is
that of `../suites/expected.txt`): 294 stores, 195 refusals. `crates/beakgraph/tests/syntax_suites.rs`
holds this implementation to it, with seven exceptions it names: documents the reference refuses for
a reason that is not in the document - five limits its Java runtime's XML parser has had since
JDK 24, an exception in Jena, a stack overflow in its JSON-LD processor - and which are converted
here.

The reference ran on Java 25. On a runtime older than 24 it converts those five, and `expected.txt`
would say so.

These files are this repository's own, under its MIT license.
