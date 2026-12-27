//! Text in, a typed [`Playlist`] out (RFC 8216 §4).

use std::sync::Arc;
use std::time::Duration;

use crate::attr::{self, AttributeError, AttributeList, AttributeValue};
use crate::datetime::DateTime;
use crate::error::{PlaylistError, PlaylistErrorKind as Kind};
use crate::playlist::*;

/// Bounds and strictness for [`Playlist::parse_with`].
///
/// A playlist comes from the network, so everything it can make the
/// parser allocate is bounded: the input itself, a line, and each
/// list of records. The defaults take any real playlist (a 24-hour
/// event of 2-second segments is 43 200 of them).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParseOptions {
    /// Take what the RFC forbids and writers emit anyway: a byte order
    /// mark, tabs and trailing blanks, blanks inside attribute lists,
    /// `EXTINF` without its comma, a repeated or missing
    /// `EXT-X-TARGETDURATION` (the longest segment is used), a
    /// malformed date, and repeated once-only tags (the first wins).
    /// Off by default.
    pub lenient: bool,
    /// Largest input, in bytes (default 8 MiB).
    pub max_bytes: usize,
    /// Longest line, in bytes (default 64 KiB).
    pub max_line_len: usize,
    /// Most segments in a Media Playlist (default 200 000).
    pub max_segments: usize,
    /// Most variants, and most I-frame variants (default 4096).
    pub max_variants: usize,
    /// Most renditions, and most date ranges, session data and session
    /// key records (default 4096 each).
    pub max_renditions: usize,
    /// Most attributes in one attribute list (default 128).
    pub max_attributes: usize,
    /// Most uninterpreted tags kept in `unknown_tags`; further ones
    /// are dropped, as the RFC lets a client ignore them (default
    /// 4096).
    pub max_unknown_tags: usize,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            lenient: false,
            max_bytes: 8 << 20,
            max_line_len: 64 << 10,
            max_segments: 200_000,
            max_variants: 4096,
            max_renditions: 4096,
            max_attributes: 128,
            max_unknown_tags: 4096,
        }
    }
}

impl ParseOptions {
    /// The defaults: strict, with the bounds listed on each field.
    pub fn new() -> Self {
        Self::default()
    }

    /// The defaults with [`lenient`](Self::lenient) on.
    pub fn lenient() -> Self {
        Self {
            lenient: true,
            ..Self::default()
        }
    }
}

macro_rules! option_setters {
    ($($method:ident => $field:ident : $t:ty),* $(,)?) => {
        impl ParseOptions {
            $(
                #[doc = concat!("Set [`ParseOptions::", stringify!($field), "`].")]
                pub fn $method(mut self, value: $t) -> Self {
                    self.$field = value;
                    self
                }
            )*
        }
    };
}

option_setters! {
    with_lenient => lenient: bool,
    with_max_bytes => max_bytes: usize,
    with_max_line_len => max_line_len: usize,
    with_max_segments => max_segments: usize,
    with_max_variants => max_variants: usize,
    with_max_renditions => max_renditions: usize,
    with_max_attributes => max_attributes: usize,
    with_max_unknown_tags => max_unknown_tags: usize,
}

/// Simultaneous `EXT-X-KEY` records (one per `KEYFORMAT`) kept for a
/// segment.
const MAX_KEY_FORMATS: usize = 16;

type Res<T> = Result<T, PlaylistError>;

/// A variant whose `EXT-X-STREAM-INF` was read and whose URI line is
/// awaited. `None` inside means the tag is ignored (an unrecognized
/// enumerated value, §6.3.1) and its URI line with it.
struct PendingVariant {
    variant: Option<Variant>,
    line: usize,
}

#[derive(Default)]
struct PendingSegment {
    extinf: Option<(Duration, Option<String>)>,
    /// `(length, offset)` of `EXT-X-BYTERANGE`.
    byte_range: Option<(u64, Option<u64>)>,
    discontinuity: bool,
    program_date_time: Option<DateTime>,
}

