//! IRIs as the reference's JSON-LD processor handles them.
//!
//! Titanium does its IRI work on `java.net.URI`, and takes that class's
//! answers as they come: what parses (RFC 2396, with Java's deviations) is an
//! IRI, what does not is none - and is then dropped, or stands for the base;
//! the parts of a relative reference are taken *decoded*, so that resolving
//! `a%20b` gives a path with a space in it, which is then no IRI at all and
//! loses its triple, while `caf%C3%A9` comes out as `café`. This module is
//! that class as far as Titanium uses it, and Titanium's resolver on top of
//! it; a store is the reference's only with both.

/// Java's `Character.isWhitespace`, of which `String.isBlank` and `strip` are made.
pub fn java_whitespace(c: char) -> bool {
    matches!(c,
        '\u{9}'..='\u{D}' | '\u{1C}'..='\u{20}' | '\u{1680}' | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200A}'
        | '\u{2028}' | '\u{2029}' | '\u{205F}' | '\u{3000}')
}

/// Java's `String.isBlank`.
pub fn is_blank(s: &str) -> bool {
    s.chars().all(java_whitespace)
}

/// Java's `String.strip`.
pub fn strip(s: &str) -> &str {
    s.trim_matches(java_whitespace)
}

/// Java's `Character.isSpaceChar` or `Character.isISOControl`: what
/// `java.net.URI` does not take among the characters beyond ASCII.
fn space_or_control(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{1F}' | '\u{7F}'..='\u{9F}' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}')
}

/// The character classes of `java.net.URI`, as the ASCII characters each takes
/// beside letters and digits. Every class but the scheme's also takes an
/// escape, `%XX`, and the characters beyond ASCII that are neither spaces nor
/// controls.
#[derive(Clone, Copy)]
enum Class {
    /// `uric`: reserved and unreserved.
    Uric,
    /// `pchar`, `;` and `/`.
    Path,
    /// A registry-based authority.
    RegName,
    /// Registry- or server-based: what the component constructors leave unquoted in an authority.
    Authority,
}

impl Class {
    fn punctuation(self) -> &'static str {
        match self {
            Class::Uric => "-_.!~*'();/?:@&=+$,[]",
            Class::Path => "-_.!~*'():@&=+$,;/",
            Class::RegName => "-_.!~*'()$,;:@&=+",
            Class::Authority => "-_.!~*'()$,;:@&=+[]",
        }
    }

    fn takes(self, c: char) -> bool {
        c.is_ascii_alphanumeric() || self.punctuation().contains(c)
    }

    /// Whether all of `s` is of this class. A `%` that starts no escape is not.
    fn all(self, s: &str) -> bool {
        let b = s.as_bytes();
        let mut i = 0;
        while let Some(c) = s[i..].chars().next() {
            if self.takes(c) || (c as u32 > 128 && !space_or_control(c)) {
                i += c.len_utf8();
            } else if c == '%' && b.len() >= i + 3 && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() {
                i += 3;
            } else {
                return false;
            }
        }
        true
    }

    /// `s` as a component constructor of `java.net.URI` quotes it: what the
    /// class does not take as `%XX` - a `%` among it, always.
    fn quote(self, s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            if c.is_ascii() {
                if self.takes(c) { out.push(c) } else { out.push_str(&format!("%{:02X}", c as u32)) }
            } else if space_or_control(c) {
                let mut utf8 = [0u8; 4];
                for byte in c.encode_utf8(&mut utf8).bytes() {
                    out.push_str(&format!("%{byte:02X}"));
                }
            } else {
                out.push(c);
            }
        }
        out
    }
}

