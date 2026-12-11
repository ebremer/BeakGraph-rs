"""Writes the probe documents of this directory: small sources, each made to ask the
reference one question - about an XML feature, a turn of Jena's RDF/XML parser, an IRI or
a language tag it takes or does not, a file name, a ZIP archive.

    python make_probes.py <directory>

writes <directory>/rdfxml and <directory>/sources. What BeakGraph does with each is recorded in
expected.txt (see ../make_expected.py), and tests/reference_probes.rs holds this
implementation to it.
"""
import codecs, os, sys, zipfile

root = sys.argv[1]
out = os.path.join(root, 'rdfxml')
os.makedirs(out, exist_ok=True)

# ---------------------------------------------------------------------------
# RDF/XML
# ---------------------------------------------------------------------------
RDF = 'xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"'
EX = 'xmlns:ex="http://ex/"'
def doc(body, root_attrs='', prolog='<?xml version="1.0"?>\n'):
    return f'{prolog}<rdf:RDF {RDF} {EX}{root_attrs}>\n{body}\n</rdf:RDF>\n'
def w(name, text, enc='utf-8', raw=None):
    with open(os.path.join(out, name + '.rdf'), 'wb') as f:
        f.write(raw if raw is not None else text.encode(enc))
D = lambda inner, attrs='rdf:about="http://ex/s"': f'<rdf:Description {attrs}>{inner}</rdf:Description>'

# --- entities and the DTD
DT = '''<?xml version="1.0"?>
<!DOCTYPE rdf:RDF [
  <!ENTITY rdf 'http://www.w3.org/1999/02/22-rdf-syntax-ns#'>
  <!ENTITY xsd "http://www.w3.org/2001/XMLSchema#">
  <!ENTITY ex "http://ex/">
  <!ENTITY int "&xsd;integer">
  <!ENTITY text "some &amp; text &#x263A;">
  <!ENTITY markup "<ex:q>inner</ex:q>">
  <!ENTITY %% pe "<!ENTITY viaPe 'from pe'>">
  %%pe;
  <!ENTITY ext SYSTEM "http://example.org/never">
  %s
]>
'''
ent_root = '<rdf:RDF xmlns:rdf="&rdf;" xmlns:ex="&ex;">%s</rdf:RDF>'
w('ent-attr', DT % '' + ent_root % '<rdf:Description rdf:about="&ex;s"><ex:p rdf:datatype="&int;">7</ex:p><ex:r rdf:resource="&ex;o"/></rdf:Description>')
w('ent-text', DT % '' + ent_root % '<rdf:Description rdf:about="&ex;s"><ex:p>[&text;] [&viaPe;] [&lt;&gt;&apos;&quot;&#65;&#x42;]</ex:p></rdf:Description>')
w('ent-markup', DT % '' + ent_root % '<rdf:Description rdf:about="&ex;s">&markup;</rdf:Description>')
w('ent-ext-content', DT % '' + ent_root % '<rdf:Description rdf:about="&ex;s"><ex:p>[&ext;]</ex:p></rdf:Description>')
w('ent-ext-attr', DT % '' + ent_root % '<rdf:Description rdf:about="&ext;s"><ex:p>x</ex:p></rdf:Description>')
w('ent-undeclared', DT % '' + ent_root % '<rdf:Description rdf:about="&ex;s"><ex:p>[&nope;]</ex:p></rdf:Description>')
w('ent-undeclared-extsubset', '<?xml version="1.0"?>\n<!DOCTYPE rdf:RDF SYSTEM "http://example.org/x.dtd" [ <!ENTITY ex "http://ex/"> ]>\n' + f'<rdf:RDF {RDF} {EX}><rdf:Description rdf:about="&ex;s"><ex:p>[&nope;]</ex:p><ex:q ex:a="[&nope2;]"/></rdf:Description></rdf:RDF>')
w('ent-undeclared-standalone', '<?xml version="1.0" standalone="yes"?>\n<!DOCTYPE rdf:RDF SYSTEM "http://example.org/x.dtd" [ <!ENTITY ex "http://ex/"> ]>\n' + f'<rdf:RDF {RDF} {EX}><rdf:Description rdf:about="&ex;s"><ex:p>[&nope;]</ex:p></rdf:Description></rdf:RDF>')
w('ent-recursive', DT % "<!ENTITY a '&b;'><!ENTITY b '&a;'>" + ent_root % '<rdf:Description rdf:about="&ex;s"><ex:p>[&a;]</ex:p></rdf:Description>')
w('ent-lt-in-attr', DT % "<!ENTITY lt2 '&#60;'><!ENTITY lt3 '&#38;#60;'>" + ent_root % '<rdf:Description rdf:about="&ex;s" ex:a="&lt3;"/>')
w('ent-lt-in-attr-bad', DT % "<!ENTITY lt2 '&#60;'>" + ent_root % '<rdf:Description rdf:about="&ex;s" ex:a="&lt2;"/>')
w('ent-ws-in-attr', DT % "<!ENTITY ws 'a\tb\nc&#10;d'>" + ent_root % '<rdf:Description rdf:about="&ex;s" ex:a="[&ws;] x\ty\nz&#9;&#10;&#13;."/>')
w('ent-first-binds', DT % "<!ENTITY ex 'http://other/'>" + ent_root % '<rdf:Description rdf:about="&ex;s"><ex:p>x</ex:p></rdf:Description>')
w('dtd-attlist-default', DT % '<!ATTLIST ex:p ex:unused CDATA #IMPLIED rdf:datatype CDATA "&int;"> <!ATTLIST rdf:Description ex:dflt CDATA #FIXED "fixed value">' + ent_root % '<rdf:Description rdf:about="&ex;s"><ex:p>7</ex:p></rdf:Description>')
w('dtd-attlist-tokens', DT % '<!ATTLIST rdf:Description ex:tok NMTOKENS #IMPLIED ex:cd CDATA #IMPLIED>' + ent_root % '<rdf:Description rdf:about="&ex;s" ex:tok="  a   b  " ex:cd="  a   b  "/>')
w('dtd-attlist-xmlns', '<?xml version="1.0"?>\n<!DOCTYPE rdf:RDF [ <!ATTLIST rdf:RDF xmlns:ex CDATA #FIXED "http://ex/"> ]>\n' + f'<rdf:RDF {RDF}><rdf:Description rdf:about="http://ex/s"><ex:p>x</ex:p></rdf:Description></rdf:RDF>')
w('dtd-element-decls', '<?xml version="1.0"?>\n<!DOCTYPE rdf:RDF [ <!ELEMENT rdf:RDF (rdf:Description)*> <!ELEMENT rdf:Description (ex:p)*> <!ELEMENT ex:p (#PCDATA)> <!NOTATION n SYSTEM "x"> <?pi in dtd?> <!-- c --> ]>\n' + doc(D('<ex:p>x</ex:p>'), prolog=''))
w('dtd-public', '<?xml version="1.0"?>\n<!DOCTYPE rdf:RDF PUBLIC "-//X//Y" "http://example.org/x.dtd">\n' + doc(D('<ex:p>x</ex:p>'), prolog=''))
w('dtd-pe-in-value', '<?xml version="1.0"?>\n<!DOCTYPE rdf:RDF [ <!ENTITY % a "x"> <!ENTITY b "%a;"> ]>\n' + doc(D('<ex:p>&b;</ex:p>'), prolog=''))
w('dtd-percent-in-value', '<?xml version="1.0"?>\n<!DOCTYPE rdf:RDF [ <!ENTITY b "100% sure"> ]>\n' + doc(D('<ex:p>&b;</ex:p>'), prolog=''))
w('ent-many', DT % '' + ent_root % ('<rdf:Description rdf:about="&ex;s">' + ''.join(f'<ex:p rdf:datatype="&xsd;integer">{i}</ex:p>' for i in range(3000)) + '</rdf:Description>'))
w('ent-big-text', DT % ("<!ENTITY big '" + 'x' * 120000 + "'>") + ent_root % '<rdf:Description rdf:about="&ex;s"><ex:p>&big;</ex:p></rdf:Description>')

# --- limits of the JDK's parser
w('deep-120', doc(''.join('<rdf:Description><ex:p>' for _ in range(60)) + '<rdf:Description/>' + ''.join('</ex:p></rdf:Description>' for _ in range(60))))
w('deep-40', doc(''.join('<rdf:Description><ex:p>' for _ in range(20)) + '<rdf:Description/>' + ''.join('</ex:p></rdf:Description>' for _ in range(20))))
w('attrs-250', doc('<rdf:Description rdf:about="http://ex/s" ' + ' '.join(f'ex:a{i}="{i}"' for i in range(250)) + '/>'))
w('name-1200', doc(D('<ex:' + 'n' * 1200 + '>x</ex:' + 'n' * 1200 + '>')))

