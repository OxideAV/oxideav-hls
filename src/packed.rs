//! Packed Audio segments (RFC 8216 §3.4): audio frames with minimal
//! framing — ADTS AAC, MPEG audio, AC-3, Enhanced AC-3 — behind an ID3
//! tag that carries the timestamp of the first sample.

use oxideav_core::{CodecId, CodecParameters, Packet, StreamInfo, TimeBase};
use oxideav_mpegts::{AudioFrame, AudioFrameInfo, AudioFrameKind, AudioFrameSplitter, AudioSyntax};

/// "The ID3 PRIV owner identifier MUST be …" (§3.4).
const TIMESTAMP_OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp";
/// The time base of the timestamp: an MPEG-2 PES timestamp.
pub(crate) const TIME_BASE: TimeBase = TimeBase::new(1, 90_000);

/// A 32-bit synchsafe integer: four bytes of seven bits (ID3v2.4.0
/// structure §6.2).
fn synchsafe(b: &[u8]) -> usize {
    b.iter()
        .take(4)
        .fold(0usize, |v, &x| v << 7 | usize::from(x & 0x7F))
}

fn be32(b: &[u8]) -> usize {
    b.iter()
        .take(4)
        .fold(0usize, |v, &x| v << 8 | usize::from(x))
}

/// The timestamp in one tag's frames, if it has the PRIV frame of
/// §3.4. `body` is the tag without its header.
fn timestamp_in(body: &[u8], major: u8, flags: u8) -> Option<u64> {
    // Unsynchronised tags (flag a) would need their bytes restored
    // first; segment timestamps are not written that way.
    if !(3..=4).contains(&major) || flags & 0x80 != 0 {
        return None;
    }
    let mut at = 0usize;
    if flags & 0x40 != 0 {
        // The extended header: its size counts itself in v2.4 and
        // does not in v2.3.
        let size = body.get(..4)?;
        at = if major == 4 {
            synchsafe(size)
        } else {
            4 + be32(size)
        };
    }
    // Frames: a four-character id, a size, two flag bytes.
    while let Some(header) = body.get(at..at + 10) {
        if header[0] == 0 {
            break; // padding
        }
        let size = if major == 4 {
            synchsafe(&header[4..8])
        } else {
            be32(&header[4..8])
        };
        let data = body.get(at + 10..(at + 10).checked_add(size)?)?;
        if &header[..4] == b"PRIV" {
            // Owner identifier, $00, the private data.
            let split = data.iter().position(|&b| b == 0)?;
            if &data[..split] == TIMESTAMP_OWNER
                && let Some(value) = data.get(split + 1..split + 9)
            {
                // "a 33-bit MPEG-2 Program Elementary Stream timestamp
                // expressed as a big-endian eight-octet number"
                let v = value.iter().fold(0u64, |v, &x| v << 8 | u64::from(x));
                return Some(v & ((1 << 33) - 1));
            }
        }
        at += 10 + size;
    }
    None
}

/// The ID3v2 tags a segment starts with: the timestamp they carry and
/// where the audio begins.
pub(crate) fn leading_tags(bytes: &[u8]) -> (Option<u64>, usize) {
    let mut at = 0usize;
    let mut timestamp = None;
    // "$49 44 33 yy yy xx zz zz zz zz": yy below $FF, zz below $80.
    while let Some(h) = bytes.get(at..at + 10) {
        if &h[..3] != b"ID3" || h[3] == 0xFF || h[4] == 0xFF || h[6..10].iter().any(|b| *b >= 0x80)
        {
            break;
        }
        let (major, flags) = (h[3], h[5]);
        let size = synchsafe(&h[6..10]);
        let footer = if major >= 4 && flags & 0x10 != 0 {
            10
        } else {
            0
        };
        let body_end = at + 10 + size;
        if let Some(body) = bytes.get(at + 10..body_end) {
            timestamp = timestamp.or_else(|| timestamp_in(body, major, flags));
        }
        at = (body_end + footer).min(bytes.len());
        if at >= bytes.len() {
            break;
        }
    }
    (timestamp, at)
}

