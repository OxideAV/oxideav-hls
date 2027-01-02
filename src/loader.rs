//! Schedule segment reads inline or on one background worker.
//! All network calls happen outside the shared queue lock.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use oxideav_core::{Error, Result};

use crate::fetch::{Clock, Fetch};
use crate::playlist::ByteRange;

pub(crate) struct Done {
    pub bytes: Result<Vec<u8>>,
    /// The resolved URI when it differs from the requested one.
    pub location: Option<String>,
    pub elapsed: Duration,
}

impl Done {
    fn failed(message: &'static str) -> Self {
        Self {
            bytes: Err(Error::other(message)),
            location: None,
            elapsed: Duration::ZERO,
        }
    }
}

type Request = (String, Option<ByteRange>);

#[derive(Default)]
struct Queue {
    waiting: BTreeMap<u64, Request>,
    done: HashMap<u64, Done>,
    buffered: usize,
}

impl Queue {
    fn store(&mut self, id: u64, result: Done) {
        if let Ok(bytes) = &result.bytes {
            self.buffered += bytes.len();
        }
        self.done.insert(id, result);
    }

    fn take(&mut self, id: u64) -> Option<Done> {
        let done = self.done.remove(&id)?;
        if let Ok(bytes) = &done.bytes {
            self.buffered -= bytes.len();
        }
        Some(done)
    }

    fn cancel(&mut self, id: u64) {
        self.waiting.remove(&id);
        self.take(id);
    }
}

#[derive(Default)]
struct WorkerState {
    queue: Queue,
    running: Option<u64>,
    /// Only one call to Loader::wait can be active. An explicitly
    /// awaited request can always run, even when another track filled
    /// the buffer and cannot be consumed until this one completes.
    demand: Option<u64>,
    closed: bool,
}

impl WorkerState {
    fn next(&mut self, limit: usize) -> Option<(u64, Request)> {
        if self.queue.buffered < limit {
            self.queue.waiting.pop_first()
        } else {
            self.queue.waiting.remove_entry(&self.demand?)
        }
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<WorkerState>,
    changed: Condvar,
}

/// One end in Loader and one in the worker. Dropping either wakes the
/// other, including on spawn failure or a panic inside a user fetcher.
struct Endpoint(Arc<Shared>);

impl Drop for Endpoint {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        state.closed = true;
        self.0.changed.notify_all();
    }
}

impl Endpoint {
    fn run(self, mut fetch: Box<dyn Fetch>, clock: Arc<dyn Clock>, limit: usize) {
        let shared = &self.0;
        let mut state = shared.state.lock().unwrap();
        while !state.closed {
            let Some((id, (uri, range))) = state.next(limit) else {
                state = shared.changed.wait(state).unwrap();
                continue;
            };
            state.running = Some(id);
            drop(state);
            let result = timed(&mut *fetch, &*clock, &uri, range);
            state = shared.state.lock().unwrap();
            // A seek can cancel an in-flight fetch. Its response never
            // occupies the read-ahead budget or reaches the new parser.
            if state.running.take() == Some(id) && !state.closed {
                state.queue.store(id, result);
                shared.changed.notify_all();
            }
        }
    }

    fn wait(&self, id: u64) -> Done {
        let shared = &self.0;
        let mut state = shared.state.lock().unwrap();
        loop {
            if let Some(done) = state.queue.take(id) {
                state.demand = None;
                shared.changed.notify_all();
                return done;
            }
            if state.closed {
                return Done::failed("HLS: the fetch thread is gone");
            }
            if state.running != Some(id) && !state.queue.waiting.contains_key(&id) {
                return Done::failed("HLS: unknown fetch request");
            }
            state.demand = Some(id);
            shared.changed.notify_all();
            state = shared.changed.wait(state).unwrap();
        }
    }
}

enum Mode {
    Inline { fetch: Box<dyn Fetch>, queue: Queue },
    Threaded(Endpoint),
}

