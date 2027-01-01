//! HTTP Live Streaming (RFC 8216) for oxideav, in three layers. Each is
//! usable without the next.
//!
//! # 1. The playlist model
//!
//! Text in, a typed [`Playlist`] out, with no I/O and — without the
//! default features — no dependency. [`Playlist::parse`] reads a
//! Multivariant Playlist (variants, renditions, I-frame variants,
//! session data and keys) or a Media Playlist (segments with their
//! byte ranges, keys, initialization sections, discontinuities and
//! dates); `Display` writes one back. [`uri::resolve`] resolves the
//! URIs against the playlist's own, [`codecs`] names the codecs of a
//! `CODECS` attribute, and [`MediaPlaylist`] answers what a player
//! asks: [`duration`](MediaPlaylist::duration),
//! [`segment_at`](MediaPlaylist::segment_at),
//! [`program_date_time`](MediaPlaylist::program_date_time),
//! [`live_start_index`](MediaPlaylist::live_start_index).
//!
//! ```
//! use std::time::Duration;
//! use oxideav_hls::{KeyMethod, Playlist};
//!
//! let text = "#EXTM3U\n\
//!     #EXT-X-VERSION:7\n\
//!     #EXT-X-TARGETDURATION:4\n\
//!     #EXT-X-MAP:URI=\"init.mp4\"\n\
//!     #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n\
//!     #EXTINF:4.0,\n\
//!     seg0.m4s\n\
//!     #EXTINF:3.2,\n\
//!     seg1.m4s\n\
//!     #EXT-X-ENDLIST\n";
//! let media = Playlist::parse(text).unwrap().into_media().unwrap();
//! assert_eq!(media.duration(), Duration::from_millis(7200));
//! let seg = &media.segments[1];
//! assert_eq!(seg.resolved_uri("https://example.com/v/720p.m3u8").unwrap(), "https://example.com/v/seg1.m4s");
//! let key = seg.key().unwrap();
//! assert_eq!(key.method, KeyMethod::Aes128);
//! // No IV attribute: the Media Sequence Number is the IV (RFC 8216 §5.2).
//! assert_eq!(key.iv_for(seg.media_sequence)[15], 1);
//! ```
//!
//! # 2. A demuxer over a variant
//!
//! With the `registry` feature (on by default): `HlsDemuxer` reads
//! one video and one audio rendition as packets on one time line —
//! fragmented MP4 through `oxideav-mp4`, MPEG-2 transport streams
//! through `oxideav-mpegts`, packed audio and WebVTT — fetching each segment
//! through a `Fetch` the caller gives: a closure, or a
//! `SourceRegistry` (`RegistryFetch`). It seeks by time, decrypts
//! `AES-128` segments, follows discontinuities and reloads live
//! playlists. `register` installs it as the `hls` container.
//!
//! # 3. Choosing
//!
//! [`select`]: which variant for a measured throughput and a set of
//! decodable codecs, and which audio rendition for a language. The
//! demuxer applies the choice at segment boundaries (`HlsOptions`,
//! `HlsDemuxer::set_variant`).
//!
//! # Features
//!
//! - `registry` (default): the demuxer and everything that needs
//!   `oxideav-core`. Without it the crate is layer 1 and [`select`],
//!   with no dependency.
//! - `source` (default): a fallback fetcher over the drivers bundled
//!   in `oxideav-source`, for demuxers the container registry opens.

#![warn(missing_docs)]
#![deny(unsafe_code)]

pub mod attr;
pub mod codecs;
#[cfg(feature = "registry")]
mod crypto;
mod datetime;
#[cfg(feature = "registry")]
mod demux;
mod error;
#[cfg(feature = "registry")]
mod fetch;
#[cfg(feature = "registry")]
mod hls_error;
#[cfg(feature = "registry")]
mod loader;
#[cfg(feature = "registry")]
mod packed;
mod parse;
mod playlist;
#[cfg(feature = "registry")]
pub mod registry;
pub mod select;
pub mod uri;
#[cfg(feature = "registry")]
mod webvtt;
mod write;

#[cfg(feature = "registry")]
pub use crypto::decrypt_aes128_cbc;
#[cfg(feature = "registry")]
pub use demux::{HlsDemuxer, HlsOptions, HlsStats};
#[cfg(feature = "source")]
pub use fetch::BundledFetch;
#[cfg(feature = "registry")]
pub use fetch::{
    Clock, DEFAULT_MAX_RESOURCE_BYTES, Fetch, FetchFactory, RegistryFetch, SystemClock,
    note_opened_uri, set_default_fetch, set_default_options, with_playlist_uri,
};
#[cfg(feature = "registry")]
pub use hls_error::HlsError;
#[cfg(feature = "registry")]
pub use registry::{__oxideav_entry, register};

pub use datetime::DateTime;
pub use error::{PlaylistError, PlaylistErrorKind};
pub use parse::ParseOptions;
pub use playlist::{
    ByteRange, ClosedCaptions, DateRange, HdcpLevel, IFrameVariant, Key, KeyMethod, Map,
    MediaPlaylist, MultivariantPlaylist, Playlist, PlaylistType, Rendition, RenditionType,
    Resolution, Segment, SessionData, Start, Variant, VideoRange,
};

/// Internals for the fuzz harness in `fuzz/`; not part of the API.
#[cfg(feature = "fuzz")]
#[doc(hidden)]
pub mod __fuzz {
    pub use crate::attr::{parse_decimal_float, parse_decimal_integer, parse_seconds};
}
