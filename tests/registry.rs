//! Through `oxideav-core`'s registries: probing an `.m3u8`, opening it
//! as the `hls` container, fetching through a `SourceRegistry`.
#![cfg(feature = "registry")]

mod common;

use std::io::Cursor;
use std::sync::Arc;

use common::*;
use oxideav_core::{Error, RuntimeContext, SourceRegistry};
use oxideav_hls::select::VariantSelector;
use oxideav_hls::{Fetch, HlsDemuxer, HlsOptions, RegistryFetch};

fn context() -> RuntimeContext {
    let mut ctx = RuntimeContext::new();
    oxideav_hls::register(&mut ctx);
    ctx
}

/// One test, because the installed fetcher is process-wide.
#[test]
fn opens_through_the_container_registry() {
    let ctx = context();
    let store = Store::with_fixtures();
    let uri = format!("{BASE}fmp4/master.m3u8");
    let playlist = store.get(&uri);

    // Probed by content, with or without the extension.
    let mut input = Cursor::new(playlist.clone());
    assert_eq!(
        ctx.containers
            .probe_input(&mut input, Some("m3u8"))
            .unwrap(),
        "hls"
    );
    assert_eq!(ctx.containers.probe_input(&mut input, None).unwrap(), "hls");
    assert_eq!(ctx.containers.container_for_extension("m3u8"), Some("hls"));

    // With a fetcher installed and the playlist's URI announced, the
    // registry's own call opens it.
    let fetcher_store = store.clone();
    oxideav_hls::set_default_fetch(Some(Arc::new(move || {
        Box::new(fetcher_store.fetcher()) as Box<dyn Fetch>
    })));
    let mut demuxer = oxideav_hls::with_playlist_uri(&uri, || {
        ctx.containers
            .open_demuxer("hls", Box::new(Cursor::new(playlist.clone())), &ctx.codecs)
    })
    .unwrap();
    assert_eq!(demuxer.format_name(), "hls");
    assert_eq!(demuxer.streams().len(), 2);
    assert_eq!(demuxer.duration_micros(), Some(4_000_000));
    let got = drain(&mut *demuxer);
    let want = drain(&mut open(&store, "fmp4/master.m3u8"));
    assert_eq!(got, want);
    let video_tb = demuxer.streams()[0].time_base;
    let landed = demuxer
        .seek_to(
            0,
            of_stream(&want, 0)[0].pts.unwrap() + video_tb.ticks_of(1.2),
        )
        .unwrap();
    assert_eq!(landed, of_stream(&want, 0)[5].pts.unwrap());

    // Options for demuxers opened this way are set process-wide too.
    oxideav_hls::set_default_options(Some(
        HlsOptions::new().with_selector(VariantSelector::new().with_manual(Some(0))),
    ));
    let demuxer = oxideav_hls::with_playlist_uri(&uri, || {
        ctx.containers
            .open_demuxer("hls", Box::new(Cursor::new(playlist.clone())), &ctx.codecs)
    })
    .unwrap();
    assert_eq!(
        demuxer.streams()[0].params.width,
        Some(64),
        "the lower variant"
    );
    assert_eq!(
        demuxer.streams()[0].duration,
        Some(40_960),
        "4 s in 1/10240 s"
    );
    oxideav_hls::set_default_options(None);

    // Without the URI the relative references cannot be resolved, and
    // the error says so.
    let e = ctx
        .containers
        .open_demuxer("hls", Box::new(Cursor::new(playlist.clone())), &ctx.codecs)
        .err()
        .unwrap();
    assert!(
        matches!(&e, Error::InvalidData(m) if m.contains("no base URI")),
        "{e}"
    );
    // A playlist of absolute URIs needs none.
    let absolute = text("ts/media.m3u8").replace("\ns", &format!("\n{BASE}ts/s"));
    let mut demuxer = ctx
        .containers
        .open_demuxer(
            "hls",
            Box::new(Cursor::new(absolute.into_bytes())),
            &ctx.codecs,
        )
        .unwrap();
    assert_eq!(
        drain(&mut *demuxer).len(),
        ts_packets(concat(&["ts/s0.ts", "ts/s1.ts", "ts/s2.ts", "ts/s3.ts"])).len()
    );

    // Not a playlist: an error of the right kind, not a panic.
    let e = ctx
        .containers
        .open_demuxer(
            "hls",
            Box::new(Cursor::new(b"\x00\x01\x02".to_vec())),
            &ctx.codecs,
        )
        .err()
        .unwrap();
    assert!(matches!(e, Error::InvalidData(_)), "{e}");

    // With the fetcher removed, the drivers bundled in oxideav-source
    // serve a playlist on disk next to its segments.
    oxideav_hls::set_default_fetch(None);
    #[cfg(feature = "source")]
    {
        let path = format!(
            "{}/tests/fixtures/ts/media.m3u8",
            env!("CARGO_MANIFEST_DIR")
        );
        let sources = oxideav_source::with_defaults();
        let oxideav_core::SourceOutput::Bytes(input) = sources.open(&path).unwrap() else {
            panic!("the file driver gives bytes");
        };
        let mut input: Box<dyn oxideav_core::ReadSeek> = Box::new(input);
        assert_eq!(
            ctx.containers
                .probe_input(&mut *input, Some("m3u8"))
                .unwrap(),
            "hls"
        );
        let mut demuxer = oxideav_hls::with_playlist_uri(&path, || {
            ctx.containers.open_demuxer("hls", input, &ctx.codecs)
        })
        .unwrap();
        let want = ts_packets(concat(&["ts/s0.ts", "ts/s1.ts", "ts/s2.ts", "ts/s3.ts"]));
        let got = drain(&mut *demuxer);
        assert_eq!(of_stream(&got, 0), of_stream(&want, 0));
        assert_eq!(of_stream(&got, 1), of_stream(&want, 1));
        // The same as a file: URI.
        let file_uri = format!("file://{path}");
        let mut demuxer = oxideav_hls::with_playlist_uri(&file_uri, || {
            ctx.containers.open_demuxer(
                "hls",
                Box::new(Cursor::new(fixture("ts/media.m3u8"))),
                &ctx.codecs,
            )
        })
        .unwrap();
        assert_eq!(drain(&mut *demuxer).len(), want.len());
    }
}

