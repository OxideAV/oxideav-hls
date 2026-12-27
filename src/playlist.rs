//! The typed playlist: what a parsed `.m3u8` says.
//!
//! Every record here is plain data. URIs are kept as written; resolve
//! them against the playlist's own URI with the `resolved_uri` methods
//! (or [`crate::uri::resolve`]).

use std::sync::Arc;
use std::time::Duration;

use crate::codecs::{self, Codec};
use crate::datetime::DateTime;
use crate::uri::{self, UriError};

/// Generates `with_<field>` setters for a `#[non_exhaustive]` record.
macro_rules! setters {
    ($ty:ident { $($method:ident => $field:ident : $t:ty),* $(,)? }) => {
        impl $ty {
            $(
                #[doc = concat!("Set [`", stringify!($ty), "::", stringify!($field), "`].")]
                pub fn $method(mut self, value: $t) -> Self {
                    self.$field = value;
                    self
                }
            )*
        }
    };
}

/// A sub-range of a resource: `length` bytes from `offset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ByteRange {
    /// First byte, from the start of the resource.
    pub offset: u64,
    /// Number of bytes.
    pub length: u64,
}

impl ByteRange {
    /// `length` bytes from `offset`.
    pub fn new(offset: u64, length: u64) -> Self {
        Self { offset, length }
    }

    /// The byte after the last one (saturating).
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.length)
    }
}

/// `RESOLUTION`: the display size of a variant's video, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Resolution {
    /// Horizontal size.
    pub width: u64,
    /// Vertical size.
    pub height: u64,
}

impl Resolution {
    /// `width` × `height`.
    pub fn new(width: u64, height: u64) -> Self {
        Self { width, height }
    }
}

/// `METHOD` of an `EXT-X-KEY` (RFC 8216 §4.3.2.4).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum KeyMethod {
    /// Not encrypted.
    None,
    /// Whole segments under AES-128 CBC with PKCS7 padding.
    Aes128,
    /// Media samples encrypted inside the segment.
    SampleAes,
    /// A method this crate has no name for, as written. Segments under
    /// it must not be decrypted or played as if they were clear
    /// (§6.3.6), so the tag is kept instead of ignored.
    Other(String),
}

impl KeyMethod {
    /// The enumerated string of the method.
    pub fn as_str(&self) -> &str {
        match self {
            KeyMethod::None => "NONE",
            KeyMethod::Aes128 => "AES-128",
            KeyMethod::SampleAes => "SAMPLE-AES",
            KeyMethod::Other(s) => s,
        }
    }
}

/// An `EXT-X-KEY` or `EXT-X-SESSION-KEY`: how segments are encrypted
/// and where the key is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Key {
    /// `METHOD`.
    pub method: KeyMethod,
    /// `URI`: where to obtain the key, as written.
    pub uri: Option<String>,
    /// `IV`: the 128-bit initialization vector, big-endian.
    pub iv: Option<[u8; 16]>,
    /// `KEYFORMAT`, when stated; see [`Key::keyformat`].
    pub keyformat: Option<String>,
    /// `KEYFORMATVERSIONS`, as written (`"1/2/5"`).
    pub keyformatversions: Option<String>,
}

impl Key {
    /// A key record of the given method with nothing else set.
    pub fn new(method: KeyMethod) -> Self {
        Self {
            method,
            uri: None,
            iv: None,
            keyformat: None,
            keyformatversions: None,
        }
    }

    /// The key format in force: `KEYFORMAT`, or `"identity"` when the
    /// tag has none (§4.3.2.4).
    pub fn keyformat(&self) -> &str {
        self.keyformat.as_deref().unwrap_or("identity")
    }

    /// The IV to decrypt the segment with Media Sequence Number
    /// `media_sequence` (§5.2): the `IV` attribute when present, else
    /// the sequence number as a 128-bit big-endian number.
    pub fn iv_for(&self, media_sequence: u64) -> [u8; 16] {
        self.iv
            .unwrap_or_else(|| u128::from(media_sequence).to_be_bytes())
    }

