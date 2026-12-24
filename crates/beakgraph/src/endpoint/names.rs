//! File names as text, one that is not UTF-8 too.
//!
//! The server knows a resource by its path as a string, and where names are
//! bytes one may be no string. A byte that is not UTF-8 is the character
//! `U+10FF00` and that byte, one of the last there are for private use, so that
//! each name has a text of its own, and its URL the name's own bytes: the
//! file `a\xff.txt` is listed as `a%FF.txt` and served by it. The bytes of such
//! a character in a name are taken one by one too.

use std::ffi::{OsStr, OsString};

const BASE: u32 = 0x0010_FF00;

/// The byte `c` stands for, if it stands for one.
fn byte(c: char) -> Option<u8> {
    u32::from(c).checked_sub(BASE).and_then(|b| u8::try_from(b).ok()).filter(|b| !b.is_ascii())
}

/// `bytes`, a name or a path, as text.
pub fn text(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let raw = |out: &mut String, bytes: &[u8]| {
        out.extend(bytes.iter().map(|b| char::from_u32(BASE + u32::from(*b)).expect("of the last plane")));
    };
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match byte(c) {
                Some(_) => raw(&mut out, c.encode_utf8(&mut [0; 4]).as_bytes()),
                None => out.push(c),
            }
        }
        raw(&mut out, chunk.invalid());
    }
    out
}

/// The bytes `text` is the text of.
pub fn bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        match byte(c) {
            Some(b) => out.push(b),
            None => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out
}

/// `text` as a page shows it: a byte that is not UTF-8 as what stands for one anywhere.
pub fn shown(text: &str) -> String {
    text.chars().map(|c| if byte(c).is_some() { char::REPLACEMENT_CHARACTER } else { c }).collect()
}

/// The text of the file name or the path `name`.
pub fn of(name: &OsStr) -> String {
    #[cfg(unix)]
    return text(std::os::unix::ffi::OsStrExt::as_bytes(name));
    #[cfg(not(unix))]
    name.to_string_lossy().into_owned()
}

/// The file name `text` is the text of.
pub fn file_name(text: &str) -> OsString {
    #[cfg(unix)]
    return std::os::unix::ffi::OsStringExt::from_vec(bytes(text));
    #[cfg(not(unix))]
    text.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_name_has_a_text_and_each_text_its_name() {
        let names: [&[u8]; 8] = [
            b"a.txt",
            "\u{e9} \u{20ac}.txt".as_bytes(),
            b"a\xff.txt",
            b"\xe9t\xe9",
            b"\xf0\x9f",
            "\u{fffd}".as_bytes(),
            // The characters used here, themselves in a name.
            "\u{10ffe9}".as_bytes(),
            b"\xe9\xf4\x8f\xbf\xa9",
        ];
        let texts: Vec<String> = names.iter().map(|n| text(n)).collect();
        for (i, (name, text)) in names.iter().zip(&texts).enumerate() {
            assert_eq!(bytes(text), *name);
            assert!(texts[..i].iter().all(|other| other != text));
        }
        assert_eq!(texts[0], "a.txt");
        assert_eq!(texts[1], "\u{e9} \u{20ac}.txt");
        assert_eq!(shown(&texts[2]), "a\u{fffd}.txt");
        // No byte of a path's own is hidden in one.
        assert!(!text(&[b'/' | 0x80, b'.' | 0x80]).contains(['/', '.']));
    }
}
