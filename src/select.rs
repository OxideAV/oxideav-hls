//! Choosing: which variant to play, and which rendition.
//!
//! Nothing here fetches anything. [`ThroughputEstimator`] turns
//! "this many bytes took this long" into a bit rate,
//! [`playable_variants`] drops the variants no decoder takes,
//! [`VariantSelector`] picks one of the rest for a bit rate (with a
//! manual override), and [`choose_rendition`] picks a rendition by
//! language. The demuxer applies a selector's choice at segment
//! boundaries only.

use std::time::Duration;

use crate::codecs::CodecKind;
use crate::playlist::{MultivariantPlaylist, Rendition, Resolution, Variant, VideoRange};

/// One exponentially weighted average, with the weight of a sample
/// following how long its transfer took.
#[derive(Debug, Clone, Copy)]
struct Average {
    half_life: f64,
    estimate: f64,
    /// Total weight seen, for the correction of the zero start.
    seen: f64,
}

impl Average {
    fn new(half_life: Duration) -> Self {
        Self {
            half_life: half_life.as_secs_f64().max(1e-3),
            estimate: 0.0,
            seen: 0.0,
        }
    }

    fn record(&mut self, value: f64, weight_secs: f64) {
        // After `half_life` seconds of transfers, what came before
        // counts for half.
        let keep = 0.5f64.powf(weight_secs / self.half_life);
        self.estimate = self.estimate * keep + value * (1.0 - keep);
        self.seen += weight_secs;
    }

    fn value(&self) -> Option<f64> {
        if self.seen <= 0.0 {
            return None;
        }
        // The average started at zero: divide out the part of the
        // weight that the start still holds.
        let started = 1.0 - 0.5f64.powf(self.seen / self.half_life);
        (started > 0.0).then_some(self.estimate / started)
    }
}

/// A running estimate of download throughput.
///
/// Two averages follow the transfers, one that forgets quickly and
/// one that forgets slowly; the estimate is the lower of the two, so
/// it drops at once when the network does and climbs back only when
/// the improvement lasts.
///
/// ```
/// use std::time::Duration;
/// use oxideav_hls::select::ThroughputEstimator;
///
/// let mut t = ThroughputEstimator::new();
/// assert_eq!(t.bits_per_second(), None);
/// // 1 MiB in one second, a few times over.
/// for _ in 0..4 {
///     t.record(1 << 20, Duration::from_secs(1));
/// }
/// let bps = t.bits_per_second().unwrap();
/// assert!((8_300_000..8_500_000).contains(&bps), "{bps}");
/// ```
#[derive(Debug, Clone)]
pub struct ThroughputEstimator {
    fast: Average,
    slow: Average,
}

impl Default for ThroughputEstimator {
    fn default() -> Self {
        Self::new()
    }
}

impl ThroughputEstimator {
    /// An estimator with half-lives of 2 and 8 seconds of transfer
    /// time.
    pub fn new() -> Self {
        Self::with_half_lives(Duration::from_secs(2), Duration::from_secs(8))
    }

    /// An estimator whose two averages halve the weight of the past
    /// after `fast` and `slow` of transfer time.
    pub fn with_half_lives(fast: Duration, slow: Duration) -> Self {
        Self {
            fast: Average::new(fast),
            slow: Average::new(slow),
        }
    }

    /// Record one transfer: `bytes` received over `elapsed`. A
    /// transfer of no bytes or no measurable time says nothing and is
    /// left out.
    pub fn record(&mut self, bytes: u64, elapsed: Duration) {
        let secs = elapsed.as_secs_f64();
        if bytes == 0 || secs <= 0.0 {
            return;
        }
        let bps = bytes as f64 * 8.0 / secs;
        self.fast.record(bps, secs);
        self.slow.record(bps, secs);
    }

    /// The estimate in bits per second; `None` before the first
    /// transfer.
    pub fn bits_per_second(&self) -> Option<u64> {
        let v = self.fast.value()?.min(self.slow.value()?);
        Some(v.max(0.0) as u64)
    }

