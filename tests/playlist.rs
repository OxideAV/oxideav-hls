//! The playlist model against the examples of RFC 8216 §8 and against
//! what the RFC says a client must refuse.

use std::time::Duration;

use oxideav_hls::{
    ByteRange, ClosedCaptions, DateTime, HdcpLevel, KeyMethod, ParseOptions, Playlist,
    PlaylistErrorKind as Kind, PlaylistType, RenditionType, Resolution, VideoRange,
};

fn media(text: &str) -> oxideav_hls::MediaPlaylist {
    Playlist::parse(text)
        .unwrap_or_else(|e| panic!("{e}\n{text}"))
        .into_media()
        .expect("a media playlist")
}

fn multivariant(text: &str) -> oxideav_hls::MultivariantPlaylist {
    Playlist::parse(text)
        .unwrap_or_else(|e| panic!("{e}\n{text}"))
        .into_multivariant()
        .expect("a multivariant playlist")
}

fn kind(text: &str) -> Kind {
    Playlist::parse(text).expect_err(text).kind()
}

/// Written and read back, a playlist is the same value.
fn round_trip(p: &Playlist) {
    let text = p.to_string();
    let again = Playlist::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    assert_eq!(&again, p, "{text}");
    assert_eq!(again.to_string(), text);
}

#[test]
fn rfc_8_1_simple_media_playlist() {
    let m = media(
        "#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXT-X-VERSION:3\n#EXTINF:9.009,\n\
         http://media.example.com/first.ts\n#EXTINF:9.009,\nhttp://media.example.com/second.ts\n\
         #EXTINF:3.003,\nhttp://media.example.com/third.ts\n#EXT-X-ENDLIST\n",
    );
    assert_eq!(m.version, Some(3));
    assert_eq!(m.target_duration, Duration::from_secs(10));
    assert_eq!(m.segments.len(), 3);
    assert!(m.end_list && !m.is_live());
    assert_eq!(m.duration(), Duration::from_millis(21_021));
    assert_eq!(m.segments[2].media_sequence, 2);
    assert_eq!(
        m.start_times(),
        [0, 9_009, 18_018, 21_021].map(Duration::from_millis)
    );
    assert_eq!(m.segment_at(Duration::ZERO), Some((0, Duration::ZERO)));
    assert_eq!(
        m.segment_at(Duration::from_millis(9_009)),
        Some((1, Duration::ZERO))
    );
    assert_eq!(
        m.segment_at(Duration::from_millis(20_000)),
        Some((2, Duration::from_millis(1_982)))
    );
    assert_eq!(
        m.segment_at(Duration::from_secs(999)),
        Some((2, Duration::from_millis(3_003)))
    );
    round_trip(&Playlist::Media(m));
}

#[test]
fn rfc_8_2_live_playlist() {
    let m = media(
        "#EXTM3U\r\n#EXT-X-VERSION:3\r\n#EXT-X-TARGETDURATION:8\r\n#EXT-X-MEDIA-SEQUENCE:2680\r\n\r\n\
         #EXTINF:7.975,\r\nhttps://priv.example.com/fileSequence2680.ts\r\n\
         #EXTINF:7.941,\r\nhttps://priv.example.com/fileSequence2681.ts\r\n\
         #EXTINF:7.975,\r\nhttps://priv.example.com/fileSequence2682.ts\r\n",
    );
    assert!(m.is_live());
    assert_eq!(m.media_sequence, 2680);
    assert_eq!(
        m.segments
            .iter()
            .map(|s| s.media_sequence)
            .collect::<Vec<_>>(),
        [2680, 2681, 2682]
    );
    assert_eq!(m.index_of_sequence(2681), Some(1));
    assert_eq!(m.index_of_sequence(2679), None);
    assert_eq!(m.index_of_sequence(2683), None);
    // Shorter than three target durations: start at the beginning.
    assert_eq!(m.live_start_index(), Some(0));
    round_trip(&Playlist::Media(m));
}

#[test]
fn rfc_8_3_encrypted_segments() {
    let m = media(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-MEDIA-SEQUENCE:7794\n#EXT-X-TARGETDURATION:15\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"https://priv.example.com/key.php?r=52\"\n\
         #EXTINF:2.833,\nhttp://media.example.com/fileSequence52-A.ts\n\
         #EXTINF:15.0,\nhttp://media.example.com/fileSequence52-B.ts\n\
         #EXTINF:13.333,\nhttp://media.example.com/fileSequence52-C.ts\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"https://priv.example.com/key.php?r=53\"\n\
         #EXTINF:15.0,\nhttp://media.example.com/fileSequence53-A.ts\n",
    );
    let uris: Vec<_> = m
        .segments
        .iter()
        .map(|s| s.key().unwrap().uri.as_deref().unwrap())
        .collect();
    assert_eq!(uris[0], "https://priv.example.com/key.php?r=52");
    assert_eq!(uris[2], uris[0]);
    assert_eq!(uris[3], "https://priv.example.com/key.php?r=53");
    let key = m.segments[1].key().unwrap();
    assert_eq!(key.method, KeyMethod::Aes128);
    assert_eq!(key.keyformat(), "identity");
    // §5.2: no IV attribute, so the Media Sequence Number is the IV.
    let mut iv = [0u8; 16];
    iv[14..].copy_from_slice(&7795u16.to_be_bytes());
    assert_eq!(key.iv_for(m.segments[1].media_sequence), iv);
    round_trip(&Playlist::Media(m));
}

