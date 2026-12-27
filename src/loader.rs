//! Fetch scheduling: every request of the demuxer goes through here,
//! on the caller's thread or (opt-in) on a worker.
//!
//! A request is started ([`Loader::start`]) and collected later
//! ([`Loader::wait`]). Inline, starting only notes the request and
//! waiting performs it — or [`Loader::run_one`] does, ahead of time,
//! when the caller has a moment. Threaded, a worker performs requests
//! in the order they were started.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use oxideav_core::{Error, Result};

use crate::fetch::{Clock, Fetch};
use crate::playlist::ByteRange;

/// A finished request: what came back and how long it took.
pub(crate) struct Done {
    pub bytes: Result<Vec<u8>>,
    /// Where the bytes were found, when the fetcher says it is not
    /// the URI asked for.
    pub location: Option<String>,
    pub elapsed: Duration,
}

struct Job {
    id: u64,
    uri: String,
    range: Option<ByteRange>,
}

enum Mode {
    Inline {
        fetch: Box<dyn Fetch>,
        /// Started and not yet performed, oldest first.
        waiting: BTreeMap<u64, (String, Option<ByteRange>)>,
    },
    Threaded {
        jobs: mpsc::Sender<Job>,
        results: mpsc::Receiver<(u64, Done)>,
        outstanding: HashSet<u64>,
    },
}

pub(crate) struct Loader {
    mode: Mode,
    next_id: u64,
    done: HashMap<u64, Done>,
    /// Requests whose result is to be dropped when it arrives.
    cancelled: HashSet<u64>,
    clock: Arc<dyn Clock>,
    /// Bytes fetched and not yet collected.
    buffered: usize,
}

fn timed(fetch: &mut dyn Fetch, clock: &dyn Clock, uri: &str, range: Option<ByteRange>) -> Done {
    let began = clock.now();
    let (bytes, location) = match fetch.fetch_located(uri, range) {
        Ok((bytes, location)) => (Ok(bytes), location),
        Err(e) => (Err(e), None),
    };
    Done {
        bytes,
        location,
        elapsed: clock.now().saturating_sub(began),
    }
}

impl Loader {
    pub fn new(fetch: Box<dyn Fetch>, clock: Arc<dyn Clock>, threaded: bool) -> Self {
        let mode = if threaded {
            let (jobs, job_rx) = mpsc::channel::<Job>();
            let (result_tx, results) = mpsc::channel::<(u64, Done)>();
            let worker_clock = clock.clone();
            let mut fetch = fetch;
            // If no thread can be had the channels close and every
            // request fails when it is collected.
            let _ = std::thread::Builder::new()
                .name("oxideav-hls-fetch".into())
                .spawn(move || {
                    // Ends when the demuxer (the sender) is dropped.
                    while let Ok(job) = job_rx.recv() {
                        let done = timed(&mut *fetch, &*worker_clock, &job.uri, job.range);
                        if result_tx.send((job.id, done)).is_err() {
                            break;
                        }
                    }
                });
            Mode::Threaded {
                jobs,
                results,
                outstanding: HashSet::new(),
            }
        } else {
            Mode::Inline {
                fetch,
                waiting: BTreeMap::new(),
            }
        };
        Self {
            mode,
            next_id: 0,
            done: HashMap::new(),
            cancelled: HashSet::new(),
            clock,
            buffered: 0,
        }
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// Bytes fetched ahead and not yet collected.
    pub fn buffered_bytes(&self) -> usize {
        self.buffered
    }

    /// Start a request; collect it with [`wait`](Self::wait).
    pub fn start(&mut self, uri: String, range: Option<ByteRange>) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        match &mut self.mode {
            Mode::Inline { waiting, .. } => {
                waiting.insert(id, (uri, range));
            }
            Mode::Threaded {
                jobs, outstanding, ..
            } => {
                outstanding.insert(id);
                // A send that fails is found out by `wait`.
                let _ = jobs.send(Job { id, uri, range });
            }
        }
        id
    }

    fn store(&mut self, id: u64, done: Done) {
        if self.cancelled.remove(&id) {
            return;
        }
        if let Ok(b) = &done.bytes {
            self.buffered += b.len();
        }
        self.done.insert(id, done);
    }

    /// Make progress on what was started without blocking on the
    /// network more than once: inline, perform the oldest waiting
    /// request; threaded, take in whatever the worker finished.
    /// `true` when a request was performed here.
    pub fn run_one(&mut self) -> bool {
        match &mut self.mode {
            Mode::Inline { fetch, waiting } => {
                let Some((id, (uri, range))) = waiting.pop_first() else {
                    return false;
                };
                let done = timed(&mut **fetch, &*self.clock, &uri, range);
                self.store(id, done);
                true
            }
            Mode::Threaded {
                results,
                outstanding,
                ..
            } => {
                let mut arrived = Vec::new();
                while let Ok((id, done)) = results.try_recv() {
                    outstanding.remove(&id);
                    arrived.push((id, done));
                }
                for (id, done) in arrived {
                    self.store(id, done);
                }
                false
            }
        }
    }

    /// `true` when requests were started and not yet performed
    /// (inline only: the worker performs them by itself).
    pub fn has_waiting(&self) -> bool {
        match &self.mode {
            Mode::Inline { waiting, .. } => !waiting.is_empty(),
            Mode::Threaded { .. } => false,
        }
    }

