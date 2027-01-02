# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.0.5](https://github.com/OxideAV/oxideav-hls/compare/v0.0.4...v0.0.5) - 2027-01-02

### Fixed

- bound threaded segment prefetch and cancel stale downloads on seek

## [0.0.4](https://github.com/OxideAV/oxideav-hls/compare/v0.0.3...v0.0.4) - 2027-01-01

### Added

- interleave an optional WebVTT rendition on the HLS media clock
- demux HLS WebVTT segments with initialization maps and clock rollover

### Other

- choose HLS variants in linear time with playlist-order tie breaks

## [0.0.3](https://github.com/OxideAV/oxideav-hls/compare/v0.0.2...v0.0.3) - 2026-12-28

### Other

- 0.0.6 up to the 0.1 line
- Take oxideav-mpegts from 0.0.6 on (the first on oxideav-core 0.3)
- Require oxideav-core 0.3
- Playlists named by a Windows path; fixtures checked out byte for byte

### Fixed

- A playlist named by a Windows path (`C:\dir\a.m3u8`,
  `\\server\share\a.m3u8`, `dir\a.m3u8`, a verbatim `\\?\` path) has
  its relative URIs resolved in its own directory. Only `/` was taken
  as a separator, so with backslashes alone every segment was looked
  for in the current directory.
- A playlist named by a file path may have a space, a `?` or a `#` in
  the path; these were refused or cut as if the path were a URI.

### Added

- `uri::PathStyle` and `uri::resolve_for`: resolution against a base
  that is a file path, read as a path of the given system whatever the
  host is. `uri::resolve` reads it as the host does.

## [0.0.2](https://github.com/OxideAV/oxideav-hls/compare/v0.0.1...v0.0.2) - 2026-12-27

### Other

- Playlists that were redirected; a source driver can name the playlist it opened

### Added

- Redirected playlists: `Fetch::fetch_located` (provided; a fetcher
  that follows redirects overrides it) says where a resource was found,
  and the relative URIs of a playlist are resolved against that place
  while a live playlist goes on being reloaded from the URI it was
  asked for by.
- `note_opened_uri(requested, located)`: a source driver, or an
  application's wrapper around one, notes what it just opened on the
  thread; the next playlist the container registry opens there takes
  its URI from the note. For programs whose opening code cannot be
  wrapped in `with_playlist_uri`, and for the redirect a driver
  followed.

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
  Packed audio segments (§3.4): ADTS AAC, MPEG audio, AC-3 and E-AC-3
  frames, timed from the segment's ID3 timestamp tag. What cannot be
  read is a typed `HlsError`: `SAMPLE-AES`, unknown key formats, WebVTT
  segments.
- Registered as the `hls` container (`register`, `register!`): a probe
  for `#EXTM3U`, the `.m3u8` extension, and a demuxer factory.
  `with_playlist_uri` tells it where the playlist came from and
  `set_default_fetch` what to fetch with; with the `source` feature it
  falls back to the drivers bundled in `oxideav-source`.
  `set_default_options` sets the options of demuxers opened this way.
- Choosing, applied by the demuxer: `HlsOptions::decodable` /
  `with_decoders_of` (variants no decoder takes are never fetched),
  `HlsOptions::languages` (the audio rendition), `HlsOptions::selector`
  (the variant; audio-only variants are a last resort). A change of
  variant — `HlsDemuxer::set_variant`, or the measured throughput with
  `HlsOptions::adaptive` — happens at a segment boundary; the streams
  keep their indices and time bases and `stream_params_generation`
  says when their parameters were replaced.
- Two more cargo-fuzz harnesses: `demux_playlist` (the demuxer under
  a mutated playlist, over real segments served from memory) and
  `segment` (a mutated segment under fixed playlists).
- `examples/hlsdump`: the streams and packets of a presentation on
  disk.
- Benchmarks: `playlist` (parser and writer) and `demux` (the demuxer
  against `oxideav-mp4` and `oxideav-mpegts` on the same bytes).