/// `java.net.URI.decode`: each run of escapes as the UTF-8 it spells, with
/// U+FFFD where it spells none. With `brackets`, nothing is decoded between
/// `[` and `]`.
fn decode(s: &str, brackets: bool) -> String {
    if !s.contains('%') {
        return s.to_owned();
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut inside = false;
    let mut i = 0;
    while let Some(c) = s[i..].chars().next() {
        if c == '[' {
            inside = true;
        } else if inside && c == ']' {
            inside = false;
        }
        if c != '%' || (inside && brackets) {
            out.push(c);
            i += c.len_utf8();
            continue;
        }
        let mut bytes = Vec::new();
        while b.get(i) == Some(&b'%') {
            let byte = match b.get(i + 1..i + 3) {
                Some(&[high, low]) if high.is_ascii_hexdigit() && low.is_ascii_hexdigit() => {
                    ((high as char).to_digit(16).expect("a hex digit") * 16 + (low as char).to_digit(16).expect("a hex digit")) as u8
                }
                _ => break,
            };
            bytes.push(byte);
            i += 3;
        }
        if bytes.is_empty() {
            // Not an escape after all: only a string that did not come from a parse has one.
            out.push('%');
            i += 1;
        } else {
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    out
}

/// A URI as `java.net.URI` parses one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JavaUri {
    text: String,
    scheme: Option<String>,
    /// The scheme-specific part of an opaque URI, `mailto:a@b`.
    opaque: Option<String>,
    authority: Option<String>,
    /// `None` for an opaque URI.
    path: Option<String>,
    query: Option<String>,
    fragment: Option<String>,
}

impl JavaUri {
    /// `URI.create`: `None` where it throws.
    pub fn parse(s: &str) -> Option<JavaUri> {
        let mut uri = JavaUri { text: s.to_owned(), scheme: None, opaque: None, authority: None, path: None, query: None, fragment: None };
        // A colon before any of "/?#" ends a scheme.
        let colon = s.find(['/', '?', '#', ':']).filter(|&i| s.as_bytes()[i] == b':');
        let mut rest = s;
        let hierarchical = match colon {
            Some(0) => return None,
            Some(colon) => {
                let scheme = &s[..colon];
                if !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                    || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
                {
                    return None;
                }
                uri.scheme = Some(scheme.to_owned());
                rest = &s[colon + 1..];
                rest.starts_with('/')
            }
            None => true,
        };
        let (before_fragment, fragment) = match rest.split_once('#') {
            Some((before, fragment)) => (before, Some(fragment)),
            None => (rest, None),
        };
        if hierarchical {
            let (before_query, query) = match before_fragment.split_once('?') {
                Some((before, query)) => (before, Some(query)),
                None => (before_fragment, None),
            };
            let mut path = before_query;
            if let Some(after) = before_query.strip_prefix("//") {
                let end = after.find('/').unwrap_or(after.len());
                let authority = &after[..end];
                if !authority.is_empty() {
                    if !valid_authority(authority) {
                        return None;
                    }
                    uri.authority = Some(authority.to_owned());
                } else if after.is_empty() && query.is_none() && fragment.is_none() {
                    // "//" and nothing: an authority was expected.
                    return None;
                }
                path = &after[end..];
            }
            if !Class::Path.all(path) || !query.is_none_or(|q| Class::Uric.all(q)) {
                return None;
            }
            uri.path = Some(path.to_owned());
            uri.query = query.map(str::to_owned);
        } else {
            if before_fragment.is_empty() || !Class::Uric.all(before_fragment) {
                return None;
            }
            uri.opaque = Some(before_fragment.to_owned());
        }
        if !fragment.is_none_or(|f| Class::Uric.all(f)) {
            return None;
        }
        uri.fragment = fragment.map(str::to_owned);
        Some(uri)
    }

    /// `new URI(scheme, authority, path, query, fragment)`: the components
    /// quoted and put together, and the result parsed. `None` where it throws.
    pub fn from_components(
        scheme: Option<&str>,
        authority: Option<&str>,
        path: Option<&str>,
        query: Option<&str>,
        fragment: Option<&str>,
    ) -> Option<JavaUri> {
        let mut s = String::new();
        if let Some(scheme) = scheme {
            s.push_str(scheme);
            s.push(':');
        }
        if let Some(authority) = authority {
            s.push_str("//");
            // An IPv6 literal is left as it is; what follows it is quoted.
            match authority.find(']').filter(|_| authority.starts_with('[') && authority.contains(':')) {
                Some(end) => {
                    s.push_str(&authority[..=end]);
                    s.push_str(&Class::Authority.quote(&authority[end + 1..]));
                }
                None => s.push_str(&Class::Authority.quote(authority)),
            }
        }
        if let Some(path) = path {
            s.push_str(&Class::Path.quote(path));
        }
        if let Some(query) = query {
            s.push('?');
            s.push_str(&Class::Uric.quote(query));
        }
        if let Some(fragment) = fragment {
            s.push('#');
            s.push_str(&Class::Uric.quote(fragment));
        }
        // "Relative path in absolute URI"
        if scheme.is_some() && path.is_some_and(|p| !p.is_empty() && !p.starts_with('/')) {
            return None;
        }
        JavaUri::parse(&s)
    }

    /// `new URI(scheme, schemeSpecificPart, fragment)`.
    pub fn from_opaque(scheme: Option<&str>, part: &str, fragment: Option<&str>) -> Option<JavaUri> {
        let mut s = String::new();
        if let Some(scheme) = scheme {
            s.push_str(scheme);
            s.push(':');
        }
        match part.find(']').filter(|_| part.starts_with("//[") && part.contains(':')) {
            Some(end) => {
                s.push_str(&part[..=end]);
                s.push_str(&Class::Uric.quote(&part[end + 1..]));
            }
            None if part.starts_with("//[") => {}
            None => s.push_str(&Class::Uric.quote(part)),
        }
        if let Some(fragment) = fragment {
            s.push('#');
            s.push_str(&Class::Uric.quote(fragment));
        }
        JavaUri::parse(&s)
    }

    /// The URI as a string: what it was parsed from.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether it has a scheme.
    pub fn is_absolute(&self) -> bool {
        self.scheme.is_some()
    }

    /// The scheme.
    pub fn scheme(&self) -> Option<&str> {
        self.scheme.as_deref()
    }

    /// The authority, decoded.
    pub fn authority(&self) -> Option<String> {
        self.authority.as_deref().map(|a| decode(a, true))
    }

    /// The path, decoded; `None` for an opaque URI.
    pub fn path(&self) -> Option<String> {
        self.path.as_deref().map(|p| decode(p, false))
    }

    /// The query, decoded.
    pub fn query(&self) -> Option<String> {
        self.query.as_deref().map(|q| decode(q, false))
    }

    /// The fragment, decoded.
    pub fn fragment(&self) -> Option<String> {
        self.fragment.as_deref().map(|f| decode(f, false))
    }

    /// What stands between the scheme's colon and the fragment's `#`, decoded.
    pub fn scheme_specific_part(&self) -> String {
        let start = self.scheme.as_ref().map_or(0, |s| s.len() + 1);
        let end = self.text.len() - self.fragment.as_ref().map_or(0, |f| f.len() + 1);
        decode(&self.text[start..end], true)
    }
}

/// An authority `java.net.URI` takes: one of registry characters only, or a
/// server with an IPv6 literal for its host.
fn valid_authority(authority: &str) -> bool {
    if Class::RegName.all(authority) {
        return true;
    }
    if !authority.contains('[') {
        return false;
    }
    // [ userinfo "@" ] "[" IPv6address [ "%" scope ] "]" [ ":" port ]
    let host = match authority.rsplit_once('@') {
        Some((user, host)) if Class::RegName.all(user) && !user.contains('@') => host,
        Some(_) => return false,
        None => authority,
    };
    let Some((literal, after)) = host.strip_prefix('[').and_then(|h| h.split_once(']')) else {
        return false;
    };
    let address = literal.split_once('%').map_or(literal, |(address, _)| address);
    let port = match after.strip_prefix(':') {
        Some(port) => port.bytes().all(|d| d.is_ascii_digit()) && (port.is_empty() || port.parse::<i32>().is_ok()),
        None => after.is_empty(),
    };
    port && address.parse::<std::net::Ipv6Addr>().is_ok()
}

/// Whether a string looks like a keyword: `@` and letters.
pub fn keyword_form(s: &str) -> bool {
    // Java's Character.isAlphabetic, on UTF-16 units: a letter beyond the Basic Multilingual Plane is not one.
    s.len() >= 2 && s.starts_with('@') && s[1..].chars().all(|c| c.is_alphabetic() && (c as u32) < 0x10000)
}

/// Titanium's `UriUtils.create`: the string stripped, mended at its end - a
/// last `:` gets a `.` after it, a last bracket is dropped - and parsed.
/// `None` for an empty string and for what does not parse.
pub fn create(uri: &str) -> Option<JavaUri> {
    let stripped = strip(uri);
    if stripped.is_empty() {
        return None;
    }
    if stripped.ends_with(':') {
        JavaUri::parse(&format!("{stripped}."))
    } else if stripped.ends_with('[') || stripped.ends_with(']') {
        JavaUri::parse(&stripped[..stripped.len() - 1])
    } else {
        JavaUri::parse(stripped)
    }
}

/// Titanium's `UriUtils.isURI`.
pub fn is_uri(value: &str) -> bool {
    !is_blank(value) && !keyword_form(strip(value)) && create(strip(value)).is_some()
}

/// Titanium's `UriUtils.isAbsoluteUri` under its full validation: the string
/// parses, and has a scheme.
pub fn is_absolute(uri: &str) -> bool {
    // Java counts UTF-16 units: the least there is, is a letter, a colon and one more.
    uri.encode_utf16().count() >= 3 && JavaUri::parse(uri).is_some_and(|u| u.is_absolute())
}

/// Titanium's `UriUtils.endsWithGenDelim`.
pub fn ends_with_gen_delim(uri: &str) -> bool {
    uri.ends_with([':', '/', '?', '#', '[', ']', '@'])
}

/// The five components a reference resolves to against a base: scheme,
/// authority, path, query, fragment (Titanium's `resolveAsComponents`).
/// The components are the decoded ones.
fn resolve_components(base: &JavaUri, relative: &JavaUri) -> [Option<String>; 5] {
    let mut base_authority = base.authority();
    if base_authority.is_none() && base.scheme_specific_part().starts_with("///") {
        base_authority = Some(String::new());
    }
    // An opaque URI has no path: its scheme-specific part stands for one.
    let base_path = base.path().unwrap_or_else(|| base.scheme_specific_part());
    let path = relative.path().unwrap_or_else(|| relative.scheme_specific_part());
    let fragment = relative.fragment();
    if relative.scheme().is_some_and(|s| !is_blank(s)) {
        return [relative.scheme().map(str::to_owned), relative.authority(), Some(remove_dot_segments(&path)), relative.query(), fragment];
    }
    let scheme = base.scheme().map(str::to_owned);
    if relative.authority().is_some_and(|a| !is_blank(&a)) {
        return [scheme, relative.authority(), Some(remove_dot_segments(&path)), relative.query(), fragment];
    }
    if !is_blank(&path) {
        let merged = if path.starts_with('/') {
            remove_dot_segments(&path)
        } else if !is_blank(&base_path) {
            remove_dot_segments(&match base_path.rfind('/') {
                Some(slash) => format!("{}{path}", &base_path[..=slash]),
                None => path.clone(),
            })
        } else {
            format!("/{}", remove_dot_segments(&path))
        };
        return [scheme, base_authority, Some(merged), relative.query(), fragment];
    }
    [scheme, base_authority, Some(base_path), relative.query().or_else(|| base.query()), fragment]
}

/// Titanium's removal of dot segments: RFC 3986's, but for a path of white
/// space, which is done before it starts.
fn remove_dot_segments(path: &str) -> String {
    let mut input = path.to_owned();
    let mut output: Vec<String> = Vec::new();
    while !is_blank(&input) {
        if let Some(rest) = input.strip_prefix("../") {
            input = rest.to_owned();
        } else if let Some(rest) = input.strip_prefix("./") {
            input = rest.to_owned();
        } else if let Some(rest) = input.strip_prefix("/./") {
            input = format!("/{rest}");
        } else if input == "/." {
            input = "/".into();
        } else if let Some(rest) = input.strip_prefix("/../") {
            input = format!("/{rest}");
            output.pop();
        } else if input == "/.." {
            input = "/".into();
            output.pop();
        } else if input == ".." || input == "." {
            input.clear();
        } else {
            // Up to the next slash that is not the first character - which is a `char`, in Java.
            let first = input.chars().next().map_or(0, char::len_utf8);
            match input[first..].find('/') {
                Some(slash) => {
                    let rest = input.split_off(first + slash);
                    output.push(std::mem::replace(&mut input, rest));
                }
                None => output.push(std::mem::take(&mut input)),
            }
        }
    }
    output.concat()
}

fn recompose(components: &[Option<String>; 5]) -> String {
    let [scheme, authority, path, query, fragment] = components;
    let mut out = String::new();
    if let Some(scheme) = scheme {
        out.push_str(scheme);
        out.push(':');
    }
    if let Some(authority) = authority {
        out.push_str("//");
        out.push_str(authority);
    }
    if let Some(path) = path {
        out.push_str(path);
    }
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

/// Titanium's `UriResolver.resolve`: `relative` against `base`, as a string
/// put together from decoded parts. Without a base the reference is the
/// answer; a reference that does not parse resolves to the base itself.
pub fn resolve(base: Option<&JavaUri>, relative: &str) -> String {
    let Some(base) = base else {
        return relative.to_owned();
    };
    match create(relative) {
        Some(relative) => recompose(&resolve_components(base, &relative)),
        None => base.as_str().to_owned(),
    }
}

/// Titanium's `UriResolver.resolveAsUri`: as [`resolve`], but the result is
/// built by a component constructor of `java.net.URI`, which quotes it.
/// `Err` where that constructor throws, and Titanium with it.
pub fn resolve_as_uri(base: Option<&JavaUri>, relative: &str) -> Result<Option<JavaUri>, String> {
    if is_blank(relative) {
        return Ok(base.cloned());
    }
    let Some(base) = base else {
        return Ok(create(relative));
    };
    match create(relative) {
        Some(relative) => resolve_uri(base, &relative).map(Some),
        None => Ok(Some(base.clone())),
    }
}

/// [`resolve_as_uri`] for a reference that is a URI already.
pub fn resolve_uri(base: &JavaUri, relative: &JavaUri) -> Result<JavaUri, String> {
    let [scheme, authority, path, query, fragment] = resolve_components(base, relative);
    let path = path.unwrap_or_default();
    let uri = if scheme.is_some() && authority.is_none() {
        JavaUri::from_opaque(
            scheme.as_deref(),
            if path.trim_matches(|c: char| c <= ' ').is_empty() { "." } else { &path },
            fragment.as_deref(),
        )
    } else {
        JavaUri::from_components(scheme.as_deref(), authority.as_deref(), Some(&path), query.as_deref(), fragment.as_deref())
    };
    uri.ok_or_else(|| format!("the IRI <{}> resolved against <{}> is not one", relative.as_str(), base.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_java_takes_for_a_uri() {
        for good in [
            "http://example.org/a/b?q=1#f",
            "http://example.org",
            "http://example.org:8080/",
            "http://user@example.org/",
            "//host/path",
            "/path",
            "path/x",
            "?q",
            "#f",
            "",
            "mailto:a@b",
            "urn:a:b",
            "file:///c:/x",
            "http://example.org/caf\u{e9}/\u{4e2d}",
            "http://example.org/%41%e9",
            "http://example.org/a?b[c]#d[e]/?",
            "http://[::1]:80/",
            "a/b:c",
            "http:rel",
            "http://ex/a;b=c,d",
            "http://e_x/",
        ] {
            assert!(JavaUri::parse(good).is_some(), "{good}");
        }
        for bad in [
            "http://example.org/a b",
            "http://example.org/a{b}",
            "http://example.org/a|b",
            "http://example.org/a\\b",
            "http://example.org/a[1]",
            "http://example.org/%4",
            "http://example.org/%zz",
            "http://example.org/a#b#c",
            "http://example.org/a\"b",
            "http://example.org/a<b>",
            "http://example.org/a^b`c",
            "http://exa mple.org/",
            ":a",
            "1a:b",
            "a b:c",
            "urn:",
            "http:",
            "http://",
            "http://example.org/\u{a0}",
            "http://example.org/\u{3000}",
            "http://example.org/\u{85}",
            "http://[::1/",
        ] {
            assert!(JavaUri::parse(bad).is_none(), "{bad}");
        }
        let uri = JavaUri::parse("http://ex.org/a%20b/%C3%A9?q%3D#f%23").unwrap();
        assert_eq!(
            (uri.path().unwrap().as_str(), uri.query().unwrap().as_str(), uri.fragment().unwrap().as_str()),
            ("/a b/\u{e9}", "q=", "f#")
        );
        assert_eq!(JavaUri::parse("mailto:a@b#f").unwrap().scheme_specific_part(), "a@b");
        assert_eq!(JavaUri::parse("http://h/p?q#f").unwrap().scheme_specific_part(), "//h/p?q");
        assert!(JavaUri::parse("mailto:a@b").unwrap().path().is_none());
    }

    #[test]
    fn resolution_as_titanium_does_it() {
        let base = JavaUri::parse("http://a/b/c/d;p?q").unwrap();
        for (reference, resolved) in [
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("g#s", "http://a/b/c/g#s"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../../../g", "http://a/g"),
            ("g:h", "g:h"),
            ("http:g", "http:g"),
            // The parts are taken decoded: an escape does not survive resolution.
            ("a%20b", "http://a/b/c/a b"),
            ("caf%C3%A9", "http://a/b/c/caf\u{e9}"),
            // What is not a URI resolves to the base.
            ("a b", "http://a/b/c/d;p?q"),
            ("x{y}", "http://a/b/c/d;p?q"),
        ] {
            assert_eq!(resolve(Some(&base), reference), resolved, "{reference}");
        }
        assert_eq!(resolve(None, "x y"), "x y");
        assert_eq!(resolve_as_uri(Some(&base), "a%20b").unwrap().unwrap().as_str(), "http://a/b/c/a%20b");
        assert_eq!(resolve_as_uri(Some(&base), "x#f g").unwrap().unwrap().as_str(), "http://a/b/c/d;p?q");
        assert_eq!(resolve_as_uri(Some(&base), " ").unwrap().unwrap().as_str(), "http://a/b/c/d;p?q");
        assert!(is_absolute("a:b") && !is_absolute("a:") && !is_absolute("//a/b") && !is_absolute("http://a b/"));
        assert!(is_uri("a") && is_uri(" a ") && !is_uri("@type") && !is_uri(" ") && is_uri("a:") && !is_uri("a b"));
        assert!(keyword_form("@foo") && !keyword_form("@") && !keyword_form("@foo1") && !keyword_form("foo"));
    }
}
