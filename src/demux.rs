//! The demuxer over a variant: segments in, packets out.

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use oxideav_core::{
    CodecParameters, CodecResolver, Demuxer, Error, MediaType, NullCodecResolver, Packet,
    StreamInfo, TimeBase,
};
use oxideav_mp4::{FragmentDemuxer, FragmentEvent};
use oxideav_mpegts::demuxer::MpegTsDemuxer;

use crate::crypto;
use crate::fetch::{Clock, Fetch, SystemClock};
use crate::hls_error::HlsError;
use crate::loader::Loader;
use crate::packed;
use crate::parse::ParseOptions;
use crate::playlist::{
    ByteRange, Key, KeyMethod, MediaPlaylist, MultivariantPlaylist, Playlist, Rendition,
    RenditionType, Variant,
};
use crate::select::{self, ThroughputEstimator, VariantSelector};
use crate::{uri, webvtt};

const MICROS: TimeBase = TimeBase::new(1, 1_000_000);
/// One wrap of a 33-bit MPEG-2 timestamp, in 90 kHz ticks.
const TS_WRAP: i64 = 1 << 33;
/// Periods (discontinuity sequence numbers) whose place on the
/// timeline is remembered.
const MAX_PERIODS: usize = 256;
/// Keys kept after they were fetched.
const MAX_KEYS: usize = 8;

/// How [`HlsDemuxer`] behaves. Every field has a default; set the
/// others with the `with_*` methods.
#[derive(Clone)]
#[non_exhaustive]
pub struct HlsOptions {
    /// How playlists are parsed. The default is
    /// [`ParseOptions::lenient`]: a player takes what it can.
    pub parse: ParseOptions,
    /// Picks the variant of a Multivariant Playlist: at the start,
    /// and at segment boundaries when [`adaptive`](Self::adaptive) is
    /// on or its `manual` field changes.
    pub selector: VariantSelector,
    /// The codec ids a decoder exists for (`h264`, `aac`, …).
    /// Variants that need any other are not played. `None` (the
    /// default) plays any variant.
    pub decodable: Option<Vec<String>>,
    /// Preferred audio languages (RFC 5646 tags), most wanted first.
    pub languages: Vec<String>,
    /// Request a separate WebVTT subtitle rendition. `None` (default)
    /// fetches no subtitle playlist. An empty list uses the group's
    /// default, otherwise languages are considered in preference order.
    pub subtitle_languages: Option<Vec<String>>,
    /// Follow the measured throughput: move to another variant at a
    /// segment boundary when the selector says so. Off by default —
    /// a new variant brings new stream parameters, which a consumer
    /// of the plain `Demuxer` trait has no way to be told of; see
    /// [`HlsDemuxer::stream_params_generation`].
    pub adaptive: bool,
    /// Segments scheduled ahead of the one being read (default 1).
    /// They are fetched by [`HlsDemuxer::prefetch`], or by the worker
    /// when [`threaded`](Self::threaded) is on.
    pub read_ahead_segments: usize,
    /// Stop fetching ahead while this many fetched bytes wait to be
    /// read (default 64 MiB). One response may cross the threshold.
    /// Requests needed for the current read can always proceed.
    pub max_read_ahead_bytes: usize,
    /// Fetch on a worker thread, so segments arrive while the caller
    /// decodes. Off by default: everything happens on the calling
    /// thread, inside the call that needs it.
    pub threaded: bool,
    /// When a live playlist has no new segment yet: wait as RFC 8216
    /// §6.3.4 prescribes and reload (the default), or return
    /// `Error::NeedMore` at once and let the caller come back.
    pub block_on_live: bool,
    /// Give up on a live playlist that has not changed for this long
    /// (default 60 s).
    pub live_stall_timeout: Duration,
    /// Start where `EXT-X-START` says, also for a playlist that is
    /// complete (default `false`: a complete playlist is read from
    /// its first segment; a live one always starts at `EXT-X-START`
    /// or three target durations from its end, §6.3.3).
    pub honor_start: bool,
    /// The clock that times fetches and waits out reload intervals.
    pub clock: Arc<dyn Clock>,
}

impl Default for HlsOptions {
    fn default() -> Self {
        Self {
            parse: ParseOptions::lenient(),
            selector: VariantSelector::new(),
            decodable: None,
            languages: Vec::new(),
            subtitle_languages: None,
            adaptive: false,
            read_ahead_segments: 1,
            max_read_ahead_bytes: 64 << 20,
            threaded: false,
            block_on_live: true,
            live_stall_timeout: Duration::from_secs(60),
            honor_start: false,
            clock: Arc::new(SystemClock::new()),
        }
    }
}

impl std::fmt::Debug for HlsOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HlsOptions")
            .field("parse", &self.parse)
            .field("selector", &self.selector)
            .field("decodable", &self.decodable)
            .field("languages", &self.languages)
            .field("subtitle_languages", &self.subtitle_languages)
            .field("adaptive", &self.adaptive)
            .field("read_ahead_segments", &self.read_ahead_segments)
            .field("max_read_ahead_bytes", &self.max_read_ahead_bytes)
            .field("threaded", &self.threaded)
            .field("block_on_live", &self.block_on_live)
            .field("live_stall_timeout", &self.live_stall_timeout)
            .field("honor_start", &self.honor_start)
            .finish_non_exhaustive()
    }
}

macro_rules! option_setters {
    ($($method:ident => $field:ident : $t:ty),* $(,)?) => {
        impl HlsOptions {
            $(
                #[doc = concat!("Set [`HlsOptions::", stringify!($field), "`].")]
                pub fn $method(mut self, value: $t) -> Self {
                    self.$field = value;
                    self
                }
            )*
        }
    };
}

option_setters! {
    with_parse => parse: ParseOptions,
    with_selector => selector: VariantSelector,
    with_decodable => decodable: Option<Vec<String>>,
    with_languages => languages: Vec<String>,
    with_subtitle_languages => subtitle_languages: Option<Vec<String>>,
    with_adaptive => adaptive: bool,
    with_read_ahead_segments => read_ahead_segments: usize,
    with_max_read_ahead_bytes => max_read_ahead_bytes: usize,
    with_threaded => threaded: bool,
    with_block_on_live => block_on_live: bool,
    with_live_stall_timeout => live_stall_timeout: Duration,
    with_honor_start => honor_start: bool,
    with_clock => clock: Arc<dyn Clock>,
}

impl HlsOptions {
    /// The defaults listed on each field.
    pub fn new() -> Self {
        Self::default()
    }

    /// Take as decodable every codec `codecs` has a decoder for.
    pub fn with_decoders_of(mut self, codecs: &oxideav_core::CodecRegistry) -> Self {
        self.decodable = Some(
            codecs
                .decoder_ids()
                .map(|id| id.as_str().to_owned())
                .collect(),
        );
        self
    }
}

/// What a demuxer has done so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct HlsStats {
    /// Media Segments read.
    pub segments: u64,
    /// Bytes of Media Segments and initialization sections fetched.
    pub bytes: u64,
    /// Playlist reloads (live).
    pub reloads: u64,
    /// Changes of variant.
    pub variant_switches: u64,
    /// Segments that left a live playlist before they were read.
    pub skipped_segments: u64,
}

/// How a segment (or an initialization section) is decrypted.
#[derive(Clone)]
struct Crypt {
    key_uri: String,
    iv: [u8; 16],
}

struct InitRequest {
    ticket: u64,
    uri: String,
    crypt: Option<Crypt>,
}

/// A segment that was scheduled: its fetch is started (or noted), and
/// everything needed to read it is here, so the playlist it came from
/// may change meanwhile.
struct Queued {
    /// `Err`: the segment cannot be read, found out when scheduling.
    request: Result<Request, HlsError>,
    /// Where the segment starts on the track's playlist time line.
    start: Duration,
    disc: u64,
    /// The parser must not carry anything over from what came before.
    discontinuity: bool,
    /// The initialization section the segment is read under.
    init_key: Option<(String, Option<ByteRange>)>,
}

struct Request {
    ticket: u64,
    uri: String,
    /// Where the bytes lie in their resource.
    offset: u64,
    crypt: Option<Crypt>,
    init: Option<InitRequest>,
}