pub(crate) struct Loader {
    mode: Mode,
    next_id: u64,
    clock: Arc<dyn Clock>,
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
    pub fn new(fetch: Box<dyn Fetch>, clock: Arc<dyn Clock>, threaded: bool, limit: usize) -> Self {
        let mode = if threaded {
            let shared = Arc::new(Shared::default());
            let worker = Endpoint(shared.clone());
            let worker_clock = clock.clone();
            let _ = std::thread::Builder::new()
                .name("oxideav-hls-fetch".into())
                .spawn(move || worker.run(fetch, worker_clock, limit));
            Mode::Threaded(Endpoint(shared))
        } else {
            Mode::Inline {
                fetch,
                queue: Queue::default(),
            }
        };
        Self {
            mode,
            next_id: 0,
            clock,
        }
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    pub fn buffered_bytes(&self) -> usize {
        match &self.mode {
            Mode::Inline { queue, .. } => queue.buffered,
            Mode::Threaded(worker) => worker.0.state.lock().unwrap().queue.buffered,
        }
    }

    pub fn start(&mut self, uri: String, range: Option<ByteRange>) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        match &mut self.mode {
            Mode::Inline { queue, .. } => {
                queue.waiting.insert(id, (uri, range));
            }
            Mode::Threaded(worker) => {
                let mut state = worker.0.state.lock().unwrap();
                state.queue.waiting.insert(id, (uri, range));
                worker.0.changed.notify_all();
            }
        }
        id
    }

    /// Inline only. The worker handles its own pending requests.
    pub fn run_one(&mut self) -> bool {
        let Mode::Inline { fetch, queue } = &mut self.mode else {
            return false;
        };
        let Some((id, (uri, range))) = queue.waiting.pop_first() else {
            return false;
        };
        queue.store(id, timed(&mut **fetch, &*self.clock, &uri, range));
        true
    }

    pub fn has_waiting(&self) -> bool {
        matches!(&self.mode, Mode::Inline { queue, .. } if !queue.waiting.is_empty())
    }

    pub fn wait(&mut self, id: u64) -> Done {
        match &mut self.mode {
            Mode::Inline { fetch, queue } => {
                if let Some(done) = queue.take(id) {
                    return done;
                }
                match queue.waiting.remove(&id) {
                    Some((uri, range)) => timed(&mut **fetch, &*self.clock, &uri, range),
                    None => Done::failed("HLS: unknown fetch request"),
                }
            }
            Mode::Threaded(worker) => worker.wait(id),
        }
    }

    pub fn cancel(&mut self, id: u64) {
        match &mut self.mode {
            Mode::Inline { queue, .. } => queue.cancel(id),
            Mode::Threaded(worker) => {
                let mut state = worker.0.state.lock().unwrap();
                state.queue.cancel(id);
                if state.running == Some(id) {
                    state.running = None;
                }
                worker.0.changed.notify_all();
            }
        }
    }