#[test]
fn rfc_8_4_and_8_5_variants() {
    let mv = multivariant(
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1280000,AVERAGE-BANDWIDTH=1000000\n\
         http://example.com/low.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=2560000,AVERAGE-BANDWIDTH=2000000\nhttp://example.com/mid.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=7680000,AVERAGE-BANDWIDTH=6000000\nhttp://example.com/hi.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=65000,CODECS=\"mp4a.40.5\"\nhttp://example.com/audio-only.m3u8\n",
    );
    assert_eq!(mv.variants.len(), 4);
    assert_eq!(mv.variants[1].bandwidth, 2_560_000);
    assert_eq!(mv.variants[1].average_bandwidth, Some(2_000_000));
    assert_eq!(mv.variants[3].codecs()[0].id, Some("aac"));
    round_trip(&Playlist::Multivariant(mv));

    let mv = multivariant(
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1280000\nlow/audio-video.m3u8\n\
         #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=86000,URI=\"low/iframe.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=2560000\nmid/audio-video.m3u8\n\
         #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=150000,URI=\"mid/iframe.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=65000,CODECS=\"mp4a.40.5\"\naudio-only.m3u8\n",
    );
    assert_eq!(mv.variants.len(), 3);
    assert_eq!(mv.i_frame_variants.len(), 2);
    assert_eq!(mv.i_frame_variants[1].bandwidth, 150_000);
    assert_eq!(
        mv.i_frame_variants[1]
            .resolved_uri("http://h/p/master.m3u8")
            .unwrap(),
        "http://h/p/mid/iframe.m3u8"
    );
    round_trip(&Playlist::Multivariant(mv));
}

#[test]
fn rfc_8_6_alternative_audio() {
    let mv = multivariant(
        "#EXTM3U\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"English\",DEFAULT=YES,AUTOSELECT=YES,LANGUAGE=\"en\",URI=\"main/english-audio.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"Deutsch\",DEFAULT=NO,AUTOSELECT=YES,LANGUAGE=\"de\",URI=\"main/german-audio.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"Commentary\",DEFAULT=NO,AUTOSELECT=NO,LANGUAGE=\"en\",URI=\"commentary/audio-only.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1280000,CODECS=\"avc1.4d401e,mp4a.40.2\",AUDIO=\"aac\"\nlow/video-only.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=65000,CODECS=\"mp4a.40.5\",AUDIO=\"aac\"\nmain/english-audio.m3u8\n",
    );
    assert_eq!(mv.renditions.len(), 3);
    let v = &mv.variants[0];
    let names: Vec<_> = mv.audio_renditions(v).map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["English", "Deutsch", "Commentary"]);
    let de = &mv.renditions[1];
    assert_eq!(de.media_type, RenditionType::Audio);
    assert_eq!(de.language.as_deref(), Some("de"));
    assert!(de.autoselect && !de.default && !de.forced);
    assert_eq!(
        de.resolved_uri("https://cdn.example/x/master.m3u8"),
        Some(Ok("https://cdn.example/x/main/german-audio.m3u8".to_owned()))
    );
    assert_eq!(mv.group(RenditionType::Video, "aac").count(), 0);
    round_trip(&Playlist::Multivariant(mv));
}

