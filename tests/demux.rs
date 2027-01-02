//! The demuxer against the containers' own demuxers: the packets of an
//! HLS presentation are the packets of its segments joined end to end.
#![cfg(feature = "registry")]

mod common;

use common::*;
use oxideav_core::{Demuxer, MediaType};
use oxideav_hls::{ByteRange, HlsDemuxer, HlsError, HlsOptions};

const LOW: [&str; 5] = [
    "fmp4/init_low.mp4",
    "fmp4/low_0.m4s",
    "fmp4/low_1.m4s",
    "fmp4/low_2.m4s",
    "fmp4/low_3.m4s",
];
const HIGH: [&str; 5] = [
    "fmp4/init_high.mp4",
    "fmp4/high_0.m4s",
    "fmp4/high_1.m4s",
    "fmp4/high_2.m4s",
    "fmp4/high_3.m4s",
];
const AUDIO: [&str; 6] = [
    "fmp4/init_audio.mp4",
    "fmp4/audio_0.m4s",
    "fmp4/audio_1.m4s",
    "fmp4/audio_2.m4s",
    "fmp4/audio_3.m4s",
    "fmp4/audio_4.m4s",
];
const TS: [&str; 4] = ["ts/s0.ts", "ts/s1.ts", "ts/s2.ts", "ts/s3.ts"];

#[test]
fn fmp4_media_playlist_equals_the_joined_file() {
    let store = Store::with_fixtures();
    let mut hls = open(&store, "fmp4/low.m3u8");
    assert_eq!(hls.format_name(), "hls");
    assert_eq!(hls.streams().len(), 1);
    let s = &hls.streams()[0];
    assert_eq!(s.params.codec_id.as_str(), "h264");
    assert_eq!((s.params.width, s.params.height), (Some(64), Some(48)));
    assert_eq!(hls.duration_micros(), Some(4_000_000));
    assert!(!hls.is_live());
    assert_eq!(hls.multivariant(), None);

    let got = drain(&mut hls);
    let want = mp4_packets(concat(&LOW));
    assert_eq!(want.len(), 20, "4 s at 5 frames per second");
    assert_eq!(got, want);
    // The init section once, then each segment once, in order.
    assert_eq!(
        store.requested(),
        [
            "fmp4/low.m3u8",
            "fmp4/init_low.mp4",
            "fmp4/low_0.m4s",
            "fmp4/low_1.m4s",
            "fmp4/low_2.m4s",
            "fmp4/low_3.m4s"
        ]
    );
    assert!(store.log().iter().all(|(_, range)| range.is_none()));
    let stats = hls.stats();
    assert_eq!(
        (stats.segments, stats.reloads, stats.variant_switches),
        (4, 0, 0)
    );
    assert_eq!(stats.bytes as usize, concat(&LOW).len());
}

#[test]
fn multivariant_with_separate_audio_on_one_time_line() {
    let store = Store::with_fixtures();
    let mut hls = open(&store, "fmp4/master.m3u8");
    // The highest variant that has video; the audio-only one is not it.
    assert_eq!(hls.variant(), Some(1));
    assert_eq!(hls.media_playlist().segments[0].uri, "high_0.m4s");
    assert_eq!(
        hls.audio_rendition().unwrap().language.as_deref(),
        Some("en")
    );
    assert_eq!(hls.audio_playlist().unwrap().segments.len(), 5);

    let kinds: Vec<_> = hls.streams().iter().map(|s| s.params.media_type).collect();
    assert_eq!(kinds, [MediaType::Video, MediaType::Audio]);
    assert_eq!(hls.streams()[0].params.width, Some(96));
    assert_eq!(hls.streams()[1].params.codec_id.as_str(), "aac");
    assert_eq!(hls.streams()[1].index, 1);

    let time_bases: Vec<_> = hls.streams().iter().map(|s| s.time_base).collect();
    let got = drain(&mut hls);
    // Each stream is its rendition's joined file.
    assert_eq!(of_stream(&got, 0), mp4_packets(concat(&HIGH)));
    assert_eq!(
        of_stream(&got, 1),
        renumbered(&mp4_packets(concat(&AUDIO)), 1)
    );
    // And the two are interleaved by time: decode times never go back.
    let times: Vec<f64> = got
        .iter()
        .map(|p| time_bases[p.stream as usize].seconds_of(p.dts.unwrap()))
        .collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]), "{times:?}");
    assert!(got.iter().any(|p| p.stream == 0) && got.iter().any(|p| p.stream == 1));
    // Only the playlists that are played were loaded (§6.3.2).
    let requested = store.requested();
    assert!(requested.contains(&"fmp4/high.m3u8".to_owned()));
    assert!(requested.contains(&"fmp4/audio.m3u8".to_owned()));
    assert!(
        !requested.iter().any(|u| u.contains("low")),
        "{requested:?}"
    );
}

