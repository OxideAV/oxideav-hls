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
