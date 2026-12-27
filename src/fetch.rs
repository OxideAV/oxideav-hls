//! How the demuxer gets bytes: playlists, keys, initialization
//! sections and segments.
//!
//! A [`Fetch`] takes a URI and an optional byte range and returns the
//! bytes. A closure is one; so is a `SourceRegistry`
//! ([`RegistryFetch`]), which makes every scheme the registry knows
//! (`file`, `http`, `https`, …) work.

use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use oxideav_core::{BytesSource, Error, Result, SourceOutput, SourceRegistry};

use crate::playlist::ByteRange;

/// Fetches a resource, whole or in part.
///
/// `range` is the sub-range a playlist asked for (`EXT-X-BYTERANGE`,
/// the `BYTERANGE` of an `EXT-X-MAP`); `None` is the whole resource.
/// Exactly the bytes of the range must come back.
///
/// Every `FnMut(&str, Option<ByteRange>) -> Result<Vec<u8>> + Send`
/// closure is a `Fetch`.
pub trait Fetch: Send {
    /// Fetch `uri`, or `range` of it.
    fn fetch(&mut self, uri: &str, range: Option<ByteRange>) -> Result<Vec<u8>>;

    /// [`fetch`](Self::fetch), and where the bytes came from when that
    /// is not `uri`: the URI that answered after an HTTP redirect.
    /// The relative URIs of a playlist are resolved against the place
    /// it was found (RFC 3986 §5.1.3), so a fetcher that follows
    /// redirects says so here; the demuxer goes on asking for the
    /// playlist by the URI it was given. `None` — what a fetcher that
    /// only has [`fetch`](Self::fetch) answers — means `uri` itself.
    fn fetch_located(
        &mut self,
        uri: &str,
        range: Option<ByteRange>,
    ) -> Result<(Vec<u8>, Option<String>)> {
        self.fetch(uri, range).map(|bytes| (bytes, None))
    }
}

impl<F> Fetch for F
where
    F: FnMut(&str, Option<ByteRange>) -> Result<Vec<u8>> + Send,
{
    fn fetch(&mut self, uri: &str, range: Option<ByteRange>) -> Result<Vec<u8>> {
        self(uri, range)
    }
}

impl Fetch for Box<dyn Fetch> {
    fn fetch(&mut self, uri: &str, range: Option<ByteRange>) -> Result<Vec<u8>> {
        (**self).fetch(uri, range)
    }

    fn fetch_located(
        &mut self,
        uri: &str,
        range: Option<ByteRange>,
    ) -> Result<(Vec<u8>, Option<String>)> {
        (**self).fetch_located(uri, range)
    }
}

/// The most bytes [`RegistryFetch`] reads for one resource unless told
/// otherwise: 512 MiB.
pub const DEFAULT_MAX_RESOURCE_BYTES: u64 = 512 << 20;

/// Read a byte source whole, or `range` of it, refusing more than
/// `max_bytes`.
pub(crate) fn read_source(
    mut source: Box<dyn BytesSource>,
    range: Option<ByteRange>,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    let too_large = || Error::resource_exhausted("HLS: resource larger than the fetch limit");
    match range {
        Some(r) => {
            if r.length > max_bytes {
                return Err(too_large());
            }
            let len = usize::try_from(r.length).map_err(|_| too_large())?;
            source.seek(SeekFrom::Start(r.offset))?;
            let mut out = Vec::new();
            // Not `vec![0; len]`: the length comes from a playlist and
            // the resource may be shorter.
            source.by_ref().take(r.length).read_to_end(&mut out)?;
            if out.len() != len {
                return Err(Error::invalid(
                    "HLS: resource ends before the end of the byte range",
                ));
            }
            Ok(out)
        }
        None => {
            let mut out = Vec::new();
            source
                .by_ref()
                .take(max_bytes.saturating_add(1))
                .read_to_end(&mut out)?;
            if out.len() as u64 > max_bytes {
                return Err(too_large());
            }
            Ok(out)
        }
    }
}