impl Queued {
    fn tickets(&self) -> impl Iterator<Item = u64> + '_ {
        self.request
            .iter()
            .flat_map(|r| std::iter::once(r.ticket).chain(r.init.as_ref().map(|i| i.ticket)))
    }
}

enum Parser {
    None,
    Fmp4(Box<FragmentDemuxer>),
    /// A transport stream is demuxed a segment at a time; nothing is
    /// kept between segments.
    Ts {
        /// The demuxer of the segment being read, until it is used up.
        segment: Option<Box<MpegTsDemuxer>>,
        /// Whole timestamp wraps to add to that segment's packets;
        /// settled by its first timestamp.
        shift: Option<i64>,
    },
    /// Packed audio: a segment is split into its frames at once.
    Packed,
    WebVtt(webvtt::Reader),
}

/// The segment being read.
struct Current {
    start: Duration,
    disc: u64,
    /// Added to its timestamps, in microseconds; settled by its first
    /// packet.
    offset: Option<i64>,
}

/// A stream as the segment parser numbers it.
#[derive(Clone, Copy)]
struct Local {
    /// Its index among the demuxer's streams; `None`: not handed out.
    out: Option<u32>,
}

/// One rendition being read: a Media Playlist and its parser.
struct Track {
    /// What the playlist is asked for by, the first time and at each
    /// reload.
    uri: String,
    /// Where it was last found (`uri`, unless a redirect was
    /// followed): what its relative URIs are resolved against.
    base: String,
    playlist: MediaPlaylist,
    /// Start of each segment (and the end of the last) from the start
    /// of `playlist`.
    starts: Vec<Duration>,
    /// Playlist time of `playlist.segments[0]`: what slid out of a
    /// live playlist before it.
    window_start: Duration,
    /// Index in `playlist.segments` of the next segment to schedule.
    next: usize,
    queue: VecDeque<Queued>,
    parser: Parser,
    /// The initialization section of the last scheduled segment.
    scheduled_init: Option<(String, Option<ByteRange>)>,
    /// The initialization section the parser holds.
    parser_init: Option<(String, Option<ByteRange>)>,
    local: Vec<Local>,
    pending: VecDeque<Packet>,
    /// Decode time of `pending`'s first packet in microseconds, once
    /// worked out.
    front_time: Option<i64>,
    current: Option<Current>,
    /// The next scheduled segment does not follow the last one read.
    break_before_next: bool,
    finished: bool,
    /// Hand out audio streams only (a separate audio rendition).
    audio_only: bool,
    /// A sparse WebVTT track, after the main and optional audio tracks.
    subtitles: Option<Rendition>,
    /// Hand out no audio (it comes from a separate rendition).
    drop_audio: bool,
    /// Clock time the playlist was last (re)loaded, and whether that
    /// load brought a change (§6.3.4).
    loaded_at: Duration,
    changed: bool,
    unchanged_since: Option<Duration>,
}

impl Track {
    fn new(uri: String, base: String, playlist: MediaPlaylist, now: Duration) -> Self {
        let starts = playlist.start_times();
        Self {
            uri,
            base,
            playlist,
            starts,
            window_start: Duration::ZERO,
            next: 0,
            queue: VecDeque::new(),
            parser: Parser::None,
            scheduled_init: None,
            parser_init: None,
            local: Vec::new(),
            pending: VecDeque::new(),
            front_time: None,
            current: None,
            break_before_next: false,
            finished: false,
            audio_only: false,
            subtitles: None,
            drop_audio: false,
            loaded_at: now,
            changed: true,
            unchanged_since: None,
        }
    }

    /// Index of the segment holding playlist time `time` (clamped to
    /// the playlist).
    fn index_at(&self, time: Duration) -> usize {
        let rel = time.saturating_sub(self.window_start);
        let n = self.playlist.segments.len();
        // `starts[i] <= rel < starts[i + 1]`
        self.starts[..n]
            .partition_point(|s| *s <= rel)
            .saturating_sub(1)
    }
}

struct Master {
    /// Where the Multivariant Playlist was found: what the URIs of
    /// its variants and renditions are resolved against.
    uri: String,
    playlist: MultivariantPlaylist,
    /// Variants that can be played and are laid out like the one
    /// playback began with (audio in the same place).
    switchable: Vec<usize>,
    current: usize,
}

/// One stream handed out: which track it is read from and which of
/// that track's streams of its kind it is.
struct Output {
    track: usize,
    media_type: MediaType,
    ordinal: usize,
}

/// A demuxer over an HLS presentation: the packets of one video
/// rendition, one audio rendition and optional WebVTT subtitles on one time line.
///
/// Given a playlist URI and a [`Fetch`], it reads the playlist (and,
/// for a Multivariant Playlist, picks a variant and an audio
/// rendition), then fetches each Media Segment as it is needed:
/// fragmented MP4 after its `EXT-X-MAP`, MPEG-2 transport stream,
/// packed audio, or WebVTT.
/// `AES-128` segments are decrypted. A live playlist is reloaded on
/// the schedule of RFC 8216 §6.3.4.
///
/// ```no_run
/// use oxideav_core::Demuxer;
/// use oxideav_hls::{ByteRange, HlsDemuxer, HlsOptions};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let fetch = |uri: &str, range: Option<ByteRange>| -> oxideav_core::Result<Vec<u8>> {
///     // An HTTP GET (with a Range header when `range` is given), a file read, …
///     # let _ = (uri, range);
///     todo!()
/// };
/// let mut hls = HlsDemuxer::open("https://example.com/hls/master.m3u8", fetch, HlsOptions::new())?;
/// for s in hls.streams() {
///     println!("stream {}: {}", s.index, s.params.codec_id.as_str());
/// }
/// loop {
///     match hls.next_packet() {
///         Ok(packet) => { let _ = packet; }
///         Err(e) if e.is_eof() => break,
///         Err(e) => return Err(e.into()),
///     }
/// }
/// # Ok(()) }
/// ```
///
/// # Time line
///
/// Timestamps are the segments' own, so the packets of a playlist
/// without discontinuities are the packets of its segments joined
/// end to end. After an `EXT-X-DISCONTINUITY` the timestamps of the
/// new period are moved to continue where the playlist says the
/// period starts, the same amount for every stream. MPEG-2 timestamps
/// are carried across their 33-bit wrap.
///
/// # Seeking
///
/// [`Demuxer::seek_to`] goes to the start of the segment holding the
/// time asked for, in each rendition.
///
/// # Variants
///
/// See [`HlsOptions::selector`], [`HlsOptions::adaptive`] and
/// [`set_variant`](Self::set_variant). A change of variant takes
/// effect at a segment boundary; the streams keep their indices and
/// time bases, and their parameters are replaced
/// ([`stream_params_generation`](Self::stream_params_generation)).
pub struct HlsDemuxer {
    loader: Loader,
    options: HlsOptions,
    master: Option<Master>,
    tracks: Vec<Track>,
    streams: Vec<StreamInfo>,
    outputs: Vec<Output>,
    /// Per stream: parameters of a new rendition, in force from the
    /// stream's next packet.
    staged: Vec<Option<CodecParameters>>,
    /// Time-line time of playlist time zero, in microseconds.
    origin: Option<i64>,
    /// Timestamp offset of each period seen, by discontinuity
    /// sequence number.
    offsets: VecDeque<(u64, i64)>,
    estimator: ThroughputEstimator,
    keys: VecDeque<(String, [u8; 16])>,
    /// The audio rendition to move to at the audio track's next
    /// segment boundary.
    pending_audio: Option<String>,
    generation: u64,
    stats: HlsStats,
}

type Res<T> = Result<T, HlsError>;

fn to_micros(ts: i64, tb: TimeBase) -> i64 {
    tb.rescale(ts, MICROS)
}

fn micros_of(d: Duration) -> i64 {
    i64::try_from(d.as_micros()).unwrap_or(i64::MAX)
}

fn resolve(base: &str, reference: &str) -> Res<String> {
    uri::resolve(base, reference).map_err(|error| HlsError::Uri {
        reference: reference.to_owned(),
        error,
    })
}