struct Parser<'o> {
    opts: &'o ParseOptions,
    line: usize,
    /// Line of the first tag (or URI) that only a Media Playlist has.
    media_at: Option<usize>,
    /// Line of the first tag that only a Multivariant Playlist has.
    multivariant_at: Option<usize>,

    // Either kind.
    version: Option<u64>,
    independent_segments: bool,
    start: Option<Start>,
    unknown_tags: Vec<String>,

    // Media.
    target_duration: Option<Duration>,
    media_sequence: Option<u64>,
    discontinuity_sequence: Option<u64>,
    discontinuities: u64,
    end_list: bool,
    playlist_type: Option<PlaylistType>,
    playlist_type_seen: bool,
    i_frames_only: bool,
    segments: Vec<Segment>,
    date_ranges: Vec<DateRange>,
    keys: Arc<[Key]>,
    map: Option<Arc<Map>>,
    pending: PendingSegment,
    /// Resource and end offset of the previous segment's byte range.
    last_range: Option<(String, u64)>,

    // Multivariant.
    variants: Vec<Variant>,
    i_frame_variants: Vec<IFrameVariant>,
    renditions: Vec<Rendition>,
    session_data: Vec<SessionData>,
    session_keys: Vec<Key>,
    pending_variant: Option<PendingVariant>,
}

/// What reading one tag's attributes can come to.
enum TagError {
    /// The playlist is invalid.
    Fail(PlaylistError),
    /// The tag is to be ignored (§6.3.1: an unrecognized value of a
    /// recognized enumerated-string attribute).
    Ignore,
}

impl From<PlaylistError> for TagError {
    fn from(e: PlaylistError) -> Self {
        TagError::Fail(e)
    }
}

type TagRes<T> = Result<T, TagError>;

/// The attributes of one tag, with the context for error messages.
struct Attrs<'a> {
    list: AttributeList<'a>,
    tag: &'a str,
    line: usize,
}

impl<'a> Attrs<'a> {
    fn invalid(&self, name: &str) -> PlaylistError {
        PlaylistError::new(
            Kind::InvalidValue,
            self.line,
            format!("{} {name}", self.tag),
        )
    }

    fn missing(&self, name: &str) -> PlaylistError {
        PlaylistError::new(
            Kind::MissingAttribute,
            self.line,
            format!("{} {name}", self.tag),
        )
    }

    fn quoted(&self, name: &str) -> Res<Option<String>> {
        match self.list.get(name) {
            None => Ok(None),
            Some(AttributeValue::Quoted(s)) => Ok(Some(s.to_owned())),
            Some(AttributeValue::Unquoted(_)) => Err(self.invalid(name)),
        }
    }

    fn required_quoted(&self, name: &str) -> Res<String> {
        self.quoted(name)?.ok_or_else(|| self.missing(name))
    }

    fn integer(&self, name: &str) -> Res<Option<u64>> {
        match self.list.get(name) {
            None => Ok(None),
            Some(v) => v
                .decimal_integer()
                .map(Some)
                .ok_or_else(|| self.invalid(name)),
        }
    }

    fn float(&self, name: &str) -> Res<Option<f64>> {
        match self.list.get(name) {
            None => Ok(None),
            Some(v) => v
                .decimal_float()
                .map(Some)
                .ok_or_else(|| self.invalid(name)),
        }
    }

    /// An enumerated-string: `Err(Ignore)` for a quoted value or one
    /// `map` does not know.
    fn enumerated<T>(&self, name: &str, map: impl Fn(&str) -> Option<T>) -> TagRes<Option<T>> {
        match self.list.get(name) {
            None => Ok(None),
            Some(AttributeValue::Unquoted(s)) => map(s).map(Some).ok_or(TagError::Ignore),
            Some(AttributeValue::Quoted(_)) => Err(self.invalid(name).into()),
        }
    }

    fn yes_no(&self, name: &str) -> TagRes<bool> {
        Ok(self
            .enumerated(name, |s| match s {
                "YES" => Some(true),
                "NO" => Some(false),
                _ => None,
            })?
            .unwrap_or(false))
    }

    /// Every attribute not in `known`, as written.
    fn others(&self, known: &[&str]) -> Vec<(String, String)> {
        self.list
            .iter()
            .filter(|(n, _)| !known.contains(n))
            .map(|(n, v)| {
                let v = match v {
                    AttributeValue::Quoted(s) => format!("\"{s}\""),
                    AttributeValue::Unquoted(s) => s.to_owned(),
                };
                (n.to_owned(), v)
            })
            .collect()
    }
}

/// `<n>[@<o>]` (§4.3.2.2).
fn parse_byte_range(s: &str) -> Option<(u64, Option<u64>)> {
    match s.split_once('@') {
        Some((n, o)) => Some((
            attr::parse_decimal_integer(n)?,
            Some(attr::parse_decimal_integer(o)?),
        )),
        None => Some((attr::parse_decimal_integer(s)?, None)),
    }
}

