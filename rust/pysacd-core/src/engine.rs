//! The engine's worker pool, thread cap and writers' feed, ported from the pipeline in
//! `csrc/sacdconv.c` (the `engine_t` batch pool, `worker_main`, `take_batch` and `writer_run`).
//!
//! One reader thread fills batches, up to [`worker_count`] worker threads convert them in any
//! order, and the calling thread writes them in sequence order (the writers' feed). The pool of
//! batches is bounded (`workers * 2 + 4`), so the reader waits for the writer when it is ahead.
//! A run stops at the first error, on a panic, or when the cancel flag is set.
//!
//! The module is generic over the batch type: it knows nothing of frames, DSD or PCM. The
//! writers of `writers.rs` and the converters plug in as closures.

use std::any::Any;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

/// The most worker threads a run uses (`MAX_WORKERS` in the C engine).
pub const MAX_WORKERS: usize = 256;

/// How often a waiting thread looks at the cancel flag, which has no way to wake it.
const CANCEL_POLL: Duration = Duration::from_millis(100);

/// The worker threads for a request: `requested` if it is above 0, else `ncpus`; at least 1 and
/// at most [`MAX_WORKERS`]. The flag says the cap was applied (the caller logs a warning).
pub fn worker_count(requested: usize, ncpus: usize) -> (usize, bool) {
    let n = if requested > 0 { requested } else { ncpus }.max(1);
    if n > MAX_WORKERS {
        (MAX_WORKERS, true)
    } else {
        (n, false)
    }
}

/// Batches in the pool for `workers` threads (`npool` in the C engine).
pub fn pool_size(workers: usize) -> usize {
    workers * 2 + 4
}

/// The stage a progress report is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The reader has staged frames.
    Read,
    /// The writers have written frames.
    Write,
}

/// Progress callback: `(done, total, stage)`. Called from the reader and writer threads.
pub type ProgressFn<'a> = &'a (dyn Fn(u64, u64, Stage) + Sync);

/// Why a run did not finish.
#[derive(Debug, PartialEq, Eq)]
pub enum RunError<E> {
    /// The first error a reader, worker or writer returned.
    Failed(E),
    /// The cancel flag was set.
    Cancelled,
    /// A thread panicked; the message is its payload when that is text.
    Panicked(String),
    /// No thread could be started.
    Spawn(String),
}

/// Settings of a run.
pub struct Config<'a> {
    /// Worker threads wanted (0 for one per CPU), see [`worker_count`].
    pub threads: usize,
    /// CPUs of the host.
    pub ncpus: usize,
    /// The total the progress reports are measured against.
    pub total: u64,
    /// Set from outside to stop the run.
    pub cancel: &'a AtomicBool,
    /// Progress callback, if any.
    pub progress: Option<ProgressFn<'a>>,
}

struct Slot<B> {
    seq: u64,
    batch: B,
}

struct State<B, E> {
    free: Vec<B>,
    work: VecDeque<Slot<B>>,
    /// Converted batches, indexed by `seq % pool`.
    done: Vec<Option<Slot<B>>>,
    next_seq: u64,
    reader_done: bool,
    total_batches: u64,
    error: Option<RunError<E>>,
}

struct Shared<'a, B, E> {
    st: Mutex<State<B, E>>,
    cv_free: Condvar,
    cv_work: Condvar,
    cv_done: Condvar,
    cancel: &'a AtomicBool,
    progress: Option<ProgressFn<'a>>,
    total: u64,
}

impl<'a, B, E> Shared<'a, B, E> {
    fn lock(&self) -> MutexGuard<'_, State<B, E>> {
        // A panic is caught and recorded before it can poison the lock; if it did, the data is
        // still consistent for the purpose of stopping.
        self.st.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn stopping(&self, st: &State<B, E>) -> bool {
        st.error.is_some() || self.cancel.load(Ordering::Relaxed)
    }

    /// Record the first failure and wake every waiter.
    fn fail(&self, e: RunError<E>) {
        let mut st = self.lock();
        if st.error.is_none() {
            st.error = Some(e);
        }
        drop(st);
        self.cv_free.notify_all();
        self.cv_work.notify_all();
        self.cv_done.notify_all();
    }