    /// Forget every transfer.
    pub fn reset(&mut self) {
        self.fast.estimate = 0.0;
        self.fast.seen = 0.0;
        self.slow.estimate = 0.0;
        self.slow.seen = 0.0;
    }
}

/// `true` when everything `variant` declares can be played: each
/// audio and video entry of its `CODECS` names a codec `can_decode`
/// accepts, and its `VIDEO-RANGE`, if any, is a known one. A variant
/// without `CODECS` declares nothing and counts as playable; subtitle
/// entries are not held against it.
pub fn is_playable(variant: &Variant, can_decode: &dyn Fn(&str) -> bool) -> bool {
    if matches!(variant.video_range, Some(VideoRange::Other(_))) {
        return false;
    }
    crate::codecs::entries(variant.codecs.as_deref().unwrap_or_default()).all(|c| match c.kind {
        CodecKind::Subtitle => true,
        _ => c.id.is_some_and(can_decode),
    })
}

/// `true` when `variant` declares audio and no video: its `CODECS`
/// lists at least one audio format and no video format, and it has no
/// `RESOLUTION`. A variant without `CODECS` is not known to be
/// audio-only.
pub fn is_audio_only(variant: &Variant) -> bool {
    if variant.resolution.is_some() {
        return false;
    }
    let mut audio = false;
    for codec in crate::codecs::entries(variant.codecs.as_deref().unwrap_or_default()) {
        match codec.kind {
            CodecKind::Audio => audio = true,
            CodecKind::Video | CodecKind::Unknown => return false,
            CodecKind::Subtitle => {}
        }
    }
    audio
}

/// Indices of the variants of `playlist` that are
/// [playable](is_playable), in playlist order.
///
/// ```
/// use oxideav_hls::{select::playable_variants, Playlist};
///
/// let text = "#EXTM3U\n\
///     #EXT-X-STREAM-INF:BANDWIDTH=3000000,CODECS=\"avc1.64001f,mp4a.40.2\"\nh264.m3u8\n\
///     #EXT-X-STREAM-INF:BANDWIDTH=2000000,CODECS=\"hvc1.1.6.L93.B0,mp4a.40.2\"\nhevc.m3u8\n\
///     #EXT-X-STREAM-INF:BANDWIDTH=1500000,CODECS=\"av01.0.05M.08,mp4a.40.2\"\nav1.m3u8\n";
/// let mv = Playlist::parse(text).unwrap().into_multivariant().unwrap();
/// let decodable = |id: &str| matches!(id, "h264" | "av1" | "aac");
/// assert_eq!(playable_variants(&mv, &decodable), [0, 2]);
/// ```
pub fn playable_variants(
    playlist: &MultivariantPlaylist,
    can_decode: &dyn Fn(&str) -> bool,
) -> Vec<usize> {
    playlist
        .variants
        .iter()
        .enumerate()
        .filter(|(_, v)| is_playable(v, can_decode))
        .map(|(i, _)| i)
        .collect()
}

/// Where to begin when no throughput has been measured yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StartAt {
    /// The variant with the highest `BANDWIDTH`.
    Highest,
    /// The variant with the lowest `BANDWIDTH`.
    Lowest,
    /// As if this many bits per second had been measured.
    Bandwidth(u64),
}