fn mock_scheme(uri: &str) -> oxideav_core::Result<Box<dyn oxideav_core::BytesSource>> {
    // `fixture://<relative path>`
    let path = uri.trim_start_matches("fixture://");
    let full = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(path);
    Ok(Box::new(std::fs::File::open(full)?))
}

/// A `SourceRegistry` as the fetcher: every scheme it has a driver
/// for works, and a byte range is a seek and a bounded read.
#[test]
fn fetches_through_a_source_registry() {
    let mut sources = SourceRegistry::new();
    sources.register_bytes("fixture", mock_scheme);
    let fetch = RegistryFetch::new(sources);
    let mut hls = HlsDemuxer::open(
        "fixture://fmp4/master.m3u8",
        fetch.clone(),
        HlsOptions::new(),
    )
    .unwrap();
    let store = Store::with_fixtures();
    assert_eq!(
        drain(&mut hls),
        drain(&mut open(&store, "fmp4/master.m3u8"))
    );

    // Byte ranges of a single file.
    let mut hls = HlsDemuxer::open(
        "fixture://range_fmp4/media.m3u8",
        fetch.clone(),
        HlsOptions::new(),
    )
    .unwrap();
    assert_eq!(
        drain(&mut hls),
        mp4_packets(fixture("range_fmp4/media.m4s"))
    );

    // A resource over the limit is refused, not read.
    let small = fetch.clone().with_max_bytes(1000);
    let e = HlsDemuxer::open("fixture://fmp4/low.m3u8", small, HlsOptions::new()).unwrap_err();
    assert!(matches!(
        oxideav_core::Error::from(e),
        Error::ResourceExhausted(_)
    ));
    // A missing file is the driver's I/O error.
    let e = HlsDemuxer::open("fixture://fmp4/none.m3u8", fetch, HlsOptions::new()).unwrap_err();
    match oxideav_core::Error::from(e) {
        Error::Io(io) => assert_eq!(io.kind(), std::io::ErrorKind::NotFound),
        other => panic!("{other}"),
    }
}