# --- encodings and line ends
body = D('<ex:p>café € 中</ex:p>')
w('enc-utf8-bom', '', raw=codecs.BOM_UTF8 + doc(body).encode('utf-8'))
w('enc-latin1', '', raw=doc(D('<ex:p>café ÿ</ex:p>'), prolog='<?xml version="1.0" encoding="ISO-8859-1"?>\n').encode('latin-1'))
w('enc-cp1252', '', raw=doc(D('<ex:p>café € “</ex:p>'), prolog='<?xml version="1.0" encoding="windows-1252"?>\n').encode('cp1252'))
w('enc-ascii', '', raw=doc(D('<ex:p>plain</ex:p>'), prolog='<?xml version="1.0" encoding="US-ASCII"?>\n').encode('ascii'))
w('enc-ascii-bad', '', raw=doc(D('<ex:p>café</ex:p>'), prolog='<?xml version="1.0" encoding="US-ASCII"?>\n').encode('latin-1'))
w('enc-utf16le-bom', '', raw=codecs.BOM_UTF16_LE + doc(body, prolog='<?xml version="1.0" encoding="UTF-16"?>\n').encode('utf-16-le'))
w('enc-utf16be-bom', '', raw=codecs.BOM_UTF16_BE + doc(body, prolog='<?xml version="1.0" encoding="UTF-16"?>\n').encode('utf-16-be'))
w('enc-utf16be-nobom', '', raw=doc(body, prolog='<?xml version="1.0" encoding="UTF-16BE"?>\n').encode('utf-16-be'))
w('enc-utf8-declared-upper', doc(body, prolog='<?xml version="1.0" encoding="utf-8" standalone="no"?>\n'))
w('enc-bad-utf8', '', raw=doc(D('<ex:p>caf\xe9</ex:p>')).encode('latin-1'))
w('enc-latin1-lower', '', raw=doc(D('<ex:p>café</ex:p>'), prolog="<?xml version='1.0' encoding='iso-8859-1'?>\n").encode('latin-1'))
w('xml11', doc(D('<ex:p>x&#1;y</ex:p>'), prolog='<?xml version="1.1"?>\n'))
w('xml10-ctrl-ref', doc(D('<ex:p>x&#1;y</ex:p>')))
w('xml-version-2', doc(D('<ex:p>x</ex:p>'), prolog='<?xml version="2.0"?>\n'))
w('no-xml-decl', doc(D('<ex:p>x</ex:p>'), prolog=''))
w('crlf', doc(D('<ex:p>line1\r\nline2\rline3&#13;\r\n</ex:p>', 'rdf:about="http://ex/s" ex:a="a\r\nb\rc"')))
w('pi-and-comment', '<?xml version="1.0"?>\n<?pi before?>\n<!-- c -->\n' + doc(D('<!-- in --><?pi in?><ex:p>a<!-- c -->b<?pi x?>c</ex:p>'), prolog='') + '<!-- after --><?pi after?>\n')
w('cdata', doc(D('<ex:p><![CDATA[<a> & ]]]]><![CDATA[>]]></ex:p><ex:q rdf:resource="http://ex/o"><![CDATA[]]></ex:q>')))
w('cdata-in-empty', doc(D('<ex:q rdf:resource="http://ex/o"><![CDATA[ ]]></ex:q>')))

# --- white space as Java sees it
for name, ch in [('ws-3000', '　'), ('ws-a0', ' '), ('ws-2003', ' '), ('ws-2007', ' '), ('ws-85', '\u0085'), ('ws-200b', '​'), ('ws-2028', ' '), ('ws-feff', '﻿')]:
    w(name, doc(f'<rdf:Description rdf:about="http://ex/s">{ch}<ex:p>x</ex:p></rdf:Description>'))
    w(name + '-lex', doc(f'<rdf:Description rdf:about="http://ex/s"><ex:p>{ch}<rdf:Description rdf:about="http://ex/o"/></ex:p></rdf:Description>'))
w('empty-ws', doc(D('<ex:p rdf:resource="http://ex/o"> </ex:p>')))
w('empty-none', doc(D('<ex:p rdf:resource="http://ex/o"></ex:p>')))
w('empty-comment', doc(D('<ex:p rdf:resource="http://ex/o"><!-- c --></ex:p>')))

# --- language tags and directions
for i, lang in enumerate(['EN-us', 'en_US', 'x-AB-cdEF', 'X-ab', '123', 'en-', '-en', 'en--ltr', 'en--', 'en--LTR', 'en--up', '--ltr', ' ', '  \t', 'a b', 'i-KLINGON', 'sgn-be-fr', 'ZH-hant-TW-x-PRIV', 'en-a-BB-cccc', 'toolonglanguage', 'de-CH-1996', 'en-US-GB', 'x-toolongsubtag-AB', 'eé', 'x', 'x-', 'en-Latn-Cyrl', 'EN-LATN-us-POSIX']):
    w(f'lang-{i:02d}', doc(f'<rdf:Description rdf:about="http://ex/s" xml:lang="{lang}"><ex:p>x</ex:p></rdf:Description>'))
ITS = 'xmlns:its="http://www.w3.org/2005/11/its"'
w('dir-sticky', doc(D('<ex:a xml:lang="ar" its:dir="rtl">1</ex:a><ex:b xml:lang="en">2</ex:b><ex:c>3</ex:c><ex:d xml:lang="en" its:dir="">4</ex:d><ex:e xml:lang="en" its:dir="ltr">5</ex:e>'), ' ' + ITS))
w('dir-bad', doc(D('<ex:a xml:lang="ar" its:dir="RTL">1</ex:a>'), ' ' + ITS))
w('dir-with-dashdash', doc(D('<ex:a xml:lang="ar--ltr" its:dir="rtl">1</ex:a>'), ' ' + ITS))
w('dir-nolang', doc(D('<ex:a its:dir="rtl">1</ex:a>'), ' ' + ITS))
w('dir-on-root', doc(D('<ex:a>1</ex:a>'), ' ' + ITS + ' its:dir="rtl" its:version="2.0" xml:lang="he"'))
w('lang-attr-props', doc('<rdf:Description rdf:about="http://ex/s" xml:lang="fr" ex:a="1"><ex:p ex:b="2" xml:lang="de"/></rdf:Description>'))