    /// [`Key::uri`] resolved against the playlist's URI.
    pub fn resolved_uri(&self, base: &str) -> Option<Result<String, UriError>> {
        self.uri.as_deref().map(|u| uri::resolve(base, u))
    }
}

setters!(Key {
    with_uri => uri: Option<String>,
    with_iv => iv: Option<[u8; 16]>,
    with_keyformat => keyformat: Option<String>,
    with_keyformatversions => keyformatversions: Option<String>,
});

/// An `EXT-X-MAP`: the Media Initialization Section of the segments
/// after it (§4.3.2.5).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Map {
    /// `URI`, as written.
    pub uri: String,
    /// `BYTERANGE`; `None` is the whole resource.
    pub byte_range: Option<ByteRange>,
    /// The `EXT-X-KEY` records in force where the tag stood: the
    /// section is encrypted like a segment there (§4.3.2.4).
    pub keys: Arc<[Key]>,
}

impl Map {
    /// The whole resource at `uri`, not encrypted.
    pub fn new(uri: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            byte_range: None,
            keys: Arc::from([]),
        }
    }

    /// [`Map::uri`] resolved against the playlist's URI.
    pub fn resolved_uri(&self, base: &str) -> Result<String, UriError> {
        uri::resolve(base, &self.uri)
    }
}

setters!(Map {
    with_byte_range => byte_range: Option<ByteRange>,
    with_keys => keys: Arc<[Key]>,
});

/// One Media Segment: a URI line and the tags that apply to it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Segment {
    /// The URI line, as written.
    pub uri: String,
    /// `EXTINF` duration.
    pub duration: Duration,
    /// `EXTINF` title, when not empty.
    pub title: Option<String>,
    /// `EXT-X-BYTERANGE`, with the offset worked out when the tag
    /// left it to follow the previous segment. `None` is the whole
    /// resource.
    pub byte_range: Option<ByteRange>,
    /// An `EXT-X-DISCONTINUITY` stands before this segment.
    pub discontinuity: bool,
    /// The `EXT-X-KEY` records that apply, one per key format; empty
    /// for a segment that is not encrypted.
    pub keys: Arc<[Key]>,
    /// The `EXT-X-MAP` that applies.
    pub map: Option<Arc<Map>>,
    /// `EXT-X-PROGRAM-DATE-TIME` written on this segment. See
    /// [`MediaPlaylist::program_date_time`] for the extrapolated date
    /// of any segment.
    pub program_date_time: Option<DateTime>,
    /// Media Sequence Number (§4.3.3.2).
    pub media_sequence: u64,
    /// Discontinuity Sequence Number (§4.3.3.3).
    pub discontinuity_sequence: u64,
}

impl Segment {
    /// A segment that is the whole resource at `uri`.
    pub fn new(uri: impl Into<String>, duration: Duration) -> Self {
        Self {
            uri: uri.into(),
            duration,
            title: None,
            byte_range: None,
            discontinuity: false,
            keys: Arc::from([]),
            map: None,
            program_date_time: None,
            media_sequence: 0,
            discontinuity_sequence: 0,
        }
    }

    /// [`Segment::uri`] resolved against the playlist's URI.
    pub fn resolved_uri(&self, base: &str) -> Result<String, UriError> {
        uri::resolve(base, &self.uri)
    }

    /// The key to decrypt this segment with: the `identity` record if
    /// there is one, else the first. `None` when the segment is not
    /// encrypted.
    pub fn key(&self) -> Option<&Key> {
        pick_key(&self.keys)
    }
}

pub(crate) fn pick_key(keys: &[Key]) -> Option<&Key> {
    keys.iter()
        .find(|k| k.keyformat() == "identity")
        .or_else(|| keys.first())
        .filter(|k| k.method != KeyMethod::None)
}

setters!(Segment {
    with_title => title: Option<String>,
    with_byte_range => byte_range: Option<ByteRange>,
    with_discontinuity => discontinuity: bool,
    with_keys => keys: Arc<[Key]>,
    with_map => map: Option<Arc<Map>>,
    with_program_date_time => program_date_time: Option<DateTime>,
    with_media_sequence => media_sequence: u64,
    with_discontinuity_sequence => discontinuity_sequence: u64,
});

