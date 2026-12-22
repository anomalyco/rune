//! Background spellcheck worker thread and per-thread result queues.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, TryLockError, Weak, mpsc};
use std::time::Duration;

/// Per-thread delivery inbox shared between a thread's `Words` cache and in-flight worker jobs.
pub(crate) struct Inbox {
    arrived: AtomicBool,
    queue: Mutex<DoneQueue>,
}

impl Inbox {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            arrived: AtomicBool::new(false),
            queue: Mutex::new(DoneQueue::new()),
        })
    }

    pub(super) fn push_batch(&self, generation: u64, found: Vec<(Box<str>, super::Parts)>) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).push_batch(generation, found);
    }

    pub(super) fn take_all(&self) -> Vec<(u64, Box<str>, super::Parts)> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).take_all()
    }

    pub(super) fn mark_arrived(&self) {
        self.arrived.store(true, Ordering::Release);
    }

    pub(super) fn take_arrived(&self) -> bool {
        self.arrived.load(Ordering::Acquire) && self.arrived.swap(false, Ordering::AcqRel)
    }
}

/// Words to check: the generation they're for, the caller's inbox, and the window to wake.
pub(super) struct Job {
    pub(super) generation: u64,
    pub(super) words: Vec<String>,
    pub(super) inbox: Arc<Inbox>,
    pub(super) wake: Option<Weak<rune_core::live::Wake>>,
}

/// Pending worker results paired with their `rune.spell.caches` lease so background arrivals
/// and UI-thread drains stay balanced under the same lock.
pub(super) struct DoneQueue {
    items: Vec<(u64, Box<str>, super::Parts)>,
    payload_bytes: usize,
    pub(super) gauge: procwatch::Lease,
}

impl DoneQueue {
    pub(super) const fn new() -> Self {
        Self { items: Vec::new(), payload_bytes: 0, gauge: procwatch::Lease::empty(&super::SPELL_CACHES_GAUGE) }
    }

    pub(super) fn backing_bytes(&self) -> usize {
        self.items.capacity().saturating_mul(std::mem::size_of::<(u64, Box<str>, super::Parts)>()).saturating_add(self.payload_bytes)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() { self.gauge.set(self.backing_bytes()); }
    }

    pub(super) fn push_batch(&mut self, generation: u64, found: Vec<(Box<str>, super::Parts)>) {
        for (word, parts) in found {
            if procwatch::gauges_enabled() {
                self.payload_bytes = self.payload_bytes.saturating_add(word.len()).saturating_add(super::parts_bytes(&parts));
            }
            self.items.push((generation, word, parts));
        }
        self.sync_gauge();
    }

    pub(super) fn take_all(&mut self) -> Vec<(u64, Box<str>, super::Parts)> {
        let taken = std::mem::take(&mut self.items);
        self.payload_bytes = 0;
        self.sync_gauge();
        taken
    }
}

/// Idle period before the worker exits on non-Windows targets or drops cached COM checkers and
/// switches to a blocking receive on Windows.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) enum Cmd {
    Job(Job),
    Rest,
}

pub(super) enum ExitOutcome {
    Exit,
    Continue(Job),
}

struct WorkerHandle {
    id: u64,
    send: mpsc::Sender<Cmd>,
}

struct WorkerState {
    next_id: u64,
    active: Option<WorkerHandle>,
}

static REST_HOOK: Once = Once::new();
static JOBS: Mutex<WorkerState> = Mutex::new(WorkerState { next_id: 1, active: None });

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn is_started() -> bool { JOBS.lock().unwrap_or_else(|e| e.into_inner()).active.is_some() }

fn spawn_locked(state: &mut WorkerState) -> Option<&mpsc::Sender<Cmd>> {
    let id = state.next_id;
    let (send, take) = mpsc::channel::<Cmd>();
    std::thread::Builder::new().name("rune-spell".into()).spawn(move || run(id, take)).ok()?;
    state.next_id = id.wrapping_add(1).max(1);
    Some(&state.active.insert(WorkerHandle { id, send }).send)
}

pub(super) fn on_global_rest() {
    let guard = match JOBS.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    };
    if let Some(state) = guard {
        if let Some(handle) = &state.active {
            handle.send.send(Cmd::Rest).ok();
        }
    }
    #[cfg(all(target_os = "linux", feature = "hunspell"))]
    super::linux::clear_dicts_on_rest();
}

/// Enqueues `words` on the background worker, spawning or replacing it once if needed. Returns
/// `true` only when the batch was accepted by a live worker channel.
pub(super) fn ask(generation: u64, words: Vec<String>, inbox: &Arc<Inbox>, wake: Option<&Arc<rune_core::live::Wake>>) -> bool {
    if words.is_empty() { return false; }
    REST_HOOK.call_once(|| rune_core::rest_hooks::register_global_rest_hook(on_global_rest));
    let job = Job { generation, words, inbox: Arc::clone(inbox), wake: wake.map(Arc::downgrade) };
    let mut state = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let job = if let Some(handle) = &state.active {
        match handle.send.send(Cmd::Job(job)) {
            Ok(()) => return true,
            Err(mpsc::SendError(Cmd::Job(job))) => {
                state.active = None;
                job
            }
            Err(mpsc::SendError(Cmd::Rest)) => return false,
        }
    } else {
        job
    };
    let Some(send) = spawn_locked(&mut state) else { return false; };
    if send.send(Cmd::Job(job)).is_ok() {
        return true;
    }
    state.active = None;
    false
}

