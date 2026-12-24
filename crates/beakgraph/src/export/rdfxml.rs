//! RDF/XML as Jena's pretty writer writes it (`RDFFormat.RDFXML_PRETTY`:
//! `RDFXML_Abbrev`, its `Unparser`, and `BaseXMLWriter`), the writer the
//! reference's endpoint answers `application/rdf+xml` with.
//!
//! The graph is Jena's `GraphMemValue` ([`ValueGraph`]): its order of
//! statements, and of each subject's, decides what is written first and what
//! nests in what. The subjects are listed as `Unparser.listSubjects` lists
//! them - the resources of the "pleasing" OWL and RDFS types, those that are
//! no statement's object, those on a cycle, then the rest - each out of a
//! `java.util.HashSet` of nodes, in its order. A subject's type, if its
//! first `rdf:type` is an IRI that splits, names its element; a blank node
//! that is one statement's object and has no type is written inside that
//! statement (`rdf:parseType="Resource"`), one with a type as a nested node,
//! a list of them as `rdf:parseType="Collection"`, `rdf:_n` as `rdf:li`.
//! Namespaces are the query's prefixes - every one, used or not - the RDF
//! namespace, and those of the predicates and types, an unnamed one `j.0`,
//! `j.1`, ... as a `java.util.HashSet` of them gives them out, declared in
//! the order of a `java.util.HashMap`. Lines break where Jena's column count
//! (in UTF-16 units) passes 60, and end as Java's `line.separator` does:
//! `\r\n` on Windows, `\n` elsewhere.
//!
//! What Jena's writer would do with a base (`rdf:ID`, `xml:base`, reified
//! statements written back as `rdf:ID` on a property) is left out: the
//! endpoint writes without one, and none of it can happen then. A triple term
//! or a sequence is refused before this is reached.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;

use super::java::{bucket, prefix_map, string_hash};
use super::jsonld::{ValueGraph, java_node_hash};
use super::xmlchar::{is_valid_ncname_10, split_xml10, split_xml11};
use crate::term::{Direction, Term};
use crate::{Error, Result};

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const OWL: &str = "http://www.w3.org/2002/07/owl#";
const ITS: &str = "http://www.w3.org/2005/11/its";
const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
const LANG_STRING: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString";
const DIR_LANG_STRING: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString";

/// Java's `line.separator`.
const NEWLINE: &str = if cfg!(windows) { "\r\n" } else { "\n" };
/// `BaseXMLWriter`'s `width` and `tabSize`.
const WIDTH: usize = 60;
const TAB: usize = 2;

/// The local names in the RDF namespace no element or attribute may have.
const BAD_RDF: [&str; 12] =
    ["RDF", "Description", "li", "about", "aboutEach", "aboutEachPrefix", "ID", "nodeID", "parseType", "datatype", "bagID", "resource"];

/// `RDFXML_Abbrev`'s top-level types, in its order.
fn pleasing_types() -> Vec<String> {
    [
        format!("{OWL}Ontology"),
        format!("{RDFS}Datatype"),
        format!("{RDFS}Class"),
        format!("{OWL}Class"),
        format!("{OWL}ObjectProperty"),
        format!("{RDF}Property"),
        format!("{OWL}DatatypeProperty"),
        format!("{OWL}TransitiveProperty"),
        format!("{OWL}SymmetricProperty"),
        format!("{OWL}FunctionalProperty"),
        format!("{OWL}InverseFunctionalProperty"),
    ]
    .to_vec()
}

/// Writes a graph - the answer of a `CONSTRUCT` or a `DESCRIBE`, its triples
/// in the order the query gave them - as the reference's endpoint writes it
/// in RDF/XML (`RDFDataMgr.write(out, model, Lang.RDFXML)`, the model's
/// prefixes the query's). A triple term or a sequence is refused; so is what
/// Jena's writer refuses: a predicate no element name can spell, a character
/// XML 1.0 cannot hold.
pub fn write_graph_rdfxml(triples: &[(Term, Term, Term)], prefixes: &[(String, String)], mut out: impl Write) -> Result<()> {
    let mut graph = ValueGraph::default();
    for (s, p, o) in triples {
        let refuse = |t: &Term| matches!(t, Term::Triple(_) | Term::Sequence(_));
        if refuse(s) || refuse(o) {
            return Err(Error::unsupported("RDF/XML cannot represent RDF 1.2 triple terms or RDF-array sequences here"));
        }
        crate::par::step();
        graph.add(s, p, o);
    }
    let mut w = Xml::new(&graph);
    w.setup_namespaces(prefixes)?;
    w.unparser(prefixes);
    w.work_out_namespaces();
    w.w_rdf()?;
    out.write_all(w.out.as_bytes())?;
    Ok(())
}

/// The capacity of a `java.util.HashMap` that holds `size` entries.
fn java_capacity(size: usize) -> usize {
    let mut capacity = 16;
    while size > capacity * 3 / 4 {
        capacity *= 2;
    }
    capacity
}

/// A `java.util.HashSet`, or a `HashMap`'s keys: each item once, in the order
/// put in, and given back in the order the set iterates.
struct JavaSet<T> {
    items: Vec<(T, i32)>,
    seen: HashSet<T>,
}

impl<T: Clone + Eq + std::hash::Hash> JavaSet<T> {
    fn new() -> Self {
        JavaSet { items: Vec::new(), seen: HashSet::new() }
    }

    fn insert(&mut self, item: T, hash: i32) -> bool {
        if !self.seen.insert(item.clone()) {
            return false;
        }
        self.items.push((item, hash));
        true
    }

    /// The items in the set's order: by bucket, and in a bucket as put in.
    fn ordered(&self) -> Vec<T> {
        let capacity = java_capacity(self.items.len());
        let mut order: Vec<usize> = (0..self.items.len()).collect();
        order.sort_by_key(|&i| (bucket(self.items[i].1, capacity), i));
        order.into_iter().map(|i| self.items[i].0.clone()).collect()
    }
}

