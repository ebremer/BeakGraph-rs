//! A Zarr store in one ZIP archive (SPEC §3a, item 8): one entry a key, every
//! entry stored - not compressed, not encrypted - so that an entry's bytes in
//! the file are the key's value and a chunk is mapped where it lies.

use std::collections::BTreeMap;

use super::zarr::Keys;
use crate::io::{Data, Mapped};
use crate::{Error, Result};

const LOCAL_HEADER: u32 = 0x0403_4b50;
const CENTRAL_HEADER: u32 = 0x0201_4b50;
const END_OF_CENTRAL_DIRECTORY: u32 = 0x0605_4b50;
const ZIP64_END_OF_CENTRAL_DIRECTORY: u32 = 0x0606_4b50;
const ZIP64_LOCATOR: u32 = 0x0706_4b50;
const ZIP64_EXTRA: u16 = 0x0001;

/// One entry of the archive, as its central directory describes it.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    /// 0 is stored, 8 deflated.
    pub(crate) method: u16,
    /// Bit 0: encrypted.
    pub(crate) flags: u16,
    pub(crate) compressed_len: u64,
    pub(crate) len: u64,
    local_header: u64,
}

impl Entry {
    /// Where the entry's bytes start in the archive `b`: after its local header.
    pub(crate) fn data_start(&self, b: &[u8]) -> Option<u64> {
        let at = usize::try_from(self.local_header).ok()?;
        if u32_at(b, at)? != LOCAL_HEADER {
            return None;
        }
        Some(self.local_header + 30 + u16_at(b, at + 26)? as u64 + u16_at(b, at + 28)? as u64)
    }
}

/// The entries of a ZIP archive, as the keys of a Zarr store.
pub struct ZipKeys {
    mapped: Mapped,
    name: String,
    entries: BTreeMap<String, Entry>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

impl ZipKeys {
    /// Reads the central directory of the archive `mapped`; `name` is for messages.
    pub fn open(mapped: Mapped, name: &str) -> Result<Self> {
        let entries = central_directory(mapped.bytes())
            .ok_or_else(|| Error::format(format!("{name}: not a ZIP archive, or its central directory is damaged")))?;
        // A name that ends in a slash is a directory: no key.
        let entries = entries.into_iter().filter(|(name, _)| !name.ends_with('/')).collect();
        Ok(ZipKeys { mapped, name: name.to_owned(), entries })
    }