#[test]
fn every_stream_inf_and_media_attribute() {
    let mv = multivariant(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n\
         #EXT-X-START:TIME-OFFSET=-12.5,PRECISE=YES\n\
         #EXT-X-SESSION-DATA:DATA-ID=\"com.example.lyrics\",URI=\"lyrics.json\"\n\
         #EXT-X-SESSION-DATA:DATA-ID=\"com.example.title\",LANGUAGE=\"en\",VALUE=\"This is an example\"\n\
         #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"skd://key1\",KEYFORMAT=\"com.apple.streamingkeydelivery\",KEYFORMATVERSIONS=\"1\"\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"surround\",NAME=\"English 5.1\",LANGUAGE=\"en\",ASSOC-LANGUAGE=\"en-US\",CHANNELS=\"6\",CHARACTERISTICS=\"public.accessibility.describes-video\",URI=\"a/en51.m3u8\",X-FUTURE=\"y\"\n\
         #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English (Forced)\",LANGUAGE=\"en\",FORCED=YES,URI=\"s/en_forced.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=CLOSED-CAPTIONS,GROUP-ID=\"cc\",NAME=\"CC\",INSTREAM-ID=\"SERVICE3\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=8000000,AVERAGE-BANDWIDTH=6500000,CODECS=\"hvc1.2.4.L123.B0,ec-3\",RESOLUTION=1920x1080,FRAME-RATE=59.940,HDCP-LEVEL=TYPE-0,VIDEO-RANGE=PQ,AUDIO=\"surround\",SUBTITLES=\"subs\",CLOSED-CAPTIONS=\"cc\",SCORE=2.5\n\
         v/1080p.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=900000,CLOSED-CAPTIONS=NONE,VIDEO=\"angles\"\n\
         v/360p.m3u8\n\
         #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=300000,CODECS=\"hvc1.2.4.L123.B0\",RESOLUTION=1920x1080,HDCP-LEVEL=NONE,VIDEO-RANGE=SDR,VIDEO=\"angles\",URI=\"v/1080p_iframe.m3u8\"\n",
    );
    assert_eq!(mv.version, Some(7));
    assert!(mv.independent_segments);
    let start = mv.start.unwrap();
    assert_eq!((start.time_offset, start.precise), (-12.5, true));
    assert_eq!(mv.session_data[0].uri.as_deref(), Some("lyrics.json"));
    assert_eq!(
        mv.session_data[1].value.as_deref(),
        Some("This is an example")
    );
    assert_eq!(mv.session_keys[0].method, KeyMethod::SampleAes);
    assert_eq!(
        mv.session_keys[0].keyformat(),
        "com.apple.streamingkeydelivery"
    );

    let a = &mv.renditions[0];
    assert_eq!(a.channel_count(), Some(6));
    assert_eq!(a.assoc_language.as_deref(), Some("en-US"));
    assert_eq!(
        a.characteristics.as_deref(),
        Some("public.accessibility.describes-video")
    );
    assert_eq!(
        a.other_attributes,
        [("X-FUTURE".to_owned(), "\"y\"".to_owned())]
    );
    assert!(mv.renditions[1].forced);
    assert_eq!(mv.renditions[2].media_type, RenditionType::ClosedCaptions);
    assert_eq!(mv.renditions[2].instream_id.as_deref(), Some("SERVICE3"));
    assert_eq!(mv.renditions[2].uri, None);

    let v = &mv.variants[0];
    assert_eq!(v.resolution, Some(Resolution::new(1920, 1080)));
    assert_eq!(v.frame_rate, Some(59.94));
    assert_eq!(v.hdcp_level, Some(HdcpLevel::Type0));
    assert_eq!(v.video_range, Some(VideoRange::Pq));
    assert_eq!(v.subtitles.as_deref(), Some("subs"));
    assert_eq!(v.closed_captions, Some(ClosedCaptions::Group("cc".into())));
    assert_eq!(v.other_attributes, [("SCORE".to_owned(), "2.5".to_owned())]);
    assert_eq!(
        v.codecs().iter().map(|c| c.id).collect::<Vec<_>>(),
        [Some("h265"), Some("eac3")]
    );
    assert_eq!(mv.subtitle_renditions(v).count(), 1);
    assert_eq!(mv.variants[1].closed_captions, Some(ClosedCaptions::None));
    assert_eq!(mv.variants[1].video.as_deref(), Some("angles"));
    let i = &mv.i_frame_variants[0];
    assert_eq!(i.hdcp_level, Some(HdcpLevel::None));
    assert_eq!(i.video_range, Some(VideoRange::Sdr));
    assert_eq!(i.codecs()[0].id, Some("h265"));
    round_trip(&Playlist::Multivariant(mv));
}