#[test]
fn transport_stream_playlist_equals_the_joined_file() {
    let store = Store::with_fixtures();
    let mut hls = open(&store, "ts/media.m3u8");
    let ids: Vec<_> = hls
        .streams()
        .iter()
        .map(|s| s.params.codec_id.as_str().to_owned())
        .collect();
    assert_eq!(ids, ["h264", "aac"]);
    let got = drain(&mut hls);
    let want = ts_packets(concat(&TS));
    assert_eq!(of_stream(&want, 0).len(), 20);
    assert!(of_stream(&want, 1).len() > 80);
    assert_eq!(of_stream(&got, 0), of_stream(&want, 0));
    assert_eq!(of_stream(&got, 1), of_stream(&want, 1));
    assert_eq!(got.len(), want.len());
}

#[test]
fn byte_range_playlists_fetch_ranges_of_one_file() {
    let store = Store::with_fixtures();
    let mut hls = open(&store, "range_fmp4/media.m3u8");
    let got = drain(&mut hls);
    assert_eq!(got, mp4_packets(fixture("range_fmp4/media.m4s")));
    let log = store.log();
    let ranges: Vec<_> = log[1..].iter().map(|(_, r)| r.unwrap()).collect();
    assert_eq!(
        ranges,
        [
            ByteRange::new(0, 1336), // EXT-X-MAP BYTERANGE="1336@0"
            ByteRange::new(1336, 4015),
            ByteRange::new(5351, 3216),
            ByteRange::new(8567, 3358),
            ByteRange::new(11925, 3259),
        ]
    );
    assert!(
        log[1..]
            .iter()
            .all(|(u, _)| u.ends_with("range_fmp4/media.m4s"))
    );

    let store = Store::with_fixtures();
    let mut hls = open(&store, "range_ts/media.m3u8");
    let got = drain(&mut hls);
    let want = ts_packets(concat(&TS));
    assert_eq!(of_stream(&got, 0), of_stream(&want, 0));
    assert_eq!(of_stream(&got, 1), of_stream(&want, 1));
    let ranges: Vec<_> = store.log()[1..].iter().map(|(_, r)| r.unwrap()).collect();
    assert_eq!(
        ranges,
        [
            ByteRange::new(0, 5640),
            ByteRange::new(5640, 4700),
            ByteRange::new(10340, 5076),
            ByteRange::new(15416, 4888),
        ]
    );
}