    /// The archive's entry names, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }
}

/// The entries of the archive `b`, directories too, in the order of its
/// central directory. `None` when `b` is not a ZIP archive or the directory
/// is damaged.
pub(crate) fn central_directory(b: &[u8]) -> Option<Vec<(String, Entry)>> {
    // The end-of-central-directory record is the last thing in the file, but
    // for a comment of up to 65535 bytes.
    let last = b.len().checked_sub(22)?;
    let eocd = (last.saturating_sub(65_535)..=last).rev().find(|&at| u32_at(b, at) == Some(END_OF_CENTRAL_DIRECTORY))?;
    let mut count = u16_at(b, eocd + 10)? as u64;
    let mut size = u32_at(b, eocd + 12)? as u64;
    let mut offset = u32_at(b, eocd + 16)? as u64;
    // Zip64: a locator just before the record points at the 64-bit one.
    if let Some(locator) = eocd.checked_sub(20).filter(|&at| u32_at(b, at) == Some(ZIP64_LOCATOR)) {
        let at = u64_at(b, locator + 8)? as usize;
        if u32_at(b, at) == Some(ZIP64_END_OF_CENTRAL_DIRECTORY) {
            count = u64_at(b, at + 32)?;
            size = u64_at(b, at + 40)?;
            offset = u64_at(b, at + 48)?;
        }
    }
    let directory = b.get(offset as usize..offset.checked_add(size)? as usize)?;
    let mut entries = Vec::new();
    let mut at = 0usize;
    for _ in 0..count {
        if u32_at(directory, at)? != CENTRAL_HEADER {
            return None;
        }
        let flags = u16_at(directory, at + 8)?;
        let method = u16_at(directory, at + 10)?;
        let mut compressed_len = u32_at(directory, at + 20)? as u64;
        let mut len = u32_at(directory, at + 24)? as u64;
        let name_len = u16_at(directory, at + 28)? as usize;
        let extra_len = u16_at(directory, at + 30)? as usize;
        let comment_len = u16_at(directory, at + 32)? as usize;
        let mut local_header = u32_at(directory, at + 42)? as u64;
        let name = directory.get(at + 46..at + 46 + name_len)?;
        let extra = directory.get(at + 46 + name_len..at + 46 + name_len + extra_len)?;
        // The Zip64 extra field holds, in this order, only the values whose
        // 32-bit fields are all ones.
        let mut x = 0usize;
        while x + 4 <= extra.len() {
            let id = u16_at(extra, x)?;
            let field_len = u16_at(extra, x + 2)? as usize;
            let field = extra.get(x + 4..x + 4 + field_len)?;
            if id == ZIP64_EXTRA {
                let mut f = 0usize;
                for value in [&mut len, &mut compressed_len, &mut local_header] {
                    if *value == u32::MAX as u64 {
                        *value = u64_at(field, f)?;
                        f += 8;
                    }
                }
            }
            x += 4 + field_len;
        }
        entries.push((String::from_utf8_lossy(name).into_owned(), Entry { method, flags, compressed_len, len, local_header }));
        at += 46 + name_len + extra_len + comment_len;
    }
    Some(entries)
}

impl Keys for ZipKeys {
    fn get(&self, key: &str) -> Result<Option<Data>> {
        let Some(entry) = self.entries.get(key) else {
            return Ok(None);
        };
        if entry.method != 0 || entry.flags & 1 != 0 || entry.compressed_len != entry.len {
            return Err(Error::format(format!(
                "{}: entry '{key}' is {}; every entry of a Zarr archive must be stored, not compressed and not encrypted (SPECIFICATIONS.md §3a, item 8)",
                self.name,
                if entry.flags & 1 != 0 { "encrypted" } else { "compressed" }
            )));
        }
        let damaged = || Error::format(format!("{}: the local header of entry '{key}' is damaged", self.name));
        let start = entry.data_start(self.mapped.bytes()).ok_or_else(damaged)?;
        Ok(Some(self.mapped.slice(start..start + entry.len).map_err(|_| damaged())?))
    }

    fn children(&self, prefix: &str) -> Result<Vec<String>> {
        let below = format!("{prefix}/");
        let mut names: Vec<String> = self
            .entries
            .range(below.clone()..)
            .take_while(|(k, _)| k.starts_with(&below))
            .filter_map(|(k, _)| k[below.len()..].split_once('/').map(|(first, _)| first.to_owned()))
            .collect();
        names.dedup();
        Ok(names)
    }

