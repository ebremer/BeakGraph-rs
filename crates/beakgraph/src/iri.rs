//! IRI references: resolution against a base (RFC 3986 §5.2).
//!
//! A store keeps document-relative references as written (SPEC §9.2); they
//! are resolved against the URL the store is served from - or an export's
//! `-base` - when they leave it.

/// The five components of an IRI reference (RFC 3986, appendix B).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parts<'a> {
    /// Without the trailing `:`.
    pub scheme: Option<&'a str>,
    /// Without the leading `//`.
    pub authority: Option<&'a str>,
    /// Possibly empty.
    pub path: &'a str,
    /// Without the leading `?`.
    pub query: Option<&'a str>,
    /// Without the leading `#`.
    pub fragment: Option<&'a str>,
}

/// Splits a reference into its components. Never fails: every string is some reference.
pub fn parts(reference: &str) -> Parts<'_> {
    let (rest, fragment) = match reference.split_once('#') {
        Some((r, f)) => (r, Some(f)),
        None => (reference, None),
    };
    let (rest, query) = match rest.split_once('?') {
        Some((r, q)) => (r, Some(q)),
        None => (rest, None),
    };
    // A scheme is what precedes the first ':' when no '/' comes before it, and has a scheme's syntax.
    let (scheme, rest) = match rest.find([':', '/']) {
        Some(i) if rest.as_bytes()[i] == b':' && is_scheme(&rest[..i]) => (Some(&rest[..i]), &rest[i + 1..]),
        _ => (None, rest),
    };
    let (authority, path) = match rest.strip_prefix("//") {
        Some(after) => {
            let end = after.find('/').unwrap_or(after.len());
            (Some(&after[..end]), &after[end..])
        }
        None => (None, rest),
    };
    Parts { scheme, authority, path, query, fragment }
}

/// `ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`
fn is_scheme(s: &str) -> bool {
    let b = s.as_bytes();
    b.first().is_some_and(u8::is_ascii_alphabetic) && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
}

/// RFC 3986 §5.2.4: a path without its `.` and `..` segments.
pub fn remove_dot_segments(path: &str) -> String {
    let mut input = path;
    let mut out = String::with_capacity(path.len());
    while !input.is_empty() {
        if let Some(rest) = input.strip_prefix("../").or_else(|| input.strip_prefix("./")) {
            input = rest;
        } else if input.starts_with("/./") {
            input = &input[2..];
        } else if input == "/." {
            input = "/";
        } else if input.starts_with("/../") || input == "/.." {
            input = if input == "/.." { "/" } else { &input[3..] };
            let cut = out.rfind('/').unwrap_or(0);
            out.truncate(cut);
        } else if input == "." || input == ".." {
            input = "";
        } else {
            // Move the first segment, with its leading slash if it has one, to the output.
            let start = usize::from(input.starts_with('/'));
            let end = input[start..].find('/').map_or(input.len(), |i| i + start);
            out.push_str(&input[..end]);
            input = &input[end..];
        }
    }
    out
}

