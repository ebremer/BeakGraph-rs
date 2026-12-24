//! The orders Java's hash collections give their entries back in, where a
//! writer of the reference's follows one: `java.util.HashMap` and
//! `java.util.concurrent.ConcurrentHashMap` of strings.

/// Java's `String.hashCode`: over UTF-16 code units.
pub(super) fn string_hash(s: &str) -> i32 {
    s.encode_utf16().fold(0i32, |h, u| h.wrapping_mul(31).wrapping_add(i32::from(u)))
}

/// The bucket of a `java.util.HashMap` of `capacity` that a hash falls in.
pub(super) fn bucket(h: i32, capacity: usize) -> usize {
    let spread = h ^ ((h as u32) >> 16) as i32;
    (spread as u32 as usize) & (capacity - 1)
}

/// The order a `ConcurrentHashMap` gives back keys put in in this order (all
/// different), by their hashes: the indexes of `hashes`.
///
/// Its table starts at 16 bins and doubles when it holds three quarters of
/// that. A key goes to the end of its bin; a doubling splits each bin in two
/// (`transfer`): the last run of keys bound for the same new bin keeps its
/// order, and the keys before it are put in front of their new bins one by
/// one, so in reverse.
pub(super) fn concurrent_hash_map_order(hashes: &[i32]) -> Vec<usize> {
    let spread = |i: usize| ((hashes[i] ^ ((hashes[i] as u32) >> 16) as i32) & 0x7fff_ffff) as usize;
    let mut bins: Vec<Vec<usize>> = vec![Vec::new(); 16];
    let mut count = 0;
    for i in 0..hashes.len() {
        let n = bins.len();
        bins[spread(i) & (n - 1)].push(i);
        count += 1;
        if count >= n - (n >> 2) {
            let mut grown: Vec<Vec<usize>> = vec![Vec::new(); 2 * n];
            for (j, bin) in bins.iter().enumerate() {
                let Some(&last) = bin.last() else { continue };
                let high = |k: usize| spread(k) & n != 0;
                let run_bit = high(last);
                let mut run = bin.len() - 1;
                while run > 0 && high(bin[run - 1]) == run_bit {
                    run -= 1;
                }
                let (mut low, mut up) = (Vec::new(), Vec::new());
                for &k in bin[..run].iter().rev() {
                    if high(k) { up.push(k) } else { low.push(k) }
                }
                // `low` and `up` hold the keys before the run, last first.
                let tail = &bin[run..];
                if run_bit {
                    up.extend_from_slice(tail);
                } else {
                    low.extend_from_slice(tail);
                }
                grown[j] = low;
                grown[j + n] = up;
            }
            bins = grown;
        }
    }
    bins.into_iter().flatten().collect()
}

/// A query's prefixes as Jena gives them back (`PrefixMapping.getNsPrefixMap`):
/// kept in a `ConcurrentHashMap`, a prefix declared again keeping its place
/// with its last IRI, then copied into a `java.util.HashMap` sized for them
/// (as Java 19 and later size one).
/// So by the copy's bucket, and within one in the first map's order.
pub(super) fn prefix_map(prefixes: &[(String, String)]) -> Vec<(String, String)> {
    let mut entries: Vec<(&str, &str)> = Vec::new();
    let mut places = std::collections::HashMap::new();
    for (name, iri) in prefixes {
        let place = *places.entry(name.as_str()).or_insert(entries.len());
        if place == entries.len() {
            entries.push((name, iri));
        }
        entries[place].1 = iri;
    }
    let hashes: Vec<i32> = entries.iter().map(|(name, _)| string_hash(name)).collect();
    let mut order = concurrent_hash_map_order(&hashes);
    // new HashMap(map), putMapEntries: a table for ceil(size / 0.75) entries
    // (since JDK 19; size / 0.75 + 1 before).
    let capacity = (entries.len() as f64 / 0.75).ceil().max(1.0) as usize;
    let capacity = capacity.next_power_of_two();
    order.sort_by_key(|&i| bucket(hashes[i], capacity));
    order.into_iter().map(|i| (entries[i].0.to_owned(), entries[i].1.to_owned())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_hash_map_splits_bins_as_java_does() {
        // Hashes 1, 17, 33, 49 share bin 1 of 16; at the twelfth key the table
        // doubles and bin 1 splits into 1 (1, 33) and 17 (17, 49).
        let mut hashes = vec![1, 17, 33, 49];
        hashes.extend(2..10);
        // Bin 1 of 32 holds 33 then 1: the last run, [49], is bound for bin 17;
        // the keys before it go to the front of their bins one by one.
        assert_eq!(concurrent_hash_map_order(&hashes), vec![2, 0, 4, 5, 6, 7, 8, 9, 10, 11, 1, 3]);
        // Without a doubling, a bin keeps the order its keys came in.
        assert_eq!(concurrent_hash_map_order(&[17, 1]), vec![0, 1]);
        // Bins in order: 1 before 2, whatever came first.
        assert_eq!(concurrent_hash_map_order(&[2, 1]), vec![1, 0]);
    }

    #[test]
    fn prefixes_come_back_by_bucket_then_by_bin() {
        // Two prefixes in bucket 1 of a HashMap of 4 come back in the order of
        // their bins of 16 (1, then 5), not the order they were declared in.
        let a = (0..)
            .map(|i| format!("p{i}"))
            .find(|p| {
                let h = string_hash(p);
                bucket(h, 16) == 5
            })
            .unwrap();
        let b = (0..)
            .map(|i| format!("q{i}"))
            .find(|p| {
                let h = string_hash(p);
                bucket(h, 16) == 1
            })
            .unwrap();
        let map = prefix_map(&[(a.clone(), "http://a/".into()), (b.clone(), "http://b/".into())]);
        assert_eq!(map, vec![(b, "http://b/".into()), (a, "http://a/".into())]);
    }
}