#[test]
fn every_media_playlist_tag() {
    let m = media(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:100\n\
         #EXT-X-DISCONTINUITY-SEQUENCE:4\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-INDEPENDENT-SEGMENTS\n\
         #EXT-X-START:TIME-OFFSET=3\n\
         #EXT-X-PART-INF:PART-TARGET=1.0\n\
         # a comment\n\
         #EXT-X-MAP:URI=\"main.mp4\",BYTERANGE=\"720@0\"\n\
         #EXT-X-PROGRAM-DATE-TIME:2024-05-01T10:00:00.000Z\n\
         #EXTINF:6.000,first\n#EXT-X-BYTERANGE:1000@720\nmain.mp4\n\
         #EXTINF:6,\n#EXT-X-BYTERANGE:1500\nmain.mp4\n\
         #EXT-X-DATERANGE:ID=\"ad1\",CLASS=\"ads\",START-DATE=\"2024-05-01T10:00:12Z\",DURATION=30.5,PLANNED-DURATION=30,X-COM-EXAMPLE-AD-ID=\"XYZ123\",SCTE35-OUT=0xFC30\n\
         #EXT-X-DATERANGE:ID=\"broken\",START-DATE=\"yesterday\"\n\
         #EXT-X-DISCONTINUITY\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"k1\",IV=0x00000000000000000000000000000ABC\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://k\",KEYFORMAT=\"com.apple.streamingkeydelivery\",KEYFORMATVERSIONS=\"1/2\"\n\
         #EXT-X-MAP:URI=\"ad.mp4\"\n\
         #EXTINF:4.5,\nad0.m4s\n\
         #EXT-X-KEY:METHOD=NONE\n\
         #EXT-X-DISCONTINUITY\n\
         #EXTINF:6.0,\n#EXT-X-BYTERANGE:10@5000\nmain.mp4\n\
         #EXTINF:6.0,\n#EXT-X-BYTERANGE:20\nmain.mp4\n",
    );
    assert_eq!(m.media_sequence, 100);
    assert_eq!(m.discontinuity_sequence, 4);
    assert_eq!(m.playlist_type, Some(PlaylistType::Event));
    assert!(m.independent_segments && m.is_live() && !m.i_frames_only);
    assert_eq!(m.start_position(), Some(Duration::from_secs(3)));
    assert_eq!(m.unknown_tags, ["#EXT-X-PART-INF:PART-TARGET=1.0"]);

    let s = &m.segments;
    assert_eq!(s.len(), 5);
    assert_eq!(s[0].title.as_deref(), Some("first"));
    assert_eq!(s[0].byte_range, Some(ByteRange::new(720, 1000)));
    // No offset: continues the previous range of the same resource.
    assert_eq!(s[1].byte_range, Some(ByteRange::new(1720, 1500)));
    assert_eq!(s[2].byte_range, None);
    assert_eq!(s[3].byte_range, Some(ByteRange::new(5000, 10)));
    assert_eq!(s[4].byte_range, Some(ByteRange::new(5010, 20)));
    assert_eq!(
        s.iter()
            .map(|x| x.discontinuity_sequence)
            .collect::<Vec<_>>(),
        [4, 4, 5, 6, 6]
    );
    assert_eq!(
        s.iter().map(|x| x.discontinuity).collect::<Vec<_>>(),
        [false, false, true, true, false]
    );

    let map0 = s[0].map.as_ref().unwrap();
    assert_eq!(
        (map0.uri.as_str(), map0.byte_range),
        ("main.mp4", Some(ByteRange::new(0, 720)))
    );
    assert!(map0.keys.is_empty());
    let map2 = s[2].map.as_ref().unwrap();
    assert_eq!((map2.uri.as_str(), map2.byte_range), ("ad.mp4", None));
    assert_eq!(map2.keys.len(), 2, "the map is under the keys in force");
    assert!(std::sync::Arc::ptr_eq(map2, s[4].map.as_ref().unwrap()));

    assert!(s[0].key().is_none());
    assert_eq!(s[2].keys.len(), 2);
    let k = s[2].key().unwrap();
    assert_eq!(k.method, KeyMethod::Aes128);
    assert_eq!(k.iv_for(999)[14..], [0x0A, 0xBC]);
    assert_eq!(s[2].keys[1].keyformatversions.as_deref(), Some("1/2"));
    assert!(s[3].keys.is_empty() && s[3].key().is_none());

    // Dates: written on the first, extrapolated forward, not across a
    // discontinuity.
    let t0 = DateTime::parse("2024-05-01T10:00:00.000Z").unwrap();
    assert_eq!(m.program_date_time(0), Some(t0));
    assert_eq!(
        m.program_date_time(1),
        Some(t0.plus(Duration::from_secs(6)))
    );
    assert_eq!(m.program_date_time(2), None);
    assert_eq!(m.program_date_time(9), None);

    assert_eq!(m.date_ranges.len(), 1, "the malformed one is ignored");
    let d = &m.date_ranges[0];
    assert_eq!((d.id.as_str(), d.class.as_deref()), ("ad1", Some("ads")));
    assert_eq!((d.duration, d.planned_duration), (Some(30.5), Some(30.0)));
    assert_eq!(
        d.other_attributes,
        [
            ("X-COM-EXAMPLE-AD-ID".to_owned(), "\"XYZ123\"".to_owned()),
            ("SCTE35-OUT".to_owned(), "0xFC30".to_owned())
        ]
    );
    round_trip(&Playlist::Media(m));
}

#[test]
fn dates_extrapolate_backward_from_the_first_tag() {
    let m = media(
        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\na\n#EXTINF:2.5,\nb\n\
         #EXT-X-PROGRAM-DATE-TIME:2024-05-01T10:00:10+02:00\n#EXTINF:4,\nc\n#EXTINF:4,\nd\n",
    );
    let t = DateTime::parse("2024-05-01T10:00:10+02:00").unwrap();
    assert_eq!(m.program_date_time(2), Some(t));
    assert_eq!(
        m.program_date_time(1),
        Some(t.minus(Duration::from_millis(2_500)))
    );
    assert_eq!(
        m.program_date_time(0),
        Some(t.minus(Duration::from_millis(6_500)))
    );
    assert_eq!(m.program_date_time(3), Some(t.plus(Duration::from_secs(4))));
    assert_eq!(
        m.program_date_time(0).unwrap().to_string(),
        "2024-05-01T10:00:03.500+02:00"
    );
}

#[test]
fn start_and_live_edge() {
    let mut text = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-START:TIME-OFFSET=-10\n");
    for i in 0..10 {
        text.push_str(&format!("#EXTINF:4,\ns{i}.ts\n"));
    }
    let m = media(&text);
    assert_eq!(m.duration(), Duration::from_secs(40));
    assert_eq!(m.start_position(), Some(Duration::from_secs(30)));
    // Three target durations (12 s) from the end: the segment at 28 s.
    assert_eq!(m.live_start_index(), Some(7));
    let m = m.with_start(Some(oxideav_hls::Start::new(1e9)));
    assert_eq!(m.start_position(), Some(Duration::from_secs(40)));
    let m = m.with_start(Some(oxideav_hls::Start::new(-1e9)));
    assert_eq!(m.start_position(), Some(Duration::ZERO));
    let empty = media("#EXTM3U\n#EXT-X-TARGETDURATION:4\n");
    assert_eq!(empty.live_start_index(), None);
    assert_eq!(empty.segment_at(Duration::ZERO), None);
    assert_eq!(empty.duration(), Duration::ZERO);
}

