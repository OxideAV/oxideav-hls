#![no_main]

//! Fuzz harness for what a segment's bytes can do to the demuxer: the
//! format sniffing, the ID3 tag and frame splitting of packed audio,
//! and the hand-over to the fragmented-MP4 and transport-stream
//! readers.
//!
//! The input is one Media Segment. It is played three ways: alone, as
//! the second segment after a real one of each container (so the
//! parser already has streams and state), and under an `EXT-X-MAP`
//! (the first byte decides whether the real init section or the input
//! itself is the map).
//!
//! The contract: no panic and no hang; every read returns a packet,
//! the end, or an error.

use libfuzzer_sys::fuzz_target;
use oxideav_hls::{ByteRange, HlsDemuxer, HlsOptions};

const INIT: &[u8] = include_bytes!("../../tests/fixtures/fmp4/init_low.mp4");
const MP4: &[u8] = include_bytes!("../../tests/fixtures/fmp4/low_0.m4s");
const TS: &[u8] = include_bytes!("../../tests/fixtures/ts/s0.ts");

const PLAYLISTS: [&str; 4] = [
    "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nfuzz\n#EXTINF:1,\nfuzz\n#EXT-X-ENDLIST\n",
    "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MAP:URI=\"init\"\n#EXTINF:1,\nmp4\n#EXTINF:1,\nfuzz\n\
     #EXT-X-DISCONTINUITY\n#EXTINF:1,\nfuzz\n#EXTINF:1,\nmp4\n#EXT-X-ENDLIST\n",
    "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nts\n#EXTINF:1,\nfuzz\n#EXTINF:1,\nts\n#EXT-X-ENDLIST\n",
    "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MAP:URI=\"fuzz\"\n#EXTINF:1,\nmp4\n#EXTINF:1,\nts\n#EXT-X-ENDLIST\n",
];

fuzz_target!(|data: &[u8]| {
    for playlist in PLAYLISTS {
        let segment = data.to_vec();
        let fetch = move |uri: &str, _: Option<ByteRange>| -> oxideav_core::Result<Vec<u8>> {
            Ok(match uri {
                "mem:init" => INIT.to_vec(),
                "mem:mp4" => MP4.to_vec(),
                "mem:ts" => TS.to_vec(),
                _ => segment.clone(),
            })
        };
        let Ok(mut hls) =
            HlsDemuxer::from_playlist(playlist.as_bytes(), "mem:p.m3u8", fetch, HlsOptions::new())
        else {
            continue;
        };
        let mut errors = 0;
        for _ in 0..100_000 {
            match hls.read_packet() {
                Ok(Some(p)) => {
                    use oxideav_core::Demuxer;
                    assert!((p.stream_index as usize) < hls.streams().len());
                }
                Ok(None) => break,
                Err(_) => {
                    errors += 1;
                    if errors > 16 {
                        break;
                    }
                }
            }
        }
    }
});