impl<'o> Parser<'o> {
    fn new(opts: &'o ParseOptions) -> Self {
        Self {
            opts,
            line: 0,
            media_at: None,
            multivariant_at: None,
            version: None,
            independent_segments: false,
            start: None,
            unknown_tags: Vec::new(),
            target_duration: None,
            media_sequence: None,
            discontinuity_sequence: None,
            discontinuities: 0,
            end_list: false,
            playlist_type: None,
            playlist_type_seen: false,
            i_frames_only: false,
            segments: Vec::new(),
            date_ranges: Vec::new(),
            keys: Arc::from([]),
            map: None,
            pending: PendingSegment::default(),
            last_range: None,
            variants: Vec::new(),
            i_frame_variants: Vec::new(),
            renditions: Vec::new(),
            session_data: Vec::new(),
            session_keys: Vec::new(),
            pending_variant: None,
        }
    }

    fn err(&self, kind: Kind, detail: impl Into<String>) -> PlaylistError {
        PlaylistError::new(kind, self.line, detail)
    }

    fn limit(&self, what: &str) -> PlaylistError {
        self.err(Kind::LimitExceeded, what)
    }

    /// A tag of a Media Playlist was met.
    fn media(&mut self) -> Res<()> {
        if self.multivariant_at.is_some() {
            return Err(self.err(Kind::MixedPlaylist, ""));
        }
        self.media_at.get_or_insert(self.line);
        Ok(())
    }

    /// A tag of a Multivariant Playlist was met.
    fn multivariant(&mut self) -> Res<()> {
        if self.media_at.is_some() {
            return Err(self.err(Kind::MixedPlaylist, ""));
        }
        self.multivariant_at.get_or_insert(self.line);
        Ok(())
    }

    /// A once-only tag appeared again: an error, or (lenient) `false`
    /// so the caller keeps the first.
    fn once(&self, seen: bool, tag: &str) -> Res<bool> {
        if !seen {
            Ok(true)
        } else if self.opts.lenient {
            Ok(false)
        } else {
            Err(self.err(Kind::DuplicateTag, tag))
        }
    }

    fn attrs<'a>(&self, tag: &'a str, value: &'a str) -> Res<Attrs<'a>> {
        let parsed = if self.opts.lenient {
            AttributeList::parse_lenient(value, self.opts.max_attributes)
        } else {
            AttributeList::parse(value, self.opts.max_attributes)
        };
        match parsed {
            Ok(list) => Ok(Attrs {
                list,
                tag,
                line: self.line,
            }),
            Err(AttributeError::Duplicate) => Err(self.err(Kind::DuplicateAttribute, tag)),
            Err(AttributeError::TooMany) => Err(self.limit("attributes in one tag")),
            Err(_) => Err(self.err(Kind::InvalidAttributeList, tag)),
        }
    }

    fn integer_value(&self, tag: &str, value: &str) -> Res<u64> {
        let value = if self.opts.lenient {
            value.trim_matches([' ', '\t'])
        } else {
            value
        };
        attr::parse_decimal_integer(value).ok_or_else(|| self.err(Kind::InvalidValue, tag))
    }

    fn unknown(&mut self, line: &str) {
        if self.unknown_tags.len() < self.opts.max_unknown_tags {
            self.unknown_tags.push(line.to_owned());
        }
    }

    fn key(&self, a: &Attrs<'_>) -> Res<Key> {
        let method = match a.list.get("METHOD") {
            None => return Err(a.missing("METHOD")),
            Some(AttributeValue::Quoted(_)) => return Err(a.invalid("METHOD")),
            Some(AttributeValue::Unquoted(m)) => match m {
                "NONE" => KeyMethod::None,
                "AES-128" => KeyMethod::Aes128,
                "SAMPLE-AES" => KeyMethod::SampleAes,
                other => KeyMethod::Other(other.to_owned()),
            },
        };
        let mut key = Key::new(method);
        key.uri = a.quoted("URI")?;
        if let Some(v) = a.list.get("IV") {
            key.iv = Some(v.hex_u128().ok_or_else(|| a.invalid("IV"))?);
        }
        key.keyformat = a.quoted("KEYFORMAT")?;
        key.keyformatversions = a.quoted("KEYFORMATVERSIONS")?;
        if key.method != KeyMethod::None && key.uri.is_none() {
            return Err(a.missing("URI"));
        }
        Ok(key)
    }