# --- IRIs
w('iri-space-about', doc('<rdf:Description rdf:about="http://ex/a b"><ex:p>x</ex:p></rdf:Description>'))
w('iri-space-resource', doc(D('<ex:p rdf:resource="http://ex/a b"/>')))
w('iri-bad-about', doc('<rdf:Description rdf:about="http://ex/a{b}"><ex:p>x</ex:p></rdf:Description>'))
w('iri-bad-pct', doc('<rdf:Description rdf:about="http://ex/a%zz"><ex:p>x</ex:p></rdf:Description>'))
w('iri-space-namespace', f'<rdf:RDF {RDF} xmlns:ex="http://ex/a b/"><rdf:Description rdf:about="http://ex/s"><ex:p>x</ex:p></rdf:Description></rdf:RDF>')
w('iri-bad-namespace', f'<rdf:RDF {RDF} xmlns:ex="http://ex/a{{b}}/x/../"><rdf:Description rdf:about="http://ex/s"><ex:p>x</ex:p><ex:T/></rdf:Description></rdf:RDF>')
w('iri-relative-namespace', f'<rdf:RDF {RDF} xmlns:ex="rel/ns#" xml:base="http://base/dir/doc"><ex:T rdf:about="s"><ex:p ex:a="1">x</ex:p></ex:T></rdf:RDF>')
w('iri-dots-namespace', f'<rdf:RDF {RDF} xmlns:ex="http://ex/a/../b/"><ex:T rdf:about="http://ex/x/../s"><ex:p>x</ex:p></ex:T></rdf:RDF>')
w('iri-datatype-relative', doc(D('<ex:p rdf:datatype="dt">x</ex:p><ex:q rdf:datatype="http://ex/a b">y</ex:q><ex:r rdf:datatype="http://ex/a/../dt">z</ex:r>'), ' xml:base="http://base/dir/doc"'))
w('iri-datatype-empty', doc(D('<ex:p rdf:datatype="">x</ex:p>')))
w('iri-datatype-string', doc(D('<ex:p rdf:datatype="http://www.w3.org/2001/XMLSchema#string">x</ex:p>')))
w('iri-datatype-langstring', doc(D('<ex:p rdf:datatype="http://www.w3.org/1999/02/22-rdf-syntax-ns#langString">x</ex:p>')))
w('iri-bnode-about', doc('<rdf:Description rdf:about="_:x"><ex:p rdf:resource="_:y"/><ex:q rdf:nodeID="x"/></rdf:Description>'))
w('iri-annotation-relative', doc('<rdf:Description rdf:about="s" xml:base="http://other/base/"><ex:p rdf:annotation="r" rdf:resource="o"/><ex:q rdf:annotation="_:rb" rdf:resource="o"/><ex:r rdf:annotationNodeID="rn">lit</ex:r></rdf:Description>', ' xml:base="http://base/dir/doc"'))
w('iri-annotation-bad', doc(D('<ex:p rdf:annotation="http://ex/a b" rdf:resource="http://ex/o"/><ex:q rdf:annotation="http://ex/a{b}/../c" rdf:resource="http://ex/o"/>')))
w('iri-base-variants', doc('<rdf:Description rdf:about=""><ex:p rdf:resource="#f"/><ex:q rdf:resource="?q"/><ex:r rdf:resource="../../../x"/><ex:s rdf:resource="//host/p"/><ex:t rdf:resource="/abs"/><ex:u rdf:resource="."/><ex:v rdf:resource="http:rel"/></rdf:Description><rdf:Description rdf:ID="id1" xml:base="sub/dir/file#frag"><ex:p rdf:resource=""/><ex:q rdf:resource="x"/></rdf:Description><rdf:Description rdf:about="a" xml:base=""><ex:p rdf:resource="b"/></rdf:Description>', ' xml:base="http://base/dir/doc?query#frag"'))
w('iri-base-bad', doc(D('<ex:p>x</ex:p>'), ' xml:base="http://base/a b/"'))
w('iri-nobase-relative', doc('<rdf:Description rdf:about="rel/s"><ex:p rdf:resource="../o"/><ex:q rdf:resource="#frag"/><ex:r rdf:resource=""/></rdf:Description><rdf:Description rdf:ID="anID"><ex:p>x</ex:p></rdf:Description>'))
w('iri-about-nonascii', doc('<rdf:Description rdf:about="http://ex/café/中\U0001F600"><ex:p rdf:resource="http://ex/"/></rdf:Description>'))
w('iri-about-private', doc('<rdf:Description rdf:about="http://ex/ok"><ex:p rdf:resource="http://ex/?q="/><ex:q rdf:resource="http://ex/#\U000F0000"/></rdf:Description>'))
w('iri-about-fragment2', doc('<rdf:Description rdf:about="http://ex/a#b#c"><ex:p>x</ex:p></rdf:Description>'))
w('iri-about-port', doc('<rdf:Description rdf:about="http://ex:80:80/a"><ex:p>x</ex:p></rdf:Description>'))
w('iri-about-bigport', doc('<rdf:Description rdf:about="http://ex:99999999999/a"><ex:p>x</ex:p></rdf:Description>'))
w('iri-about-ipv6', doc('<rdf:Description rdf:about="http://[2001:db8::1]:8080/a"><ex:p rdf:resource="http://[::1]/"/><ex:q rdf:resource="http://[v7.a:b]/"/></rdf:Description>'))
w('iri-about-ipv6-bad', doc('<rdf:Description rdf:about="http://[2001:db8::1::2]/a"><ex:p>x</ex:p></rdf:Description>'))
w('iri-about-urn', doc('<rdf:Description rdf:about="urn:x-local:abc"><ex:p rdf:resource="urn:uuid:ABCDEF00-0000-0000-0000-000000000000"/><ex:q rdf:resource="mailto:a@b"/><ex:r rdf:resource="file:rel/x"/><ex:s rdf:resource="HTTP://EX/A"/><ex:t rdf:resource="http:///nohost"/><ex:u rdf:resource="urn:a"/></rdf:Description>'))
w('iri-local', doc('<rdf:Description rdf:about="local:a/../b"><ex:p rdf:resource="local:x y"/></rdf:Description>'))
w('id-ncname', doc('<rdf:Description rdf:ID="1 not ncname"><ex:p rdf:ID="a:b">x</ex:p></rdf:Description>'))
w('id-ncname-ok', doc('<rdf:Description rdf:ID="1notncname"><ex:p rdf:ID="a:b">x</ex:p><ex:q rdf:nodeID="1 x:y"/></rdf:Description><rdf:Description rdf:ID="dup"/><rdf:Description rdf:ID="dup"><ex:p>y</ex:p></rdf:Description>'))

# --- the parser's own ways
w('q-type-then-attrs', doc('<rdf:Description rdf:about="http://ex/s" ex:a="1" rdf:type="http://ex/T" ex:b="2"><ex:p ex:c="3" rdf:type="http://ex/U" ex:d="4"/></rdf:Description>'))
w('q-unqualified', doc('<rdf:Description rdf:about="http://ex/s" about="a" ID="i" resource="r" parseType="p" type="t"/>'))
w('q-unqualified-xml', doc('<rdf:Description rdf:about="http://ex/s" xmlfoo="a" XMLbar="b" xml:id="c" xml:space="preserve" xml:foo="d"><ex:p>x</ex:p></rdf:Description>'))
w('q-unqualified-other', doc('<rdf:Description rdf:about="http://ex/s" foo="a"><ex:p>x</ex:p></rdf:Description>'))
w('q-root-xml-id', doc(D('<ex:p>x</ex:p>'), ' xml:id="r"'))
w('q-root-version', doc(D('<ex:p>x</ex:p>'), ' rdf:version="1.2" xml:space="default"'))
w('q-parsetype-plain', doc(D('<ex:p rdf:parseType="Plain">x</ex:p><ex:q rdf:parseType="literal">y<b/></ex:q><ex:r rdf:parseType="Statements">z</ex:r><ex:s rdf:parseType="triple"><rdf:Description rdf:about="http://ex/a"><ex:b>c</ex:b></rdf:Description></ex:s>')))
w('q-parsetype-resource-lower', doc(D('<ex:p rdf:parseType="resource"><ex:a>1</ex:a></ex:p>')))
w('q-parsetype-collection-lower', doc(D('<ex:p rdf:parseType="collection"/>')))
w('q-li-resource', doc(D('<rdf:li>1</rdf:li><ex:p rdf:parseType="Resource"><rdf:li>2</rdf:li><rdf:li>3</rdf:li></ex:p><rdf:li>4</rdf:li><rdf:_2>explicit</rdf:_2><ex:q><rdf:Seq><rdf:li>a</rdf:li><rdf:li>b</rdf:li></rdf:Seq></ex:q><rdf:li>5</rdf:li>')))
w('q-reify-kinds', doc(D('<ex:a rdf:ID="r1">lit</ex:a><ex:b rdf:ID="r2" rdf:resource="http://ex/o"/><ex:c rdf:ID="r3" ex:x="1"/><ex:d rdf:ID="r4" rdf:parseType="Resource"><ex:y>2</ex:y></ex:d><ex:e rdf:ID="r5" rdf:parseType="Collection"><ex:T/><ex:U/></ex:e><ex:f rdf:ID="r6" rdf:parseType="Collection"/><ex:g rdf:ID="r7"><ex:T rdf:about="http://ex/n"/></ex:g><ex:h rdf:ID="r8" rdf:parseType="Literal"><b>x</b></ex:h><ex:i rdf:ID="r9" rdf:parseType="Triple"><rdf:Description rdf:about="http://ex/a"><ex:b>c</ex:b></rdf:Description></ex:i>')))
w('q-annotation-kinds', doc(D('<ex:a rdf:annotation="http://ex/r1">lit</ex:a><ex:c rdf:annotationNodeID="b3" ex:x="1"/><ex:d rdf:annotation="http://ex/r4" rdf:ID="both" rdf:parseType="Resource"><ex:y>2</ex:y></ex:d><ex:e rdf:annotation="http://ex/r5" rdf:parseType="Collection"><ex:T/></ex:e><ex:i rdf:annotation="http://ex/r9" rdf:parseType="Triple"><rdf:Description rdf:about="http://ex/a"><ex:b>c</ex:b></rdf:Description></ex:i>')))
w('q-annotation-both', doc(D('<ex:a rdf:annotation="http://ex/r1" rdf:annotationNodeID="x">lit</ex:a>')))
w('q-tt-typed', doc(D('<ex:p rdf:parseType="Triple"><ex:T rdf:about="http://ex/a"/></ex:p><ex:q rdf:parseType="Triple"><rdf:Description rdf:nodeID="b"><ex:r rdf:parseType="Triple"><rdf:Description><ex:x rdf:nodeID="b"/></rdf:Description></ex:r></rdf:Description></ex:q>')))
w('q-tt-two-nodes', doc(D('<ex:p rdf:parseType="Triple"><rdf:Description rdf:about="http://ex/a"/><rdf:Description rdf:about="http://ex/b"><ex:r>1</ex:r></rdf:Description></ex:p>')))
w('q-tt-annotation-inside', doc(D('<ex:p rdf:parseType="Triple"><rdf:Description rdf:about="http://ex/a"><ex:r rdf:annotation="http://ex/x">1</ex:r></rdf:Description></ex:p>')))
w('q-tt-text', doc(D('<ex:p rdf:parseType="Triple"> <rdf:Description rdf:about="http://ex/a"><ex:r>1</ex:r></rdf:Description> </ex:p>')))
w('q-datatype-with-attrs', doc(D('<ex:p rdf:datatype="http://ex/dt" ex:a="1"/>')))
w('q-nested-deep', doc('<ex:A rdf:about="http://ex/a"><ex:p><ex:B><ex:q><ex:C ex:r="1"><ex:s rdf:parseType="Resource"><ex:t><ex:D/></ex:t></ex:s></ex:C></ex:q></ex:B></ex:p><ex:u>after</ex:u></ex:A>'))
w('q-typed-member', doc('<rdf:_1 rdf:about="http://ex/a"/><rdf:Foo rdf:about="http://ex/b"><rdf:bar>x</rdf:bar></rdf:Foo><rdf:Description rdf:about="http://ex/c" rdf:value="v" rdf:_3="three" rdf:foo="f"/>'))
w('q-root-node', f'<ex:Thing {RDF} {EX} rdf:about="http://ex/s" ex:a="1"><ex:p>x</ex:p></ex:Thing>')
w('q-root-description', f'<rdf:Description {RDF} {EX} rdf:about="http://ex/s"><ex:p>x</ex:p></rdf:Description>')
w('q-root-html', '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>t</title></head><body><p>x</p></body></html>')
w('q-root-unqualified', '<root><child>x</child></root>')
w('q-rdf-nested', doc(D('<ex:p><rdf:RDF><rdf:Description/></rdf:RDF></ex:p>')))
w('q-rdf-in-literal', doc(D('<ex:p rdf:parseType="Literal"><rdf:RDF><rdf:Description rdf:about="x"/></rdf:RDF> tail</ex:p><ex:q>after</ex:q>')))
w('q-rdf-empty', doc(''))
w('q-rdf-text', doc('text'))
w('q-rdf-after', doc(D('<ex:p>x</ex:p>')) + '<!-- c -->\n\n')
w('q-default-ns', f'<RDF xmlns="http://www.w3.org/1999/02/22-rdf-syntax-ns#" {EX}><Description about="http://ex/s"><ex:p resource="http://ex/o"/><value>v</value></Description></RDF>')
w('q-default-ns-ex', f'<rdf:RDF {RDF} xmlns="http://ex/"><T rdf:about="http://ex/s" a="1"><p>x</p></T></rdf:RDF>')
w('q-lexical-then-node', doc(D('<ex:p>  \n <ex:T/>  </ex:p><ex:q><ex:T/>tail</ex:q>')))
w('q-node-then-ws', doc(D('<ex:p>  \n <ex:T/>  \n</ex:p>')))

