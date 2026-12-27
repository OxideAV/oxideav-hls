#![no_main]

//! Fuzz harness for the playlist model: everything that takes text
//! from the network.
//!
//! The contracts under test:
//!
//! 1. `Playlist::parse_with` never panics, strict or lenient, whatever
//!    the bytes, and under small limits as well as the defaults.
//! 2. A playlist that parses is written back as text that parses to an
//!    equal playlist (`Display` is an inverse of the parser).
//! 3. The helpers of a parsed playlist (`duration`, `segment_at`,
//!    `program_date_time`, `start_position`, `live_start_index`, key
//!    and IV selection, `CODECS` naming) never panic on what the
//!    parser let through.
//! 4. `uri::resolve` never panics; the first line of the input is the
//!    base and every URI of the playlist is resolved against it.
//! 5. `AttributeList::parse` / `parse_lenient`, every typed value
//!    reader, and `DateTime::parse` never panic on a raw line.

use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use oxideav_hls::attr::AttributeList;
use oxideav_hls::{DateTime, ParseOptions, Playlist, uri};

fn exercise(p: &Playlist, base: &str) {
    match p {
        Playlist::Media(m) => {
            let total = m.duration();
            let _ = m.start_times();
            let _ = m.start_position();
            let _ = m.live_start_index();
            let _ = m.is_live();
            let _ = m.segment_at(total / 2);
            let _ = m.segment_at(Duration::MAX);
            for (i, s) in m.segments.iter().enumerate().take(64) {
                let _ = m.program_date_time(i);
                let _ = m.index_of_sequence(s.media_sequence);
                let _ = s.resolved_uri(base);
                if let Some(k) = s.key() {
                    let _ = k.iv_for(s.media_sequence);
                    let _ = k.resolved_uri(base);
                    let _ = k.keyformat();
                }
                if let Some(map) = &s.map {
                    let _ = map.resolved_uri(base);
                }
            }
        }
        Playlist::Multivariant(mv) => {
            for v in mv.variants.iter().take(64) {
                let _ = v.codecs();
                let _ = v.resolved_uri(base);
                let _ = mv.audio_renditions(v).count();
                let _ = mv.subtitle_renditions(v).count();
            }
            for v in mv.i_frame_variants.iter().take(64) {
                let _ = v.codecs();
                let _ = v.resolved_uri(base);
            }
            for r in mv.renditions.iter().take(64) {
                let _ = r.channel_count();
                let _ = r.resolved_uri(base);
            }
            let all: Vec<usize> = (0..mv.variants.len()).collect();
            let sel = oxideav_hls::select::VariantSelector::new();
            let _ = sel.choose(mv, &all, Some(1_000_000), None);
            let _ = oxideav_hls::select::playable_variants(mv, &|id| id.len() % 2 == 0);
            let _ = oxideav_hls::select::choose_rendition(&mv.renditions, &["en", "fr-CA"]);
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let tight = ParseOptions::new()
        .with_max_segments(8)
        .with_max_variants(4)
        .with_max_renditions(4)
        .with_max_attributes(6)
        .with_max_unknown_tags(2)
        .with_max_line_len(96);
    let base = std::str::from_utf8(data)
        .ok()
        .and_then(|s| s.lines().next())
        .unwrap_or("");

    for options in [
        ParseOptions::new(),
        ParseOptions::lenient(),
        tight.clone(),
        tight.with_lenient(true),
    ] {
        let Ok(parsed) = Playlist::parse_with(data, &options) else {
            continue;
        };
        exercise(&parsed, base);
        exercise(&parsed, "https://example.com/a/b/playlist.m3u8?x=1");
        // Written back, it is a strict playlist equal to what was read.
        let text = parsed.to_string();
        let again = Playlist::parse(&text);
        // An empty Multivariant Playlist has no line that says which
        // kind it is: the only value the text cannot carry.
        let empty_multivariant = matches!(&parsed, Playlist::Multivariant(m)
            if m.variants.is_empty() && m.i_frame_variants.is_empty()
                && m.renditions.is_empty() && m.session_data.is_empty()
                && m.session_keys.is_empty());
        if !empty_multivariant && !options.lenient {
            let again = again.expect("written playlist parses");
            assert_eq!(again, parsed, "reading back gives the same playlist");
            assert_eq!(again.to_string(), text, "writing is stable");
        }
    }

    if let Ok(text) = std::str::from_utf8(data) {
        for line in text.lines().take(64) {
            for list in [
                AttributeList::parse(line, 32),
                AttributeList::parse_lenient(line, 32),
            ]
            .into_iter()
            .flatten()
            {
                for (_, v) in list.iter() {
                    let _ = v.decimal_integer();
                    let _ = v.decimal_float();
                    let _ = v.signed_decimal_float();
                    let _ = v.hex_sequence();
                    let _ = v.hex_u128();
                    let _ = v.resolution();
                }
            }
            if let Some(t) = DateTime::parse(line) {
                let s = t.to_string();
                assert_eq!(DateTime::parse(&s), Some(t), "{s}");
            }
            let _ = oxideav_hls::__fuzz::parse_seconds(line);
            let _ = oxideav_hls::__fuzz::parse_decimal_float(line);
            let _ = oxideav_hls::__fuzz::parse_decimal_integer(line);
            let _ = uri::resolve(base, line);
            let _ = uri::resolve(line, base);
            let _ = oxideav_hls::codecs::parse_codecs(line);
        }
    }
});