#[test]
fn seek_lands_on_the_segment_holding_the_time() {
    let store = Store::with_fixtures();
    let mut hls = open(&store, "fmp4/master.m3u8");
    let all = drain(&mut hls);
    let video = of_stream(&all, 0);
    let audio = of_stream(&all, 1);
    let tb = hls.streams()[0].time_base;
    let first = video[0].pts.unwrap();

    // 2.5 s into the video: the segment that starts at 2 s.
    store.clear_log();
    let target = first + tb.ticks_of(2.5);
    let landed = hls.seek_to(0, target).unwrap();
    assert_eq!(
        landed,
        video[10].pts.unwrap(),
        "the first frame of segment 2"
    );
    assert!(landed <= target);
    assert!(seconds(&hls, 0, landed - first) == 2.0);
    let after = drain(&mut hls);
    assert_eq!(of_stream(&after, 0), video[10..]);
    // The audio rendition went to its own segment holding that time:
    // its segments are 1.02 s long, and the third runs from 2.04 s to
    // 3.02 s.
    let audio_after = of_stream(&after, 1);
    let at = audio.iter().position(|p| *p == audio_after[0]).unwrap();
    assert_eq!(audio_after, audio[at..]);
    let audio_start = seconds(&hls, 1, audio_after[0].pts.unwrap() - audio[0].pts.unwrap());
    assert!((2.04..2.05).contains(&audio_start), "{audio_start}");
    // Nothing before the landing segments was fetched again.
    let mut requested = store.requested();
    requested.sort();
    assert_eq!(
        requested,
        [
            "fmp4/audio_2.m4s",
            "fmp4/audio_3.m4s",
            "fmp4/audio_4.m4s",
            "fmp4/high_2.m4s",
            "fmp4/high_3.m4s"
        ]
    );

    // Back to the start, by the audio stream this time.
    let landed = hls.seek_to(1, audio[0].pts.unwrap()).unwrap();
    assert_eq!(landed, audio[0].pts.unwrap());
    assert_eq!(drain(&mut hls), all);

    // Past the end: the last segment.
    let landed = hls.seek_to(0, first + tb.ticks_of(3600.0)).unwrap();
    assert_eq!(landed, video[15].pts.unwrap());
    assert_eq!(of_stream(&drain(&mut hls), 0), video[15..]);
    // Before the start: the first.
    assert_eq!(hls.seek_to(0, -1_000_000).unwrap(), first);
    assert!(hls.seek_to(9, 0).is_err(), "no such stream");
}

#[test]
fn seek_in_a_transport_stream() {
    let store = Store::with_fixtures();
    let mut hls = open(&store, "ts/media.m3u8");
    let all = drain(&mut hls);
    let video = of_stream(&all, 0);
    let first = video[0].pts.unwrap();
    // 90 kHz: 3.2 s in is in the segment that starts at 3 s.
    let landed = hls.seek_to(0, first + 288_000).unwrap();
    assert_eq!(landed, video[15].pts.unwrap());
    assert_eq!(landed - first, 270_000);
    let after = drain(&mut hls);
    assert_eq!(after, ts_packets(fixture("ts/s3.ts")));
    assert_eq!(of_stream(&after, 0), video[15..]);
}

/// Two periods of the same two segments, an `EXT-X-DISCONTINUITY`
/// between them: the second period continues the time line.
#[test]
fn discontinuity_continues_the_time_line() {
    for (playlist, first_uri, second_uri) in [
        (
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n#EXT-X-MAP:URI=\"init_low.mp4\"\n\
             #EXTINF:1,\nlow_0.m4s\n#EXTINF:1,\nlow_1.m4s\n\
             #EXT-X-DISCONTINUITY\n#EXTINF:1,\nlow_0.m4s\n#EXTINF:1,\nlow_1.m4s\n#EXT-X-ENDLIST\n",
            "fmp4/",
            "",
        ),
        (
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\ns0.ts\n#EXTINF:1,\ns1.ts\n\
             #EXT-X-DISCONTINUITY\n#EXTINF:1,\ns0.ts\n#EXTINF:1,\ns1.ts\n#EXT-X-ENDLIST\n",
            "ts/",
            "",
        ),
    ] {
        let _ = second_uri;
        let store = Store::with_fixtures();
        let uri = format!("{BASE}{first_uri}periods.m3u8");
        store.put(&uri, playlist);
        let mut hls = HlsDemuxer::open(&uri, store.fetcher(), HlsOptions::new()).unwrap();
        assert_eq!(hls.duration_micros(), Some(4_000_000));
        let got = drain(&mut hls);
        let video = of_stream(&got, 0);
        assert_eq!(video.len(), 20, "{first_uri}");
        let tb = hls.streams()[0].time_base;
        let second = tb.ticks_of(2.0);
        for (a, b) in video[..10].iter().zip(&video[10..]) {
            assert_eq!(b.data, a.data);
            assert_eq!(b.pts.unwrap(), a.pts.unwrap() + second, "{first_uri}");
            assert_eq!(b.dts.unwrap(), a.dts.unwrap() + second);
            assert_eq!((b.duration, b.key), (a.duration, a.key));
        }
        // Every stream moved by the same amount.
        if hls.streams().len() > 1 {
            let audio = of_stream(&got, 1);
            let half = audio.len() / 2;
            let shift = audio[half].pts.unwrap() - audio[0].pts.unwrap();
            assert_eq!(shift, hls.streams()[1].time_base.ticks_of(2.0));
        }
        // Seeking into the second period without passing the first
        // gives it the same place.
        let landed = hls
            .seek_to(0, video[0].pts.unwrap() + tb.ticks_of(3.5))
            .unwrap();
        assert_eq!(landed, video[15].pts.unwrap(), "{first_uri}");
        assert_eq!(of_stream(&drain(&mut hls), 0), video[15..]);

        // The same on a demuxer that never saw the first period.
        let mut fresh = HlsDemuxer::open(&uri, store.fetcher(), HlsOptions::new()).unwrap();
        let landed = fresh
            .seek_to(0, video[0].pts.unwrap() + tb.ticks_of(2.2))
            .unwrap();
        assert_eq!(landed, video[10].pts.unwrap(), "{first_uri}");
        assert_eq!(of_stream(&drain(&mut fresh), 0), video[10..]);
    }
}

