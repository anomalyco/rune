//! Background spellcheck worker thread and per-thread result queues.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};

/// Per-thread delivery queue shared between a thread's `Words` cache and in-flight worker jobs.
pub(super) type Inbox = Arc<Mutex<DoneQueue>>;

/// Words to check: the generation they're for, the caller's inbox, and the window to wake.
pub(super) struct Job {
    pub(super) generation: u64,
    pub(super) words: Vec<String>,
    pub(super) inbox: Inbox,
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

pub(super) static ARRIVED: AtomicU64 = AtomicU64::new(0);
static JOBS: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();

#[cfg(all(test, target_os = "windows"))]
pub(super) fn is_started() -> bool { JOBS.get().is_some() }

pub(super) fn ask(generation: u64, words: Vec<String>, inbox: &Inbox, wake: Option<&Arc<rune_core::live::Wake>>) {
    if words.is_empty() { return; }
    let jobs = JOBS.get_or_init(|| {
        let (send, take) = mpsc::channel::<Job>();
        std::thread::Builder::new().name("rune-spell".into()).spawn(move || run(take)).ok().map(|_| send)
    });
    if let Some(send) = jobs {
        send.send(Job { generation, words, inbox: Arc::clone(inbox), wake: wake.map(Arc::downgrade) }).ok();
    }
}

/// Drops jobs older than `current_generation()`, deduplicates remaining words for one `check`
/// call, routes each live job's results into its own inbox preserving `job.generation`, and
/// calls `on_arrived` + wakes only jobs that received misspelled spans.
pub(super) fn process_batch(
    mut jobs: Vec<Job>,
    current_generation: impl Fn() -> u64,
    check: impl FnOnce(&[&str]) -> Vec<(Box<str>, super::Parts)>,
    on_arrived: impl FnOnce(),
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
    // changes what a window shows, so only that draws it again. The others are taken when the
    // window next builds (`take_done`).
    let mut any_marks = false;
    let mut wakes: Vec<Arc<rune_core::live::Wake>> = Vec::new();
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
            job.inbox.lock().unwrap_or_else(|e| e.into_inner()).push_batch(job.generation, batch);
        }
        if marks {
            any_marks = true;
            if let Some(wake) = job.wake.and_then(|w| w.upgrade()) { wakes.push(wake); }
        }
    }
    if any_marks {
        on_arrived();
        for wake in wakes { wake.notify(); }
    }
}

fn run(take: mpsc::Receiver<Job>) {
    while let Ok(first) = take.recv() {
        // A burst of keys asks for each word they made: check what's waiting in one call.
        let mut jobs = vec![first];
        jobs.extend(take.try_iter());
        process_batch(jobs, super::generation, |words| super::check_words(words), || {
            // The count a window's next frame compares to draw again (`pause::tick`): only what
            // marks a word counts.
            ARRIVED.fetch_add(1, Ordering::AcqRel);
        });
    }
}
