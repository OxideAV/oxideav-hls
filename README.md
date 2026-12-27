# oxideav-hls

HTTP Live Streaming ([RFC 8216](https://www.rfc-editor.org/rfc/rfc8216))
for [oxideav](https://github.com/OxideAV/oxideav-workspace), in pure
Rust.

## The playlist model

Text in, a typed playlist out. No I/O, and with
`default-features = false` no dependency at all.

```rust
use std::time::Duration;
use oxideav_hls::{KeyMethod, Playlist};

let text = "#EXTM3U\n\
    #EXT-X-VERSION:7\n\
    #EXT-X-TARGETDURATION:4\n\
    #EXT-X-MAP:URI=\"init.mp4\"\n\
    #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n\
    #EXTINF:4.0,\n\
    seg0.m4s\n\
    #EXTINF:3.2,\n\
    seg1.m4s\n\
    #EXT-X-ENDLIST\n";
let media = Playlist::parse(text).unwrap().into_media().unwrap();
assert_eq!(media.duration(), Duration::from_millis(7200));
assert_eq!(media.segment_at(Duration::from_secs(5)), Some((1, Duration::from_secs(1))));

let seg = &media.segments[1];
assert_eq!(
    seg.resolved_uri("https://example.com/v/720p.m3u8").unwrap(),
    "https://example.com/v/seg1.m4s"
);
assert_eq!(seg.key().unwrap().method, KeyMethod::Aes128);
```

- **Multivariant Playlists**: `EXT-X-STREAM-INF` variants (bandwidth,
  average bandwidth, `CODECS`, resolution, frame rate, `HDCP-LEVEL`,
  `VIDEO-RANGE`, the audio / video / subtitle / closed-caption groups
  they name), `EXT-X-MEDIA` renditions, `EXT-X-I-FRAME-STREAM-INF`,
  `EXT-X-SESSION-DATA`, `EXT-X-SESSION-KEY`.
- **Media Playlists**: `EXTINF` segments with `EXT-X-BYTERANGE`
  (implicit offsets worked out), `EXT-X-MAP`, `EXT-X-KEY` (one record
  per `KEYFORMAT` in force), `EXT-X-DISCONTINUITY`,
  `EXT-X-PROGRAM-DATE-TIME`, `EXT-X-DATERANGE`, media and discontinuity
  sequence numbers, `EXT-X-PLAYLIST-TYPE`, `EXT-X-ENDLIST`,
  `EXT-X-I-FRAMES-ONLY`; `EXT-X-START` and
  `EXT-X-INDEPENDENT-SEGMENTS` in either kind.
- **Attribute lists** exactly as §4.2 defines them (`attr` module):
  decimal integers up to 2^64-1, hexadecimal sequences, decimal and
  signed floating point, quoted strings, enumerated strings, decimal
  resolutions.
- **Strict by default**: what §4 says a client must fail on (a second
  `EXT-X-VERSION`, tags of both playlist kinds, a byte range with no
  offset and nothing to continue, a missing `EXTINF` or
  `EXT-X-TARGETDURATION`, a repeated attribute, …) is a
  `PlaylistError` with a kind and a line number. What §6.3.1 says to
  ignore is ignored: unknown attributes are kept as text on their
  record, unknown tags as whole lines, and a tag with an unrecognized
  enumerated value is dropped. `ParseOptions::lenient()` takes the
  common deviations (a byte order mark, stray blanks, `EXTINF` without
  its comma, a missing target duration).
- **Bounded**: the input size, the line length and the number of
  segments, variants, renditions, attributes and retained unknown tags
  all have limits (`ParseOptions`), so a hostile playlist cannot make
  the parser allocate without bound.
- **Writing**: `Display` on a playlist writes text that parses back to
  the same value.
- **URIs**: `uri::resolve` is RFC 3986 §5 reference resolution against
  the playlist's own URI (or its file path); every record has a
  `resolved_uri`.
- **Helpers**: total duration, the segment holding a time, start times,
  the date of any segment (extrapolated per §6.3.3), where
  `EXT-X-START` points, where to start a live playlist, the IV of a
  segment (§5.2), and the codec ids of a `CODECS` attribute
  (`avc1.4d401f` → `h264`, `hvc1.…` → `h265`, `av01.…` → `av1`,
  `mp4a.40.2` → `aac`, `ec-3` → `eac3`, …).

## Choosing

`select` holds the decisions, with no I/O: a `ThroughputEstimator`,
`playable_variants` (drop what no decoder takes), a `VariantSelector`
(the highest variant that fits the measured throughput, with caps, a
start rule and a manual override) and `choose_rendition` (an audio or
subtitle rendition for a list of preferred languages).

## Fuzzing

`fuzz/` is a cargo-fuzz harness over the parser, the writer and the
helpers: `cargo +nightly fuzz run parse_playlist`.

## License

MIT
