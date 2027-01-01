//! RFC 8216 §3.5. Keep the original identifier, timing line, cue
//! settings and text together. Markup belongs to the subtitle decoder.

use oxideav_core::{CodecId, CodecParameters, Packet, StreamInfo};
use std::collections::BTreeMap;

use crate::{HlsError, packed::TIME_BASE};

type Result<T> = std::result::Result<T, HlsError>;
const WRAP: i64 = 1 << 33;

pub(crate) fn stream() -> StreamInfo {
    StreamInfo {
        index: 0,
        time_base: TIME_BASE,
        duration: None,
        start_time: None,
        params: CodecParameters::subtitle(CodecId::new("webvtt")),
    }
}

pub(crate) fn signature(bytes: &[u8]) -> bool {
    bytes
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(bytes)
        .starts_with(b"WEBVTT")
}

// WebVTT timestamps have millisecond precision. Convert directly to
// MPEG clock ticks to preserve non-millisecond X-TIMESTAMP-MAP origins.
fn ticks(text: &str) -> Option<i64> {
    fn number(s: &str) -> Option<i64> {
        s.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| s.parse().ok())
            .flatten()
    }
    let (hms, ms) = text.split_once('.')?;
    let (hm, s) = hms.rsplit_once(':')?;
    let (h, m) = match hm.split_once(':') {
        None => (0, hm),
        Some((h, m)) if h.len() >= 2 => (number(h)?, m),
        _ => return None,
    };
    if m.len() != 2 || s.len() != 2 || ms.len() != 3 {
        return None;
    }
    let (m, s, ms) = (number(m)?, number(s)?, number(ms)?);
    if m >= 60 || s >= 60 {
        return None;
    }
    h.checked_mul(3600)?
        .checked_add(m * 60 + s)?
        .checked_mul(1000)?
        .checked_add(ms)?
        .checked_mul(90)
}

/// Presentation timestamp corresponding to local zero, before wrap correction.
fn header(block: &str) -> Result<i64> {
    let mut lines = block.lines();
    let valid = lines
        .next()
        .and_then(|line| line.strip_prefix("WEBVTT"))
        .is_some_and(|tail| tail.is_empty() || tail.starts_with([' ', '\t']));
    if !valid {
        return Err(HlsError::InvalidPlaylist("invalid WebVTT signature"));
    }
    let mut offset = None;
    let bad = || HlsError::InvalidPlaylist("invalid WebVTT X-TIMESTAMP-MAP");
    for line in lines {
        let Some(map) = line.strip_prefix("X-TIMESTAMP-MAP=") else {
            continue;
        };
        if offset.is_some() {
            return Err(bad());
        }
        let (mut local, mut mpeg) = (None, None);
        for part in map.split(',') {
            let (name, value) = part.trim().split_once(':').ok_or_else(bad)?;
            match name {
                "LOCAL" if local.is_none() => local = Some(ticks(value).ok_or_else(bad)?),
                "MPEGTS" if mpeg.is_none() => {
                    mpeg = Some(
                        value
                            .parse::<i64>()
                            .ok()
                            .filter(|t| (0..WRAP).contains(t))
                            .ok_or_else(bad)?,
                    )
                }
                _ => return Err(bad()),
            }
        }
        offset = Some(mpeg.ok_or_else(bad)? - local.ok_or_else(bad)?);
    }
    Ok(offset.unwrap_or(0))
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Cue {
    pts: i64,
    duration: i64,
    id: String,
    settings: String,
    body: String,
}

fn cue(block: &str, offset: i64, expected: Option<i64>) -> Option<Cue> {
    let (first, rest) = block.split_once('\n').unwrap_or((block, ""));
    if matches!(first, "STYLE" | "REGION" | "NOTE")
        || first.starts_with("NOTE ")
        || first.starts_with("NOTE\t")
    {
        return None;
    }
    let (id, content) = if first.contains("-->") {
        ("", block)
    } else {
        (first, rest)
    };
    let (line, body) = content.split_once('\n').unwrap_or((content, ""));
    let (before, after) = line.split_once("-->")?;
    let start = ticks(before.trim())?;
    let after = after.trim();
    let (end, settings) = after.split_once([' ', '\t']).unwrap_or((after, ""));
    let duration = ticks(end)?.checked_sub(start)?;
    if duration <= 0 {
        return None;
    }
    let mut pts = offset.checked_add(start)?;
    // The local anchor can lie outside the segment. Unwrap the cue's
    // mapped time, not the anchor, against the current playlist clock.
    if let Some(t) = expected {
        let diff =
            (i128::from(pts) - i128::from(t) + i128::from(WRAP / 2)).rem_euclid(i128::from(WRAP));
        pts = t.checked_add(diff as i64 - WRAP / 2)?;
    }
    Some(Cue {
        pts,
        duration,
        id: id.to_owned(),
        settings: settings.trim().to_owned(),
        body: body.to_owned(),
    })
}

#[derive(Default)]
pub(crate) struct Reader {
    /// A separate EXT-X-MAP header applies until replaced or removed.
    init: Option<i64>,
    /// Only the immediately preceding segment can overlap this one.
    /// Counts keep two genuinely identical cues in one segment distinct.
    previous: BTreeMap<Cue, usize>,
}

fn text(bytes: &[u8]) -> Result<String> {
    let raw =
        std::str::from_utf8(bytes).map_err(|_| HlsError::InvalidPlaylist("WebVTT is not UTF-8"))?;
    Ok(raw
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

impl Reader {
    pub(crate) fn read(
        &mut self,
        init: Option<&[u8]>,
        has_map: bool,
        bytes: &[u8],
        expected: Option<i64>,
        discontinuity: bool,
    ) -> Result<(i64, Vec<Packet>)> {
        if let Some(init) = init {
            let init = text(init)?;
            self.init = Some(header(init.split("\n\n").next().unwrap_or_default())?);
        } else if !has_map {
            self.init = None;
        }
        let text = text(bytes)?;
        let (offset, body) = if signature(bytes) {
            let (head, body) = text.split_once("\n\n").unwrap_or((&text, ""));
            (header(head)?, body)
        } else {
            (
                self.init
                    .ok_or(HlsError::InvalidPlaylist("missing WebVTT header"))?,
                text.as_str(),
            )
        };
        if discontinuity {
            self.previous.clear();
        }
        let mut current = BTreeMap::new();
        let mut packets = Vec::new();
        for block in body.split("\n\n") {
            let block = block.trim_matches('\n');
            let Some(key) = cue(block, offset, expected) else {
                continue;
            };
            // A cue spanning a boundary is repeated with its full time
            // range. Match by presentation time even if the local map changed.
            let previous = self.previous.get(&key).copied().unwrap_or(0);
            let (pts, duration) = (key.pts, key.duration);
            let count = current.entry(key).or_insert(0usize);
            *count += 1;
            if previous < *count {
                packets.push(
                    Packet::new(0, TIME_BASE, block.as_bytes().to_vec())
                        .with_pts(pts)
                        .with_dts(pts)
                        .with_duration(duration)
                        .with_keyframe(true),
                );
            }
        }
        self.previous = current;
        packets.sort_by_key(|p| p.pts);
        Ok((offset, packets))
    }
}