#[test]
fn i_frames_only_vod() {
    let m = media(
        "#EXTM3U\n#EXT-X-VERSION:4\n#EXT-X-TARGETDURATION:5\n#EXT-X-PLAYLIST-TYPE:VOD\n\
         #EXT-X-I-FRAMES-ONLY\n#EXTINF:4.12,\n#EXT-X-BYTERANGE:9400@376\nsegment1.ts\n\
         #EXTINF:3.56,\n#EXT-X-BYTERANGE:7144@47000\nsegment1.ts\n",
    );
    assert!(m.i_frames_only);
    assert_eq!(m.playlist_type, Some(PlaylistType::Vod));
    assert!(!m.is_live(), "VOD needs no reload even without ENDLIST");
    round_trip(&Playlist::Media(m));
}

#[test]
fn what_a_client_must_refuse() {
    let head = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n";
    for (text, want) in [
        (String::new(), Kind::MissingHeader),
        (
            "#EXT-X-TARGETDURATION:4\n#EXTM3U\n".into(),
            Kind::MissingHeader,
        ),
        (" #EXTM3U\n".into(), Kind::MissingHeader),
        (
            "\u{FEFF}#EXTM3U\n#EXT-X-TARGETDURATION:4\n".into(),
            Kind::ByteOrderMark,
        ),
        (
            format!("{head}#EXTINF:4,\na\u{1}.ts\n"),
            Kind::ControlCharacter,
        ),
        (
            format!("{head}#EXTINF:4,\ta\nb.ts\n"),
            Kind::ControlCharacter,
        ),
        (
            format!("{head}#EXTINF:4,\na\u{85}.ts\n"),
            Kind::ControlCharacter,
        ),
        // §4.3.1.2: more than one EXT-X-VERSION.
        (
            format!("{head}#EXT-X-VERSION:3\n#EXT-X-VERSION:4\n"),
            Kind::DuplicateTag,
        ),
        // §4.3.5: these MUST NOT appear more than once.
        (
            format!("{head}#EXT-X-INDEPENDENT-SEGMENTS\n#EXT-X-INDEPENDENT-SEGMENTS\n"),
            Kind::DuplicateTag,
        ),
        (
            format!("{head}#EXT-X-START:TIME-OFFSET=1\n#EXT-X-START:TIME-OFFSET=2\n"),
            Kind::DuplicateTag,
        ),
        (
            format!("{head}#EXT-X-TARGETDURATION:5\n"),
            Kind::DuplicateTag,
        ),
        // §4.3.2 / §4.3.4: both kinds of tag in one playlist.
        (
            format!("{head}#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n"),
            Kind::MixedPlaylist,
        ),
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n#EXTINF:4,\na.ts\n".into(),
            Kind::MixedPlaylist,
        ),
        (
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"n\"\n#EXT-X-ENDLIST\n".into(),
            Kind::MixedPlaylist,
        ),
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\nstray.ts\n".into(),
            Kind::MixedPlaylist,
        ),
        // §4.3.2.2: no offset and nothing to continue.
        (
            format!("{head}#EXTINF:4,\n#EXT-X-BYTERANGE:100\na.ts\n"),
            Kind::UndefinedByteRange,
        ),
        (
            format!(
                "{head}#EXTINF:4,\n#EXT-X-BYTERANGE:100@0\na.ts\n#EXTINF:4,\n#EXT-X-BYTERANGE:100\nb.ts\n"
            ),
            Kind::UndefinedByteRange,
        ),
        (
            format!(
                "{head}#EXTINF:4,\n#EXT-X-BYTERANGE:100@0\na.ts\n#EXTINF:4,\na.ts\n#EXTINF:4,\n#EXT-X-BYTERANGE:100\na.ts\n"
            ),
            Kind::UndefinedByteRange,
        ),
        // §4.3.2.1 / §4.3.3.1: required tags.
        (format!("{head}a.ts\n"), Kind::MissingDuration),
        (
            "#EXTM3U\n#EXTINF:4,\na.ts\n".into(),
            Kind::MissingTargetDuration,
        ),
        ("#EXTM3U\n".into(), Kind::MissingTargetDuration),
        // §4.3.3.2 / §4.3.3.3: before the first segment.
        (
            format!("{head}#EXTINF:4,\na.ts\n#EXT-X-MEDIA-SEQUENCE:5\n"),
            Kind::MisplacedTag,
        ),
        (
            format!("{head}#EXT-X-DISCONTINUITY\n#EXT-X-DISCONTINUITY-SEQUENCE:5\n"),
            Kind::MisplacedTag,
        ),
        // §4.3.4.2: the URI line is required.
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n".into(),
            Kind::MissingUri,
        ),
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n#EXT-X-STREAM-INF:BANDWIDTH=2\nv.m3u8\n"
                .into(),
            Kind::MissingUri,
        ),
        // Required attributes.
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:CODECS=\"avc1\"\nv.m3u8\n".into(),
            Kind::MissingAttribute,
        ),
        (
            "#EXTM3U\n#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1\n".into(),
            Kind::MissingAttribute,
        ),
        (
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,NAME=\"n\"\n".into(),
            Kind::MissingAttribute,
        ),
        (
            "#EXTM3U\n#EXT-X-MEDIA:GROUP-ID=\"g\",NAME=\"n\"\n".into(),
            Kind::MissingAttribute,
        ),
        (
            "#EXTM3U\n#EXT-X-SESSION-DATA:VALUE=\"v\"\n".into(),
            Kind::MissingAttribute,
        ),
        (
            format!("{head}#EXT-X-KEY:URI=\"k\"\n"),
            Kind::MissingAttribute,
        ),
        (
            format!("{head}#EXT-X-KEY:METHOD=AES-128\n"),
            Kind::MissingAttribute,
        ),
        (
            format!("{head}#EXT-X-MAP:BYTERANGE=\"1@0\"\n"),
            Kind::MissingAttribute,
        ),
        (
            format!("{head}#EXT-X-START:PRECISE=YES\n"),
            Kind::MissingAttribute,
        ),
        // §4.2: attribute lists.
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,BANDWIDTH=2\nv.m3u8\n".into(),
            Kind::DuplicateAttribute,
        ),
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1, CODECS=\"a\"\nv.m3u8\n".into(),
            Kind::InvalidAttributeList,
        ),
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:bandwidth=1\nv.m3u8\n".into(),
            Kind::InvalidAttributeList,
        ),
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,CODECS=\"a\nv.m3u8\n".into(),
            Kind::InvalidAttributeList,
        ),
        // Values of the wrong type or form.
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=\"1\"\nv.m3u8\n".into(),
            Kind::InvalidValue,
        ),
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1.5\nv.m3u8\n".into(),
            Kind::InvalidValue,
        ),
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,CODECS=avc1\nv.m3u8\n".into(),
            Kind::InvalidValue,
        ),
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,RESOLUTION=1920*1080\nv.m3u8\n".into(),
            Kind::InvalidValue,
        ),
        (
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,FRAME-RATE=-30\nv.m3u8\n".into(),
            Kind::InvalidValue,
        ),
        (
            "#EXTM3U\n#EXT-X-SESSION-DATA:DATA-ID=\"a\",VALUE=\"v\",URI=\"u\"\n".into(),
            Kind::InvalidValue,
        ),
        (
            "#EXTM3U\n#EXT-X-SESSION-DATA:DATA-ID=\"a\"\n".into(),
            Kind::InvalidValue,
        ),
        (
            "#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=NONE\n".into(),
            Kind::InvalidValue,
        ),
        (format!("{head}#EXTINF:abc,\na.ts\n"), Kind::InvalidValue),
        (format!("{head}#EXTINF:-1,\na.ts\n"), Kind::InvalidValue),
        (format!("{head}#EXTINF:4\na.ts\n"), Kind::InvalidValue),
        (format!("{head}#EXT-X-BYTERANGE:10@\n"), Kind::InvalidValue),
        (
            format!("{head}#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=12\n"),
            Kind::InvalidValue,
        ),
        (
            format!(
                "{head}#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=0x000000000000000000000000000000000\n"
            ),
            Kind::InvalidValue,
        ),
        (
            format!("{head}#EXT-X-MAP:URI=\"i\",BYTERANGE=\"x\"\n"),
            Kind::InvalidValue,
        ),
        (
            format!("{head}#EXT-X-PROGRAM-DATE-TIME:noon\n"),
            Kind::InvalidValue,
        ),
        (
            format!("{head}#EXT-X-MEDIA-SEQUENCE:-1\n"),
            Kind::InvalidValue,
        ),
        (
            "#EXTM3U\n#EXT-X-TARGETDURATION:4.5\n".into(),
            Kind::InvalidValue,
        ),
        ("#EXTM3U\n#EXT-X-VERSION:x\n".into(), Kind::InvalidValue),
    ] {
        assert_eq!(kind(&text), want, "{text:?}");
    }
    assert_eq!(
        Playlist::parse_with(b"#EXTM3U\n\xFF\n", &ParseOptions::new())
            .unwrap_err()
            .kind(),
        Kind::InvalidUtf8
    );
}