/// Picks a variant for a throughput.
///
/// The rule: of the candidates whose `BANDWIDTH` (the peak rate) fits
/// in `safety` × throughput, the one with the highest `BANDWIDTH`;
/// if none fits, the lowest. Going up from the current variant takes
/// `up_headroom` more room than staying, so a throughput near a
/// boundary does not flip the choice back and forth.
///
/// ```
/// use oxideav_hls::{select::VariantSelector, Playlist};
///
/// let text = "#EXTM3U\n\
///     #EXT-X-STREAM-INF:BANDWIDTH=800000\nlow.m3u8\n\
///     #EXT-X-STREAM-INF:BANDWIDTH=2500000\nmid.m3u8\n\
///     #EXT-X-STREAM-INF:BANDWIDTH=6000000\nhigh.m3u8\n";
/// let mv = Playlist::parse(text).unwrap().into_multivariant().unwrap();
/// let sel = VariantSelector::new();
/// let all = [0, 1, 2];
/// // 4 Mbit/s measured: 80 % of it holds the 2.5 Mbit/s variant.
/// assert_eq!(sel.choose(&mv, &all, Some(4_000_000), None), Some(1));
/// // Nothing measured yet: the highest.
/// assert_eq!(sel.choose(&mv, &all, None, None), Some(2));
/// // A manual choice wins over any measurement.
/// let pinned = sel.with_manual(Some(0));
/// assert_eq!(pinned.choose(&mv, &all, Some(50_000_000), Some(1)), Some(0));
/// ```
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct VariantSelector {
    /// The share of the measured throughput a variant may use
    /// (default 0.8).
    pub safety: f64,
    /// How much more room a variant above the current one needs
    /// before it is chosen (default 1.2: 20 % more than its
    /// `BANDWIDTH`).
    pub up_headroom: f64,
    /// What to pick before anything was measured (default
    /// [`StartAt::Highest`]).
    pub start: StartAt,
    /// Never pick a variant above this `BANDWIDTH`, if any candidate
    /// is at or below it.
    pub max_bandwidth: Option<u64>,
    /// Never pick a variant larger than this in either dimension, if
    /// any candidate fits. Variants without `RESOLUTION` always fit.
    pub max_resolution: Option<Resolution>,
    /// The index (in [`MultivariantPlaylist::variants`]) of a variant
    /// to play whatever the throughput. Ignored when it is not among
    /// the candidates.
    pub manual: Option<usize>,
    /// Let a variant that is [audio only](is_audio_only) be picked
    /// while one with video is among the candidates (default
    /// `false`: ladders list an audio-only variant as a last resort,
    /// and its `BANDWIDTH` says nothing about where it stands).
    pub allow_audio_only: bool,
}

impl Default for VariantSelector {
    fn default() -> Self {
        Self {
            safety: 0.8,
            up_headroom: 1.2,
            start: StartAt::Highest,
            max_bandwidth: None,
            max_resolution: None,
            manual: None,
            allow_audio_only: false,
        }
    }
}

impl VariantSelector {
    /// A selector with the defaults listed on each field.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set [`VariantSelector::safety`].
    pub fn with_safety(mut self, safety: f64) -> Self {
        self.safety = safety;
        self
    }

    /// Set [`VariantSelector::up_headroom`].
    pub fn with_up_headroom(mut self, up_headroom: f64) -> Self {
        self.up_headroom = up_headroom;
        self
    }

    /// Set [`VariantSelector::start`].
    pub fn with_start(mut self, start: StartAt) -> Self {
        self.start = start;
        self
    }

    /// Set [`VariantSelector::max_bandwidth`].
    pub fn with_max_bandwidth(mut self, max_bandwidth: Option<u64>) -> Self {
        self.max_bandwidth = max_bandwidth;
        self
    }

    /// Set [`VariantSelector::max_resolution`].
    pub fn with_max_resolution(mut self, max_resolution: Option<Resolution>) -> Self {
        self.max_resolution = max_resolution;
        self
    }

    /// Set [`VariantSelector::manual`].
    pub fn with_manual(mut self, manual: Option<usize>) -> Self {
        self.manual = manual;
        self
    }

    /// Set [`VariantSelector::allow_audio_only`].
    pub fn with_allow_audio_only(mut self, allow_audio_only: bool) -> Self {
        self.allow_audio_only = allow_audio_only;
        self
    }