/// A [`Fetch`] over a `SourceRegistry`: each URI is opened through the
/// registry's driver for its scheme, and a byte range is a seek and a
/// bounded read (a `Range` request on an HTTP source).
///
/// ```no_run
/// use oxideav_core::RuntimeContext;
/// use oxideav_hls::{HlsDemuxer, HlsOptions, RegistryFetch};
///
/// let mut ctx = RuntimeContext::new();
/// // oxideav_source::register(&mut ctx); oxideav_http::register(&mut ctx); …
/// let fetch = RegistryFetch::new(std::mem::take(&mut ctx.sources));
/// let demuxer = HlsDemuxer::open("https://example.com/hls/master.m3u8", fetch, HlsOptions::new());
/// ```
#[derive(Clone)]
pub struct RegistryFetch {
    registry: Arc<SourceRegistry>,
    max_bytes: u64,
}

impl RegistryFetch {
    /// A fetcher over `registry` (owned, or already shared in an
    /// `Arc`).
    pub fn new(registry: impl Into<Arc<SourceRegistry>>) -> Self {
        Self {
            registry: registry.into(),
            max_bytes: DEFAULT_MAX_RESOURCE_BYTES,
        }
    }

    /// Refuse resources larger than `max_bytes`
    /// ([`DEFAULT_MAX_RESOURCE_BYTES`] unless set).
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }
}

impl std::fmt::Debug for RegistryFetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryFetch")
            .field("schemes", &self.registry.schemes().collect::<Vec<_>>())
            .field("max_bytes", &self.max_bytes)
            .finish()
    }
}

impl Fetch for RegistryFetch {
    fn fetch(&mut self, uri: &str, range: Option<ByteRange>) -> Result<Vec<u8>> {
        match self.registry.open(uri)? {
            SourceOutput::Bytes(source) => read_source(source, range, self.max_bytes),
            _ => Err(Error::unsupported(format!(
                "HLS: the source driver for {uri} does not give bytes"
            ))),
        }
    }
}

/// A [`Fetch`] over the drivers bundled with `oxideav-source`:
/// `file://` and bare paths, `mem://`, `data:`, `concat:` and
/// `slice:`. What the demuxer uses when it is opened through the
/// container registry and no fetcher was installed with
/// [`set_default_fetch`].
#[cfg(feature = "source")]
#[derive(Debug, Clone, Copy, Default)]
pub struct BundledFetch;

#[cfg(feature = "source")]
impl Fetch for BundledFetch {
    fn fetch(&mut self, uri: &str, range: Option<ByteRange>) -> Result<Vec<u8>> {
        read_source(
            oxideav_source::open_bytes(uri)?,
            range,
            DEFAULT_MAX_RESOURCE_BYTES,
        )
    }
}

/// Makes a fetcher for each demuxer the container registry opens.
pub type FetchFactory = Arc<dyn Fn() -> Box<dyn Fetch> + Send + Sync>;

static DEFAULT_FETCH: RwLock<Option<FetchFactory>> = RwLock::new(None);

/// Install the fetcher the registry-opened demuxer uses, for the whole
/// process. The container registry opens a demuxer through a plain
/// function pointer that is given the playlist's bytes and nothing
/// else, so what it fetches segments with has to be found here.
/// `None` removes it (back to the bundled drivers, with the `source`
/// feature).
///
/// ```no_run
/// use std::sync::Arc;
/// use oxideav_core::RuntimeContext;
/// use oxideav_hls::{Fetch, RegistryFetch};
///
/// let mut sources = RuntimeContext::new().sources;
/// // oxideav_source::register / oxideav_http::register_source on `sources` …
/// let fetch = RegistryFetch::new(sources);
/// oxideav_hls::set_default_fetch(Some(Arc::new(move || Box::new(fetch.clone()) as Box<dyn Fetch>)));
/// ```
pub fn set_default_fetch(factory: Option<FetchFactory>) {
    *DEFAULT_FETCH.write().unwrap_or_else(|e| e.into_inner()) = factory;
}

/// A fetcher from the installed factory, else the bundled drivers.
pub(crate) fn default_fetch() -> Option<Box<dyn Fetch>> {
    let installed = DEFAULT_FETCH
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(factory) = installed {
        return Some(factory());
    }
    #[cfg(feature = "source")]
    {
        Some(Box::new(BundledFetch))
    }
    #[cfg(not(feature = "source"))]
    {
        None
    }
}

static DEFAULT_OPTIONS: RwLock<Option<crate::demux::HlsOptions>> = RwLock::new(None);

