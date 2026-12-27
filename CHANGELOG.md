# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- The playlist model of RFC 8216, with no I/O and (without the default
  features) no dependency: `Playlist::parse` reads a Multivariant
  Playlist (`EXT-X-STREAM-INF`, `EXT-X-MEDIA`,
  `EXT-X-I-FRAME-STREAM-INF`, `EXT-X-SESSION-DATA`,
  `EXT-X-SESSION-KEY`) or a Media Playlist (`EXTINF`,
  `EXT-X-BYTERANGE`, `EXT-X-MAP`, `EXT-X-KEY`, `EXT-X-DISCONTINUITY`,
  `EXT-X-PROGRAM-DATE-TIME`, `EXT-X-DATERANGE`, `EXT-X-ENDLIST`,
  `EXT-X-PLAYLIST-TYPE`, `EXT-X-I-FRAMES-ONLY`, the two sequence tags,
  `EXT-X-START`, `EXT-X-INDEPENDENT-SEGMENTS`). Attribute lists follow
  §4.2; what the RFC says a client must refuse is a typed
  `PlaylistError` with its line, what it says to ignore is ignored
  (unknown tags are kept as text). `ParseOptions` bounds the input, a
  line, and every list of records, and has a lenient mode.
- `Display` writes a playlist that parses back to the same value.
- `uri::resolve`: RFC 3986 §5 reference resolution against the
  playlist's URI (or file path).
- `codecs`: the codec ids named by a `CODECS` attribute.
- Helpers on `MediaPlaylist`: `duration`, `segment_at`, `start_times`,
  `program_date_time`, `start_position`, `live_start_index`,
  `index_of_sequence`; `Key::iv_for` (the IV rule of §5.2).
- `select`: `ThroughputEstimator`, `playable_variants`,
  `VariantSelector` (throughput, caps, manual override) and
  `choose_rendition` (by language).
- A cargo-fuzz harness for the parser, the writer and the helpers.
- `HlsDemuxer` (feature `registry`, on by default): the packets of one
  video and one audio rendition on one time line, read a segment at a
  time through a `Fetch` (any closure, or `RegistryFetch` over a
  `SourceRegistry`). Fragmented MP4 goes through `oxideav-mp4`'s
  `FragmentDemuxer`, MPEG-2 transport streams through `oxideav-mpegts`.
  Byte-range segments and initialization sections, seeking by time,
  `EXT-X-DISCONTINUITY` (the time line continues), 33-bit timestamp
  wraps, `AES-128` (CBC, PKCS7, the IV rule of §5.2; `purecrypto`),
  live playlists reloaded on the schedule of §6.3.4, read-ahead on the
  caller's thread (`prefetch`) or on a worker (`HlsOptions::threaded`).
  What cannot be read is a typed `HlsError`: `SAMPLE-AES` and unknown
  key formats, packed audio and WebVTT segments.
- Registered as the `hls` container (`register`, `register!`): a probe
  for `#EXTM3U`, the `.m3u8` extension, and a demuxer factory.
  `with_playlist_uri` tells it where the playlist came from and
  `set_default_fetch` what to fetch with; with the `source` feature it
  falls back to the drivers bundled in `oxideav-source`.
