# oxideav-hls

HTTP Live Streaming ([RFC 8216](https://www.rfc-editor.org/rfc/rfc8216))
for [oxideav](https://github.com/OxideAV/oxideav-workspace), in pure
Rust: the playlist model, a demuxer that reads a presentation segment
by segment, and the logic that chooses a variant. Three layers, each
usable without the next.

```toml
[dependencies]
oxideav-hls = "0.0"                                         # everything
oxideav-hls = { version = "0.0", default-features = false } # the playlist model alone: no dependency
```

## 1. The playlist model

Text in, a typed playlist out. No I/O.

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
  record, unknown tags as whole lines (the Low-Latency tags among
  them), and a tag with an unrecognized enumerated value is dropped.
  `ParseOptions::lenient()` takes the common deviations (a byte order
  mark, stray blanks, `EXTINF` without its comma, a missing target
  duration).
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
  `vp09.…` → `vp9`, `mp4a.40.2` → `aac`, `mp4a.40.34` → `mp3`,
  `ac-3` → `ac3`, `ec-3` → `eac3`, `opus`, `fLaC` → `flac`, …).

## 2. A demuxer over a variant

`HlsDemuxer` gives the packets of one video rendition and one audio
rendition on one time line. It is told how to fetch — a closure, or a
`SourceRegistry` — and does the rest.

```rust,no_run
use oxideav_core::Demuxer;
use oxideav_hls::{ByteRange, HlsDemuxer, HlsOptions};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let fetch = |uri: &str, range: Option<ByteRange>| -> oxideav_core::Result<Vec<u8>> {
    // An HTTP GET (with a Range header when `range` is given), a file read, …
    # let _ = (uri, range);
    todo!()
};
let mut hls = HlsDemuxer::open("https://example.com/hls/master.m3u8", fetch, HlsOptions::new())?;
for s in hls.streams() {
    println!("stream {}: {}", s.index, s.params.codec_id.as_str());
}
while let Some(packet) = hls.read_packet()? {
    // … to a decoder
    # let _ = packet;
}
# Ok(()) }
```

- **Segments**: fragmented MP4 (its `EXT-X-MAP` initialization
  section, then each segment, through `oxideav-mp4`'s
  `FragmentDemuxer`), MPEG-2 transport streams (through
  `oxideav-mpegts`) and packed audio (§3.4: ADTS AAC, MPEG audio,
  AC-3 and E-AC-3 frames behind the ID3 tag that times them); whole
  resources or byte ranges of one file. The format is told from the
  bytes, not from the name.
- WebVTT Media Playlists (§3.5) yield one `webvtt` packet per cue on
  the 90 kHz clock. Headers may travel in the segment or in `EXT-X-MAP`.
  The reader applies `X-TIMESTAMP-MAP`, handles timestamp wrap and
  suppresses repeats of a cue spanning consecutive segments. A seek
  through such a cue brings it back with its original start and end.
  Cue settings and text travel in the packet. File-level styles and
  regions do not.
- **One time line**: the timestamps are the segments' own, so a
  playlist without discontinuities gives exactly the packets of its
  segments joined end to end. A separate audio rendition is
  interleaved with the video by decode time. After an
  `EXT-X-DISCONTINUITY` the new period continues where the playlist
  puts it, by the same amount for every stream. MPEG-2 timestamps are
  carried across their 33-bit wrap.
- **Seeking** by time (`Demuxer::seek_to`): to the start of the segment
  holding the time, in each rendition.
- **AES-128**: whole-segment AES-128-CBC with PKCS7 padding, the IV
  from the `IV` attribute or the Media Sequence Number (§5.2), keys
  fetched once and reused, encrypted initialization sections.
  `SAMPLE-AES`, unknown methods and key formats other than `identity`
  are a typed `HlsError::UnsupportedEncryption`, never played as if
  they were clear.
- **Live**: the playlist is reloaded when its segments run out, no
  sooner than §6.3.4 allows (the target duration after a load that
  changed it, half of it otherwise). Playback starts at `EXT-X-START`
  or three target durations from the end. `next_packet` waits by
  default; with `HlsOptions::block_on_live(false)` it returns
  `Error::NeedMore` and says when to come back. Segments that slid out
  of the window unread are counted, and a playlist that stops changing
  times out.
- **Read-ahead, bounded**: by default everything happens on the calling
  thread inside the call that needs it. `prefetch()` fetches the next
  scheduled segment when the caller has time to spare;
  `HlsOptions::threaded` moves fetching to a worker thread. Each track
  schedules up to `read_ahead_segments` extra segments. Prefetch pauses
  once completed requests reach `max_read_ahead_bytes` across all tracks.
  The last response can cross this threshold. Reads required for the
  current packet can still proceed. Seeking discards queued work and
  ignores responses still in flight.
- **Errors** are about one thing: a segment that cannot be fetched,
  decrypted or parsed is one `HlsError`, and the next read goes on
  with the segment after it.

By default a Multivariant Playlist opens video and audio only. To add
one WebVTT subtitle rendition, use the same language selection as audio.

```rust
use oxideav_hls::HlsOptions;

let options = HlsOptions::new()
    .with_subtitle_languages(Some(vec!["fr-CA".into(), "en".into()]));
```

An empty preference list selects the default rendition. If the selected
variant has no subtitle group, playback continues without subtitles.
Use `subtitle_rendition()` and `subtitle_playlist()` to inspect the
selection. Variant switches stay within the selected subtitle group.
Empty subtitle segments are read as the media clock advances, so a gap
in the captions does not hold up the picture.

The demuxer reports unsupported formats for fragmented MP4 subtitle
renditions, `SAMPLE-AES` and AES-128 byte-range segments of I-frame
playlists.

### Through the registries

`oxideav_hls::register` installs the `hls` container: a probe for
`#EXTM3U`, the `.m3u8` extension, and a demuxer factory. A container
factory is handed the bytes of its input and nothing else, so two
things are told to it on the side:

```rust,no_run
use std::sync::Arc;
use oxideav_core::{RuntimeContext, SourceOutput};
use oxideav_hls::{Fetch, RegistryFetch};

# fn main() -> oxideav_core::Result<()> {
let mut ctx = RuntimeContext::new();
oxideav_hls::register(&mut ctx);
// … every other crate's `register`, the source drivers among them.

// What to fetch segments with: here, a registry of source drivers.
let mut sources = oxideav_core::SourceRegistry::new();
// oxideav_source::register / oxideav_http::register_source on `sources` …
let fetch = RegistryFetch::new(sources);
oxideav_hls::set_default_fetch(Some(Arc::new(move || Box::new(fetch.clone()) as Box<dyn Fetch>)));

// Where the playlist came from, around the usual open:
let uri = "https://example.com/hls/master.m3u8";
let SourceOutput::Bytes(input) = ctx.sources.open(uri)? else { unreachable!() };
let demuxer = oxideav_hls::with_playlist_uri(uri, || {
    ctx.containers.open_demuxer("hls", Box::new(input), &ctx.codecs)
})?;
# let _ = demuxer; Ok(()) }
```

`with_playlist_uri` is harmless around the opening of any other
format, so a caller can wrap every open. Where the opening code is not
the caller's to wrap — a pipeline that opens its inputs on its own
threads — a source driver can say it instead:
`note_opened_uri(requested, located)` is used by the next playlist
opened on the same thread, and `located` (where a redirect led) is
what the playlist's relative URIs are resolved against. A `Fetch` that
follows redirects says the same for the playlists the demuxer fetches
itself, through `fetch_located`. Without `set_default_fetch`
(and with the `source` feature) the drivers bundled in
`oxideav-source` are used: a playlist on disk next to its segments
plays with no further setup. `set_default_options` sets the
`HlsOptions` of demuxers opened this way.

## 3. Choosing

`select` holds the decisions, with no I/O:

- `ThroughputEstimator`: bytes and time in, bits per second out (two
  averages, the lower one counts, so it drops at once and climbs
  slowly).
- `playable_variants`: the variants whose `CODECS` name only codecs a
  decoder exists for.
- `VariantSelector`: the highest variant whose `BANDWIDTH` fits a share
  of the throughput, with headroom on the way up, caps on bandwidth and
  resolution, a start rule, a manual override, and audio-only variants
  kept as a last resort.
- `choose_rendition`: an audio or subtitle rendition for a list of
  preferred languages, falling back to `DEFAULT` and `AUTOSELECT`.

The demuxer applies them: `HlsOptions::decodable` (or
`with_decoders_of(&codec_registry)`) drops what cannot be decoded
before anything of it is fetched, `HlsOptions::languages` picks the
audio rendition, `HlsOptions::selector` the variant. A change of
variant — `set_variant(Some(index))`, or the measured throughput when
`HlsOptions::adaptive` is on — happens at a segment boundary: the
streams keep their indices and time bases, their parameters are
replaced with the first packet of the new variant, and
`stream_params_generation()` moves so the consumer knows to reopen its
decoder. Adaptive switching is off by default, because the plain
`Demuxer` trait has no way to announce that change.

## Features

- `registry` (default): `HlsDemuxer`, AES-128 and `register`. Brings
  in `oxideav-core`, `oxideav-mp4`, `oxideav-mpegts` and `purecrypto`.
- `source` (default): the fallback fetcher over the drivers bundled in
  `oxideav-source`.

## Tests and fuzzing

The fixtures under `tests/fixtures` were made with ffmpeg
(`tests/fixtures/make.sh`): a fragmented-MP4 ladder with a separate
audio rendition, a transport-stream playlist, the same under AES-128,
and the byte-range single-file form. The tests hold the demuxer's
packets against those of the segments joined end to end and read by
`oxideav-mp4` and `oxideav-mpegts`, and run without ffmpeg and without
a network.

`fuzz/` holds three cargo-fuzz harnesses: `parse_playlist` (the
parser, the writer — read back and compared — and the helpers),
`demux_playlist` (the demuxer driven by a mutated playlist over real
segments served from memory: scheduling, byte ranges, keys, reloads,
seeks, variant changes) and `segment` (a mutated segment: format
sniffing, the ID3 tag and frames of packed audio, the hand-over to the
container readers). `cargo +nightly fuzz run parse_playlist`.

`cargo run --example hlsdump -- master.m3u8 --packets` prints the
streams and packets of a presentation on disk.

`cargo bench` times the parser (`playlist`) and the demuxer against
the containers' own (`demux`).

## License

MIT