/// `EXT-X-PLAYLIST-TYPE` (§4.3.3.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PlaylistType {
    /// Segments are only ever added at the end.
    Event,
    /// The playlist does not change.
    Vod,
}

/// `EXT-X-START` (§4.3.5.2).
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Start {
    /// `TIME-OFFSET` in seconds: from the beginning when positive,
    /// from the end when negative.
    pub time_offset: f64,
    /// `PRECISE`.
    pub precise: bool,
}

impl Start {
    /// A start point at `time_offset` seconds, not precise.
    pub fn new(time_offset: f64) -> Self {
        Self {
            time_offset,
            precise: false,
        }
    }
}

setters!(Start { with_precise => precise: bool });

/// An `EXT-X-DATERANGE` (§4.3.2.7).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct DateRange {
    /// `ID`.
    pub id: String,
    /// `CLASS`.
    pub class: Option<String>,
    /// `START-DATE`.
    pub start_date: DateTime,
    /// `END-DATE`.
    pub end_date: Option<DateTime>,
    /// `DURATION` in seconds.
    pub duration: Option<f64>,
    /// `PLANNED-DURATION` in seconds.
    pub planned_duration: Option<f64>,
    /// `END-ON-NEXT=YES`.
    pub end_on_next: bool,
    /// Every other attribute (`X-…` client attributes, `SCTE35-…`),
    /// name and value as written; a quoted value keeps its quotes.
    pub other_attributes: Vec<(String, String)>,
}

impl DateRange {
    /// A date range with the two required attributes.
    pub fn new(id: impl Into<String>, start_date: DateTime) -> Self {
        Self {
            id: id.into(),
            class: None,
            start_date,
            end_date: None,
            duration: None,
            planned_duration: None,
            end_on_next: false,
            other_attributes: Vec::new(),
        }
    }
}

setters!(DateRange {
    with_class => class: Option<String>,
    with_end_date => end_date: Option<DateTime>,
    with_duration => duration: Option<f64>,
    with_planned_duration => planned_duration: Option<f64>,
    with_end_on_next => end_on_next: bool,
    with_other_attributes => other_attributes: Vec<(String, String)>,
});

/// A Media Playlist: the segments of one rendition.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct MediaPlaylist {
    /// `EXT-X-VERSION`.
    pub version: Option<u64>,
    /// `EXT-X-TARGETDURATION`.
    pub target_duration: Duration,
    /// `EXT-X-MEDIA-SEQUENCE`: the sequence number of the first
    /// segment (0 without the tag).
    pub media_sequence: u64,
    /// `EXT-X-DISCONTINUITY-SEQUENCE` (0 without the tag).
    pub discontinuity_sequence: u64,
    /// `EXT-X-ENDLIST`: no segment will be added.
    pub end_list: bool,
    /// `EXT-X-PLAYLIST-TYPE`.
    pub playlist_type: Option<PlaylistType>,
    /// `EXT-X-I-FRAMES-ONLY`.
    pub i_frames_only: bool,
    /// `EXT-X-INDEPENDENT-SEGMENTS`.
    pub independent_segments: bool,
    /// `EXT-X-START`.
    pub start: Option<Start>,
    /// The segments, in playlist order.
    pub segments: Vec<Segment>,
    /// `EXT-X-DATERANGE` tags, in playlist order.
    pub date_ranges: Vec<DateRange>,
    /// Tags this crate does not interpret, whole lines as written
    /// (`#EXT-X-PART-INF:PART-TARGET=1.0`), in playlist order.
    pub unknown_tags: Vec<String>,
}

impl MediaPlaylist {
    /// An empty playlist with the given target duration.
    pub fn new(target_duration: Duration) -> Self {
        Self {
            version: None,
            target_duration,
            media_sequence: 0,
            discontinuity_sequence: 0,
            end_list: false,
            playlist_type: None,
            i_frames_only: false,
            independent_segments: false,
            start: None,
            segments: Vec::new(),
            date_ranges: Vec::new(),
            unknown_tags: Vec::new(),
        }
    }