/// `reference` resolved against `base`, which must be absolute (RFC 3986 §5.2.2).
pub fn resolve(base: &str, reference: &str) -> String {
    let b = parts(base);
    let r = parts(reference);
    let (scheme, authority, path, query);
    if r.scheme.is_some() {
        (scheme, authority, path, query) = (r.scheme, r.authority, remove_dot_segments(r.path), r.query);
    } else {
        scheme = b.scheme;
        if r.authority.is_some() {
            (authority, path, query) = (r.authority, remove_dot_segments(r.path), r.query);
        } else {
            authority = b.authority;
            if r.path.is_empty() {
                path = b.path.to_owned();
                query = r.query.or(b.query);
            } else {
                path = if r.path.starts_with('/') {
                    remove_dot_segments(r.path)
                } else if b.authority.is_some() && b.path.is_empty() {
                    remove_dot_segments(&format!("/{}", r.path))
                } else {
                    let dir = b.path.rfind('/').map_or("", |i| &b.path[..=i]);
                    remove_dot_segments(&format!("{dir}{}", r.path))
                };
                query = r.query;
            }
        }
    }
    let mut out = String::with_capacity(base.len() + reference.len());
    if let Some(s) = scheme {
        out.push_str(s);
        out.push(':');
    }
    if let Some(a) = authority {
        out.push_str("//");
        out.push_str(a);
    }
    out.push_str(&path);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = r.fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// A path without its dot segments, as the reference's Jena removes them:
/// by splitting on `/`, which is not quite RFC 3986's algorithm (empty
/// segments at the end are lost, `..` can take the root's own empty segment).
fn remove_dot_segments_jena(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    if path == "/" {
        return "/".into();
    }
    // As Java's String.split: empty strings at the end are dropped.
    let mut segments: Vec<Option<&str>> = path.split('/').map(Some).collect();
    while segments.last() == Some(&Some("")) {
        segments.pop();
    }
    let n = segments.len();
    if n == 0 {
        return path.to_owned();
    }
    let initial_slash = segments[0] == Some("");
    let last = segments[n - 1].expect("nothing removed yet");
    let trailing_slash = n > usize::from(initial_slash) && (last == "." || last == ".." || path.ends_with('/'));
    for j in 0..n {
        match segments[j] {
            Some(".") => segments[j] = None,
            Some("..") => {
                segments[j] = None;
                if let Some(k) = (0..j).rev().find(|&k| segments[k].is_some()) {
                    segments[k] = None;
                }
            }
            _ => {}
        }
    }
    let mut parts: Vec<&str> = Vec::with_capacity(n + 2);
    if initial_slash {
        parts.push("");
    }
    parts.extend(segments.iter().enumerate().filter_map(|(k, s)| s.filter(|s| !(k == 0 && s.is_empty()))));
    if trailing_slash {
        parts.push("");
    }
    parts.join("/")
}

/// `reference` resolved against `base` as the reference's Jena resolves it:
/// RFC 3986 §5.2.2 in its non-strict form, where a reference with the base's
/// own scheme is resolved as if it had none, and with Jena's own removal of
/// dot segments. This is what a Turtle parser here applies to every IRI, so
/// that it hands on the IRIs the reference's parser does.
pub fn resolve_jena(base: &str, reference: &str) -> String {
    let b = parts(base);
    let r = parts(reference);
    let (scheme, authority, path, query);
    if r.scheme.is_some() && r.scheme != b.scheme {
        (scheme, authority, path, query) = (r.scheme, r.authority, remove_dot_segments_jena(r.path), r.query);
    } else {
        scheme = b.scheme;
        if r.authority.is_some() {
            (authority, path, query) = (r.authority, remove_dot_segments_jena(r.path), r.query);
        } else {
            authority = b.authority;
            if r.path.is_empty() {
                path = b.path.to_owned();
                query = r.query.or(b.query);
            } else {
                path = if r.path.starts_with('/') {
                    remove_dot_segments_jena(r.path)
                } else if b.authority.is_some() && b.path.is_empty() {
                    remove_dot_segments_jena(&format!("/{}", r.path))
                } else {
                    match b.path.rfind('/') {
                        Some(j) => remove_dot_segments_jena(&format!("{}/{}", &b.path[..j], r.path)),
                        None => remove_dot_segments_jena(r.path),
                    }
                };
                query = r.query;
            }
        }
    }
    let mut out = String::with_capacity(base.len() + reference.len());
    if let Some(s) = scheme {
        out.push_str(s);
        out.push(':');
    }
    if let Some(a) = authority {
        out.push_str("//");
        out.push_str(a);
    }
    out.push_str(&path);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = r.fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

// ---------------------------------------------------------------------------
// The IRI grammar as the reference's Jena reads it
// ---------------------------------------------------------------------------

fn unreserved(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~')
}

fn sub_delim(c: char) -> bool {
    matches!(c, '!' | '$' | '&' | '\'' | '(' | ')' | '*' | '+' | ',' | ';' | '=')
}

/// `ucschar`, as Jena tests it on UTF-16 code units: every character beyond
/// the Basic Multilingual Plane is two surrogates there, and passes.
fn ucs_char(c: char) -> bool {
    matches!(c as u32, 0xA0..=0xD7FF | 0xF900..=0xFDCF | 0xFDF0..=0xFFEF | 0x10000..)
}

/// One walk over an IRI's characters, with RFC 3986's `pchar` as its unit.
struct Walk<'a> {
    s: &'a str,
    at: usize,
}

impl Walk<'_> {
    fn peek(&self) -> Option<char> {
        self.s[self.at..].chars().next()
    }

    fn byte(&self, ahead: usize) -> Option<u8> {
        self.s.as_bytes().get(self.at + ahead).copied()
    }

    fn bump(&mut self, c: char) {
        self.at += c.len_utf8();
    }

    /// Steps over one `ipchar` and says so; a `%` that does not start an
    /// escape is the error.
    fn ipchar(&mut self, c: char) -> Result<bool, String> {
        if unreserved(c) || sub_delim(c) || c == ':' || c == '@' || ucs_char(c) {
            self.bump(c);
            return Ok(true);
        }
        if c != '%' {
            return Ok(false);
        }
        match (self.byte(1), self.byte(2)) {
            (Some(a), Some(b)) if a.is_ascii_hexdigit() && b.is_ascii_hexdigit() => {
                self.at += 3;
                Ok(true)
            }
            (Some(_), Some(_)) => Err("Bad %-encoded character".into()),
            _ => Err("Incomplete %-encoded character".into()),
        }
    }

    /// `[ userinfo "@" ] host [ ":" port ]`, after the `//`.
    fn authority(&mut self) -> Result<(), String> {
        let (mut user_end, mut last_colon, mut colons) = (None, None, 0usize);
        let (mut open, mut close) = (None, None);
        while let Some(c) = self.peek() {
            match c {
                ':' => {
                    colons += 1;
                    last_colon = Some(self.at);
                }
                '/' => {
                    if open.is_some() && close.is_none() {
                        return Err("Bad IPv6 address - No closing ']'".into());
                    }
                    break;
                }
                '@' => {
                    if user_end.is_some() {
                        return Err("Bad authority segment - multiple '@'".into());
                    }
                    if open.is_some() || close.is_some() {
                        return Err("Bad authority segment - contains '[' or ']'".into());
                    }
                    user_end = Some(self.at);
                    (colons, last_colon) = (0, None);
                }
                '[' => {
                    if open.is_some() {
                        return Err("Bad IPv6 address - multiple '['".into());
                    }
                    open = Some(self.at);
                }
                ']' => {
                    if open.is_none() {
                        return Err("Bad IPv6 address - No '[' to match ']'".into());
                    }
                    if close.is_some() {
                        return Err("Bad IPv6 address - multiple ']'".into());
                    }
                    close = Some(self.at);
                    (colons, last_colon) = (0, None);
                }
                c => {
                    if !self.ipchar(c)? {
                        break;
                    }
                    continue;
                }
            }
            self.at += 1;
        }
        if let Some(open) = open {
            let Some(close) = close else {
                return Err("Bad IPv6 address - missing ']'".into());
            };
            ip_literal(self.s.as_bytes(), open, close + 1)?;
        }
        if colons > 1 {
            return Err("Multiple ':' in host:port section".into());
        }
        if let Some(colon) = last_colon {
            if !self.s[colon + 1..self.at].bytes().all(|b| b.is_ascii_digit()) {
                return Err("Bad port".into());
            }
        }
        Ok(())
    }

    fn path(&mut self, mut colon_allowed: bool) -> Result<(), String> {
        while let Some(c) = self.peek() {
            if c == ':' && !colon_allowed {
                return Err("':' in initial segment of a scheme-less IRI".into());
            }
            if self.ipchar(c)? {
                continue;
            }
            match c {
                '/' => {
                    colon_allowed = true;
                    self.at += 1;
                }
                '?' | '#' => break,
                ' ' => return Err("Space found in IRI".into()),
                c => return Err(format!("Bad character in IRI path: '{c}' (U+{:04X})", c as u32)),
            }
        }
        Ok(())
    }

    /// A query, after its `?`, or a fragment, after its `#`.
    fn trailer(&mut self, private_use: bool) -> Result<(), String> {
        while let Some(c) = self.peek() {
            if self.ipchar(c)? {
                continue;
            }
            if c == '/' || c == '?' || (private_use && matches!(c as u32, 0xE000..=0xF8FF)) {
                self.bump(c);
                continue;
            }
            break;
        }
        Ok(())
    }
}

