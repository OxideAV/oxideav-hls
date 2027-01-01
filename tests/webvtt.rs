//! Generated WebVTT segments read through HLS, with no external tools.
#![cfg(feature = "registry")]

mod common;
use common::{BASE, Store};
use oxideav_core::{Demuxer, MediaType, TimeBase};
use oxideav_hls::{HlsDemuxer, HlsOptions};

fn open(store: &Store, name: &str) -> HlsDemuxer {
    HlsDemuxer::open(
        &format!("{BASE}{name}"),
        store.fetcher(),
        HlsOptions::new().with_read_ahead_segments(0),
    )
    .unwrap()
}

fn subtitles(parts: &[&str]) -> Store {
    let store = Store::new();
    let mut playlist = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:1\n");
    for (n, text) in parts.iter().enumerate() {
        store.put(&format!("{BASE}{n}.vtt"), text.as_bytes());
        playlist.push_str(&format!("#EXTINF:1,\n{n}.vtt\n"));
    }
    store.put(
        &format!("{BASE}captions.m3u8"),
        format!("{playlist}#EXT-X-ENDLIST\n"),
    );
    store
}

#[test]
fn silent_segments_announce_a_stream_without_reading_the_playlist_ahead() {
    let store = subtitles(&[
        "WEBVTT\n\n",
        "WEBVTT\n\nNOTE nothing here\n\n",
        "\u{feff}WEBVTT language\r\n\r\nintro\r\n00:02.500 --> 00:02.850 align:end\r\n<i>two</i>\r\nlines\r\n",
    ]);
    let mut d = open(&store, "captions.m3u8");
    let info = &d.streams()[0];
    assert_eq!(info.params.media_type, MediaType::Subtitle);
    assert_eq!(info.params.codec_id.as_str(), "webvtt");
    assert_eq!(info.time_base, TimeBase::new(1, 90_000));
    assert_eq!(info.duration, Some(270_000));
    assert!(!store.requested().iter().any(|p| p.ends_with("1.vtt")));
    let packet = d.next_packet().unwrap();
    assert_eq!(
        (packet.pts, packet.dts, packet.duration),
        (Some(225000), Some(225000), Some(31500))
    );
    assert_eq!(
        packet.data,
        b"intro\n00:02.500 --> 00:02.850 align:end\n<i>two</i>\nlines"
    );
    assert!(d.read_packet().unwrap().is_none());
    assert_eq!(d.seek_to(0, 180000).unwrap(), 225000);
    assert_eq!(d.next_packet().unwrap().data, packet.data);
}

#[test]
fn overlapping_cues_survive_map_changes_and_wrap_exactly_once() {
    // The first MPEG timestamp is half a second before the 33-bit wrap.
    let store = subtitles(&[
        "WEBVTT\nX-TIMESTAMP-MAP=LOCAL:00:00:00.000,MPEGTS:8589889592\n\n00:00.750 --> 00:01.500\nheld\n\n",
        "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:45000,LOCAL:00:01.000\n\n00:00.750 --> 00:01.500\nheld\n\n00:01.250 --> 00:01.750\nnew\n\n",
    ]);
    let mut d = open(&store, "captions.m3u8");
    let wrap = 1i64 << 33;
    let p = d.next_packet().unwrap();
    assert_eq!(p.pts, Some(wrap + 22500));
    assert_eq!(p.duration, Some(67500));
    assert_eq!(d.next_packet().unwrap().pts, Some(wrap + 67500));
    assert!(d.read_packet().unwrap().is_none());
    // Landing in segment two must re-emit its active crossing cue.
    assert_eq!(d.seek_to(0, wrap + 45000).unwrap(), wrap + 22500);
    assert_eq!(d.next_packet().unwrap().data, p.data);
}

#[test]
fn an_initialization_section_supplies_a_shared_header_after_seeking() {
    let store = subtitles(&[
        "00:00.500 --> 00:01.000\none",
        "00:01.250 --> 00:01.900\ntwo",
    ]);
    let url = format!("{BASE}captions.m3u8");
    let playlist = String::from_utf8(store.get(&url)).unwrap().replacen(
        "#EXTINF:",
        "#EXT-X-MAP:URI=\"header.vtt\"\n#EXTINF:",
        1,
    );
    store.put(&url, playlist);
    store.put(
        &format!("{BASE}header.vtt"),
        "WEBVTT\nX-TIMESTAMP-MAP=LOCAL:00:01.000,MPEGTS:900007\n\n",
    );
    let mut d = open(&store, "captions.m3u8");
    assert_eq!(d.next_packet().unwrap().pts, Some(855007));
    assert_eq!(d.next_packet().unwrap().pts, Some(922507));
    assert_eq!(d.seek_to(0, 810007).unwrap(), 855007);
    assert_eq!(
        store
            .requested()
            .iter()
            .filter(|p| p.ends_with("header.vtt"))
            .count(),
        1
    );
}

#[test]
fn repeated_cues_keep_their_multiplicity_and_unrelated_bad_blocks_are_ignored() {
    let body = "WEBVTT\n\nNOTE example\n00:00.100 --> 00:00.400\ncomment\n\nSTYLE\n::cue {color:lime}\n\n00:62.000 --> 00:01.100\nbad\n\n00:00.900 --> 00:01.250\nsame\n\n00:00.900 --> 00:01.250\nsame\n\n";
    let store = subtitles(&[body, body]);
    let mut d = open(&store, "captions.m3u8");
    for _ in 0..2 {
        assert_eq!(d.next_packet().unwrap().pts, Some(81000));
    }
    assert!(d.read_packet().unwrap().is_none());
}

#[test]
fn malformed_time_maps_are_not_silently_ignored() {
    for value in [
        "LOCAL:00:00.000",
        "LOCAL:00:00.000,MPEGTS:8589934592",
        "MPEGTS:-1,LOCAL:00:00.000",
        "MPEGTS:0,LOCAL:00:99.000",
        "LOCAL:0,MPEGTS:1",
        "MPEGTS:42,MPEGTS:1,LOCAL:00:00.000",
    ] {
        let store = subtitles(&[&format!("WEBVTT\nX-TIMESTAMP-MAP={value}\n\n")]);
        let err = HlsDemuxer::open(
            &format!("{BASE}captions.m3u8"),
            store.fetcher(),
            HlsOptions::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("X-TIMESTAMP-MAP"), "{err}");
    }
}