    fn stream_inf(&self, a: &Attrs<'_>) -> TagRes<Variant> {
        let bandwidth = a
            .integer("BANDWIDTH")?
            .ok_or_else(|| a.missing("BANDWIDTH"))?;
        let mut v = Variant::new(String::new(), bandwidth);
        v.average_bandwidth = a.integer("AVERAGE-BANDWIDTH")?;
        v.codecs = a.quoted("CODECS")?;
        v.resolution = resolution(a)?;
        v.frame_rate = a.float("FRAME-RATE")?;
        v.hdcp_level = hdcp_level(a)?;
        v.video_range = video_range(a)?;
        v.audio = a.quoted("AUDIO")?;
        v.video = a.quoted("VIDEO")?;
        v.subtitles = a.quoted("SUBTITLES")?;
        v.closed_captions = match a.list.get("CLOSED-CAPTIONS") {
            None => None,
            Some(AttributeValue::Quoted(g)) => Some(ClosedCaptions::Group(g.to_owned())),
            Some(AttributeValue::Unquoted("NONE")) => Some(ClosedCaptions::None),
            Some(AttributeValue::Unquoted(_)) => return Err(TagError::Ignore),
        };
        v.other_attributes = a.others(&[
            "BANDWIDTH",
            "AVERAGE-BANDWIDTH",
            "CODECS",
            "RESOLUTION",
            "FRAME-RATE",
            "HDCP-LEVEL",
            "VIDEO-RANGE",
            "AUDIO",
            "VIDEO",
            "SUBTITLES",
            "CLOSED-CAPTIONS",
        ]);
        Ok(v)
    }

    fn i_frame_stream_inf(&self, a: &Attrs<'_>) -> TagRes<IFrameVariant> {
        let bandwidth = a
            .integer("BANDWIDTH")?
            .ok_or_else(|| a.missing("BANDWIDTH"))?;
        let mut v = IFrameVariant::new(a.required_quoted("URI")?, bandwidth);
        v.average_bandwidth = a.integer("AVERAGE-BANDWIDTH")?;
        v.codecs = a.quoted("CODECS")?;
        v.resolution = resolution(a)?;
        v.hdcp_level = hdcp_level(a)?;
        v.video_range = video_range(a)?;
        v.video = a.quoted("VIDEO")?;
        v.other_attributes = a.others(&[
            "URI",
            "BANDWIDTH",
            "AVERAGE-BANDWIDTH",
            "CODECS",
            "RESOLUTION",
            "HDCP-LEVEL",
            "VIDEO-RANGE",
            "VIDEO",
        ]);
        Ok(v)
    }

    fn rendition(&self, a: &Attrs<'_>) -> TagRes<Rendition> {
        let media_type = a
            .enumerated("TYPE", |s| match s {
                "AUDIO" => Some(RenditionType::Audio),
                "VIDEO" => Some(RenditionType::Video),
                "SUBTITLES" => Some(RenditionType::Subtitles),
                "CLOSED-CAPTIONS" => Some(RenditionType::ClosedCaptions),
                _ => None,
            })?
            .ok_or_else(|| a.missing("TYPE"))?;
        let mut r = Rendition::new(
            media_type,
            a.required_quoted("GROUP-ID")?,
            a.required_quoted("NAME")?,
        );
        r.uri = a.quoted("URI")?;
        r.language = a.quoted("LANGUAGE")?;
        r.assoc_language = a.quoted("ASSOC-LANGUAGE")?;
        r.default = a.yes_no("DEFAULT")?;
        r.autoselect = a.yes_no("AUTOSELECT")?;
        r.forced = a.yes_no("FORCED")?;
        r.instream_id = a.quoted("INSTREAM-ID")?;
        r.characteristics = a.quoted("CHARACTERISTICS")?;
        r.channels = a.quoted("CHANNELS")?;
        r.other_attributes = a.others(&[
            "TYPE",
            "GROUP-ID",
            "NAME",
            "URI",
            "LANGUAGE",
            "ASSOC-LANGUAGE",
            "DEFAULT",
            "AUTOSELECT",
            "FORCED",
            "INSTREAM-ID",
            "CHARACTERISTICS",
            "CHANNELS",
        ]);
        Ok(r)
    }

    fn start_tag(&self, a: &Attrs<'_>) -> TagRes<Start> {
        let time_offset = a
            .list
            .get("TIME-OFFSET")
            .ok_or_else(|| a.missing("TIME-OFFSET"))?
            .signed_decimal_float()
            .ok_or_else(|| a.invalid("TIME-OFFSET"))?;
        Ok(Start::new(time_offset).with_precise(a.yes_no("PRECISE")?))
    }

