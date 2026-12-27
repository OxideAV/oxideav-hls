//! Playlists that were redirected: what is inside them is resolved
//! against the place they were found, not the place they were asked
//! for.
#![cfg(feature = "registry")]

mod common;

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

use common::*;
use oxideav_core::RuntimeContext;
use oxideav_hls::{ByteRange, Fetch, HlsDemuxer, HlsOptions};

/// A fetcher that follows redirects: `moved` maps a URI to the one
/// that answers for it.
struct Redirecting {
    inner: Box<dyn Fetch>,
    moved: HashMap<String, String>,
}

impl Fetch for Redirecting {
    fn fetch(&mut self, uri: &str, range: Option<ByteRange>) -> oxideav_core::Result<Vec<u8>> {
        self.fetch_located(uri, range).map(|(bytes, _)| bytes)
    }

    fn fetch_located(
        &mut self,
        uri: &str,
        range: Option<ByteRange>,
    ) -> oxideav_core::Result<(Vec<u8>, Option<String>)> {
        match self.moved.get(uri) {
            Some(target) => Ok((self.inner.fetch(target, range)?, Some(target.clone()))),
            None => Ok((self.inner.fetch(uri, range)?, None)),
        }
    }
}

const FRONT: &str = "https://front.test/play/master.m3u8";

/// The fixture ladder, with the audio rendition living somewhere else
/// than its playlist is asked for.
fn moved_store() -> (Store, HashMap<String, String>) {
    let store = Store::with_fixtures();
    for name in [
        "audio.m3u8",
        "init_audio.mp4",
        "audio_0.m4s",
        "audio_1.m4s",
        "audio_2.m4s",
        "audio_3.m4s",
        "audio_4.m4s",
    ] {
        store.put(
            &format!("{BASE}moved/{name}"),
            fixture(&format!("fmp4/{name}")),
        );
        if name != "audio.m3u8" {
            store.remove(&format!("{BASE}fmp4/{name}"));
        }
    }
    let moved = HashMap::from([
        (FRONT.to_owned(), format!("{BASE}fmp4/master.m3u8")),
        (
            format!("{BASE}fmp4/audio.m3u8"),
            format!("{BASE}moved/audio.m3u8"),
        ),
    ]);
    (store, moved)
}

fn fetcher(store: &Store, moved: &HashMap<String, String>) -> Redirecting {
    Redirecting {
        inner: Box::new(store.fetcher()),
        moved: moved.clone(),
    }
}

#[test]
fn relative_uris_follow_the_playlist_that_was_redirected() {
    let want = drain(&mut open(&Store::with_fixtures(), "fmp4/master.m3u8"));
    let (store, moved) = moved_store();
    let mut hls = HlsDemuxer::open(FRONT, fetcher(&store, &moved), HlsOptions::new()).unwrap();
    assert_eq!(drain(&mut hls), want);
    let asked = store.requested();
    // The variants are next to the Multivariant Playlist that
    // answered, the audio segments next to the audio playlist that
    // answered; nothing was asked of the front host but the first
    // playlist.
    assert!(asked.contains(&"fmp4/high.m3u8".to_owned()), "{asked:?}");
    assert!(
        asked.contains(&"moved/init_audio.mp4".to_owned()),
        "{asked:?}"
    );
    assert!(asked.contains(&"moved/audio_4.m4s".to_owned()), "{asked:?}");
    assert!(!asked.iter().any(|u| u.contains("front.test")), "{asked:?}");
}

/// One test: the installed fetcher is process-wide.
#[test]
fn a_source_driver_notes_where_the_playlist_was_found() {
    let want = drain(&mut open(&Store::with_fixtures(), "fmp4/master.m3u8"));
    let (store, moved) = moved_store();
    let mut ctx = RuntimeContext::new();
    oxideav_hls::register(&mut ctx);
    let (factory_store, factory_moved) = (store.clone(), moved.clone());
    oxideav_hls::set_default_fetch(Some(Arc::new(move || {
        Box::new(fetcher(&factory_store, &factory_moved)) as Box<dyn Fetch>
    })));
    let playlist = store.get(&format!("{BASE}fmp4/master.m3u8"));
    let open = |ctx: &RuntimeContext| {
        ctx.containers
            .open_demuxer("hls", Box::new(Cursor::new(playlist.clone())), &ctx.codecs)
    };

    // What a driver does when it has followed a redirect; the open
    // that comes next on the thread needs no scope around it.
    oxideav_hls::note_opened_uri(FRONT, &format!("{BASE}fmp4/master.m3u8"));
    let mut demuxer = open(&ctx).unwrap();
    assert_eq!(drain(&mut *demuxer), want);
    // The note was for that open only.
    assert!(open(&ctx).is_err());

    // Under a scope naming the URI asked for, the note says where the
    // relative URIs lead.
    oxideav_hls::note_opened_uri(FRONT, &format!("{BASE}fmp4/master.m3u8"));
    let mut demuxer = oxideav_hls::with_playlist_uri(FRONT, || open(&ctx)).unwrap();
    assert_eq!(drain(&mut *demuxer), want);
    // Without it they lead to the front host, where nothing is.
    assert!(oxideav_hls::with_playlist_uri(FRONT, || open(&ctx)).is_err());
    oxideav_hls::set_default_fetch(None);
}
