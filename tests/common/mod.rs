//! Shared by the demuxer tests: the fixtures, an in-memory fetcher
//! that records what was asked of it, a clock under the test's
//! control, and reference packets from the containers' own demuxers.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oxideav_core::{Demuxer, Error, NullCodecResolver, Packet};
use oxideav_hls::{ByteRange, Clock, Fetch, HlsDemuxer};

/// Where the fetcher pretends the fixtures are served from.
pub const BASE: &str = "https://hls.test/";

pub fn fixture(path: &str) -> Vec<u8> {
    let full = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(path);
    std::fs::read(&full).unwrap_or_else(|e| panic!("{}: {e}", full.display()))
}

pub fn text(path: &str) -> String {
    String::from_utf8(fixture(path)).unwrap()
}

pub fn concat(paths: &[&str]) -> Vec<u8> {
    paths.iter().flat_map(|p| fixture(p)).collect()
}

/// One request the fetcher saw.
pub type Request = (String, Option<ByteRange>);

type Hook = Box<dyn FnMut(&str, usize) + Send>;

/// Resources by URI, served from memory.
#[derive(Clone, Default)]
pub struct Store {
    resources: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    log: Arc<Mutex<Vec<Request>>>,
    /// Called at the start of every fetch with its URI and the bytes
    /// it will return (to move a test clock, to change a playlist).
    hook: Arc<Mutex<Option<Hook>>>,
}

impl Store {
    pub fn new() -> Self {
        Self::default()
    }

    /// A store serving every fixture under [`BASE`] at its relative
    /// path, plus `range_ts/media.ts` (the transport stream segments
    /// end to end, which is what the single-file playlist addresses).
    pub fn with_fixtures() -> Self {
        let store = Self::new();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for dir in ["fmp4", "fmp4_90k", "ts", "aes", "range_fmp4", "range_ts"] {
            for entry in std::fs::read_dir(root.join(dir)).unwrap() {
                let name = entry.unwrap().file_name().into_string().unwrap();
                let rel = format!("{dir}/{name}");
                store.put(&format!("{BASE}{rel}"), fixture(&rel));
            }
        }
        store.put(
            &format!("{BASE}range_ts/media.ts"),
            concat(&["ts/s0.ts", "ts/s1.ts", "ts/s2.ts", "ts/s3.ts"]),
        );
        store
    }

    pub fn put(&self, uri: &str, bytes: impl Into<Vec<u8>>) {
        self.resources
            .lock()
            .unwrap()
            .insert(uri.to_owned(), bytes.into());
    }

    pub fn remove(&self, uri: &str) {
        self.resources.lock().unwrap().remove(uri);
    }

    pub fn get(&self, uri: &str) -> Vec<u8> {
        self.resources.lock().unwrap()[uri].clone()
    }

    pub fn set_hook(&self, hook: impl FnMut(&str, usize) + Send + 'static) {
        *self.hook.lock().unwrap() = Some(Box::new(hook));
    }

    /// Every request so far, in order.
    pub fn log(&self) -> Vec<Request> {
        self.log.lock().unwrap().clone()
    }

    /// The URIs requested so far, without [`BASE`].
    pub fn requested(&self) -> Vec<String> {
        self.log()
            .into_iter()
            .map(|(u, _)| u.trim_start_matches(BASE).to_owned())
            .collect()
    }

    pub fn clear_log(&self) {
        self.log.lock().unwrap().clear();
    }

    pub fn fetcher(&self) -> impl Fetch + 'static {
        let store = self.clone();
        move |uri: &str, range: Option<ByteRange>| -> oxideav_core::Result<Vec<u8>> {
            store.log.lock().unwrap().push((uri.to_owned(), range));
            let found = store.resources.lock().unwrap().get(uri).cloned();
            let Some(bytes) = found else {
                return Err(Error::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("404 {uri}"),
                )));
            };
            let bytes = match range {
                Some(r) => {
                    let (start, end) = (r.offset as usize, r.end() as usize);
                    assert!(end <= bytes.len(), "range {r:?} past the end of {uri}");
                    bytes[start..end].to_vec()
                }
                None => bytes,
            };
            if let Some(hook) = store.hook.lock().unwrap().as_mut() {
                hook(uri, bytes.len());
            }
            Ok(bytes)
        }
    }
}

/// A clock that only moves when told to; `sleep` moves it and notes
/// the wait.
#[derive(Clone, Default)]
pub struct TestClock {
    now: Arc<Mutex<Duration>>,
    sleeps: Arc<Mutex<Vec<Duration>>>,
}

impl TestClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn advance(&self, by: Duration) {
        *self.now.lock().unwrap() += by;
    }

    pub fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }
}

impl Clock for TestClock {
    fn now(&self) -> Duration {
        *self.now.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        self.sleeps.lock().unwrap().push(duration);
        self.advance(duration);
    }
}

/// What two packets are compared by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct P {
    pub stream: u32,
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    pub duration: Option<i64>,
    pub key: bool,
    pub data: Vec<u8>,
}

