//! Packed Audio segments (RFC 8216 §3.4): ADTS frames behind an ID3
//! timestamp tag. ffmpeg's HLS muxer does not write these, so the
//! segments are put together here from the ADTS frames of the
//! transport stream fixture, with the tag the RFC prescribes.
#![cfg(feature = "registry")]

mod common;

use common::*;
use oxideav_core::{Demuxer, MediaType};
use oxideav_hls::{HlsDemuxer, HlsOptions};

/// An ID3v2.4 tag with the one PRIV frame of §3.4.
fn timestamp_tag(timestamp: u64) -> Vec<u8> {
    let mut data = b"com.apple.streaming.transportStreamTimestamp\0".to_vec();
    data.extend_from_slice(&timestamp.to_be_bytes());
    let mut tag = b"ID3\x04\x00\x00".to_vec();
    tag.extend_from_slice(&[0, 0, 0, (10 + data.len()) as u8]);
    tag.extend_from_slice(b"PRIV");
    tag.extend_from_slice(&[0, 0, 0, data.len() as u8, 0, 0]);
    tag.extend_from_slice(&data);
    tag
}

/// The audio of each transport stream segment as a Packed Audio
/// segment, and the frames they were made from.
fn packed_fixture(store: &Store, dir: &str, wrap_offset: u64) -> Vec<P> {
    let mut frames = Vec::new();
    let mut playlist = String::from("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n");
    for n in 0..4 {
        let audio = of_stream(&ts_packets(fixture(&format!("ts/s{n}.ts"))), 1);
        // ADTS: the frames are self-delimiting (ISO/IEC 13818-7 §6.2).
        assert!(
            audio
                .iter()
                .all(|p| p.data[0] == 0xFF && p.data[1] & 0xF6 == 0xF0)
        );
        let first = (audio[0].pts.unwrap() as u64 + wrap_offset) % (1 << 33);
        let mut segment = timestamp_tag(first);
        for p in &audio {
            segment.extend_from_slice(&p.data);
        }
        store.put(&format!("{BASE}{dir}/a{n}.aac"), segment);
        // 1024 samples at 22 050 Hz each.
        let seconds = audio.len() as f64 * 1024.0 / 22_050.0;
        playlist.push_str(&format!("#EXTINF:{seconds:.6},\na{n}.aac\n"));
        frames.extend(audio);
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    store.put(&format!("{BASE}{dir}/media.m3u8"), playlist);
    frames
}

#[test]
fn packed_aac_gives_one_packet_per_frame_on_the_tagged_time_line() {
    let store = Store::with_fixtures();
    let frames = packed_fixture(&store, "packed", 0);
    let mut hls = open(&store, "packed/media.m3u8");
    assert_eq!(hls.streams().len(), 1);
    let s = &hls.streams()[0];
    assert_eq!(s.params.media_type, MediaType::Audio);
    assert_eq!(s.params.codec_id.as_str(), "aac");
    assert_eq!(
        (s.params.sample_rate, s.params.channels),
        (Some(22_050), Some(1))
    );
    assert_eq!((s.time_base.0.num, s.time_base.0.den), (1, 90_000));

    let got = drain(&mut hls);
    assert_eq!(got.len(), frames.len());
    assert_eq!(got.len(), 88);
    let mut segment_starts = 0;
    for (g, f) in got.iter().zip(&frames) {
        assert_eq!(g.data, f.data);
        assert!(g.key);
        assert_eq!(
            g.duration,
            Some(4180),
            "1024 samples at 22.05 kHz in 90 kHz ticks"
        );
        // Frame times are counted from the segment's tag; the transport
        // stream stamped each frame by itself, to the nearest tick.
        let off = g.pts.unwrap() - f.pts.unwrap();
        assert!(off.abs() <= 1, "{off}");
        segment_starts += usize::from(off == 0);
    }
    assert!(segment_starts >= 4, "each tagged frame is exact");
    let pts: Vec<i64> = got.iter().map(|p| p.pts.unwrap()).collect();
    assert!(
        pts.windows(2)
            .all(|w| (4179..=4181).contains(&(w[1] - w[0]))),
        "{pts:?}"
    );

    // Seeking: the segment holding the time, on the same time line.
    let target = pts[0] + 2 * 90_000 + 45_000;
    let landed = hls.seek_to(0, target).unwrap();
    assert!(
        landed <= target && target - landed < 100_000,
        "{landed} {target}"
    );
    let rest = drain(&mut hls);
    let at = got.iter().position(|p| p.pts == Some(landed)).unwrap();
    assert_eq!(rest, got[at..]);
    assert!(at > 0 && at % 22 < 3, "a segment start: {at}");
}

#[test]
fn packed_audio_timestamps_wrap_and_untagged_segments_follow_on() {
    // The 33-bit timestamps of the tags wrap after the second segment.
    let store = Store::with_fixtures();
    let plain = {
        packed_fixture(&store, "packed", 0);
        drain(&mut open(&store, "packed/media.m3u8"))
    };
    let offset = (1u64 << 33) - 300_000;
    packed_fixture(&store, "wrapped", offset);
    let got = drain(&mut open(&store, "wrapped/media.m3u8"));
    let moved: Vec<i64> = got.iter().map(|p| p.pts.unwrap() - offset as i64).collect();
    let want: Vec<i64> = plain.iter().map(|p| p.pts.unwrap()).collect();
    assert_eq!(moved, want);
    assert!(got[0].pts.unwrap() < 1 << 33 && got[87].pts.unwrap() > 1 << 33);

    // A segment without its tag: a client SHOULD NOT play it; this one
    // places it where the playlist says it is.
    let tagless: Vec<u8> = {
        let seg = store.get(&format!("{BASE}packed/a2.aac"));
        seg[seg.iter().position(|b| *b == 0xFF).unwrap()..].to_vec()
    };
    assert_eq!(tagless[..2], [0xFF, 0xF1]);
    store.put(&format!("{BASE}packed/a2.aac"), tagless);
    let got = drain(&mut open(&store, "packed/media.m3u8"));
    assert_eq!(got.len(), plain.len());
    for (g, p) in got.iter().zip(&plain) {
        assert_eq!(g.data, p.data);
        // Placed by EXTINF sums instead of a tag: within a frame.
        assert!(
            (g.pts.unwrap() - p.pts.unwrap()).abs() < 4180,
            "{:?} {:?}",
            g.pts,
            p.pts
        );
    }
}

#[test]
fn packed_audio_as_the_audio_rendition_of_a_transport_stream() {
    let store = Store::with_fixtures();
    let frames = packed_fixture(&store, "ts", 0);
    let uri = format!("{BASE}ts/with_audio.m3u8");
    store.put(
        &uri,
        "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"aac\",DEFAULT=YES,URI=\"media.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=40000,CODECS=\"avc1.42c00a,mp4a.40.2\",AUDIO=\"a\"\nvideo.m3u8\n",
    );
    // The variant itself is the muxed transport stream: its own audio
    // is left out in favour of the rendition.
    store.put(&format!("{BASE}ts/video.m3u8"), fixture("ts/media.m3u8"));
    let mut hls = HlsDemuxer::open(&uri, store.fetcher(), HlsOptions::new()).unwrap();
    let kinds: Vec<_> = hls.streams().iter().map(|s| s.params.media_type).collect();
    assert_eq!(kinds, [MediaType::Video, MediaType::Audio]);
    let got = drain(&mut hls);
    let reference = ts_packets(concat(&["ts/s0.ts", "ts/s1.ts", "ts/s2.ts", "ts/s3.ts"]));
    assert_eq!(of_stream(&got, 0), of_stream(&reference, 0));
    let audio = of_stream(&got, 1);
    assert_eq!(audio.len(), frames.len());
    assert!(audio.iter().zip(&frames).all(|(a, f)| a.data == f.data));
    // One time line: both are stamped by the same clock.
    let times: Vec<i64> = got.iter().map(|p| p.dts.unwrap()).collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]), "{times:?}");
}