/// What a segment's first bytes say it is.
enum Format {
    Fmp4,
    Ts,
    /// Packed audio (§3.4).
    Packed,
}

fn sniff(bytes: &[u8]) -> Res<Format> {
    if bytes.len() >= 8
        && bytes[4..8]
            .iter()
            .all(|b| b.is_ascii_graphic() || *b == b' ')
    {
        let size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        // A box header: a plausible size, then a four-character type.
        if (size == 1 || size >= 8)
            && matches!(
                &bytes[4..8],
                b"ftyp"
                    | b"styp"
                    | b"moof"
                    | b"moov"
                    | b"sidx"
                    | b"emsg"
                    | b"prft"
                    | b"free"
                    | b"skip"
                    | b"mdat"
                    | b"ssix"
                    | b"uuid"
            )
        {
            return Ok(Format::Fmp4);
        }
    }
    if bytes.first() == Some(&0x47) && (bytes.len() <= 188 || bytes[188] == 0x47) {
        return Ok(Format::Ts);
    }
    if packed::looks_packed(bytes) {
        return Ok(Format::Packed);
    }
    Err(HlsError::UnsupportedSegment(
        "not fragmented MP4, an MPEG-2 transport stream, packed audio or WebVTT",
    ))
}

fn same_params(a: &CodecParameters, b: &CodecParameters) -> bool {
    a.codec_id == b.codec_id
        && a.width == b.width
        && a.height == b.height
        && a.sample_rate == b.sample_rate
        && a.channels == b.channels
        && a.extradata == b.extradata
}

impl HlsDemuxer {
    /// Open the playlist at `uri`, fetching it — and everything it
    /// leads to — through `fetch`.
    pub fn open(uri: &str, fetch: impl Fetch + 'static, options: HlsOptions) -> Res<Self> {
        Self::open_with_resolver(uri, fetch, options, &NullCodecResolver)
    }

    /// [`open`](Self::open) with `codecs` naming the codecs of the
    /// first initialization section (what a container registry hands
    /// a demuxer it opens). Later ones — after a change of variant —
    /// are named from `oxideav-mp4`'s own table.
    pub fn open_with_resolver(
        uri: &str,
        fetch: impl Fetch + 'static,
        options: HlsOptions,
        codecs: &dyn CodecResolver,
    ) -> Res<Self> {
        let mut loader = Loader::new(
            Box::new(fetch),
            options.clock.clone(),
            options.threaded,
            options.max_read_ahead_bytes,
        );
        let (text, located) = loader
            .fetch_now(uri, None)
            .map_err(|error| HlsError::Fetch {
                uri: uri.to_owned(),
                error,
            })?;
        let base = located.as_deref().unwrap_or(uri);
        Self::build(&text, uri, base, loader, options, codecs)
    }

    /// Open a playlist whose text is already at hand. `uri` is where
    /// it came from: what its relative URIs are resolved against (it
    /// may be empty when the playlist has none), and what a live
    /// playlist is reloaded from.
    pub fn from_playlist(
        text: &[u8],
        uri: &str,
        fetch: impl Fetch + 'static,
        options: HlsOptions,
    ) -> Res<Self> {
        Self::from_playlist_with_resolver(text, uri, fetch, options, &NullCodecResolver)
    }

    /// [`from_playlist`](Self::from_playlist) with a codec resolver;
    /// see [`open_with_resolver`](Self::open_with_resolver).
    pub fn from_playlist_with_resolver(
        text: &[u8],
        uri: &str,
        fetch: impl Fetch + 'static,
        options: HlsOptions,
        codecs: &dyn CodecResolver,
    ) -> Res<Self> {
        Self::from_located_playlist(text, uri, uri, Box::new(fetch), options, codecs)
    }

    /// A playlist whose text is at hand, asked for as `uri` and found
    /// at `base` (the two differ after a redirect): `base` is what
    /// its relative URIs are resolved against, `uri` what a live
    /// playlist is reloaded from.
    pub(crate) fn from_located_playlist(
        text: &[u8],
        uri: &str,
        base: &str,
        fetch: Box<dyn Fetch>,
        options: HlsOptions,
        codecs: &dyn CodecResolver,
    ) -> Res<Self> {
        let loader = Loader::new(
            fetch,
            options.clock.clone(),
            options.threaded,
            options.max_read_ahead_bytes,
        );
        Self::build(text, uri, base, loader, options, codecs)
    }

    fn build(
        text: &[u8],
        uri: &str,
        base: &str,
        loader: Loader,
        options: HlsOptions,
        codecs: &dyn CodecResolver,
    ) -> Res<Self> {
        let parsed =
            Playlist::parse_with(text, &options.parse).map_err(|error| HlsError::Playlist {
                uri: uri.to_owned(),
                error,
            })?;
        let mut this = Self {
            loader,
            options,
            master: None,
            tracks: Vec::new(),
            streams: Vec::new(),
            outputs: Vec::new(),
            staged: Vec::new(),
            origin: None,
            offsets: VecDeque::new(),
            estimator: ThroughputEstimator::new(),
            keys: VecDeque::new(),
            pending_audio: None,
            generation: 1,
            stats: HlsStats::default(),
        };
        match parsed {
            Playlist::Media(media) => {
                let now = this.loader.clock().now();
                this.tracks
                    .push(Track::new(uri.to_owned(), base.to_owned(), media, now));
            }
            Playlist::Multivariant(mv) => this.open_multivariant(base, mv)?,
        }
        for t in 0..this.tracks.len() {
            this.place_at_start(t);
            // A separate subtitle playlist can have long silent stretches.
            // Announce it now and read its segments on the media clock.
            if let Some(subtitles) = &this.tracks[t].subtitles {
                let mut stream = webvtt::stream();
                stream.params.language.clone_from(&subtitles.language);
                this.map_streams(t, &[stream]);
            } else {
                this.fill(t, Some(codecs))?;
            }
        }
        if this.streams.is_empty() {
            return Err(HlsError::InvalidPlaylist(
                "the playlist has no segment with a stream in it",
            ));
        }
        this.set_stream_durations();
        Ok(this)
    }

    /// A complete playlist says how long each of its streams is.
    fn set_stream_durations(&mut self) {
        for (stream, output) in self.streams.iter_mut().zip(&self.outputs) {
            let playlist = &self.tracks[output.track].playlist;
            if !playlist.is_live() && playlist.end_list && stream.duration.is_none() {
                let total = self.tracks[output.track]
                    .window_start
                    .saturating_add(playlist.duration());
                stream.duration = Some(MICROS.rescale(micros_of(total), stream.time_base));
            }
        }
    }

    /// The Media Playlist at `uri`, and where it was found.
    fn fetch_media_playlist(&mut self, uri: &str) -> Res<(MediaPlaylist, String)> {
        let (text, located) =
            self.loader
                .fetch_now(uri, None)
                .map_err(|error| HlsError::Fetch {
                    uri: uri.to_owned(),
                    error,
                })?;
        match Playlist::parse_with(&text, &self.options.parse) {
            Ok(Playlist::Media(m)) => Ok((m, located.unwrap_or_else(|| uri.to_owned()))),
            Ok(Playlist::Multivariant(_)) => Err(HlsError::InvalidPlaylist(
                "a Multivariant Playlist where a Media Playlist is expected",
            )),
            Err(error) => Err(HlsError::Playlist {
                uri: uri.to_owned(),
                error,
            }),
        }
    }

    /// The audio rendition to play with `variant`, when it is a
    /// playlist of its own: its resolved URI.
    fn audio_rendition_uri(
        &self,
        base: &str,
        mv: &MultivariantPlaylist,
        variant: &Variant,
    ) -> Option<String> {
        let languages: Vec<&str> = self.options.languages.iter().map(String::as_str).collect();
        let rendition: &Rendition =
            select::choose_rendition(mv.audio_renditions(variant), &languages)?;
        let uri = resolve(base, rendition.uri.as_deref()?).ok()?;
        // A rendition that is the variant's own playlist is not a second one.
        (resolve(base, &variant.uri).ok().as_deref() != Some(uri.as_str())).then_some(uri)
    }