/// The framing of the audio at the head of `audio`.
fn syntax_of(audio: &[u8]) -> Option<AudioSyntax> {
    [
        AudioSyntax::Ac3,
        AudioSyntax::AacAdts,
        AudioSyntax::MpegAudio,
    ]
    .into_iter()
    .find(|s| s.parse(audio).is_some())
}

/// `true` when `bytes` begin like a Packed Audio segment: an ID3 tag,
/// or a frame of one of the packed formats.
pub(crate) fn looks_packed(bytes: &[u8]) -> bool {
    let (_, audio) = leading_tags(bytes);
    audio > 0 || syntax_of(bytes).is_some()
}

fn codec_id(kind: AudioFrameKind) -> &'static str {
    match kind {
        AudioFrameKind::Ac3 => "ac3",
        AudioFrameKind::Eac3 => "eac3",
        AudioFrameKind::MpegLayer1 => "mp1",
        AudioFrameKind::MpegLayer2 => "mp2",
        AudioFrameKind::MpegLayer3 => "mp3",
        _ => "aac",
    }
}

fn stream_of(info: &AudioFrameInfo) -> StreamInfo {
    let mut params = CodecParameters::audio(CodecId::new(codec_id(info.kind)));
    params.sample_rate = (info.sample_rate != 0).then_some(info.sample_rate);
    params.channels = (info.channels != 0).then_some(info.channels);
    params.bit_rate = info.bit_rate.map(u64::from);
    StreamInfo {
        index: 0,
        time_base: TIME_BASE,
        duration: None,
        start_time: None,
        params,
    }
}

/// A Packed Audio segment taken apart.
pub(crate) struct Packed {
    /// The one stream of the segment; `None` when no frame was found.
    pub stream: Option<StreamInfo>,
    /// Its frames, one per packet, timed from `first_timestamp`.
    pub packets: Vec<Packet>,
    /// The timestamp of the ID3 tag, if the segment has one.
    pub tagged: Option<u64>,
}

