//! What can be wrong with a playlist.

use std::fmt;

/// The class of a [`PlaylistError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PlaylistErrorKind {
    /// The first line is not `#EXTM3U` (RFC 8216 §4.3.1.1).
    MissingHeader,
    /// The bytes are not UTF-8 (§4.1).
    InvalidUtf8,
    /// The text starts with a byte order mark (§4.1).
    ByteOrderMark,
    /// A control character other than CR and LF (§4.1).
    ControlCharacter,
    /// A configured bound was passed: input size, line length, or the
    /// number of segments, variants, renditions, attributes or
    /// retained unknown tags. See [`ParseOptions`](crate::ParseOptions).
    LimitExceeded,
    /// An attribute list that does not follow §4.2.
    InvalidAttributeList,
    /// The same attribute name twice in one list (§4.2).
    DuplicateAttribute,
    /// A tag lacks an attribute its definition requires.
    MissingAttribute,
    /// A tag value or attribute value of the wrong form or out of range.
    InvalidValue,
    /// A tag that may appear once appears again.
    DuplicateTag,
    /// Tags of a media playlist and of a multivariant playlist in one
    /// file (§4.3.2, §4.3.4).
    MixedPlaylist,
    /// A segment URI without an `EXTINF` before it (§4.3.2.1).
    MissingDuration,
    /// A media playlist without `EXT-X-TARGETDURATION` (§4.3.3.1).
    MissingTargetDuration,
    /// `EXT-X-BYTERANGE` without an offset where no previous segment
    /// of the same resource gives one (§4.3.2.2).
    UndefinedByteRange,
    /// `EXT-X-STREAM-INF` not followed by a URI line (§4.3.4.2).
    MissingUri,
    /// A tag in a place its definition forbids (`EXT-X-MEDIA-SEQUENCE`
    /// after the first segment, §4.3.3.2).
    MisplacedTag,
}

/// A playlist that could not be parsed: what was wrong and on which
/// line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistError {
    kind: PlaylistErrorKind,
    line: usize,
    detail: String,
}

impl PlaylistError {
    pub(crate) fn new(kind: PlaylistErrorKind, line: usize, detail: impl Into<String>) -> Self {
        Self {
            kind,
            line,
            detail: detail.into(),
        }
    }

    /// The class of the error.
    pub fn kind(&self) -> PlaylistErrorKind {
        self.kind
    }

    /// The 1-based line the error is on; 0 when it is about the whole
    /// input.
    pub fn line(&self) -> usize {
        self.line
    }

    /// What exactly was wrong (a tag or attribute name, the bound that
    /// was passed).
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for PlaylistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            PlaylistErrorKind::MissingHeader => "not a playlist: the first line is not #EXTM3U",
            PlaylistErrorKind::InvalidUtf8 => "playlist is not UTF-8",
            PlaylistErrorKind::ByteOrderMark => "playlist starts with a byte order mark",
            PlaylistErrorKind::ControlCharacter => "control character in playlist",
            PlaylistErrorKind::LimitExceeded => "playlist exceeds a parsing limit",
            PlaylistErrorKind::InvalidAttributeList => "malformed attribute list",
            PlaylistErrorKind::DuplicateAttribute => "attribute appears twice",
            PlaylistErrorKind::MissingAttribute => "required attribute missing",
            PlaylistErrorKind::InvalidValue => "invalid value",
            PlaylistErrorKind::DuplicateTag => "tag appears more than once",
            PlaylistErrorKind::MixedPlaylist => {
                "media playlist tags and multivariant playlist tags in one playlist"
            }
            PlaylistErrorKind::MissingDuration => "segment without EXTINF",
            PlaylistErrorKind::MissingTargetDuration => {
                "media playlist without EXT-X-TARGETDURATION"
            }
            PlaylistErrorKind::UndefinedByteRange => {
                "EXT-X-BYTERANGE without an offset and no previous range to continue"
            }
            PlaylistErrorKind::MissingUri => "EXT-X-STREAM-INF without a URI line",
            PlaylistErrorKind::MisplacedTag => "tag is not allowed here",
        };
        f.write_str(what)?;
        if !self.detail.is_empty() {
            write!(f, ": {}", self.detail)?;
        }
        if self.line != 0 {
            write!(f, " (line {})", self.line)?;
        }
        Ok(())
    }
}

impl std::error::Error for PlaylistError {}