    fn open_multivariant(&mut self, uri: &str, mv: MultivariantPlaylist) -> Res<()> {
        let playable: Vec<usize> = match &self.options.decodable {
            Some(ids) => select::playable_variants(&mv, &|id| ids.iter().any(|d| d == id)),
            None => (0..mv.variants.len()).collect(),
        };
        let current = self
            .options
            .selector
            .choose(&mv, &playable, None, None)
            .ok_or(HlsError::NoPlayableVariant)?;
        let variant = &mv.variants[current];
        let variant_uri = resolve(uri, &variant.uri)?;
        let audio_uri = self.audio_rendition_uri(uri, &mv, variant);
        let languages = self
            .options
            .subtitle_languages
            .as_ref()
            .map(|langs| langs.iter().map(String::as_str).collect::<Vec<_>>());
        let choose_subtitles = |i: usize| {
            let v = &mv.variants[i];
            let langs = languages.as_deref()?;
            select::choose_rendition(mv.subtitle_renditions(v).filter(|r| r.uri.is_some()), langs)
        };
        let subtitles = choose_subtitles(current);
        // Switching keeps the same stream indices and the selected
        // subtitle track. A variant with another group cannot carry it.
        let separate = audio_uri.is_some();
        let switchable = playable
            .iter()
            .copied()
            .filter(|&i| {
                let v = &mv.variants[i];
                self.audio_rendition_uri(uri, &mv, v).is_some() == separate
                    && choose_subtitles(i) == subtitles
            })
            .collect();

        let (media, base) = self.fetch_media_playlist(&variant_uri)?;
        let now = self.loader.clock().now();
        let mut main = Track::new(variant_uri, base, media, now);
        main.drop_audio = separate;
        self.tracks.push(main);
        if let Some(audio_uri) = audio_uri {
            let (media, base) = self.fetch_media_playlist(&audio_uri)?;
            let now = self.loader.clock().now();
            let mut audio = Track::new(audio_uri, base, media, now);
            audio.audio_only = true;
            self.tracks.push(audio);
        }
        if let Some(rendition) = subtitles
            && let Some(reference) = rendition.uri.as_deref()
        {
            let uri = resolve(uri, reference)?;
            let (media, base) = self.fetch_media_playlist(&uri)?;
            let mut text = Track::new(uri, base, media, self.loader.clock().now());
            text.subtitles = Some(rendition.clone());
            self.tracks.push(text);
        }
        self.master = Some(Master {
            uri: uri.to_owned(),
            playlist: mv,
            switchable,
            current,
        });
        Ok(())
    }

    /// Where a track begins: the first segment of a complete playlist,
    /// `EXT-X-START` or three target durations from the end of a live
    /// one (§6.3.3).
    fn place_at_start(&mut self, t: usize) {
        let honor = self.options.honor_start;
        let track = &mut self.tracks[t];
        let p = &track.playlist;
        let at = if p.is_live() {
            match p.start_position() {
                Some(at) => Some(at),
                None => {
                    track.next = p.live_start_index().unwrap_or(0);
                    return;
                }
            }
        } else if honor {
            p.start_position()
        } else {
            None
        };
        track.next = at.map_or(0, |at| track.index_at(at));
    }

    // ───────────────────────── scheduling ─────────────────────────

    fn crypt_for(base: &str, keys: &[Key], media_sequence: Option<u64>) -> Res<Option<Crypt>> {
        if keys.is_empty() {
            return Ok(None);
        }
        // §6.3.6: keys in a format this client does not know are
        // ignored; a segment with nothing else cannot be played.
        let Some(key) = keys.iter().find(|k| k.keyformat() == "identity") else {
            let k = &keys[0];
            return Err(HlsError::UnsupportedEncryption {
                method: k.method.as_str().to_owned(),
                keyformat: k.keyformat().to_owned(),
            });
        };
        match key.method {
            KeyMethod::None => Ok(None),
            KeyMethod::Aes128 => {
                let key_uri = resolve(base, key.uri.as_deref().unwrap_or(""))?;
                let iv = match (key.iv, media_sequence) {
                    (Some(iv), _) => iv,
                    (None, Some(sequence)) => key.iv_for(sequence),
                    // §4.3.2.5: an encrypted Media Initialization
                    // Section needs the IV attribute.
                    (None, None) => {
                        return Err(HlsError::InvalidPlaylist(
                            "EXT-X-MAP under AES-128 without an IV attribute",
                        ));
                    }
                };
                Ok(Some(Crypt { key_uri, iv }))
            }
            _ => Err(HlsError::UnsupportedEncryption {
                method: key.method.as_str().to_owned(),
                keyformat: key.keyformat().to_owned(),
            }),
        }
    }

    /// Schedule the track's next segment. `false`: its playlist has no
    /// further segment (yet).
    fn schedule(&mut self, t: usize) -> bool {
        if t == 0 {
            self.maybe_switch_variant();
        } else if self.tracks[t].audio_only
            && let Some(uri) = self.pending_audio.take()
        {
            // Failing to move leaves the rendition being played.
            let _ = self.retarget(t, &uri);
        }
        let track = &mut self.tracks[t];
        let Some(seg) = track.playlist.segments.get(track.next) else {
            return false;
        };
        let start = track.window_start.saturating_add(track.starts[track.next]);
        let base = track.base.as_str();
        let discontinuity = seg.discontinuity || std::mem::take(&mut track.break_before_next);

        let mut init: Option<InitRequest> = None;
        let wanted_init = seg
            .map
            .as_ref()
            .map(|map| map.resolved_uri(base).map(|u| (u, map.byte_range)));
        let request = (|| -> Res<Request> {
            let uri = resolve(base, &seg.uri)?;
            let crypt = Self::crypt_for(base, &seg.keys, Some(seg.media_sequence))?;
            if crypt.is_some() && seg.byte_range.is_some() && track.playlist.i_frames_only {
                // §6.3.6: these need their range widened to whole
                // cipher blocks first.
                return Err(HlsError::UnsupportedSegment(
                    "AES-128 byte-range segments of an I-frame playlist are not read",
                ));
            }
            let wanted = match wanted_init {
                Some(Ok(k)) => Some(k),
                Some(Err(error)) => {
                    return Err(HlsError::Uri {
                        reference: seg.map.as_ref().map(|m| m.uri.clone()).unwrap_or_default(),
                        error,
                    });
                }
                None => None,
            };
            if wanted != track.scheduled_init
                && let (Some((init_uri, range)), Some(map)) = (&wanted, &seg.map)
            {
                let crypt = Self::crypt_for(base, &map.keys, None)?;
                init = Some(InitRequest {
                    ticket: self.loader.start(init_uri.clone(), *range),
                    uri: init_uri.clone(),
                    crypt,
                });
            }
            track.scheduled_init = wanted;
            Ok(Request {
                ticket: self.loader.start(uri.clone(), seg.byte_range),
                uri,
                offset: seg.byte_range.map_or(0, |r| r.offset),
                crypt,
                init: init.take(),
            })
        })();
        if request.is_err() {
            // The parser may be left without the init it needs: make
            // the next segment bring its own again.
            if let Some(i) = init {
                self.loader.cancel(i.ticket);
            }
            track.scheduled_init = None;
        }
        track.queue.push_back(Queued {
            request,
            start,
            disc: seg.discontinuity_sequence,
            discontinuity,
            init_key: track.scheduled_init.clone(),
        });
        track.next += 1;
        true
    }

    /// Keep `read_ahead_segments` segments scheduled beyond the one
    /// being read.
    fn top_up(&mut self, t: usize) {
        while self.tracks[t].queue.len() < self.options.read_ahead_segments
            && self.loader.buffered_bytes() < self.options.max_read_ahead_bytes
            && self.schedule(t)
        {}
    }

    // ───────────────────────── variants ─────────────────────────