#[test]
fn a_failed_segment_is_one_error_and_reading_goes_on() {
    let store = Store::with_fixtures();
    store.remove(&format!("{BASE}fmp4/low_1.m4s"));
    store.put(
        &format!("{BASE}fmp4/low_2.m4s"),
        b"this is not a movie fragment".to_vec(),
    );
    let mut hls = open(&store, "fmp4/low.m3u8");
    let want = mp4_packets(concat(&LOW));
    let mut got = Vec::new();
    let mut errors = Vec::new();
    loop {
        match hls.read_packet() {
            Ok(Some(p)) => got.push(P::from(p)),
            Ok(None) => break,
            Err(e) => errors.push(e),
        }
    }
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(
        matches!(&errors[0], HlsError::Fetch { uri, .. } if uri.ends_with("low_1.m4s")),
        "{:?}",
        errors[0]
    );
    assert!(
        matches!(errors[1], HlsError::UnsupportedSegment(_)),
        "{:?}",
        errors[1]
    );
    // Segments 0 and 3 came through whole.
    assert_eq!(got[..5], want[..5]);
    assert_eq!(got[5..], want[15..]);

    // Through the trait the fetch failure keeps its I/O kind.
    let mut hls = open(&store, "fmp4/low.m3u8");
    let e = loop {
        match hls.next_packet() {
            Ok(_) => {}
            Err(e) => break e,
        }
    };
    match e {
        oxideav_core::Error::Io(io) => assert_eq!(io.kind(), std::io::ErrorKind::NotFound),
        other => panic!("{other}"),
    }
}

#[test]
fn what_cannot_be_opened() {
    let store = Store::with_fixtures();
    let open = |name: &str, text: &str| {
        let uri = format!("{BASE}fmp4/{name}");
        store.put(&uri, text);
        HlsDemuxer::open(&uri, store.fetcher(), HlsOptions::new())
    };
    assert!(matches!(
        HlsDemuxer::open(
            &format!("{BASE}nowhere.m3u8"),
            store.fetcher(),
            HlsOptions::new()
        ),
        Err(HlsError::Fetch { .. })
    ));
    assert!(matches!(
        open("a.m3u8", "not a playlist"),
        Err(HlsError::Playlist { .. })
    ));
    assert!(matches!(
        open(
            "b.m3u8",
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-ENDLIST\n"
        ),
        Err(HlsError::InvalidPlaylist(_))
    ));
    // A variant that points at another Multivariant Playlist.
    assert!(matches!(
        open(
            "c.m3u8",
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nmaster.m3u8\n"
        ),
        Err(HlsError::InvalidPlaylist(_))
    ));
    // Invalid WebVTT signatures and packed audio without a frame
    // are named for what they are.
    store.put(&format!("{BASE}fmp4/s.vtt"), b"WEBVTTbad\n\n".to_vec());
    let e = open(
        "v.m3u8",
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\ns.vtt\n#EXT-X-ENDLIST\n",
    )
    .unwrap_err();
    assert!(e.to_string().contains("WebVTT"), "{e}");
    store.put(
        &format!("{BASE}fmp4/a.aac"),
        b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec(),
    );
    let e = open(
        "d.m3u8",
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\na.aac\n#EXT-X-ENDLIST\n",
    )
    .unwrap_err();
    assert!(e.to_string().contains("packed audio"), "{e}");
    assert!(matches!(
        oxideav_core::Error::from(e),
        oxideav_core::Error::Unsupported(_)
    ));
    // Relative URIs and no base to resolve them against.
    let e = HlsDemuxer::from_playlist(
        &fixture("fmp4/low.m3u8"),
        "",
        store.fetcher(),
        HlsOptions::new(),
    )
    .unwrap_err();
    assert!(matches!(e, HlsError::Uri { .. }), "{e}");
}

