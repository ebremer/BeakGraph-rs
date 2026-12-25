//! Dates and times of several timezones (SPEC §6.2, rule 3). The order of the
//! format versions up to 8 goes round in a circle on some of them, and a store
//! that held such ones could not be built, or did not find some of its own
//! terms. Such a store is format v9, in an order that has no circle; every
//! other is what it was.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use beakgraph::arrays::ArrayOptions;
use beakgraph::container::Container;
use beakgraph::convert::{BuildOptions, convert_with};
use beakgraph::dict::IdSpace;
use beakgraph::export::write_lines;
use beakgraph::order::TermOrder;
use beakgraph::sparql::{QueryOptions, QueryResults};
use beakgraph::verify::verify;
use beakgraph::writer::DiskOptions;
use beakgraph::{BeakGraph, Literal, TIMELINE_FORMAT_VERSION, Term};
use beakgraph_tests::with_sequences;

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("timezones-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn literal(lexical: &str, datatype: &str) -> Term {
    Term::Literal(Literal::typed(lexical, format!("{XSD}{datatype}")))
}

/// The options of each engine: in memory, and on disk with room for so few
/// records of a source of `quads` that they are spilled in some tens of runs
/// and merged two at a time, in passes.
fn engines(options: &BuildOptions, work: &Path, quads: usize) -> [BuildOptions; 2] {
    let mut disk = DiskOptions::default();
    disk.workdir = Some(work.to_owned());
    disk.term_batch = (quads / 10).max(6);
    disk.id_batch = (quads / 10).max(6);
    disk.fan_in = 2;
    let mut on_disk = options.clone();
    on_disk.disk = Some(disk);
    [options.clone(), on_disk]
}

/// A store of `source`, built by both engines, which must write the same.
fn build(name: &str, source: &str, suffix: &str, options: &BuildOptions) -> PathBuf {
    let dir = scratch(name);
    let (src, work) = (dir.join(format!("source.{suffix}")), dir.join("work"));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(&src, source).unwrap();
    let stores = engines(options, &work, source.lines().count()).map(|o| {
        let store = dir.join(if o.disk.is_some() { "disk.h5" } else { "memory.h5" });
        convert_with(&[&src], None, &store, Some(Container::Hdf5), &o).unwrap_or_else(|e| panic!("{name}: {e}"));
        store
    });
    assert!(std::fs::read(&stores[0]).unwrap() == std::fs::read(&stores[1]).unwrap(), "{name}: the two engines' stores differ");
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0, "{name}: the workspace is removed");
    stores[0].clone()
}

/// Every term of the store is found at its own id, and each is before the next.
fn every_term_is_found(store: &Path) {
    let bg = BeakGraph::open(store).unwrap();
    let d = bg.dictionary();
    assert_eq!(d.order(), TermOrder::of_version(bg.format_version()));
    let mut last: Option<Term> = None;
    for id in 1..=d.num_objects() {
        let term = d.object(id).unwrap();
        assert_eq!(d.locate(IdSpace::Object, &term).unwrap(), Some(id), "{term}");
        if let Some(last) = last.filter(|_| id != d.num_entities() + 1) {
            assert_eq!(d.order().compare(&last, &term), Ordering::Less, "{last} is before {term}");
        }
        last = Some(term);
    }
    let verdict = verify(store, true);
    assert!(verdict.ok(), "{:?}", verdict.problems);
}

fn nquads(store: &Path) -> BTreeSet<String> {
    let mut out = Vec::new();
    write_lines(&BeakGraph::open(store).unwrap(), &mut out, true, None).unwrap();
    String::from_utf8(out).unwrap().lines().map(str::to_owned).collect()
}

fn triples(of: &[(&str, &str)]) -> String {
    of.iter().enumerate().map(|(i, (t, d))| format!("<http://ex/s{i}> <http://ex/p> \"{t}\"^^<{XSD}{d}> .\n")).collect()
}