    fn maybe_switch_variant(&mut self) {
        let Some(master) = &self.master else {
            return;
        };
        let selector = &self.options.selector;
        let current = master.current;
        let target = match selector.manual {
            Some(m) if master.switchable.contains(&m) => m,
            _ if self.options.adaptive => match self.estimator.bits_per_second() {
                Some(bps) => {
                    // The manual choice was dealt with above.
                    let auto = selector.clone().with_manual(None);
                    auto.choose(
                        &master.playlist,
                        &master.switchable,
                        Some(bps),
                        Some(current),
                    )
                    .unwrap_or(current)
                }
                None => current,
            },
            _ => current,
        };
        if target == current {
            return;
        }
        let variant = &master.playlist.variants[target];
        let Ok(uri) = resolve(&master.uri, &variant.uri) else {
            return;
        };
        let audio = self.audio_rendition_uri(&master.uri, &master.playlist, variant);
        // A variant whose playlist cannot be had is not moved to.
        if self.retarget(0, &uri).is_ok() {
            if let Some(m) = &mut self.master {
                m.current = target;
            }
            self.stats.variant_switches += 1;
            if let (Some(audio), Some(track)) = (audio, self.tracks.get(1))
                && audio != track.uri
            {
                self.pending_audio = Some(audio);
            }
        }
    }

    /// Point track `t` at another Media Playlist of the same
    /// presentation, from the track's next segment boundary on.
    fn retarget(&mut self, t: usize, uri: &str) -> Res<()> {
        let (new, base) = self.fetch_media_playlist(uri)?;
        let now = self.loader.clock().now();
        let track = &mut self.tracks[t];
        let position = track
            .window_start
            .saturating_add(track.starts[track.next.min(track.starts.len() - 1)]);
        let starts = new.start_times();
        let sliding = |p: &MediaPlaylist| p.is_live() && p.playlist_type.is_none();
        let (index, window_start) = if sliding(&track.playlist) && sliding(&new) {
            // Two windows onto a live stream: no common origin to
            // measure from. Renditions number their segments alike in
            // practice; that failing, start at the live point.
            let sequence = track
                .playlist
                .media_sequence
                .saturating_add(track.next as u64);
            let index = new
                .index_of_sequence(sequence)
                .or_else(|| {
                    let end = new.media_sequence.saturating_add(new.segments.len() as u64);
                    (sequence == end).then_some(new.segments.len())
                })
                .or_else(|| new.live_start_index())
                .unwrap_or(0);
            (index, position.saturating_sub(starts[index]))
        } else {
            // The same presentation from its start: the same time
            // line (§6.2.4). The first segment that starts where the
            // old rendition stopped, give or take a rounding.
            let slack = Duration::from_millis(100);
            let at = position.saturating_sub(track.window_start);
            let n = new.segments.len();
            let index = starts[..n].partition_point(|s| s.saturating_add(slack) < at);
            (index, track.window_start)
        };
        track.uri = uri.to_owned();
        track.base = base;
        track.playlist = new;
        track.starts = starts;
        track.window_start = window_start;
        track.next = index;
        track.loaded_at = now;
        track.changed = true;
        track.unchanged_since = None;
        Ok(())
    }

    // ───────────────────────── live ─────────────────────────

    /// Reload the track's playlist when §6.3.4 allows it, waiting if
    /// need be. `Ok` means the playlist was loaded again (it may be
    /// unchanged).
    fn reload(&mut self, t: usize) -> Res<()> {
        let clock = self.loader.clock().clone();
        let track = &self.tracks[t];
        let target = track
            .playlist
            .target_duration
            .max(Duration::from_millis(100));
        // "at least the target duration" after a load that brought a
        // change, "one-half the target duration" after one that did not.
        let interval = if track.changed { target } else { target / 2 };
        let due = track.loaded_at.saturating_add(interval);
        let now = clock.now();
        if now < due {
            if !self.options.block_on_live || track.subtitles.is_some() {
                return Err(HlsError::WouldBlock(due - now));
            }
            clock.sleep(due - now);
        }
        let began = clock.now();
        let uri = track.uri.clone();
        let (new, base) = match self.fetch_media_playlist(&uri) {
            Ok(loaded) => loaded,
            Err(e) => {
                // A load that failed is a load all the same: the next
                // one waits its turn instead of following at once.
                let track = &mut self.tracks[t];
                track.loaded_at = began;
                track.changed = false;
                return Err(e);
            }
        };
        self.stats.reloads += 1;
        let track = &mut self.tracks[t];
        // A temporary redirect may lead elsewhere each time.
        track.base = base;
        track.loaded_at = began;
        track.changed = new != track.playlist;
        if !track.changed {
            let since = *track.unchanged_since.get_or_insert(began);
            if began.saturating_sub(since) >= self.options.live_stall_timeout {
                track.unchanged_since = None;
                return Err(HlsError::LiveStalled);
            }
            return Ok(());
        }
        track.unchanged_since = None;

        // Where the old position is in the new playlist (§6.3.5: the
        // lowest sequence number above the last segment loaded).
        let old = &track.playlist;
        let next_sequence = old.media_sequence.saturating_add(track.next as u64);
        let (next, skipped) = if new.media_sequence > next_sequence {
            (0, new.media_sequence - next_sequence)
        } else {
            let behind = next_sequence - new.media_sequence;
            (
                usize::try_from(behind)
                    .unwrap_or(usize::MAX)
                    .min(new.segments.len()),
                0,
            )
        };
        // Playlist time of the new first segment, on the old axis.
        if new.media_sequence >= old.media_sequence {
            let gone = new.media_sequence - old.media_sequence;
            let n = old.segments.len() as u64;
            let moved = if gone <= n {
                track.starts[gone as usize]
            } else {
                // Segments that were never seen: their durations are
                // not known, the target duration stands in.
                let unseen = u32::try_from(gone - n).unwrap_or(u32::MAX);
                track.starts[n as usize].saturating_add(old.target_duration.saturating_mul(unseen))
            };
            track.window_start = track.window_start.saturating_add(moved);
        }
        if skipped > 0 {
            self.stats.skipped_segments += skipped;
            track.break_before_next = true;
        }
        track.starts = new.start_times();
        track.playlist = new;
        track.next = next;
        Ok(())
    }

    // ───────────────────────── reading ─────────────────────────

    fn key_bytes(&mut self, uri: &str) -> Res<[u8; 16]> {
        if let Some((_, k)) = self.keys.iter().find(|(u, _)| u == uri) {
            return Ok(*k);
        }
        let (bytes, _) = self
            .loader
            .fetch_now(uri, None)
            .map_err(|error| HlsError::Fetch {
                uri: uri.to_owned(),
                error,
            })?;
        let key = crypto::key_from_file(&bytes)?;
        if self.keys.len() >= MAX_KEYS {
            self.keys.pop_front();
        }
        self.keys.push_back((uri.to_owned(), key));
        Ok(key)
    }

    fn collect(&mut self, ticket: u64, uri: &str, crypt: &Option<Crypt>) -> Res<Vec<u8>> {
        let done = self.loader.wait(ticket);
        let bytes = done.bytes.map_err(|error| HlsError::Fetch {
            uri: uri.to_owned(),
            error,
        })?;
        self.estimator.record(bytes.len() as u64, done.elapsed);
        self.stats.bytes += bytes.len() as u64;
        match crypt {
            Some(c) => {
                let key = self.key_bytes(&c.key_uri)?;
                crypto::decrypt_aes128_cbc(&key, &c.iv, bytes)
            }
            None => Ok(bytes),
        }
    }

