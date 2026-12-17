//! Background spellcheck worker thread and per-thread result queues.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};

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

static JOBS: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();

#[cfg(all(test, target_os = "windows"))]
pub(super) fn is_started() -> bool { JOBS.get().is_some() }

pub(super) fn ask(generation: u64, words: Vec<String>, inbox: &Arc<Inbox>, wake: Option<&Arc<rune_core::live::Wake>>) {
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

fn run(take: mpsc::Receiver<Job>) {
    while let Ok(first) = take.recv() {
        // A burst of keys asks for each word they made: check what's waiting in one call.
        let mut jobs = vec![first];
        jobs.extend(take.try_iter());
        process_batch(jobs, super::generation, |words| super::check_words(words));
    }
}
