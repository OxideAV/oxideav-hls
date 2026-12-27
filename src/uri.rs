//! Reference resolution (RFC 3986 §5) for the URIs a playlist holds.
//!
//! "Any relative URI is considered to be relative to the URI of the
//! Playlist that contains it" (RFC 8216 §4.1). [`resolve`] is the
//! §5.2.2 transform with §5.2.3 `merge` and §5.2.4
//! `remove_dot_segments`, recomposed per §5.3.
//!
//! One extension beyond the RFC: the base may be a plain file path
//! (`dir/master.m3u8`, `/srv/hls/master.m3u8`, `C:\hls\master.m3u8`,
//! `\\server\share\master.m3u8`) instead of an absolute URI, because
//! that is how a local playlist is usually named. The result is then a
//! path too, in the notation of the base, and a relative base stays
//! relative. What a path looks like depends on the system it is for
//! ([`PathStyle`]): [`resolve`] reads the base as the host does,
//! [`resolve_for`] as it is told. The tests hold all 42 examples of
//! §5.4.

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

/// How file paths are written on a system: what separates the names,
/// and what a path may start with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PathStyle {
    /// `/` separates; `\` is a character like any other.
    Posix,
    /// `\` and `/` both separate, and a path may start with a drive
    /// (`C:`), a server and share (`\\server\share`) or a verbatim or
    /// device prefix (`\\?\`, `\\.\`).
    Windows,
}

impl PathStyle {
    /// The style of the system this was compiled for.
    pub const HOST: PathStyle = if cfg!(windows) {
        PathStyle::Windows
    } else {
        PathStyle::Posix
    };
}

/// The length of what a Windows path starts with before its first
/// directory: `C:`, `//server/share`, `//?/C:`, `//?/UNC/server/share`,
/// `//./name`. `path` has `/` for every separator.
fn windows_prefix_len(path: &str) -> usize {
    let drive = |s: &str| {
        let b = s.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    };
    // The end, in `s`, of its first `n` names.
    let names = |s: &str, n: usize| s.match_indices('/').nth(n - 1).map_or(s.len(), |(i, _)| i);
    if let Some(rest) = path
        .strip_prefix("//?/")
        .or_else(|| path.strip_prefix("//./"))
    {
        let unc = rest
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("UNC/"));
        4 + if unc {
            4 + names(&rest[4..], 2)
        } else if drive(rest) {
            2
        } else {
            names(rest, 1)
        }
    } else if let Some(rest) = path.strip_prefix("//") {
        2 + names(rest, 2)
    } else if drive(path) {
        2
    } else {
        0
    }
}

/// Resolve the scheme-less reference `r` against a base that is a file
/// path. Nothing in a path is a query or a fragment, and any character
/// may be part of a name.
fn resolve_in_path(base: &str, r: &Parts<'_>, style: PathStyle) -> String {
    let mut out = String::with_capacity(base.len() + r.path.len() + 1);
    if r.authority.is_some() {
        // A network-path reference names its own place.
        recompose(
            &mut out,
            None,
            r.authority,
            &remove_dot_segments(r.path),
            r.query,
            r.fragment,
            false,
            "",
        );
        return out;
    }
    let windows = style == PathStyle::Windows;
    // On Windows the two separators mean the same; the result is
    // written with the one the base uses.
    let backslashes = windows && base.contains('\\');
    let slashed;
    let base = if backslashes {
        slashed = base.replace('\\', "/");
        slashed.as_str()
    } else {
        base
    };
    let (prefix, base_path) = base.split_at(if windows { windows_prefix_len(base) } else { 0 });
    let path = if r.path.is_empty() {
        base_path.to_owned()
    } else if r.path.starts_with('/') {
        remove_dot_segments(r.path)
    } else {
        let merged = match base_path.rfind('/') {
            Some(i) => format!("{}{}", &base_path[..=i], r.path),
            // Straight after a server and share, or a verbatim prefix,
            // is the root; after a drive letter alone (`C:a.m3u8`) is
            // that drive's current directory.
            None if prefix.len() > 2 => format!("/{}", r.path),
            None => r.path.to_owned(),
        };
        if merged.starts_with('/') {
            remove_dot_segments(&merged)
        } else {
            // A relative base keeps the `..` it cannot cancel.
            normalize_relative(&merged)
        }
    };
    out.push_str(prefix);
    out.push_str(&path);
    if backslashes {
        out = out.replace('/', "\\");
    }
    if let Some(q) = r.query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = r.fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// Resolve `reference` against `base` (RFC 3986 §5.2.2).
///
/// `base` is the URI the playlist was loaded from, or a file path of
/// the host ([`resolve_for`] with [`PathStyle::HOST`]). A reference
/// that has a scheme is returned as it is (with its dot segments
/// removed).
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
    resolve_for(PathStyle::HOST, base, reference)
}

