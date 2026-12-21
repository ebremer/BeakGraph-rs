//! The Zarr container (SPEC §3a): a Zarr v3 hierarchy whose root group holds
//! the `.BG` group, every dataset a 1-dimensional `uint8` array stored
//! uncompressed, so that a chunk's stored value is that part of the dataset's
//! bytes and can be mapped where it lies; in a directory, or in one ZIP archive
//! whose entries are stored. Read and written by Multara (`multara-zarr`).

mod reader;
mod writer;

pub use reader::ZARR_JSON;
pub(crate) use reader::{read_archive, read_directory, read_remote};
pub use writer::CHUNK_MAX;
pub(crate) use writer::ZarrSink;

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use multara_core::OpenOptions;
    use multara_zarr::{PackOptions, ZipLayout, ZipStore, pack_directory};

    use crate::container::source::{Bytes, Source};
    use crate::io::Mapped;

    /// 4.5 GiB: past what 32 bits count, so that the entry's own sizes, every
    /// local header after it and the central directory need Zip64.
    const PADDING: u64 = 9 << 29;
    /// Packed right after the root's `zarr.json`, before every key of the
    /// store: `!` comes before `.`.
    const PADDING_KEY: &str = "!padding/c/0";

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

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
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
        // The padding: a length set, not written - but for a mark at its start.
        let padding = tree.join("!padding").join("c").join("0");
        std::fs::create_dir_all(padding.parent().unwrap()).unwrap();
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&padding).unwrap();
            file.write_all(b"BEAKPAD!").unwrap();
            file.set_len(PADDING).unwrap();
        }
        let archive = dir.join("rich.zarr.zip");
        let mut options = PackOptions::default();
        options.layout = ZipLayout::Java;
        options.remove = true;
        pack_directory(&tree, &archive, &options).unwrap();
        assert!(std::fs::metadata(&archive).unwrap().len() > PADDING);

        // The directory as written: every key past 4 GiB, the end record
        // pointing at the Zip64 one.
        let mapped = Mapped::open(&archive).unwrap();
        let b = mapped.bytes();
        let eocd = b.len() - 22;
        assert_eq!(u32_at(b, eocd), 0x0605_4b50);
        assert_eq!(u32_at(b, eocd + 16), u32::MAX, "the directory's offset is in the Zip64 record");
        assert_eq!(u32_at(b, eocd - 20), 0x0706_4b50);
        let source = Arc::new(Source::new(Bytes::Local(mapped.clone()), "rich.zarr.zip"));
        let zip = ZipStore::open_with(source, &OpenOptions::default().with_strict(true)).unwrap();
        assert_eq!(zip.keys().count(), keys.len() + 2);
        let pad = zip.entry(PADDING_KEY).unwrap().unwrap();
        assert_eq!((pad.size, pad.stored), (PADDING, PADDING));
        // Right after the root's document, which comes first.
        let root = zip.entry("zarr.json").unwrap().unwrap();
        assert_eq!(root.offset, 30 + 9 + "zarr.json".len() as u64);
        let header = 30 + 9 + 20 + PADDING_KEY.len() as u64;
        assert_eq!(pad.offset, root.offset + root.size + header);
        assert_eq!(&b[pad.offset as usize..pad.offset as usize + 8], b"BEAKPAD!");
        for key in &keys {
            let entry = zip.entry(key).unwrap().unwrap_or_else(|| panic!("{key} is in the archive"));
            assert!(entry.offset > u64::from(u32::MAX), "{key} lies past 4 GiB");
            let ours = &b[entry.offset as usize..(entry.offset + entry.size) as usize];
            assert!(ours == std::fs::read(fixture.join(key)).unwrap().as_slice(), "{key}: the fixture's bytes");
        }
        drop((zip, mapped));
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
