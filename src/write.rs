//! A playlist back to text.
//!
//! `Display` on [`MediaPlaylist`], [`MultivariantPlaylist`] and
//! [`Playlist`] writes a playlist that parses back to an equal value.
//! Byte ranges are written with their offset, a key change as the
//! full set of keys, and characters a field may not hold (a double
//! quote or a line break in a quoted-string, a line break in a URI
//! line) are left out.

use std::fmt::{self, Write};
use std::sync::Arc;
use std::time::Duration;

use crate::playlist::*;

/// A quoted-string attribute, minus what it must not contain (§4.2).
struct Quoted<'a>(&'a str);

impl fmt::Display for Quoted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char('"')?;
        for c in self.0.chars().filter(|c| !matches!(c, '"' | '\r' | '\n')) {
            f.write_char(c)?;
        }
        f.write_char('"')
    }
}

/// Text that runs to the end of a line.
struct Line<'a>(&'a str);

impl fmt::Display for Line<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in self.0.chars().filter(|c| !matches!(c, '\r' | '\n')) {
            f.write_char(c)?;
        }
        Ok(())
    }
}

/// Seconds as a decimal-floating-point, exact to the nanosecond.
struct Seconds(Duration);

impl fmt::Display for Seconds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let nanos = format!("{:09}", self.0.subsec_nanos());
        let frac = nanos.trim_end_matches('0');
        write!(f, "{}.{:0<3}", self.0.as_secs(), frac)
    }
}

/// Writes `NAME=value` pairs with the commas between them.
struct Attrs<'a, 'b> {
    f: &'a mut fmt::Formatter<'b>,
    first: bool,
}

impl<'a, 'b> Attrs<'a, 'b> {
    fn new(f: &'a mut fmt::Formatter<'b>, tag: &str) -> Result<Self, fmt::Error> {
        f.write_str(tag)?;
        f.write_char(':')?;
        Ok(Self { f, first: true })
    }

    fn raw(&mut self, name: &str, value: impl fmt::Display) -> fmt::Result {
        if !self.first {
            self.f.write_char(',')?;
        }
        self.first = false;
        write!(self.f, "{name}={value}")
    }

    fn quoted(&mut self, name: &str, value: Option<&str>) -> fmt::Result {
        match value {
            Some(v) => self.raw(name, Quoted(v)),
            None => Ok(()),
        }
    }

    fn opt(&mut self, name: &str, value: Option<impl fmt::Display>) -> fmt::Result {
        match value {
            Some(v) => self.raw(name, v),
            None => Ok(()),
        }
    }

    fn yes(&mut self, name: &str, value: bool) -> fmt::Result {
        if value { self.raw(name, "YES") } else { Ok(()) }
    }

    fn others(&mut self, others: &[(String, String)]) -> fmt::Result {
        for (n, v) in others {
            self.raw(n, Line(v))?;
        }
        Ok(())
    }

    fn end(self) -> fmt::Result {
        self.f.write_char('\n')
    }
}

fn write_key(f: &mut fmt::Formatter<'_>, tag: &str, key: &Key) -> fmt::Result {
    let mut a = Attrs::new(f, tag)?;
    a.raw("METHOD", Line(key.method.as_str()))?;
    a.quoted("URI", key.uri.as_deref())?;
    if let Some(iv) = key.iv {
        a.raw("IV", format_args!("0x{:032X}", u128::from_be_bytes(iv)))?;
    }
    a.quoted("KEYFORMAT", key.keyformat.as_deref())?;
    a.quoted("KEYFORMATVERSIONS", key.keyformatversions.as_deref())?;
    a.end()
}

fn write_start(f: &mut fmt::Formatter<'_>, start: &Start) -> fmt::Result {
    let mut a = Attrs::new(f, "#EXT-X-START")?;
    let t = if start.time_offset.is_finite() {
        start.time_offset
    } else {
        0.0
    };
    a.raw("TIME-OFFSET", t)?;
    a.yes("PRECISE", start.precise)?;
    a.end()
}

fn write_head(f: &mut fmt::Formatter<'_>, version: Option<u64>, independent: bool) -> fmt::Result {
    f.write_str("#EXTM3U\n")?;
    if let Some(v) = version {
        writeln!(f, "#EXT-X-VERSION:{v}")?;
    }
    if independent {
        f.write_str("#EXT-X-INDEPENDENT-SEGMENTS\n")?;
    }
    Ok(())
}