    /// Read the track's next segment into its parser. `false`: the
    /// playlist has no further segment (yet).
    fn load_next(&mut self, t: usize, codecs: Option<&dyn CodecResolver>) -> Res<bool> {
        if self.tracks[t].queue.is_empty() && !self.schedule(t) {
            return Ok(false);
        }
        let Some(queued) = self.tracks[t].queue.pop_front() else {
            return Ok(false);
        };
        self.top_up(t);
        let request = queued.request?;
        // Both collected before either can fail, so no ticket is left behind.
        let init = request
            .init
            .as_ref()
            .map(|i| self.collect(i.ticket, &i.uri, &i.crypt));
        let bytes = self.collect(request.ticket, &request.uri, &request.crypt);
        let init = init.transpose()?;
        let bytes = bytes?;
        self.stats.segments += 1;
        self.tracks[t].current = Some(Current {
            start: queued.start,
            disc: queued.disc,
            offset: None,
        });
        let continuing = init.is_none() && matches!(self.tracks[t].parser, Parser::WebVtt(_));
        if webvtt::signature(init.as_deref().unwrap_or(&bytes)) || continuing {
            self.feed_webvtt(
                t,
                queued.discontinuity,
                init.as_deref(),
                queued.init_key.is_some(),
                &bytes,
            )?;
        } else if self.tracks[t].subtitles.is_some() {
            return Err(HlsError::UnsupportedSegment(
                "subtitle rendition requires WebVTT segments",
            ));
        } else {
            self.feed(t, queued.discontinuity, request.offset, init, bytes, codecs)?;
        }
        self.tracks[t].parser_init = queued.init_key;
        Ok(true)
    }

    fn feed_webvtt(
        &mut self,
        t: usize,
        discontinuity: bool,
        init: Option<&[u8]>,
        has_map: bool,
        bytes: &[u8],
    ) -> Res<()> {
        let expected = self.expected_ts(t);
        if !matches!(self.tracks[t].parser, Parser::WebVtt(_)) {
            self.tracks[t].parser = Parser::WebVtt(webvtt::Reader::default());
            if self.tracks[t].subtitles.is_none() {
                self.map_streams(t, &[webvtt::stream()]);
            }
        }
        let Parser::WebVtt(reader) = &mut self.tracks[t].parser else {
            unreachable!()
        };
        let (zero, packets) = reader.read(init, has_map, bytes, expected, discontinuity)?;
        // A standalone subtitle playlist can begin with silence. Anchor
        // the clock to local zero, never the time of the first cue.
        if self.origin.is_none() {
            self.origin = Some(to_micros(zero, packed::TIME_BASE));
            if let Some(cur) = self.tracks[t].current.as_ref() {
                self.offsets.push_back((cur.disc, 0));
            }
        }
        for packet in packets {
            self.emit(t, packet);
        }
        Ok(())
    }

    fn feed(
        &mut self,
        t: usize,
        discontinuity: bool,
        offset: u64,
        init: Option<Vec<u8>>,
        bytes: Vec<u8>,
        codecs: Option<&dyn CodecResolver>,
    ) -> Res<()> {
        let format = sniff(init.as_deref().unwrap_or(&bytes))?;
        match format {
            Format::Fmp4 => {
                let track = &mut self.tracks[t];
                if !matches!(track.parser, Parser::Fmp4(_)) {
                    let fresh = match &init {
                        Some(init) => {
                            FragmentDemuxer::from_init(init, codecs.unwrap_or(&NullCodecResolver))
                                .map_err(HlsError::Demux)?
                        }
                        // No EXT-X-MAP: the segment has to bring its
                        // own `moov`.
                        None => FragmentDemuxer::new(),
                    };
                    track.parser = Parser::Fmp4(Box::new(fresh));
                    let streams = match &track.parser {
                        Parser::Fmp4(d) => d.streams().to_vec(),
                        _ => Vec::new(),
                    };
                    if !streams.is_empty() {
                        self.map_streams(t, &streams);
                    }
                } else if let Parser::Fmp4(d) = &mut track.parser {
                    if discontinuity {
                        d.discontinuity();
                    }
                    if let Some(init) = &init {
                        d.set_init(init, &NullCodecResolver)
                            .map_err(HlsError::Demux)?;
                    }
                }
                if let Parser::Fmp4(d) = &mut self.tracks[t].parser {
                    d.push_segment_at(offset, &bytes).map_err(HlsError::Demux)?;
                }
                Ok(())
            }
            Format::Ts => {
                // A map of a transport stream is its PAT and PMT.
                let data = match init {
                    Some(mut head) => {
                        head.extend_from_slice(&bytes);
                        head
                    }
                    None => bytes,
                };
                let ts =
                    MpegTsDemuxer::new(Box::new(Cursor::new(data))).map_err(HlsError::Demux)?;
                let streams = ts.streams().to_vec();
                self.tracks[t].parser = Parser::Ts {
                    segment: Some(Box::new(ts)),
                    shift: None,
                };
                self.map_streams(t, &streams);
                Ok(())
            }
            Format::Packed => {
                self.tracks[t].parser = Parser::Packed;
                // Where the playlist puts the segment: the time of a
                // segment that does not state its own, and the wrap
                // count of one that does.
                let expected = self.expected_ts(t);
                let split = packed::split(&bytes, expected.unwrap_or(0));
                let Some(stream) = split.stream else {
                    return Err(HlsError::UnsupportedSegment(
                        "a packed audio segment without an audio frame",
                    ));
                };
                self.map_streams(t, std::slice::from_ref(&stream));
                let shift = match (split.tagged, expected) {
                    (Some(first), Some(_)) => self.ts_epoch_shift(t, first as i64),
                    _ => 0,
                };
                for mut p in split.packets {
                    if shift != 0 {
                        p.pts = p.pts.map(|v| v.saturating_add(shift));
                        p.dts = p.dts.map(|v| v.saturating_add(shift));
                    }
                    self.emit(t, p);
                }
                Ok(())
            }
        }
    }

    /// MPEG-2 timestamps are 33 bits wide and each segment is read on
    /// its own: the whole number of wraps that puts this segment's
    /// timestamps where the playlist says the segment is.
    fn ts_epoch_shift(&self, t: usize, first: i64) -> i64 {
        let Some(expected) = self.expected_ts(t) else {
            return 0;
        };
        let wraps = (expected.saturating_sub(first) as f64 / TS_WRAP as f64).round() as i64;
        wraps.saturating_mul(TS_WRAP)
    }

    /// The 90 kHz timestamp the playlist expects at the start of the
    /// segment track `t` is reading; `None` while the time line or the
    /// segment's period is not yet placed on it.
    fn expected_ts(&self, t: usize) -> Option<i64> {
        let cur = self.tracks[t].current.as_ref()?;
        let (origin, offset) = (self.origin?, self.offset_of(cur.disc)?);
        let expected_micros = origin
            .saturating_add(micros_of(cur.start))
            .saturating_sub(offset);
        Some(MICROS.rescale(expected_micros, packed::TIME_BASE))
    }

    fn offset_of(&self, disc: u64) -> Option<i64> {
        self.offsets
            .iter()
            .find(|(d, _)| *d == disc)
            .map(|(_, o)| *o)
    }

    /// The streams the parser of track `t` now has: give each its
    /// place among the demuxer's streams.
    fn map_streams(&mut self, t: usize, local: &[StreamInfo]) {
        let track = &self.tracks[t];
        let wanted = |s: &StreamInfo| {
            let kind = s.params.media_type;
            !(track.audio_only && kind != MediaType::Audio)
                && !(track.drop_audio && kind == MediaType::Audio)
        };
        let first_time = !self.outputs.iter().any(|o| o.track == t);
        let mut ordinals: Vec<(MediaType, usize)> = Vec::new();
        let mut mapped = Vec::with_capacity(local.len());
        for s in local {
            if !wanted(s) {
                mapped.push(Local { out: None });
                continue;
            }
            let kind = s.params.media_type;
            let ordinal = match ordinals.iter_mut().find(|(k, _)| *k == kind) {
                Some((_, n)) => {
                    *n += 1;
                    *n
                }
                None => {
                    ordinals.push((kind, 0));
                    0
                }
            };
            let found = self
                .outputs
                .iter()
                .position(|o| o.track == t && o.media_type == kind && o.ordinal == ordinal);
            let out = match found {
                Some(i) => {
                    let in_force = self.staged[i].as_ref().unwrap_or(&self.streams[i].params);
                    if !same_params(in_force, &s.params) {
                        // A new rendition of the same stream: the
                        // index and the time base stay, and the
                        // parameters change with its next packet.
                        self.staged[i] = Some(s.params.clone());
                    }
                    Some(i as u32)
                }
                None if first_time => {
                    let index = self.streams.len() as u32;
                    let mut info = s.clone();
                    info.index = index;
                    // What a segment's container says of its length
                    // is about that segment.
                    info.duration = None;
                    self.streams.push(info);
                    self.staged.push(None);
                    self.outputs.push(Output {
                        track: t,
                        media_type: kind,
                        ordinal,
                    });
                    Some(index)
                }
                // A stream that appears later has nowhere to go: the
                // set of streams is fixed once known.
                None => None,
            };
            mapped.push(Local { out });
        }
        self.tracks[t].local = mapped;
    }