# --- XML literals
w('xl-namespaces', f'<rdf:RDF {RDF} {EX} xmlns="http://default/" xmlns:a="http://a/" xmlns:b="http://b/"><rdf:Description rdf:about="http://ex/s"><ex:p rdf:parseType="Literal">t1 &amp; &lt; &gt; " \' <x b:z="1" a:y="2" plain="&quot;&lt;&gt;&amp;\'"><a:in xmlns:c="http://c/" c:w="3"><none xmlns="">deep<x xmlns="http://default/"/></none></a:in><b:in/><b:in xml:lang="en" xml:space="preserve"/></x><!-- c --><?pi data?><?pi2?> end</ex:p></rdf:Description></rdf:RDF>')
w('xl-redeclare', f'<rdf:RDF {RDF} {EX} xmlns:a="http://a/"><rdf:Description rdf:about="http://ex/s"><ex:p rdf:parseType="Literal"><a:x><a:y xmlns:a="http://other/"><a:z/></a:y><a:w/></a:x><a:x2/></ex:p><ex:q rdf:parseType="Literal"><a:x/></ex:q></rdf:Description></rdf:RDF>')
w('xl-attr-order', doc(D('<ex:p rdf:parseType="Literal"><b zz="1" a="2" ex:m="3" é="4" Z="5" ex:A="6" _u="7"/></ex:p>')))
w('xl-ws-entities', '<?xml version="1.0"?>\n<!DOCTYPE rdf:RDF [ <!ENTITY e "<i>ent</i> &amp; text"> ]>\n' + doc(D('<ex:p rdf:parseType="Literal">  [&e;]  <![CDATA[<raw>&]]>&#65;\r\n\t<b a="x\ty&#10;z"/></ex:p>'), prolog=''))
w('xl-empty', doc(D('<ex:p rdf:parseType="Literal"/><ex:q rdf:parseType="Literal"></ex:q><ex:r rdf:parseType="Literal"> </ex:r>')))
w('xl-lang', doc(D('<ex:p rdf:parseType="Literal" xml:lang="en"><b>x</b></ex:p>')))

# --- not well-formed
w('bad-mismatch', doc('<rdf:Description><ex:p>x</ex:q></rdf:Description>'))
w('bad-unclosed', f'<rdf:RDF {RDF} {EX}><rdf:Description>')
w('bad-after-root', doc(D('<ex:p>x</ex:p>')) + 'trailing')
w('bad-two-roots', doc(D('<ex:p>x</ex:p>')) + doc(D('<ex:p>y</ex:p>'), prolog=''))
w('bad-prefix', f'<rdf:RDF {RDF}><rdf:Description><ex:p>x</ex:p></rdf:Description></rdf:RDF>')
w('bad-attr-prefix', f'<rdf:RDF {RDF}><rdf:Description ex:a="1"/></rdf:RDF>')
w('bad-dup-attr', doc('<rdf:Description ex:a="1" ex:a="2"/>'))
w('bad-dup-attr-ns', f'<rdf:RDF {RDF} {EX} xmlns:ex2="http://ex/"><rdf:Description ex:a="1" ex2:a="2"/></rdf:RDF>')
w('bad-lt-attr', doc('<rdf:Description ex:a="a<b"/>'))
w('bad-amp', doc(D('<ex:p>a & b</ex:p>')))
w('bad-ctrl', doc(D('<ex:p>a\x01b</ex:p>')))
w('bad-cdata-end', doc(D('<ex:p>a]]>b</ex:p>')))
w('bad-comment', doc(D('<!-- a -- b --><ex:p>x</ex:p>')))
w('bad-comment-end', doc(D('<!-- a ---><ex:p>x</ex:p>')))
w('bad-pi-xml', doc(D('<?xml version="1.0"?><ex:p>x</ex:p>')))
w('bad-pi-XML', doc(D('<?XmL x?><ex:p>x</ex:p>')))
w('bad-decl-late', '\n<?xml version="1.0"?>\n' + doc(D('<ex:p>x</ex:p>'), prolog=''))
w('bad-xmlns-empty', f'<rdf:RDF {RDF} xmlns:ex=""><rdf:Description/></rdf:RDF>')
w('bad-xmlns-xml', f'<rdf:RDF {RDF} xmlns:xml="http://other/"><rdf:Description/></rdf:RDF>')
w('ok-xmlns-xml', f'<rdf:RDF {RDF} xmlns:xml="http://www.w3.org/XML/1998/namespace" {EX}><rdf:Description rdf:about="http://ex/s" xml:lang="en"><ex:p>x</ex:p></rdf:Description></rdf:RDF>')
w('bad-xmlns-xmlns', f'<rdf:RDF {RDF} xmlns:xmlns="http://www.w3.org/2000/xmlns/"><rdf:Description/></rdf:RDF>')
w('bad-qname', f'<rdf:RDF {RDF} {EX}><rdf:Description><ex:a:b>x</ex:a:b></rdf:Description></rdf:RDF>')
w('bad-name-start', doc(D('<ex:1p>x</ex:1p>')))
w('ok-name-chars', doc(D('<ex:p-1.x_é中>x</ex:p-1.x_é中><ex:_p>y</ex:_p>')))
w('bad-no-space-attrs', doc('<rdf:Description ex:a="1"ex:b="2"/>'))
w('bad-unquoted', doc('<rdf:Description ex:a=1/>'))
w('bad-ws-only', '  \n')
w('bad-decl-only', '<?xml version="1.0"?>\n')
w('bad-text-only', 'hello')
w('bad-doctype-twice', '<?xml version="1.0"?><!DOCTYPE a><!DOCTYPE a>' + doc(D('<ex:p>x</ex:p>'), prolog=''))
w('bad-doctype-late', doc(D('<ex:p>x</ex:p>')).replace('<rdf:Description', '<!DOCTYPE a><rdf:Description', 1))
w('bad-ref-prolog', '<?xml version="1.0"?>&#32;' + doc(D('<ex:p>x</ex:p>'), prolog=''))
w('bad-charref', doc(D('<ex:p>&#xZZ;</ex:p>')))
w('bad-charref-0', doc(D('<ex:p>&#0;</ex:p>')))
w('bad-charref-surrogate', doc(D('<ex:p>&#xD800;</ex:p>')))
w('bad-charref-fffe', doc(D('<ex:p>&#xFFFE;</ex:p>')))
w('ok-charref-big', doc(D('<ex:p>&#x1F600;&#x10FFFF;&#xFFFD;&#x7F;&#x85;</ex:p>')))
w('bad-fffe-literal', doc(D('<ex:p>a￾b</ex:p>')))
w('ok-del-c1-literal', doc(D('<ex:p>a\x7fb\x85c�d</ex:p>')))
w('bad-end-ws', doc(D('<ex:p>x</ ex:p>')))
w('ok-end-ws', doc(D('<ex:p >x</ex:p   ><ex:q   rdf:resource = "http://ex/o"   />')))
w('ok-quotes', doc(D("<ex:p ex:a='single \"dq\"' ex:b=\"double 'sq'\"/>")))
w('bad-decl-encoding-first', doc(D('<ex:p>x</ex:p>'), prolog='<?xml encoding="UTF-8" version="1.0"?>\n'))
w('bad-decl-standalone', doc(D('<ex:p>x</ex:p>'), prolog='<?xml version="1.0" standalone="maybe"?>\n'))
w('bad-decl-noversion', doc(D('<ex:p>x</ex:p>'), prolog='<?xml encoding="UTF-8"?>\n'))
w('ok-decl-spaces', doc(D('<ex:p>x</ex:p>'), prolog="<?xml  version = '1.0'  encoding = 'UTF-8'  standalone = 'yes' ?>\n"))
w('bad-enc-unknown', doc(D('<ex:p>x</ex:p>'), prolog='<?xml version="1.0" encoding="no-such-charset"?>\n'))
w('enc-mismatch-utf16-decl', doc(D('<ex:p>x</ex:p>'), prolog='<?xml version="1.0" encoding="UTF-16"?>\n'))