    /// Pick one of `candidates` (indices into `playlist.variants`,
    /// typically from [`playable_variants`]) for a measured
    /// `throughput` in bits per second, given the variant playing now.
    /// `None` only when no candidate index is valid.
    pub fn choose(
        &self,
        playlist: &MultivariantPlaylist,
        candidates: &[usize],
        throughput: Option<u64>,
        current: Option<usize>,
    ) -> Option<usize> {
        let variants = &playlist.variants;
        let valid = |i: &usize| *i < variants.len();
        if let Some(m) = self.manual
            && candidates.contains(&m)
            && valid(&m)
        {
            return Some(m);
        }
        // Prefer video, then a fitting resolution, then a fitting rate.
        // Each preference is soft. If every surviving candidate exceeds
        // a cap that flag is the same for all of them and drops out.
        let rank = |v: &Variant| {
            (
                !self.allow_audio_only && is_audio_only(v),
                self.max_resolution
                    .zip(v.resolution)
                    .is_some_and(|(cap, r)| r.width > cap.width || r.height > cap.height),
                self.max_bandwidth.is_some_and(|cap| v.bandwidth > cap),
            )
        };
        let playing = current
            .filter(|i| valid(i) && candidates.contains(i))
            .map(|i| {
                let v = &variants[i];
                (rank(v), v.bandwidth)
            });
        let budget = match (throughput, self.start) {
            (Some(t), _) | (None, StartAt::Bandwidth(t)) => {
                Some(t as f64 * self.safety.clamp(0.0, 1.0))
            }
            _ => None,
        };
        let headroom = self.up_headroom.max(1.0);
        candidates.iter().copied().filter(valid).min_by_key(|&i| {
            let v = &variants[i];
            let preference = rank(v);
            let rate = v.bandwidth;
            // Apply hysteresis only within the eligible class. If the
            // current variant has been capped out it cannot hold us back.
            let going_up = playing.is_some_and(|(class, cur)| preference == class && rate > cur);
            let fits = match budget {
                Some(b) => rate as f64 * if going_up { headroom } else { 1.0 } <= b,
                None => self.start == StartAt::Highest,
            };
            // Highest affordable rate, otherwise lowest. Earlier playlist
            // entries win equal rates regardless of the candidate order.
            (
                preference,
                !fits,
                if fits { u64::MAX - rate } else { rate },
                i,
            )
        })
    }
}

/// `true` when language tag `have` satisfies the wanted tag `want`
/// (RFC 5646 tags compared without case): the same tag, or the same
/// primary subtag (`en` and `en-US`).
fn language_matches(have: &str, want: &str) -> (bool, bool) {
    let exact = have.eq_ignore_ascii_case(want);
    fn primary(s: &str) -> &str {
        s.split('-').next().unwrap_or_default()
    }
    (
        exact,
        exact || primary(have).eq_ignore_ascii_case(primary(want)),
    )
}