impl From<Packet> for P {
    fn from(p: Packet) -> Self {
        Self {
            stream: p.stream_index,
            pts: p.pts,
            dts: p.dts,
            duration: p.duration,
            key: p.flags.keyframe,
            data: p.data,
        }
    }
}

pub fn drain(demuxer: &mut dyn Demuxer) -> Vec<P> {
    let mut out = Vec::new();
    loop {
        match demuxer.next_packet() {
            Ok(p) => out.push(p.into()),
            Err(e) if e.is_eof() => return out,
            Err(e) => panic!("after {} packets: {e}", out.len()),
        }
    }
}

/// The packets of a complete (fragmented) MP4 file, from
/// `oxideav-mp4`'s demuxer for files.
pub fn mp4_packets(file: Vec<u8>) -> Vec<P> {
    let mut d = oxideav_mp4::demux::open(Box::new(Cursor::new(file)), &NullCodecResolver).unwrap();
    drain(&mut *d)
}

/// The packets of a transport stream, from `oxideav-mpegts`.
pub fn ts_packets(file: Vec<u8>) -> Vec<P> {
    let mut d = oxideav_mpegts::demuxer::MpegTsDemuxer::new(Box::new(Cursor::new(file))).unwrap();
    drain(&mut d)
}

pub fn of_stream(packets: &[P], stream: u32) -> Vec<P> {
    packets
        .iter()
        .filter(|p| p.stream == stream)
        .cloned()
        .collect()
}

/// The same packets under another stream index.
pub fn renumbered(packets: &[P], stream: u32) -> Vec<P> {
    packets
        .iter()
        .cloned()
        .map(|mut p| {
            p.stream = stream;
            p
        })
        .collect()
}

pub fn open(store: &Store, path: &str) -> HlsDemuxer {
    open_with(store, path, oxideav_hls::HlsOptions::new())
}

pub fn open_with(store: &Store, path: &str, options: oxideav_hls::HlsOptions) -> HlsDemuxer {
    HlsDemuxer::open(&format!("{BASE}{path}"), store.fetcher(), options)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Seconds of a timestamp of `stream`.
pub fn seconds(demuxer: &HlsDemuxer, stream: u32, ts: i64) -> f64 {
    demuxer.streams()[stream as usize].time_base.seconds_of(ts)
}

const WRAP: u64 = 1 << 33;

fn read_pes_time(b: &[u8]) -> u64 {
    (u64::from(b[0] >> 1) & 7) << 30
        | u64::from(b[1]) << 22
        | u64::from(b[2] >> 1) << 15
        | u64::from(b[3]) << 7
        | u64::from(b[4] >> 1)
}

fn write_pes_time(b: &mut [u8], t: u64) {
    b[0] = (b[0] & 0xF1) | ((t >> 29) as u8 & 0x0E);
    b[1] = (t >> 22) as u8;
    b[2] = ((t >> 14) as u8 & 0xFE) | 1;
    b[3] = (t >> 7) as u8;
    b[4] = ((t << 1) as u8) | 1;
}

/// A transport stream with every PTS, DTS and PCR moved forward by
/// `delta` 90 kHz ticks, modulo the 33 bits they are carried in
/// (ISO/IEC 13818-1 §2.4.3.5 and §2.4.3.7).
pub fn shift_ts_clock(ts: &[u8], delta: u64) -> Vec<u8> {
    let mut out = ts.to_vec();
    for packet in out.as_chunks_mut::<188>().0 {
        assert_eq!(packet[0], 0x47);
        let start = packet[1] & 0x40 != 0;
        let control = packet[3] >> 4 & 3;
        let mut payload = 4;
        if control & 2 != 0 {
            let len = usize::from(packet[4]);
            if len > 0 && packet[5] & 0x10 != 0 {
                let b = &mut packet[6..12];
                let base = u64::from(b[0]) << 25
                    | u64::from(b[1]) << 17
                    | u64::from(b[2]) << 9
                    | u64::from(b[3]) << 1
                    | u64::from(b[4] >> 7);
                let base = (base + delta) % WRAP;
                b[0] = (base >> 25) as u8;
                b[1] = (base >> 17) as u8;
                b[2] = (base >> 9) as u8;
                b[3] = (base >> 1) as u8;
                b[4] = (b[4] & 0x7F) | ((base as u8 & 1) << 7);
            }
            payload += 1 + len;
        }
        if !start || control & 1 == 0 || payload + 19 > 188 {
            continue;
        }
        let p = &mut packet[payload..];
        if p[..3] != [0, 0, 1] {
            continue; // a PSI section
        }
        let flags = p[7];
        if flags & 0x80 != 0 {
            let t = (read_pes_time(&p[9..14]) + delta) % WRAP;
            write_pes_time(&mut p[9..14], t);
        }
        if flags & 0x40 != 0 {
            let t = (read_pes_time(&p[14..19]) + delta) % WRAP;
            write_pes_time(&mut p[14..19], t);
        }
    }
    out
}
