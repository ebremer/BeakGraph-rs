//! Inputs on which the reference's term order is not an order (TODO.md,
//! "Defects found in the reference"). There is no store to agree with; what
//! is asked of a build here is that it ends - in a store, or in an error that
//! says why - and never in a panic.

use std::cmp::Ordering;
use std::path::PathBuf;

use beakgraph::convert::convert;
use beakgraph::order::compare;
use beakgraph::{BeakGraph, Literal, Term};

fn time(lexical: &str) -> Term {
    Term::Literal(Literal::typed(lexical, "http://www.w3.org/2001/XMLSchema#time"))
}

#[test]
fn timezoned_times_form_a_cycle_as_they_do_in_the_reference() {
    // The same zone: field by field. Different zones: at UTC, wrapped around midnight.
    let (a, b, c) = (time("01:00:00+02:00"), time("23:00:00+02:00"), time("22:00:00Z"));
    assert_eq!(compare(&a, &b), Ordering::Less);
    assert_eq!(compare(&b, &c), Ordering::Less);
    assert_eq!(compare(&c, &a), Ordering::Less);
}

#[test]
fn a_build_over_a_cycle_ends_in_a_store_or_in_an_error_never_in_a_panic() {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("defects-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut lines = String::new();
    let zones = ["", "Z", "+02:00", "-02:00", "+14:00", "-11:00", "+05:30"];
    for (i, zone) in zones.iter().cycle().take(210).enumerate() {
        let (h, m) = ((i * 7) % 24, (i * 13) % 60);
        lines.push_str(&format!("<http://ex/s> <http://ex/p> \"{h:02}:{m:02}:00{zone}\"^^<http://www.w3.org/2001/XMLSchema#time> .\n"));
        lines.push_str(&format!("<http://ex/s> <http://ex/p> \"---{:02}{zone}\"^^<http://www.w3.org/2001/XMLSchema#gDay> .\n", 1 + i % 28));
    }
    let src: PathBuf = dir.join("cycle.nt");
    std::fs::write(&src, lines).unwrap();
    let dest = dir.join("cycle.zarr");
    match convert(&[&src], None, &dest, None) {
        Ok(_) => {
            // What was written is at least a store: it opens, and every quad comes out of it.
            let bg = BeakGraph::open(&dest).unwrap();
            for ids in bg.all_quad_ids().map(Result::unwrap) {
                bg.quad(ids).unwrap();
            }
        }
        Err(e) => {
            let message = e.to_string();
            assert!(message.contains("term order is not consistent"), "{message}");
            assert!(!dest.exists(), "a failed build leaves nothing at its destination");
        }
    }
    let left: Vec<_> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).filter(|n| n.to_string_lossy().contains(".tmp")).collect();
    assert!(left.is_empty(), "left behind: {left:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}
