//! The `CODECS` attribute: which codecs a variant needs.
//!
//! `CODECS` is a comma-separated list of RFC 6381 format identifiers
//! (`"avc1.4d401f,mp4a.40.2"`). Each is mapped to the codec id the
//! oxideav crates register their decoders under (`h264`, `aac`), so a
//! variant nothing can decode is skipped before anything is fetched.

/// What kind of media a `CODECS` entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CodecKind {
    /// A video sample format.
    Video,
    /// An audio sample format.
    Audio,
    /// A subtitle or caption format.
    Subtitle,
    /// Not a format this crate knows.
    Unknown,
}

/// One entry of a `CODECS` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Codec<'a> {
    /// The entry as written (`avc1.4d401f`).
    pub raw: &'a str,
    /// The oxideav codec id it names (`h264`); `None` for a format
    /// this crate has no id for.
    pub id: Option<&'static str>,
    /// The kind of media.
    pub kind: CodecKind,
}

/// MPEG-4 audio object types (`mp4a.40.<n>`) by the codec that decodes
/// them.
fn mpeg4_audio_object(aot: &str) -> Option<&'static str> {
    Some(match aot.parse::<u32>().ok()? {
        // AAC Main / LC / SSR / LTP, SBR (HE-AAC), scalable, ER
        // variants, PS (HE-AAC v2), xHE-AAC.
        1..=6 | 17 | 19..=23 | 29 | 39 | 42 => "aac",
        32 => "mp1",
        33 => "mp2",
        34 => "mp3",
        _ => return None,
    })
}

/// `mp4a.<oti>[.<aot>]`: the MPEG-4 object type indication, in hex.
fn mp4a(rest: &str) -> Option<&'static str> {
    let mut parts = rest.split('.');
    let oti = parts.next()?;
    match u32::from_str_radix(oti, 16).ok()? {
        0x40 => match parts.next() {
            Some(aot) => mpeg4_audio_object(aot),
            None => Some("aac"),
        },
        // MPEG-2 AAC Main / LC / SSR.
        0x66..=0x68 => Some("aac"),
        // MPEG-2 audio (part 3) and MPEG-1 audio: layer III in practice.
        0x69 | 0x6B => Some("mp3"),
        0xA5 => Some("ac3"),
        0xA6 => Some("eac3"),
        0xA9 => Some("dts"),
        _ => None,
    }
}

/// The codec one RFC 6381 format identifier names.
///
/// ```
/// use oxideav_hls::codecs::{codec, CodecKind};
///
/// assert_eq!(codec("avc1.4d401f").id, Some("h264"));
/// assert_eq!(codec("hvc1.2.4.L123.B0").id, Some("h265"));
/// assert_eq!(codec("av01.0.08M.08").id, Some("av1"));
/// assert_eq!(codec("mp4a.40.2").id, Some("aac"));
/// assert_eq!(codec("mp4a.40.34").id, Some("mp3"));
/// assert_eq!(codec("ec-3").kind, CodecKind::Audio);
/// assert_eq!(codec("zzzz.1").id, None);
/// ```
pub fn codec(entry: &str) -> Codec<'_> {
    let raw = entry.trim_matches([' ', '\t']);
    let (name, rest) = raw.split_once('.').unwrap_or((raw, ""));
    use CodecKind::{Audio, Subtitle, Video};
    let (id, kind) = match name {
        "avc1" | "avc2" | "avc3" | "avc4" => (Some("h264"), Video),
        // Dolby Vision over HEVC decodes as HEVC (its base layer).
        "hvc1" | "hev1" | "dvh1" | "dvhe" => (Some("h265"), Video),
        "vvc1" | "vvi1" => (Some("h266"), Video),
        "av01" | "dav1" => (Some("av1"), Video),
        "vp09" => (Some("vp9"), Video),
        "vp08" | "vp8" => (Some("vp8"), Video),
        "mp4v" => (
            match rest
                .split('.')
                .next()
                .and_then(|o| u32::from_str_radix(o, 16).ok())
            {
                Some(0x20) | None => Some("mpeg4video"),
                Some(0x60..=0x65) => Some("mpeg2video"),
                Some(0x6A) => Some("mpeg1video"),
                Some(0x6C) => Some("mjpeg"),
                _ => None,
            },
            Video,
        ),
        "mjpg" | "jpeg" => (Some("mjpeg"), Video),
        "mp4a" => (mp4a(rest), Audio),
        "ac-3" => (Some("ac3"), Audio),
        "ec-3" => (Some("eac3"), Audio),
        "ac-4" => (Some("ac4"), Audio),
        "opus" | "Opus" => (Some("opus"), Audio),
        "flac" | "fLaC" => (Some("flac"), Audio),
        "alac" => (Some("alac"), Audio),
        "vorbis" => (Some("vorbis"), Audio),
        "mp3" | ".mp3" => (Some("mp3"), Audio),
        "dtsc" | "dtsh" | "dtsl" | "dtse" | "dtsx" => (Some("dts"), Audio),
        "mlpa" => (Some("truehd"), Audio),
        "mha1" | "mhm1" => (None, Audio),
        "wvtt" => (Some("webvtt"), Subtitle),
        "stpp" => (Some("ttml"), Subtitle),
        "tx3g" => (Some("mov_text"), Subtitle),
        _ => (None, CodecKind::Unknown),
    };
    Codec { raw, id, kind }
}