/// A statement: its place among the graph's ([`Written::all`]).
type Stmt = usize;

/// The graph's statements in the order `find(ANY, ANY, ANY)` gives them, each
/// subject's together as `find(s, ANY, ANY)` does, and what is written of them.
/// `Unparser` asks what is left of a subject for each statement it writes; a
/// subject may have as many as the graph.
struct Written<'g> {
    all: Vec<(&'g Term, &'g Term, &'g Term)>,
    done: Vec<bool>,
    subjects: HashMap<&'g Term, Subject>,
}

/// The statements of a subject.
struct Subject {
    /// The first of them, the first that may not be written, and the end of them.
    start: Stmt,
    next: Stmt,
    end: Stmt,
    /// How many are not written.
    left: usize,
    /// The first `rdf:type` statement, if its object is a type that names an element.
    ty: Option<Stmt>,
    /// Those of `rdf:_1`, `rdf:_2` and on, by number, as they come.
    items: BTreeMap<usize, Vec<Stmt>>,
    /// Those of an `rdf:_n` past an `int`, the first of them last.
    past: Vec<Stmt>,
}

impl<'g> Written<'g> {
    fn new(graph: &'g ValueGraph) -> Self {
        let all = graph.triples();
        let rdf_type = Term::iri(format!("{RDF}type"));
        let mut subjects: HashMap<&'g Term, Subject> = HashMap::new();
        let mut from = 0;
        for of in all.chunk_by(|a, b| a.0 == b.0) {
            let end = from + of.len();
            let ty = of.iter().position(|(_, p, _)| **p == rdf_type).filter(|&i| ok_type(of[i].2).is_some()).map(|i| from + i);
            let mut subject = Subject { start: from, next: from, end, left: of.len(), ty, items: BTreeMap::new(), past: Vec::new() };
            for (s, (_, p, _)) in (from..).zip(of) {
                match ordinal(p) {
                    Ok(0) => {}
                    Ok(n) => subject.items.entry(n).or_default().push(s),
                    Err(_) => subject.past.push(s),
                }
            }
            subject.past.reverse();
            subjects.insert(of[0].0, subject);
            from = end;
        }
        Written { done: vec![false; all.len()], all, subjects }
    }

    fn done(&mut self, s: Stmt) {
        if !std::mem::replace(&mut self.done[s], true) {
            self.subjects.get_mut(self.all[s].0).expect("a statement's subject").left -= 1;
        }
    }

    /// Whether `r` has a statement left (`hasProperties`).
    fn any_left(&self, r: &Term) -> bool {
        self.subjects.get(r).is_some_and(|s| s.left > 0)
    }

    /// The first statement of `r` that is not written. `Unparser` goes through
    /// them with `listProperties`, which is lazy: it writes each it is given.
    fn next(&mut self, r: &Term) -> Option<Stmt> {
        let subject = self.subjects.get_mut(r)?;
        while subject.next < subject.end && self.done[subject.next] {
            subject.next += 1;
        }
        (subject.next < subject.end).then_some(subject.next)
    }

    /// Those of `r` not written of `rdf:_1`, `rdf:_2` and on, as far as there
    /// is one of each; the last of two with one number.
    fn items(&mut self, r: &Term) -> Result<Vec<Stmt>> {
        let Some(subject) = self.subjects.get_mut(r) else { return Ok(Vec::new()) };
        // What is written stays so: it is not looked at again.
        while subject.past.pop_if(|s| self.done[*s]).is_some() {}
        if let Some(&s) = subject.past.last() {
            ordinal(self.all[s].1)?;
        }
        let mut items = Vec::new();
        for n in 1.. {
            let Some(those) = subject.items.get_mut(&n) else { break };
            while those.pop_if(|s| self.done[*s]).is_some() {}
            let Some(&last) = those.last() else { break };
            items.push(last);
        }
        Ok(items)
    }
}

/// What kind of tag `BaseXMLWriter.tag` makes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Fast,
    Start,
    End,
    FastAttr,
}