    /// Take a packet from the parser of track `t`: renumber its
    /// stream, put it on the time line, queue it.
    fn emit(&mut self, t: usize, mut packet: Packet) {
        let track = &mut self.tracks[t];
        let Some(out) = track
            .local
            .get(packet.stream_index as usize)
            .and_then(|l| l.out)
        else {
            return;
        };
        let offset = match &mut track.current {
            Some(cur) => match cur.offset {
                Some(o) => o,
                None => match packet.dts.or(packet.pts) {
                    Some(ts) => {
                        let first = to_micros(ts, packet.time_base);
                        let start = micros_of(cur.start);
                        let disc = cur.disc;
                        let o = match self.offsets.iter().find(|(d, _)| *d == disc) {
                            Some((_, o)) => *o,
                            None => {
                                let o = match self.origin {
                                    // A period not seen before starts
                                    // where the playlist puts it.
                                    Some(origin) => {
                                        origin.saturating_add(start).saturating_sub(first)
                                    }
                                    // The first segment read fixes the
                                    // time line: its timestamps stand.
                                    None => {
                                        self.origin = Some(first.saturating_sub(start));
                                        0
                                    }
                                };
                                if self.offsets.len() >= MAX_PERIODS {
                                    self.offsets.pop_front();
                                }
                                self.offsets.push_back((disc, o));
                                o
                            }
                        };
                        cur.offset = Some(o);
                        o
                    }
                    None => 0,
                },
            },
            None => 0,
        };
        if offset != 0 {
            let shift = MICROS.rescale(offset, packet.time_base);
            packet.pts = packet.pts.map(|v| v.saturating_add(shift));
            packet.dts = packet.dts.map(|v| v.saturating_add(shift));
        }
        let stream = &self.streams[out as usize];
        if packet.time_base != stream.time_base {
            // Another rendition may count in other units; the stream
            // keeps the ones it was announced with.
            let (from, to) = (packet.time_base, stream.time_base);
            packet.pts = packet.pts.map(|v| from.rescale(v, to));
            packet.dts = packet.dts.map(|v| from.rescale(v, to));
            packet.duration = packet.duration.map(|v| from.rescale(v, to));
            packet.time_base = to;
        }
        packet.stream_index = out;
        track.pending.push_back(packet);
    }

    /// One unit of work on track `t`: a parser event, or the next
    /// segment, or a playlist reload. `false`: the track is at its end.
    fn step(&mut self, t: usize, codecs: Option<&dyn CodecResolver>) -> Res<bool> {
        if self.tracks[t].finished {
            return Ok(false);
        }
        let from_ts = match &mut self.tracks[t].parser {
            Parser::Ts {
                segment: slot @ Some(_),
                ..
            } => {
                let read = slot.as_mut().map(|d| d.next_packet());
                if matches!(read, Some(Err(_))) {
                    // Used up, or broken: either way done with.
                    *slot = None;
                }
                read
            }
            _ => None,
        };
        match from_ts {
            Some(Ok(mut p)) => {
                let known = match &self.tracks[t].parser {
                    Parser::Ts { shift, .. } => *shift,
                    _ => Some(0),
                };
                let shift = match (known, p.dts.or(p.pts)) {
                    (Some(s), _) => s,
                    (None, Some(first)) => {
                        let s = self.ts_epoch_shift(t, first);
                        if let Parser::Ts { shift, .. } = &mut self.tracks[t].parser {
                            *shift = Some(s);
                        }
                        s
                    }
                    (None, None) => 0,
                };
                if shift != 0 {
                    p.pts = p.pts.map(|v| v.saturating_add(shift));
                    p.dts = p.dts.map(|v| v.saturating_add(shift));
                }
                self.emit(t, p);
                return Ok(true);
            }
            Some(Err(e)) if !e.is_eof() => return Err(HlsError::Demux(e)),
            _ => {}
        }
        if let Parser::Fmp4(d) = &mut self.tracks[t].parser {
            match d.poll_event() {
                Ok(Some(FragmentEvent::Packet(p))) => {
                    self.emit(t, p);
                    return Ok(true);
                }
                Ok(Some(FragmentEvent::StreamParams { .. })) => {
                    let streams = d.streams().to_vec();
                    self.map_streams(t, &streams);
                    return Ok(true);
                }
                Ok(Some(_)) => return Ok(true),
                Ok(None) => {}
                Err(e) if e.is_eof() => {}
                Err(e) => return Err(HlsError::Demux(e)),
            }
        }
        if self.load_next(t, codecs)? {
            return Ok(true);
        }
        if self.tracks[t].playlist.is_live() {
            self.reload(t)?;
            return Ok(true);
        }
        self.tracks[t].finished = true;
        Ok(false)
    }

    /// Work on track `t` until it has a packet ready or is at its end.
    fn fill(&mut self, t: usize, codecs: Option<&dyn CodecResolver>) -> Res<()> {
        while self.tracks[t].pending.is_empty() && self.step(t, codecs)? {
            // At open the header already declares the stream. A sparse
            // playlist can have many empty segments, including a live tail.
            if codecs.is_some() && matches!(self.tracks[t].parser, Parser::WebVtt(_)) {
                break;
            }
        }
        Ok(())
    }

    /// Look no further ahead than the next audio/video packet. Walking
    /// to the next cue through a long silent interval would download a
    /// whole VOD at startup or stall the main track at a live edge.
    fn fill_subtitles(&mut self, t: usize, through: Option<i64>) -> Res<()> {
        let origin = self.origin.unwrap_or(0);
        loop {
            let track = &self.tracks[t];
            if !track.pending.is_empty() || track.finished {
                return Ok(());
            }
            let start = track.queue.front().map_or_else(
                || track.window_start.saturating_add(track.starts[track.next]),
                |q| q.start,
            );
            let at_end = track.queue.is_empty() && track.next >= track.playlist.segments.len();
            if through.is_some_and(|time| origin.saturating_add(micros_of(start)) > time)
                || (through.is_none() && at_end && track.playlist.is_live())
            {
                return Ok(());
            }
            match self.step(t, None) {
                Ok(false) | Err(HlsError::WouldBlock(_)) => return Ok(()),
                Err(e) => return Err(e),
                Ok(true) => {}
            }
        }
    }

    fn next(&mut self) -> Res<Option<Packet>> {
        let from = if self.tracks.len() == 1 {
            // Nothing to interleave with.
            self.fill(0, None)?;
            0
        } else {
            let mut best: Option<(usize, i64)> = None;
            for t in 0..self.tracks.len() {
                if self.tracks[t].subtitles.is_some() {
                    self.fill_subtitles(t, best.map(|(_, time)| time))?;
                } else {
                    self.fill(t, None)?;
                }
                let track = &mut self.tracks[t];
                if let Some(p) = track.pending.front() {
                    // A packet without a time goes out at once.
                    let time = *track.front_time.get_or_insert_with(|| {
                        p.dts
                            .or(p.pts)
                            .map_or(i64::MIN, |ts| to_micros(ts, p.time_base))
                    });
                    if best.is_none_or(|(_, b)| time < b) {
                        best = Some((t, time));
                    }
                }
            }
            match best {
                Some((t, _)) => t,
                None => return Ok(None),
            }
        };
        let track = &mut self.tracks[from];
        track.front_time = None;
        let Some(packet) = track.pending.pop_front() else {
            return Ok(None);
        };
        let stream = packet.stream_index as usize;
        if let Some(params) = self.staged[stream].take() {
            self.streams[stream].params = params;
            self.generation += 1;
        }
        Ok(Some(packet))
    }