/// The IP literal of an authority, from its `[` at `start` to after its `]`
/// at `end`: the reference's Jena walks it by a state machine of its own
/// (`ParseIPv6Address`), which this is, step for step. It is not quite an
/// IPv6 address that passes: `[2001:db8::1::2]` does, with its two `::`.
fn ip_literal(b: &[u8], start: usize, end: usize) -> Result<(), String> {
    let at = |i: usize| b.get(i).copied().unwrap_or(0xFF);
    let hex = |c: u8| c.is_ascii_hexdigit();
    let inner_end = end - 1;
    if at(start + 1) == b'v' {
        // IPvFuture = "v" 1*HEXDIG "." 1*( unreserved / sub-delims / ":" ), as Jena reads it: one digit.
        let mut p = start + 2;
        if p >= inner_end {
            return Err("Short IPFuture".into());
        }
        if !hex(at(p)) {
            return Err("IPFuture: no version hexdigit".into());
        }
        p += 1;
        if at(p) != b'.' {
            return Err("IPFuture: no dot after version hexdigit".into());
        }
        p += 1;
        while p < inner_end {
            let c = at(p) as char;
            if c == ']' || !(unreserved(c) || sub_delim(c) || c == ':') {
                break;
            }
            p += 1;
        }
        return if p == inner_end { Ok(()) } else { Err("IPFuture: extra ']'".into()) };
    }
    // Up to four hex digits from `p`: where they end.
    let hex4 = |p: usize| (0..4).find(|&i| p + i >= inner_end || !hex(at(p + i))).map_or(p + 4, |i| p + i);
    // One `h16 ":"` from `p`: where what follows it starts, or `p` if there is none.
    let h16 = |p: usize| {
        let x = hex4(p);
        if x == p || x >= inner_end || at(x) != b':' { p } else { x + 1 }
    };
    let mut p = start + 1;
    let (mut before, mut after): (Option<usize>, Option<usize>) = (None, None);
    let mut count = 0usize;
    if p + 1 < b.len() && at(p) == b':' && at(p + 1) == b':' {
        before = Some(0);
        p += 2;
    }
    loop {
        let mut x = h16(p);
        if x == p || x >= inner_end {
            break;
        }
        count += 1;
        if at(x) == b':' {
            before = Some(count);
            count = 0;
            x += 1;
        }
        p = x;
    }
    let before = match before {
        Some(n) => {
            after = Some(count);
            n
        }
        None => count,
    };
    let ipv4 = (0..4).map(|i| p + i).take_while(|&z| z < inner_end && !matches!(at(z), b'a'..=b'f' | b'A'..=b'F')).any(|z| at(z) == b'.');
    if ipv4 {
        match after {
            None if before != 6 => return Err("Malformed IPv6 address with IPv4 part [case 1]".into()),
            Some(after) if before + after > 4 => return Err("Malformed IPv6 address with IPv4 part [case 2]".into()),
            _ => {}
        }
        for i in 0..4 {
            let digits = (0..3).find(|&d| p + d >= b.len() || !at(p + d).is_ascii_digit()).unwrap_or(3);
            if digits == 0 {
                return Err("Bad IPv4 address (no digits)".into());
            }
            if digits == 3 && std::str::from_utf8(&b[p..p + 3]).ok().and_then(|v| v.parse::<u32>().ok()).is_some_and(|v| v > 255) {
                return Err("IPv4 number out of range 0-255.".into());
            }
            p += digits;
            if i != 3 {
                if at(p) != b'.' {
                    return Err("Bad IPv4 address (dot not found after 3 digits)".into());
                }
                p += 1;
            }
        }
    } else {
        match after {
            None if before != 7 => return Err("Malformed IPv6 address [case 1]".into()),
            Some(0) if before > 6 => return Err("Malformed IPv6 address [case 2]".into()),
            Some(after) if after != 0 && before + after > 5 => return Err("Malformed IPv6 address [case 3]".into()),
            _ => {}
        }
        p = hex4(p);
    }
    // A zone: "%25" and an identifier.
    if p < inner_end && at(p) == b'%' {
        if p + 3 >= inner_end {
            return Err("Bad IPv6 zone id".into());
        }
        if at(p + 1) != b'2' || at(p + 2) != b'5' {
            return Err("Bad IPv6 zone id (must be '%25...'".into());
        }
        p += 3;
        while p < inner_end {
            let c = at(p) as char;
            if !unreserved(c) {
                if c != '%' {
                    return Err("Bad character in IPv6 zone id".into());
                }
                if !(hex(at(p + 1)) && hex(at(p + 2))) {
                    return Err("Bad %-encoded character".into());
                }
            }
            p += 1;
        }
    }
    if p != inner_end {
        return Err("Bad end of IPv6X address".into());
    }
    Ok(())
}

