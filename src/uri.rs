//! Reference resolution (RFC 3986 §5) for the URIs a playlist holds.
//!
//! "Any relative URI is considered to be relative to the URI of the
//! Playlist that contains it" (RFC 8216 §4.1). [`resolve`] is the
//! §5.2.2 transform with §5.2.3 `merge` and §5.2.4
//! `remove_dot_segments`, recomposed per §5.3.
//!
//! One extension beyond the RFC: the base may be a plain file path
//! (`dir/master.m3u8`, `/srv/hls/master.m3u8`, `C:/hls/master.m3u8`)
//! instead of an absolute URI, because that is how a local playlist is
//! usually named. The result is then a path too, and a relative base
//! stays relative. The tests hold all 42 examples of §5.4.

use std::fmt;

/// Why a reference could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UriError {
    /// The reference (or the base) holds a character no URI may
    /// (a control character or a space).
    InvalidCharacter,
    /// The reference is relative and no base URI is known.
    NoBase,
}

impl fmt::Display for UriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UriError::InvalidCharacter => f.write_str("URI holds a control character or a space"),
            UriError::NoBase => f.write_str("relative URI and no base URI to resolve it against"),
        }
    }
}

impl std::error::Error for UriError {}

/// The five components of RFC 3986 §3, split as Appendix B splits
/// them. `None` is "undefined" (the delimiter was absent).
struct Parts<'a> {
    scheme: Option<&'a str>,
    authority: Option<&'a str>,
    path: &'a str,
    query: Option<&'a str>,
    fragment: Option<&'a str>,
}

/// `scheme = ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )` (§3.1).
/// With `drive_letters`, a single letter is taken as the drive of a
/// file path (`C:/media/a.m3u8`), not as a scheme.
fn scheme_of(s: &str, drive_letters: bool) -> Option<&str> {
    let colon = s.find(':')?;
    let scheme = &s[..colon];
    let mut bytes = scheme.bytes();
    let first = bytes.next()?;
    if !first.is_ascii_alphabetic() || (drive_letters && scheme.len() < 2) {
        return None;
    }
    bytes
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        .then_some(scheme)
}

fn split(s: &str, drive_letters: bool) -> Parts<'_> {
    let (rest, fragment) = match s.find('#') {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let (rest, query) = match rest.find('?') {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    let scheme = scheme_of(rest, drive_letters);
    let rest = match scheme {
        Some(sc) => &rest[sc.len() + 1..],
        None => rest,
    };
    let (authority, path) = match rest.strip_prefix("//") {
        Some(after) => {
            let end = after.find('/').unwrap_or(after.len());
            (Some(&after[..end]), &after[end..])
        }
        None => (None, rest),
    };
    Parts {
        scheme,
        authority,
        path,
        query,
        fragment,
    }
}

/// §5.2.4, for a path that is absolute or belongs to a URI.
fn remove_dot_segments(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let absolute = path.starts_with('/');
    let mut trailing_slash = false;
    for seg in path.split('/').skip(usize::from(absolute)) {
        trailing_slash = false;
        match seg {
            "." => trailing_slash = true,
            ".." => {
                out.pop();
                trailing_slash = true;
            }
            s => out.push(s),
        }
    }
    let mut s = String::with_capacity(path.len());
    if absolute {
        s.push('/');
    }
    s.push_str(&out.join("/"));
    if trailing_slash && !s.ends_with('/') {
        s.push('/');
    }
    s
}

/// Dot-segment removal for a relative file path: a `..` that has
/// nothing to cancel is kept, so the path stays relative to the same
/// directory.
fn normalize_relative(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "." => {}
            ".." => match out.last() {
                Some(&last) if last != ".." => {
                    out.pop();
                }
                _ => out.push(".."),
            },
            s => out.push(s),
        }
    }
    out.join("/")
}

/// §5.2.3: the reference's path in the directory of the base's.
fn merge(base: &Parts<'_>, reference_path: &str) -> String {
    if base.authority.is_some() && base.path.is_empty() {
        return format!("/{reference_path}");
    }
    match base.path.rfind('/') {
        Some(i) => format!("{}{}", &base.path[..=i], reference_path),
        None => reference_path.to_owned(),
    }
}

fn check(s: &str) -> Result<(), UriError> {
    if s.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return Err(UriError::InvalidCharacter);
    }
    Ok(())
}