fn hdcp(level: Option<HdcpLevel>) -> Option<&'static str> {
    level.map(|l| match l {
        HdcpLevel::None => "NONE",
        HdcpLevel::Type0 => "TYPE-0",
    })
}

/// A non-negative float as a decimal-floating-point.
fn float(v: f64) -> f64 {
    if v.is_finite() && v >= 0.0 { v } else { 0.0 }
}

impl fmt::Display for MediaPlaylist {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_head(f, self.version, self.independent_segments)?;
        writeln!(
            f,
            "#EXT-X-TARGETDURATION:{}",
            self.target_duration.as_secs()
        )?;
        if self.media_sequence != 0 {
            writeln!(f, "#EXT-X-MEDIA-SEQUENCE:{}", self.media_sequence)?;
        }
        if self.discontinuity_sequence != 0 {
            writeln!(
                f,
                "#EXT-X-DISCONTINUITY-SEQUENCE:{}",
                self.discontinuity_sequence
            )?;
        }
        match self.playlist_type {
            Some(PlaylistType::Event) => f.write_str("#EXT-X-PLAYLIST-TYPE:EVENT\n")?,
            Some(PlaylistType::Vod) => f.write_str("#EXT-X-PLAYLIST-TYPE:VOD\n")?,
            None => {}
        }
        if self.i_frames_only {
            f.write_str("#EXT-X-I-FRAMES-ONLY\n")?;
        }
        if let Some(s) = &self.start {
            write_start(f, s)?;
        }
        for t in &self.unknown_tags {
            writeln!(f, "{}", Line(t))?;
        }
        for d in &self.date_ranges {
            let mut a = Attrs::new(f, "#EXT-X-DATERANGE")?;
            a.quoted("ID", Some(&d.id))?;
            a.quoted("CLASS", d.class.as_deref())?;
            a.raw("START-DATE", Quoted(&d.start_date.to_string()))?;
            if let Some(e) = d.end_date {
                a.raw("END-DATE", Quoted(&e.to_string()))?;
            }
            a.opt("DURATION", d.duration.map(float))?;
            a.opt("PLANNED-DURATION", d.planned_duration.map(float))?;
            a.yes("END-ON-NEXT", d.end_on_next)?;
            a.others(&d.other_attributes)?;
            a.end()?;
        }

        let mut keys: Arc<[Key]> = Arc::from([]);
        let mut map: Option<&Arc<Map>> = None;
        for seg in &self.segments {
            // The map first when it was declared under other keys than
            // the segment's, so each is written under its own.
            let new_map = match (&seg.map, map) {
                (Some(m), Some(cur)) => (!Arc::ptr_eq(m, cur) && **m != **cur).then_some(m),
                (Some(m), None) => Some(m),
                (None, _) => None,
            };
            if let Some(m) = new_map {
                write_keys(f, &mut keys, &m.keys)?;
                let mut a = Attrs::new(f, "#EXT-X-MAP")?;
                a.quoted("URI", Some(&m.uri))?;
                if let Some(r) = m.byte_range {
                    a.raw("BYTERANGE", format_args!("\"{}@{}\"", r.length, r.offset))?;
                }
                a.end()?;
                map = Some(m);
            }
            write_keys(f, &mut keys, &seg.keys)?;
            if seg.discontinuity {
                f.write_str("#EXT-X-DISCONTINUITY\n")?;
            }
            if let Some(t) = seg.program_date_time {
                writeln!(f, "#EXT-X-PROGRAM-DATE-TIME:{t}")?;
            }
            writeln!(
                f,
                "#EXTINF:{},{}",
                Seconds(seg.duration),
                Line(seg.title.as_deref().unwrap_or(""))
            )?;
            if let Some(r) = seg.byte_range {
                writeln!(f, "#EXT-X-BYTERANGE:{}@{}", r.length, r.offset)?;
            }
            writeln!(f, "{}", Line(&seg.uri))?;
        }
        if self.end_list {
            f.write_str("#EXT-X-ENDLIST\n")?;
        }
        Ok(())
    }
}

/// Bring the keys in force from `current` to `wanted`.
fn write_keys(
    f: &mut fmt::Formatter<'_>,
    current: &mut Arc<[Key]>,
    wanted: &Arc<[Key]>,
) -> fmt::Result {
    if Arc::ptr_eq(current, wanted) || **current == **wanted {
        return Ok(());
    }
    // A format that is dropped can only be ended by METHOD=NONE.
    let dropped = current
        .iter()
        .any(|c| !wanted.iter().any(|w| w.keyformat() == c.keyformat()));
    if dropped {
        f.write_str("#EXT-X-KEY:METHOD=NONE\n")?;
    }
    for k in wanted.iter().filter(|k| k.method != KeyMethod::None) {
        write_key(f, "#EXT-X-KEY", k)?;
    }
    *current = wanted.clone();
    Ok(())
}