langs = ['en-Latn-Cyrl', 'EN-LATN-us-POSIX', 'zh-YUE-hk', 'zh-cmn-Hans-CN', 'zh-abc-def-ghi-jkl', 'EN-gb-OED', 'ZH-MIN-NAN', 'ART-lojban', 'SGN-ch-de', 'sgn-BE', 'i-default', 'I-nope',
         'en-a-BB-a-CC', 'en-a-BB-b-CC', 'en-a-b', 'en-a', 'en-x', 'en-x-A', 'en-x-toolongsubtag', 'en-1abc-2def', 'en-abcd-efgh', 'en-12345678-abcde', 'en-123456789', 'de-1996-1901',
         'abcd', 'abcdefgh', 'abcdefghi', 'ab1', 'a1', 'en-US-u-CO-phonebk', 'en-u-co', 'en-0-ab', 'en-GB-x-a-b-c', 'EN-latn', 'en-LATN-latn', 'en-001', 'en-01', 'en-A1', 'en-1A',
         'en-abc-abcd', 'abc-def', 'abcd-efg', 'en-Us-Latn', 'en-x-ab-x-cd', 'en-ab-cd', 'x-a-b', 'X', 'x-123456789', 'en-a-bb-x-y-z-a', 'en--', 'a-b-c']
for i, lang in enumerate(langs):
    w(f'lang2-{i:02d}', '<rdf:RDF ' + RDF + ' ' + EX + '>' + f'<rdf:Description rdf:about="http://ex/s" xml:lang="{lang}"><ex:p>x</ex:p></rdf:Description>' + '</rdf:RDF>')
hosts = ['[1::2::3::4::5::6::7::8]', '[1:2:3]', '[::1.2.3.999]', '[::1%eth0]', '[::1%25eth0]', '[1:2:3:4:5:6:7:8]', '[::ffff:192.168.0.1]', '[1:2:3:4:5:6:1.2.3.4]', '[::]', '[::1]',
         '[1::]', '[12345::1]', '[g::1]', '[1:2:3:4:5:6:7:8:9]', '[::1.2.3]', '[v1.x]', '[vF.a:b]', '[v.x]', '[v12.x]', '[]', '[1]', '[::1%25]', '[::1%25a%zz]', '[::1]x', 'x[::1]', '[::1]:80',
         '[::1]:', '[::1]:8o', 'a:b:c', 'user:pw@host', 'user@[::1]', '[::1]@host', 'host:080', 'ho%20st', 'ho%2st', 'host.', '.', '1.2.3.4', '999.1.1.1', 'xn--caf-dma.ex', 'café.ex', 'HOST.EX']
for i, host in enumerate(hosts):
    w(f'host-{i:02d}', '<rdf:RDF ' + RDF + ' ' + EX + '>' + f'<rdf:Description rdf:about="http://{host}/a"><ex:p>x</ex:p></rdf:Description>' + '</rdf:RDF>')

# ---------------------------------------------------------------------------
# Sources by name, and ZIP archives
# ---------------------------------------------------------------------------
src = os.path.join(root, 'sources')
os.makedirs(src, exist_ok=True)
def f(name, text):
    with open(os.path.join(src, name), 'wb') as h:
        h.write(text.encode('utf-8'))
def z(name, entries, method=zipfile.ZIP_DEFLATED):
    with zipfile.ZipFile(os.path.join(src, name), 'w', method) as h:
        for entry, data in entries:
            info = zipfile.ZipInfo(entry, date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = method
            h.writestr(info, data)
T = '<http://ex/s> <http://ex/p> "ttl" .\n'
Q = '<http://ex/s> <http://ex/p> "nq" <http://ex/g> .\n'
X = '<?xml version="1.0"?><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:ex="http://ex/"><rdf:Description rdf:about="http://ex/s"><ex:p>xml</ex:p></rdf:Description></rdf:RDF>\n'
# IRIs that are none: Jena warns, and keeps them as they are written - unresolved.
f('bad-iris.ttl', '<http://ex/s> <http://ex/p> <../x{y}> , <http://ex/a/../b{c}> , <local:a/../b> , <./ok> , <http://ex/a/../ok2> .\n')
# To Jena a '#' starts a fragment: what is left of the name has no extension, and is read as Turtle.
f('ha#sh.nq', '<http://ex/s> <http://ex/p> <http://ex/o> <http://ex/g> .\n')
f('ha#sh2.nq', '<http://ex/s> <http://ex/p> <http://ex/o> .\n')
# The one document of an archive, and the syntax its name gives it.
z('z1.ttl.zip', [('inner.nq', Q)])
z('z2.nt.zip', [('data.txt', T)])
z('z3.ttl.zip', [('doc', T)])
z('z4.ttl.zip', [('a.ttl', T), ('b.txt', 'junk')])
z('z5.ttl.zip', [('a.ttl', T), ('b.nt', T)])
z('z6.ttl.zip', [('__MACOSX/._a.ttl', 'junk'), ('.DS_Store', 'junk'), ('sub/', ''), ('sub/a.ttl', T)])
z('z7.nq.zip', [('dir/inner.xml', X)])
z('z8.ttl.zip', [('inner.n3', T)])
z('z9.ttl.zip', [('a.ttl', T)], zipfile.ZIP_STORED)
z('Z10.TTL.ZIP', [('A.TTL', T)])
z('z11.nq.zip', [('doc.dat', Q)])
z('z12.ttl.zip', [('a.txt', 'x'), ('b.txt', 'y')])
z('z13.ttl.zip', [('only/', '')])
z('z14.rdf.zip', [('inner', X)])
z('z15.ttl.zip', [('a.ttl.gz', 'notgz')])
z('z16.ttl.zip', [('a.owl', X), ('readme.md', 'hi')])
# An entry's extension that Jena knows for another syntax, or for none.
for ext in ['csv', 'tsv', 'rj', 'trix', 'jena', 'shc', 'shaclc', 'pbrdf', 'rpb', 'jsonld11', 'owl', 'xml', 'json', 'n3', 'text', 'srj', 'srx', 'thrift', 'TTL', 'Nq']:
    z(f'e_{ext}.ttl.zip', [('data.' + ext, T)])

# ---------------------------------------------------------------------------
# JSON-LD
# ---------------------------------------------------------------------------
import gzip, json

jl = os.path.join(root, 'jsonld')
os.makedirs(os.path.join(jl, 'ctx'), exist_ok=True)
def j(name, value, raw=None):
    """A document: `value` as JSON, or the bytes `raw`."""
    with open(os.path.join(jl, name + '.jsonld'), 'wb') as h:
        h.write(raw if raw is not None else (value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)).encode('utf-8'))
XSD = 'http://www.w3.org/2001/XMLSchema#'
S = 'http://ex/s'
def node(**members):
    return {'@id': S, **{('http://ex/' + k if not k.startswith('@') else k): v for k, v in members.items()}}