    /// `None`: a tag with illegal syntax, which a client should
    /// ignore (§4.3.2.7).
    fn date_range(&self, a: &Attrs<'_>) -> Option<DateRange> {
        let id = a.list.get("ID")?.quoted()?;
        let start = DateTime::parse(a.list.get("START-DATE")?.quoted()?)?;
        let mut d = DateRange::new(id, start);
        d.class = a.quoted("CLASS").ok()?;
        d.end_date = match a.list.get("END-DATE") {
            Some(v) => Some(DateTime::parse(v.quoted()?)?),
            None => None,
        };
        d.duration = a.float("DURATION").ok()?;
        d.planned_duration = a.float("PLANNED-DURATION").ok()?;
        d.end_on_next = match a.list.get("END-ON-NEXT") {
            None => false,
            Some(AttributeValue::Unquoted("YES")) => true,
            Some(_) => return None,
        };
        d.other_attributes = a.others(&[
            "ID",
            "CLASS",
            "START-DATE",
            "END-DATE",
            "DURATION",
            "PLANNED-DURATION",
            "END-ON-NEXT",
        ]);
        Some(d)
    }

    /// One `#EXT…` line: `name` up to the colon, `value` after it.
    fn tag(&mut self, whole: &str, name: &str, value: &str) -> Res<()> {
        match name {
            "#EXTM3U" => {}
            "#EXT-X-VERSION" => {
                if self.once(self.version.is_some(), name)? {
                    self.version = Some(self.integer_value(name, value)?);
                }
            }
            "#EXT-X-INDEPENDENT-SEGMENTS" => {
                self.once(self.independent_segments, name)?;
                self.independent_segments = true;
            }
            "#EXT-X-START" => {
                if self.once(self.start.is_some(), name)? {
                    let a = self.attrs(name, value)?;
                    match self.start_tag(&a) {
                        Ok(s) => self.start = Some(s),
                        Err(TagError::Ignore) => {}
                        Err(TagError::Fail(e)) => return Err(e),
                    }
                }
            }

            // Media Segment tags (§4.3.2).
            "#EXTINF" => {
                self.media()?;
                let (duration, title) = match value.split_once(',') {
                    Some((d, t)) => (d, t),
                    None if self.opts.lenient => (value, ""),
                    None => return Err(self.err(Kind::InvalidValue, name)),
                };
                let duration = if self.opts.lenient {
                    duration.trim_matches([' ', '\t'])
                } else {
                    duration
                };
                let duration = attr::parse_seconds(duration)
                    .ok_or_else(|| self.err(Kind::InvalidValue, name))?;
                let title = (!title.is_empty()).then(|| title.to_owned());
                self.pending.extinf = Some((duration, title));
            }
            "#EXT-X-BYTERANGE" => {
                self.media()?;
                self.pending.byte_range = Some(
                    parse_byte_range(value).ok_or_else(|| self.err(Kind::InvalidValue, name))?,
                );
            }
            "#EXT-X-DISCONTINUITY" => {
                self.media()?;
                self.pending.discontinuity = true;
                self.discontinuities = self.discontinuities.saturating_add(1);
            }
            "#EXT-X-KEY" => {
                self.media()?;
                let a = self.attrs(name, value)?;
                let key = self.key(&a)?;
                if key.method == KeyMethod::None {
                    // Segments from here on are not encrypted.
                    self.keys = Arc::from([]);
                } else {
                    let mut keys: Vec<Key> = self
                        .keys
                        .iter()
                        .filter(|k| k.keyformat() != key.keyformat())
                        .cloned()
                        .collect();
                    if keys.len() >= MAX_KEY_FORMATS {
                        return Err(self.limit("key formats in force"));
                    }
                    keys.push(key);
                    self.keys = Arc::from(keys);
                }
            }
            "#EXT-X-MAP" => {
                self.media()?;
                let a = self.attrs(name, value)?;
                let mut map = Map::new(a.required_quoted("URI")?);
                if let Some(r) = a.quoted("BYTERANGE")? {
                    let (length, offset) =
                        parse_byte_range(&r).ok_or_else(|| a.invalid("BYTERANGE"))?;
                    map.byte_range = Some(ByteRange::new(offset.unwrap_or(0), length));
                }
                map.keys = self.keys.clone();
                self.map = Some(Arc::new(map));
            }
            "#EXT-X-PROGRAM-DATE-TIME" => {
                self.media()?;
                match DateTime::parse(value.trim_matches([' ', '\t'])) {
                    Some(t) => self.pending.program_date_time = Some(t),
                    None if self.opts.lenient => {}
                    None => return Err(self.err(Kind::InvalidValue, name)),
                }
            }
            "#EXT-X-DATERANGE" => {
                self.media()?;
                // Illegal syntax here is ignored, not fatal (§4.3.2.7).
                if let Ok(a) = self.attrs(name, value)
                    && let Some(d) = self.date_range(&a)
                {
                    if self.date_ranges.len() >= self.opts.max_renditions {
                        return Err(self.limit("date ranges"));
                    }
                    self.date_ranges.push(d);
                }
            }

            // Media Playlist tags (§4.3.3).
            "#EXT-X-TARGETDURATION" => {
                self.media()?;
                if self.once(self.target_duration.is_some(), name)? {
                    let d = if self.opts.lenient {
                        attr::parse_seconds(value.trim_matches([' ', '\t']))
                    } else {
                        attr::parse_decimal_integer(value).map(Duration::from_secs)
                    };
                    self.target_duration =
                        Some(d.ok_or_else(|| self.err(Kind::InvalidValue, name))?);
                }
            }
            "#EXT-X-MEDIA-SEQUENCE" => {
                self.media()?;
                if !self.segments.is_empty() {
                    return Err(self.err(Kind::MisplacedTag, name));
                }
                if self.once(self.media_sequence.is_some(), name)? {
                    self.media_sequence = Some(self.integer_value(name, value)?);
                }
            }
            "#EXT-X-DISCONTINUITY-SEQUENCE" => {
                self.media()?;
                if !self.segments.is_empty() || self.discontinuities != 0 {
                    return Err(self.err(Kind::MisplacedTag, name));
                }
                if self.once(self.discontinuity_sequence.is_some(), name)? {
                    self.discontinuity_sequence = Some(self.integer_value(name, value)?);
                }
            }
            "#EXT-X-ENDLIST" => {
                self.media()?;
                self.end_list = true;
            }
            "#EXT-X-PLAYLIST-TYPE" => {
                self.media()?;
                if self.once(self.playlist_type_seen, name)? {
                    self.playlist_type_seen = true;
                    self.playlist_type = match value {
                        "EVENT" => Some(PlaylistType::Event),
                        "VOD" => Some(PlaylistType::Vod),
                        // An unrecognized value: the tag is ignored (§6.3.1).
                        _ => None,
                    };
                }
            }
            "#EXT-X-I-FRAMES-ONLY" => {
                self.media()?;
                self.i_frames_only = true;
            }

            // Multivariant Playlist tags (§4.3.4).
            "#EXT-X-MEDIA" => {
                self.multivariant()?;
                let a = self.attrs(name, value)?;
                match self.rendition(&a) {
                    Ok(r) => {
                        if self.renditions.len() >= self.opts.max_renditions {
                            return Err(self.limit("renditions"));
                        }
                        self.renditions.push(r);
                    }
                    Err(TagError::Ignore) => {}
                    Err(TagError::Fail(e)) => return Err(e),
                }
            }
            "#EXT-X-STREAM-INF" => {
                self.multivariant()?;
                if self.pending_variant.is_some() {
                    return Err(self.err(Kind::MissingUri, ""));
                }
                let a = self.attrs(name, value)?;
                let variant = match self.stream_inf(&a) {
                    Ok(v) => Some(v),
                    Err(TagError::Ignore) => None,
                    Err(TagError::Fail(e)) => return Err(e),
                };
                self.pending_variant = Some(PendingVariant {
                    variant,
                    line: self.line,
                });
            }
            "#EXT-X-I-FRAME-STREAM-INF" => {
                self.multivariant()?;
                let a = self.attrs(name, value)?;
                match self.i_frame_stream_inf(&a) {
                    Ok(v) => {
                        if self.i_frame_variants.len() >= self.opts.max_variants {
                            return Err(self.limit("I-frame variants"));
                        }
                        self.i_frame_variants.push(v);
                    }
                    Err(TagError::Ignore) => {}
                    Err(TagError::Fail(e)) => return Err(e),
                }
            }
            "#EXT-X-SESSION-DATA" => {
                self.multivariant()?;
                let a = self.attrs(name, value)?;
                let mut d = SessionData::new(a.required_quoted("DATA-ID")?);
                d.value = a.quoted("VALUE")?;
                d.uri = a.quoted("URI")?;
                d.language = a.quoted("LANGUAGE")?;
                if d.value.is_some() == d.uri.is_some() {
                    // "either a VALUE or URI attribute, but not both"
                    return Err(a.invalid("VALUE/URI"));
                }
                if self.session_data.len() >= self.opts.max_renditions {
                    return Err(self.limit("session data records"));
                }
                self.session_data.push(d);
            }
            "#EXT-X-SESSION-KEY" => {
                self.multivariant()?;
                let a = self.attrs(name, value)?;
                let key = self.key(&a)?;
                if key.method == KeyMethod::None {
                    return Err(a.invalid("METHOD"));
                }
                if self.session_keys.len() >= self.opts.max_renditions {
                    return Err(self.limit("session keys"));
                }
                self.session_keys.push(key);
            }
            _ => self.unknown(whole),
        }
        Ok(())
    }