/// [`resolve`], with a base that is a file path read as a path of
/// `style` whatever the host is. A base that has a scheme is a URI and
/// resolves the same under every style; one letter before a colon is a
/// drive, not a scheme.
///
/// ```
/// use oxideav_hls::uri::{PathStyle, resolve_for};
///
/// let windows = |base, r| resolve_for(PathStyle::Windows, base, r).unwrap();
/// assert_eq!(windows(r"C:\hls\master.m3u8", "v1/seg0.ts"), r"C:\hls\v1\seg0.ts");
/// assert_eq!(windows(r"\\nas\media\hls\stream", "../key.bin"), r"\\nas\media\key.bin");
/// assert_eq!(windows("C:/hls/master.m3u8", "seg0.ts"), "C:/hls/seg0.ts");
/// // Elsewhere a backslash is part of a name.
/// let posix = |base, r| resolve_for(PathStyle::Posix, base, r).unwrap();
/// assert_eq!(posix(r"/srv/a\b/master.m3u8", "seg0.ts"), r"/srv/a\b/seg0.ts");
/// ```
pub fn resolve_for(style: PathStyle, base: &str, reference: &str) -> Result<String, UriError> {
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
    if scheme_of(base, true).is_none() {
        return Ok(resolve_in_path(base, &r, style));
    }
    check(base)?;
    let b = split(base, false);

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
                remove_dot_segments(&merge(&b, r.path))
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

    /// The same under both styles: nothing here is written the
    /// Windows way.
    #[test]
    fn file_paths_as_base() {
        for style in [PathStyle::Posix, PathStyle::Windows] {
            for (base, r, want) in [
                ("/srv/hls/m.m3u8", "a/0.ts", "/srv/hls/a/0.ts"),
                ("/srv/hls/m.m3u8", "../k", "/srv/k"),
                ("/srv/hls/m.m3u8", "../../../k", "/k"),
                ("/srv/hls/m.m3u8", "", "/srv/hls/m.m3u8"),
                ("/srv/hls/m.m3u8", "0.ts?t=1#f", "/srv/hls/0.ts?t=1#f"),
                ("m.m3u8", "0.ts", "0.ts"),
                // A playlist whose name has no extension.
                ("/tmp/probe-1736/stream", "s0.ts", "/tmp/probe-1736/s0.ts"),
                ("stream", "s0.ts", "s0.ts"),
                ("d/m.m3u8", "../0.ts", "0.ts"),
                ("d/m.m3u8", "../../0.ts", "../0.ts"),
                ("../d/m.m3u8", "0.ts", "../d/0.ts"),
                ("./d/m.m3u8", "0.ts", "d/0.ts"),
                ("d/m.m3u8", "/abs/0.ts", "/abs/0.ts"),
                ("d/m.m3u8", "//cdn/a/../0.ts", "//cdn/0.ts"),
                // Names a URI could not hold as they are.
                ("/My Media/a #1/m.m3u8", "0.ts", "/My Media/a #1/0.ts"),
                ("/srv/what?/m.m3u8", "0.ts", "/srv/what?/0.ts"),
                ("d/x:y/m.m3u8", "0.ts", "d/x:y/0.ts"),
            ] {
                assert_eq!(
                    resolve_for(style, base, r).unwrap(),
                    want,
                    "{style:?}: {r:?} in {base:?}"
                );
            }
        }
        // The host's own style is what `resolve` uses.
        assert_eq!(resolve("/srv/hls/m.m3u8", "0.ts").unwrap(), "/srv/hls/0.ts");
        assert_eq!(
            resolve("/srv/hls/m.m3u8", "0.ts"),
            resolve_for(PathStyle::HOST, "/srv/hls/m.m3u8", "0.ts")
        );
    }

    /// A `file:` URI is a URI under every style.
    #[test]
    fn file_uris_as_base() {
        for style in [PathStyle::Posix, PathStyle::Windows] {
            for (base, r, want) in [
                ("file:///srv/hls/m.m3u8", "0.ts", "file:///srv/hls/0.ts"),
                ("file:///C:/dir/a.m3u8", "s0.ts", "file:///C:/dir/s0.ts"),
                ("file:///C:/dir/a.m3u8", "../k.bin", "file:///C:/k.bin"),
                ("file:///C:/dir/stream", "v/s0.ts", "file:///C:/dir/v/s0.ts"),
                ("file://nas/media/a.m3u8", "s0.ts", "file://nas/media/s0.ts"),
                (
                    "FILE:///C:/My%20Media/a.m3u8",
                    "s0.ts",
                    "FILE:///C:/My%20Media/s0.ts",
                ),
            ] {
                assert_eq!(
                    resolve_for(style, base, r).unwrap(),
                    want,
                    "{style:?}: {r:?} in {base:?}"
                );
            }
        }
    }

    #[test]
    fn windows_paths_as_base() {
        for (base, r, want) in [
            // Drive and backslashes: the result is written the same way.
            (r"C:\dir\a.m3u8", "s0.ts", r"C:\dir\s0.ts"),
            (r"C:\dir\a.m3u8", "v1/s0.ts", r"C:\dir\v1\s0.ts"),
            (r"C:\dir\a.m3u8", "../k.bin", r"C:\k.bin"),
            (r"C:\dir\a.m3u8", "../../../k.bin", r"C:\k.bin"),
            (r"C:\dir\a.m3u8", "/abs/s0.ts", r"C:\abs\s0.ts"),
            (r"C:\dir\a.m3u8", "", r"C:\dir\a.m3u8"),
            (r"C:\dir\a.m3u8", "s0.ts?t=1", r"C:\dir\s0.ts?t=1"),
            (r"C:\a.m3u8", "s0.ts", r"C:\s0.ts"),
            // A short name, a name with no extension, a name with a space.
            (
                r"C:\Users\RUNNER~1\AppData\Local\Temp\oxideav-hls-probe-1736\stream",
                "s0.ts",
                r"C:\Users\RUNNER~1\AppData\Local\Temp\oxideav-hls-probe-1736\s0.ts",
            ),
            (
                r"C:\Program Files\hls\stream",
                "s0.ts",
                r"C:\Program Files\hls\s0.ts",
            ),
            // Forward slashes stay forward slashes.
            ("C:/dir/a.m3u8", "s0.ts", "C:/dir/s0.ts"),
            ("C:/dir/a.m3u8", "/abs/s0.ts", "C:/abs/s0.ts"),
            ("C:/dir/a.m3u8", "../../k.bin", "C:/k.bin"),
            // Mixed, as joining a relative name with `/` to a path gives.
            (
                r"D:\a\repo\tests/fixtures/ts/media.m3u8",
                "s0.ts",
                r"D:\a\repo\tests\fixtures\ts\s0.ts",
            ),
            // Relative to the drive's current directory.
            ("C:a.m3u8", "s0.ts", "C:s0.ts"),
            (r"C:d\a.m3u8", "../../s0.ts", r"C:..\s0.ts"),
            // Server and share.
            (r"\\server\share\a.m3u8", "s0.ts", r"\\server\share\s0.ts"),
            (
                r"\\server\share\dir\a.m3u8",
                "../../../k",
                r"\\server\share\k",
            ),
            (r"\\server\share\dir\a.m3u8", "/k", r"\\server\share\k"),
            (r"\\server\share", "s0.ts", r"\\server\share\s0.ts"),
            (
                "//server/share/dir/a.m3u8",
                "s0.ts",
                "//server/share/dir/s0.ts",
            ),
            // Verbatim and device paths keep what they start with.
            (r"\\?\C:\dir\a.m3u8", "s0.ts", r"\\?\C:\dir\s0.ts"),
            (r"\\?\C:\dir\a.m3u8", "../../../s0.ts", r"\\?\C:\s0.ts"),
            (
                r"\\?\UNC\server\share\d\a.m3u8",
                "../s0.ts",
                r"\\?\UNC\server\share\s0.ts",
            ),
            (
                r"\\?\Volume{1b3a}\d\a.m3u8",
                "/s0.ts",
                r"\\?\Volume{1b3a}\s0.ts",
            ),
            (r"\\.\pipe\a", "b", r"\\.\pipe\b"),
            // Relative.
            (r"dir\a.m3u8", "s0.ts", r"dir\s0.ts"),
            (r"dir\sub\a.m3u8", "../s0.ts", r"dir\s0.ts"),
            (r"..\dir\a.m3u8", "../../s0.ts", r"..\..\s0.ts"),
            (r".\a.m3u8", "s0.ts", "s0.ts"),
            (r"\dir\a.m3u8", "s0.ts", r"\dir\s0.ts"),
            ("stream", "s0.ts", "s0.ts"),
        ] {
            assert_eq!(
                resolve_for(PathStyle::Windows, base, r).unwrap(),
                want,
                "{r:?} in {base:?}"
            );
        }
        // A reference that is a URI of its own needs none of it.
        assert_eq!(
            resolve_for(PathStyle::Windows, r"C:\dir\a.m3u8", "https://h/a/../s0.ts").unwrap(),
            "https://h/s0.ts"
        );
    }

    /// Where `\` is not a separator a Windows-looking name is one
    /// name, in the directory the playlist is in.
    #[test]
    fn backslashes_are_names_on_posix() {
        for (base, r, want) in [
            (r"C:\dir\a.m3u8", "s0.ts", "s0.ts"),
            (r"/srv/C:\dir\a.m3u8", "s0.ts", "/srv/s0.ts"),
            (r"/srv/a\b/m.m3u8", "s0.ts", r"/srv/a\b/s0.ts"),
            ("C:/media/m.m3u8", "0.ts", "C:/media/0.ts"),
            ("C:/media/m.m3u8", "/abs/0.ts", "/abs/0.ts"),
            ("//server/share/a.m3u8", "s0.ts", "//server/share/s0.ts"),
        ] {
            assert_eq!(
                resolve_for(PathStyle::Posix, base, r).unwrap(),
                want,
                "{r:?} in {base:?}"
            );
        }
    }

    #[test]
    fn windows_prefixes() {
        for (path, prefix) in [
            ("C:/a/b", "C:"),
            ("c:", "c:"),
            ("C:a", "C:"),
            ("//server/share/a", "//server/share"),
            ("//server/share", "//server/share"),
            ("//server", "//server"),
            ("//?/C:/a", "//?/C:"),
            ("//?/UNC/server/share/a", "//?/UNC/server/share"),
            ("//?/unc/server/share", "//?/unc/server/share"),
            ("//?/Volume{1}/a", "//?/Volume{1}"),
            ("//./pipe/a", "//./pipe"),
            ("/a/b", ""),
            ("a/b", ""),
            ("ab:/c", ""),
            ("", ""),
            ("é:/a", ""),
        ] {
            assert_eq!(&path[..windows_prefix_len(path)], prefix, "{path:?}");
        }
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
        assert_eq!(scheme(r"C:\Users\me\a.m3u8"), None);
        assert!(!is_absolute(r"C:\dir\a.m3u8") && !is_absolute(r"\\server\share\a"));
        assert_eq!(scheme("file:///C:/dir/a.m3u8").as_deref(), Some("file"));
        assert_eq!(scheme("dir/x:y"), None);
        assert!(is_absolute("mem://a"));
        assert!(!is_absolute("a/b.m3u8"));
    }
}