#[test]
fn only_a_store_with_a_circle_is_of_the_new_version() {
    let time = |all: &[&'static str]| all.iter().map(|t| (*t, "time")).collect::<Vec<_>>();
    for (what, literals, version) in [
        ("a circle", time(&["01:00:00+02:00", "23:00:00+02:00", "22:00:00Z"]), 9),
        ("two of the three", time(&["01:00:00+02:00", "23:00:00+02:00"]), 6),
        ("timezones that go round no midnight", time(&["08:00:00Z", "10:00:00+01:00", "17:30:00+02:00", "17:30:00-05:00", "12:00:00"]), 6),
        ("nothing between the two", time(&["01:00:00+02:00", "23:00:00+02:00", "20:00:00Z"]), 6),
        ("one timezone, named and not", time(&["00:00:00", "24:00:00Z", "23:59:59+00:00", "12:00:00-00:00"]), 6),
        ("gDay", vec![("---02", "gDay"), ("---01+02:00", "gDay"), ("---02+02:00", "gDay")], 9),
        ("gMonth", vec![("--02", "gMonth"), ("--01+02:00", "gMonth"), ("--02+02:00", "gMonth")], 9),
        ("gMonthDay", vec![("--02-01", "gMonthDay"), ("--01-01+02:00", "gMonthDay"), ("--02-01+02:00", "gMonthDay")], 9),
        ("three kinds, one of each", vec![("01:00:00+02:00", "time"), ("---02", "gDay"), ("--01+02:00", "gMonth")], 6),
        (
            "hour 24 before the year 10000",
            vec![("9999-12-31T24:00:00Z", "dateTime"), ("10000-01-01T00:00:00Z", "dateTime"), ("10000-01-01T01:00:00+01:00", "dateTime")],
            9,
        ),
        (
            "ordinary date-times",
            vec![
                ("2020-01-01T24:00:00Z", "dateTime"),
                ("2020-01-02T00:00:00Z", "dateTime"),
                ("2020-01-02T01:00:00+01:00", "dateTime"),
                ("2020-07-01T00:30:00+02:00", "dateTimeStamp"),
                ("2020-07-01T00:30:00", "dateTime"),
            ],
            6,
        ),
        (
            "dates and years",
            vec![("2020-01-02+14:00", "date"), ("2020-01-01-14:00", "date"), ("2020+05:00", "gYear"), ("2019Z", "gYear")],
            6,
        ),
    ] {
        for rdf_array in [false, true] {
            let mut options = BuildOptions::default();
            options.rdf_array = rdf_array;
            let store = build(&format!("{}-{rdf_array}", what.replace(' ', "-")), &triples(&literals), "nt", &options);
            let expected = if version == 6 && rdf_array { 7 } else { version };
            assert_eq!(BeakGraph::open(&store).unwrap().format_version(), expected, "{what}, rdf-array {rdf_array}");
            every_term_is_found(&store);
            std::fs::remove_dir_all(store.parent().unwrap()).unwrap();
        }
    }
}

/// Times, days, months and date-times of many timezones, as objects.
fn many() -> Vec<(String, &'static str)> {
    let zones = ["", "Z", "+02:00", "-02:00", "+14:00", "-11:00", "+05:30"];
    let mut all = Vec::new();
    for (i, zone) in zones.iter().cycle().take(280).enumerate() {
        all.push((format!("{:02}:{:02}:00{zone}", (i * 7) % 24, (i * 13) % 60), "time"));
        all.push((format!("---{:02}{zone}", 1 + i % 31), "gDay"));
        all.push((format!("--{:02}{zone}", 1 + i % 12), "gMonth"));
        all.push((format!("--{:02}-{:02}{zone}", 1 + i % 12, 1 + i % 28), "gMonthDay"));
        all.push((format!("2024-12-{:02}T{:02}:{:02}:00{zone}", 1 + i % 31, (i * 5) % 24, (i * 13) % 60), "dateTime"));
    }
    all.extend(zones.iter().map(|z| (format!("24:00:00{z}"), "time")));
    all
}

#[test]
fn a_store_of_many_timezones_finds_every_term() {
    let source: String =
        many().iter().enumerate().map(|(i, (t, d))| format!("<http://ex/s{i}> <http://ex/p> \"{t}\"^^<{XSD}{d}> .\n")).collect();
    let store = build("many", &source, "nt", &BuildOptions::default());
    let bg = BeakGraph::open(&store).unwrap();
    assert_eq!(bg.format_version(), TIMELINE_FORMAT_VERSION);
    every_term_is_found(&store);
    let stated: BTreeSet<String> = source.lines().map(str::to_owned).collect();
    assert_eq!(nquads(&store), stated);
    // The subjects of each are found by it.
    for (i, (t, d)) in many().iter().enumerate() {
        let quads: Vec<_> = bg.quads_matching(None, None, None, Some(&literal(t, d))).unwrap().map(Result::unwrap).collect();
        assert!(quads.iter().any(|q| q.subject == Term::iri(format!("http://ex/s{i}"))), "{t}");
    }
    // The same store in each container.
    for container in [Container::Zarr, Container::ZarrZip] {
        let other = store.with_file_name(format!("other{}", container.suffix()));
        convert_with(&[&store.with_file_name("source.nt")], None, &other, Some(container), &BuildOptions::default()).unwrap();
        every_term_is_found(&other);
        assert_eq!(nquads(&other), stated);
    }
    std::fs::remove_dir_all(store.parent().unwrap()).unwrap();
}

/// How many sequences `?s :list ?l` gives sorted: the sort takes no comparison that goes round in a circle.
fn sorted_lists(mut bg: BeakGraph) -> usize {
    bg.set_rdf_array(true);
    let query = bg.parse_query("SELECT ?l { ?s <http://ex/list> ?l } ORDER BY ?l").unwrap();
    let QueryResults::Solutions(rows) = bg.evaluate(&query, &QueryOptions::default()).unwrap() else { panic!("rows") };
    rows.collect::<Result<Vec<_>, _>>().unwrap().len()
}

#[test]
fn times_inside_triple_terms_and_sequences_count_and_are_found() {
    let mut source = String::from("@prefix : <http://ex/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n");
    for (i, (t, d)) in many().iter().enumerate() {
        source.push_str(&match i % 3 {
            0 => format!(":a{i} :said <<( :x :at \"{t}\"^^xsd:{d} )>> .\n"),
            1 => format!(":a{i} :list ( \"{t}\"^^xsd:{d} undef {i} ) .\n"),
            _ => format!(":a{i} :nested ( ( \"{t}\"^^xsd:{d} ) <<( :x :at \"{t}\"^^xsd:{d} )>> ) .\n"),
        });
        source.push_str(&format!(":n{} :row ( {} {} {} ) .\n", i % 40, i % 40, i % 7, i % 5));
    }
    let mut indexed = with_sequences();
    indexed.sequence_index = true;
    // `-arrays-only`: a store that would be v8, whose sequences of numbers are found by comparing terms.
    let mut only = with_sequences();
    only.arrays = Some({
        let mut a = ArrayOptions::default();
        a.only = true;
        a
    });
    let mut exports = Vec::new();
    for (name, options) in [("inside", indexed), ("inside-only", only)] {
        let store = build(name, &source, "ttl", &options);
        let bg = BeakGraph::open(&store).unwrap();
        assert_eq!(bg.format_version(), TIMELINE_FORMAT_VERSION, "{name}");
        assert_eq!(bg.dictionary().arrays_only(), name == "inside-only");
        every_term_is_found(&store);
        assert_eq!(sorted_lists(bg), 280 * 5 / 3 + 3, "{name}");
        exports.push(nquads(&store));
        std::fs::remove_dir_all(store.parent().unwrap()).unwrap();
    }
    assert_eq!(exports[0], exports[1]);
}

#[test]
fn a_store_of_before_is_read_as_it_was_and_said_to_be_wrong() {
    // `testdata/timezones`: written before format v9, without an error, of eight times in a circle.
    let old = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/timezones/circle-v6.h5");
    let bg = BeakGraph::open(&old).unwrap();
    assert_eq!((bg.format_version(), bg.dictionary().order()), (6, TermOrder::Fields));
    let source = std::fs::read_to_string(old.with_extension("nt")).unwrap();
    let stated: BTreeSet<String> = source.lines().map(str::to_owned).collect();
    assert_eq!(nquads(&old), stated, "nothing is lost");
    let noon = literal("12:00:00", "time");
    assert_eq!(bg.dictionary().locate(IdSpace::Object, &noon).unwrap(), None, "but this one is not found");
    let verdict = verify(&old, true);
    assert!(
        matches!(&verdict.problems[..], [p] if p.contains("12:00:00") && p.contains("build the store again")),
        "{:?}",
        verdict.problems
    );
    // Built again it is.
    let store = build("again", &source, "nt", &BuildOptions::default());
    let bg = BeakGraph::open(&store).unwrap();
    assert_eq!(bg.format_version(), TIMELINE_FORMAT_VERSION);
    assert!(bg.dictionary().locate(IdSpace::Object, &noon).unwrap().is_some());
    every_term_is_found(&store);
    std::fs::remove_dir_all(store.parent().unwrap()).unwrap();
}

/// What the draft of the specification says of its examples (`docs/reference-patches/spec-order-timeline.md`).
#[test]
fn the_two_orders_are_the_specifications() {
    let compare = |order: TermOrder, d: &str, a: &str, b: &str| order.compare(&literal(a, d), &literal(b, d));
    // Each three a circle up to v8, and in the order given in v9.
    for (d, up_to_v8, v9) in [
        ("time", ["01:00:00+02:00", "23:00:00+02:00", "22:00:00Z"], ["01:00:00+02:00", "23:00:00+02:00", "22:00:00Z"]),
        ("time", ["12:00:00", "24:00:00", "12:00:00+02:00"], ["12:00:00+02:00", "12:00:00", "24:00:00"]),
        ("gDay", ["---02", "---01+02:00", "---02+02:00"], ["---01+02:00", "---02+02:00", "---02"]),
        ("gMonth", ["--02", "--01+02:00", "--02+02:00"], ["--01+02:00", "--02+02:00", "--02"]),
        ("gMonthDay", ["--02-01", "--01-01+02:00", "--02-01+02:00"], ["--01-01+02:00", "--02-01+02:00", "--02-01"]),
    ] {
        for i in 0..3 {
            assert_eq!(compare(TermOrder::Fields, d, up_to_v8[i], up_to_v8[(i + 1) % 3]), Ordering::Less, "{up_to_v8:?}");
            for j in 0..3 {
                assert_eq!(compare(TermOrder::Timeline, d, v9[i], v9[j]), i.cmp(&j), "{v9:?}");
            }
        }
    }
    // Pairs that are the same in both.
    for (d, first, second) in [
        ("time", "00:00:00Z", "01:00:00+01:00"),
        ("time", "01:00:00+02:00", "23:00:00"),
        ("time", "23:59:59+02:00", "24:00:00+02:00"),
        ("time", "00:00:00+14:00", "23:59:59-14:00"),
        ("gDay", "---10+02:00", "---15"),
        ("gDay", "---01-12:00", "---02+12:00"),
        ("dateTime", "2020-01-01T12:00:00+02:00", "2020-01-01T11:00:00Z"),
        // A date is not on the timeline in either: these two begin at 10:00 and at 14:00 UTC of one day.
        ("date", "2020-01-01-14:00", "2020-01-02+14:00"),
    ] {
        for order in [TermOrder::Fields, TermOrder::Timeline] {
            assert_eq!(compare(order, d, first, second), Ordering::Less, "{first} is before {second}, {order:?}");
            assert_eq!(compare(order, d, second, first), Ordering::Greater);
        }
    }
}