# --- numbers: which are integers, which doubles, and how each is written
j('n-plain', '{"@id":"http://ex/s","http://ex/p":[1, -1, 0, -0, 12345678901234567890, 1e2, 1.0, 1.5, -1.5, 1e21, 1e20, 999999999999999999999, '
             '1000000000000000000000, 0.1, 1E-7, 5e-324, 1.7976931348623157e308, 1e400, -1e400, 1.10, 100.0, 1.0e1, 0.0, -0.0, '
             '123456789.123456789, 0.12345678901234565, 0.12345678901234575, 1.000000000000000000001, 99999999999999995, 2.50E+3, 1e-1, -1e21, -999999999999999999999.5]}')
j('n-typed', '{"@id":"http://ex/s","http://ex/p":[{"@value":1,"@type":"%sdouble"},{"@value":1.5,"@type":"%sinteger"},{"@value":1e21,"@type":"http://ex/dt"},'
             '{"@value":2,"@type":"%sfloat"},{"@value":true,"@type":"%sstring"},{"@value":false,"@type":"http://ex/dt"},{"@value":1.0,"@type":"%sdecimal"},'
             '{"@value":0,"@type":"%sdouble"},{"@value":-0.0,"@type":"%sdouble"},{"@value":"text","@type":"%sdouble"},{"@value":1e2,"@type":"%sint"}]}' % ((XSD,) * 9))
j('n-json', '{"@id":"http://ex/s","http://ex/p":{"@type":"@json","@value":[1.0, 1e21, 1e-7, 0.000001, "\\u00e9\\n\\u0001\\"\\\\/\\u2028", {"b":null,"a":[true,false],"\\u00e9":1,"A":2,"aa":3,"":4}, '
            '123456789012345680000, -0.0, 4.50, 1e20, 333333333.33333329, 2e-3, 5e-324, 1.7976931348623157e308, 12345678901234567890, 0.1e1, 100]}}')
j('n-json-scalars', '{"@id":"http://ex/s","http://ex/p":[{"@type":"@json","@value":null},{"@type":"@json","@value":"s"},{"@type":"@json","@value":1.50},{"@type":"@json","@value":true},{"@type":"@json","@value":[]},{"@type":"@json","@value":{}}]}')
j('n-json-negative', '{"@id":"http://ex/s","http://ex/p":{"@type":"@json","@value":[-1.5, -2.5, -1, -10, -0.5, -123.456e5, 1e-21, 1.1e-21, 1e-22, 0.12345675, 0.12345685, 0.123456751, 1e-8, '
                     '0.00000005, 0.00000015, 9.99999995, 99999999999999999999.99999999, -1e-30, -1e30, 9.5e21, 1.5e21, 2.5e21, 999999999999999999999, 1000000000000000000000]}}')
j('n-json-keys', r'{"@id":"http://ex/s","http://ex/p":{"@type":"@json","@value":{"k\u007f":1,"k\u0001":2,"k\n":3,"k/":4,"k\"":5,"k\\":6,"😀":7,"￿":8,"é":9,"é":10}}}')
j('n-json-huge', '{"@id":"http://ex/s","http://ex/p":{"@type":"@json","@value":[1e400]}}')
j('n-tiny-exponent', '{"@id":"http://ex/s","http://ex/p":1e-200000}')
j('n-huge-exponent', '{"@id":"http://ex/s","http://ex/p":1e1000000}')
j('n-long', '{"@id":"http://ex/s","http://ex/p":%s}' % ('9' * 1500))
j('n-id-number', '{"@id": 5, "http://ex/p": 1}')
j('n-context-type', {'@context': {'p': {'@id': 'http://ex/p', '@type': XSD + 'double'}, 'q': {'@id': 'http://ex/q', '@type': '@id'}}, '@id': S, 'p': [1, 2.5, 'x', True], 'q': [1, 'rel']})

# --- JSON itself
j('j-duplicate-keys', '{"@id":"http://ex/a","http://ex/p":"first","@id":"http://ex/b","http://ex/p":"second"}')
j('j-trailing', '{"@id":"http://ex/s","http://ex/p":1} this is not JSON')
j('j-trailing-value', '{"@id":"http://ex/s","http://ex/p":1}{"@id":"http://ex/t","http://ex/p":2}')
j('j-bom', '', raw=codecs.BOM_UTF8 + b'{"@id":"http://ex/s","http://ex/p":"caf\xc3\xa9"}')
j('j-utf16le-bom', '', raw=codecs.BOM_UTF16_LE + '{"@id":"http://ex/s","http://ex/p":"café"}'.encode('utf-16-le'))
j('j-utf16be', '', raw='{"@id":"http://ex/s","http://ex/p":"café"}'.encode('utf-16-be'))
j('j-utf16le', '', raw='{"@id":"http://ex/s","http://ex/p":"café"}'.encode('utf-16-le'))
j('j-utf32be', '', raw='{"@id":"http://ex/s","http://ex/p":"café"}'.encode('utf-32-be'))
j('j-bad-utf8', '', raw=b'{"@id":"http://ex/s","http://ex/p":"caf\xe9 \xff\xfe x"}')
j('j-scalar', '5')
j('j-string', '"http://ex/s"')
j('j-null', 'null')
j('j-empty-array', '[]')
j('j-empty-object', '{}')
j('j-array-of-scalars', '[1, "a", null, true]')
j('j-whitespace', '  \n ')
j('j-lone-surrogate', '{"@id":"http://ex/s","http://ex/p":"a\\ud800b"}')
j('j-surrogate-pair', '{"@id":"http://ex/s","http://ex/p":"a\\ud83d\\ude00b \\u0000 \\u001f \\/"}')
j('j-control', '{"@id":"http://ex/s","http://ex/p":"a\tb"}')
j('j-comment', '{"@id":"http://ex/s", /* c */ "http://ex/p":1}')
j('j-trailing-comma', '{"@id":"http://ex/s","http://ex/p":[1,2,]}')
j('j-leading-zero', '{"@id":"http://ex/s","http://ex/p":[01]}')
j('j-plus', '{"@id":"http://ex/s","http://ex/p":+1}')
j('j-single-quotes', "{'@id':'http://ex/s'}")
j('j-unquoted-key', '{@id:"http://ex/s"}')
j('j-nan', '{"@id":"http://ex/s","http://ex/p":NaN}')
j('j-deep-900', '[' * 900 + '{"@id":"http://ex/s","http://ex/p":1}' + ']' * 900)
j('j-deep-1100', '[' * 1100 + '{"@id":"http://ex/s","http://ex/p":1}' + ']' * 1100)
j('j-deep-5000', '[' * 5000 + '{"@id":"http://ex/s","http://ex/p":1}' + ']' * 5000)
j('j-unclosed', '{"@id":"http://ex/s","http://ex/p":[1,2')

# --- contexts by reference: from the tree of sources, and from nowhere else
with open(os.path.join(jl, 'ctx', 'context.jsonld'), 'wb') as h:
    h.write(json.dumps({'@context': {'@base': 'http://ignored/', 'ex': 'http://ex/', 'name': 'ex:name', 'knows': {'@id': 'ex:knows', '@type': '@id'}}}).encode())
with open(os.path.join(jl, 'ctx', 'nested.jsonld'), 'wb') as h:
    h.write(json.dumps({'@context': ['context.jsonld', {'more': 'http://ex/more'}]}).encode())
with open(os.path.join(jl, 'ctx', 'not-a-context.jsonld'), 'wb') as h:
    h.write(json.dumps({'name': 'http://ex/name'}).encode())
with open(os.path.join(jl, 'ctx', 'array.jsonld'), 'wb') as h:
    h.write(json.dumps([{'@context': {'name': 'http://ex/name'}}]).encode())
with open(os.path.join(jl, 'ctx', 'self.jsonld'), 'wb') as h:
    h.write(json.dumps({'@context': ['self.jsonld', {'name': 'http://ex/name'}]}).encode())
doc = {'@id': 'me', 'name': 'Ann', 'knows': 'you'}
j('c-relative', {'@context': 'ctx/context.jsonld', **doc})
j('c-relative-dot', {'@context': './ctx/../ctx/context.jsonld', **doc})
j('c-relative-escaped', {'@context': 'ctx/con%74ext.jsonld', **doc})
j('c-nested', {'@context': 'ctx/nested.jsonld', **doc, 'more': 1})
j('c-not-a-context', {'@context': 'ctx/not-a-context.jsonld', **doc})
j('c-array-document', {'@context': 'ctx/array.jsonld', **doc})
j('c-missing', {'@context': 'ctx/missing.jsonld', **doc})
j('c-outside', {'@context': '../outside.jsonld', **doc})
j('c-remote', {'@context': 'http://example.org/context.jsonld', **doc})
j('c-remote-https', {'@context': 'https://example.org/context.jsonld', **doc})
j('c-other-scheme', {'@context': 'ftp://example.org/context.jsonld', **doc})
j('c-query', {'@context': 'ctx/context.jsonld?v=1', **doc})
j('c-fragment', {'@context': 'ctx/context.jsonld#x', **doc})
j('c-not-a-uri', {'@context': 'ctx/con text.jsonld', **doc})
j('c-twice', {'@context': ['ctx/context.jsonld', 'ctx/context.jsonld', {'x': 'http://ex/x'}], **doc, 'x': 1})
j('c-import', {'@context': {'@import': 'ctx/context.jsonld', 'name': 'http://other/name', 'extra': 'http://ex/extra'}, **doc, 'extra': 1})
j('c-import-nested', {'@context': {'@import': 'ctx/nested.jsonld'}, **doc})
j('c-scoped-reference', {'@context': {'T': {'@id': 'http://ex/T', '@context': 'ctx/context.jsonld'}}, '@type': 'T', **doc})
j('c-scoped-missing', {'@context': {'T': {'@id': 'http://ex/T', '@context': 'ctx/missing.jsonld'}}, '@id': S})
j('c-property-scoped-reference', {'@context': {'p': {'@id': 'http://ex/p', '@context': 'ctx/context.jsonld'}}, '@id': S, 'p': {'name': 'in p', 'knows': 'x'}})
j('c-null-then-reference', {'@context': [{'gone': 'http://ex/gone'}, None, 'ctx/context.jsonld'], **doc, 'gone': 1})
j('c-self', {'@context': 'ctx/self.jsonld', **doc})

