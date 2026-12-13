//! The read path, timed: the operations the reference's JMH benchmarks time
//! (`benchmarks/` in its repository), on the same synthetic store, so that
//! the two can be set side by side on one machine.
//!
//! ```text
//! cargo run --release -p beakgraph --features sparql --example bench -- [options] [name...]
//!   --store <path>     the store to read (default: the synthetic store, built here
//!                      once into target/bench-data/store-<subjects>.h5); give the
//!                      reference's target/jmh-data/store-50000.h5 to read the very file
//!                      its benchmarks read
//!   --subjects <n>     the synthetic store's size (default 50000, as the reference's)
//!   --time <ms>        each measurement round's length (default 500); five rounds,
//!                      after two of warming up
//!   name...            only the benchmarks whose name holds one of these
//! ```
//!
//! The store, as the reference's `SyntheticStore` makes it: in the default
//! graph, for each subject `s<i>`, `a ex:Widget`, `ex:name "widget-<i>"`,
//! `ex:value <i mod 1000>` and `ex:link s<(7i + 13) mod subjects>`; and a
//! quarter as many quads `s<i> ex:tag <k>` over 8 named graphs. Each line
//! printed is a benchmark, its mean time an operation over the rounds, and
//! the fastest round's.

use std::hash::{Hash, Hasher};
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use beakgraph::bits::{BitPacked, BitPackedWriter, Bitmap};
use beakgraph::container::Store;
use beakgraph::dict::IdSpace;
use beakgraph::io::Data;
use beakgraph::sparql::{QueryOptions, QueryResults};
use beakgraph::term::DEFAULT_GRAPH;
use beakgraph::{BeakGraph, Term};

const NS: &str = "http://bench.beakgraph.org/";

struct Options {
    store: Option<PathBuf>,
    subjects: usize,
    round: Duration,
    only: Vec<String>,
}

fn options() -> Options {
    let mut o = Options { store: None, subjects: 50_000, round: Duration::from_millis(500), only: Vec::new() };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--store" => o.store = args.next().map(PathBuf::from),
            "--subjects" => o.subjects = args.next().and_then(|v| v.parse().ok()).expect("--subjects <n>"),
            "--time" => o.round = Duration::from_millis(args.next().and_then(|v| v.parse().ok()).expect("--time <ms>")),
            "--help" | "-h" => {
                println!(
                    "{}",
                    include_str!("bench.rs")
                        .lines()
                        .take_while(|l| l.starts_with("//!"))
                        .map(|l| l.trim_start_matches("//!").trim_start_matches(' '))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
                std::process::exit(0);
            }
            other => o.only.push(other.to_owned()),
        }
    }
    o
}

/// A small, fixed pseudo-random sequence (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self, below: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % below.max(1)
    }
}

/// The synthetic store, built once.
fn synthetic(subjects: usize) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/bench-data");
    let h5 = dir.join(format!("store-{subjects}.h5"));
    if h5.exists() {
        return h5;
    }
    std::fs::create_dir_all(&dir).unwrap();
    let trig = dir.join(format!("store-{subjects}.trig"));
    let mut text = format!("@prefix ex: <{NS}> .\n@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\n");
    for i in 0..subjects {
        let link = (7 * i as u64 + 13) % subjects as u64;
        text.push_str(&format!("ex:s{i} a ex:Widget ; ex:name \"widget-{i}\" ; ex:value {} ; ex:link ex:s{link} .\n", i % 1000));
    }
    let tagged = subjects / 4;
    for k in 0..8 {
        text.push_str(&format!("\nex:g{k} {{\n"));
        for i in (k..tagged).step_by(8) {
            text.push_str(&format!("  ex:s{i} ex:tag {k} .\n"));
        }
        text.push_str("}\n");
    }
    std::fs::write(&trig, text).unwrap();
    eprintln!("bench: building {}", h5.display());
    beakgraph::convert::convert(&[trig.as_path()], None, &h5, None).unwrap();
    h5
}