/// Why the reference's Jena does not take `iri` for an IRI or a relative
/// reference, if it does not: its parser walks RFC 3986's grammar, widened to
/// RFC 3987's characters, and stops at the first character the grammar has no
/// place for - a space, `<>"{}|^` and the backtick, a backslash, a control
/// character, a `%` that starts no escape, a second `#`.
///
/// What follows from a refusal is the caller's: a Turtle parser warns and
/// keeps the IRI as it was written, unresolved; an RDF/XML parser gives the
/// document up.
pub fn jena_syntax_error(iri: &str) -> Option<String> {
    let mut w = Walk { s: iri, at: 0 };
    // scheme = ALPHA *( ALPHA / DIGIT / "+" / "-" / "." ), and a colon after it.
    let scheme = iri.find(':').filter(|&colon| colon > 0 && is_scheme(&iri[..colon]));
    let walked = (|| {
        match scheme {
            Some(colon) => w.at = colon + 1,
            None if iri.starts_with(':') => return Err("A URI without a scheme can't start with a ':'".to_owned()),
            None => {}
        }
        if iri[w.at..].starts_with("//") {
            w.at += 2;
            w.authority()?;
        }
        w.path(scheme.is_some())?;
        let mut label = "path";
        if w.peek() == Some('?') {
            w.at += 1;
            label = "query";
            w.trailer(true)?;
        }
        if w.peek() == Some('#') {
            w.at += 1;
            label = "fragment";
            w.trailer(false)?;
        }
        match w.peek() {
            None => Ok(()),
            Some(c) => Err(format!("Bad character in {label} component: {c}(U+{:04X})", c as u32)),
        }
    })();
    walked.err()
}

/// The IRI the reference's parsers make of `reference` when they are lenient
/// about it (Jena's `ParserProfileStd.createURI`): resolved against `base` as
/// [`resolve_jena`] resolves - but left as it was written, unresolved, when
/// it holds a space, when it is not an IRI by [`jena_syntax_error`], or when
/// it is one of Jena's `local:` names. Jena warns of the first two and goes on.
pub fn resolve_lenient(base: &str, reference: &str) -> String {
    if reference.starts_with("local:") || reference.contains(' ') || jena_syntax_error(reference).is_some() {
        return reference.to_owned();
    }
    resolve_jena(base, reference)
}

/// `reference` resolved against `base` where the reference's parsers are not
/// lenient (Jena's `IRIx.resolve`, as its RDF/XML parser calls it): what is
/// not an IRI by [`jena_syntax_error`] is an error, whose message this gives.
pub fn resolve_checked(base: &str, reference: &str) -> std::result::Result<String, String> {
    match jena_syntax_error(reference) {
        Some(why) => Err(format!("<{reference}> : {why}")),
        None => Ok(resolve_jena(base, reference)),
    }
}