/// Split a `CODECS` value into its entries.
pub fn parse_codecs(codecs: &str) -> Vec<Codec<'_>> {
    entries(codecs).collect()
}

pub(crate) fn entries(codecs: &str) -> impl Iterator<Item = Codec<'_>> {
    codecs
        .split(',')
        .map(|e| e.trim_matches([' ', '\t']))
        .filter(|e| !e.is_empty())
        .map(codec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping() {
        for (entry, id, kind) in [
            ("avc1.42e00a", Some("h264"), CodecKind::Video),
            ("avc3.640028", Some("h264"), CodecKind::Video),
            ("hvc1.1.6.L93.B0", Some("h265"), CodecKind::Video),
            ("hev1.1.6.L93.B0", Some("h265"), CodecKind::Video),
            ("dvh1.05.06", Some("h265"), CodecKind::Video),
            ("av01.0.04M.08", Some("av1"), CodecKind::Video),
            ("vp09.00.10.08", Some("vp9"), CodecKind::Video),
            ("vp08.00.10.08", Some("vp8"), CodecKind::Video),
            ("mp4v.20.9", Some("mpeg4video"), CodecKind::Video),
            ("mp4a.40.2", Some("aac"), CodecKind::Audio),
            ("mp4a.40.5", Some("aac"), CodecKind::Audio),
            ("mp4a.40.29", Some("aac"), CodecKind::Audio),
            ("mp4a.40.34", Some("mp3"), CodecKind::Audio),
            ("mp4a.40.33", Some("mp2"), CodecKind::Audio),
            ("mp4a.40", Some("aac"), CodecKind::Audio),
            ("mp4a.69", Some("mp3"), CodecKind::Audio),
            ("mp4a.6B", Some("mp3"), CodecKind::Audio),
            ("mp4a.a5", Some("ac3"), CodecKind::Audio),
            ("mp4a.A6", Some("eac3"), CodecKind::Audio),
            ("mp4a.40.999", None, CodecKind::Audio),
            ("mp4a", None, CodecKind::Audio),
            ("ac-3", Some("ac3"), CodecKind::Audio),
            ("ec-3", Some("eac3"), CodecKind::Audio),
            ("opus", Some("opus"), CodecKind::Audio),
            ("Opus", Some("opus"), CodecKind::Audio),
            ("fLaC", Some("flac"), CodecKind::Audio),
            ("flac", Some("flac"), CodecKind::Audio),
            ("alac", Some("alac"), CodecKind::Audio),
            ("wvtt", Some("webvtt"), CodecKind::Subtitle),
            ("stpp.ttml.im1t", Some("ttml"), CodecKind::Subtitle),
            ("xyzw", None, CodecKind::Unknown),
            ("", None, CodecKind::Unknown),
        ] {
            let c = codec(entry);
            assert_eq!((c.id, c.kind), (id, kind), "{entry:?}");
            assert_eq!(c.raw, entry);
        }
    }

    #[test]
    fn list() {
        let l = parse_codecs("mp4a.40.2, avc1.4d401e,,ec-3");
        assert_eq!(
            l.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![Some("aac"), Some("h264"), Some("eac3")]
        );
        assert_eq!(l[1].raw, "avc1.4d401e");
        assert!(parse_codecs("").is_empty());
    }
}