#[cfg(feature = "source")]
#[test]
fn in_memory_sources_of_oxideav_source() {
    // `mem://` ids are flat names, so this playlist spells its URIs out.
    let names = [
        "init_low.mp4",
        "low_0.m4s",
        "low_1.m4s",
        "low_2.m4s",
        "low_3.m4s",
    ];
    for name in names {
        oxideav_source::mem::put(format!("hls-test-{name}"), fixture(&format!("fmp4/{name}")));
    }
    let playlist = text("fmp4/low.m3u8")
        .replace("URI=\"", "URI=\"mem://hls-test-")
        .replace("\nlow_", "\nmem://hls-test-low_");
    oxideav_source::mem::put("hls-test-low.m3u8", playlist.into_bytes());
    let want = mp4_packets(concat(
        &names
            .map(|n| format!("fmp4/{n}"))
            .each_ref()
            .map(String::as_str),
    ));
    let fetch = RegistryFetch::new(oxideav_source::with_defaults());
    let mut hls = HlsDemuxer::open("mem://hls-test-low.m3u8", fetch, HlsOptions::new()).unwrap();
    assert_eq!(drain(&mut hls), want);
    let mut hls = HlsDemuxer::open(
        "mem://hls-test-low.m3u8",
        oxideav_hls::BundledFetch,
        HlsOptions::new(),
    )
    .unwrap();
    assert_eq!(drain(&mut hls), want);
}

/// A playlist on disk, named the way the host names files — with the
/// separators `Path` joins with, absolute or relative to the current
/// directory, under a name with no extension, in a directory with a
/// space in its name: its segments are the files beside it.
#[cfg(feature = "source")]
#[test]
fn a_playlist_named_by_a_path_of_the_host() {
    use std::path::{Path, PathBuf};

    let want = drain(&mut open(&Store::with_fixtures(), "ts/media.m3u8"));
    let read = |path: &Path| {
        let name = path.to_str().unwrap();
        let mut demuxer = HlsDemuxer::open(name, oxideav_hls::BundledFetch, HlsOptions::new())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(drain(&mut demuxer), want, "{name}");
    };

    // The fixture where it is: absolute, then relative to the crate
    // (the directory `cargo test` runs in).
    let relative: PathBuf = ["tests", "fixtures", "ts", "media.m3u8"].iter().collect();
    read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(&relative));
    read(&relative);

    // A copy under the system's temporary directory.
    let dir = std::env::temp_dir()
        .join(format!("oxideav-hls test {}", std::process::id()))
        .join("ts");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["s0.ts", "s1.ts", "s2.ts", "s3.ts"] {
        std::fs::write(dir.join(name), fixture(&format!("ts/{name}"))).unwrap();
    }
    std::fs::write(dir.join("stream"), fixture("ts/media.m3u8")).unwrap();
    read(&dir.join("stream"));
    // A playlist one directory up that names its segments through it.
    let up = text("ts/media.m3u8").replace("\r\n", "\n");
    let up: String = up
        .lines()
        .map(|line| match line.starts_with('#') || line.is_empty() {
            true => format!("{line}\n"),
            false => format!("ts/../ts/{line}\n"),
        })
        .collect();
    let above = dir.parent().unwrap().join("above.m3u8");
    std::fs::write(&above, up).unwrap();
    read(&above);
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}