/// Resolve `reference` against `base` (RFC 3986 §5.2.2).
///
/// `base` is the URI the playlist was loaded from, or a file path. A
/// reference that has a scheme is returned as it is (with its dot
/// segments removed).
///
/// ```
/// use oxideav_hls::uri::resolve;
///
/// let base = "https://example.com/hls/main/master.m3u8?token=1";
/// assert_eq!(resolve(base, "v1/seg0.m4s").unwrap(), "https://example.com/hls/main/v1/seg0.m4s");
/// assert_eq!(resolve(base, "../key.bin").unwrap(), "https://example.com/hls/key.bin");
/// assert_eq!(resolve(base, "/abs/x.ts?a=b").unwrap(), "https://example.com/abs/x.ts?a=b");
/// assert_eq!(resolve(base, "//cdn.example.net/x.ts").unwrap(), "https://cdn.example.net/x.ts");
/// assert_eq!(resolve("media/a.m3u8", "seg1.ts").unwrap(), "media/seg1.ts");
/// ```
pub fn resolve(base: &str, reference: &str) -> Result<String, UriError> {
    check(reference)?;
    let r = split(reference, false);
    if r.scheme.is_some() {
        // A URI of its own: nothing of the base is used.
        let mut out = String::with_capacity(reference.len());
        recompose(
            &mut out,
            r.scheme,
            r.authority,
            &remove_dot_segments(r.path),
            r.query,
            r.fragment,
            // An opaque path (`data:…`, `urn:…`) has no segments to clean.
            r.authority.is_none() && !r.path.starts_with('/'),
            r.path,
        );
        return Ok(out);
    }
    if base.is_empty() {
        return Err(UriError::NoBase);
    }
    check(base)?;
    // The base may be a file path, drive letter and all.
    let b = split(base, true);
    // A base that is a bare relative file path keeps `..` it cannot cancel.
    let plain_relative = b.scheme.is_none() && b.authority.is_none() && !b.path.starts_with('/');
    let clean = |p: &str| {
        if plain_relative && !p.starts_with('/') {
            normalize_relative(p)
        } else {
            remove_dot_segments(p)
        }
    };

    let (authority, path, query);
    if r.authority.is_some() {
        authority = r.authority;
        path = remove_dot_segments(r.path);
        query = r.query;
    } else {
        authority = b.authority;
        if r.path.is_empty() {
            path = b.path.to_owned();
            query = r.query.or(b.query);
        } else {
            path = if r.path.starts_with('/') {
                remove_dot_segments(r.path)
            } else {
                clean(&merge(&b, r.path))
            };
            query = r.query;
        }
    }
    let mut out = String::with_capacity(base.len() + reference.len());
    recompose(
        &mut out, b.scheme, authority, &path, query, r.fragment, false, "",
    );
    Ok(out)
}

/// §5.3. `opaque` writes `raw_path` untouched instead of `path`.
#[allow(clippy::too_many_arguments)]
fn recompose(
    out: &mut String,
    scheme: Option<&str>,
    authority: Option<&str>,
    path: &str,
    query: Option<&str>,
    fragment: Option<&str>,
    opaque: bool,
    raw_path: &str,
) {
    if let Some(s) = scheme {
        out.push_str(s);
        out.push(':');
    }
    if let Some(a) = authority {
        out.push_str("//");
        out.push_str(a);
    }
    out.push_str(if opaque { raw_path } else { path });
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
}

/// The scheme of `uri`, ASCII-lowercased, when it has one. A single
/// letter before the colon is read as the drive letter of a file path,
/// not as a scheme.
pub fn scheme(uri: &str) -> Option<String> {
    scheme_of(uri, true).map(str::to_ascii_lowercase)
}

/// `true` when `uri` stands on its own (has a scheme) and needs no base.
pub fn is_absolute(uri: &str) -> bool {
    scheme_of(uri, true).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "http://a/b/c/d;p?q";

    /// RFC 3986 §5.4.1.
    #[test]
    fn normal_examples() {
        for (r, want) in [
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
            assert_eq!(resolve(BASE, r).unwrap(), want, "reference {r:?}");
        }
    }

    /// RFC 3986 §5.4.2.
    #[test]
    fn abnormal_examples() {
        for (r, want) in [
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
            // "for strict parsers"
            ("http:g", "http:g"),
        ] {
            assert_eq!(resolve(BASE, r).unwrap(), want, "reference {r:?}");
        }
    }

    #[test]
    fn empty_base_path_with_authority() {
        assert_eq!(resolve("http://h", "a.ts").unwrap(), "http://h/a.ts");
    }

    #[test]
    fn file_paths_as_base() {
        assert_eq!(
            resolve("/srv/hls/m.m3u8", "a/0.ts").unwrap(),
            "/srv/hls/a/0.ts"
        );
        assert_eq!(resolve("/srv/hls/m.m3u8", "../k").unwrap(), "/srv/k");
        assert_eq!(resolve("m.m3u8", "0.ts").unwrap(), "0.ts");
        assert_eq!(resolve("d/m.m3u8", "../0.ts").unwrap(), "0.ts");
        assert_eq!(resolve("d/m.m3u8", "../../0.ts").unwrap(), "../0.ts");
        assert_eq!(resolve("../d/m.m3u8", "0.ts").unwrap(), "../d/0.ts");
        assert_eq!(resolve("d/m.m3u8", "/abs/0.ts").unwrap(), "/abs/0.ts");
        assert_eq!(
            resolve("file:///srv/hls/m.m3u8", "0.ts").unwrap(),
            "file:///srv/hls/0.ts"
        );
        assert_eq!(resolve("C:/media/m.m3u8", "0.ts").unwrap(), "C:/media/0.ts");
    }

    #[test]
    fn absolute_references_ignore_the_base() {
        assert_eq!(
            resolve("", "https://h/a/../b.ts").unwrap(),
            "https://h/b.ts"
        );
        assert_eq!(
            resolve(BASE, "data:text/plain;base64,AAAA").unwrap(),
            "data:text/plain;base64,AAAA"
        );
        assert_eq!(resolve(BASE, "skd://key/../id").unwrap(), "skd://key/id");
    }

    #[test]
    fn errors() {
        assert_eq!(resolve("", "a.ts"), Err(UriError::NoBase));
        assert_eq!(resolve(BASE, "a b.ts"), Err(UriError::InvalidCharacter));
        assert_eq!(resolve(BASE, "a\n.ts"), Err(UriError::InvalidCharacter));
        assert_eq!(
            resolve("http://h/a b/", "x"),
            Err(UriError::InvalidCharacter)
        );
    }

    #[test]
    fn scheme_detection() {
        assert_eq!(scheme("HTTPS://x/y").as_deref(), Some("https"));
        assert_eq!(scheme("c:/x"), None);
        assert_eq!(scheme("dir/x:y"), None);
        assert!(is_absolute("mem://a"));
        assert!(!is_absolute("a/b.m3u8"));
    }
}