#[test]
fn threaded_and_prefetched_reads_give_the_same_packets() {
    let want = {
        let store = Store::with_fixtures();
        drain(&mut open(&store, "fmp4/master.m3u8"))
    };
    // A worker thread fetches two segments ahead.
    let store = Store::with_fixtures();
    let options = HlsOptions::new()
        .with_threaded(true)
        .with_read_ahead_segments(2);
    let mut hls = open_with(&store, "fmp4/master.m3u8", options);
    assert_eq!(drain(&mut hls), want);
    assert_eq!(
        hls.seek_to(0, 0).unwrap(),
        of_stream(&want, 0)[0].pts.unwrap()
    );
    assert_eq!(drain(&mut hls), want);

    // Init sections, media and a separate audio rendition share the
    // same byte budget. Both tracks must advance even with no headroom.
    for limit in [0, 1, 1000] {
        let options = HlsOptions::new()
            .with_threaded(true)
            .with_read_ahead_segments(3)
            .with_max_read_ahead_bytes(limit);
        let mut hls = open_with(&store, "fmp4/master.m3u8", options);
        assert_eq!(drain(&mut hls), want);
        hls.seek_to(0, 0).unwrap();
        assert_eq!(drain(&mut hls), want);
    }

    // On the caller's thread nothing is fetched before it is needed…
    let store = Store::with_fixtures();
    let mut hls = open_with(
        &store,
        "fmp4/low.m3u8",
        HlsOptions::new().with_read_ahead_segments(2),
    );
    assert_eq!(
        store.requested(),
        ["fmp4/low.m3u8", "fmp4/init_low.mp4", "fmp4/low_0.m4s"]
    );
    // …unless the caller says there is time: one request per call, no
    // further than the read-ahead bound.
    assert!(hls.can_prefetch());
    assert!(hls.prefetch());
    assert!(hls.prefetch());
    assert!(!hls.prefetch(), "two segments ahead is the bound");
    assert!(!hls.can_prefetch());
    assert_eq!(store.requested()[3..], ["fmp4/low_1.m4s", "fmp4/low_2.m4s"]);
    assert_eq!(drain(&mut hls), mp4_packets(concat(&LOW)));
    assert_eq!(store.requested().len(), 6, "nothing was fetched twice");

    // A byte bound stops fetching ahead as well.
    let store = Store::with_fixtures();
    let options = HlsOptions::new()
        .with_read_ahead_segments(3)
        .with_max_read_ahead_bytes(1000);
    let mut hls = open_with(&store, "fmp4/low.m3u8", options);
    assert!(hls.prefetch(), "nothing held yet");
    assert!(hls.prefetch(), "850 bytes held: under the bound");
    assert!(
        !hls.prefetch(),
        "1732 bytes held: over it, with a third segment still allowed by count"
    );
    assert!(!hls.can_prefetch());
    assert_eq!(drain(&mut hls), mp4_packets(concat(&LOW)));

    // Read-ahead off: segments are scheduled one at a time.
    let store = Store::with_fixtures();
    let mut hls = open_with(
        &store,
        "fmp4/low.m3u8",
        HlsOptions::new().with_read_ahead_segments(0),
    );
    assert!(!hls.prefetch());
    assert_eq!(drain(&mut hls), mp4_packets(concat(&LOW)));
}