/// The host no document lives on, under which relative references are parsed (SPEC §9.2).
pub const SENTINEL_PREFIX: &str = "http://beakgraph.invalid/";
/// How many directory levels deep the sentinel base lies, so that `../` survives resolution.
pub const SENTINEL_DEPTH: usize = 32;

/// The directory of the sentinel base: the prefix and `d/` thirty-two times.
pub fn sentinel_dir() -> String {
    format!("{SENTINEL_PREFIX}{}", "d/".repeat(SENTINEL_DEPTH))
}

/// The base a single document is parsed against: a leaf, `%00`, that no
/// sibling can be named, in the sentinel directory.
pub fn sentinel_base() -> String {
    format!("{}%00", sentinel_dir())
}

/// The form an IRI is stored in (SPEC §9.2): `None` for any IRI that was not
/// resolved against the sentinel base - it is stored as it is - and for one
/// that was, the reference it came from: `""`, `"#f"`, `"sib.png"`,
/// `"../t.png"`, `"/LICENSE"`.
pub fn storage_form(iri: &str) -> Option<String> {
    let from_root = &iri[iri.strip_prefix(SENTINEL_PREFIX).map(|_| SENTINEL_PREFIX.len() - 1)?..];
    if !from_root.starts_with("/d/") {
        // Directly under the sentinel's root: a path-absolute reference, or one that climbed past its depth.
        return Some(from_root.to_owned());
    }
    relativize(&sentinel_base(), iri)
}

/// Where an IRI's authority ends: at the first `/`, `?` or `#` after `://`.
fn authority_end(iri: &str) -> Option<usize> {
    let scheme = iri.find("://").filter(|&i| i > 0)?;
    Some(iri[scheme + 3..].find(['/', '?', '#']).map_or(iri.len(), |i| scheme + 3 + i))
}

/// (path, `?query`, `#fragment`) of what follows the authority; an empty path is `/`.
fn split_path(rest: &str) -> (&str, &str, &str) {
    let (rest, fragment) = rest.find('#').map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
    let (rest, query) = rest.find('?').map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
    (if rest.is_empty() { "/" } else { rest }, query, fragment)
}

/// The reference that resolves to `iri` against `base`, with `../` for as
/// many levels as it takes. `None` when the two do not share scheme and authority.
pub fn relativize(base: &str, iri: &str) -> Option<String> {
    let (b_end, t_end) = (authority_end(base)?, authority_end(iri)?);
    if b_end != t_end || base[..b_end] != iri[..t_end] {
        return None;
    }
    let (b_path, b_query, _) = split_path(&base[b_end..]);
    let (t_path, t_query, t_fragment) = split_path(&iri[t_end..]);
    if t_path == b_path {
        if !t_query.is_empty() {
            return Some(format!("{t_query}{t_fragment}"));
        }
        if b_query.is_empty() {
            return Some(t_fragment.to_owned());
        }
    }
    let segments = |path: &'_ str| -> Vec<String> { path.strip_prefix('/').unwrap_or(path).split('/').map(str::to_owned).collect() };
    let mut base_dir = segments(b_path);
    base_dir.pop(); // the base's leaf
    let target = segments(t_path);
    // The target's leaf never matches a directory.
    let max = base_dir.len().min(target.len() - 1);
    let shared = (0..max).take_while(|&i| base_dir[i] == target[i]).count();
    let ups = base_dir.len() - shared;
    let rest = target[shared..].join("/");
    let mut out = String::new();
    if ups == 0 {
        let first = target.get(shared).map_or("", String::as_str);
        if rest.is_empty() || first.is_empty() || first.contains(':') {
            out.push_str("./");
        }
    } else {
        out.push_str(&"../".repeat(ups));
    }
    Some(format!("{out}{rest}{t_query}{t_fragment}"))
}

/// The path-absolute reference (`/a/b?q#f`) for `iri` when it shares
/// `base`'s scheme and authority: the form a source's `</a/b>` is stored in.
pub fn path_absolute_form(base: &str, iri: &str) -> Option<String> {
    let (b_end, t_end) = (authority_end(base)?, authority_end(iri)?);
    if b_end != t_end || base[..b_end] != iri[..t_end] {
        return None;
    }
    let rest = &iri[t_end..];
    Some(if rest.starts_with('/') { rest.to_owned() } else { format!("/{rest}") })
}

/// Jena's own relativization (`IRIx.relativize`, `AlgResolveIRI.relativize`):
/// a child path, one level up (`../x`), or else the path-absolute form; none
/// for a base with a query. Older writers stored relative references in this
/// form, so a lookup tries it too.
pub fn jena_relativize(base: &str, iri: &str) -> Option<String> {
    let (b, t) = (parts(base), parts(iri));
    b.scheme?;
    if b.query.is_some() || t.scheme.is_none() || t.authority.is_none() || t.scheme != b.scheme || t.authority != b.authority {
        return None;
    }
    let mut out = jena_relative_path(b.path, t.path).unwrap_or_else(|| t.path.to_owned());
    if let Some(q) = t.query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = t.fragment {
        out.push('#');
        out.push_str(f);
    }
    Some(out)
}