    fn uri_line(&mut self, uri: &str) -> Res<()> {
        if let Some(p) = self.pending_variant.take() {
            if let Some(mut v) = p.variant {
                if self.variants.len() >= self.opts.max_variants {
                    return Err(self.limit("variants"));
                }
                v.uri = uri.to_owned();
                self.variants.push(v);
            }
            return Ok(());
        }
        self.media()?;
        let pending = std::mem::take(&mut self.pending);
        let Some((duration, title)) = pending.extinf else {
            return Err(self.err(Kind::MissingDuration, ""));
        };
        if self.segments.len() >= self.opts.max_segments {
            return Err(self.limit("segments"));
        }
        let byte_range = match pending.byte_range {
            None => {
                self.last_range = None;
                None
            }
            Some((length, offset)) => {
                let offset = match (offset, &self.last_range) {
                    (Some(o), _) => o,
                    (None, Some((resource, end))) if resource == uri => *end,
                    (None, _) => return Err(self.err(Kind::UndefinedByteRange, "")),
                };
                let range = ByteRange::new(offset, length);
                match &mut self.last_range {
                    Some((resource, end)) if resource == uri => *end = range.end(),
                    slot => *slot = Some((uri.to_owned(), range.end())),
                }
                Some(range)
            }
        };
        let index = self.segments.len() as u64;
        let mut seg = Segment::new(uri, duration);
        seg.title = title;
        seg.byte_range = byte_range;
        seg.discontinuity = pending.discontinuity;
        seg.keys = self.keys.clone();
        seg.map = self.map.clone();
        seg.program_date_time = pending.program_date_time;
        // The sequence bases are final once a segment exists (the two
        // tags must come before the first one).
        seg.media_sequence = self.media_sequence.unwrap_or(0).saturating_add(index);
        seg.discontinuity_sequence = self
            .discontinuity_sequence
            .unwrap_or(0)
            .saturating_add(self.discontinuities);
        self.segments.push(seg);
        Ok(())
    }