#[test]
fn errors_name_the_line() {
    let e = Playlist::parse("#EXTM3U\n#EXT-X-TARGETDURATION:4\n\n#EXTINF:4,\na.ts\nb.ts\n")
        .unwrap_err();
    assert_eq!((e.kind(), e.line()), (Kind::MissingDuration, 6));
    assert_eq!(e.to_string(), "segment without EXTINF (line 6)");
    let e = Playlist::parse("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=x\nv.m3u8\n").unwrap_err();
    assert_eq!(e.detail(), "#EXT-X-STREAM-INF BANDWIDTH");
    assert_eq!(
        e.to_string(),
        "invalid value: #EXT-X-STREAM-INF BANDWIDTH (line 2)"
    );
    let e = Playlist::parse("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n\n").unwrap_err();
    assert_eq!((e.kind(), e.line()), (Kind::MissingUri, 2));
}

/// §6.3.1: unknown tags and attributes are ignored; a tag with an
/// unrecognized enumerated value is ignored whole.
#[test]
fn what_a_client_must_ignore() {
    let mv = multivariant(
        "#EXTM3U\n#EXT-X-FUTURE-TAG:A=1\n#EXT-X-CONTENT-STEERING:SERVER-URI=\"s.json\"\n\
         #EXT-X-MEDIA:TYPE=HOLOGRAM,GROUP-ID=\"h\",NAME=\"n\"\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"n\",DEFAULT=MAYBE\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"kept\",NEW-ATTRIBUTE=5\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1,HDCP-LEVEL=TYPE-9\nskipped.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=2,VIDEO-RANGE=FUTURE\nkept.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=3,CLOSED-CAPTIONS=SOME\nskipped-too.m3u8\n",
    );
    assert_eq!(
        mv.unknown_tags,
        [
            "#EXT-X-FUTURE-TAG:A=1",
            "#EXT-X-CONTENT-STEERING:SERVER-URI=\"s.json\""
        ]
    );
    assert_eq!(mv.renditions.len(), 1);
    assert_eq!(mv.renditions[0].name, "kept");
    assert_eq!(
        mv.renditions[0].other_attributes,
        [("NEW-ATTRIBUTE".to_owned(), "5".to_owned())]
    );
    assert_eq!(
        mv.variants.len(),
        1,
        "ignored tags take their URI line along"
    );
    assert_eq!(mv.variants[0].uri, "kept.m3u8");
    assert_eq!(
        mv.variants[0].video_range,
        Some(VideoRange::Other("FUTURE".into()))
    );
    round_trip(&Playlist::Multivariant(mv));

    let m = media(
        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-PLAYLIST-TYPE:REPLAY\n#EXT-X-START:TIME-OFFSET=1,PRECISE=PERHAPS\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"k\"\n#EXTINF:4,\na.mp4\n",
    );
    assert_eq!(m.playlist_type, None);
    assert_eq!(m.start, None);
    // An unknown METHOD is kept: the segment must not pass for clear (§6.3.6).
    assert_eq!(
        m.segments[0].key().unwrap().method,
        KeyMethod::Other("SAMPLE-AES-CTR".into())
    );
    round_trip(&Playlist::Media(m));
}

