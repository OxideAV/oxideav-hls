//! Live playlists: reloaded on the schedule of RFC 8216 §6.3.4, with a
//! scripted server and a clock the test owns.
#![cfg(feature = "registry")]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::*;
use oxideav_core::Demuxer;
use oxideav_hls::{HlsDemuxer, HlsError, HlsOptions};

const MS: fn(u64) -> Duration = Duration::from_millis;

/// A playlist of transport stream segments `ts/s<n>.ts`.
fn ts_playlist(sequence: u64, segments: &[usize], tail: &str) -> String {
    let mut s = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{sequence}\n"
    );
    for n in segments {
        s.push_str(&format!("#EXTINF:1.000,\n../ts/s{n}.ts\n"));
    }
    s.push_str(tail);
    s
}

/// Serve `versions` of the playlist at `uri` one after the other: each
/// load gets the next (the last one stays). Returns the load counter.
fn script(store: &Store, uri: &str, versions: Vec<String>) -> Arc<AtomicUsize> {
    store.put(uri, versions[0].clone());
    let loads = Arc::new(AtomicUsize::new(0));
    let (counter, scripted, target) = (loads.clone(), store.clone(), uri.to_owned());
    store.set_hook(move |fetched, _| {
        if fetched == target {
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            scripted.put(&target, versions[n.min(versions.len() - 1)].clone());
        }
    });
    loads
}

fn live(store: &Store, clock: &TestClock, uri: &str, options: HlsOptions) -> HlsDemuxer {
    HlsDemuxer::open(
        uri,
        store.fetcher(),
        options.with_clock(Arc::new(clock.clone())),
    )
    .unwrap()
}

#[test]
fn reload_picks_up_new_segments_on_the_rfc_schedule() {
    let store = Store::with_fixtures();
    let clock = TestClock::new();
    let uri = format!("{BASE}live/media.m3u8");
    let loads = script(
        &store,
        &uri,
        vec![
            ts_playlist(0, &[0, 1], ""),
            ts_playlist(0, &[0, 1], ""), // nothing new yet
            ts_playlist(0, &[0, 1, 2], ""),
            ts_playlist(1, &[1, 2, 3], "#EXT-X-ENDLIST\n"),
        ],
    );
    let mut hls = live(&store, &clock, &uri, HlsOptions::new());
    assert!(hls.is_live());
    assert_eq!(hls.duration_micros(), None);
    let got = drain(&mut hls);
    // Everything the server ever listed, each segment once.
    let want = ts_packets(concat(&["ts/s0.ts", "ts/s1.ts", "ts/s2.ts", "ts/s3.ts"]));
    assert_eq!(of_stream(&got, 0), of_stream(&want, 0));
    assert_eq!(of_stream(&got, 1), of_stream(&want, 1));
    assert_eq!(loads.load(Ordering::SeqCst), 4);
    // §6.3.4: the target duration after a load that changed the
    // playlist (the first one counts), half of it after one that did
    // not — measured from when the load began.
    assert_eq!(clock.sleeps(), [MS(1000), MS(500), MS(1000)]);
    let stats = hls.stats();
    assert_eq!(
        (stats.reloads, stats.segments, stats.skipped_segments),
        (3, 4, 0)
    );
    assert!(!hls.is_live());
    assert_eq!(
        hls.duration_micros(),
        Some(4_000_000),
        "known once the playlist ended"
    );
    let segments: Vec<_> = store
        .requested()
        .into_iter()
        .filter(|u| u.ends_with(".ts"))
        .collect();
    assert_eq!(segments, ["ts/s0.ts", "ts/s1.ts", "ts/s2.ts", "ts/s3.ts"]);
}

#[test]
fn time_spent_elsewhere_counts_towards_the_wait() {
    let store = Store::with_fixtures();
    let clock = TestClock::new();
    let uri = format!("{BASE}live/media.m3u8");
    store.put(&uri, ts_playlist(0, &[0, 1], ""));
    // Every segment takes 400 ms to arrive.
    let (ticking, scripted, target) = (clock.clone(), store.clone(), uri.clone());
    store.set_hook(move |fetched, _| {
        if fetched.ends_with(".ts") {
            ticking.advance(MS(400));
        } else if fetched == target {
            scripted.put(&target, ts_playlist(0, &[0, 1, 2], "#EXT-X-ENDLIST\n"));
        }
    });
    let mut hls = live(&store, &clock, &uri, HlsOptions::new());
    assert_eq!(
        drain(&mut hls).len(),
        ts_packets(concat(&["ts/s0.ts", "ts/s1.ts", "ts/s2.ts"])).len()
    );
    // Loaded at 0, two segments took 800 ms: 200 ms are left to wait.
    assert_eq!(clock.sleeps(), [MS(200)]);
}