    fn seek(&mut self, stream_index: u32, pts: i64) -> Res<i64> {
        let Some(stream) = self.streams.get(stream_index as usize) else {
            return Err(HlsError::InvalidPlaylist("seek: no such stream"));
        };
        let time_base = stream.time_base;
        let target = to_micros(pts, time_base);
        let origin = self.origin.unwrap_or(0);
        let at = Duration::from_micros(u64::try_from(target.saturating_sub(origin)).unwrap_or(0));
        for t in 0..self.tracks.len() {
            let tickets: Vec<u64> = self.tracks[t]
                .queue
                .iter()
                .flat_map(Queued::tickets)
                .collect();
            for ticket in tickets {
                self.loader.cancel(ticket);
            }
            let track = &mut self.tracks[t];
            track.queue.clear();
            track.pending.clear();
            track.front_time = None;
            track.current = None;
            track.finished = false;
            track.break_before_next = true;
            track.next = track.index_at(at);
            match &mut track.parser {
                Parser::Fmp4(d) => d.flush(),
                Parser::Ts { segment, .. } => *segment = None,
                Parser::None | Parser::Packed | Parser::WebVtt(_) => {}
            }
            // The flush kept the parser's initialization section; one
            // that was only scheduled went with the queue.
            track.scheduled_init = track.parser_init.clone();
        }
        // The first packet of the stream asked for says where the
        // seek landed.
        let t = self.outputs[stream_index as usize].track;
        let mut segments_before = self.stats.segments;
        let mut tries = 0;
        loop {
            let found = self.tracks[t]
                .pending
                .iter()
                .find(|p| p.stream_index == stream_index)
                .and_then(|p| p.pts.or(p.dts));
            if let Some(landed) = found {
                return Ok(landed);
            }
            if !self.step(t, None)? {
                // Nothing there: the end of the presentation.
                return Ok(pts);
            }
            if self.stats.segments != segments_before {
                segments_before = self.stats.segments;
                tries += 1;
                // A stream absent from several segments in a row is
                // not going to say where it is.
                if tries > 4 {
                    return Ok(pts);
                }
            }
        }
    }

    // ───────────────────────── public surface ─────────────────────────

    /// The next packet, with the demuxer's own error type.
    /// `Ok(None)` at the end of the presentation. An error is about
    /// one segment (it could not be fetched, decrypted or parsed);
    /// the next call goes on with the one after it.
    pub fn read_packet(&mut self) -> Res<Option<Packet>> {
        self.next()
    }

    /// Fetch ahead: perform one request the demuxer has scheduled but
    /// not made yet (the next segment, its initialization section),
    /// within [`HlsOptions::read_ahead_segments`] and
    /// [`HlsOptions::max_read_ahead_bytes`]. Call it when there is
    /// time to spare. `true` when a request was made. With
    /// [`HlsOptions::threaded`] the worker does this by itself and
    /// the call only schedules.
    pub fn prefetch(&mut self) -> bool {
        for t in 0..self.tracks.len() {
            if !self.tracks[t].finished {
                self.top_up(t);
            }
        }
        if self.loader.buffered_bytes() >= self.options.max_read_ahead_bytes {
            return false;
        }
        self.loader.run_one()
    }

    /// `true` when [`prefetch`](Self::prefetch) has something to
    /// fetch.
    pub fn can_prefetch(&self) -> bool {
        self.loader.has_waiting()
            && self.loader.buffered_bytes() < self.options.max_read_ahead_bytes
    }

    /// The Multivariant Playlist, when one was opened.
    pub fn multivariant(&self) -> Option<&MultivariantPlaylist> {
        self.master.as_ref().map(|m| &m.playlist)
    }

    /// Index (in [`MultivariantPlaylist::variants`]) of the variant
    /// being scheduled.
    pub fn variant(&self) -> Option<usize> {
        self.master.as_ref().map(|m| m.current)
    }

    /// The variants [`set_variant`](Self::set_variant) and adaptive
    /// switching can move between: the playable ones that carry their
    /// audio the way the first one did and retain the selected subtitles.
    pub fn switchable_variants(&self) -> &[usize] {
        self.master.as_ref().map_or(&[], |m| &m.switchable)
    }

    /// Play variant `index` from the next segment boundary on,
    /// whatever the throughput; `None` hands the choice back (to the
    /// throughput when [`HlsOptions::adaptive`] is on, else to the
    /// variant then playing). `false` when `index` is not one of
    /// [`switchable_variants`](Self::switchable_variants).
    pub fn set_variant(&mut self, index: Option<usize>) -> bool {
        if let Some(i) = index
            && !self.switchable_variants().contains(&i)
        {
            return false;
        }
        self.options.selector.manual = index;
        true
    }

    /// Turn adaptive switching on or off.
    pub fn set_adaptive(&mut self, adaptive: bool) {
        self.options.adaptive = adaptive;
    }

    /// The Media Playlist of the main rendition, as last loaded.
    pub fn media_playlist(&self) -> &MediaPlaylist {
        &self.tracks[0].playlist
    }

    /// The Media Playlist of the separate audio rendition, if one is
    /// played.
    pub fn audio_playlist(&self) -> Option<&MediaPlaylist> {
        self.tracks
            .get(1)
            .filter(|t| t.audio_only)
            .map(|t| &t.playlist)
    }

    /// The `EXT-X-MEDIA` record of the separate audio rendition being
    /// played, if any.
    pub fn audio_rendition(&self) -> Option<&Rendition> {
        let master = self.master.as_ref()?;
        let track = self.tracks.get(1).filter(|t| t.audio_only)?;
        master.playlist.renditions.iter().find(|r| {
            r.media_type == RenditionType::Audio
                && r.uri
                    .as_deref()
                    .and_then(|u| resolve(&master.uri, u).ok())
                    .as_deref()
                    == Some(track.uri.as_str())
        })
    }

    /// The selected `EXT-X-MEDIA:TYPE=SUBTITLES` record, if requested
    /// and available for the selected variant.
    pub fn subtitle_rendition(&self) -> Option<&Rendition> {
        self.tracks.last()?.subtitles.as_ref()
    }

    /// The selected subtitle rendition's current Media Playlist.
    pub fn subtitle_playlist(&self) -> Option<&MediaPlaylist> {
        let track = self.tracks.last()?;
        track.subtitles.as_ref()?;
        Some(&track.playlist)
    }

    /// `true` while the presentation can still grow (its playlist is
    /// reloaded).
    pub fn is_live(&self) -> bool {
        self.tracks[0].playlist.is_live()
    }

    /// The measured download throughput in bits per second; `None`
    /// before the first segment.
    pub fn throughput(&self) -> Option<u64> {
        self.estimator.bits_per_second()
    }

    /// Counts the changes of stream parameters: 1 once opened, one
    /// more each time a change of variant replaced the parameters of
    /// a stream in [`Demuxer::streams`]. Compare after each packet:
    /// when it moved, that packet is the first of its stream under
    /// the new parameters (reopen the decoder with them).
    pub fn stream_params_generation(&self) -> u64 {
        self.generation
    }

    /// Counters of what was done so far.
    pub fn stats(&self) -> HlsStats {
        self.stats
    }
}

impl std::fmt::Debug for HlsDemuxer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HlsDemuxer")
            .field("playlist", &self.tracks[0].uri)
            .field("variant", &self.variant())
            .field("streams", &self.streams.len())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl Demuxer for HlsDemuxer {
    fn format_name(&self) -> &str {
        "hls"
    }

    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn next_packet(&mut self) -> oxideav_core::Result<Packet> {
        match self.next() {
            Ok(Some(p)) => Ok(p),
            Ok(None) => Err(Error::Eof),
            Err(e) => Err(e.into()),
        }
    }

    fn seek_to(&mut self, stream_index: u32, pts: i64) -> oxideav_core::Result<i64> {
        self.seek(stream_index, pts).map_err(Into::into)
    }

    /// The duration of a complete playlist; `None` for a live one.
    fn duration_micros(&self) -> Option<i64> {
        let main = &self.tracks[0];
        (!main.playlist.is_live() && main.playlist.end_list)
            .then(|| micros_of(main.window_start.saturating_add(main.playlist.duration())))
    }
}