#[test]
fn lenient_takes_common_deviations() {
    let text = "\u{FEFF}#EXTM3U \r\n#EXT-X-VERSION:3\n#EXT-X-VERSION:4\n#EXT-X-TARGETDURATION:10 \n\
                #EXTINF:9.5\n\tseg 0.ts\n#EXTINF: 4 ,title\nseg1.ts\t\n\
                #EXT-X-PROGRAM-DATE-TIME:sometime\n#EXT-X-KEY:METHOD=AES-128, URI=\"k\"\n#EXTINF:1,\nseg2.ts\n";
    assert!(Playlist::parse(text).is_err());
    let m = Playlist::parse_with(text.as_bytes(), &ParseOptions::lenient())
        .unwrap()
        .into_media()
        .unwrap();
    assert_eq!(m.version, Some(3), "the first of a repeated tag");
    assert_eq!(m.segments.len(), 3);
    assert_eq!(m.segments[0].uri, "seg 0.ts");
    assert_eq!(m.segments[0].duration, Duration::from_millis(9_500));
    assert_eq!(m.segments[1].title.as_deref(), Some("title"));
    assert_eq!(m.segments[1].uri, "seg1.ts");
    assert_eq!(m.segments[2].key().unwrap().uri.as_deref(), Some("k"));

    // No EXT-X-TARGETDURATION: the longest segment, rounded.
    let m = Playlist::parse_with(
        b"#EXTM3U\n#EXTINF:3.4,\na\n#EXTINF:5.6,\nb\n",
        &ParseOptions::lenient(),
    )
    .unwrap()
    .into_media()
    .unwrap();
    assert_eq!(m.target_duration, Duration::from_secs(6));
    // Control characters stay refused.
    assert!(
        Playlist::parse_with(b"#EXTM3U\n#EXTINF:1,\na\x07\n", &ParseOptions::lenient()).is_err()
    );
}

#[test]
fn hostile_input_is_bounded() {
    let limit = |text: &str, o: &ParseOptions| {
        let e = Playlist::parse_with(text.as_bytes(), o).unwrap_err();
        assert_eq!(e.kind(), Kind::LimitExceeded, "{e}");
        e
    };
    let head = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n";

    let o = ParseOptions::new().with_max_bytes(64);
    assert_eq!(
        limit(&format!("{head}{}", "#\n".repeat(40)), &o).detail(),
        "input size"
    );

    let o = ParseOptions::new().with_max_line_len(100);
    let e = limit(&format!("{head}#EXTINF:4,{}\na.ts\n", "t".repeat(100)), &o);
    assert_eq!((e.detail(), e.line()), ("line length", 3));

    let o = ParseOptions::new().with_max_segments(3);
    let four = "#EXTINF:4,\na.ts\n".repeat(4);
    let e = limit(&format!("{head}{four}"), &o);
    assert_eq!((e.detail(), e.line()), ("segments", 10));
    assert!(
        Playlist::parse_with(
            format!("{head}{}", "#EXTINF:4,\na.ts\n".repeat(3)).as_bytes(),
            &o
        )
        .is_ok()
    );

    let o = ParseOptions::new().with_max_variants(2);
    let v = "#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n";
    assert_eq!(
        limit(&format!("#EXTM3U\n{}", v.repeat(3)), &o).detail(),
        "variants"
    );
    let i = "#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,URI=\"i.m3u8\"\n";
    assert_eq!(
        limit(&format!("#EXTM3U\n{}", i.repeat(3)), &o).detail(),
        "I-frame variants"
    );

    let o = ParseOptions::new().with_max_renditions(1);
    let r = "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"n\"\n";
    assert_eq!(
        limit(&format!("#EXTM3U\n{}", r.repeat(2)), &o).detail(),
        "renditions"
    );
    let d = "#EXT-X-SESSION-DATA:DATA-ID=\"a\",VALUE=\"v\"\n";
    assert_eq!(
        limit(&format!("#EXTM3U\n{}", d.repeat(2)), &o).detail(),
        "session data records"
    );
    let k = "#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"k\"\n";
    assert_eq!(
        limit(&format!("#EXTM3U\n{}", k.repeat(2)), &o).detail(),
        "session keys"
    );
    let dr = "#EXT-X-DATERANGE:ID=\"a\",START-DATE=\"2024-01-01T00:00:00Z\"\n";
    assert_eq!(
        limit(&format!("{head}{}", dr.repeat(2)), &o).detail(),
        "date ranges"
    );

    let o = ParseOptions::new().with_max_attributes(3);
    let attrs = "#EXT-X-STREAM-INF:BANDWIDTH=1,X-A=1,X-B=2,X-C=3\nv.m3u8\n";
    assert_eq!(
        limit(&format!("#EXTM3U\n{attrs}"), &o).detail(),
        "attributes in one tag"
    );

    // Unknown tags past the bound are dropped, not an error.
    let o = ParseOptions::new().with_max_unknown_tags(2);
    let m = Playlist::parse_with(
        format!("{head}{}", "#EXT-X-WHAT\n".repeat(50)).as_bytes(),
        &o,
    )
    .unwrap()
    .into_media()
    .unwrap();
    assert_eq!(m.unknown_tags.len(), 2);

    // One key per KEYFORMAT is in force; the count of formats is bounded.
    let mut keys = String::from(head);
    for i in 0..17 {
        keys.push_str(&format!(
            "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k\",KEYFORMAT=\"f{i}\"\n"
        ));
    }
    assert_eq!(
        limit(&keys, &ParseOptions::new()).detail(),
        "key formats in force"
    );

    // The defaults take a day of 2-second segments.
    let day = format!("{head}{}", "#EXTINF:2.002,\nsegment.ts\n".repeat(43_200));
    assert_eq!(media(&day).segments.len(), 43_200);
}

