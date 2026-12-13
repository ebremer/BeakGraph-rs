//! Checking a store before it is published: what `beakgraph -verify` does.
//!
//! A truncated or half-copied store otherwise opens and fails later, when a
//! query first touches the damaged part. The structural pass opens the store
//! with the reader, loads both indexes, and checks a sample of each
//! dictionary section: in the term order, and found again by the reader's
//! search - a store sorted under a drifted order extracts fine and answers
//! every lookup with nothing. The deep pass checks the whole dictionary,
//! reads every quad of every graph through `GSPO`, and the same rows through
//! `GPOS`.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::dict::IdSpace;
use crate::export::is_metadata_graph;
use crate::order;
use crate::store::BeakGraph;
use crate::term::Term;
use crate::{Error, Result};

/// Ids of a section the structural pass checks.
pub const ORDER_SAMPLE: u64 = 128;
/// Quads of a graph the deep pass looks up again through `GPOS`.
pub const PROBE_SAMPLE: usize = 64;

/// What a verification found.
#[derive(Clone, Debug, Default)]
pub struct Verdict {
    /// What is wrong with the store; empty when nothing is.
    pub problems: Vec<String>,
    /// The store's format version, when it could be read.
    pub format_version: Option<u32>,
}

impl Verdict {
    /// Whether the store passed.
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Verifies the store at `path`; `deep` adds the pass that reads all of it.
/// A remote store that stops answering is one problem, that read's.
pub fn verify(path: &Path, deep: bool) -> Verdict {
    crate::remote::caught(|| Ok(verified(path, deep)))
        .unwrap_or_else(|e| Verdict { problems: vec![format!("reading the store: {e}")], ..Verdict::default() })
}

fn verified(path: &Path, deep: bool) -> Verdict {
    let mut verdict = Verdict::default();
    if path.is_file() {
        match std::fs::metadata(path) {
            Ok(m) if m.len() == 0 => {
                verdict.problems.push("empty file".into());
                return verdict;
            }
            Err(e) => {
                verdict.problems.push(format!("unreadable: {e}"));
                return verdict;
            }
            Ok(_) => {}
        }
    }
    let bg = match BeakGraph::open(path) {
        Ok(bg) => bg,
        Err(e) => {
            verdict.problems.push(format!("cannot open: {e}"));
            return verdict;
        }
    };
    verdict.format_version = Some(bg.format_version());
    let problems = &mut verdict.problems;
    if let Err(e) = bg.graphs().collect::<Result<Vec<Term>>>() {
        problems.push(format!("graph enumeration: {e}"));
    }
    let d = bg.dictionary();
    for (name, space, first, count) in [
        ("entities", IdSpace::Entity, 1, d.num_entities()),
        ("predicates", IdSpace::Predicate, 1, d.num_predicates()),
        // The literals are checked in the object space, where their ids continue the entities'.
        ("literals", IdSpace::Object, d.num_entities() + 1, d.num_literals()),
    ] {
        if let Err(e) = dictionary_order(&bg, name, space, first, count, deep, problems) {
            problems.push(format!("dictionary {name}: {e}"));
        }
    }
    if deep && problems.is_empty() {
        if let Err(e) = deep_scan(&bg, problems) {
            problems.push(format!("scan: {e}"));
        }
        if let Err(e) = sequences(&bg, problems) {
            problems.push(format!("sequences: {e}"));
        }
    }
    verdict
}

/// Checks the sequences on their ids (SPEC §7.6b): every element a slot or an
/// object id, none the sequence itself, the suffix strictly ascending as id
/// arrays; and the element index, when the store has one, the transpose of
/// the sequences it is a function of (SPEC §7.6d).
fn sequences(bg: &BeakGraph, problems: &mut Vec<String>) -> Result<()> {
    let d = bg.dictionary();
    let (first, n) = (d.first_sequence_id(), d.num_sequences());
    let (mut starts, mut elements) = (vec![0u64], Vec::new());
    let mut previous: Option<Vec<u64>> = None;
    for id in first..first + n {
        let ids = d.sequence_ids(id)?.unwrap_or_default();
        if let Some(bad) = ids.iter().find(|&&e| e > d.num_objects() || e == id) {
            problems.push(format!("sequence {id} holds {bad}, which is no element it may hold"));
        }
        if previous.as_ref().is_some_and(|p| p >= &ids) {
            problems.push(format!("sequence {id} is not after the sequence before it, as id arrays"));
        }
        elements.extend_from_slice(&ids);
        starts.push(elements.len() as u64);
        previous = Some(ids);
    }
    if let Some(stored) = d.sequence_index_columns() {
        if stored != crate::writer::sequence_index(&starts, &elements) {
            problems.push("the element index is not the transpose of the sequences (SPECIFICATIONS.md §7.6d)".into());
        }
    }
    Ok(())
}

/// Checks that the terms of a section are in the term order - every pair of
/// neighbours when `all`, else those of a sample spread over the section -
/// and that the sample's terms are found again at their own ids.
fn dictionary_order(
    bg: &BeakGraph,
    name: &str,
    space: IdSpace,
    first: u64,
    count: u64,
    all: bool,
    problems: &mut Vec<String>,
) -> Result<()> {
    if count == 0 {
        return Ok(());
    }
    let d = bg.dictionary();
    let sample_stride = (count / ORDER_SAMPLE).max(1);
    let check_pair = |id: u64, term: &Term, next: &Term, problems: &mut Vec<String>| match order::compare(term, next) {
        Ordering::Less => {}
        Ordering::Equal => problems.push(format!("dictionary {name}: ids {id},{} hold one term twice: {term}", id + 1)),
        Ordering::Greater => problems.push(format!("dictionary {name}: ids {id},{} are not in the term order: {term} > {next}", id + 1)),
    };
    let mut previous: Option<Term> = None;
    let mut k = 0;
    while k < count {
        let id = first + k;
        let term = d.term(space, id)?;
        if let Some(p) = &previous {
            check_pair(id - 1, p, &term, problems);
        }
        if k % sample_stride == 0 {
            if !all && k + 1 < count {
                check_pair(id, &term, &d.term(space, id + 1)?, problems);
            }
            match d.locate(space, &term)? {
                Some(found) if found == id => {}
                Some(found) => problems.push(format!("dictionary {name}: id {id} ({term}) is found at id {found}")),
                None => problems.push(format!(
                    "dictionary {name}: id {id} ({term}) is not found by the reader's search: the section is not in the term order"
                )),
            }
        }
        if problems.len() > 20 {
            return Err(Error::format("too many problems; stopping"));
        }
        previous = all.then_some(term);
        k += if all { 1 } else { sample_stride };
    }
    Ok(())
}

/// Reads every quad of every graph through `GSPO`, and the same rows through `GPOS`.
fn deep_scan(bg: &BeakGraph, problems: &mut Vec<String>) -> Result<()> {
    let d = bg.dictionary();
    let mut data_rows = 0u64;
    for g in bg.graph_ids_raw() {
        let graph = d.entity(g)?;
        let mut rows = 0u64;
        let mut by_predicate: HashMap<u64, u64> = HashMap::new();
        let mut sample = Vec::new();
        for ids in bg.quad_ids_raw(g, None, None, None) {
            // Every term must come out of the dictionary.
            bg.quad(ids).map_err(|e| Error::format(format!("graph {graph}: {e}")))?;
            *by_predicate.entry(ids.predicate).or_default() += 1;
            if sample.len() < PROBE_SAMPLE && rows.is_multiple_of(97) {
                sample.push(ids);
            }
            rows += 1;
        }
        if !is_metadata_graph(&graph) {
            data_rows += rows;
        }
        // GPOS holds the same rows: as many in all, and as many for each predicate.
        let via_gpos = bg.gpos().scan(g, [None, None, None]).count() as u64;
        if via_gpos != rows {
            problems.push(format!("graph {graph}: GPOS holds {via_gpos} rows, GSPO holds {rows}"));
        }
        for (&p, &expected) in &by_predicate {
            let found = bg.quad_ids_raw(g, None, Some(p), None).count() as u64;
            if found != expected {
                problems.push(format!(
                    "graph {graph}: predicate {} answers {found} rows through GPOS, {expected} through GSPO",
                    d.predicate(p)?
                ));
            }
        }
        for q in sample {
            if !bg.quad_ids_raw(g, None, Some(q.predicate), Some(q.object)).any(|r| r.subject == q.subject) {
                problems.push(format!("graph {graph}: a quad of GSPO is not found through GPOS (?s p o): {:?}", bg.quad(q)?));
            }
            if !bg.quad_ids_raw(g, Some(q.subject), Some(q.predicate), Some(q.object)).any(|r| r == q) {
                problems.push(format!("graph {graph}: a quad of GSPO is not found again by its ids: {:?}", bg.quad(q)?));
            }
        }
    }
    // numQuads counts source quads before deduplication, so the data graphs cannot hold more.
    if bg.num_quads() >= 0 && data_rows > bg.num_quads() as u64 {
        problems.push(format!("the data graphs hold {data_rows} quads but numQuads records only {}", bg.num_quads()));
    }
    Ok(())
}

/// Whether `path` is a Zarr directory store: a directory that holds a `zarr.json`.
pub fn is_zarr_store(path: &Path) -> bool {
    path.is_dir() && path.join("zarr.json").is_file()
}

/// The stores under `root`, in path order: `.h5` and `.hdf5` files,
/// `*.zarr.zip` archives, and `*.zarr` directories that hold a `zarr.json`
/// (which are not walked into). `root` itself when it is a file or a Zarr store.
pub fn find_stores(root: &Path) -> Result<Vec<PathBuf>> {
    if root.is_file() || is_zarr_store(root) {
        return Ok(vec![root.to_owned()]);
    }
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for path in entries {
            let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            if path.is_dir() {
                if name.ends_with(".zarr") && is_zarr_store(&path) {
                    out.push(path);
                } else {
                    walk(&path, out)?;
                }
            } else if name.ends_with(".h5") || name.ends_with(".hdf5") || name.ends_with(".zarr.zip") {
                out.push(path);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, &mut out)?;
    Ok(out)
}