    /// The result of request `id`, performing or awaiting it as needed.
    pub fn wait(&mut self, id: u64) -> Done {
        if let Some(done) = self.take(id) {
            return done;
        }
        match &mut self.mode {
            Mode::Inline { fetch, waiting } => match waiting.remove(&id) {
                Some((uri, range)) => timed(&mut **fetch, &*self.clock, &uri, range),
                None => Done {
                    bytes: Err(Error::other("HLS: unknown fetch request")),
                    location: None,
                    elapsed: Duration::ZERO,
                },
            },
            Mode::Threaded { .. } => loop {
                let received = match &mut self.mode {
                    Mode::Threaded {
                        results,
                        outstanding,
                        ..
                    } => {
                        if !outstanding.contains(&id) {
                            None
                        } else {
                            results.recv().ok().inspect(|(got, _)| {
                                outstanding.remove(got);
                            })
                        }
                    }
                    Mode::Inline { .. } => None,
                };
                let Some((got, done)) = received else {
                    return Done {
                        bytes: Err(Error::other("HLS: the fetch thread is gone")),
                        location: None,
                        elapsed: Duration::ZERO,
                    };
                };
                if got == id {
                    return done;
                }
                self.store(got, done);
            },
        }
    }

    fn take(&mut self, id: u64) -> Option<Done> {
        let done = self.done.remove(&id)?;
        if let Ok(b) = &done.bytes {
            self.buffered = self.buffered.saturating_sub(b.len());
        }
        Some(done)
    }

    /// Give up on request `id`: its result, if any, is dropped.
    pub fn cancel(&mut self, id: u64) {
        if self.take(id).is_some() {
            return;
        }
        match &mut self.mode {
            Mode::Inline { waiting, .. } => {
                waiting.remove(&id);
            }
            Mode::Threaded { outstanding, .. } => {
                if outstanding.contains(&id) {
                    self.cancelled.insert(id);
                }
            }
        }
    }

    /// Fetch now, ahead of anything waiting: the bytes, and where
    /// they were found when that is not `uri`.
    pub fn fetch_now(
        &mut self,
        uri: &str,
        range: Option<ByteRange>,
    ) -> Result<(Vec<u8>, Option<String>)> {
        match &mut self.mode {
            Mode::Inline { fetch, .. } => fetch.fetch_located(uri, range),
            Mode::Threaded { .. } => {
                let id = self.start(uri.to_owned(), range);
                let done = self.wait(id);
                done.bytes.map(|bytes| (bytes, done.location))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::SystemClock;
    use std::sync::Mutex;

    fn loader(threaded: bool, log: Arc<Mutex<Vec<String>>>) -> Loader {
        let fetch = move |uri: &str, range: Option<ByteRange>| {
            log.lock().unwrap().push(uri.to_owned());
            if uri == "bad" {
                return Err(Error::other("no such thing"));
            }
            Ok(format!("{uri}{}", range.map_or(0, |r| r.length)).into_bytes())
        };
        Loader::new(Box::new(fetch), Arc::new(SystemClock::new()), threaded)
    }

    #[test]
    fn inline_fetches_when_collected_or_when_run() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut l = loader(false, log.clone());
        let a = l.start("a".into(), None);
        let b = l.start("b".into(), Some(ByteRange::new(0, 5)));
        let c = l.start("c".into(), None);
        assert!(log.lock().unwrap().is_empty(), "starting fetches nothing");
        assert!(l.has_waiting());
        // Ahead of time: the oldest first.
        assert!(l.run_one());
        assert_eq!(*log.lock().unwrap(), ["a"]);
        assert_eq!(l.buffered_bytes(), 2);
        // Collecting out of order performs just that one.
        assert_eq!(l.wait(c).bytes.unwrap(), b"c0");
        assert_eq!(l.wait(a).bytes.unwrap(), b"a0");
        assert_eq!(l.buffered_bytes(), 0);
        l.cancel(b);
        assert!(!l.run_one());
        assert_eq!(*log.lock().unwrap(), ["a", "c"]);
        assert!(l.wait(b).bytes.is_err(), "a cancelled request is unknown");
        assert_eq!(l.fetch_now("d", None).unwrap().0, b"d0");
    }

    #[test]
    fn threaded_fetches_in_order_and_drops_the_cancelled() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut l = loader(true, log.clone());
        let a = l.start("a".into(), None);
        let bad = l.start("bad".into(), None);
        let c = l.start("c".into(), None);
        let d = l.start("d".into(), None);
        l.cancel(c);
        assert_eq!(l.wait(d).bytes.unwrap(), b"d0");
        assert_eq!(*log.lock().unwrap(), ["a", "bad", "c", "d"]);
        assert_eq!(l.buffered_bytes(), 2, "a is held, c was dropped");
        assert_eq!(l.wait(a).bytes.unwrap(), b"a0");
        assert!(l.wait(bad).bytes.is_err());
        assert_eq!(l.buffered_bytes(), 0);
        assert_eq!(
            l.fetch_now("e", Some(ByteRange::new(1, 7))).unwrap().0,
            b"e7"
        );
        assert!(!l.has_waiting());
    }
}
