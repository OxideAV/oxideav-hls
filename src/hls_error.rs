//! What can go wrong between a playlist and its packets.

use std::fmt;

use crate::error::PlaylistError;
use crate::uri::UriError;

/// An error of the demuxer.
///
/// Converts into [`oxideav_core::Error`] for the `Demuxer` trait:
/// the "unsupported" variants become `Error::Unsupported`, a fetch
/// failure keeps the kind of the fetcher's own error,
/// [`WouldBlock`](Self::WouldBlock) is `Error::NeedMore`,
/// [`LiveStalled`](Self::LiveStalled) a timed-out `Error::Io`, and the
/// rest are `Error::InvalidData`.
#[derive(Debug)]
#[non_exhaustive]
pub enum HlsError {
    /// A playlist did not parse.
    Playlist {
        /// The playlist's URI.
        uri: String,
        /// What was wrong with it.
        error: PlaylistError,
    },
    /// A URI in a playlist could not be resolved.
    Uri {
        /// The reference as written in the playlist.
        reference: String,
        /// Why.
        error: UriError,
    },
    /// The fetcher failed.
    Fetch {
        /// What was being fetched.
        uri: String,
        /// The fetcher's error.
        error: oxideav_core::Error,
    },
    /// Segments are encrypted in a way this crate does not decrypt:
    /// `SAMPLE-AES`, a method it has no name for, or a key format
    /// other than `identity`.
    UnsupportedEncryption {
        /// `METHOD` of the `EXT-X-KEY`.
        method: String,
        /// Its `KEYFORMAT` (`identity` when not stated).
        keyformat: String,
    },
    /// A segment is in a format this crate does not read (it reads
    /// fragmented MP4, MPEG-2 transport streams and packed audio).
    UnsupportedSegment(&'static str),
    /// No variant of the Multivariant Playlist can be played with the
    /// codecs given as decodable.
    NoPlayableVariant,
    /// A Key file is not 16 bytes long (RFC 8216 §5.1); the length it
    /// has.
    KeyFile(usize),
    /// An `AES-128` resource did not decrypt.
    Decrypt(&'static str),
    /// A playlist is wrong for where it is used: a Multivariant
    /// Playlist where a Media Playlist is expected, a Media
    /// Initialization Section under `AES-128` without an `IV`.
    InvalidPlaylist(&'static str),
    /// A live playlist stayed the same for longer than
    /// [`HlsOptions::live_stall_timeout`](crate::HlsOptions::live_stall_timeout).
    LiveStalled,
    /// A live playlist has no new segment yet and
    /// [`HlsOptions::block_on_live`](crate::HlsOptions::block_on_live)
    /// is off: come back after this long (the earliest RFC 8216
    /// §6.3.4 lets the playlist be reloaded).
    WouldBlock(std::time::Duration),
    /// A segment's container could not be read.
    Demux(oxideav_core::Error),
}

impl fmt::Display for HlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HlsError::Playlist { uri, error } => write!(f, "HLS playlist {uri}: {error}"),
            HlsError::Uri { reference, error } => write!(f, "HLS URI {reference:?}: {error}"),
            HlsError::Fetch { uri, error } => write!(f, "HLS fetch of {uri}: {error}"),
            HlsError::UnsupportedEncryption { method, keyformat } => write!(
                f,
                "HLS segments encrypted with METHOD={method}, KEYFORMAT=\"{keyformat}\" cannot be decrypted"
            ),
            HlsError::UnsupportedSegment(what) => write!(f, "HLS segment format: {what}"),
            HlsError::NoPlayableVariant => {
                f.write_str("HLS: no variant uses only codecs that can be decoded")
            }
            HlsError::KeyFile(len) => {
                write!(f, "HLS key file is {len} bytes long, not 16")
            }
            HlsError::Decrypt(what) => write!(f, "HLS AES-128 decryption: {what}"),
            HlsError::InvalidPlaylist(what) => write!(f, "HLS: {what}"),
            HlsError::LiveStalled => f.write_str("HLS: live playlist stopped changing"),
            HlsError::WouldBlock(d) => {
                write!(f, "HLS: no new segment yet; reload in {} ms", d.as_millis())
            }
            HlsError::Demux(e) => write!(f, "HLS segment: {e}"),
        }
    }
}

impl std::error::Error for HlsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            HlsError::Playlist { error, .. } => Some(error),
            HlsError::Uri { error, .. } => Some(error),
            HlsError::Fetch { error, .. } | HlsError::Demux(error) => Some(error),
            _ => None,
        }
    }
}

impl From<HlsError> for oxideav_core::Error {
    fn from(e: HlsError) -> Self {
        use oxideav_core::Error;
        match e {
            HlsError::UnsupportedEncryption { .. } | HlsError::UnsupportedSegment(_) => {
                Error::Unsupported(e.to_string())
            }
            HlsError::NoPlayableVariant => Error::Unsupported(e.to_string()),
            // The fetcher's error says what kind of failure it was.
            HlsError::Fetch { uri, error } => match error {
                Error::Io(io) => Error::Io(std::io::Error::new(
                    io.kind(),
                    format!("HLS fetch of {uri}: {io}"),
                )),
                Error::Unsupported(m) => Error::Unsupported(format!("HLS fetch of {uri}: {m}")),
                Error::ResourceExhausted(m) => {
                    Error::ResourceExhausted(format!("HLS fetch of {uri}: {m}"))
                }
                other => Error::Other(format!("HLS fetch of {uri}: {other}")),
            },
            HlsError::LiveStalled => Error::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                e.to_string(),
            )),
            HlsError::WouldBlock(_) => Error::NeedMore,
            HlsError::Demux(inner) => inner,
            other => Error::InvalidData(other.to_string()),
        }
    }
}