/// Pick one rendition of a group for a list of preferred languages,
/// most wanted first.
///
/// For each wanted language in turn: a rendition whose `LANGUAGE` is
/// that tag, else one with the same primary subtag. With no match (or
/// no preference): the `DEFAULT=YES` rendition, else the first with
/// `AUTOSELECT=YES`, else the first. Among several matches `DEFAULT`
/// and then `AUTOSELECT` decide, then playlist order.
///
/// ```
/// use oxideav_hls::{select::choose_rendition, Playlist, RenditionType};
///
/// let text = "#EXTM3U\n\
///     #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,AUTOSELECT=YES,URI=\"en.m3u8\"\n\
///     #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Français\",LANGUAGE=\"fr-FR\",AUTOSELECT=YES,URI=\"fr.m3u8\"\n\
///     #EXT-X-STREAM-INF:BANDWIDTH=1000000,AUDIO=\"a\"\nv.m3u8\n";
/// let mv = Playlist::parse(text).unwrap().into_multivariant().unwrap();
/// let pick = |langs: &[&str]| {
///     choose_rendition(mv.group(RenditionType::Audio, "a"), langs).map(|r| r.name.as_str())
/// };
/// assert_eq!(pick(&["fr"]), Some("Français"));
/// assert_eq!(pick(&["de", "en-GB"]), Some("English"));
/// assert_eq!(pick(&["ja"]), Some("English")); // the default
/// ```
pub fn choose_rendition<'a>(
    candidates: impl IntoIterator<Item = &'a Rendition>,
    languages: &[&str],
) -> Option<&'a Rendition> {
    candidates.into_iter().min_by_key(|r| {
        // An exact tag wins within a preference. A primary match for
        // the first language still outranks an exact second choice.
        let preference = r.language.as_deref().and_then(|lang| {
            languages.iter().enumerate().find_map(|(i, want)| {
                let (exact, loose) = language_matches(lang, want);
                loose.then_some((i, !exact))
            })
        });
        (
            preference.unwrap_or((languages.len(), false)),
            !r.default,
            !r.autoselect,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playlist::RenditionType;

    fn ladder(bandwidths: &[u64]) -> MultivariantPlaylist {
        MultivariantPlaylist::new().with_variants(
            bandwidths
                .iter()
                .enumerate()
                .map(|(i, &b)| Variant::new(format!("v{i}.m3u8"), b))
                .collect(),
        )
    }

    #[test]
    fn estimator_follows_drops_fast_and_rises_slowly() {
        let mut t = ThroughputEstimator::new();
        for _ in 0..20 {
            t.record(1_000_000, Duration::from_secs(1)); // 8 Mbit/s
        }
        let high = t.bits_per_second().unwrap();
        assert!((7_900_000..=8_000_000).contains(&high), "{high}");
        // The link drops to 0.8 Mbit/s for two seconds.
        t.record(200_000, Duration::from_secs(2));
        let dropped = t.bits_per_second().unwrap();
        assert!(dropped < 4_500_000, "fast average follows: {dropped}");
        // And recovers: one good second does not restore the estimate.
        t.record(1_000_000, Duration::from_secs(1));
        let back = t.bits_per_second().unwrap();
        assert!(back < 6_500_000, "{back}");
        for _ in 0..40 {
            t.record(1_000_000, Duration::from_secs(1));
        }
        assert!(t.bits_per_second().unwrap() > 7_800_000);
    }

    #[test]
    fn estimator_ignores_empty_samples_and_resets() {
        let mut t = ThroughputEstimator::new();
        t.record(0, Duration::from_secs(1));
        t.record(1000, Duration::ZERO);
        assert_eq!(t.bits_per_second(), None);
        // The first sample alone is the estimate (zero start divided out).
        t.record(125_000, Duration::from_millis(100)); // 10 Mbit/s
        let v = t.bits_per_second().unwrap();
        assert!((9_999_000..=10_001_000).contains(&v), "{v}");
        t.reset();
        assert_eq!(t.bits_per_second(), None);
    }

    #[test]
    fn choose_by_throughput() {
        let mv = ladder(&[6_000_000, 800_000, 2_500_000]);
        let sel = VariantSelector::new();
        let all = [0, 1, 2];
        let pick = |t| sel.choose(&mv, &all, Some(t), None);
        assert_eq!(pick(100_000), Some(1), "nothing fits: the lowest");
        assert_eq!(pick(1_000_000), Some(1));
        assert_eq!(pick(3_124_999), Some(1));
        assert_eq!(pick(3_125_000), Some(2), "0.8 x 3.125 = 2.5 Mbit/s");
        assert_eq!(pick(7_500_000), Some(0));
        assert_eq!(pick(u64::MAX), Some(0));
        // Candidates restrict the choice.
        assert_eq!(sel.choose(&mv, &[1, 2], Some(u64::MAX), None), Some(2));
        assert_eq!(sel.choose(&mv, &[], Some(1), None), None);
        assert_eq!(sel.choose(&mv, &[7], Some(1), None), None);
    }

    #[test]
    fn equal_bandwidth_uses_playlist_order_for_every_start_and_budget() {
        let mv = ladder(&[1000, 1000, 500, 500]);
        let sel = VariantSelector::new();
        let all = [3, 99, 1, 0, 2];
        assert_eq!(sel.choose(&mv, &all, None, None), Some(0));
        assert_eq!(sel.choose(&mv, &all, Some(2000), Some(1)), Some(0));
        assert_eq!(sel.choose(&mv, &all, Some(900), Some(1)), Some(2));
        assert_eq!(sel.choose(&mv, &all, Some(0), None), Some(2));
        assert_eq!(
            sel.clone()
                .with_start(StartAt::Lowest)
                .choose(&mv, &all, None, None),
            Some(2)
        );
        assert_eq!(
            sel.with_manual(Some(1)).choose(&mv, &all, None, None),
            Some(1)
        );
    }

    #[test]
    fn filtered_current_variant_cannot_apply_upward_headroom() {
        let mut mv = ladder(&[100, 500, 1000]);
        mv.variants[0].resolution = Some(Resolution::new(1920, 1080));
        mv.variants[1].resolution = Some(Resolution::new(640, 360));
        mv.variants[2].resolution = Some(Resolution::new(640, 360));
        let sel = VariantSelector::new().with_max_resolution(Some(Resolution::new(640, 360)));
        assert_eq!(sel.choose(&mv, &[0, 1, 2], Some(1250), Some(0)), Some(2));
        assert_eq!(sel.choose(&mv, &[0, 1, 2], Some(1250), Some(1)), Some(1));
        // A cap only the excluded high-resolution variant fits has no effect.
        assert_eq!(
            sel.with_max_bandwidth(Some(200))
                .choose(&mv, &[0, 1, 2], None, None),
            Some(2)
        );
    }

    #[test]
    fn hysteresis_on_the_way_up_only() {
        let mv = ladder(&[1_000_000, 2_000_000, 4_000_000]);
        let sel = VariantSelector::new();
        let all = [0, 1, 2];
        // Budget 2.1 Mbit/s: from below, 2.0 x 1.2 = 2.4 does not fit.
        let t = 2_625_000;
        assert_eq!(sel.choose(&mv, &all, Some(t), Some(0)), Some(0));
        // Already there: staying needs only 2.0.
        assert_eq!(sel.choose(&mv, &all, Some(t), Some(1)), Some(1));
        // From above: down at once.
        assert_eq!(sel.choose(&mv, &all, Some(t), Some(2)), Some(1));
        // Enough room: up.
        assert_eq!(sel.choose(&mv, &all, Some(3_000_000), Some(0)), Some(1));
        assert_eq!(sel.choose(&mv, &all, Some(6_000_000), Some(0)), Some(2));
    }

    #[test]
    fn start_caps_and_manual() {
        let mut mv = ladder(&[1_000_000, 2_000_000, 4_000_000]);
        mv.variants[0].resolution = Some(Resolution::new(640, 360));
        mv.variants[1].resolution = Some(Resolution::new(1280, 720));
        mv.variants[2].resolution = Some(Resolution::new(1920, 1080));
        let all = [0, 1, 2];
        let sel = VariantSelector::new();
        assert_eq!(sel.choose(&mv, &all, None, None), Some(2));
        let low = sel.clone().with_start(StartAt::Lowest);
        assert_eq!(low.choose(&mv, &all, None, None), Some(0));
        let seeded = sel.clone().with_start(StartAt::Bandwidth(2_600_000));
        assert_eq!(seeded.choose(&mv, &all, None, None), Some(1));

        let capped = sel
            .clone()
            .with_max_resolution(Some(Resolution::new(1280, 720)));
        assert_eq!(capped.choose(&mv, &all, Some(u64::MAX), None), Some(1));
        let capped = sel.clone().with_max_bandwidth(Some(1_500_000));
        assert_eq!(capped.choose(&mv, &all, Some(u64::MAX), None), Some(0));
        // A cap under every variant does not leave nothing to play.
        let capped = sel.clone().with_max_bandwidth(Some(10));
        assert_eq!(capped.choose(&mv, &all, Some(u64::MAX), None), Some(2));

        let manual = sel.clone().with_manual(Some(1));
        assert_eq!(manual.choose(&mv, &all, Some(1), Some(2)), Some(1));
        // A manual choice that is not playable is not honoured.
        assert_eq!(manual.choose(&mv, &[0, 2], Some(1), None), Some(0));
    }

    #[test]
    fn audio_only_variants_are_a_last_resort() {
        let mut mv = ladder(&[1_000_000, 2_000_000, 9_000_000]);
        mv.variants[0].codecs = Some("avc1.42c00a,mp4a.40.2".into());
        mv.variants[2].codecs = Some("mp4a.40.2".into());
        assert!(is_audio_only(&mv.variants[2]));
        assert!(!is_audio_only(&mv.variants[0]));
        assert!(!is_audio_only(&mv.variants[1]), "no CODECS: not known");
        let sel = VariantSelector::new();
        let all = [0, 1, 2];
        assert_eq!(sel.choose(&mv, &all, None, None), Some(1));
        assert_eq!(sel.choose(&mv, &all, Some(u64::MAX), None), Some(1));
        assert_eq!(sel.choose(&mv, &[2], None, None), Some(2), "nothing else");
        let allowing = sel.clone().with_allow_audio_only(true);
        assert_eq!(allowing.choose(&mv, &all, None, None), Some(2));
        // A manual choice is honoured as it is.
        assert_eq!(
            sel.with_manual(Some(2)).choose(&mv, &all, None, None),
            Some(2)
        );
    }

    #[test]
    fn playability() {
        let decodable = |id: &str| matches!(id, "h264" | "aac");
        let v = |codecs: &str| Variant::new("x", 1).with_codecs(Some(codecs.to_owned()));
        assert!(is_playable(&v("avc1.4d401f,mp4a.40.2"), &decodable));
        assert!(is_playable(&v("avc1.4d401f,mp4a.40.2,wvtt"), &decodable));
        assert!(!is_playable(&v("hvc1.1.6.L93.B0,mp4a.40.2"), &decodable));
        assert!(!is_playable(&v("avc1.4d401f,ec-3"), &decodable));
        assert!(!is_playable(&v("avc1.4d401f,zzzz"), &decodable));
        assert!(is_playable(&Variant::new("x", 1), &decodable));
        let odd = v("avc1.4d401f").with_video_range(Some(VideoRange::Other("XYZ".into())));
        assert!(!is_playable(&odd, &decodable));
    }

    #[test]
    fn rendition_by_language() {
        let r = |name: &str, lang: Option<&str>, default: bool, auto: bool| {
            Rendition::new(RenditionType::Audio, "a", name)
                .with_language(lang.map(str::to_owned))
                .with_default(default)
                .with_autoselect(auto)
        };
        let group = [
            r("commentary", Some("en"), false, false),
            r("english", Some("en-US"), true, true),
            r("british", Some("en-GB"), false, true),
            r("french", Some("fr"), false, true),
            r("untagged", None, false, false),
        ];
        let pick = |langs: &[&str]| choose_rendition(&group, langs).map(|r| r.name.as_str());
        assert_eq!(pick(&["en-GB"]), Some("british"), "exact tag");
        assert_eq!(pick(&["EN-gb"]), Some("british"), "case-insensitive");
        assert_eq!(pick(&["en"]), Some("commentary"), "exact beats default");
        assert_eq!(
            pick(&["en-AU"]),
            Some("english"),
            "primary subtag: default first"
        );
        assert_eq!(pick(&["de", "fr-CA"]), Some("french"), "second preference");
        assert_eq!(pick(&["de"]), Some("english"), "no match: the default");
        assert_eq!(pick(&[]), Some("english"));
        let no_default = [
            r("a", Some("es"), false, false),
            r("b", Some("it"), false, true),
        ];
        assert_eq!(
            choose_rendition(&no_default, &["de"]).map(|r| r.name.as_str()),
            Some("b"),
            "autoselect before plain"
        );
        let plain = [r("a", None, false, false), r("b", None, false, false)];
        assert_eq!(
            choose_rendition(&plain, &[]).map(|r| r.name.as_str()),
            Some("a")
        );
        assert!(choose_rendition(&[] as &[Rendition], &["en"]).is_none());
    }
}