#[test]
fn keys_of_the_same_format_replace_each_other() {
    let m = media(
        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"k1\"\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"f1\",KEYFORMAT=\"fmt\"\n\
         #EXTINF:4,\na\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"k2\",KEYFORMAT=\"identity\"\n#EXTINF:4,\nb\n",
    );
    let uris = |i: usize| -> Vec<&str> {
        m.segments[i]
            .keys
            .iter()
            .map(|k| k.uri.as_deref().unwrap())
            .collect()
    };
    assert_eq!(uris(0), ["k1", "f1"]);
    assert_eq!(uris(1), ["f1", "k2"]);
    assert_eq!(m.segments[1].key().unwrap().uri.as_deref(), Some("k2"));
    round_trip(&Playlist::Media(m));
}

#[test]
fn built_playlists_write_and_parse() {
    use oxideav_hls::{Key, Map, MediaPlaylist, MultivariantPlaylist, Rendition, Segment, Variant};
    use std::sync::Arc;

    let key: Arc<[Key]> = Arc::from([Key::new(KeyMethod::Aes128)
        .with_uri(Some("key \"1\"\n.bin".into()))
        .with_iv(Some([0xAB; 16]))]);
    let map = Arc::new(Map::new("init.mp4").with_byte_range(Some(ByteRange::new(0, 800))));
    let m = MediaPlaylist::new(Duration::from_secs(4))
        .with_version(Some(7))
        .with_media_sequence(9)
        .with_end_list(true)
        .with_segments(vec![
            Segment::new("s9.m4s", Duration::new(3, 999_999_999))
                .with_map(Some(map.clone()))
                .with_media_sequence(9),
            Segment::new("s10\r\n.m4s", Duration::from_secs(4))
                .with_map(Some(map))
                .with_keys(key)
                .with_title(Some("ti\ntle".into()))
                .with_discontinuity(true)
                .with_discontinuity_sequence(1)
                .with_media_sequence(10),
        ]);
    let text = m.to_string();
    assert!(text.contains("#EXTINF:3.999999999,\n"), "{text}");
    assert!(
        text.contains("IV=0xABABABABABABABABABABABABABABABAB"),
        "{text}"
    );
    assert!(
        text.contains("#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"800@0\"\n"),
        "{text}"
    );
    // What a field cannot hold is left out, so the text stays a playlist.
    assert!(text.contains("URI=\"key 1.bin\""), "{text}");
    assert!(text.contains("#EXTINF:4.000,title\ns10.m4s\n"), "{text}");
    let back = media(&text);
    assert_eq!(back.segments[1].media_sequence, 10);
    assert_eq!(back.segments[1].discontinuity_sequence, 1);
    assert_eq!(back.segments[0].duration, Duration::new(3, 999_999_999));

    let mv = MultivariantPlaylist::new()
        .with_renditions(vec![
            Rendition::new(RenditionType::Audio, "aud", "English")
                .with_language(Some("en".into()))
                .with_default(true)
                .with_channels(Some("2".into()))
                .with_uri(Some("a/en.m3u8".into())),
        ])
        .with_variants(vec![
            Variant::new("v/720.m3u8", 2_000_000)
                .with_codecs(Some("avc1.64001f,mp4a.40.2".into()))
                .with_resolution(Some(Resolution::new(1280, 720)))
                .with_frame_rate(Some(29.97))
                .with_audio(Some("aud".into())),
        ]);
    round_trip(&Playlist::Multivariant(mv));
}