    /// The duration of the playlist: the sum of its segments' (§4.1).
    /// For a playlist with `EXT-X-ENDLIST` this is the duration of
    /// the presentation.
    pub fn duration(&self) -> Duration {
        self.segments
            .iter()
            .fold(Duration::ZERO, |t, s| t.saturating_add(s.duration))
    }

    /// `true` when the playlist can still change and has to be
    /// reloaded (§6.3.4): it is not `VOD`, and it has no
    /// `EXT-X-ENDLIST`.
    pub fn is_live(&self) -> bool {
        !self.end_list && self.playlist_type != Some(PlaylistType::Vod)
    }

    /// When each segment starts, counted from the first one in the
    /// playlist; one more entry at the end holds the total.
    pub fn start_times(&self) -> Vec<Duration> {
        let mut out = Vec::with_capacity(self.segments.len() + 1);
        let mut t = Duration::ZERO;
        out.push(t);
        for s in &self.segments {
            t = t.saturating_add(s.duration);
            out.push(t);
        }
        out
    }

    /// The segment holding `time` (counted from the start of the
    /// first segment): its index and how far into it `time` lies. A
    /// time at or past the end gives the last segment; `None` for a
    /// playlist without segments.
    ///
    /// ```
    /// use std::time::Duration;
    /// use oxideav_hls::Playlist;
    ///
    /// let text = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\na.ts\n#EXTINF:4,\nb.ts\n#EXTINF:2.5,\nc.ts\n#EXT-X-ENDLIST\n";
    /// let media = Playlist::parse(text).unwrap().into_media().unwrap();
    /// assert_eq!(media.duration(), Duration::from_millis(10_500));
    /// assert_eq!(media.segment_at(Duration::from_secs(5)), Some((1, Duration::from_secs(1))));
    /// assert_eq!(media.segments[media.segment_at(Duration::from_secs(60)).unwrap().0].uri, "c.ts");
    /// ```
    pub fn segment_at(&self, time: Duration) -> Option<(usize, Duration)> {
        let mut start = Duration::ZERO;
        let last = self.segments.len().checked_sub(1)?;
        for (i, s) in self.segments.iter().enumerate() {
            let end = start.saturating_add(s.duration);
            if time < end || i == last {
                return Some((i, time.saturating_sub(start).min(s.duration)));
            }
            start = end;
        }
        None
    }

    /// Index of the segment with Media Sequence Number `sequence`.
    pub fn index_of_sequence(&self, sequence: u64) -> Option<usize> {
        let i = usize::try_from(sequence.checked_sub(self.media_sequence)?).ok()?;
        (i < self.segments.len()).then_some(i)
    }

    /// The date of the first sample of segment `index`: its own
    /// `EXT-X-PROGRAM-DATE-TIME`, or one extrapolated forward from the
    /// last tag before it, or backward from the first tag after it
    /// (§6.3.3). An `EXT-X-DISCONTINUITY` is not extrapolated across.
    pub fn program_date_time(&self, index: usize) -> Option<DateTime> {
        let seg = self.segments.get(index)?;
        if let Some(t) = seg.program_date_time {
            return Some(t);
        }
        let mut elapsed = Duration::ZERO;
        for i in (0..index).rev() {
            if self.segments[i + 1].discontinuity {
                break;
            }
            elapsed = elapsed.saturating_add(self.segments[i].duration);
            if let Some(t) = self.segments[i].program_date_time {
                return Some(t.plus(elapsed));
            }
        }
        let mut ahead = Duration::ZERO;
        for i in index..self.segments.len().saturating_sub(1) {
            if self.segments[i + 1].discontinuity {
                break;
            }
            ahead = ahead.saturating_add(self.segments[i].duration);
            if let Some(t) = self.segments[i + 1].program_date_time {
                return Some(t.minus(ahead));
            }
        }
        None
    }

    /// Where `EXT-X-START` says to begin, as a time from the start of
    /// the first segment, clamped to the playlist (§4.3.5.2). `None`
    /// without the tag.
    pub fn start_position(&self) -> Option<Duration> {
        let start = self.start?;
        let total = self.duration();
        let offset = Duration::try_from_secs_f64(start.time_offset.abs()).unwrap_or(Duration::MAX);
        Some(if start.time_offset >= 0.0 {
            offset.min(total)
        } else {
            total.saturating_sub(offset)
        })
    }