    fn finish(mut self) -> Res<Playlist> {
        if let Some(p) = &self.pending_variant {
            return Err(PlaylistError::new(Kind::MissingUri, p.line, ""));
        }
        if self.multivariant_at.is_some() {
            return Ok(Playlist::Multivariant(MultivariantPlaylist {
                version: self.version,
                independent_segments: self.independent_segments,
                start: self.start,
                variants: self.variants,
                i_frame_variants: self.i_frame_variants,
                renditions: self.renditions,
                session_data: self.session_data,
                session_keys: self.session_keys,
                unknown_tags: self.unknown_tags,
            }));
        }
        let target_duration = match self.target_duration {
            Some(d) => d,
            None if self.opts.lenient => {
                // Whole seconds, as the tag would have said.
                let longest = self.segments.iter().map(|s| s.duration).max();
                Duration::from_secs(longest.map_or(0, |d| {
                    d.as_secs() + u64::from(d.subsec_nanos() >= 500_000_000)
                }))
            }
            None => {
                self.line = 0;
                return Err(self.err(Kind::MissingTargetDuration, ""));
            }
        };
        Ok(Playlist::Media(MediaPlaylist {
            version: self.version,
            target_duration,
            media_sequence: self.media_sequence.unwrap_or(0),
            discontinuity_sequence: self.discontinuity_sequence.unwrap_or(0),
            end_list: self.end_list,
            playlist_type: self.playlist_type,
            i_frames_only: self.i_frames_only,
            independent_segments: self.independent_segments,
            start: self.start,
            segments: self.segments,
            date_ranges: self.date_ranges,
            unknown_tags: self.unknown_tags,
        }))
    }
}