/// Set the options the registry-opened demuxer is created with, for
/// the whole process: the codecs that can be decoded, the preferred
/// languages, the variant selector. `None` goes back to
/// [`HlsOptions::new`](crate::HlsOptions::new).
pub fn set_default_options(options: Option<crate::demux::HlsOptions>) {
    *DEFAULT_OPTIONS.write().unwrap_or_else(|e| e.into_inner()) = options;
}

pub(crate) fn default_options() -> crate::demux::HlsOptions {
    DEFAULT_OPTIONS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

std::thread_local! {
    static PLAYLIST_URI: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Run `open` with `uri` known as the URI of the playlist being
/// opened on this thread.
///
/// The container registry hands a demuxer the bytes of its input and
/// not its name, and a playlist's relative URIs mean nothing without
/// it. Wrap the registry call:
///
/// ```no_run
/// # use oxideav_core::{RuntimeContext, SourceOutput};
/// # fn main() -> oxideav_core::Result<()> {
/// # let ctx = RuntimeContext::new();
/// let uri = "https://example.com/hls/master.m3u8";
/// let SourceOutput::Bytes(input) = ctx.sources.open(uri)? else { unreachable!() };
/// let demuxer = oxideav_hls::with_playlist_uri(uri, || {
///     ctx.containers.open_demuxer("hls", Box::new(input), &ctx.codecs)
/// })?;
/// # let _ = demuxer; Ok(()) }
/// ```
///
/// Harmless around the opening of any other format.
pub fn with_playlist_uri<T>(uri: &str, open: impl FnOnce() -> T) -> T {
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            PLAYLIST_URI.with(|slot| *slot.borrow_mut() = previous);
        }
    }
    let previous = PLAYLIST_URI.with(|slot| slot.borrow_mut().replace(uri.to_owned()));
    let _restore = Restore(previous);
    open()
}

pub(crate) fn current_playlist_uri() -> Option<String> {
    PLAYLIST_URI.with(|slot| slot.borrow().clone())
}

std::thread_local! {
    /// The last resource a source driver said it opened on this
    /// thread: the URI it was asked for and where it was found.
    static OPENED: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
}

/// Tell the registry-opened demuxer what was just opened on this
/// thread: the resource asked for as `requested` was found at
/// `located` (the same URI unless a redirect was followed).
///
/// This is for source drivers, or the wrappers an application puts
/// around them. A program that opens its inputs with
/// `sources.open(uri)` and hands the bytes to the container registry
/// in the next breath — on a worker thread, in code that knows
/// nothing of HLS — cannot be made to call [`with_playlist_uri`]; a
/// driver that notes each open here gives the playlist its URI all
/// the same, and one that follows redirects gives the URI the
/// playlist's relative references are resolved against.
///
/// The note is used by the next playlist the registry opens on this
/// thread and then forgotten. Inside a [`with_playlist_uri`] scope it
/// is only used when it is about the URI of that scope.
pub fn note_opened_uri(requested: &str, located: &str) {
    OPENED.with(|slot| *slot.borrow_mut() = Some((requested.to_owned(), located.to_owned())));
}

/// The URI of the playlist the registry is opening on this thread and
/// the URI it was found at: from the [`with_playlist_uri`] scope,
/// refined by — or, with no scope, taken from — the last
/// [`note_opened_uri`], which is used up.
pub(crate) fn playlist_location() -> (String, String) {
    let note = OPENED.with(|slot| slot.borrow_mut().take());
    match (current_playlist_uri(), note) {
        (Some(uri), Some((requested, located))) if requested == uri => (uri, located),
        (Some(uri), _) => (uri.clone(), uri),
        (None, Some((requested, located))) => (requested, located),
        (None, None) => Default::default(),
    }
}

/// The demuxer's sense of time: when a fetch began and ended (for the
/// throughput estimate) and how long to wait before a live playlist
/// may be reloaded (RFC 8216 §6.3.4).
///
/// The default is the system's monotonic clock and a sleeping thread.
/// A test, or a caller with its own scheduler, gives another.
pub trait Clock: Send + Sync {
    /// Time since an arbitrary fixed origin. Never goes back.
    fn now(&self) -> Duration;
    /// Wait for `duration`.
    fn sleep(&self, duration: Duration);
}

