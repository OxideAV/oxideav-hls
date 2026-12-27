//! Timing of the playlist parser and writer on a long Media Playlist.
//!
//! `cargo bench --no-default-features --bench playlist`

use std::fmt::Write;
use std::hint::black_box;
use std::time::Instant;

use oxideav_hls::Playlist;

fn long_playlist(segments: usize) -> String {
    let mut s = String::from(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:1000\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n",
    );
    for i in 0..segments {
        if i % 100 == 0 {
            let _ = writeln!(
                s,
                "#EXT-X-KEY:METHOD=AES-128,URI=\"https://keys.example.com/k{i}\",IV=0x{i:032X}"
            );
        }
        if i % 30 == 0 {
            let _ = writeln!(
                s,
                "#EXT-X-PROGRAM-DATE-TIME:2026-01-01T{:02}:{:02}:{:02}.000Z",
                i * 4 / 3600 % 24,
                i * 4 / 60 % 60,
                i * 4 % 60
            );
        }
        let _ = writeln!(s, "#EXTINF:4.004,\nvideo/1080p/segment-{i:08}.m4s");
    }
    s.push_str("#EXT-X-ENDLIST\n");
    s
}

fn time<T>(label: &str, bytes: usize, rounds: u32, mut f: impl FnMut() -> T) {
    // Best of several rounds: the least disturbed one.
    let mut best = f64::MAX;
    for _ in 0..rounds {
        let t = Instant::now();
        black_box(f());
        best = best.min(t.elapsed().as_secs_f64());
    }
    println!(
        "{label:<28} {:>9.3} ms  {:>8.1} MiB/s",
        best * 1e3,
        bytes as f64 / best / (1 << 20) as f64
    );
}

fn main() {
    for segments in [1_000usize, 43_200] {
        let text = long_playlist(segments);
        let parsed = Playlist::parse(&text).expect("parses");
        time(
            &format!("parse {segments} segments"),
            text.len(),
            20,
            || Playlist::parse(black_box(&text)).unwrap(),
        );
        time(
            &format!("write {segments} segments"),
            text.len(),
            20,
            || parsed.to_string(),
        );
        let media = parsed.as_media().unwrap();
        let total = media.duration();
        time(
            &format!("segment_at x1000 ({segments})"),
            text.len(),
            5,
            || {
                (0..1000u32)
                    .map(|i| media.segment_at(total * i / 1000).unwrap().0)
                    .sum::<usize>()
            },
        );
    }
}
