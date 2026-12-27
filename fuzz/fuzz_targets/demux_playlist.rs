#![no_main]

//! Fuzz harness for the demuxer's own logic: scheduling, byte ranges,
//! keys, discontinuities, live reloads, variant and rendition choice,
//! seeking — everything a playlist can steer.
//!
//! The input is a playlist. The fetcher serves it at
//! `mem://f/in.m3u8`, and real media under one-letter names in the
//! same directory, so a mutated playlist can point at segments that
//! exist:
//!
//! | name | resource |
//! |---|---|
//! | `i`, `a`..`d` | fMP4 init section and four video segments |
//! | `j`, `e`..`h` | the same in a second rendition |
//! | `u`, `v` | an audio init section and segment |
//! | `w`..`z` | four transport stream segments |
//! | `k` | a 16-byte key |
//! | `m`, `n`, `o` | Media Playlists (fMP4 video, audio, transport stream) |
//!
//! Byte ranges are served as asked when they lie inside the resource.
//! Time is a clock that only moves when the demuxer sleeps, so a live
//! playlist (which never changes here) runs into the stall timeout at
//! once.
//!
//! The contract: no panic, no hang, whatever the playlist says. Every
//! call returns a packet, the end, or an error.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use oxideav_core::Demuxer;
use oxideav_hls::{ByteRange, Clock, HlsDemuxer, HlsOptions};

macro_rules! fx {
    ($path:literal) => {
        include_bytes!(concat!("../../tests/fixtures/", $path)).as_slice()
    };
}

const MEDIA_MP4: &[u8] = b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MAP:URI=\"i\"\n\
    #EXTINF:1,\na\n#EXTINF:1,\nb\n#EXTINF:1,\nc\n#EXTINF:1,\nd\n#EXT-X-ENDLIST\n";
const MEDIA_AUDIO: &[u8] =
    b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MAP:URI=\"u\"\n#EXTINF:1.02,\nv\n#EXT-X-ENDLIST\n";
const MEDIA_TS: &[u8] = b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n\
    #EXTINF:1,\nw\n#EXTINF:1,\nx\n#EXT-X-DISCONTINUITY\n#EXTINF:1,\ny\n#EXTINF:1,\nz\n#EXT-X-ENDLIST\n";

fn resource(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "i" => fx!("fmp4/init_low.mp4"),
        "a" => fx!("fmp4/low_0.m4s"),
        "b" => fx!("fmp4/low_1.m4s"),
        "c" => fx!("fmp4/low_2.m4s"),
        "d" => fx!("fmp4/low_3.m4s"),
        "j" => fx!("fmp4/init_high.mp4"),
        "e" => fx!("fmp4/high_0.m4s"),
        "f" => fx!("fmp4/high_1.m4s"),
        "g" => fx!("fmp4/high_2.m4s"),
        "h" => fx!("fmp4/high_3.m4s"),
        "u" => fx!("fmp4/init_audio.mp4"),
        "v" => fx!("fmp4/audio_0.m4s"),
        "w" => fx!("ts/s0.ts"),
        "x" => fx!("ts/s1.ts"),
        "y" => fx!("ts/s2.ts"),
        "z" => fx!("ts/s3.ts"),
        "k" => fx!("aes/key.bin"),
        "m" => MEDIA_MP4,
        "n" => MEDIA_AUDIO,
        "o" => MEDIA_TS,
        _ => return None,
    })
}

/// Moves only when slept on.
#[derive(Default)]
struct SkippingClock(Mutex<Duration>);

impl Clock for SkippingClock {
    fn now(&self) -> Duration {
        *self.0.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        let mut now = self.0.lock().unwrap();
        *now = now.saturating_add(duration);
    }
}

const BASE: &str = "mem://f/";

fuzz_target!(|data: &[u8]| {
    let playlist = data.to_vec();
    let fetch = move |uri: &str, range: Option<ByteRange>| -> oxideav_core::Result<Vec<u8>> {
        let name = uri.strip_prefix(BASE).unwrap_or("");
        let bytes: &[u8] = if name == "in.m3u8" {
            &playlist
        } else {
            resource(name).ok_or_else(|| oxideav_core::Error::other("no such resource"))?
        };
        match range {
            None => Ok(bytes.to_vec()),
            Some(r) => usize::try_from(r.offset)
                .ok()
                .zip(usize::try_from(r.end()).ok())
                .and_then(|(start, end)| bytes.get(start..end))
                .map(<[u8]>::to_vec)
                .ok_or_else(|| oxideav_core::Error::other("range outside the resource")),
        }
    };
    // The first byte picks a configuration.
    let mode = data.first().copied().unwrap_or(0);
    let options = HlsOptions::new()
        .with_clock(Arc::new(SkippingClock::default()))
        .with_live_stall_timeout(Duration::from_secs(4))
        .with_adaptive(mode & 1 != 0)
        .with_read_ahead_segments(usize::from(mode >> 1 & 3))
        .with_block_on_live(mode & 8 == 0)
        .with_honor_start(mode & 16 != 0)
        .with_languages(vec!["en".into()]);
    let options = if mode & 32 != 0 {
        options.with_decodable(Some(vec!["h264".into(), "aac".into()]))
    } else {
        options
    };
    let Ok(mut hls) = HlsDemuxer::open(&format!("{BASE}in.m3u8"), fetch, options) else {
        return;
    };
    assert!(!hls.streams().is_empty());
    let _ = hls.duration_micros();
    let mut errors = 0;
    for n in 0..4000 {
        if n == 40 {
            // A seek into the middle, then back before the start.
            let _ = hls.seek_to(0, i64::from(mode) * 997);
        }
        if n == 80 {
            let _ = hls.seek_to((hls.streams().len() - 1) as u32, -1);
            let _ = hls.set_variant(Some(usize::from(mode & 3)));
        }
        if n % 7 == 0 {
            let _ = hls.prefetch();
        }
        match hls.read_packet() {
            Ok(Some(p)) => assert!((p.stream_index as usize) < hls.streams().len()),
            Ok(None) => break,
            // An error is about one segment or one reload; a playlist
            // of nothing but bad segments has at most as many errors
            // as it has lines.
            Err(_) => {
                errors += 1;
                if errors > 64 {
                    break;
                }
            }
        }
    }
    let _ = hls.stats();
    let _ = hls.throughput();
});