impl fmt::Display for MultivariantPlaylist {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_head(f, self.version, self.independent_segments)?;
        if let Some(s) = &self.start {
            write_start(f, s)?;
        }
        for t in &self.unknown_tags {
            writeln!(f, "{}", Line(t))?;
        }
        for d in &self.session_data {
            let mut a = Attrs::new(f, "#EXT-X-SESSION-DATA")?;
            a.quoted("DATA-ID", Some(&d.data_id))?;
            a.quoted("VALUE", d.value.as_deref())?;
            a.quoted("URI", d.uri.as_deref())?;
            a.quoted("LANGUAGE", d.language.as_deref())?;
            a.end()?;
        }
        for k in &self.session_keys {
            write_key(f, "#EXT-X-SESSION-KEY", k)?;
        }
        for r in &self.renditions {
            let mut a = Attrs::new(f, "#EXT-X-MEDIA")?;
            a.raw("TYPE", r.media_type.as_str())?;
            a.quoted("GROUP-ID", Some(&r.group_id))?;
            a.quoted("NAME", Some(&r.name))?;
            a.quoted("LANGUAGE", r.language.as_deref())?;
            a.quoted("ASSOC-LANGUAGE", r.assoc_language.as_deref())?;
            a.yes("DEFAULT", r.default)?;
            a.yes("AUTOSELECT", r.autoselect)?;
            a.yes("FORCED", r.forced)?;
            a.quoted("INSTREAM-ID", r.instream_id.as_deref())?;
            a.quoted("CHARACTERISTICS", r.characteristics.as_deref())?;
            a.quoted("CHANNELS", r.channels.as_deref())?;
            a.quoted("URI", r.uri.as_deref())?;
            a.others(&r.other_attributes)?;
            a.end()?;
        }
        for v in &self.variants {
            let mut a = Attrs::new(f, "#EXT-X-STREAM-INF")?;
            a.raw("BANDWIDTH", v.bandwidth)?;
            a.opt("AVERAGE-BANDWIDTH", v.average_bandwidth)?;
            a.quoted("CODECS", v.codecs.as_deref())?;
            if let Some(r) = v.resolution {
                a.raw("RESOLUTION", format_args!("{}x{}", r.width, r.height))?;
            }
            a.opt("FRAME-RATE", v.frame_rate.map(float))?;
            a.opt("HDCP-LEVEL", hdcp(v.hdcp_level))?;
            a.opt(
                "VIDEO-RANGE",
                v.video_range.as_ref().map(|r| Line(r.as_str())),
            )?;
            a.quoted("AUDIO", v.audio.as_deref())?;
            a.quoted("VIDEO", v.video.as_deref())?;
            a.quoted("SUBTITLES", v.subtitles.as_deref())?;
            match &v.closed_captions {
                Some(ClosedCaptions::None) => a.raw("CLOSED-CAPTIONS", "NONE")?,
                Some(ClosedCaptions::Group(g)) => a.quoted("CLOSED-CAPTIONS", Some(g))?,
                None => {}
            }
            a.others(&v.other_attributes)?;
            a.end()?;
            writeln!(f, "{}", Line(&v.uri))?;
        }
        for v in &self.i_frame_variants {
            let mut a = Attrs::new(f, "#EXT-X-I-FRAME-STREAM-INF")?;
            a.raw("BANDWIDTH", v.bandwidth)?;
            a.opt("AVERAGE-BANDWIDTH", v.average_bandwidth)?;
            a.quoted("CODECS", v.codecs.as_deref())?;
            if let Some(r) = v.resolution {
                a.raw("RESOLUTION", format_args!("{}x{}", r.width, r.height))?;
            }
            a.opt("HDCP-LEVEL", hdcp(v.hdcp_level))?;
            a.opt(
                "VIDEO-RANGE",
                v.video_range.as_ref().map(|r| Line(r.as_str())),
            )?;
            a.quoted("VIDEO", v.video.as_deref())?;
            a.quoted("URI", Some(&v.uri))?;
            a.others(&v.other_attributes)?;
            a.end()?;
        }
        Ok(())
    }
}

impl fmt::Display for Playlist {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Playlist::Media(m) => m.fmt(f),
            Playlist::Multivariant(m) => m.fmt(f),
        }
    }
}