    /// The segment a client should start a live playlist at: the
    /// last one that starts at least three target durations before
    /// the end of the playlist (§6.3.3); the first segment when the
    /// playlist is shorter than that. `None` without segments.
    pub fn live_start_index(&self) -> Option<usize> {
        let starts = self.start_times();
        let total = *starts.last()?;
        let limit = total.saturating_sub(self.target_duration.saturating_mul(3));
        let n = self.segments.len();
        if n == 0 {
            return None;
        }
        Some(
            (0..n)
                .rev()
                .find(|&i| starts[i] <= limit)
                .unwrap_or_default(),
        )
    }
}

setters!(MediaPlaylist {
    with_version => version: Option<u64>,
    with_media_sequence => media_sequence: u64,
    with_discontinuity_sequence => discontinuity_sequence: u64,
    with_end_list => end_list: bool,
    with_playlist_type => playlist_type: Option<PlaylistType>,
    with_i_frames_only => i_frames_only: bool,
    with_independent_segments => independent_segments: bool,
    with_start => start: Option<Start>,
    with_segments => segments: Vec<Segment>,
    with_date_ranges => date_ranges: Vec<DateRange>,
    with_unknown_tags => unknown_tags: Vec<String>,
});

/// `TYPE` of an `EXT-X-MEDIA` (§4.3.4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RenditionType {
    /// `AUDIO`.
    Audio,
    /// `VIDEO`.
    Video,
    /// `SUBTITLES`.
    Subtitles,
    /// `CLOSED-CAPTIONS`: carried inside the video segments.
    ClosedCaptions,
}

impl RenditionType {
    /// The enumerated string of the type.
    pub fn as_str(&self) -> &'static str {
        match self {
            RenditionType::Audio => "AUDIO",
            RenditionType::Video => "VIDEO",
            RenditionType::Subtitles => "SUBTITLES",
            RenditionType::ClosedCaptions => "CLOSED-CAPTIONS",
        }
    }
}

/// An `EXT-X-MEDIA`: one alternative rendition (§4.3.4.1).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Rendition {
    /// `TYPE`.
    pub media_type: RenditionType,
    /// `URI` of its Media Playlist, as written. `None`: the media is
    /// in the playlist of the variant that names the group.
    pub uri: Option<String>,
    /// `GROUP-ID`.
    pub group_id: String,
    /// `LANGUAGE` (an RFC 5646 tag).
    pub language: Option<String>,
    /// `ASSOC-LANGUAGE`.
    pub assoc_language: Option<String>,
    /// `NAME`.
    pub name: String,
    /// `DEFAULT=YES`.
    pub default: bool,
    /// `AUTOSELECT=YES`.
    pub autoselect: bool,
    /// `FORCED=YES`.
    pub forced: bool,
    /// `INSTREAM-ID` (`CC1`, `SERVICE3`).
    pub instream_id: Option<String>,
    /// `CHARACTERISTICS`, as written (comma-separated UTIs).
    pub characteristics: Option<String>,
    /// `CHANNELS`, as written; see [`Rendition::channel_count`].
    pub channels: Option<String>,
    /// Attributes this crate does not interpret, name and value as
    /// written; a quoted value keeps its quotes.
    pub other_attributes: Vec<(String, String)>,
}

impl Rendition {
    /// A rendition with the three required attributes.
    pub fn new(
        media_type: RenditionType,
        group_id: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            media_type,
            uri: None,
            group_id: group_id.into(),
            language: None,
            assoc_language: None,
            name: name.into(),
            default: false,
            autoselect: false,
            forced: false,
            instream_id: None,
            characteristics: None,
            channels: None,
            other_attributes: Vec::new(),
        }
    }

    /// The first `CHANNELS` parameter: the count of audio channels.
    pub fn channel_count(&self) -> Option<u32> {
        let first = self.channels.as_deref()?.split('/').next()?;
        crate::attr::parse_decimal_integer(first).and_then(|v| u32::try_from(v).ok())
    }

    /// [`Rendition::uri`] resolved against the playlist's URI.
    pub fn resolved_uri(&self, base: &str) -> Option<Result<String, UriError>> {
        self.uri.as_deref().map(|u| uri::resolve(base, u))
    }
}