/// `AlgResolveIRI.relativePath` with parent paths: `""` for the same path, a
/// child path, `../x` or `..`-led paths one level up; `None` otherwise.
fn jena_relative_path(base: &str, target: &str) -> Option<String> {
    if base == target {
        return Some(String::new());
    }
    let prefix = &base[..=base.rfind('/')?];
    let ends_in_slash = target.ends_with('/');
    if let Some(child) = target.strip_prefix(prefix) {
        if ends_in_slash && child.is_empty() {
            return Some(".".to_owned());
        }
        // A first segment with a ':' would read as a scheme.
        return Some(match (child.find(':'), child.find('/')) {
            (Some(colon), slash) if slash.is_none_or(|s| colon < s) => format!("./{child}"),
            _ => child.to_owned(),
        });
    }
    // Java's String.split: trailing empty strings are dropped.
    let split = |s: &'_ str| -> Vec<String> {
        let mut v: Vec<String> = s.split('/').map(str::to_owned).collect();
        while v.last().is_some_and(String::is_empty) {
            v.pop();
        }
        v
    };
    let (base_segs, target_segs) = (split(prefix), split(target));
    if base_segs.len() == 2 {
        // The base is one segment deep: ".." would be "/".
        return None;
    }
    let n = base_segs.len().min(target_segs.len());
    let j = (0..n).take_while(|&i| base_segs[i] == target_segs[i]).count();
    if j == target_segs.len() && j == base_segs.len() && !ends_in_slash {
        return Some(format!("../{}", target_segs[target_segs.len() - 1]));
    }
    if j + 1 == base_segs.len() {
        if j == target_segs.len() {
            return ends_in_slash.then(|| "..".to_owned());
        }
        let mut out = String::from("..");
        for segment in &target_segs[j..] {
            out.push('/');
            out.push_str(segment);
        }
        if ends_in_slash {
            out.push('/');
        }
        return Some(out);
    }
    None
}

