//! Choosing: which variant is played, when it changes, and which
//! audio rendition goes with it.
#![cfg(feature = "registry")]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use oxideav_core::{
    CodecId, CodecInfo, CodecParameters, CodecRegistry, Decoder, Demuxer, MediaType,
};
use oxideav_hls::select::{StartAt, VariantSelector};
use oxideav_hls::{HlsDemuxer, HlsError, HlsOptions};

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

/// A ladder of the two video renditions, without audio.
const VIDEO_ONLY: &str = "#EXTM3U\n\
    #EXT-X-STREAM-INF:BANDWIDTH=11168,RESOLUTION=64x48,CODECS=\"avc1.42c00a\"\nlow.m3u8\n\
    #EXT-X-STREAM-INF:BANDWIDTH=14944,RESOLUTION=96x72,CODECS=\"avc1.42c00b\"\nhigh.m3u8\n";

fn video_segments(store: &Store) -> Vec<String> {
    store
        .requested()
        .into_iter()
        .filter(|u| u.ends_with(".m4s") && !u.contains("audio"))
        .collect()
}

fn no_decoder(_: &CodecParameters) -> oxideav_core::Result<Box<dyn Decoder>> {
    Err(oxideav_core::Error::unsupported("not a real decoder"))
}

#[test]
fn variants_no_decoder_takes_are_not_played() {
    let store = Store::with_fixtures();
    // The higher variant claims HEVC (its segments are not asked for).
    let master = text("fmp4/master.m3u8").replace("avc1.42c00b", "hvc1.1.6.L60.B0");
    let uri = format!("{BASE}fmp4/claims.m3u8");
    store.put(&uri, master);
    let open = |options: HlsOptions| HlsDemuxer::open(&uri, store.fetcher(), options);

    // Nothing said about decoders: the highest with video.
    assert_eq!(open(HlsOptions::new()).unwrap().variant(), Some(1));
    // H.264 and AAC only: the lower one, before anything of the other
    // was fetched.
    store.clear_log();
    let decodable = Some(vec!["h264".to_owned(), "aac".to_owned()]);
    let hls = open(HlsOptions::new().with_decodable(decodable)).unwrap();
    assert_eq!(hls.variant(), Some(0));
    assert_eq!(
        hls.switchable_variants(),
        [0],
        "the audio-only variant is laid out differently"
    );
    assert!(!store.requested().iter().any(|u| u.contains("high")));
    // The same from a codec registry.
    let mut codecs = CodecRegistry::new();
    for id in ["h264", "aac"] {
        codecs.register(CodecInfo::new(CodecId::new(id)).decoder(no_decoder));
    }
    let hls = open(HlsOptions::new().with_decoders_of(&codecs)).unwrap();
    assert_eq!(hls.variant(), Some(0));
    // AAC only: the audio-only variant is what is left.
    let hls = open(HlsOptions::new().with_decodable(Some(vec!["aac".to_owned()]))).unwrap();
    assert_eq!(hls.variant(), Some(2));
    assert_eq!(hls.streams().len(), 1);
    assert_eq!(hls.streams()[0].params.media_type, MediaType::Audio);
    assert!(
        hls.audio_playlist().is_none(),
        "the rendition is the variant itself"
    );
    // Nothing decodable: said before anything is fetched.
    store.clear_log();
    let e = open(HlsOptions::new().with_decoders_of(&CodecRegistry::new())).unwrap_err();
    assert!(matches!(e, HlsError::NoPlayableVariant), "{e}");
    assert_eq!(store.requested(), ["fmp4/claims.m3u8"]);
    assert!(matches!(
        oxideav_core::Error::from(e),
        oxideav_core::Error::Unsupported(_)
    ));
}

#[test]
fn the_selector_picks_the_first_variant() {
    let store = Store::with_fixtures();
    let with = |selector: VariantSelector| {
        open_with(
            &store,
            "fmp4/master.m3u8",
            HlsOptions::new().with_selector(selector),
        )
        .variant()
    };
    assert_eq!(with(VariantSelector::new()), Some(1));
    assert_eq!(
        with(VariantSelector::new().with_start(StartAt::Lowest)),
        Some(0)
    );
    assert_eq!(
        with(VariantSelector::new().with_max_bandwidth(Some(12_000))),
        Some(0)
    );
    assert_eq!(with(VariantSelector::new().with_manual(Some(0))), Some(0));
    assert_eq!(
        with(VariantSelector::new().with_allow_audio_only(true)),
        Some(2)
    );
    // 0.8 x 15 kbit/s holds the 11 kbit/s variant only.
    assert_eq!(
        with(VariantSelector::new().with_start(StartAt::Bandwidth(15_000))),
        Some(0)
    );
}