/// MPEG-2 timestamps wrap every 2^33 ticks (26.5 h). Each segment is
/// read on its own, so the demuxer has to carry the count of wraps
/// from one to the next.
#[test]
fn transport_stream_timestamps_are_carried_across_their_wrap() {
    // Move the clock so that it wraps between the second and the
    // third segment.
    let delta = (1u64 << 33) - 300_000;
    let store = Store::with_fixtures();
    let mut shifted = Vec::new();
    for name in TS {
        let bytes = shift_ts_clock(&fixture(name), delta);
        shifted.extend_from_slice(&bytes);
        store.put(
            &format!("{BASE}wrap/{}", name.trim_start_matches("ts/")),
            bytes,
        );
    }
    store.put(&format!("{BASE}wrap/media.m3u8"), fixture("ts/media.m3u8"));
    // The reference reads the segments as one stream and unwraps as it goes.
    let want = ts_packets(shifted);
    let video = of_stream(&want, 0);
    let pts: Vec<i64> = video.iter().map(|p| p.pts.unwrap()).collect();
    assert!(
        pts[0] < 1 << 33 && pts[19] > 1 << 33,
        "the fixture does wrap: {pts:?}"
    );
    assert!(pts.windows(2).all(|w| w[1] - w[0] == 18_000), "{pts:?}");
    // Read alone, the later segments start over from small values.
    let alone = ts_packets(store.get(&format!("{BASE}wrap/s3.ts")));
    assert!(alone[0].pts.unwrap() < 1 << 20);

    let mut hls = open(&store, "wrap/media.m3u8");
    let got = drain(&mut hls);
    assert_eq!(of_stream(&got, 0), video);
    assert_eq!(of_stream(&got, 1), of_stream(&want, 1));

    // A seek past the wrap lands on the same extended time line, on a
    // demuxer that read across it and on one that did not.
    let target = pts[0] + 3 * 90_000 + 1_000;
    assert_eq!(hls.seek_to(0, target).unwrap(), pts[15]);
    assert_eq!(of_stream(&drain(&mut hls), 0), video[15..]);
    let mut fresh = open(&store, "wrap/media.m3u8");
    assert_eq!(fresh.seek_to(0, target).unwrap(), pts[15]);
    assert_eq!(of_stream(&drain(&mut fresh), 0), video[15..]);
    // And back before it.
    assert_eq!(fresh.seek_to(0, pts[0]).unwrap(), pts[0]);
    assert_eq!(of_stream(&drain(&mut fresh), 0), video);
}

/// "Lines in a Playlist file are terminated by either a single line
/// feed character or a carriage return character followed by a line
/// feed character" (RFC 8216 §4.1): a playlist that went through a
/// checkout or an editor that writes CR LF is the same presentation.
#[test]
fn cr_lf_line_ends_give_the_same_presentation() {
    let store = Store::with_fixtures();
    for path in ["ts/media.m3u8", "fmp4/master.m3u8", "aes/media.m3u8"] {
        let want = drain(&mut open(&store, path));
        assert!(!want.is_empty(), "{path}");
        // Every playlist of the directory, since a master names others.
        let dir = path.split_once('/').unwrap().0;
        let uris: Vec<String> = store
            .log()
            .into_iter()
            .map(|(uri, _)| uri)
            .filter(|uri| uri.ends_with(".m3u8"))
            .collect();
        assert!(!uris.is_empty(), "{dir}");
        for uri in &uris {
            let lf = String::from_utf8(store.get(uri))
                .unwrap()
                .replace("\r\n", "\n");
            assert!(lf.contains("#EXTM3U\n"), "{uri}");
            store.put(uri, lf.replace('\n', "\r\n"));
        }
        assert!(store.get(&uris[0]).starts_with(b"#EXTM3U\r\n"));
        assert_eq!(drain(&mut open(&store, path)), want, "{path}");
        store.clear_log();
    }
}