    fn wait<'g>(&self, cv: &Condvar, g: MutexGuard<'g, State<B, E>>) -> MutexGuard<'g, State<B, E>> {
        cv.wait_timeout(g, CANCEL_POLL).unwrap_or_else(|p| p.into_inner()).0
    }

    fn report(&self, done: u64, stage: Stage) {
        if let Some(p) = self.progress {
            p(done, self.total, stage);
        }
    }
}

/// What the reader gets: free batches to fill and a way to hand them on.
pub struct Feed<'s, 'a, B, E> {
    sh: &'s Shared<'a, B, E>,
}

impl<'s, 'a, B, E> Feed<'s, 'a, B, E> {
    /// A free batch; blocks while the pool is empty. `None` when the run stops: the reader
    /// should return.
    pub fn take(&self) -> Option<B> {
        let mut st = self.sh.lock();
        loop {
            if self.sh.stopping(&st) {
                return None;
            }
            if let Some(b) = st.free.pop() {
                return Some(b);
            }
            st = self.sh.wait(&self.sh.cv_free, st);
        }
    }

    /// Hand a filled batch to the workers. Batches are written in the order they are submitted.
    pub fn submit(&self, batch: B) {
        let mut st = self.sh.lock();
        let seq = st.next_seq;
        st.next_seq += 1;
        st.work.push_back(Slot { seq, batch });
        drop(st);
        self.sh.cv_work.notify_one();
    }

    /// Report the reader's progress.
    pub fn report(&self, done: u64) {
        self.sh.report(done, Stage::Read);
    }

    /// True when the run is stopping (error or cancel).
    pub fn stopping(&self) -> bool {
        let st = self.sh.lock();
        self.sh.stopping(&st)
    }
}

fn panic_text(p: Box<dyn Any + Send>) -> String {
    match p.downcast::<String>() {
        Ok(s) => *s,
        Err(p) => match p.downcast::<&'static str>() {
            Ok(s) => (*s).to_string(),
            Err(_) => "panic".to_string(),
        },
    }
}

/// Run the pipeline.
///
/// * `make_batch` builds one pool batch (called `pool_size` times, before any thread starts).
/// * `reader` takes batches from the [`Feed`], fills them and submits them; it returns when the
///   input ends or `take` gives `None`.
/// * `make_worker` builds each worker's own state (a converter); an error stops the run.
/// * `work` converts one batch with that state.
/// * `write` consumes batches in submission order on the calling thread and returns the frames
///   it counted, which the progress callback gets as a running sum.
///
/// Returns `Ok(())` when the reader ended, every batch was written and nothing failed.
pub fn run<B, E, W>(
    cfg: &Config<'_>,
    mut make_batch: impl FnMut() -> B,
    reader: impl FnOnce(&Feed<'_, '_, B, E>) -> Result<(), E> + Send,
    make_worker: impl Fn() -> Result<W, E> + Sync,
    work: impl Fn(&mut W, &mut B) -> Result<(), E> + Sync,
    mut write: impl FnMut(&mut B) -> Result<u64, E>,
) -> Result<(), RunError<E>>
where
    B: Send,
    E: Send,
{
    let (workers, _capped) = worker_count(cfg.threads, cfg.ncpus);
    let pool = pool_size(workers);
    let sh = Shared {
        st: Mutex::new(State {
            free: (0..pool).map(|_| make_batch()).collect(),
            work: VecDeque::new(),
            done: (0..pool).map(|_| None).collect(),
            next_seq: 0,
            reader_done: false,
            total_batches: 0,
            error: None,
        }),
        cv_free: Condvar::new(),
        cv_work: Condvar::new(),
        cv_done: Condvar::new(),
        cancel: cfg.cancel,
        progress: cfg.progress,
        total: cfg.total,
    };
    let sh = &sh;
    let make_worker = &make_worker;
    let work = &work;

    thread::scope(|scope| {
        let mut started = 0usize;
        for i in 0..workers {
            let r = thread::Builder::new()
                .name(format!("pysacd-worker-{i}"))
                .spawn_scoped(scope, move || worker_main(sh, make_worker, work));
            if r.is_err() {
                break;
            }
            started += 1;
        }
        let reader_ok = started > 0
            && thread::Builder::new()
                .name("pysacd-reader".into())
                .spawn_scoped(scope, move || {
                    let r = catch_unwind(AssertUnwindSafe(|| reader(&Feed { sh })));
                    match r {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => sh.fail(RunError::Failed(e)),
                        Err(p) => sh.fail(RunError::Panicked(panic_text(p))),
                    }
                    let mut st = sh.lock();
                    st.reader_done = true;
                    st.total_batches = st.next_seq;
                    drop(st);
                    sh.cv_work.notify_all();
                    sh.cv_done.notify_all();
                })
                .is_ok();
        if !reader_ok {
            sh.fail(RunError::Spawn("cannot start threads".into()));
        } else {
            let r = catch_unwind(AssertUnwindSafe(|| writer_run(sh, &mut write)));
            if let Err(p) = r {
                sh.fail(RunError::Panicked(panic_text(p)));
            }
        }
        // Whatever ended the writer, nothing is left to feed the workers.
        let mut st = sh.lock();
        st.reader_done = true;
        drop(st);
        sh.cv_work.notify_all();
        sh.cv_free.notify_all();
    });

    let mut st = sh.lock();
    match st.error.take() {
        Some(e) => Err(e),
        None if sh.cancel.load(Ordering::Relaxed) => Err(RunError::Cancelled),
        None => Ok(()),
    }
}