/// Runs `op` for `round`, five times after two rounds of warming up, and
/// prints the mean and best time an operation; `op` returns a value that is
/// kept, so that the work is not optimized away.
fn time(name: &str, o: &Options, mut op: impl FnMut() -> u64) {
    if !o.only.is_empty() && !o.only.iter().any(|f| name.contains(f.as_str())) {
        return;
    }
    let mut round = |length: Duration| -> f64 {
        let start = Instant::now();
        let mut n = 0u64;
        while start.elapsed() < length {
            for _ in 0..8 {
                black_box(op());
            }
            n += 8;
        }
        start.elapsed().as_secs_f64() * 1e9 / n as f64
    };
    for _ in 0..2 {
        round(o.round);
    }
    let rounds: Vec<f64> = (0..5).map(|_| round(o.round)).collect();
    let mean = rounds.iter().sum::<f64>() / rounds.len() as f64;
    let best = rounds.iter().cloned().fold(f64::INFINITY, f64::min);
    let shown = |ns: f64| {
        if ns >= 1e6 {
            format!("{:>10.3} ms", ns / 1e6)
        } else if ns >= 1e3 {
            format!("{:>10.3} us", ns / 1e3)
        } else {
            format!("{ns:>10.1} ns")
        }
    };
    println!("{name:<36} {} / op  (best {})", shown(mean), shown(best).trim_start());
}

/// FNV-1a: a cheap hash that still reads every byte of a term, as the
/// reference's `hashCode` sums are cheap (Java keeps a string's hash).
struct Fnv(u64);

impl Hasher for Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

fn hash_of(t: &impl Hash) -> u64 {
    let mut h = Fnv(0xcbf2_9ce4_8422_2325);
    t.hash(&mut h);
    h.finish()
}

/// A bit-packed array of `group`'s dataset `name`.
fn packed(group: &beakgraph::container::Group, name: &str) -> BitPacked {
    let a = group.array(name).unwrap_or_else(|| panic!("{name} is in the store"));
    BitPacked::new(a.data().unwrap(), a.int_attr("width").unwrap() as u64, a.int_attr("numEntries").unwrap() as u64, name).unwrap()
}

fn primitives(o: &Options) {
    const ENTRIES: u64 = 1 << 20;
    for width in [7u32, 13, 29, 41] {
        let mut rng = Rng(42);
        let max = (1u64 << width) - 1;
        let values: Vec<u64> = (0..ENTRIES).map(|_| rng.next(max + 1)).collect();
        let bits = BitPacked::new(Data::from_vec(BitPackedWriter::pack(&values, width)), width as u64, ENTRIES, "bench").unwrap();
        let probes: Vec<u64> = (0..1 << 16).map(|_| rng.next(ENTRIES)).collect();
        let mut cursor = 0usize;
        time(&format!("bitpacked.randomGet width={width}"), o, || {
            cursor = (cursor + 1) & 0xffff;
            bits.get(probes[cursor])
        });
        let mut at = 0u64;
        time(&format!("bitpacked.sequentialGet width={width}"), o, || {
            at = (at + 1) % ENTRIES;
            bits.get(at)
        });
    }
}

fn select(o: &Options, store: &Path) {
    let opened = Store::open(store).unwrap();
    let gspo = opened.store_group().unwrap().group("GSPO").expect("GSPO");
    let bits = packed(gspo, "Bo");
    let ones: u64 = bits.iter().sum();
    let with = Bitmap::new(bits.clone(), Some((packed(gspo, "SBo"), packed(gspo, "BBo"))), "Bo").unwrap();
    let without = Bitmap::new(bits, None, "Bo").unwrap();
    let mut rng = Rng(42);
    let ranks: Vec<u64> = (0..1 << 16).map(|_| 1 + rng.next(ones.saturating_sub(1).max(1))).collect();
    let mut c = 0usize;
    let mut next = || {
        c = (c + 1) & 0xffff;
        ranks[c]
    };
    time("select.directorySelect1", o, || with.select1(next()).unwrap_or(0));
    time("select.linearSelect1", o, || without.select1(next()).unwrap_or(0));
    time("select.adjacentPair", o, || {
        let r = next();
        with.select1(r).unwrap_or(0) + with.select1(r + 1).unwrap_or(0)
    });
}