/// The monotonic system clock; `sleep` blocks the calling thread.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    /// A clock that counts from now.
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn source(len: usize) -> Box<dyn BytesSource> {
        Box::new(Cursor::new((0..len).map(|i| i as u8).collect::<Vec<u8>>()))
    }

    #[test]
    fn whole_and_ranges() {
        assert_eq!(read_source(source(10), None, 100).unwrap().len(), 10);
        assert_eq!(
            read_source(source(10), Some(ByteRange::new(3, 4)), 100).unwrap(),
            [3, 4, 5, 6]
        );
        assert!(read_source(source(10), Some(ByteRange::new(8, 2)), 100).is_ok());
        // A range past the end is an error, not a short read.
        assert!(matches!(
            read_source(source(10), Some(ByteRange::new(8, 3)), 100),
            Err(Error::InvalidData(_))
        ));
        assert!(
            read_source(source(10), Some(ByteRange::new(0, 0)), 100)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn limits() {
        assert!(read_source(source(10), None, 10).is_ok());
        assert!(matches!(
            read_source(source(11), None, 10),
            Err(Error::ResourceExhausted(_))
        ));
        // A forged length allocates nothing.
        assert!(matches!(
            read_source(source(10), Some(ByteRange::new(0, u64::MAX)), 1 << 20),
            Err(Error::ResourceExhausted(_))
        ));
        assert!(matches!(
            read_source(source(10), Some(ByteRange::new(0, 1 << 19)), 1 << 20),
            Err(Error::InvalidData(_))
        ));
    }

    #[test]
    fn playlist_uri_scope_nests_and_restores() {
        assert_eq!(current_playlist_uri(), None);
        with_playlist_uri("a", || {
            assert_eq!(current_playlist_uri().as_deref(), Some("a"));
            with_playlist_uri("b", || {
                assert_eq!(current_playlist_uri().as_deref(), Some("b"))
            });
            assert_eq!(current_playlist_uri().as_deref(), Some("a"));
        });
        assert_eq!(current_playlist_uri(), None);
    }

    #[test]
    fn opened_note_gives_or_refines_the_playlist_uri() {
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(playlist_location(), pair("", ""));
        // No scope: the note is the URI, once.
        note_opened_uri("http://a/m.m3u8", "http://cdn/x/m.m3u8");
        assert_eq!(
            playlist_location(),
            pair("http://a/m.m3u8", "http://cdn/x/m.m3u8")
        );
        assert_eq!(playlist_location(), pair("", ""));
        // A scope about the same URI: the note says where it was found.
        note_opened_uri("http://a/m.m3u8", "http://cdn/x/m.m3u8");
        with_playlist_uri("http://a/m.m3u8", || {
            assert_eq!(
                playlist_location(),
                pair("http://a/m.m3u8", "http://cdn/x/m.m3u8")
            );
            assert_eq!(
                playlist_location(),
                pair("http://a/m.m3u8", "http://a/m.m3u8")
            );
        });
        // A scope about another URI wins over a note left behind.
        note_opened_uri("http://a/other.mp4", "http://cdn/other.mp4");
        with_playlist_uri("b.m3u8", || {
            assert_eq!(playlist_location(), pair("b.m3u8", "b.m3u8"));
        });
        assert_eq!(playlist_location(), pair("", ""));
    }

    #[test]
    fn located_defaults_to_the_uri_asked_for() {
        let mut f = |_: &str, _: Option<ByteRange>| Ok(vec![1u8]);
        assert_eq!(f.fetch_located("u", None).unwrap(), (vec![1u8], None));
        struct Moved;
        impl Fetch for Moved {
            fn fetch(&mut self, uri: &str, range: Option<ByteRange>) -> Result<Vec<u8>> {
                self.fetch_located(uri, range).map(|(b, _)| b)
            }
            fn fetch_located(
                &mut self,
                uri: &str,
                _: Option<ByteRange>,
            ) -> Result<(Vec<u8>, Option<String>)> {
                Ok((Vec::new(), Some(format!("moved/{uri}"))))
            }
        }
        let mut boxed: Box<dyn Fetch> = Box::new(Moved);
        assert_eq!(
            boxed.fetch_located("u", None).unwrap().1.as_deref(),
            Some("moved/u")
        );
    }

    #[test]
    fn closures_fetch() {
        let mut calls = 0;
        let mut f = |uri: &str, range: Option<ByteRange>| {
            calls += 1;
            Ok(format!("{uri}:{range:?}").into_bytes())
        };
        assert_eq!(Fetch::fetch(&mut f, "u", None).unwrap(), b"u:None");
        assert_eq!(calls, 1);
    }
}