fn worker_main<B, E, W>(
    sh: &Shared<'_, B, E>,
    make_worker: &(impl Fn() -> Result<W, E> + Sync),
    work: &(impl Fn(&mut W, &mut B) -> Result<(), E> + Sync),
) {
    let body = || -> Result<(), E> {
        let mut w = make_worker()?;
        loop {
            let mut slot = {
                let mut st = sh.lock();
                loop {
                    if sh.stopping(&st) {
                        return Ok(());
                    }
                    if let Some(s) = st.work.pop_front() {
                        break s;
                    }
                    if st.reader_done {
                        return Ok(());
                    }
                    st = sh.wait(&sh.cv_work, st);
                }
            };
            work(&mut w, &mut slot.batch)?;
            let mut st = sh.lock();
            let n = st.done.len() as u64;
            let idx = (slot.seq % n) as usize;
            st.done[idx] = Some(slot);
            drop(st);
            sh.cv_done.notify_all();
        }
    };
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => sh.fail(RunError::Failed(e)),
        Err(p) => sh.fail(RunError::Panicked(panic_text(p))),
    }
}

/// The writers' feed: batches in sequence order, each returned to the pool after it is written.
fn writer_run<B, E>(sh: &Shared<'_, B, E>, write: &mut impl FnMut(&mut B) -> Result<u64, E>) {
    let mut frames = 0u64;
    let mut seq = 0u64;
    loop {
        let mut slot = {
            let mut st = sh.lock();
            loop {
                let n = st.done.len() as u64;
                let idx = (seq % n) as usize;
                if st.done[idx].as_ref().is_some_and(|s| s.seq == seq) {
                    break st.done[idx].take().unwrap();
                }
                if sh.stopping(&st) || (st.reader_done && seq >= st.total_batches) {
                    return;
                }
                st = sh.wait(&sh.cv_done, st);
            }
        };
        match write(&mut slot.batch) {
            Ok(n) => {
                frames += n;
                sh.report(frames, Stage::Write);
            }
            Err(e) => {
                sh.fail(RunError::Failed(e));
                return;
            }
        }
        let mut st = sh.lock();
        st.free.push(slot.batch);
        drop(st);
        sh.cv_free.notify_one();
        seq += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    fn cfg<'a>(threads: usize, total: u64, cancel: &'a AtomicBool) -> Config<'a> {
        Config { threads, ncpus: 4, total, cancel, progress: None }
    }

    #[test]
    fn thread_cap() {
        assert_eq!(worker_count(0, 8), (8, false));
        assert_eq!(worker_count(0, 0), (1, false));
        assert_eq!(worker_count(3, 8), (3, false));
        assert_eq!(worker_count(1000, 8), (MAX_WORKERS, true));
        assert_eq!(pool_size(1), 6);
    }

    /// Batches are written in order whatever order the workers finish in.
    #[test]
    fn writes_in_order() {
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let r: Result<(), RunError<String>> = run(
            &cfg(4, 200, &cancel),
            || 0u64,
            |feed| {
                for i in 0..200u64 {
                    if feed.take().is_none() {
                        return Ok(());
                    }
                    feed.submit(i);
                }
                Ok(())
            },
            || Ok(()),
            |_, b| {
                if *b % 3 == 0 {
                    thread::sleep(Duration::from_millis(2));
                }
                *b += 1000;
                Ok(())
            },
            |b| {
                seen.push(*b);
                Ok(1)
            },
        );
        assert_eq!(r, Ok(()));
        assert_eq!(seen, (1000..1200).collect::<Vec<_>>());
    }

    #[test]
    fn progress_sums() {
        let cancel = AtomicBool::new(false);
        let last = AtomicU64::new(0);
        let cb = |done: u64, total: u64, stage: Stage| {
            if stage == Stage::Write {
                assert_eq!(total, 10);
                last.store(done, Ordering::SeqCst);
            }
        };
        let mut c = cfg(2, 10, &cancel);
        c.progress = Some(&cb);
        let r: Result<(), RunError<()>> = run(
            &c,
            || 0u8,
            |feed| {
                for _ in 0..10 {
                    let Some(b) = feed.take() else { return Ok(()) };
                    feed.submit(b);
                }
                Ok(())
            },
            || Ok(()),
            |_, _| Ok(()),
            |_| Ok(1),
        );
        assert_eq!(r, Ok(()));
        assert_eq!(last.load(Ordering::SeqCst), 10);
    }

    #[test]
    fn worker_error_stops() {
        let cancel = AtomicBool::new(false);
        let r: Result<(), RunError<&str>> = run(
            &cfg(2, 0, &cancel),
            || 0u32,
            |feed| {
                for i in 0..1000 {
                    if feed.take().is_none() {
                        return Ok(());
                    }
                    feed.submit(i);
                }
                Ok(())
            },
            || Ok(()),
            |_, b| if *b == 5 { Err("boom") } else { Ok(()) },
            |_| Ok(0),
        );
        assert_eq!(r, Err(RunError::Failed("boom")));
    }

    #[test]
    fn writer_error_stops_reader() {
        let cancel = AtomicBool::new(false);
        let r: Result<(), RunError<&str>> = run(
            &cfg(1, 0, &cancel),
            || (),
            |feed| {
                // would block for ever on a full pool if the stop did not wake it
                while let Some(b) = feed.take() {
                    feed.submit(b);
                }
                Ok(())
            },
            || Ok(()),
            |_, _| Ok(()),
            |_| Err("disk full"),
        );
        assert_eq!(r, Err(RunError::Failed("disk full")));
    }

    #[test]
    fn cancel_stops() {
        let cancel = AtomicBool::new(false);
        let r: Result<(), RunError<()>> = run(
            &cfg(2, 0, &cancel),
            || (),
            |feed| {
                while let Some(b) = feed.take() {
                    feed.submit(b);
                }
                Ok(())
            },
            || Ok(()),
            |_, _| Ok(()),
            |_| {
                cancel.store(true, Ordering::SeqCst);
                Ok(0)
            },
        );
        assert_eq!(r, Err(RunError::Cancelled));
    }

    #[test]
    fn panic_is_an_error() {
        let cancel = AtomicBool::new(false);
        let r: Result<(), RunError<()>> = run(
            &cfg(2, 0, &cancel),
            || (),
            |feed| {
                while let Some(b) = feed.take() {
                    feed.submit(b);
                }
                Ok(())
            },
            || Ok(()),
            |_, _| panic!("bad frame"),
            |_| Ok(0),
        );
        assert_eq!(r, Err(RunError::Panicked("bad frame".into())));
    }

    #[test]
    fn worker_setup_error() {
        let cancel = AtomicBool::new(false);
        let r: Result<(), RunError<&str>> = run(
            &cfg(2, 0, &cancel),
            || (),
            |_| Ok(()),
            || Err::<(), _>("no converter"),
            |_, _| Ok(()),
            |_| Ok(0),
        );
        assert_eq!(r, Err(RunError::Failed("no converter")));
    }
}