setters!(Rendition {
    with_uri => uri: Option<String>,
    with_language => language: Option<String>,
    with_assoc_language => assoc_language: Option<String>,
    with_default => default: bool,
    with_autoselect => autoselect: bool,
    with_forced => forced: bool,
    with_instream_id => instream_id: Option<String>,
    with_characteristics => characteristics: Option<String>,
    with_channels => channels: Option<String>,
    with_other_attributes => other_attributes: Vec<(String, String)>,
});

/// `HDCP-LEVEL` (§4.3.4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum HdcpLevel {
    /// `NONE`: no output copy protection needed.
    None,
    /// `TYPE-0`: needs HDCP Type 0 or equivalent.
    Type0,
}

/// `VIDEO-RANGE`: the dynamic range of a variant's video.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum VideoRange {
    /// `SDR`.
    Sdr,
    /// `HLG`.
    Hlg,
    /// `PQ`.
    Pq,
    /// A value this crate has no name for, as written.
    Other(String),
}

impl VideoRange {
    /// The enumerated string of the range.
    pub fn as_str(&self) -> &str {
        match self {
            VideoRange::Sdr => "SDR",
            VideoRange::Hlg => "HLG",
            VideoRange::Pq => "PQ",
            VideoRange::Other(s) => s,
        }
    }
}

/// `CLOSED-CAPTIONS` of an `EXT-X-STREAM-INF` (§4.3.4.2).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ClosedCaptions {
    /// `NONE`: no variant has closed captions.
    None,
    /// The `GROUP-ID` of the closed-caption renditions.
    Group(String),
}

/// An `EXT-X-STREAM-INF` and its URI line: a Variant Stream
/// (§4.3.4.2).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Variant {
    /// The URI line: the variant's Media Playlist, as written.
    pub uri: String,
    /// `BANDWIDTH`: peak bits per second.
    pub bandwidth: u64,
    /// `AVERAGE-BANDWIDTH`: average bits per second.
    pub average_bandwidth: Option<u64>,
    /// `CODECS`, as written; see [`Variant::codecs`].
    pub codecs: Option<String>,
    /// `RESOLUTION`.
    pub resolution: Option<Resolution>,
    /// `FRAME-RATE`.
    pub frame_rate: Option<f64>,
    /// `HDCP-LEVEL`.
    pub hdcp_level: Option<HdcpLevel>,
    /// `VIDEO-RANGE`.
    pub video_range: Option<VideoRange>,
    /// `AUDIO`: the `GROUP-ID` of its audio renditions.
    pub audio: Option<String>,
    /// `VIDEO`: the `GROUP-ID` of its video renditions.
    pub video: Option<String>,
    /// `SUBTITLES`: the `GROUP-ID` of its subtitle renditions.
    pub subtitles: Option<String>,
    /// `CLOSED-CAPTIONS`.
    pub closed_captions: Option<ClosedCaptions>,
    /// Attributes this crate does not interpret, name and value as
    /// written; a quoted value keeps its quotes.
    pub other_attributes: Vec<(String, String)>,
}

impl Variant {
    /// A variant with the required URI and `BANDWIDTH`.
    pub fn new(uri: impl Into<String>, bandwidth: u64) -> Self {
        Self {
            uri: uri.into(),
            bandwidth,
            average_bandwidth: None,
            codecs: None,
            resolution: None,
            frame_rate: None,
            hdcp_level: None,
            video_range: None,
            audio: None,
            video: None,
            subtitles: None,
            closed_captions: None,
            other_attributes: Vec::new(),
        }
    }

    /// The entries of `CODECS`, each with the codec it names. Empty
    /// without the attribute.
    pub fn codecs(&self) -> Vec<Codec<'_>> {
        self.codecs
            .as_deref()
            .map(codecs::parse_codecs)
            .unwrap_or_default()
    }

    /// [`Variant::uri`] resolved against the playlist's URI.
    pub fn resolved_uri(&self, base: &str) -> Result<String, UriError> {
        uri::resolve(base, &self.uri)
    }
}