    pub fn fetch_now(
        &mut self,
        uri: &str,
        range: Option<ByteRange>,
    ) -> Result<(Vec<u8>, Option<String>)> {
        match &mut self.mode {
            Mode::Inline { fetch, .. } => fetch.fetch_located(uri, range),
            Mode::Threaded(_) => {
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
        Loader::new(
            Box::new(fetch),
            Arc::new(SystemClock::new()),
            threaded,
            usize::MAX,
        )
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
    fn threaded_fetches_in_order_and_handles_errors() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut l = loader(true, log.clone());
        let a = l.start("a".into(), None);
        let bad = l.start("bad".into(), None);
        let c = l.start("c".into(), None);
        let d = l.start("d".into(), None);
        assert_eq!(l.wait(c).bytes.unwrap(), b"c0");
        assert_eq!(l.wait(d).bytes.unwrap(), b"d0");
        assert_eq!(*log.lock().unwrap(), ["a", "bad", "c", "d"]);
        assert_eq!(l.buffered_bytes(), 2, "a is held, c was collected");
        assert_eq!(l.wait(a).bytes.unwrap(), b"a0");
        assert!(l.wait(bad).bytes.is_err());
        assert_eq!(l.buffered_bytes(), 0);
        assert_eq!(
            l.fetch_now("e", Some(ByteRange::new(1, 7))).unwrap().0,
            b"e7"
        );
        assert!(!l.has_waiting());
    }

    #[test]
    fn cancelled_fetches_never_reach_the_new_timeline() {
        use std::sync::mpsc;
        let (entered, start) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let fetch = move |uri: &str, _: Option<ByteRange>| {
            entered.send(uri.to_owned()).unwrap();
            if uri == "running" {
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            Ok(uri.as_bytes().to_vec())
        };
        let mut l = Loader::new(Box::new(fetch), Arc::new(SystemClock::new()), true, 10);
        let running = l.start("running".into(), None);
        let stale = l.start("stale".into(), None);
        assert_eq!(
            start.recv_timeout(Duration::from_secs(5)).unwrap(),
            "running"
        );
        l.cancel(running);
        l.cancel(stale);
        assert!(l.wait(stale).bytes.is_err());
        let wanted = l.start("new".into(), None);
        release.send(()).unwrap();
        assert_eq!(l.wait(wanted).bytes.unwrap(), b"new");
        assert_eq!(start.try_recv().unwrap(), "new");
        assert_eq!(l.buffered_bytes(), 0);
        assert!(l.wait(running).bytes.is_err());
    }

    #[test]
    fn byte_budget_pauses_the_worker_without_blocking_other_tracks() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let called = log.clone();
        let fetch = move |uri: &str, _: Option<ByteRange>| {
            called.lock().unwrap().push(uri.to_owned());
            Ok(uri.as_bytes().to_vec())
        };
        let mut l = Loader::new(Box::new(fetch), Arc::new(SystemClock::new()), true, 3);
        let large = l.start("video".into(), None);
        let later = l.start("more".into(), None);
        let needed = l.start("audio".into(), None);
        assert!(!l.run_one());
        assert_eq!(l.wait(needed).bytes.unwrap(), b"audio");
        assert_eq!(l.buffered_bytes(), 5);
        assert_eq!(*log.lock().unwrap(), ["video", "audio"]);
        l.cancel(large);
        // The worker must wake up without a wait on the next ticket.
        let Mode::Threaded(endpoint) = &l.mode else {
            unreachable!()
        };
        let (state, timeout) = endpoint
            .0
            .changed
            .wait_timeout_while(
                endpoint.0.state.lock().unwrap(),
                Duration::from_secs(5),
                |s| !s.queue.done.contains_key(&later),
            )
            .unwrap();
        assert!(!timeout.timed_out());
        assert_eq!(state.queue.buffered, 4);
        drop(state);
        assert_eq!(l.wait(later).bytes.unwrap(), b"more");
        assert_eq!(l.buffered_bytes(), 0);
    }

    #[test]
    fn zero_budget_defers_all_speculation() {
        let mut l = Loader::new(
            Box::new(|uri: &str, _: Option<ByteRange>| {
                assert_eq!(uri, "wanted");
                Ok(vec![9])
            }),
            Arc::new(SystemClock::new()),
            true,
            0,
        );
        let stale = l.start("skip".into(), None);
        assert_eq!(l.fetch_now("wanted", None).unwrap().0, [9]);
        l.cancel(stale);
        assert_eq!(l.buffered_bytes(), 0);
    }

    #[test]
    fn dropping_loader_does_not_wait_for_or_start_more_downloads() {
        use std::sync::mpsc;
        let (entered, start) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let fetch = move |uri: &str, _: Option<ByteRange>| {
            entered.send(uri.to_owned()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(Vec::new())
        };
        let mut l = Loader::new(Box::new(fetch), Arc::new(SystemClock::new()), true, 10);
        l.start("active".into(), None);
        l.start("skip".into(), None);
        assert_eq!(
            start.recv_timeout(Duration::from_secs(5)).unwrap(),
            "active"
        );
        drop(l);
        release.send(()).unwrap();
        assert_eq!(
            start.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn worker_failure_returns_an_error_instead_of_waiting_forever() {
        let mut l = Loader::new(
            Box::new(|_: &str, _: Option<ByteRange>| panic!("fetcher stopped")),
            Arc::new(SystemClock::new()),
            true,
            0,
        );
        assert!(l.fetch_now("first", None).is_err());
        assert!(l.fetch_now("again", None).is_err());
    }
}