# --- contexts: where Titanium has its own reading
j('c-version', {'@context': {'@version': 1.1, 'p': 'http://ex/p'}, '@id': S, 'p': 1})
j('c-version-string', {'@context': {'@version': '1.1', 'p': 'http://ex/p'}, '@id': S, 'p': 1})
j('c-version-110', '{"@context": {"@version": 1.10, "p": "http://ex/p"}, "@id": "http://ex/s", "p": 1}')
j('c-version-11e0', '{"@context": {"@version": 1.1e0, "p": "http://ex/p"}, "@id": "http://ex/s", "p": 1}')
j('c-version-10', {'@context': {'@version': 1.0, 'p': 'http://ex/p'}, '@id': S, 'p': 1})
j('c-base', {'@context': {'@base': 'http://base/a/b/', 'p': {'@id': 'http://ex/p', '@type': '@id'}}, '@id': 'me', 'p': ['x', '../y', '', '#f', '?q', '//h/z', '/abs', 'a%20b', 'c d']})
j('c-base-relative', {'@context': [{'@base': 'http://base/a/b/'}, {'@base': '../c/'}, {'@base': ''}, {'p': {'@id': 'http://ex/p', '@type': '@id'}}], '@id': 'me', 'p': 'x'})
j('c-base-null', {'@context': {'@base': None, 'p': {'@id': 'http://ex/p', '@type': '@id'}}, '@id': 'me', 'p': ['x', 'http://ex/kept']})
j('c-base-invalid', {'@context': {'@base': 'http://base/a b/'}, '@id': 'me', 'http://ex/p': 1})
j('c-base-opaque', {'@context': {'@base': 'urn:x:y', 'p': {'@id': 'http://ex/p', '@type': '@id'}}, '@id': 'me', 'p': ['x', '#f', '']})
j('c-vocab-relative', {'@context': [{'@base': 'http://base/a/'}, {'@vocab': 'voc/'}, {'@vocab': 'more#'}], '@id': S, 'p': 1, '@type': 'T'})
j('c-vocab-empty', {'@context': {'@vocab': ''}, '@id': S, 'p': 1})
j('c-vocab-blank', {'@context': {'@vocab': '_:v'}, '@id': S, 'p': 1, '@type': 'T'})
j('c-vocab-invalid', {'@context': {'@vocab': 'a b'}, '@id': S, 'p': 1})
j('c-forward-string', {'@context': {'p': {'@id': 'http://ex/p', '@type': 'dt'}, 'dt': 'http://ex/dt'}, '@id': S, 'p': 'x'})
j('c-forward-object', {'@context': {'p': {'@id': 'http://ex/p', '@type': 'dt'}, 'dt': {'@id': 'http://ex/dt'}}, '@id': S, 'p': 'x'})
j('c-forward-prefix', {'@context': {'p': 'ex:p', 'ex': 'http://ex/'}, '@id': S, 'p': 'x'})
j('c-protected-dependency', {'@context': [{'@protected': True, 'p': 'ex:p', 'ex': 'http://ex/'}, {'ex': 'http://other/'}], '@id': S, 'p': 'x', 'ex:q': 1})
j('c-protected', {'@context': [{'@protected': True, 'p': 'http://ex/p'}, {'p': 'http://other/p'}], '@id': S, 'p': 'x'})
j('c-protected-same', {'@context': [{'@protected': True, 'p': 'http://ex/p'}, {'p': 'http://ex/p'}], '@id': S, 'p': 'x'})
j('c-protected-null', {'@context': [{'@protected': True, 'p': 'http://ex/p'}, None], '@id': S, 'p': 'x'})
j('c-cyclic', {'@context': {'a': 'b:x', 'b': 'a:y'}, '@id': S, 'a': 1})
j('c-keyword-alias', {'@context': {'id': '@id', 'type': '@type', 'value': '@value', 'lang': '@language', 'p': 'http://ex/p'}, 'id': S, 'type': 'http://ex/T', 'p': {'value': 'v', 'lang': 'EN-gb'}})
j('c-keyword-like', {'@context': {'@foo': 'http://ex/foo', 'p': {'@id': '@bar'}, 'q': 'http://ex/q'}, '@id': S, '@foo': 1, 'p': 2, 'q': 3, '@baz': 4})
j('c-relative-term', {'@context': {'p': 'rel/p', 'q': {'@id': 'rel2'}, 'r': 'x:y'}, '@id': S, 'p': 1, 'q': 2, 'r': 3})
j('c-term-colon', {'@context': {'ex': 'http://ex/', 'ex:p': {'@type': '@id'}, 'a/b': 'http://ex/ab', 'x:y': 'http://ex/xy'}, '@id': S, 'ex:p': 'o', 'a/b': 1, 'x:y': 2})
j('c-prefix-flag', {'@context': {'a': 'http://ex/a', 'b': 'http://ex/b#', 'c': {'@id': 'http://ex/c/'}, 'd': {'@id': 'http://ex/d', '@prefix': True}}, '@id': S, 'a:x': 1, 'b:x': 2, 'c:x': 3, 'd:x': 4})
j('c-type-scoped', {'@context': {'@vocab': 'http://ex/', 'T': {'@context': {'p': 'http://scoped/p', 'U': {'@context': {'p': 'http://deeper/p'}}}}}, '@id': S, '@type': 'T', 'p': {'p': 'inner: the scope has ended', '@type': 'U'}})
j('c-property-scoped', {'@context': {'@vocab': 'http://ex/', 'p': {'@context': {'q': 'http://scoped/q'}}}, '@id': S, 'q': 1, 'p': {'q': 2, 'p': {'q': 3}}})
j('c-propagate', {'@context': {'@vocab': 'http://ex/', 'T': {'@context': {'@propagate': True, 'q': 'http://scoped/q'}}}, '@id': S, '@type': 'T', 'p': {'q': 'still scoped'}})
j('c-language', {'@context': {'@language': 'EN-us', 'p': 'http://ex/p', 'q': {'@id': 'http://ex/q', '@language': None}, 'r': {'@id': 'http://ex/r', '@language': 'DE'}, 'd': {'@id': 'http://ex/d', '@direction': 'rtl'}},
                 '@id': S, 'p': ['a', {'@value': 'b', '@language': 'FR'}, {'@value': 'c'}, 1], 'q': 'no language', 'r': 'deutsch', 'd': 'directed'})
j('c-direction', {'@context': {'@direction': 'RTL', '@language': 'ar', 'p': 'http://ex/p'}, '@id': S, 'p': ['a', {'@value': 'b', '@direction': 'ltr'}]})
j('c-direction-invalid', {'@context': {'@direction': 'up', 'p': 'http://ex/p'}, '@id': S, 'p': 'a'})

# --- IRIs: what java.net.URI makes of them
ids = ['a%20b', 'caf%C3%A9', 'x y', 'http://ex/a b', 'http://ex/a%20b', 'http://ex/a/../b', 'http://ex/é', 'http://ex/a{b}', 'urn:x', 'urn:', 'mailto:a@b', '#frag', '?q', '../up',
       '//host/x', 'http://ex/a?b[c]', 'http://[::1]/', '_:b', '_:b.', '_: x', '_:', 'a:', 'http://', 'http:rel', 'HTTP://EX/Upper', 'http://ex/%zz', 'http://ex/a#b#c',
       'http://ex/　', 'http://ex/\U0001F600', '%41', 'a/./b/../c', ' leading', 'trailing ', 'http://ex:80/', 'http://ex:port/', 'http://user:pw@ex/', '1a:b', 'a b:c',
       'http://ex/a|b', 'http://ex/a\\b', 'tag:x,2020:y', 'x:', 'http://ex/caf%C3%A9', '%C3', 'a%2Fb', 'http://ex/a%2Fb/../c', './', '.', '..', '']