/// Drops jobs older than `current_generation()`, deduplicates remaining words for one `check`
/// call, routes each live job's results into its own inbox preserving `job.generation`, and
/// sets the per-inbox arrival flag and wakes only jobs that received misspelled spans.
pub(super) fn process_batch(
    mut jobs: Vec<Job>,
    current_generation: impl Fn() -> u64,
    check: impl FnOnce(&[&str]) -> Vec<(Box<str>, super::Parts)>,
) {
    let before = current_generation();
    jobs.retain(|j| j.generation >= before && !j.words.is_empty());
    let mut unique: Vec<&str> = jobs.iter().flat_map(|j| j.words.iter().map(String::as_str)).collect();
    rune_core::sort::small_sort_unstable_by(&mut unique, |a, b| a < b);
    unique.dedup();
    if unique.is_empty() { return; }
    let results: HashMap<Box<str>, super::Parts> = check(&unique).into_iter().collect();
    let latest = current_generation();
    // A word still out draws unmarked, as a correct one does: only an answer that marks one
    // changes what a window shows, so only that flags arrival and draws it again. The others are
    // taken when the window next builds (`take_done`).
    for job in jobs {
        if job.generation < latest { continue; }
        let mut batch = Vec::with_capacity(job.words.len());
        let mut marks = false;
        for word in job.words {
            if let Some(parts) = results.get(word.as_str()) {
                if !parts.is_empty() { marks = true; }
                batch.push((word.into_boxed_str(), parts.clone()));
            }
        }
        if !batch.is_empty() {
            job.inbox.push_batch(job.generation, batch);
        }
        if marks {
            job.inbox.mark_arrived();
            if let Some(wake) = job.wake.and_then(|w| w.upgrade()) { wake.notify(); }
        }
    }
}

fn drain_batch(first: Cmd, take: &mpsc::Receiver<Cmd>) -> (Vec<Job>, bool) {
    let mut jobs = Vec::new();
    let mut rest = false;
    for cmd in std::iter::once(first).chain(take.try_iter()) {
        match cmd {
            Cmd::Job(job) => {
                jobs.push(job);
                rest = false;
            }
            Cmd::Rest => rest = true,
        }
    }
    (jobs, rest)
}

fn clear_backend_on_rest() {
    #[cfg(target_os = "windows")]
    super::platform::clear_checkers_current_thread();
    #[cfg(all(target_os = "linux", feature = "hunspell"))]
    super::linux::clear_dicts_on_rest();
}

/// Checks `take` while holding `JOBS` so a job submitted concurrently with timeout or `Cmd::Rest`
/// is never lost; clears `state.active` only when the queue is empty and `id` still matches.
pub(super) fn try_claim_exit(id: u64, take: &mpsc::Receiver<Cmd>) -> ExitOutcome {
    let dropped = {
        let mut state = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match take.try_recv() {
                Ok(Cmd::Job(job)) => return ExitOutcome::Continue(job),
                Ok(Cmd::Rest) => continue,
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
            }
        }
        if state.active.as_ref().is_some_and(|handle| handle.id == id) {
            state.active.take()
        } else {
            None
        }
    };
    drop(dropped);
    ExitOutcome::Exit
}

/// Worker command loop. When `keep_alive` is `true` (Windows, where tearing down the COM apartment
/// thread can deadlock `ISpellChecker`), the thread clears cached checkers on timeout or `Cmd::Rest`
/// and transitions to a blocking `recv()` until the next job arrives so it never wakes periodically.
/// When `keep_alive` is `false`, the thread exits via `try_exit` on timeout or `Cmd::Rest`.
pub(super) fn run_with(
    take: mpsc::Receiver<Cmd>,
    timeout: Duration,
    keep_alive: bool,
    mut on_batch: impl FnMut(Vec<Job>),
    mut on_rest: impl FnMut(),
    mut try_exit: impl FnMut(&mpsc::Receiver<Cmd>) -> ExitOutcome,
) {
    let mut pending: Option<Cmd> = None;
    let mut warm = false;
    loop {
        let first = match pending.take() {
            Some(cmd) => cmd,
            None => {
                let next = if keep_alive && !warm {
                    take.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                } else {
                    take.recv_timeout(timeout)
                };
                match next {
                    Ok(cmd) => cmd,
                    Err(mpsc::RecvTimeoutError::Timeout) if keep_alive => {
                        on_rest();
                        warm = false;
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) if keep_alive => return,
                    Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {
                        match try_exit(&take) {
                            ExitOutcome::Continue(job) => Cmd::Job(job),
                            ExitOutcome::Exit => return,
                        }
                    }
                }
            }
        };
        // A burst of keys asks for each word they made: check what's waiting in one call.
        let (jobs, rest) = drain_batch(first, &take);
        if !jobs.is_empty() {
            on_batch(jobs);
            warm = true;
        }
        if rest {
            if !keep_alive || warm {
                on_rest();
                warm = false;
            }
            if !keep_alive {
                match try_exit(&take) {
                    ExitOutcome::Continue(job) => pending = Some(Cmd::Job(job)),
                    ExitOutcome::Exit => return,
                }
            }
        }
    }
}

fn run(id: u64, take: mpsc::Receiver<Cmd>) {
    run_with(
        take,
        IDLE_TIMEOUT,
        cfg!(target_os = "windows"),
        |jobs| process_batch(jobs, super::generation, |words| super::check_words(words)),
        clear_backend_on_rest,
        |rx| try_claim_exit(id, rx),
    );
}