/// The relative references a store may hold for `absolute` when it is served
/// from `base`, most likely first: the textual form ([`relativize`], what this
/// writer and the reference's store), Jena's form ([`jena_relativize`], what
/// older writers stored), and the path-absolute form ([`path_absolute_form`],
/// what a source's `</x>` is stored as). Each at most once.
pub fn storage_candidates(base: &str, absolute: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(3);
    for candidate in [relativize(base, absolute), jena_relativize(base, absolute), path_absolute_form(base, absolute)].into_iter().flatten()
    {
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_candidates_of_a_served_store() {
        let base = "http://example.org/base/doc";
        let c = |iri: &str| storage_candidates(base, iri);
        assert_eq!(c("http://example.org/base/doc"), ["", "/base/doc"]);
        assert_eq!(c("http://example.org/base/doc#f"), ["#f", "/base/doc#f"]);
        assert_eq!(c("http://example.org/base/sib.png"), ["sib.png", "/base/sib.png"]);
        assert_eq!(c("http://example.org/up"), ["../up", "/up"]);
        assert_eq!(c("http://example.org/base/a:b"), ["./a:b", "/base/a:b"]);
        // A directory: Jena writes "." and "..", the textual form "./" and "../".
        assert_eq!(c("http://example.org/base/"), ["./", ".", "/base/"]);
        assert_eq!(c("http://example.org/"), ["../", "/"]);
        assert!(c("http://other.org/base/doc").is_empty());
        assert!(c("urn:x:y").is_empty());
        // Two levels up: Jena gives up and writes the path-absolute form.
        let deep = "http://example.org/a/b/doc";
        assert_eq!(storage_candidates(deep, "http://example.org/x"), ["../../x", "/x"]);
        assert_eq!(jena_relativize(deep, "http://example.org/a/x"), Some("../x".to_owned()));
        assert_eq!(jena_relativize(deep, "http://example.org/x"), Some("/x".to_owned()));
        assert_eq!(jena_relativize("http://example.org/a?q", "http://example.org/x"), None);
        // Each resolves back to the IRI it was made from.
        for iri in ["http://example.org/base/doc", "http://example.org/base/sib.png", "http://example.org/up", "http://example.org/base/"] {
            for candidate in c(iri) {
                assert_eq!(resolve_jena(base, &candidate), iri, "{candidate}");
            }
        }
    }

    #[test]
    fn rfc_3986_normal_examples() {
        let base = "http://a/b/c/d;p?q";
        for (reference, expected) in [
            ("g:h", "g:h"),
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("g#s", "http://a/b/c/g#s"),
            ("g?y#s", "http://a/b/c/g?y#s"),
            (";x", "http://a/b/c/;x"),
            ("g;x", "http://a/b/c/g;x"),
            ("g;x?y#s", "http://a/b/c/g;x?y#s"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("./", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../..", "http://a/"),
            ("../../", "http://a/"),
            ("../../g", "http://a/g"),
        ] {
            assert_eq!(resolve(base, reference), expected, "{reference}");
        }
    }

    #[test]
    fn rfc_3986_abnormal_examples() {
        let base = "http://a/b/c/d;p?q";
        for (reference, expected) in [
            ("../../../g", "http://a/g"),
            ("../../../../g", "http://a/g"),
            ("/./g", "http://a/g"),
            ("/../g", "http://a/g"),
            ("g.", "http://a/b/c/g."),
            (".g", "http://a/b/c/.g"),
            ("g..", "http://a/b/c/g.."),
            ("..g", "http://a/b/c/..g"),
            ("./../g", "http://a/b/g"),
            ("./g/.", "http://a/b/c/g/"),
            ("g/./h", "http://a/b/c/g/h"),
            ("g/../h", "http://a/b/c/h"),
            ("g;x=1/./y", "http://a/b/c/g;x=1/y"),
            ("g;x=1/../y", "http://a/b/c/y"),
            ("g?y/./x", "http://a/b/c/g?y/./x"),
            ("g?y/../x", "http://a/b/c/g?y/../x"),
            ("g#s/./x", "http://a/b/c/g#s/./x"),
            ("g#s/../x", "http://a/b/c/g#s/../x"),
        ] {
            assert_eq!(resolve(base, reference), expected, "{reference}");
        }
    }

    #[test]
    fn the_references_a_store_keeps() {
        // What the reference's export resolves a store's relative forms to.
        let base = "http://example.org/base/dir/doc.trig";
        for (stored, expected) in [
            ("", "http://example.org/base/dir/doc.trig"),
            ("#frag", "http://example.org/base/dir/doc.trig#frag"),
            ("?q=1", "http://example.org/base/dir/doc.trig?q=1"),
            ("sib.png", "http://example.org/base/dir/sib.png"),
            ("sub/x", "http://example.org/base/dir/sub/x"),
            ("../up.png", "http://example.org/base/up.png"),
            ("../../upup", "http://example.org/upup"),
            ("/abs", "http://example.org/abs"),
            ("http://ex/a", "http://ex/a"),
            ("urn:x-arq:DefaultGraph", "urn:x-arq:DefaultGraph"),
        ] {
            assert_eq!(resolve(base, stored), expected, "{stored:?}");
        }
        assert_eq!(resolve("http://host", "x"), "http://host/x");
    }

    #[test]
    fn the_sentinel_base_gives_references_back() {
        // SPEC §9.2: what a source wrote, parsed against the sentinel base and stored.
        let base = sentinel_base();
        for reference in
            ["", "#f", "?q", "?q#f", "sib.png", "sub/x", "sub/", "../t.png", "../../x", "/LICENSE", "/a/b?x=1", "./a:b", "a/b/c.d#e"]
        {
            let resolved = resolve_jena(&base, reference);
            assert!(resolved.starts_with(SENTINEL_PREFIX), "{reference:?} resolves to {resolved}");
            assert_eq!(storage_form(&resolved).as_deref(), Some(reference), "{reference:?}");
        }
        // More than 32 levels up collapses onto the root, and is stored path-absolute.
        let far = format!("{}x", "../".repeat(40));
        assert_eq!(storage_form(&resolve_jena(&base, &far)).as_deref(), Some("/x"));
        // What was not relative is not touched.
        assert_eq!(storage_form("http://example.org/a"), None);
        assert_eq!(storage_form("urn:x-arq:DefaultGraph"), None);
        // A merged document's own references are relative to the merge root (SPEC §9.2, "Merged stores").
        let doc = format!("{}a/x.ttl", sentinel_dir());
        assert_eq!(storage_form(&resolve_jena(&doc, "")).as_deref(), Some("a/x.ttl"));
        assert_eq!(storage_form(&resolve_jena(&doc, "img.png")).as_deref(), Some("a/img.png"));
        assert_eq!(storage_form(&resolve_jena(&doc, "../shared.png")).as_deref(), Some("shared.png"));
        assert_eq!(storage_form(&resolve_jena(&doc, "#me")).as_deref(), Some("a/x.ttl#me"));
    }

    #[test]
    fn what_jena_takes_for_an_iri() {
        for good in [
            "",
            "a",
            "#frag",
            "?q",
            "http://example.org/a/b?x=1&y=/?#f/?",
            "http://example.org/caf\u{e9}/\u{4e2d}\u{6587}/\u{1F600}",
            "http://user@example.org:8080/",
            "http://example.org:/",
            "http://[2001:db8::1]:80/",
            "http://[v7.x:y]/",
            "http://[fe80::1%25eth0]/",
            "http://[1:2:3:4:5:6:7:8]/",
            "http://[::ffff:192.168.0.1]/",
            "http://[1:2:3:4:5:6:1.2.3.4]/",
            // Not an IPv6 address, and one to Jena: its second "::" forgets the first.
            "http://[2001:db8::1::2]/",
            "http://[1::2::3::4::5::6::7::8]/",
            "urn:a:b",
            "mailto:a@b",
            "a/b:c",
            "http://example.org/%41%e9",
            "http://example.org/?\u{e000}",
            "file:///c:/x",
            "//host/path",
        ] {
            assert_eq!(jena_syntax_error(good), None, "{good}");
        }
        for (bad, why) in [
            ("http://example.org/a b", "Space found in IRI"),
            ("http://example.org/a{b}", "Bad character in IRI path: '{' (U+007B)"),
            ("http://example.org/a|b", "Bad character in IRI path: '|' (U+007C)"),
            ("http://example.org/a\\b", "Bad character in IRI path: '\\' (U+005C)"),
            ("http://example.org/a[1]", "Bad character in IRI path: '[' (U+005B)"),
            ("http://example.org/\u{e000}", "Bad character in IRI path: '\u{e000}' (U+E000)"),
            ("http://example.org/\u{fffd}", "Bad character in IRI path: '\u{fffd}' (U+FFFD)"),
            ("http://example.org/%4", "Incomplete %-encoded character"),
            ("http://example.org/%zz", "Bad %-encoded character"),
            ("http://example.org/a#b#c", "Bad character in fragment component: #(U+0023)"),
            ("http://example.org/a?b^c", "Bad character in query component: ^(U+005E)"),
            ("http://example.org/a#\u{e000}", "Bad character in fragment component: \u{e000}(U+E000)"),
            ("http://a@b@c/", "Bad authority segment - multiple '@'"),
            ("http://host:80:80/", "Multiple ':' in host:port section"),
            ("http://host:8o/", "Bad port"),
            ("http://[::1/", "Bad IPv6 address - No closing ']'"),
            ("http://[1:2:3]/", "Malformed IPv6 address [case 1]"),
            ("http://[::1.2.3.999]/", "IPv4 number out of range 0-255."),
            ("http://[::1%eth0]/", "Bad %-encoded character"),
            ("http://[::1%41eth0]/", "Bad IPv6 zone id (must be '%25...'"),
            ("http://ho st/", "Space found in IRI"),
            (":a", "A URI without a scheme can't start with a ':'"),
            ("1a:b", "':' in initial segment of a scheme-less IRI"),
            ("a\u{7f}", "Bad character in IRI path: '\u{7f}' (U+007F)"),
        ] {
            assert_eq!(jena_syntax_error(bad).as_deref(), Some(why), "{bad}");
        }
    }

    #[test]
    fn what_is_not_an_iri_is_left_as_written() {
        let base = "http://example.org/dir/doc";
        assert_eq!(resolve_lenient(base, "../x"), "http://example.org/x");
        assert_eq!(resolve_lenient(base, "../x{y}"), "../x{y}");
        assert_eq!(resolve_lenient(base, "http://example.org/a/../b c"), "http://example.org/a/../b c");
        assert_eq!(resolve_lenient(base, "local:a/../b"), "local:a/../b");
        assert_eq!(resolve_checked(base, "#me").as_deref(), Ok("http://example.org/dir/doc#me"));
        assert_eq!(resolve_checked(base, "a b"), Err("<a b> : Space found in IRI".into()));
    }

    #[test]
    fn resolution_as_jena_does_it() {
        let base = "http://a/b/c/d;p?q";
        for (reference, expected) in [
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g"),
            ("?y", "http://a/b/c/d;p?y"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../../../g", "http://a/g"),
            ("g/../h", "http://a/b/c/h"),
            // Another scheme: taken whole, its dot segments removed all the same.
            ("urn:x:y", "urn:x:y"),
            ("https://h/a/../b", "https://h/b"),
            // The base's own scheme: resolved as if the reference had none.
            ("http://h/a/./b/../c", "http://h/a/c"),
            ("http:g", "http://a/b/c/g"),
        ] {
            assert_eq!(resolve_jena(base, reference), expected, "{reference}");
        }
        assert_eq!(remove_dot_segments_jena("/a//b/"), "/a//b/");
        assert_eq!(remove_dot_segments_jena("/a/b//"), "/a/b/");
        assert_eq!(remove_dot_segments_jena("/../a"), "/a");
        assert_eq!(remove_dot_segments_jena("a/.."), "");
        assert_eq!(remove_dot_segments_jena("/a/.."), "/");
        assert_eq!(remove_dot_segments_jena("//"), "//");
    }

    #[test]
    fn components() {
        let p = parts("http://a/b/c/d;p?q#f");
        assert_eq!((p.scheme, p.authority, p.path, p.query, p.fragment), (Some("http"), Some("a"), "/b/c/d;p", Some("q"), Some("f")));
        let p = parts("urn:x-arq:DefaultGraph");
        assert_eq!((p.scheme, p.authority, p.path), (Some("urn"), None, "x-arq:DefaultGraph"));
        let p = parts("sub/x:y");
        assert_eq!((p.scheme, p.path), (None, "sub/x:y"));
        assert_eq!(parts("").path, "");
    }
}