/// How an element is named (`Unparser.WType`): `rdf:` and a local name
/// (`Description`, `li`), or an IRI split into a QName.
#[derive(Clone, Copy)]
enum WType<'g> {
    Rdf(&'static str),
    Name(&'g Term),
}

/// What is left to write of an element begun, the next last: `Unparser` goes
/// down a call or more for each node in a node, and an answer may be a chain of
/// as many blank nodes as it has statements.
enum Step<'g> {
    /// The statements given, an element each, named `rdf:li`.
    Items(std::vec::IntoIter<Stmt>),
    /// The resource's own statements, those not written.
    Properties(&'g Term),
    /// A collection's elements, a node each.
    Nodes(std::vec::IntoIter<&'g Term>),
    /// A node within a statement.
    Node(&'g Term),
    /// The end of an element named so, its content indented.
    End(WType<'g>),
    /// The resource is written.
    Written(&'g Term),
}

struct Xml<'g> {
    graph: Written<'g>,
    // BaseXMLWriter: the namespace relation, IRI to prefix and back (`Relation`, one to one).
    forward: HashMap<String, Vec<String>>,
    backward: HashMap<String, Vec<String>>,
    needed: JavaSet<String>,
    /// The namespaces declared, IRI to prefix, in `HashMap` order once worked out.
    ns: Vec<(String, String)>,
    ns_of: HashMap<String, String>,
    jena_prefix_count: usize,
    anon: HashMap<Term, String>,
    // Unparser.
    object_table: HashMap<&'g Term, u32>,
    doing: HashSet<&'g Term>,
    /// Blank nodes that begin no list, whatever is still written.
    no_list: HashSet<&'g Term>,
    left: Vec<Step<'g>>,
    pleasing: Vec<String>,
    directions: bool,
    its_prefix: String,
    its_insert: bool,
    out: String,
    column: usize,
    indent: usize,
}

impl<'g> Xml<'g> {
    fn new(graph: &'g ValueGraph) -> Self {
        let mut w = Xml {
            graph: Written::new(graph),
            forward: HashMap::new(),
            backward: HashMap::new(),
            needed: JavaSet::new(),
            ns: Vec::new(),
            ns_of: HashMap::new(),
            jena_prefix_count: 0,
            anon: HashMap::new(),
            object_table: HashMap::new(),
            doing: HashSet::new(),
            no_list: HashSet::new(),
            left: Vec::new(),
            pleasing: pleasing_types(),
            directions: false,
            its_prefix: String::new(),
            its_insert: false,
            out: String::new(),
            column: 0,
            indent: 0,
        };
        // BaseXMLWriter.setupMaps.
        for (uri, prefix) in [
            (RDF, "rdf"),
            (RDFS, "rdfs"),
            ("http://purl.org/dc/elements/1.1/", "dc"),
            ("http://purl.org/rss/1.0/", "rss"),
            ("http://www.daml.org/2001/03/daml+oil.daml#", "daml"),
            ("http://www.w3.org/2001/vcard-rdf/3.0#", "vcard"),
            (OWL, "owl"),
        ] {
            w.set11(uri, prefix);
        }
        w
    }

    // ---- BaseXMLWriter: namespaces.

    fn clear(&mut self, a: &str, b: &str) {
        if let Some(v) = self.forward.get_mut(a) {
            v.retain(|x| x != b);
        }
        if let Some(v) = self.backward.get_mut(b) {
            v.retain(|x| x != a);
        }
    }

    fn set(&mut self, a: &str, b: &str) {
        let f = self.forward.entry(a.to_owned()).or_default();
        if !f.iter().any(|x| x == b) {
            f.push(b.to_owned());
        }
        let r = self.backward.entry(b.to_owned()).or_default();
        if !r.iter().any(|x| x == a) {
            r.push(a.to_owned());
        }
    }

    /// `Relation.set11`: `a` to `b` and to nothing else, nothing else to `b`.
    fn set11(&mut self, a: &str, b: &str) {
        for v in self.forward.get(a).cloned().unwrap_or_default() {
            self.clear(a, &v);
        }
        for v in self.backward.get(b).cloned().unwrap_or_default() {
            self.clear(&v, b);
        }
        self.set(a, b);
    }

    /// `BaseXMLWriter.getPrefixFor`, which looks the IRI up among the
    /// prefixes (the relation's other side), so finds nothing but by chance.
    fn prefix_for(&self, uri: &str) -> Option<String> {
        match uri {
            "http://www.w3.org/XML/1998/namespace" => return Some("xml".into()),
            "http://www.w3.org/2000/xmlns/" => return Some("xmlns".into()),
            _ => {}
        }
        self.backward.get(uri).filter(|s| s.len() == 1).map(|s| s[0].clone())
    }

    fn check_legal_prefix(prefix: &str) -> bool {
        if prefix.is_empty() {
            return true;
        }
        if prefix.to_lowercase().starts_with("xml") || !is_valid_ncname_10(prefix) {
            return false;
        }
        // Reserved by Jena: j.<n> (n from 1), j.cook.up, j.fixup.
        let reserved = prefix.strip_prefix("j.").is_some_and(|rest| {
            rest == "cook.up" || rest == "fixup" || (rest.bytes().all(|b| b.is_ascii_digit()) && !rest.is_empty() && !rest.starts_with('0'))
        });
        !reserved
    }

    fn set_ns_prefix(&mut self, prefix: &str, uri: &str) {
        if Self::check_legal_prefix(prefix) {
            self.set11(uri, prefix);
        }
    }

    fn add_namespace(&mut self, uri: &str) {
        self.needed.insert(uri.to_owned(), string_hash(uri));
    }

    /// `BaseXMLWriter.setupNamespaces`: the model's prefixes, the RDF
    /// namespace, the predicates' namespaces (`FindNamespacesRDFXML`).
    fn setup_namespaces(&mut self, prefixes: &[(String, String)]) -> Result<()> {
        let map = prefix_map(prefixes);
        // model.getNsURIPrefix: the prefix set last for an IRI, the model's
        // prefixes set from the query's in their map's order.
        let last: HashMap<&str, &str> = map.iter().map(|(prefix, uri)| (uri.as_str(), prefix.as_str())).collect();
        for (_, uri) in &map {
            if self.prefix_for(uri).is_some() || crate::iri::jena_syntax_error(uri).is_some() {
                continue;
            }
            self.set_ns_prefix(last[uri.as_str()], uri);
            self.add_namespace(uri);
        }
        self.add_namespace(RDF);
        let mut found = JavaSet::new();
        for (_, p, _) in &self.graph.all {
            let iri = p.as_iri().unwrap_or_default();
            let ns = &iri[..split_xml11(iri)];
            found.insert(ns.to_owned(), string_hash(ns));
        }
        for ns in found.ordered() {
            self.add_namespace(&ns);
        }
        self.jena_prefix_count = 0;
        Ok(())
    }

    /// `BaseXMLWriter.workOutNamespaces`.
    fn work_out_namespaces(&mut self) {
        let mut ns = JavaSet::new();
        let mut used: HashSet<String> = HashSet::new();
        for uri in self.needed.ordered() {
            if self.ns_of.contains_key(&uri) {
                continue;
            }
            let mut val = self.forward.get(&uri).and_then(|s| s.first().cloned());
            if val.as_ref().is_some_and(|v| used.contains(v)) {
                val = None;
            }
            let val = val.unwrap_or_else(|| {
                loop {
                    let v = format!("j.{}", self.jena_prefix_count);
                    self.jena_prefix_count += 1;
                    if !used.contains(&v) {
                        break v;
                    }
                }
            });
            ns.insert(uri.clone(), string_hash(&uri));
            used.insert(val.clone());
            self.ns_of.insert(uri, val);
        }
        self.ns = ns.ordered().into_iter().map(|uri| (uri.clone(), self.ns_of[&uri].clone())).collect();
    }

    fn xmlns_decl(&self) -> Result<String> {
        let mut s = String::new();
        for (uri, prefix) in &self.ns {
            s.push_str(NEWLINE);
            s.push_str("    xmlns");
            if !prefix.is_empty() {
                s.push(':');
                s.push_str(prefix);
            }
            s.push('=');
            s.push_str(&quote(check_uri(uri)?)?);
        }
        Ok(s)
    }

    fn tag(&self, namespace: &str, local: &str, kind: Kind, local_is_qname: bool) -> Result<String> {
        if kind != Kind::Fast && kind != Kind::FastAttr {
            if !local_is_qname && !is_valid_ncname_10(local) {
                return self.split_tag(&format!("{namespace}{local}"), kind);
            }
            if namespace == RDF && BAD_RDF.contains(&local) {
                return Err(Error::Query(format!("The URI rdf:{local} cannot be serialized in RDF/XML.")));
            }
        }
        match self.ns_of.get(namespace) {
            None => {
                check_uri(namespace)?;
            }
            // The default namespace names no attribute.
            Some(p) if p.is_empty() && kind == Kind::FastAttr => {}
            Some(p) if p.is_empty() => return Ok(local.to_owned()),
            Some(p) => return Ok(format!("{p}:{local}")),
        }
        // fixupQName: a namespace declared where it is used.
        Ok(match kind {
            Kind::FastAttr => format!("xmlns:j.fixup={} j.fixup:{local}", quote(namespace)?),
            Kind::Start => format!("j.fixup:{local} xmlns:j.fixup={}", quote(namespace)?),
            Kind::End => format!("j.fixup:{local}"),
            Kind::Fast => return Err(Error::Query("RDF/XML: namespace generation reached a final FAST tag".into())),
        })
    }

    fn split_tag(&self, uriref: &str, kind: Kind) -> Result<String> {
        let split = split_xml10(uriref);
        if split == uriref.len() {
            return Err(Error::Query(format!("RDF/XML: a property no element name can spell: <{uriref}>")));
        }
        self.tag(&uriref[..split], &uriref[split..], kind, true)
    }

    fn rdf_el(&self, local: &str) -> Result<String> {
        self.tag(RDF, local, Kind::Fast, true)
    }

    fn rdf_at(&self, local: &str) -> Result<String> {
        self.tag(RDF, local, Kind::FastAttr, true)
    }

    fn anon_id(&mut self, r: &Term) -> String {
        let n = self.anon.len();
        self.anon.entry(r.clone()).or_insert_with(|| format!("A{n}")).clone()
    }

    // ---- Unparser: setup.

    /// The `Unparser` constructor: the types' namespaces, how often each
    /// resource is an object, the ITS namespace for a base direction.
    fn unparser(&mut self, prefixes: &[(String, String)]) {
        let rdf_type = Term::iri(format!("{RDF}type"));
        // addTypeNameSpaces: the objects of rdf:type, out of a HashSet of nodes.
        let mut types = JavaSet::new();
        for &(_, p, o) in &self.graph.all {
            if *p == rdf_type && matches!(o, Term::Iri(_) | Term::Blank(_)) {
                types.insert(o, java_node_hash(o));
            }
        }
        for t in types.ordered() {
            if let Some(split) = ok_type(t) {
                let iri = t.as_iri().unwrap_or_default();
                self.add_namespace(&iri[..split]);
            }
        }
        for i in 0..self.graph.all.len() {
            let o = self.graph.all[i].2;
            match o {
                Term::Iri(_) | Term::Blank(_) => *self.object_table.entry(o).or_insert(0) += 1,
                Term::Literal(l) if l.direction().is_some() && !self.directions => {
                    self.directions = true;
                    match prefix_map(prefixes).into_iter().rev().find(|(_, uri)| uri == ITS) {
                        Some((p, _)) => self.its_prefix = p,
                        None => {
                            self.its_insert = true;
                            let mut prefix = "its".to_owned();
                            let mut count = 0;
                            while prefixes.iter().any(|(p, _)| *p == prefix) {
                                prefix = format!("its.{count}");
                                count += 1;
                            }
                            self.set_ns_prefix(&prefix, ITS);
                            self.its_prefix = prefix;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // ---- Unparser: the graph as it reads it.

    /// `getType`: the object of the first `rdf:type` statement of `r`, written
    /// or not, if it is a type that names an element; and the statement.
    fn get_type(&self, r: &Term) -> Option<(Stmt, &'g Term)> {
        let ty = self.graph.subjects.get(r)?.ty?;
        Some((ty, self.graph.all[ty].2))
    }

    fn is_genuine_anon(&self, r: &Term) -> bool {
        matches!(r, Term::Blank(_)) && self.object_table.get(r).is_none_or(|&n| n <= 1)
    }

    /// The subjects of the graph, as `model.listSubjects()` gives them: out
    /// of a `HashSet` of nodes, put in as `find` gives the statements.
    fn subjects(&self) -> Vec<&'g Term> {
        let mut set = JavaSet::new();
        for of in self.graph.all.chunk_by(|a, b| a.0 == b.0) {
            set.insert(of[0].0, java_node_hash(of[0].0));
        }
        set.ordered()
    }

    /// `findInfiniteCycles`: the resources on a cycle of the statements not
    /// written yet, in the order of the `HashSet` Jena gathers them in.
    fn infinite(&self) -> Vec<&'g Term> {
        let mut nodes = JavaSet::new();
        let mut index: HashMap<&'g Term, usize> = HashMap::new();
        let mut edges: Vec<Vec<usize>> = Vec::new();
        for (&(s, _, o), done) in self.graph.all.iter().zip(&self.graph.done) {
            if *done || !matches!(o, Term::Iri(_) | Term::Blank(_)) {
                continue;
            }
            let [s, o] = [s, o].map(|t| {
                nodes.insert(t, java_node_hash(t));
                *index.entry(t).or_insert_with(|| {
                    edges.push(Vec::new());
                    edges.len() - 1
                })
            });
            edges[s].push(o);
        }
        let cyclic = on_a_cycle(&edges);
        let mut diagonal = JavaSet::new();
        for n in nodes.ordered() {
            if cyclic[index[n]] {
                diagonal.insert(n, java_node_hash(n));
            }
        }
        diagonal.ordered()
    }

    // ---- Unparser: output.

    fn print(&mut self, s: &str) {
        self.out.push_str(s);
        match s.rfind('\n') {
            Some(i) => self.column = s[i + 1..].encode_utf16().count(),
            None => self.column += s.encode_utf16().count(),
        }
    }

    fn tab(&mut self) {
        let mut desired = TAB * self.indent;
        if desired > WIDTH {
            desired = 4 + (desired - 4) % WIDTH;
        }
        if (desired == 0 && self.column == 0) || desired > self.column {
            let spaces = " ".repeat(desired - self.column);
            self.out.push_str(&spaces);
        } else {
            self.out.push_str(NEWLINE);
            self.out.push_str(&" ".repeat(desired));
        }
        self.column = desired;
    }

    fn maybe_newline(&mut self) {
        if self.column > WIDTH {
            self.tab();
        }
    }

    fn w_type_start(&mut self, wt: WType<'g>) -> Result<()> {
        self.w_type(wt, Kind::Start)
    }

    fn w_type_end(&mut self, wt: WType<'g>) -> Result<()> {
        self.w_type(wt, Kind::End)
    }

    fn w_type(&mut self, wt: WType<'g>, kind: Kind) -> Result<()> {
        let tag = match wt {
            WType::Rdf(local) => self.rdf_el(local)?,
            WType::Name(u) => self.split_tag(u.as_iri().unwrap_or_default(), kind)?,
        };
        self.print(&tag);
        Ok(())
    }

    fn print_rdf_at(&mut self, local: &str) -> Result<()> {
        let at = self.rdf_at(local)?;
        self.print(&at);
        Ok(())
    }

    fn w_uri_reference(&mut self, uri: &str) -> Result<()> {
        let quoted = quote(check_uri(uri)?)?;
        self.print(&quoted);
        Ok(())
    }

    fn w_rdf(&mut self) -> Result<()> {
        self.tab();
        self.print("<");
        let rdf = self.rdf_el("RDF")?;
        self.print(&rdf);
        self.indent += 1;
        let decl = self.xmlns_decl()?;
        self.print(&decl);
        if self.directions {
            self.indent += 1;
            if self.its_insert {
                self.tab();
                self.print("xmlns:");
                let p = self.its_prefix.clone();
                self.print(&p);
                self.print("=");
                self.print(&q(ITS));
            }
            self.tab();
            let version = format!("{}:version={}", self.its_prefix, q("2.0"));
            self.print(&version);
            self.indent -= 1;
        }
        self.print(">");
        self.w_obj_star()?;
        self.indent -= 1;
        self.tab();
        self.print("</");
        self.print(&rdf);
        self.print(">");
        self.tab();
        Ok(())
    }

    /// `wObjStar`, over `listSubjects` - stage by stage, each one's filter
    /// read as it is reached, as Jena's chain of lazy iterators reads them.
    fn w_obj_star(&mut self) -> Result<()> {
        let subjects = self.subjects();
        // pleasingTypeIterator: made when listSubjects is.
        let mut buckets: Vec<JavaSet<&'g Term>> = self.pleasing.iter().map(|_| JavaSet::new()).collect();
        for &r in &subjects {
            if let Some((_, t)) = self.get_type(r) {
                let t = t.as_iri().unwrap_or_default();
                if let Some(i) = self.pleasing.iter().position(|p| p == t) {
                    if self.is_genuine_anon(r) && self.object_table.get(r) == Some(&1) {
                        continue;
                    }
                    buckets[i].insert(r, java_node_hash(r));
                }
            }
        }
        let pleasing: Vec<&'g Term> = buckets.iter().flat_map(JavaSet::ordered).collect();
        let mut infinite: Vec<&'g Term> = Vec::new();
        let mut stage = 0;
        let mut at = 0;
        loop {
            // The next candidate of the stage, or the next stage.
            let candidate = match stage {
                0 => {
                    stage = 1;
                    self.graph.subjects.get_key_value(&Term::iri("")).map(|(r, _)| *r)
                }
                1 => {
                    if at < pleasing.len() {
                        at += 1;
                        Some(pleasing[at - 1])
                    } else {
                        // fakeStopPleasing
                        self.pleasing.clear();
                        stage = 3;
                        at = 0;
                        None
                    }
                }
                3 | 11 => {
                    let mut found = None;
                    while at < subjects.len() {
                        let r = subjects[at];
                        at += 1;
                        if stage == 11 || !self.object_table.contains_key(r) {
                            found = Some(r);
                            break;
                        }
                    }
                    if found.is_none() {
                        if stage == 11 {
                            return Ok(());
                        }
                        // fakeLazyEvaluator
                        infinite = self.infinite();
                        stage = 5;
                        at = 0;
                    }
                    found
                }
                5..=7 => {
                    let mut found = None;
                    while at < infinite.len() {
                        let r = infinite[at];
                        at += 1;
                        let keep = match stage {
                            5 => !matches!(r, Term::Blank(_)) && self.object_table.get(r).is_some_and(|&n| n > 1),
                            6 => !self.is_genuine_anon(r),
                            _ => true,
                        };
                        if keep {
                            found = Some(r);
                            break;
                        }
                    }
                    if found.is_none() {
                        // After the third pass over the cycles, the reified ones (none
                        // without a base), then the backstop: every subject.
                        stage = if stage == 7 { 11 } else { stage + 1 };
                        at = 0;
                    }
                    found
                }
                _ => unreachable!("the stages are those above"),
            };
            if let Some(r) = candidate
                && self.graph.any_left(r)
            {
                *self.object_table.entry(r).or_insert(0) += 1;
                self.w_obj(r, true)?;
                self.w_left()?;
            }
        }
    }

    /// Writes what is left of the elements begun, to the end of the outermost.
    fn w_left(&mut self) -> Result<()> {
        while let Some(step) = self.left.pop() {
            crate::par::step();
            match step {
                Step::Items(mut items) => {
                    if let Some(s) = items.next() {
                        self.left.push(Step::Items(items));
                        self.w_property_elt(WType::Rdf("li"), s)?;
                    }
                }
                Step::Properties(r) => {
                    if let Some(s) = self.graph.next(r) {
                        self.left.push(Step::Properties(r));
                        self.w_property_elt(WType::Name(self.graph.all[s].1), s)?;
                    }
                }
                Step::Nodes(mut nodes) => {
                    if let Some(r) = nodes.next() {
                        self.left.push(Step::Nodes(nodes));
                        self.w_obj(r, false)?;
                    }
                }
                Step::Node(r) => self.w_obj(r, false)?,
                Step::End(wt) => {
                    self.indent -= 1;
                    self.tab();
                    self.print("</");
                    self.w_type_end(wt)?;
                    self.print(">");
                }
                Step::Written(r) => {
                    self.doing.remove(r);
                }
            }
        }
        Ok(())
    }

    /// Begins `r`, a node: what is in it is left to write ([`Xml::w_left`]).
    fn w_obj(&mut self, r: &'g Term, top: bool) -> Result<()> {
        self.doing.insert(r);
        self.left.push(Step::Written(r));
        let Some((st, t)) = self.get_type(r) else {
            return self.w_typed_node_or_description(WType::Rdf("Description"), r);
        };
        // wTypedNodeNoProperties: one that has a type and is no genuine anonymous node, by its name alone.
        let pleasing = t.as_iri().is_some_and(|t| self.pleasing.iter().any(|p| p == t));
        let alone = !top && pleasing && !self.is_genuine_anon(r);
        self.graph.done(st);
        if alone { self.w_empty(WType::Name(t), r) } else { self.w_typed_node_or_description(WType::Name(t), r) }
    }

    /// `r` as an element with nothing in it.
    fn w_empty(&mut self, wt: WType<'g>, r: &'g Term) -> Result<()> {
        self.tab();
        self.print("<");
        self.w_type_start(wt)?;
        self.indent += 1;
        self.w_id_about_attr_opt(r)?;
        self.print("/>");
        self.indent -= 1;
        Ok(())
    }

    fn w_typed_node_or_description(&mut self, wt: WType<'g>, r: &'g Term) -> Result<()> {
        let li = self.graph.items(r)?;
        if li.is_empty() && !self.graph.any_left(r) {
            // Compact: no property left to write.
            return self.w_empty(wt, r);
        }
        for &s in &li {
            self.graph.done(s);
        }
        self.tab();
        self.print("<");
        self.w_type_start(wt)?;
        self.indent += 1;
        self.w_id_about_attr_opt(r)?;
        self.print(">");
        self.left.extend([Step::End(wt), Step::Properties(r), Step::Items(li.into_iter())]);
        Ok(())
    }

    /// The statement `s`, whichever of its elements is left to write.
    fn w_property_elt(&mut self, wt: WType<'g>, s: Stmt) -> Result<()> {
        let _ = self.w_property_elt_compact(wt, s)?
            || self.w_property_elt_collection(wt, s)?
            || self.w_property_elt_literal(wt, s)?
            || self.w_property_elt_resource(wt, s)?
            || self.w_property_elt_datatype(wt, s)?
            || self.w_property_elt_value(wt, s)?;
        Ok(())
    }

    fn w_property_elt_compact(&mut self, wt: WType<'g>, s: Stmt) -> Result<bool> {
        let r = self.graph.all[s].2;
        if !matches!(r, Term::Iri(_) | Term::Blank(_)) {
            return Ok(false);
        }
        let has = self.graph.any_left(r);
        if has && !self.doing.contains(r) {
            return Ok(false);
        }
        if !has && self.is_genuine_anon(r) {
            return Ok(false);
        }
        self.graph.done(s);
        self.tab();
        self.print("<");
        self.w_type_start(wt)?;
        self.indent += 1;
        if !self.is_genuine_anon(r) {
            let _ = self.w_node_id_attr(r)? || self.w_resource_attr(r)?;
        }
        if self.doing.contains(r) && self.is_genuine_anon(r) {
            return Err(Error::Query("RDF/XML: internal error in Unparser: genuine anon resource in cycle?".into()));
        }
        self.indent -= 1;
        self.print("/>");
        Ok(true)
    }

    /// `getRDFList`: the cells of a list whose head is `r`, each a blank node
    /// that is one statement's object and has an `rdf:first` that is a
    /// resource, an `rdf:rest`, and nothing else.
    fn rdf_list(&mut self, r: &'g Term) -> Option<Vec<[Stmt; 2]>> {
        let (first, rest, nil) = (Term::iri(format!("{RDF}first")), Term::iri(format!("{RDF}rest")), Term::iri(format!("{RDF}nil")));
        let mut cells = Vec::new();
        let mut seen: HashSet<&'g Term> = HashSet::new();
        let mut next = r;
        while *next != nil {
            let cell = if self.is_genuine_anon(next) && !self.no_list.contains(next) && seen.insert(next) {
                self.cell(next, &first, &rest)
            } else {
                None
            };
            let Some(cell) = cell else {
                // What no list goes through now, none will: statements are only written, and objects
                // only counted. So a long chain that is none is gone through once, not at each cell.
                self.no_list.extend(seen);
                return None;
            };
            cells.push(cell);
            next = self.graph.all[cell[1]].2;
        }
        (!cells.is_empty()).then_some(cells)
    }

    /// The `first` and the `rest` of `r`, if it has one of each, neither
    /// written and both of resources, and nothing else - no `rdf:type` either.
    fn cell(&self, r: &Term, first: &Term, rest: &Term) -> Option<[Stmt; 2]> {
        let subject = self.graph.subjects.get(r)?;
        if subject.left != 2 || subject.end - subject.start != 2 {
            return None;
        }
        let mut cell: [Option<Stmt>; 2] = [None, None];
        let statements = subject.start..subject.end;
        for (s, &(_, p, o)) in statements.clone().zip(&self.graph.all[statements]) {
            let ix = [first, rest].iter().position(|q| *q == p)?;
            if !matches!(o, Term::Iri(_) | Term::Blank(_)) || cell[ix].replace(s).is_some() {
                return None;
            }
        }
        let [Some(first), Some(rest)] = cell else { return None };
        Some([first, rest])
    }

    fn w_property_elt_collection(&mut self, wt: WType<'g>, s: Stmt) -> Result<bool> {
        let Some(list) = self.rdf_list(self.graph.all[s].2) else { return Ok(false) };
        self.graph.done(s);
        for &s in list.iter().flatten() {
            self.graph.done(s);
        }
        self.tab();
        self.print("<");
        self.w_type_start(wt)?;
        self.indent += 1;
        self.print(" ");
        self.print_rdf_at("parseType")?;
        self.print(&format!("={}", q("Collection")));
        self.print(">");
        let nodes: Vec<&'g Term> = list.into_iter().map(|[first, _]| self.graph.all[first].2).collect();
        self.left.extend([Step::End(wt), Step::Nodes(nodes.into_iter())]);
        Ok(true)
    }

    fn w_property_elt_literal(&mut self, wt: WType<'g>, s: Stmt) -> Result<bool> {
        let Term::Literal(l) = self.graph.all[s].2 else { return Ok(false) };
        if l.datatype() != format!("{RDF}XMLLiteral") || !well_formed_xml(l.lexical()) {
            return Ok(false);
        }
        self.graph.done(s);
        self.tab();
        self.print("<");
        self.w_type_start(wt)?;
        self.maybe_newline();
        self.print(" ");
        self.print_rdf_at("parseType")?;
        self.print(&format!("={}", q("Literal")));
        self.maybe_newline();
        self.print(">");
        self.print(l.lexical());
        self.print("</");
        self.w_type_end(wt)?;
        self.print(">");
        Ok(true)
    }

    fn w_property_elt_resource(&mut self, wt: WType<'g>, s: Stmt) -> Result<bool> {
        let res = self.graph.all[s].2;
        if !self.is_genuine_anon(res) || self.get_type(res).is_some() {
            return Ok(false);
        }
        self.graph.done(s);
        self.tab();
        self.print("<");
        self.w_type_start(wt)?;
        self.indent += 1;
        self.print(" ");
        self.print_rdf_at("parseType")?;
        self.print(&format!("={}", q("Resource")));
        self.print(">");
        self.left.extend([Step::End(wt), Step::Properties(res)]);
        Ok(true)
    }

    fn w_property_elt_datatype(&mut self, wt: WType<'g>, s: Stmt) -> Result<bool> {
        let Term::Literal(l) = self.graph.all[s].2 else { return Ok(false) };
        if is_simple_string(l) || l.language().is_some() {
            return Ok(false);
        }
        self.graph.done(s);
        self.tab();
        self.print("<");
        self.w_type_start(wt)?;
        self.maybe_newline();
        self.print(" ");
        self.print_rdf_at("datatype")?;
        self.print("=");
        self.maybe_newline();
        self.w_uri_reference(l.datatype())?;
        self.maybe_newline();
        self.print(">");
        self.print(&element_content(l.lexical())?);
        self.print("</");
        self.w_type_end(wt)?;
        self.print(">");
        Ok(true)
    }

    fn w_property_elt_value(&mut self, wt: WType<'g>, s: Stmt) -> Result<bool> {
        match self.graph.all[s].2 {
            Term::Literal(l) => {
                self.graph.done(s);
                self.tab();
                self.print("<");
                self.w_type_start(wt)?;
                self.maybe_newline();
                if let Some(lang) = l.language().filter(|t| !t.is_empty()) {
                    self.print(&format!(" xml:lang={}", q(lang)));
                    if let Some(d) = l.direction() {
                        let dir = match d {
                            Direction::Ltr => "ltr",
                            Direction::Rtl => "rtl",
                        };
                        let its = format!(" {}:dir={}", self.its_prefix, q(dir));
                        self.print(&its);
                    }
                }
                self.maybe_newline();
                self.print(">");
                self.print(&element_content(l.lexical())?);
                self.print("</");
                self.w_type_end(wt)?;
                self.print(">");
                Ok(true)
            }
            res @ (Term::Iri(_) | Term::Blank(_)) => {
                self.graph.done(s);
                self.tab();
                self.print("<");
                self.w_type_start(wt)?;
                self.print(">");
                self.tab();
                self.indent += 1;
                self.left.extend([Step::End(wt), Step::Node(res)]);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn w_id_about_attr_opt(&mut self, r: &Term) -> Result<bool> {
        // wIdAttrOpt: a genuine anonymous node is written without a name.
        if self.is_genuine_anon(r) {
            return Ok(true);
        }
        if self.w_node_id_attr(r)? {
            return Ok(true);
        }
        self.print(" ");
        self.print_rdf_at("about")?;
        self.print("=");
        let iri = r.as_iri().unwrap_or_default().to_owned();
        self.w_uri_reference(&iri)?;
        Ok(true)
    }

    fn w_node_id_attr(&mut self, r: &Term) -> Result<bool> {
        if !matches!(r, Term::Blank(_)) {
            return Ok(false);
        }
        self.print(" ");
        self.print_rdf_at("nodeID")?;
        self.print("=");
        let id = self.anon_id(r);
        self.print(&q(&id));
        Ok(true)
    }

    fn w_resource_attr(&mut self, r: &Term) -> Result<bool> {
        let Term::Iri(iri) = r else { return Ok(false) };
        let iri = iri.to_string();
        self.print(" ");
        self.print_rdf_at("resource")?;
        self.print("=");
        self.w_uri_reference(&iri)?;
        Ok(true)
    }
}

/// Which nodes reach themselves, `edges` where each leads: those with an edge
/// to themselves, and those of a strongly connected component of several, found
/// in one pass as Tarjan does, with a stack in place of the calls.
fn on_a_cycle(edges: &[Vec<usize>]) -> Vec<bool> {
    const NEW: usize = usize::MAX;
    let mut cyclic = vec![false; edges.len()];
    let (mut number, mut low) = (vec![NEW; edges.len()], vec![NEW; edges.len()]);
    // The nodes met whose component is not known yet, and the way to the one looked at.
    let (mut open, mut is_open) = (Vec::new(), vec![false; edges.len()]);
    let mut way: Vec<(usize, usize)> = Vec::new();
    let mut met = 0;
    for root in 0..edges.len() {
        if number[root] == NEW {
            way.push((root, 0));
        }
        while let Some((n, edge)) = way.last_mut() {
            crate::par::step();
            let n = *n;
            if number[n] == NEW {
                (number[n], low[n]) = (met, met);
                met += 1;
                open.push(n);
                is_open[n] = true;
            }
            if let Some(&to) = edges[n].get(*edge) {
                *edge += 1;
                cyclic[n] |= to == n;
                if number[to] == NEW {
                    way.push((to, 0));
                } else if is_open[to] {
                    low[n] = low[n].min(number[to]);
                }
                continue;
            }
            way.pop();
            if let Some(&(from, _)) = way.last() {
                low[from] = low[from].min(low[n]);
            }
            if low[n] == number[n] {
                // `n` and those met after it are a component.
                let several = open.last() != Some(&n);
                while let Some(m) = open.pop() {
                    is_open[m] = false;
                    cyclic[m] |= several;
                    if m == n {
                        break;
                    }
                }
            }
        }
    }
    cyclic
}

/// `isOKType`: where a type's IRI splits into a namespace and an element
/// name, if it is an IRI that does.
fn ok_type(t: &Term) -> Option<usize> {
    let Term::Iri(iri) = t else { return None };
    let split = split_xml10(iri);
    (split != 0 && split != iri.len()).then_some(split)
}

/// `PropertyImpl.getOrdinal`: `n` for `rdf:_n`, else 0; past an `int`, Jena fails.
fn ordinal(p: &Term) -> Result<usize> {
    let Some(local) = p.as_iri().and_then(|i| i.strip_prefix(RDF)) else { return Ok(0) };
    let Some(digits) = local.strip_prefix('_').filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())) else { return Ok(0) };
    digits.parse::<i32>().map(|n| n as usize).map_err(|_| Error::Query(format!("RDF/XML: checkOrdinal fails on {digits}")))
}

/// `Util.isSimpleString`: no language tag, and no datatype or `xsd:string`.
fn is_simple_string(l: &crate::term::Literal) -> bool {
    l.language().is_none()
        && (l.datatype() == XSD_STRING || l.datatype().is_empty())
        && l.datatype() != LANG_STRING
        && l.datatype() != DIR_LANG_STRING
}

/// Whether an `rdf:XMLLiteral`'s lexical form is XML content Jena takes.
fn well_formed_xml(lexical: &str) -> bool {
    let document = format!("<x>{lexical}</x>");
    let Ok(mut reader) = crate::rdf::xml::Reader::new(&document) else { return false };
    loop {
        match reader.next() {
            Ok(crate::rdf::xml::Event::Eof) => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
}

/// `IRIs.checkEx`: an IRI Jena does not take fails the write.
fn check_uri(uri: &str) -> Result<&str> {
    match crate::iri::jena_syntax_error(uri) {
        Some(why) => Err(Error::Query(format!("RDF/XML: <{uri}>: {why}"))),
        None => Ok(uri),
    }
}

/// `attributeQuoted`: between double quotes, as it is.
fn q(s: &str) -> String {
    format!("\"{s}\"")
}

/// `substitutedAttribute`: `Util.substituteStandardEntities`, quoted.
fn quote(s: &str) -> Result<String> {
    let standard = s.contains(['&', '<', '>', '\t', '\n', '\r', '\'', '"']);
    if !standard {
        return Ok(q(s));
    }
    let escaped = element_content(s)?
        .replace('\'', "&apos;")
        .replace('\t', "&#9;")
        .replace('\n', "&#xA;")
        .replace('\r', "&#xD;")
        .replace('"', "&quot;");
    Ok(q(&escaped))
}

/// `Util.substituteEntitiesInElementContent`: `<`, `>`, `&` and a carriage
/// return as references; another control character but tab and line feed,
/// U+FFFE or U+FFFF, cannot be written.
fn element_content(s: &str) -> Result<String> {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\r' => out.push_str("&#xD;"),
            '<' => out.push_str("&lt;"),
            '&' => out.push_str("&amp;"),
            '>' => out.push_str("&gt;"),
            '\n' | '\t' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {
                return Err(Error::Query(format!("RDF/XML cannot encode the character U+{:04X}", c as u32)));
            }
            c => out.push(c),
        }
    }
    Ok(out)
}
