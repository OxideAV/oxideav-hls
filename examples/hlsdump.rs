//! Print the streams and packets of an HLS presentation on disk.
//!
//! `cargo run --example hlsdump -- path/to/master.m3u8 [--packets]`
//!
//! Segments are read through the drivers bundled in `oxideav-source`
//! (files; no network). One line per packet with `--packets`:
//! `stream,pts,dts,duration,size,K|_`.

use oxideav_core::Demuxer;
use oxideav_hls::{BundledFetch, HlsDemuxer, HlsOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: hlsdump <playlist.m3u8> [--packets]");
        std::process::exit(2);
    };
    let packets = args.any(|a| a == "--packets");
    let mut hls = HlsDemuxer::open(&path, BundledFetch, HlsOptions::new())?;
    if let Some(variant) = hls.variant() {
        let v = &hls.multivariant().expect("a variant of something").variants[variant];
        eprintln!("variant {variant}: {} bit/s, {}", v.bandwidth, v.uri);
    }
    if let Some(r) = hls.audio_rendition() {
        eprintln!("audio rendition: {} ({:?})", r.name, r.language);
    }
    for s in hls.streams() {
        eprintln!(
            "stream {}: {:?} {} time base {}/{} duration {:?}",
            s.index,
            s.params.media_type,
            s.params.codec_id.as_str(),
            s.time_base.0.num,
            s.time_base.0.den,
            s.duration
        );
    }
    eprintln!(
        "duration: {:?} us, live: {}",
        hls.duration_micros(),
        hls.is_live()
    );
    let mut count = vec![0u64; hls.streams().len()];
    while let Some(p) = hls.read_packet()? {
        count[p.stream_index as usize] += 1;
        if packets {
            println!(
                "{},{},{},{},{},{}",
                p.stream_index,
                p.pts.unwrap_or(-1),
                p.dts.unwrap_or(-1),
                p.duration.unwrap_or(-1),
                p.data.len(),
                if p.flags.keyframe { 'K' } else { '_' }
            );
        }
    }
    eprintln!("packets per stream: {count:?}; {:?}", hls.stats());
    Ok(())
}
