//! Timing of the demuxer against the containers' own demuxers on the
//! same bytes: what reading through a playlist costs on top.
//!
//! `cargo bench --bench demux`
//!
//! The fixtures' segments are a few kilobytes, so they are measured
//! twice: as they are (the cost per segment shows), and joined into
//! segments of a realistic size (the cost per byte shows).

use std::collections::HashMap;
use std::hint::black_box;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use oxideav_core::{Demuxer, NullCodecResolver};
use oxideav_hls::{ByteRange, HlsDemuxer, HlsOptions};
use oxideav_mp4::FragmentDemuxer;
use oxideav_mpegts::demuxer::MpegTsDemuxer;

fn fixture(path: &str) -> Vec<u8> {
    let full = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(path);
    std::fs::read(full).expect("fixture")
}

/// Best of several rounds, as seconds.
fn best(rounds: u32, mut f: impl FnMut() -> usize) -> (f64, usize) {
    let mut least = f64::MAX;
    let mut packets = 0;
    for _ in 0..rounds {
        let t = Instant::now();
        packets = black_box(f());
        least = least.min(t.elapsed().as_secs_f64());
    }
    (least, packets)
}

fn report(label: &str, bytes: usize, (secs, packets): (f64, usize)) {
    println!(
        "{label:<46} {:>8.3} ms {:>8.1} MiB/s {:>8} packets",
        secs * 1e3,
        bytes as f64 / secs / (1 << 20) as f64,
        packets
    );
}

fn drain(d: &mut dyn Demuxer) -> usize {
    let mut n = 0;
    while let Ok(p) = d.next_packet() {
        black_box(&p);
        n += 1;
    }
    n
}

type Resources = Arc<HashMap<String, Vec<u8>>>;

fn hls(resources: &Resources, playlist: &str, threaded: bool) -> usize {
    let r = resources.clone();
    let fetch = move |uri: &str, _: Option<ByteRange>| -> oxideav_core::Result<Vec<u8>> {
        Ok(r[uri].clone())
    };
    let options = HlsOptions::new().with_threaded(threaded);
    let mut d = HlsDemuxer::open(playlist, fetch, options).expect("opens");
    drain(&mut d)
}

fn main() {
    let init = fixture("fmp4/init_low.mp4");
    let mp4: Vec<Vec<u8>> = (0..4)
        .map(|i| fixture(&format!("fmp4/low_{i}.m4s")))
        .collect();
    let ts: Vec<Vec<u8>> = (0..4).map(|i| fixture(&format!("ts/s{i}.ts"))).collect();

    for (what, join, count) in [("small", 1usize, 2000usize), ("large", 256, 40)] {
        // Segments: `join` fixture segments end to end, `count` of them.
        let mp4_segment: Vec<u8> = (0..join).flat_map(|i| mp4[i % 4].clone()).collect();
        let ts_segment: Vec<u8> = (0..join).flat_map(|i| ts[i % 4].clone()).collect();
        let mut resources = HashMap::new();
        resources.insert("mem:init.mp4".to_owned(), init.clone());
        resources.insert("mem:seg.m4s".to_owned(), mp4_segment.clone());
        resources.insert("mem:seg.ts".to_owned(), ts_segment.clone());
        let mut mp4_playlist = String::from(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n#EXT-X-MAP:URI=\"mem:init.mp4\"\n",
        );
        let mut ts_playlist = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:1\n");
        for _ in 0..count {
            mp4_playlist.push_str("#EXTINF:1,\nmem:seg.m4s\n");
            ts_playlist.push_str("#EXTINF:1,\nmem:seg.ts\n");
        }
        mp4_playlist.push_str("#EXT-X-ENDLIST\n");
        ts_playlist.push_str("#EXT-X-ENDLIST\n");
        resources.insert("mem:mp4.m3u8".to_owned(), mp4_playlist.into_bytes());
        resources.insert("mem:ts.m3u8".to_owned(), ts_playlist.into_bytes());
        let resources: Resources = Arc::new(resources);

        let mp4_bytes = mp4_segment.len() * count;
        let ts_bytes = ts_segment.len() * count;
        println!(
            "-- {what}: {count} segments of {} (fMP4) / {} (TS) bytes",
            mp4_segment.len(),
            ts_segment.len()
        );

        report(
            "fMP4  FragmentDemuxer, segment by segment",
            mp4_bytes,
            best(10, || {
                let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
                let mut n = 0;
                for _ in 0..count {
                    d.push_segment(&mp4_segment).unwrap();
                    while let Ok(Some(p)) = d.poll_packet() {
                        black_box(&p);
                        n += 1;
                    }
                }
                n
            }),
        );
        report(
            "fMP4  HlsDemuxer",
            mp4_bytes,
            best(10, || hls(&resources, "mem:mp4.m3u8", false)),
        );
        report(
            "fMP4  HlsDemuxer, fetching on a worker",
            mp4_bytes,
            best(10, || hls(&resources, "mem:mp4.m3u8", true)),
        );
        report(
            "TS    MpegTsDemuxer, one per segment",
            ts_bytes,
            best(10, || {
                let mut n = 0;
                for _ in 0..count {
                    let mut d =
                        MpegTsDemuxer::new(Box::new(Cursor::new(ts_segment.clone()))).unwrap();
                    n += drain(&mut d);
                }
                n
            }),
        );
        report(
            "TS    HlsDemuxer",
            ts_bytes,
            best(10, || hls(&resources, "mem:ts.m3u8", false)),
        );
    }
}
