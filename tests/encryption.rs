//! `METHOD=AES-128` segments, against segments ffmpeg encrypted and
//! against segments encrypted here.
#![cfg(feature = "registry")]

mod common;

use common::*;
use oxideav_core::Demuxer;
use oxideav_hls::{HlsDemuxer, HlsError, HlsOptions, decrypt_aes128_cbc};
use purecrypto::cipher::{Aes128, Cbc};

const KEY: [u8; 16] = [
    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
];

fn encrypt(key: &[u8; 16], iv: &[u8; 16], plain: &[u8]) -> Vec<u8> {
    let pad = 16 - plain.len() % 16;
    let mut data = plain.to_vec();
    data.extend(std::iter::repeat_n(pad as u8, pad));
    Cbc::new(Aes128::new(key), iv).encrypt(&mut data).unwrap();
    data
}

/// The fixture: `ts/s<N>.ts` encrypted by ffmpeg's HLS muxer with the
/// key file `aes/key.bin` and `IV=0x00…00`.
#[test]
fn decrypts_what_ffmpeg_encrypted() {
    assert_eq!(fixture("aes/key.bin"), KEY);
    for n in 0..4 {
        let clear = fixture(&format!("ts/s{n}.ts"));
        let encrypted = fixture(&format!("aes/e{n}.ts"));
        assert_eq!(encrypted.len(), (clear.len() / 16 + 1) * 16);
        assert_eq!(
            decrypt_aes128_cbc(&KEY, &[0; 16], encrypted).unwrap(),
            clear
        );
    }
}

#[test]
fn encrypted_playlist_gives_the_packets_of_the_clear_one() {
    let store = Store::with_fixtures();
    let clear = drain(&mut open(&store, "ts/media.m3u8"));
    store.clear_log();
    let mut hls = open(&store, "aes/media.m3u8");
    assert_eq!(
        hls.media_playlist().segments[0].key().unwrap().iv,
        Some([0; 16])
    );
    let got = drain(&mut hls);
    assert_eq!(got.len(), clear.len());
    assert_eq!(got, clear);
    // The key is fetched once, however many segments use it.
    let keys = store
        .requested()
        .iter()
        .filter(|u| u.ends_with("key.bin"))
        .count();
    assert_eq!(keys, 1);
}

/// Without an `IV` attribute the Media Sequence Number is the IV
/// (RFC 8216 §5.2), and each key applies until the next.
#[test]
fn iv_from_the_media_sequence_number_and_key_rotation() {
    let store = Store::with_fixtures();
    let key_a = [0xA5u8; 16];
    let key_b = [0x3Cu8; 16];
    let explicit: [u8; 16] = core::array::from_fn(|i| 0xF0 + i as u8);
    let iv_of = |sequence: u64| u128::from(sequence).to_be_bytes();
    // Sequence numbers start high enough to need two bytes.
    let first = 0x1234u64;
    let plans: [(&[u8; 16], [u8; 16]); 4] = [
        (&key_a, iv_of(first)),
        (&key_a, iv_of(first + 1)),
        (&key_b, explicit),
        (&key_b, explicit),
    ];
    for (n, (key, iv)) in plans.iter().enumerate() {
        let clear = fixture(&format!("ts/s{n}.ts"));
        store.put(&format!("{BASE}enc/s{n}.ts"), encrypt(key, iv, &clear));
    }
    store.put(&format!("{BASE}keys/a"), key_a);
    store.put(&format!("{BASE}keys/b"), key_b);
    let playlist = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"../keys/a\"\n\
         #EXTINF:1,\ns0.ts\n#EXTINF:1,\ns1.ts\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"{BASE}keys/b\",IV=0xF0F1F2F3F4F5F6F7F8F9FAFBFCFDFEFF\n\
         #EXTINF:1,\ns2.ts\n#EXTINF:1,\ns3.ts\n#EXT-X-ENDLIST\n"
    );
    store.put(&format!("{BASE}enc/media.m3u8"), playlist);
    let clear = drain(&mut open(&store, "ts/media.m3u8"));
    store.clear_log();
    let mut hls = open(&store, "enc/media.m3u8");
    assert_eq!(drain(&mut hls), clear);
    let requested = store.requested();
    assert_eq!(requested.iter().filter(|u| *u == "keys/a").count(), 1);
    assert_eq!(requested.iter().filter(|u| *u == "keys/b").count(), 1);

    // Seeking decrypts the landing segment under its own IV.
    let video = of_stream(&clear, 0);
    let landed = hls
        .seek_to(0, video[0].pts.unwrap() + 90_000 + 45_000)
        .unwrap();
    assert_eq!(landed, video[5].pts.unwrap());
    assert_eq!(of_stream(&drain(&mut hls), 0), video[5..]);

    // `EXT-X-KEY:METHOD=NONE` ends the encryption.
    let mixed = format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"../keys/a\"\n#EXTINF:1,\ns0.ts\n#EXTINF:1,\ns1.ts\n\
         #EXT-X-KEY:METHOD=NONE\n#EXTINF:1,\n../ts/s2.ts\n#EXTINF:1,\n../ts/s3.ts\n#EXT-X-ENDLIST\n"
    );
    store.put(&format!("{BASE}enc/mixed.m3u8"), mixed);
    assert_eq!(drain(&mut open(&store, "enc/mixed.m3u8")), clear);
}