#[test]
fn without_blocking_the_caller_is_told_when_to_come_back() {
    let store = Store::with_fixtures();
    let clock = TestClock::new();
    let uri = format!("{BASE}live/media.m3u8");
    script(
        &store,
        &uri,
        vec![
            ts_playlist(0, &[0, 1], ""),
            ts_playlist(0, &[0, 1], ""),
            ts_playlist(0, &[0, 1, 2], "#EXT-X-ENDLIST\n"),
        ],
    );
    let mut hls = live(
        &store,
        &clock,
        &uri,
        HlsOptions::new().with_block_on_live(false),
    );
    let mut got = Vec::new();
    let mut waits = Vec::new();
    loop {
        match hls.read_packet() {
            Ok(Some(p)) => got.push(P::from(p)),
            Ok(None) => break,
            Err(HlsError::WouldBlock(wait)) => {
                waits.push(wait);
                // Through the trait this is the "come back later" error.
                assert!(matches!(
                    hls.next_packet(),
                    Err(oxideav_core::Error::NeedMore)
                ));
                clock.advance(wait);
            }
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(waits, [MS(1000), MS(500)]);
    assert!(clock.sleeps().is_empty(), "the demuxer never slept");
    let want = ts_packets(concat(&["ts/s0.ts", "ts/s1.ts", "ts/s2.ts"]));
    assert_eq!(of_stream(&got, 0), of_stream(&want, 0));
}

#[test]
fn segments_that_slid_out_are_counted_and_skipped() {
    let store = Store::with_fixtures();
    let clock = TestClock::new();
    let uri = format!("{BASE}live/media.m3u8");
    script(
        &store,
        &uri,
        vec![
            ts_playlist(10, &[0, 1], ""),
            // Segment 12 (s2) came and went between two loads.
            ts_playlist(13, &[3], "#EXT-X-ENDLIST\n"),
        ],
    );
    let mut hls = live(&store, &clock, &uri, HlsOptions::new());
    let got = drain(&mut hls);
    let want: Vec<P> = ["ts/s0.ts", "ts/s1.ts", "ts/s3.ts"]
        .iter()
        .flat_map(|s| ts_packets(fixture(s)))
        .collect();
    assert_eq!(of_stream(&got, 0), of_stream(&want, 0));
    assert_eq!(hls.stats().skipped_segments, 1);
    assert_eq!(hls.media_playlist().media_sequence, 13);
}

#[test]
fn a_playlist_that_stops_changing_times_out() {
    let store = Store::with_fixtures();
    let clock = TestClock::new();
    let uri = format!("{BASE}live/media.m3u8");
    store.put(&uri, ts_playlist(0, &[0], ""));
    let options = HlsOptions::new().with_live_stall_timeout(Duration::from_secs(2));
    let mut hls = live(&store, &clock, &uri, options);
    let e = loop {
        match hls.read_packet() {
            Ok(Some(_)) => {}
            Ok(None) => panic!("a live playlist does not end by itself"),
            Err(e) => break e,
        }
    };
    assert!(matches!(e, HlsError::LiveStalled), "{e}");
    // One target duration, then half of it until two seconds passed
    // without a change.
    assert_eq!(
        clock.sleeps(),
        [MS(1000), MS(500), MS(500), MS(500), MS(500)]
    );
    match oxideav_core::Error::from(e) {
        oxideav_core::Error::Io(io) => assert_eq!(io.kind(), std::io::ErrorKind::TimedOut),
        other => panic!("{other}"),
    }
    // The caller may go on asking; the playlist may yet move.
    store.put(&uri, ts_playlist(0, &[0, 1], "#EXT-X-ENDLIST\n"));
    assert_eq!(drain(&mut hls), ts_packets(fixture("ts/s1.ts")));
}

#[test]
fn a_live_playlist_starts_three_target_durations_from_its_end() {
    let store = Store::with_fixtures();
    let clock = TestClock::new();
    let uri = format!("{BASE}live/media.m3u8");
    let ten = [0, 1, 2, 3, 0, 1, 2, 3, 0, 1];
    // Ten 1-second segments: the one at 7 s is the last that starts
    // three target durations before the end (§6.3.3).
    script(
        &store,
        &uri,
        vec![
            ts_playlist(50, &ten, ""),
            ts_playlist(50, &ten, "#EXT-X-ENDLIST\n"),
        ],
    );
    let mut hls = live(&store, &clock, &uri, HlsOptions::new());
    let first = store
        .requested()
        .into_iter()
        .find(|u| u.ends_with(".ts"))
        .unwrap();
    assert_eq!(first, "ts/s3.ts", "index 7");
    assert_eq!(hls.stats().segments, 1);
    assert_eq!(
        of_stream(&drain(&mut hls), 0).len(),
        15,
        "segments 7, 8 and 9"
    );

    // EXT-X-START overrides that.
    let store = Store::with_fixtures();
    let started = format!("#EXT-X-START:TIME-OFFSET=-8.5\n{}", "");
    let text = ts_playlist(50, &ten, &started);
    script(
        &store,
        &uri,
        vec![text.clone(), format!("{text}#EXT-X-ENDLIST\n")],
    );
    let mut hls = live(&store, &TestClock::new(), &uri, HlsOptions::new());
    let first = store
        .requested()
        .into_iter()
        .find(|u| u.ends_with(".ts"))
        .unwrap();
    assert_eq!(
        first, "ts/s1.ts",
        "8.5 s before the end is in the segment at 1 s"
    );
    assert_eq!(of_stream(&drain(&mut hls), 0).len(), 45);

    // A complete playlist starts at its beginning unless asked.
    let store = Store::with_fixtures();
    let vod = ts_playlist(
        0,
        &[0, 1, 2, 3],
        "#EXT-X-START:TIME-OFFSET=2.5\n#EXT-X-ENDLIST\n",
    );
    store.put(&uri, vod);
    let mut hls = HlsDemuxer::open(&uri, store.fetcher(), HlsOptions::new()).unwrap();
    assert_eq!(of_stream(&drain(&mut hls), 0).len(), 20);
    let mut hls = HlsDemuxer::open(
        &uri,
        store.fetcher(),
        HlsOptions::new().with_honor_start(true),
    )
    .unwrap();
    assert_eq!(of_stream(&drain(&mut hls), 0).len(), 10);
}

/// A live Multivariant presentation in fragmented MP4: video and audio
/// playlists each reloaded on their own.
#[test]
fn live_fmp4_with_a_separate_audio_rendition() {
    let store = Store::with_fixtures();
    let clock = TestClock::new();
    let video = |n: usize, tail: &str| {
        let mut s = String::from(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n#EXT-X-MAP:URI=\"../fmp4/init_high.mp4\"\n",
        );
        for i in 0..n {
            s.push_str(&format!("#EXTINF:1.000,\n../fmp4/high_{i}.m4s\n"));
        }
        s + tail
    };
    let audio = |n: usize, tail: &str| {
        let mut s = String::from(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:2\n#EXT-X-MAP:URI=\"../fmp4/init_audio.mp4\"\n",
        );
        for (i, d) in ["1.021678", "1.021678", "0.975238", "1.021678", "0.046440"][..n]
            .iter()
            .enumerate()
        {
            s.push_str(&format!("#EXTINF:{d},\n../fmp4/audio_{i}.m4s\n"));
        }
        s + tail
    };
    let v_uri = format!("{BASE}live/video.m3u8");
    let a_uri = format!("{BASE}live/audio.m3u8");
    store.put(
        &format!("{BASE}live/master.m3u8"),
        "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"main\",DEFAULT=YES,URI=\"audio.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=15000,CODECS=\"avc1.42c00b,mp4a.40.2\",AUDIO=\"a\"\nvideo.m3u8\n",
    );
    let v_versions = [video(2, ""), video(3, ""), video(4, "#EXT-X-ENDLIST\n")];
    let a_versions = [audio(2, ""), audio(4, ""), audio(5, "#EXT-X-ENDLIST\n")];
    store.put(&v_uri, v_versions[0].clone());
    store.put(&a_uri, a_versions[0].clone());
    let (v_loads, a_loads) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (vl, al, scripted, vu, au) = (
        v_loads.clone(),
        a_loads.clone(),
        store.clone(),
        v_uri.clone(),
        a_uri.clone(),
    );
    store.set_hook(move |fetched, _| {
        if fetched == vu {
            let n = (vl.fetch_add(1, Ordering::SeqCst) + 1).min(2);
            scripted.put(&vu, v_versions[n].clone());
        } else if fetched == au {
            let n = (al.fetch_add(1, Ordering::SeqCst) + 1).min(2);
            scripted.put(&au, a_versions[n].clone());
        }
    });
    let mut hls = live(
        &store,
        &clock,
        &format!("{BASE}live/master.m3u8"),
        HlsOptions::new(),
    );
    let got = drain(&mut hls);
    let high = [
        "fmp4/init_high.mp4",
        "fmp4/high_0.m4s",
        "fmp4/high_1.m4s",
        "fmp4/high_2.m4s",
        "fmp4/high_3.m4s",
    ];
    let aud = [
        "fmp4/init_audio.mp4",
        "fmp4/audio_0.m4s",
        "fmp4/audio_1.m4s",
        "fmp4/audio_2.m4s",
        "fmp4/audio_3.m4s",
        "fmp4/audio_4.m4s",
    ];
    assert_eq!(of_stream(&got, 0), mp4_packets(concat(&high)));
    assert_eq!(
        of_stream(&got, 1),
        renumbered(&mp4_packets(concat(&aud)), 1)
    );
    assert_eq!(v_loads.load(Ordering::SeqCst), 3);
    assert_eq!(a_loads.load(Ordering::SeqCst), 3);
    // The initialization sections were fetched once each.
    let inits = store
        .requested()
        .iter()
        .filter(|u| u.contains("init_"))
        .count();
    assert_eq!(inits, 2);
    // Each playlist waits out its own target duration.
    assert!(clock.sleeps().iter().all(|d| *d <= Duration::from_secs(2)));
    assert!(!clock.sleeps().is_empty());
}

/// An EVENT playlist keeps every segment: seeking back works while it
/// is still growing.
#[test]
fn seeking_inside_an_event_playlist() {
    let store = Store::with_fixtures();
    let clock = TestClock::new();
    let uri = format!("{BASE}live/media.m3u8");
    let event = |n: &[usize], tail: &str| {
        ts_playlist(0, n, tail).replace(
            "#EXT-X-MEDIA-SEQUENCE:0\n",
            "#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:EVENT\n",
        )
    };
    script(
        &store,
        &uri,
        vec![
            event(&[0, 1, 2], ""),
            event(&[0, 1, 2, 3], "#EXT-X-ENDLIST\n"),
        ],
    );
    let mut hls = live(&store, &clock, &uri, HlsOptions::new());
    let mut head = Vec::new();
    while head.len() < 3 {
        head.push(P::from(hls.next_packet().unwrap()));
    }
    let want = ts_packets(concat(&["ts/s0.ts", "ts/s1.ts", "ts/s2.ts", "ts/s3.ts"]));
    let video = of_stream(&want, 0);
    let landed = hls.seek_to(0, video[0].pts.unwrap() + 135_000).unwrap();
    assert_eq!(landed, video[5].pts.unwrap(), "the segment at 1 s");
    let rest = drain(&mut hls);
    assert_eq!(of_stream(&rest, 0), video[5..]);
}

/// A reload that fails is reported once; the next attempt waits its
/// turn like any other, and reading goes on when the server is back.
#[test]
fn a_failed_reload_is_retried_on_schedule() {
    let store = Store::with_fixtures();
    let clock = TestClock::new();
    let uri = format!("{BASE}live/media.m3u8");
    store.put(&uri, ts_playlist(0, &[0], ""));
    let mut hls = live(&store, &clock, &uri, HlsOptions::new());
    let first = ts_packets(fixture("ts/s0.ts")).len();
    for _ in 0..first {
        hls.read_packet().unwrap().unwrap();
    }
    store.remove(&uri);
    for _ in 0..3 {
        let e = hls.read_packet().unwrap_err();
        assert!(
            matches!(&e, HlsError::Fetch { uri: u, .. } if *u == uri),
            "{e}"
        );
    }
    // The target duration once, then half of it before each retry.
    assert_eq!(clock.sleeps(), [MS(1000), MS(500), MS(500)]);
    store.put(&uri, ts_playlist(0, &[0, 1], "#EXT-X-ENDLIST\n"));
    assert_eq!(drain(&mut hls), ts_packets(fixture("ts/s1.ts")));
    assert_eq!(clock.sleeps().len(), 4);
}

/// Sequence numbers at the top of their range do not overflow.
#[test]
fn media_sequence_numbers_near_the_limit() {
    let store = Store::with_fixtures();
    let clock = TestClock::new();
    let uri = format!("{BASE}live/media.m3u8");
    let top = u64::MAX - 1;
    script(
        &store,
        &uri,
        vec![
            ts_playlist(top, &[0, 1], ""),
            ts_playlist(top, &[0, 1, 2], "#EXT-X-ENDLIST\n"),
        ],
    );
    let mut hls = live(&store, &clock, &uri, HlsOptions::new());
    // Numbers past 2^64-1 cannot be told apart, so the segment at the
    // limit may be read again; nothing wraps around or panics.
    let got = drain(&mut hls);
    assert!(of_stream(&got, 0).len() >= 15);
}