fn dictionary(o: &Options, bg: &BeakGraph) {
    let d = bg.dictionary();
    let mut rng = Rng(42);
    let (ne, no, np) = (d.num_entities(), d.num_objects(), d.num_predicates());
    let entity_ids: Vec<u64> = (0..1 << 12).map(|_| 1 + rng.next(ne)).collect();
    let object_ids: Vec<u64> = (0..1 << 12).map(|_| 1 + rng.next(no)).collect();
    let entities: Vec<Term> = entity_ids.iter().map(|&i| d.entity(i).unwrap()).collect();
    let objects: Vec<Term> = object_ids.iter().map(|&i| d.object(i).unwrap()).collect();
    let predicates: Vec<Term> = (1..=np).map(|i| d.predicate(i).unwrap()).collect();
    let misses: Vec<Term> = (0..1 << 12).map(|i| Term::iri(format!("{NS}missing/{i}"))).collect();
    let mut c = 0usize;
    let mut next = || {
        c = (c + 1) & 0xfff;
        c
    };
    time("dictionary.entityLocateHit", o, || d.locate(IdSpace::Entity, &entities[next()]).unwrap().unwrap_or(0));
    time("dictionary.objectLocateHit", o, || d.locate(IdSpace::Object, &objects[next()]).unwrap().unwrap_or(0));
    time("dictionary.predicateLocateHit", o, || d.locate(IdSpace::Predicate, &predicates[next() % predicates.len()]).unwrap().unwrap_or(0));
    time("dictionary.locateMiss", o, || d.locate(IdSpace::Entity, &misses[next()]).unwrap().unwrap_or(0));
    time("dictionary.extractEntity", o, || hash_of(&d.entity(entity_ids[next()]).unwrap()));
    time("dictionary.extractObject", o, || hash_of(&d.object(object_ids[next()]).unwrap()));
}

fn queries(o: &Options, bg: &BeakGraph, subjects: usize) {
    let mid = subjects / 2;
    let prefix = format!("PREFIX ex: <{NS}>\n");
    let shapes = [
        ("query.pointLookup", format!("SELECT ?o WHERE {{ ex:s{mid} ex:link ?o }}")),
        ("query.starJoin", format!("SELECT ?v ?n ?t WHERE {{ ex:s{mid} ex:value ?v ; ex:name ?n ; ex:link ?t }}")),
        ("query.predicateScan", "SELECT ?s ?v WHERE { ?s ex:value ?v }".to_owned()),
        ("query.rangeFilter", "SELECT ?s ?v WHERE { ?s ex:value ?v FILTER(?v >= 995) }".to_owned()),
        ("query.chainJoin", "SELECT ?a ?c WHERE { ?a ex:value 7 . ?a ex:link ?b . ?b ex:link ?c }".to_owned()),
        ("query.graphVarScan", "SELECT ?g ?s WHERE { GRAPH ?g { ?s ex:tag ?t } }".to_owned()),
        ("query.distinctSubjects", "SELECT DISTINCT ?s WHERE { ?s ?p ?o }".to_owned()),
        ("query.distinctObjects", "SELECT DISTINCT ?o WHERE { ?s ?p ?o }".to_owned()),
        ("query.fullScanSparql", "SELECT ?s ?p ?o WHERE { ?s ?p ?o }".to_owned()),
    ];
    let options = QueryOptions::default();
    for (name, q) in shapes {
        // Parsed once, as the reference's `QueryFactory.create` in its setup.
        let q = bg.parse_query(&format!("{prefix}{q}")).unwrap();
        // Every projected term of every row, materialized and hashed, as the reference's `run`.
        time(name, o, || {
            let mut h = 0u64;
            if let QueryResults::Solutions(rows) = bg.evaluate(&q, &options).unwrap() {
                for row in rows {
                    for (_, term) in row.unwrap().iter() {
                        h = h.wrapping_add(hash_of(term));
                    }
                }
            }
            h
        });
    }
    let default = Term::iri(DEFAULT_GRAPH);
    let gid = bg.dictionary().locate(IdSpace::Entity, &default).unwrap().unwrap();
    time("scan.ids", o, || bg.quad_ids(gid, None, None, None).map(|q| q.unwrap().object).sum());
    time("scan.terms", o, || bg.quads_matching(Some(&default), None, None, None).unwrap().count() as u64);
    time("scan.objects", o, || {
        let d = bg.dictionary();
        bg.quad_ids(gid, None, None, None).map(|q| d.object(q.unwrap().object).map(|_| 1).unwrap()).sum()
    });
    time("query.fullScanFind", o, || {
        let mut h = 0u64;
        for quad in bg.quads_matching(Some(&default), None, None, None).unwrap() {
            h = h.wrapping_add(hash_of(&quad.unwrap()));
        }
        h
    });
}

fn main() {
    let o = options();
    let store = o.store.clone().unwrap_or_else(|| synthetic(o.subjects));
    eprintln!("bench: {}", store.display());
    let bg = BeakGraph::open(&store).unwrap();
    primitives(&o);
    select(&o, &store);
    dictionary(&o, &bg);
    queries(&o, &bg, o.subjects);
}