fn resolution(a: &Attrs<'_>) -> Res<Option<Resolution>> {
    match a.list.get("RESOLUTION") {
        None => Ok(None),
        Some(v) => {
            let (w, h) = v.resolution().ok_or_else(|| a.invalid("RESOLUTION"))?;
            Ok(Some(Resolution::new(w, h)))
        }
    }
}

fn hdcp_level(a: &Attrs<'_>) -> TagRes<Option<HdcpLevel>> {
    a.enumerated("HDCP-LEVEL", |s| match s {
        "NONE" => Some(HdcpLevel::None),
        "TYPE-0" => Some(HdcpLevel::Type0),
        _ => None,
    })
}

fn video_range(a: &Attrs<'_>) -> TagRes<Option<VideoRange>> {
    a.enumerated("VIDEO-RANGE", |s| {
        Some(match s {
            "SDR" => VideoRange::Sdr,
            "HLG" => VideoRange::Hlg,
            "PQ" => VideoRange::Pq,
            // Kept, so a chooser can pass over the variant knowingly.
            other => VideoRange::Other(other.to_owned()),
        })
    })
}

/// §4.1: no control characters but CR and LF. `Some(true)` for a tab
/// (taken as a blank when lenient).
fn control_character(line: &str) -> Option<bool> {
    let b = line.as_bytes();
    let mut tab = false;
    for (i, &c) in b.iter().enumerate() {
        if c == b'\t' {
            tab = true;
        } else if c < 0x20 || c == 0x7F || (c == 0xC2 && matches!(b.get(i + 1), Some(0x80..=0x9F)))
        {
            return Some(false);
        }
    }
    tab.then_some(true)
}

impl Playlist {
    /// Parse a playlist with the default [`ParseOptions`]: strict, as
    /// RFC 8216 §4 defines a legal playlist.
    ///
    /// ```
    /// use oxideav_hls::Playlist;
    ///
    /// let text = "#EXTM3U\n\
    ///     #EXT-X-STREAM-INF:BANDWIDTH=1280000,CODECS=\"avc1.4d401f,mp4a.40.2\",RESOLUTION=1280x720\n\
    ///     mid/video.m3u8\n";
    /// let Playlist::Multivariant(mv) = Playlist::parse(text).unwrap() else { panic!() };
    /// let v = &mv.variants[0];
    /// assert_eq!(v.bandwidth, 1_280_000);
    /// assert_eq!(v.codecs().iter().map(|c| c.id).collect::<Vec<_>>(), [Some("h264"), Some("aac")]);
    /// assert_eq!(
    ///     v.resolved_uri("https://example.com/hls/master.m3u8").unwrap(),
    ///     "https://example.com/hls/mid/video.m3u8"
    /// );
    /// ```
    pub fn parse(text: &str) -> Result<Playlist, PlaylistError> {
        Self::parse_with(text.as_bytes(), &ParseOptions::default())
    }

    /// Parse the bytes of a playlist under `options`.
    pub fn parse_with(input: &[u8], options: &ParseOptions) -> Result<Playlist, PlaylistError> {
        if input.len() > options.max_bytes {
            return Err(PlaylistError::new(Kind::LimitExceeded, 0, "input size"));
        }
        let mut text =
            std::str::from_utf8(input).map_err(|_| PlaylistError::new(Kind::InvalidUtf8, 0, ""))?;
        if let Some(rest) = text.strip_prefix('\u{FEFF}') {
            if !options.lenient {
                return Err(PlaylistError::new(Kind::ByteOrderMark, 1, ""));
            }
            text = rest;
        }
        let mut p = Parser::new(options);
        let mut first = true;
        for raw in text.split('\n') {
            p.line += 1;
            if raw.len() > options.max_line_len {
                return Err(p.limit("line length"));
            }
            let mut line = raw.strip_suffix('\r').unwrap_or(raw);
            match control_character(line) {
                None => {}
                Some(true) if options.lenient => {}
                Some(_) => return Err(p.err(Kind::ControlCharacter, "")),
            }
            if options.lenient {
                line = line.trim_matches([' ', '\t']);
            }
            if first {
                // §4.3.1.1: "It MUST be the first line of every … Playlist."
                if line != "#EXTM3U" {
                    return Err(p.err(Kind::MissingHeader, ""));
                }
                first = false;
                continue;
            }
            if line.is_empty() {
                continue;
            }
            if !line.starts_with('#') {
                p.uri_line(line)?;
            } else if line.starts_with("#EXT") {
                let (name, value) = line.split_once(':').unwrap_or((line, ""));
                p.tag(line, name, value)?;
            }
            // Any other `#` line is a comment.
        }
        p.finish()
    }
}