/// Split a segment into its frames. `fallback` is the time of the
/// first sample when the segment does not say (a client "SHOULD NOT
/// play" such a segment; one that follows from its neighbours is
/// played all the same).
pub(crate) fn split(bytes: &[u8], fallback: i64) -> Packed {
    let (tagged, start) = leading_tags(bytes);
    let audio = &bytes[start..];
    let Some(syntax) = syntax_of(audio) else {
        return Packed {
            stream: None,
            packets: Vec::new(),
            tagged,
        };
    };
    let first = tagged.map_or(fallback, |t| t as i64);
    let mut splitter = AudioFrameSplitter::new(syntax);
    let mut frames: Vec<AudioFrame> = splitter.push(audio, Some(first));
    frames.extend(splitter.flush());
    let stream = frames.first().map(|f| stream_of(&f.info));
    let packets = frames
        .into_iter()
        .map(|f| {
            let mut p = Packet::new(0, TIME_BASE, f.data)
                .with_duration(i64::from(f.info.duration_90k()))
                .with_keyframe(true);
            p.pts = f.pts;
            p.dts = f.pts;
            p
        })
        .collect();
    Packed {
        stream,
        packets,
        tagged,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An ID3v2.4 tag holding the timestamp frame of §3.4 and, around
    /// it, whatever else is asked for.
    fn tag(timestamp: u64, extended: bool, before: &[u8], padding: usize) -> Vec<u8> {
        let mut frames = before.to_vec();
        let mut data = TIMESTAMP_OWNER.to_vec();
        data.push(0);
        data.extend_from_slice(&timestamp.to_be_bytes());
        frames.extend_from_slice(b"PRIV");
        frames.extend_from_slice(&[0, 0, 0, data.len() as u8, 0, 0]);
        frames.extend_from_slice(&data);
        frames.extend(std::iter::repeat_n(0u8, padding));
        let mut body = Vec::new();
        if extended {
            body.extend_from_slice(&[0, 0, 0, 6, 1, 0]);
        }
        body.extend_from_slice(&frames);
        let mut out = b"ID3\x04\x00".to_vec();
        out.push(if extended { 0x40 } else { 0 });
        let n = body.len();
        out.extend_from_slice(&[
            (n >> 21) as u8 & 0x7F,
            (n >> 14) as u8 & 0x7F,
            (n >> 7) as u8 & 0x7F,
            n as u8 & 0x7F,
        ]);
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn timestamp_tag_forms() {
        let t = 0x1_2345_6789u64;
        let plain = tag(t, false, b"", 0);
        assert_eq!(leading_tags(&plain), (Some(t), plain.len()));
        // An extended header, another frame first, and padding.
        let other = b"TIT2\x00\x00\x00\x03\x00\x00\x00hi";
        let rich = tag(t, true, other, 300);
        assert_eq!(leading_tags(&rich), (Some(t), rich.len()));
        // The upper 31 bits are not part of the timestamp.
        let high = tag(t | 0xFFFF_FFFE_0000_0000, false, b"", 0);
        assert_eq!(leading_tags(&high).0, Some(t));
        // Two tags: the first timestamp, and the audio after both.
        let mut two = tag(t, false, b"", 0);
        two.extend(tag(5, false, b"", 0));
        two.extend_from_slice(&[0xFF, 0xF1]);
        assert_eq!(leading_tags(&two), (Some(t), two.len() - 2));
        // A tag without the frame, a foreign owner, a short payload.
        let mut none = b"ID3\x04\x00\x00\x00\x00\x00\x0d".to_vec();
        none.extend_from_slice(b"TIT2\x00\x00\x00\x03\x00\x00\x00hi");
        assert_eq!(leading_tags(&none), (None, none.len()));
        let foreign = [
            &b"ID3\x04\x00\x00\x00\x00\x00\x14PRIV\x00\x00\x00\x0a\x00\x00x\x00"[..],
            &[1u8; 8],
        ]
        .concat();
        assert_eq!(leading_tags(&foreign), (None, foreign.len()));
        // ID3v2.3: plain 32-bit frame sizes.
        let mut v3 = plain.clone();
        v3[3] = 3;
        assert_eq!(leading_tags(&v3), (Some(t), v3.len()));
        // Not a tag at all.
        assert_eq!(leading_tags(b"\xFF\xF1\x50\x80"), (None, 0));
        assert_eq!(leading_tags(b"ID3"), (None, 0));
        assert_eq!(leading_tags(b""), (None, 0));
    }

    #[test]
    fn hostile_tags_do_not_overrun() {
        // A tag that claims more than there is.
        let mut cut = tag(7, false, b"", 0);
        cut.truncate(cut.len() - 4);
        let (t, at) = leading_tags(&cut);
        assert_eq!((t, at), (None, cut.len()));
        // A frame that claims more than its tag.
        let mut lying = tag(7, false, b"", 0);
        lying[10 + 7] = 0x7F;
        assert_eq!(leading_tags(&lying).0, None);
        // Sizes at the top of their range.
        let huge = b"ID3\x04\x00\x40\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7fPRIV\x7f\x7f\x7f\x7f";
        assert_eq!(leading_tags(huge), (None, huge.len()));
        let v3 = b"ID3\x03\x00\x40\x00\x00\x00\x10\xff\xff\xff\xffPRIV\xff\xff\xff\xff\x00\x00";
        let _ = leading_tags(v3);
        // Every prefix of a good tag.
        let good = tag(9, true, b"", 5);
        for n in 0..good.len() {
            let _ = leading_tags(&good[..n]);
            let _ = split(&good[..n], 0);
        }
    }

    #[test]
    fn a_segment_without_audio_has_no_stream() {
        let only_tag = tag(1, false, b"", 0);
        let p = split(&only_tag, 0);
        assert!(p.stream.is_none() && p.packets.is_empty());
        assert_eq!(p.tagged, Some(1));
        assert!(looks_packed(&only_tag));
        assert!(!looks_packed(b"WEBVTT\n"));
        assert!(!looks_packed(&[0x47, 0x40, 0x11, 0x10]));
    }
}