#[test]
fn a_manual_change_happens_at_a_segment_boundary() {
    let store = Store::with_fixtures();
    // One segment is scheduled ahead (the default), so a change asked
    // for inside segment 0 takes effect after segment 1.
    let reference = drain(&mut open(&store, "fmp4/master.m3u8"));
    store.clear_log();
    let mut hls = open(&store, "fmp4/master.m3u8");
    assert_eq!(hls.variant(), Some(1));
    assert_eq!(
        hls.switchable_variants(),
        [0, 1],
        "the audio-only variant has its audio elsewhere"
    );
    assert_eq!(hls.stream_params_generation(), 1);
    let high = mp4_packets(concat(&HIGH));
    let low = mp4_packets(concat(&LOW));

    let mut got = vec![P::from(hls.next_packet().unwrap())];
    assert!(!hls.set_variant(Some(2)), "not one it can move to");
    assert!(!hls.set_variant(Some(9)));
    assert!(hls.set_variant(Some(0)));
    let mut generation_changed_at = None;
    loop {
        match hls.next_packet() {
            Ok(p) => {
                if generation_changed_at.is_none() && hls.stream_params_generation() == 2 {
                    generation_changed_at = Some(P::from(p.clone()));
                }
                got.push(p.into());
            }
            Err(e) if e.is_eof() => break,
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(hls.variant(), Some(0));
    assert_eq!(hls.stats().variant_switches, 1);
    // Two segments of the higher variant, then the lower one from the
    // same point of the presentation.
    let video = of_stream(&got, 0);
    assert_eq!(video[..10], high[..10]);
    assert_eq!(video[10..], low[10..]);
    assert_eq!(
        video_segments(&store)[..4],
        [
            "fmp4/high_0.m4s",
            "fmp4/high_1.m4s",
            "fmp4/low_2.m4s",
            "fmp4/low_3.m4s"
        ]
    );
    // The stream kept its index and took the new parameters with the
    // first packet of the new variant.
    assert_eq!(hls.streams()[0].params.width, Some(64));
    assert_eq!(hls.stream_params_generation(), 2);
    assert_eq!(generation_changed_at.unwrap(), low[10]);
    // The audio rendition is the same one: untouched.
    assert_eq!(of_stream(&got, 1), of_stream(&reference, 1));

    // Without read-ahead the change is at the very next boundary.
    let store = Store::with_fixtures();
    let mut hls = open_with(
        &store,
        "fmp4/master.m3u8",
        HlsOptions::new().with_read_ahead_segments(0),
    );
    let first = P::from(hls.next_packet().unwrap());
    assert!(hls.set_variant(Some(0)));
    let mut got = vec![first];
    got.extend(drain(&mut hls));
    let video = of_stream(&got, 0);
    assert_eq!(video[..5], high[..5]);
    assert_eq!(video[5..], low[5..]);

    // Handing the choice back keeps the variant that is playing.
    assert!(hls.set_variant(None));
    hls.seek_to(0, 0).unwrap();
    assert_eq!(of_stream(&drain(&mut hls), 0), low);
    assert_eq!(hls.variant(), Some(0));
}

#[test]
fn adaptive_switching_follows_the_measured_throughput() {
    let store = Store::with_fixtures();
    let clock = TestClock::new();
    store.put(&format!("{BASE}fmp4/video.m3u8"), VIDEO_ONLY);
    // The network: everything arrives in 10 ms, except one segment of
    // the higher variant, which takes 30 s.
    let ticking = clock.clone();
    store.set_hook(move |uri, _| {
        ticking.advance(if uri.ends_with("high_1.m4s") {
            Duration::from_secs(30)
        } else {
            Duration::from_millis(10)
        });
    });
    let options = HlsOptions::new()
        .with_adaptive(true)
        .with_read_ahead_segments(0)
        .with_selector(VariantSelector::new().with_start(StartAt::Lowest))
        .with_clock(Arc::new(clock.clone()));
    let mut hls = open_with(&store, "fmp4/video.m3u8", options);
    assert_eq!(hls.variant(), Some(0), "nothing measured yet: the lowest");
    let fast = hls.throughput().unwrap();
    assert!(fast > 500_000, "{fast}");

    let got = drain(&mut hls);
    // Segment 0 came fast: up. Segment 1 crawled: down, and it stays
    // down while the estimate recovers.
    assert_eq!(
        video_segments(&store),
        [
            "fmp4/low_0.m4s",
            "fmp4/high_1.m4s",
            "fmp4/low_2.m4s",
            "fmp4/low_3.m4s"
        ]
    );
    assert_eq!(hls.stats().variant_switches, 2);
    assert_eq!(hls.stream_params_generation(), 3);
    assert!(hls.throughput().unwrap() < 11_168, "{:?}", hls.throughput());
    // Every frame of the presentation exactly once, whichever variant
    // it came from.
    let low = mp4_packets(concat(&LOW));
    let high = mp4_packets(concat(&HIGH));
    assert_eq!(got[..5], low[..5]);
    assert_eq!(got[5..10], high[5..10]);
    assert_eq!(got[10..], low[10..]);
    let pts: Vec<i64> = got.iter().map(|p| p.pts.unwrap()).collect();
    let step = pts[1] - pts[0];
    assert!(pts.windows(2).all(|w| w[1] - w[0] == step), "{pts:?}");

    // The same network without `adaptive`: the first choice stands.
    let store = Store::with_fixtures();
    store.put(&format!("{BASE}fmp4/video.m3u8"), VIDEO_ONLY);
    let options =
        HlsOptions::new().with_selector(VariantSelector::new().with_start(StartAt::Lowest));
    let mut hls = open_with(&store, "fmp4/video.m3u8", options);
    assert_eq!(drain(&mut hls), low);
    assert_eq!(hls.stats().variant_switches, 0);
    // Turned on later, it takes effect from the next boundary.
    hls.seek_to(0, 0).unwrap();
    hls.set_adaptive(true);
    let again = drain(&mut hls);
    assert_eq!(again.len(), 20);
    assert_eq!(hls.variant(), Some(1), "an in-memory fetch is fast");
}

#[test]
fn a_variant_whose_playlist_is_gone_is_not_moved_to() {
    let store = Store::with_fixtures();
    store.put(&format!("{BASE}fmp4/video.m3u8"), VIDEO_ONLY);
    let mut hls = open_with(
        &store,
        "fmp4/video.m3u8",
        HlsOptions::new().with_read_ahead_segments(0),
    );
    assert_eq!(hls.variant(), Some(1));
    store.remove(&format!("{BASE}fmp4/low.m3u8"));
    assert!(hls.set_variant(Some(0)));
    assert_eq!(drain(&mut hls), mp4_packets(concat(&HIGH)));
    assert_eq!(hls.variant(), Some(1));
    assert_eq!(hls.stats().variant_switches, 0);
}

#[test]
fn audio_rendition_by_language() {
    let store = Store::with_fixtures();
    store.put(
        &format!("{BASE}fmp4/audio_fr.m3u8"),
        fixture("fmp4/audio.m3u8"),
    );
    store.put(
        &format!("{BASE}fmp4/audio_de.m3u8"),
        fixture("fmp4/audio.m3u8"),
    );
    let uri = format!("{BASE}fmp4/languages.m3u8");
    store.put(
        &uri,
        "#EXTM3U\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"Français\",LANGUAGE=\"fr-FR\",AUTOSELECT=YES,URI=\"audio_fr.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"Deutsch\",LANGUAGE=\"de\",AUTOSELECT=YES,URI=\"audio_de.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=14944,CODECS=\"avc1.42c00b,mp4a.40.2\",AUDIO=\"aud\"\nhigh.m3u8\n",
    );
    let pick = |languages: &[&str]| {
        store.clear_log();
        let options =
            HlsOptions::new().with_languages(languages.iter().map(|s| s.to_string()).collect());
        let hls = HlsDemuxer::open(&uri, store.fetcher(), options).unwrap();
        let name = hls.audio_rendition().unwrap().name.clone();
        let playlists: Vec<_> = store
            .requested()
            .into_iter()
            .filter(|u| u.contains("audio") && u.ends_with(".m3u8"))
            .collect();
        assert_eq!(
            playlists.len(),
            1,
            "only the rendition that is played is loaded"
        );
        (name, playlists[0].clone())
    };
    assert_eq!(
        pick(&[]),
        ("English".to_owned(), "fmp4/audio.m3u8".to_owned())
    );
    assert_eq!(
        pick(&["fr"]),
        ("Français".to_owned(), "fmp4/audio_fr.m3u8".to_owned())
    );
    assert_eq!(
        pick(&["ja", "de-AT"]),
        ("Deutsch".to_owned(), "fmp4/audio_de.m3u8".to_owned())
    );
    assert_eq!(
        pick(&["ja"]),
        ("English".to_owned(), "fmp4/audio.m3u8".to_owned())
    );
}

#[test]
fn audio_inside_the_variant_needs_no_second_playlist() {
    let store = Store::with_fixtures();
    let uri = format!("{BASE}ts/master.m3u8");
    // An AUDIO group whose rendition has no URI: the audio is in the
    // variant's own segments (§4.3.4.2.1).
    store.put(
        &uri,
        "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"main\",DEFAULT=YES\n\
         #EXT-X-STREAM-INF:BANDWIDTH=40000,CODECS=\"avc1.42c00a,mp4a.40.2\",AUDIO=\"a\"\nmedia.m3u8\n",
    );
    let mut hls = HlsDemuxer::open(&uri, store.fetcher(), HlsOptions::new()).unwrap();
    assert!(hls.audio_playlist().is_none());
    assert_eq!(hls.streams().len(), 2);
    let want = ts_packets(concat(&["ts/s0.ts", "ts/s1.ts", "ts/s2.ts", "ts/s3.ts"]));
    assert_eq!(drain(&mut hls).len(), want.len());
}

/// Renditions may count time in different units. The stream keeps the
/// time base it was announced with; packets of the other rendition are
/// converted to it.
#[test]
fn a_variant_with_another_time_scale_keeps_the_streams_time_base() {
    let store = Store::with_fixtures();
    let uri = format!("{BASE}fmp4/scales.m3u8");
    store.put(
        &uri,
        "#EXTM3U\n\
         #EXT-X-STREAM-INF:BANDWIDTH=11168,RESOLUTION=64x48,CODECS=\"avc1.42c00a\"\nlow.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=11200,RESOLUTION=64x48,CODECS=\"avc1.42c00a\"\n../fmp4_90k/media.m3u8\n",
    );
    // The same pictures, timed in 1/90000 s.
    let other = mp4_packets(concat(&[
        "fmp4_90k/init.mp4",
        "fmp4_90k/v_0.m4s",
        "fmp4_90k/v_1.m4s",
        "fmp4_90k/v_2.m4s",
        "fmp4_90k/v_3.m4s",
    ]));
    let low = mp4_packets(concat(&LOW));
    assert_eq!(other[1].pts.unwrap() - other[0].pts.unwrap(), 18_000);
    assert_eq!(low[1].pts.unwrap() - low[0].pts.unwrap(), 2_048);

    let options = HlsOptions::new()
        .with_read_ahead_segments(0)
        .with_selector(VariantSelector::new().with_start(StartAt::Lowest));
    let mut hls = HlsDemuxer::open(&uri, store.fetcher(), options).unwrap();
    let time_base = hls.streams()[0].time_base;
    assert_eq!((time_base.0.num, time_base.0.den), (1, 10_240));
    let mut got = Vec::new();
    for _ in 0..5 {
        got.push(hls.next_packet().unwrap());
    }
    assert!(hls.set_variant(Some(1)));
    while let Some(p) = hls.read_packet().unwrap() {
        got.push(p);
    }
    assert_eq!(hls.variant(), Some(1));
    assert_eq!(
        hls.streams()[0].time_base,
        time_base,
        "announced once, kept"
    );
    assert_eq!(got.len(), 20);
    for (i, p) in got.iter().enumerate() {
        assert_eq!(p.time_base, time_base, "packet {i}");
        let source = if i < 5 { &low[i] } else { &other[i] };
        assert_eq!(p.data, source.data, "packet {i}");
        assert_eq!(p.duration, Some(2_048), "18000/90000 s is 2048/10240 s");
    }
    // Each rendition's own timestamps, in the stream's unit. (This
    // second rendition was made in a run of its own and starts 46 ms
    // earlier than the first; a ladder made in one go lines up.)
    for (i, p) in got.iter().enumerate() {
        let want = if i < 5 {
            low[i].pts.unwrap()
        } else {
            other[i].pts.unwrap() * 10_240 / 90_000
        };
        assert_eq!(p.pts, Some(want), "packet {i}");
        assert_eq!(p.dts, Some(want), "packet {i}");
    }
    assert_eq!(other[5].pts.unwrap() % 225, 0, "an exact conversion");
}