    fn describe(&self) -> String {
        self.name.clone()
    }
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// The extra field the reference's library gives every entry: an extended
/// timestamp ("UT") holding the one modification time ZIP's own format starts
/// at, 1980-01-01T00:00:00Z, so that the same store is the same archive.
const TIMESTAMP_EXTRA: [u8; 9] = [0x55, 0x54, 0x05, 0x00, 0x01, 0x50, 0xEC, 0xCE, 0x12];
/// 1980-01-01 as an MS-DOS date; the time is 0.
const DOS_DATE: u16 = 0x0021;
/// General purpose flag 11: names are UTF-8.
const UTF8_NAMES: u16 = 0x0800;

struct Packed {
    name: String,
    crc: u32,
    len: u64,
    offset: u64,
}

/// Packs the files `keys` of the directory `tree` into the archive `archive`,
/// in the order given, every entry stored (SPEC §3a, item 8). Each file is
/// removed once it is packed, so that a build needs the store's size twice
/// over only for its largest chunk.
pub(crate) fn pack(tree: &std::path::Path, keys: impl Iterator<Item = String>, archive: &std::path::Path) -> Result<()> {
    use std::io::Write;
    let mut out = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(archive)?);
    let mut pos = 0u64;
    let mut entries: Vec<Packed> = Vec::new();
    for name in keys {
        let mut file = tree.to_owned();
        file.extend(name.split('/'));
        let bytes = Mapped::open(&file)?;
        let data = bytes.bytes();
        let crc = crc32fast::hash(data);
        let len = data.len() as u64;
        let zip64 = len >= u32::MAX as u64;
        let mut extra = TIMESTAMP_EXTRA.to_vec();
        if zip64 {
            extra.extend_from_slice(&ZIP64_EXTRA.to_le_bytes());
            extra.extend_from_slice(&16u16.to_le_bytes());
            extra.extend_from_slice(&len.to_le_bytes());
            extra.extend_from_slice(&len.to_le_bytes());
        }
        let size32 = if zip64 { u32::MAX } else { len as u32 };
        let mut header = Vec::with_capacity(30 + name.len() + extra.len());
        header.extend_from_slice(&LOCAL_HEADER.to_le_bytes());
        header.extend_from_slice(&(if zip64 { 45u16 } else { 10 }).to_le_bytes());
        header.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes()); // stored
        header.extend_from_slice(&0u16.to_le_bytes()); // time
        header.extend_from_slice(&DOS_DATE.to_le_bytes());
        header.extend_from_slice(&crc.to_le_bytes());
        header.extend_from_slice(&size32.to_le_bytes());
        header.extend_from_slice(&size32.to_le_bytes());
        header.extend_from_slice(&(name.len() as u16).to_le_bytes());
        header.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        header.extend_from_slice(name.as_bytes());
        header.extend_from_slice(&extra);
        out.write_all(&header)?;
        out.write_all(data)?;
        entries.push(Packed { name, crc, len, offset: pos });
        pos += header.len() as u64 + len;
        drop(bytes);
        let _ = std::fs::remove_file(&file);
    }