j('i-ids', {'@context': {'p': {'@id': 'http://ex/p', '@type': '@id'}}, '@id': S, 'p': ids})
j('i-subjects', [{'@id': i, 'http://ex/n': n} for n, i in enumerate(ids)])
j('i-types', {'@id': S, '@type': ids})
j('i-properties', {'@id': S, **{i: n for n, i in enumerate(ids) if i}})
j('i-graphs', [{'@id': i, '@graph': [{'@id': S, 'http://ex/n': n}]} for n, i in enumerate(ids)])
j('i-vocab-types', {'@context': {'@vocab': 'http://ex/v#'}, '@id': S, '@type': ids})
j('i-datatypes', {'@id': S, 'http://ex/p': [{'@value': 'v', '@type': i} for i in ids if i]})
j('i-list-of-ids', {'@context': {'p': {'@id': 'http://ex/p', '@type': '@id', '@container': '@list'}}, '@id': S, 'p': ids[:12]})

# --- languages
tags = ['en', 'EN-us', 'en_US', '', 'x-private', 'X-AB', 'sgn-be-fr', 'de-CH-1996', 'en-a-bb', 'en--ltr', 'i-klingon', 'zh-Hant-TW', 'en-Latn-Cyrl', 'toolonglanguage', 'e', 'en-', ' en', '123', 'en-x', 'EN-LATN-us-POSIX']
j('l-tags', {'@id': S, 'http://ex/p': [{'@value': t, '@language': t} for t in tags]})
j('l-map', {'@context': {'p': {'@id': 'http://ex/p', '@container': '@language'}, 'none': '@none'}, '@id': S, 'p': {**{t: 'v ' + t for t in tags if t}, '@none': 'no tag', 'none': 'alias of none', 'de': ['a', None, 'b']}})
j('l-not-string', {'@id': S, 'http://ex/p': {'@value': 'v', '@language': 5}})
j('l-with-type', {'@id': S, 'http://ex/p': {'@value': 'v', '@language': 'en', '@type': 'http://ex/dt'}})
j('l-number-value', {'@id': S, 'http://ex/p': {'@value': 5, '@language': 'en'}})
j('l-direction', {'@id': S, 'http://ex/p': [{'@value': 'a', '@language': 'ar', '@direction': 'rtl'}, {'@value': 'b', '@direction': 'ltr'}]})
j('l-direction-invalid', {'@id': S, 'http://ex/p': {'@value': 'a', '@direction': 'RTL'}})

# --- the order of blank nodes, which is the order of the store's
j('b-many', {'@id': S, 'http://ex/p': [{'http://ex/n': n} for n in range(25)], 'http://ex/a': [{'@id': '_:b%d' % n, 'http://ex/m': n} for n in (3, 1, 2)], 'http://ex/z': {'@list': [{'http://ex/k': 1}, {'@list': [{}, 1]}, 'x']}})
j('b-labels', [{'@id': '_:z', 'http://ex/p': {'@id': '_:a'}}, {'@id': '_:a', 'http://ex/p': {'@id': '_:b0'}, '@type': '_:t'}, {'@id': '_:b0', 'http://ex/p': {'@id': '_:z'}}, {'http://ex/p': 1}])
j('b-graphs', [{'@graph': [{'http://ex/p': 1}]}, {'@id': '_:g', '@graph': [{'@id': '_:x', 'http://ex/p': {'@id': '_:g'}}]}, {'@id': 'http://ex/g', '@graph': [{'http://ex/p': {'@list': [1, 2]}}, {'@id': '_:x', 'http://ex/q': 2}]}, {'@id': '_:x', 'http://ex/r': 3}])
j('b-reverse', {'@context': {'child': {'@reverse': 'http://ex/parent'}}, '@id': S, 'child': [{'http://ex/n': 1}, {'@id': '_:c', 'child': {}}], '@reverse': {'http://ex/r': [{'http://ex/n': 2}]}})
j('b-properties', {'@id': S, '_:p': 1, 'http://ex/b': {'_:q': {'@id': '_:p'}}, 'http://ex/a': {'@id': '_:q'}})
j('b-included', {'@context': {'@vocab': 'http://ex/'}, '@id': S, 'p': {'x': 1}, '@included': [{'y': 2}, {'@id': '_:i', 'z': {'w': 3}}]})
j('b-nest', {'@context': {'@vocab': 'http://ex/', 'n': '@nest'}, '@id': S, 'n': [{'p': {'x': 1}}, {'q': {'y': 2}, 'n': {'r': {}}}], 'a': {}})
j('b-index-maps', {'@context': {'@vocab': 'http://ex/', 'byId': {'@id': 'p', '@container': '@id'}, 'byType': {'@id': 'q', '@container': '@type'}, 'byIndex': {'@id': 'r', '@container': '@index'},
                                'byGraph': {'@id': 's', '@container': ['@graph', '@id']}, 'byProp': {'@id': 't', '@container': '@index', '@index': 'key'}},
                   '@id': S, 'byId': {'_:one': {'n': 1}, 'http://ex/two': {'n': 2}, '@none': {'n': 3}}, 'byType': {'T': {'n': 4}, 'U': [{'n': 5}, {'@id': '_:one'}]},
                   'byIndex': {'i': [{'n': 6}, 'text'], 'j': {'n': 7}}, 'byGraph': {'http://ex/g1': {'n': 8}, '_:g2': [{'n': 9}]}, 'byProp': {'k1': {'n': 10}, 'k2': {'key': 'had one', 'n': 11}}})
j('b-duplicates', {'@id': S, 'http://ex/p': [1, 1, 1.0, '1', {'@value': 1}, {'@id': 'http://ex/o'}, {'@id': 'http://ex/o'}, {'@value': 'a', '@language': 'en'}, {'@value': 'a', '@language': 'EN'}, {'@list': [1]}, {'@list': [1]}]})
j('b-merge', [{'@id': S, '@type': 'http://ex/T', 'http://ex/p': 1}, {'@id': S, '@type': ['http://ex/U', 'http://ex/T'], 'http://ex/p': [2, 1]}])
j('b-index-conflict', [{'@id': S, '@index': 'a'}, {'@id': S, '@index': 'b'}])
j('b-index-same', [{'@id': S, '@index': 'a', 'http://ex/p': 1}, {'@id': S, '@index': 'a'}])
j('b-two-types', {'@context': {'type': '@type', 'kind': '@type'}, '@id': S, 'type': 'http://ex/T', 'kind': ['http://ex/U', 'http://ex/V']})
j('b-two-types-strings', {'@context': {'type': '@type', 'kind': '@type'}, '@id': S, 'type': 'http://ex/T', 'kind': 'http://ex/U'})
j('b-graph-null', {'@id': 'http://ex/g', '@graph': None})
j('b-graph-scalar', {'@id': 'http://ex/g', '@graph': 'text'})
j('b-list-null', {'@id': S, 'http://ex/p': {'@list': None}})
j('b-set', {'@id': S, 'http://ex/p': {'@set': [1, None, {'@set': [2]}]}, 'http://ex/q': {'@set': None}})
j('b-value-null', {'@id': S, 'http://ex/p': [{'@value': None}, None, {'@value': None, '@type': '@json'}]})
j('b-id-null', {'@id': None, 'http://ex/p': {'@id': None}})
j('b-free-floating', [{'@id': S}, {'@value': 'x'}, {'@list': [1]}, 'scalar', {'@graph': [{'@id': 'http://ex/t', 'http://ex/p': 1}]}])
j('b-colliding', {'@context': {'id': '@id'}, '@id': S, 'id': 'http://ex/t'})
j('b-type-not-string', {'@id': S, '@type': [1]})
j('b-value-object-extra', {'@id': S, 'http://ex/p': {'@value': 'v', 'http://ex/q': 1}})
j('b-list-in-reverse', {'@id': S, '@reverse': {'http://ex/r': {'@list': [1]}}})

# --- packed, as any source
with gzip.GzipFile(os.path.join(jl, 'z-gzip.jsonld.gz'), 'wb', mtime=0) as h:
    h.write(json.dumps({'@context': 'ctx/context.jsonld', **doc}).encode())
with zipfile.ZipFile(os.path.join(jl, 'z-zip.jsonld.zip'), 'w', zipfile.ZIP_DEFLATED) as h:
    info = zipfile.ZipInfo('inner.jsonld', date_time=(1980, 1, 1, 0, 0, 0))
    info.compress_type = zipfile.ZIP_DEFLATED
    h.writestr(info, json.dumps({'@context': 'ctx/context.jsonld', **doc}))

print(len(os.listdir(out)), 'RDF/XML documents,', len(os.listdir(src)), 'sources,', sum(len(f) for _, _, f in os.walk(jl)), 'JSON-LD documents')