setters!(Variant {
    with_average_bandwidth => average_bandwidth: Option<u64>,
    with_codecs => codecs: Option<String>,
    with_resolution => resolution: Option<Resolution>,
    with_frame_rate => frame_rate: Option<f64>,
    with_hdcp_level => hdcp_level: Option<HdcpLevel>,
    with_video_range => video_range: Option<VideoRange>,
    with_audio => audio: Option<String>,
    with_video => video: Option<String>,
    with_subtitles => subtitles: Option<String>,
    with_closed_captions => closed_captions: Option<ClosedCaptions>,
    with_other_attributes => other_attributes: Vec<(String, String)>,
});

/// An `EXT-X-I-FRAME-STREAM-INF`: an I-frame playlist (§4.3.4.3).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct IFrameVariant {
    /// `URI` of the I-frame Media Playlist, as written.
    pub uri: String,
    /// `BANDWIDTH`.
    pub bandwidth: u64,
    /// `AVERAGE-BANDWIDTH`.
    pub average_bandwidth: Option<u64>,
    /// `CODECS`, as written.
    pub codecs: Option<String>,
    /// `RESOLUTION`.
    pub resolution: Option<Resolution>,
    /// `HDCP-LEVEL`.
    pub hdcp_level: Option<HdcpLevel>,
    /// `VIDEO-RANGE`.
    pub video_range: Option<VideoRange>,
    /// `VIDEO`: the `GROUP-ID` of its video renditions.
    pub video: Option<String>,
    /// Attributes this crate does not interpret, as written.
    pub other_attributes: Vec<(String, String)>,
}

impl IFrameVariant {
    /// An I-frame variant with the required `URI` and `BANDWIDTH`.
    pub fn new(uri: impl Into<String>, bandwidth: u64) -> Self {
        Self {
            uri: uri.into(),
            bandwidth,
            average_bandwidth: None,
            codecs: None,
            resolution: None,
            hdcp_level: None,
            video_range: None,
            video: None,
            other_attributes: Vec::new(),
        }
    }

    /// The entries of `CODECS`, each with the codec it names.
    pub fn codecs(&self) -> Vec<Codec<'_>> {
        self.codecs
            .as_deref()
            .map(codecs::parse_codecs)
            .unwrap_or_default()
    }

    /// [`IFrameVariant::uri`] resolved against the playlist's URI.
    pub fn resolved_uri(&self, base: &str) -> Result<String, UriError> {
        uri::resolve(base, &self.uri)
    }
}

setters!(IFrameVariant {
    with_average_bandwidth => average_bandwidth: Option<u64>,
    with_codecs => codecs: Option<String>,
    with_resolution => resolution: Option<Resolution>,
    with_hdcp_level => hdcp_level: Option<HdcpLevel>,
    with_video_range => video_range: Option<VideoRange>,
    with_video => video: Option<String>,
    with_other_attributes => other_attributes: Vec<(String, String)>,
});

/// An `EXT-X-SESSION-DATA` (§4.3.4.4).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct SessionData {
    /// `DATA-ID`.
    pub data_id: String,
    /// `VALUE`.
    pub value: Option<String>,
    /// `URI` of a JSON resource, as written.
    pub uri: Option<String>,
    /// `LANGUAGE`.
    pub language: Option<String>,
}

impl SessionData {
    /// Session data named `data_id` with nothing else set.
    pub fn new(data_id: impl Into<String>) -> Self {
        Self {
            data_id: data_id.into(),
            value: None,
            uri: None,
            language: None,
        }
    }

    /// [`SessionData::uri`] resolved against the playlist's URI.
    pub fn resolved_uri(&self, base: &str) -> Option<Result<String, UriError>> {
        self.uri.as_deref().map(|u| uri::resolve(base, u))
    }
}

setters!(SessionData {
    with_value => value: Option<String>,
    with_uri => uri: Option<String>,
    with_language => language: Option<String>,
});