    let directory_start = pos;
    for e in &entries {
        let mut extra = TIMESTAMP_EXTRA.to_vec();
        let mut wide = Vec::new();
        let size32 = if e.len >= u32::MAX as u64 {
            wide.extend_from_slice(&e.len.to_le_bytes());
            wide.extend_from_slice(&e.len.to_le_bytes());
            u32::MAX
        } else {
            e.len as u32
        };
        let offset32 = if e.offset >= u32::MAX as u64 {
            wide.extend_from_slice(&e.offset.to_le_bytes());
            u32::MAX
        } else {
            e.offset as u32
        };
        if !wide.is_empty() {
            extra.extend_from_slice(&ZIP64_EXTRA.to_le_bytes());
            extra.extend_from_slice(&(wide.len() as u16).to_le_bytes());
            extra.extend_from_slice(&wide);
        }
        let version: u16 = if wide.is_empty() { 10 } else { 45 };
        let mut header = Vec::with_capacity(46 + e.name.len() + extra.len());
        header.extend_from_slice(&CENTRAL_HEADER.to_le_bytes());
        header.extend_from_slice(&version.to_le_bytes()); // made by
        header.extend_from_slice(&version.to_le_bytes()); // needed
        header.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes());
        header.extend_from_slice(&DOS_DATE.to_le_bytes());
        header.extend_from_slice(&e.crc.to_le_bytes());
        header.extend_from_slice(&size32.to_le_bytes());
        header.extend_from_slice(&size32.to_le_bytes());
        header.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
        header.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        header.extend_from_slice(&[0u8; 10]); // comment length (2), disk (2), internal (2) and external (4) attributes
        header.extend_from_slice(&offset32.to_le_bytes());
        header.extend_from_slice(e.name.as_bytes());
        header.extend_from_slice(&extra);
        out.write_all(&header)?;
        pos += header.len() as u64;
    }
    let directory_len = pos - directory_start;
    let count = entries.len() as u64;
    if count >= u16::MAX as u64 || directory_len >= u32::MAX as u64 || directory_start >= u32::MAX as u64 {
        // Zip64: the 64-bit end record, and the locator that points at it.
        let mut end = Vec::with_capacity(76);
        end.extend_from_slice(&ZIP64_END_OF_CENTRAL_DIRECTORY.to_le_bytes());
        end.extend_from_slice(&44u64.to_le_bytes());
        end.extend_from_slice(&45u16.to_le_bytes());
        end.extend_from_slice(&45u16.to_le_bytes());
        end.extend_from_slice(&[0u8; 8]); // this disk, the directory's disk
        end.extend_from_slice(&count.to_le_bytes());
        end.extend_from_slice(&count.to_le_bytes());
        end.extend_from_slice(&directory_len.to_le_bytes());
        end.extend_from_slice(&directory_start.to_le_bytes());
        end.extend_from_slice(&ZIP64_LOCATOR.to_le_bytes());
        end.extend_from_slice(&0u32.to_le_bytes());
        end.extend_from_slice(&pos.to_le_bytes());
        end.extend_from_slice(&1u32.to_le_bytes());
        out.write_all(&end)?;
    }
    let mut end = Vec::with_capacity(22);
    end.extend_from_slice(&END_OF_CENTRAL_DIRECTORY.to_le_bytes());
    end.extend_from_slice(&[0u8; 4]);
    end.extend_from_slice(&(count.min(u16::MAX as u64) as u16).to_le_bytes());
    end.extend_from_slice(&(count.min(u16::MAX as u64) as u16).to_le_bytes());
    end.extend_from_slice(&(directory_len.min(u32::MAX as u64) as u32).to_le_bytes());
    end.extend_from_slice(&(directory_start.min(u32::MAX as u64) as u32).to_le_bytes());
    end.extend_from_slice(&0u16.to_le_bytes());
    out.write_all(&end)?;
    let file = out.into_inner().map_err(|e| Error::Io(e.into_error()))?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// 4.5 GiB: past what 32 bits count, so that the entry's own sizes, every
    /// local header after it and the central directory need Zip64.
    const PADDING: u64 = 9 << 29;
    const PADDING_KEY: &str = "padding/c/0";

    fn copy_tree(from: &Path, to: &Path, keys: &mut Vec<String>, root: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let path = entry.unwrap().path();
            let target = to.join(path.file_name().unwrap());
            if path.is_dir() {
                copy_tree(&path, &target, keys, root);
            } else {
                std::fs::copy(&path, &target).unwrap();
                keys.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }

    fn nquads(store: &Path) -> String {
        let bg = crate::BeakGraph::open(store).unwrap_or_else(|e| panic!("{}: {e}", store.display()));
        let mut out = Vec::new();
        crate::export::write_lines(&bg, &mut out, true, Some("http://example.org/base/doc")).unwrap();
        String::from_utf8(out).unwrap()
    }

    /// No store reaches 4 GiB short of some hundreds of millions of quads (its
    /// string buffers are compressed), so the reference's `rich` store is
    /// packed behind 4.5 GiB of an entry no node names: each of its keys then
    /// lies past 4 GiB, and is read there. Python's `zipfile`, where Python
    /// is at hand, reads the archive too: our reader is not the only judge of
    /// our writer. Opt-in - `cargo ci zip64` - for the 4.5 GiB of disk it
    /// takes on the temporary drive while it runs.
    #[test]
    #[ignore = "writes a 4.5 GiB archive: cargo ci zip64"]
    fn a_store_past_4_gib_is_read_where_it_lies() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/rich/rich.zarr");
        let dir = std::env::temp_dir().join(format!("beakgraph-zip64-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tree = dir.join("tree");
        let mut keys = Vec::new();
        copy_tree(&fixture, &tree, &mut keys, &fixture);
        keys.retain(|k| k != "zarr.json");
        keys.sort();
        // The padding: a length set, not written - but for a mark at its start.
        let padding = tree.join("padding").join("c").join("0");
        std::fs::create_dir_all(padding.parent().unwrap()).unwrap();
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&padding).unwrap();
            file.write_all(b"BEAKPAD!").unwrap();
            file.set_len(PADDING).unwrap();
        }
        let archive = dir.join("rich.zarr.zip");
        let order = ["zarr.json".to_owned(), PADDING_KEY.to_owned()].into_iter().chain(keys.iter().cloned());
        pack(&tree, order, &archive).unwrap();
        assert!(std::fs::metadata(&archive).unwrap().len() > PADDING);

        // The directory as written: the padding's sizes and every later
        // offset in the Zip64 field, the end record pointing at the Zip64 one.
        let mapped = Mapped::open(&archive).unwrap();
        let b = mapped.bytes();
        let entries = central_directory(b).expect("the central directory is read");
        assert_eq!(entries.len(), keys.len() + 2);
        let (name, pad) = &entries[1];
        assert_eq!((name.as_str(), pad.len, pad.compressed_len), (PADDING_KEY, PADDING, PADDING));
        for (name, entry) in &entries[2..] {
            assert!(entry.local_header > u32::MAX as u64, "{name} lies past 4 GiB");
        }
        let eocd = b.len() - 22;
        assert_eq!(u32_at(b, eocd), Some(END_OF_CENTRAL_DIRECTORY));
        assert_eq!(u32_at(b, eocd + 16), Some(u32::MAX), "the directory's offset is in the Zip64 record");
        assert_eq!(u32_at(b, eocd - 20), Some(ZIP64_LOCATOR));

        // Read as keys, then as a store: the bytes and the statements of the fixture.
        let zip = ZipKeys::open(mapped, "rich.zarr.zip").unwrap();
        for key in &keys {
            let ours = zip.get(key).unwrap().unwrap_or_else(|| panic!("{key} is in the archive"));
            assert!(ours.as_slice() == Some(std::fs::read(fixture.join(key)).unwrap().as_slice()), "{key}: the fixture's bytes");
        }
        let pad = zip.get(PADDING_KEY).unwrap().unwrap();
        assert_eq!((pad.len(), &pad.as_slice().unwrap()[..8]), (PADDING, &b"BEAKPAD!"[..]));
        drop((pad, zip));
        assert_eq!(nquads(&archive), nquads(&fixture));
        let verdict = crate::verify::verify(&archive, true);
        assert!(verdict.ok(), "{:?}", verdict.problems);

        // Python's zipfile: every entry but the padding read (its CRC checked),
        // the padding's size and the last offset as the directory gives them.
        let python = std::env::var_os("PYTHON").unwrap_or_else(|| "python".into());
        let script = "import sys, zipfile\n\
                      z = zipfile.ZipFile(sys.argv[1])\n\
                      infos = z.infolist()\n\
                      for i in infos:\n\
                      \x20   if i.filename != sys.argv[2]: z.read(i)\n\
                      pad = z.getinfo(sys.argv[2])\n\
                      print(len(infos), pad.file_size, pad.compress_size, max(i.header_offset for i in infos) > 2**32)\n";
        match std::process::Command::new(&python).arg("-I").arg("-c").arg(script).arg(&archive).arg(PADDING_KEY).output() {
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stdout);
                assert!(out.status.success(), "zipfile: {text}{}", String::from_utf8_lossy(&out.stderr));
                assert_eq!(text.trim(), format!("{} {PADDING} {PADDING} True", keys.len() + 2));
            }
            Err(e) => eprintln!("zip64: Python's zipfile not run ({e})"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