/// An fMP4 playlist whose initialization section and segments are
/// encrypted: the map needs the `IV` attribute (§4.3.2.5).
#[test]
fn encrypted_initialization_section() {
    let store = Store::with_fixtures();
    let iv = [7u8; 16];
    for name in [
        "init_low.mp4",
        "low_0.m4s",
        "low_1.m4s",
        "low_2.m4s",
        "low_3.m4s",
    ] {
        store.put(
            &format!("{BASE}encmp4/{name}"),
            encrypt(&KEY, &iv, &fixture(&format!("fmp4/{name}"))),
        );
    }
    store.put(&format!("{BASE}encmp4/key"), KEY);
    let body = "#EXTINF:1,\nlow_0.m4s\n#EXTINF:1,\nlow_1.m4s\n#EXTINF:1,\nlow_2.m4s\n#EXTINF:1,\nlow_3.m4s\n#EXT-X-ENDLIST\n";
    store.put(
        &format!("{BASE}encmp4/media.m3u8"),
        format!(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key\",IV=0x07070707070707070707070707070707\n\
             #EXT-X-MAP:URI=\"init_low.mp4\"\n{body}"
        ),
    );
    let want = drain(&mut open(&store, "fmp4/low.m3u8"));
    assert_eq!(drain(&mut open(&store, "encmp4/media.m3u8")), want);

    // The same without the IV attribute: the map cannot be decrypted,
    // and that is said, not guessed around.
    store.put(
        &format!("{BASE}encmp4/noiv.m3u8"),
        format!(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n#EXT-X-MAP:URI=\"init_low.mp4\"\n{body}"
        ),
    );
    let e = HlsDemuxer::open(
        &format!("{BASE}encmp4/noiv.m3u8"),
        store.fetcher(),
        HlsOptions::new(),
    )
    .unwrap_err();
    assert!(
        matches!(e, HlsError::InvalidPlaylist(m) if m.contains("IV")),
        "{e}"
    );
}

#[test]
fn wrong_keys_and_unsupported_methods_are_typed_errors() {
    let store = Store::with_fixtures();
    let open_text = |name: &str, text: String| {
        let uri = format!("{BASE}aes/{name}");
        store.put(&uri, text);
        HlsDemuxer::open(&uri, store.fetcher(), HlsOptions::new())
    };
    let segs = "#EXTINF:1,\ne0.ts\n#EXTINF:1,\ne1.ts\n#EXT-X-ENDLIST\n";
    let head = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n";

    // SAMPLE-AES: not decrypted, and said so with the method.
    let e = open_text(
        "sample.m3u8",
        format!("{head}#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key.bin\"\n{segs}"),
    )
    .unwrap_err();
    assert!(
        matches!(&e, HlsError::UnsupportedEncryption { method, keyformat } if method == "SAMPLE-AES" && keyformat == "identity"),
        "{e}"
    );
    assert!(matches!(
        oxideav_core::Error::from(e),
        oxideav_core::Error::Unsupported(_)
    ));

    // A method without a name here is not taken for "clear".
    let e = open_text(
        "future.m3u8",
        format!("{head}#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"key.bin\"\n{segs}"),
    )
    .unwrap_err();
    assert!(
        matches!(&e, HlsError::UnsupportedEncryption { method, .. } if method == "SAMPLE-AES-CTR"),
        "{e}"
    );

    // Only a key in a format that is not understood (§6.3.6).
    let e = open_text(
        "drm.m3u8",
        format!("{head}#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n{segs}"),
    )
    .unwrap_err();
    assert!(
        matches!(&e, HlsError::UnsupportedEncryption { keyformat, .. } if keyformat == "com.apple.streamingkeydelivery"),
        "{e}"
    );
    // The same next to an identity key: the unknown format is ignored.
    let ok = open_text(
        "both.m3u8",
        format!(
            "{head}#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x0\n{segs}"
        ),
    );
    assert_eq!(
        drain(&mut ok.unwrap()).len(),
        ts_packets(concat(&["ts/s0.ts", "ts/s1.ts"])).len()
    );

    // A key file of the wrong length (§5.1).
    store.put(&format!("{BASE}aes/short.bin"), vec![0u8; 15]);
    let e = open_text(
        "shortkey.m3u8",
        format!("{head}#EXT-X-KEY:METHOD=AES-128,URI=\"short.bin\",IV=0x0\n{segs}"),
    )
    .unwrap_err();
    assert!(matches!(e, HlsError::KeyFile(15)), "{e}");

    // The wrong key: the padding gives it away.
    store.put(&format!("{BASE}aes/wrong.bin"), vec![1u8; 16]);
    let e = open_text(
        "wrongkey.m3u8",
        format!("{head}#EXT-X-KEY:METHOD=AES-128,URI=\"wrong.bin\",IV=0x0\n{segs}"),
    )
    .unwrap_err();
    assert!(matches!(e, HlsError::Decrypt(_)), "{e}");

    // A missing key.
    let e = open_text(
        "nokey.m3u8",
        format!("{head}#EXT-X-KEY:METHOD=AES-128,URI=\"gone.bin\",IV=0x0\n{segs}"),
    )
    .unwrap_err();
    assert!(
        matches!(&e, HlsError::Fetch { uri, .. } if uri.ends_with("gone.bin")),
        "{e}"
    );

    // A clear segment under a key: not a whole number of blocks.
    let e = open_text(
        "clear.m3u8",
        format!("{head}#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x0\n#EXTINF:1,\n../fmp4/low_1.m4s\n#EXT-X-ENDLIST\n"),
    )
    .unwrap_err();
    assert!(matches!(e, HlsError::Decrypt(_)), "{e}");
}
