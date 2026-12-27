//! The `hls` container in `oxideav-core`'s registry: a probe for
//! `#EXTM3U`, the `.m3u8` extension, and a demuxer factory.

use std::io::Read;

use oxideav_core::{
    CodecResolver, ContainerRegistry, Demuxer, Error, ProbeData, ProbeScore, ReadSeek, Result,
    RuntimeContext,
};

use crate::demux::HlsDemuxer;
use crate::fetch;

/// The name the demuxer is registered under.
pub const CONTAINER_NAME: &str = "hls";

/// A playlist larger than this is not read through the registry
/// (the parser's own default bound).
const MAX_PLAYLIST_BYTES: u64 = 8 << 20;

/// `#EXTM3U` on the first line (RFC 8216 §4.3.1.1). Certain when an
/// `#EXT-X-` tag follows; a bare `#EXTM3U` is also how a plain M3U
/// list of files starts, so that alone scores low unless the name
/// ends in `.m3u8`.
pub fn probe(p: &ProbeData) -> ProbeScore {
    let buf = p.buf.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(p.buf);
    let Some(rest) = buf.strip_prefix(b"#EXTM3U") else {
        return 0;
    };
    if !matches!(rest.first(), None | Some(b'\r' | b'\n' | b' ' | b'\t')) {
        return 0;
    }
    let hls_tag = rest.windows(8).any(|w| w == b"\n#EXT-X-");
    let m3u8 = p.ext.is_some_and(|e| e.eq_ignore_ascii_case("m3u8"));
    match (hls_tag, m3u8) {
        (true, _) => 100,
        (false, true) => 75,
        (false, false) => 30,
    }
}

/// Open a playlist the registry read. The URI of the playlist is the
/// one [`with_playlist_uri`](crate::with_playlist_uri) announced on
/// this thread, or the one a source driver noted with
/// [`note_opened_uri`](crate::note_opened_uri) (without either, only
/// a playlist of absolute URIs can be read, and a live one cannot be
/// reloaded); segments are fetched with
/// the fetcher installed by
/// [`set_default_fetch`](crate::set_default_fetch), else with the
/// drivers bundled in `oxideav-source` (`source` feature). The
/// demuxer's options are those of
/// [`set_default_options`](crate::set_default_options).
pub fn open(mut input: Box<dyn ReadSeek>, codecs: &dyn CodecResolver) -> Result<Box<dyn Demuxer>> {
    let mut text = Vec::new();
    input
        .by_ref()
        .take(MAX_PLAYLIST_BYTES + 1)
        .read_to_end(&mut text)?;
    if text.len() as u64 > MAX_PLAYLIST_BYTES {
        return Err(Error::resource_exhausted("HLS: playlist larger than 8 MiB"));
    }
    let (uri, base) = fetch::playlist_location();
    let Some(fetcher) = fetch::default_fetch() else {
        return Err(Error::unsupported(
            "HLS: no fetcher installed (oxideav_hls::set_default_fetch) and the `source` feature is off",
        ));
    };
    let options = fetch::default_options();
    let demuxer = HlsDemuxer::from_located_playlist(&text, &uri, &base, fetcher, options, codecs)?;
    Ok(Box::new(demuxer))
}

/// Install the `hls` demuxer, its probe and the `.m3u8` extension.
pub fn register_containers(reg: &mut ContainerRegistry) {
    reg.register_demuxer(CONTAINER_NAME, open);
    reg.register_extension("m3u8", CONTAINER_NAME);
    reg.register_probe(CONTAINER_NAME, probe);
}

/// Install the HLS container into a [`RuntimeContext`]: the uniform
/// entry point every oxideav crate has.
pub fn register(ctx: &mut RuntimeContext) {
    register_containers(&mut ctx.containers);
}

oxideav_core::register!("hls", register);

#[cfg(test)]
mod tests {
    use super::*;

    fn score(buf: &[u8], ext: Option<&str>) -> ProbeScore {
        probe(&ProbeData { buf, ext })
    }

    #[test]
    fn probe_scores() {
        assert_eq!(score(b"#EXTM3U\n#EXT-X-VERSION:3\n", None), 100);
        assert_eq!(
            score(b"#EXTM3U\r\n#EXT-X-TARGETDURATION:4\r\n", Some("txt")),
            100
        );
        assert_eq!(
            score(
                b"\xEF\xBB\xBF#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n",
                None
            ),
            100
        );
        assert_eq!(score(b"#EXTM3U\n#EXTINF:3,\na.ts\n", Some("M3U8")), 75);
        assert_eq!(
            score(
                b"#EXTM3U\n#EXTINF:123,Artist - Title\nsong.mp3\n",
                Some("m3u")
            ),
            30
        );
        assert_eq!(score(b"#EXTM3U", None), 30);
        assert_eq!(score(b"#EXTM3U8\n", Some("m3u8")), 0);
        assert_eq!(score(b"#EXTINF:3,\n", Some("m3u8")), 0);
        assert_eq!(score(b"", Some("m3u8")), 0);
        assert_eq!(score(&[0, 0, 0, 0x18, b'f', b't', b'y', b'p'], None), 0);
    }

    #[test]
    fn registers_name_extension_and_probe() {
        let mut ctx = RuntimeContext::new();
        register(&mut ctx);
        assert!(ctx.containers.demuxer_names().any(|n| n == "hls"));
        assert_eq!(ctx.containers.container_for_extension("M3U8"), Some("hls"));
        let mut input = std::io::Cursor::new(b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n".to_vec());
        assert_eq!(ctx.containers.probe_input(&mut input, None).unwrap(), "hls");
    }
}