/// A Multivariant Playlist (the RFC's "Master Playlist"): the
/// variants of a presentation and the renditions they can be combined
/// with.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct MultivariantPlaylist {
    /// `EXT-X-VERSION`.
    pub version: Option<u64>,
    /// `EXT-X-INDEPENDENT-SEGMENTS`.
    pub independent_segments: bool,
    /// `EXT-X-START`.
    pub start: Option<Start>,
    /// `EXT-X-STREAM-INF` variants, in playlist order.
    pub variants: Vec<Variant>,
    /// `EXT-X-I-FRAME-STREAM-INF` variants, in playlist order.
    pub i_frame_variants: Vec<IFrameVariant>,
    /// `EXT-X-MEDIA` renditions, in playlist order.
    pub renditions: Vec<Rendition>,
    /// `EXT-X-SESSION-DATA`.
    pub session_data: Vec<SessionData>,
    /// `EXT-X-SESSION-KEY`.
    pub session_keys: Vec<Key>,
    /// Tags this crate does not interpret, whole lines as written.
    pub unknown_tags: Vec<String>,
}

impl MultivariantPlaylist {
    /// An empty playlist.
    pub fn new() -> Self {
        Self::default()
    }

    /// The renditions of one group: those of type `media_type` whose
    /// `GROUP-ID` is `group_id`, in playlist order.
    pub fn group<'a>(
        &'a self,
        media_type: RenditionType,
        group_id: &'a str,
    ) -> impl Iterator<Item = &'a Rendition> + 'a {
        self.renditions
            .iter()
            .filter(move |r| r.media_type == media_type && r.group_id == group_id)
    }

    /// The audio renditions `variant` can be played with (its `AUDIO`
    /// group); empty when it names none.
    pub fn audio_renditions<'a>(
        &'a self,
        variant: &'a Variant,
    ) -> impl Iterator<Item = &'a Rendition> + 'a {
        let group = variant.audio.as_deref();
        self.renditions.iter().filter(move |r| {
            r.media_type == RenditionType::Audio && Some(r.group_id.as_str()) == group
        })
    }

    /// The subtitle renditions `variant` can be played with.
    pub fn subtitle_renditions<'a>(
        &'a self,
        variant: &'a Variant,
    ) -> impl Iterator<Item = &'a Rendition> + 'a {
        let group = variant.subtitles.as_deref();
        self.renditions.iter().filter(move |r| {
            r.media_type == RenditionType::Subtitles && Some(r.group_id.as_str()) == group
        })
    }
}

setters!(MultivariantPlaylist {
    with_version => version: Option<u64>,
    with_independent_segments => independent_segments: bool,
    with_start => start: Option<Start>,
    with_variants => variants: Vec<Variant>,
    with_i_frame_variants => i_frame_variants: Vec<IFrameVariant>,
    with_renditions => renditions: Vec<Rendition>,
    with_session_data => session_data: Vec<SessionData>,
    with_session_keys => session_keys: Vec<Key>,
    with_unknown_tags => unknown_tags: Vec<String>,
});

/// A parsed playlist: one of the two kinds (§4.1).
#[derive(Debug, Clone, PartialEq)]
pub enum Playlist {
    /// Every URI line names a Media Playlist.
    Multivariant(MultivariantPlaylist),
    /// Every URI line names a Media Segment.
    Media(MediaPlaylist),
}

impl Playlist {
    /// The Media Playlist, if this is one.
    pub fn into_media(self) -> Option<MediaPlaylist> {
        match self {
            Playlist::Media(m) => Some(m),
            Playlist::Multivariant(_) => None,
        }
    }

    /// The Multivariant Playlist, if this is one.
    pub fn into_multivariant(self) -> Option<MultivariantPlaylist> {
        match self {
            Playlist::Multivariant(m) => Some(m),
            Playlist::Media(_) => None,
        }
    }

    /// The Media Playlist, if this is one.
    pub fn as_media(&self) -> Option<&MediaPlaylist> {
        match self {
            Playlist::Media(m) => Some(m),
            Playlist::Multivariant(_) => None,
        }
    }

    /// The Multivariant Playlist, if this is one.
    pub fn as_multivariant(&self) -> Option<&MultivariantPlaylist> {
        match self {
            Playlist::Multivariant(m) => Some(m),
            Playlist::Media(_) => None,
        }
    }
}
