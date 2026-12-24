//! Stores damaged, or made to harm: what they say of themselves is held to
//! what they have, and is an error where it is not, never a panic, nor
//! memory or time without end. A Zarr store is files, so the damage is exact.

use std::path::{Path, PathBuf};

use beakgraph::arrays::ArrayOptions;
use beakgraph::container::{Container, Store, TypedValues};
use beakgraph::convert::convert_with;
use beakgraph::{BeakGraph, Error, verify};
use beakgraph_tests::with_sequences;
use serde_json::{Value, json};

const LITERALS: &str = ".BG/dictionary/literals";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("damaged-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The store of `turtle` with everything a store may have of sequences, their
/// arrays compressed or not.
fn store(dir: &Path, turtle: &str, container: Container, compress: bool) -> PathBuf {
    let source = dir.join("source.ttl");
    std::fs::write(&source, format!("@prefix : <http://e/> .\n{turtle}")).unwrap();
    let mut arrays = ArrayOptions::default();
    arrays.min_rows = 2;
    arrays.compress = compress;
    let mut options = with_sequences();
    options.sequence_index = true;
    options.arrays = Some(arrays);
    let dest = dir.join(format!("store{}", container.suffix()));
    convert_with(&[&source], None, &dest, Some(container), &options).unwrap();
    dest
}

/// Changes what the metadata says of the array `key`: the root's copy of it is what is read.
fn say(store: &Path, key: &str, change: impl Fn(&mut Value)) {
    let file = store.join("zarr.json");
    let mut json: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    change(&mut json["consolidated_metadata"]["metadata"][key]);
    std::fs::write(&file, serde_json::to_vec(&json).unwrap()).unwrap();
}

fn shape(shape: Value) -> impl Fn(&mut Value) {
    move |array| {
        array.as_object_mut().unwrap().remove("dimension_names");
        array["shape"] = shape.clone();
        let chunk = shape.as_array().unwrap().iter().map(|n| json!(n.as_u64().unwrap().max(1)));
        array["chunk_grid"]["configuration"]["chunk_shape"] = chunk.collect();
    }
}

/// Changes the numbers of the sequence of ids `key`, fewer than a block of
/// them, to others its width has room for.
fn change(store: &Path, key: &str, change: impl Fn(&mut Vec<u64>)) {
    let block = std::fs::read(store.join(format!("{key}_blocks/c/0"))).unwrap();
    let (base, width) = (u64::from_be_bytes(block[..8].try_into().unwrap()), usize::from(block[8]));
    let file = store.join(format!("{key}/c/0"));
    let mut bytes = std::fs::read(&file).unwrap();
    let json: Value = serde_json::from_slice(&std::fs::read(store.join(key).join("zarr.json")).unwrap()).unwrap();
    let count = json["attributes"]["numEntries"].as_u64().unwrap() as usize;
    let bit = |i: usize, b: usize| (i * width + b) / 8;
    let mask = |i: usize, b: usize| 0x80u8 >> ((i * width + b) % 8);
    let mut values: Vec<u64> =
        (0..count).map(|i| base + (0..width).fold(0, |v, b| v << 1 | u64::from(bytes[bit(i, b)] & mask(i, b) != 0))).collect();
    change(&mut values);
    for (i, v) in values.iter().enumerate() {
        assert!(v - base < 1 << width);
        for b in 0..width {
            let (at, mask) = (bit(i, b), mask(i, b));
            if (v - base) >> (width - 1 - b) & 1 == 1 { bytes[at] |= mask } else { bytes[at] &= !mask }
        }
    }
    std::fs::write(file, bytes).unwrap();
}

fn message<T>(result: Result<T, Error>) -> String {
    match result {
        Ok(_) => panic!("no error"),
        Err(e) => e.to_string(),
    }
}

/// Of the sequences of a store as many are written out as it has, and some
/// more: of forty, each the one before twice, the last has 2^40 elements.
#[test]
fn a_sequence_is_no_longer_than_its_store_can_have_it() {
    const LEVELS: usize = 40;
    let dir = scratch("doubling");
    let nested = (0..LEVELS).fold(":x".to_owned(), |inner, i| format!("({inner} :y{i})"));
    let store = store(&dir, &format!(":a :v {nested} ; :w ((:a :b) (:a :b) (:a :b)) ."), Container::Zarr, false);
    let first = BeakGraph::open(&store).unwrap().dictionary().first_sequence_id();
    change(&store, &format!("{LITERALS}/sequenceElements"), |elements| {
        for i in 1..elements.len() {
            // `(inner :y)` is made `(inner inner)`.
            if elements[i - 1] >= first && elements[i] < first {
                elements[i] = elements[i - 1];
            }
        }
    });
    let bg = BeakGraph::open(&store).unwrap();
    let d = bg.dictionary();
    let (mut short, mut long) = (0, 0);
    // Some of each: one refused takes as long as the most there may be.
    for id in (first..=d.num_objects()).rev().step_by(9) {
        for term in [d.object(id), d.canonical_sequence(id).map(Option::unwrap)] {
            match term {
                Ok(_) => short += 1,
                Err(e) => {
                    assert!(e.to_string().contains("its sequences written out"), "{e}");
                    long += 1;
                }
            }
        }
    }
    // One of 21 levels has 2^22 elements and those of the levels above.
    assert!(short >= 4 && long >= 4, "{short} read, {long} refused");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_columns_of_the_element_index_agree() {
    let dir = scratch("index");
    let store = store(&dir, ":a :v (:x :y :z), (:x :z), (:y :u :w) .", Container::Zarr, false);
    let key = format!("{LITERALS}/sequenceIndexStarts");
    let x = |bg: &BeakGraph| {
        let x = beakgraph::Term::iri("http://e/x");
        bg.dictionary().locate(beakgraph::dict::IdSpace::Object, &x).unwrap().unwrap()
    };
    let bg = BeakGraph::open(&store).unwrap();
    assert_eq!(bg.dictionary().sequences_holding(x(&bg)).unwrap().unwrap().len(), 2);
    // Windows lets no one write to a file that is mapped.
    drop(bg);
    // A start past the sequences there are, and one before the start before it.
    change(&store, &key, |starts| {
        *starts.last_mut().unwrap() += 1;
        starts[0] = starts[1] + 1;
    });
    let bg = BeakGraph::open(&store).unwrap();
    let d = bg.dictionary();
    let failed = (1..=d.num_objects()).filter(|&e| d.sequences_holding(e).is_err()).count();
    assert_eq!(failed, 2);
    assert!((1..=d.num_objects()).filter_map(|e| d.sequences_holding(e).err()).all(|e| e.to_string().contains("the element index has")));
    drop(bg);
    let entries = std::fs::read(store.join("zarr.json")).unwrap();
    let entries: Value = serde_json::from_slice(&entries).unwrap();
    let entries = entries["consolidated_metadata"]["metadata"][&key]["attributes"]["numEntries"].as_u64().unwrap();
    say(&store, &key, |array| array["attributes"]["numEntries"] = json!(entries - 1));
    assert!(message(BeakGraph::open(&store)).contains("not one more"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What the arrays of a class say of their shapes: a reader has an error for
/// it, `-verify -deep` a problem, and neither panics.
#[test]
fn the_arrays_of_a_class_agree() {
    let dir = scratch("classes");
    // Two rows of three make a tensor; one of two and one of four are ragged; a slot has a mask.
    let turtle = ":a :v (1.5e0 2.5e0 3.5e0), (4e0 [] 6e0) , (1e0 2e0 3e0) ; :r (1 2), (3 4 5 6) ; :m ((1 2) (3 4)), ((5 6)) .";
    let whole = store(&dir, turtle, Container::Zarr, false);
    let kept = std::fs::read(whole.join("zarr.json")).unwrap();
    let json: Value = serde_json::from_slice(&kept).unwrap();
    let said = |key: &str| json["consolidated_metadata"]["metadata"][key]["shape"].clone();
    let classes: Vec<String> =
        Store::open(&whole).unwrap().store_group().unwrap().group("arrays").unwrap().groups().map(|(name, _)| name.to_owned()).collect();
    let tensor = classes.iter().find(|c| said(&format!(".BG/arrays/{c}/starts")).is_null()).expect("a tensor").clone();
    let ragged = classes.iter().find(|c| !said(&format!(".BG/arrays/{c}/starts")).is_null()).expect("a ragged class").clone();
    let rows = said(&format!(".BG/arrays/{tensor}/seq"))[0].as_u64().unwrap();
    let huge = 1u64 << 40;
    let cases = [
        (format!("{tensor}/values"), json!([rows]), "too few dimensions"),
        (format!("{tensor}/values"), json!([rows, 0]), "which is not read"),
        (format!("{tensor}/values"), json!([rows - 1, 3]), "rows of values"),
        (format!("{tensor}/values"), json!([rows, huge]), "of the largest chunk"),
        (format!("{tensor}/seq"), json!([rows - 1]), "rows of values"),
        (format!("{ragged}/starts"), json!([1]), "rows + 1 long"),
        (format!("{ragged}/values"), json!([huge]), "of the largest chunk"),
    ];
    for (key, to, why) in &cases {
        std::fs::write(whole.join("zarr.json"), &kept).unwrap();
        say(&whole, &format!(".BG/arrays/{key}"), shape(to.clone()));
        let read = || -> Result<(), Error> {
            let bg = BeakGraph::open(&whole)?;
            let d = bg.dictionary();
            (d.first_sequence_id()..=d.num_objects()).try_for_each(|id| d.object(id).map(drop))
        };
        let e = message(read());
        assert!(e.contains(why), "{key} {to}: {e}");
        assert!(!verify::verify(&whole, true).problems.is_empty(), "{key} {to}: -verify finds nothing");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The bytes of `from` in `file`, each time they are there, made `to`.
fn replace(file: &Path, from: &[u8], to: &[u8]) -> usize {
    let mut bytes = std::fs::read(file).unwrap();
    let at: Vec<usize> = (0..=bytes.len() - from.len()).filter(|&i| bytes[i..].starts_with(from)).collect();
    for &i in &at {
        bytes[i..i + to.len()].copy_from_slice(to);
    }
    // The headers of its objects have sums, of which the last ones are made anew.
    for i in 0..bytes.len().saturating_sub(16) {
        if bytes[i..].starts_with(b"OHDR\x02") {
            let flags = bytes[i + 5];
            let size = 1usize << (flags & 3);
            let start = i + 6 + if flags & 0x20 != 0 { 16 } else { 0 } + if flags & 0x10 != 0 { 4 } else { 0 };
            let len = bytes[start..start + size].iter().rev().fold(0usize, |n, &b| n << 8 | usize::from(b));
            let end = start + size + len;
            let sum = lookup3(&bytes[i..end]);
            bytes[end..end + 4].copy_from_slice(&sum.to_le_bytes());
        }
    }
    std::fs::write(file, bytes).unwrap();
    at.len()
}

/// Jenkins's hash, the sum of HDF5's metadata.
fn lookup3(bytes: &[u8]) -> u32 {
    let start = 0xdead_beefu32.wrapping_add(bytes.len() as u32);
    let (mut a, mut b, mut c) = (start, start, start);
    let word = |chunk: &[u8], i: usize| (0..4).fold(0u32, |w, k| w | u32::from(chunk.get(4 * i + k).copied().unwrap_or(0)) << (8 * k));
    let chunks = bytes.len().div_ceil(12);
    for (i, chunk) in bytes.chunks(12).enumerate() {
        a = a.wrapping_add(word(chunk, 0));
        b = b.wrapping_add(word(chunk, 1));
        c = c.wrapping_add(word(chunk, 2));
        if i + 1 < chunks {
            for (x, y, z, r) in [(0, 2, 1, 4), (1, 0, 2, 6), (2, 1, 0, 8), (0, 2, 1, 16), (1, 0, 2, 19), (2, 1, 0, 4)] {
                let mut v = [a, b, c];
                v[x] = v[x].wrapping_sub(v[y]) ^ v[y].rotate_left(r);
                v[y] = v[y].wrapping_add(v[z]);
                [a, b, c] = v;
            }
        } else {
            for (x, y, r) in [(2, 1, 14), (0, 2, 11), (1, 0, 25), (2, 1, 16), (0, 2, 4), (1, 0, 14), (2, 1, 24)] {
                let mut v = [a, b, c];
                v[x] = (v[x] ^ v[y]).wrapping_sub(v[y].rotate_left(r));
                [a, b, c] = v;
            }
        }
    }
    c
}

/// The chunks of a typed array that an HDF5 file does not have are zeros, as
/// many as the array has room for and the file could have had.
#[test]
fn an_hdf5_chunk_never_written_is_no_longer_than_its_file_can_have_it() {
    const VALUES: u64 = 1237;
    let dir = scratch("chunks");
    let numbers: Vec<String> = (0..VALUES).map(|i| (i * i).to_string()).collect();
    let store = store(&dir, &format!(":a :v ({}) .", numbers.join(" ")), Container::Hdf5, true);
    let whole = std::fs::read(&store).unwrap();
    let values = || -> Result<Vec<i64>, Error> {
        let store = Store::open(&store)?;
        let arrays = store.store_group()?.group("arrays").expect("arrays");
        let (_, class) = arrays.groups().next().expect("a class");
        match class.array("values").expect("values").typed()?.values()? {
            TypedValues::I64(v) => Ok(v),
            other => panic!("{other:?}"),
        }
    };
    let expected: Vec<i64> = (0..VALUES as i64).map(|i| i * i).collect();
    assert_eq!(values().unwrap(), expected);
    // Three rows more than were written: a chunk of which only those are asked for.
    assert!(replace(&store, &VALUES.to_le_bytes(), &(VALUES + 3).to_le_bytes()) > 0);
    assert_eq!(values().unwrap(), [&expected[..], &[0, 0, 0]].concat());
    // As many as the file could not have, in longer chunks: these have two bytes for their length.
    std::fs::write(&store, &whole).unwrap();
    replace(&store, &VALUES.to_le_bytes(), &(20_000 * 0xffffu64).to_le_bytes());
    let chunk = [VALUES as u16, 8].map(u16::to_le_bytes).concat();
    assert!(replace(&store, &chunk, &0xffffu16.to_le_bytes()) > 0);
    let e = message(values());
    assert!(e.contains("were never written, more than its file has"), "{e}");
    std::fs::remove_dir_all(&dir).unwrap();
}
