//! The process-wide click handler and the delivery of clicks to it.

#[cfg(any(target_os = "macos", test))]
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use crate::Click;
#[cfg(any(target_os = "ios", test))]
use crate::ios_format;

/// Shared rather than owned, so a click takes its handler out from under the lock instead of
/// running it there: the handler is free to call `on_click` itself.
pub(super) type Handler = Arc<dyn Fn(Click) + Send + Sync>;

pub(super) fn handler() -> &'static Mutex<Option<Handler>> {
    static HANDLER: OnceLock<Mutex<Option<Handler>>> = OnceLock::new();
    HANDLER.get_or_init(|| Mutex::new(None))
}

#[cfg(any(target_os = "ios", test))]
pub(super) fn pending() -> &'static Mutex<ios_format::ClickInbox> {
    static PENDING: OnceLock<Mutex<ios_format::ClickInbox>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(ios_format::ClickInbox::default()))
}

/// Runs `f`, which a platform callback calls, catching a panic so it never unwinds through the
/// foreign frame that delivered the click; `on_panic` stands in for its answer. `what` names the
/// callback in the one line written to stderr.
#[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
pub(super) fn caught<T>(what: &str, on_panic: T, f: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(_) => {
            eprintln!("rune-notify: {what} panicked");
            on_panic
        }
    }
}

#[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
pub(super) fn deliver(click: Click) {
    // Cloned out and the guard dropped before the handler runs: a handler that calls `on_click`
    // (or anything else that takes this lock) would otherwise wait on the lock this thread holds.
    let handler = handler().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(f) = handler else { return };
    // A click arrives inside a platform callback (`extern "C"` on Apple platforms,
    // `extern "system"` on Windows): a panic must not unwind across it, so it is logged and the
    // click is dropped.
    caught("a click handler", (), || f(click));
}

/// Delivers `click` immediately when a handler is registered, or buffers it in FIFO order until
/// `on_click` runs. Always acquires `handler()` before `pending()` (matching `on_click`) so a
/// tap racing with `on_click` is never lost and never deadlocks.
#[cfg(any(target_os = "ios", test))]
pub(super) fn deliver_or_buffer(click: Click, dedup_key: Option<String>) {
    let target = {
        let h = handler().lock().unwrap_or_else(|e| e.into_inner());
        let mut q = pending().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = dedup_key
            && !q.record_seen(key)
        {
            return;
        }
        match h.as_ref() {
            Some(f) => Some((Arc::clone(f), click)),
            None => {
                q.push_unchecked(click);
                None
            }
        }
    };
    if let Some((f, click)) = target {
        caught("a click handler", (), || f(click));
    }
}

/// Maximum number of in-flight notification post generations tracked at once so pending state
/// stays strictly bounded even if authorization callbacks stall across thousands of unique IDs.
#[cfg(any(target_os = "macos", test))]
pub(crate) const PENDING_GENERATIONS_MAX: usize = 512;

/// Bounded per-notification-ID monotonic generation tracker for asynchronous notification posts
/// (such as macOS `UNUserNotificationCenter::requestAuthorizationWithOptions:completionHandler:`).
///
/// Each `post(id)` mints a strictly newer generation for `id`, superseding any earlier in-flight
/// post with the same `id`. Calling `remove(id)` invalidates `id`'s active generation so a stale
/// authorization callback that finishes later skips submitting the removed notification.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug)]
pub(crate) struct PendingGenerations {
    cap: usize,
    next_seq: u64,
    by_id: HashMap<Arc<str>, u64>,
    by_seq: BTreeMap<u64, Arc<str>>,
}

#[cfg(any(target_os = "macos", test))]
impl PendingGenerations {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            cap,
            next_seq: 1,
            by_id: HashMap::new(),
            by_seq: BTreeMap::new(),
        }
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        if self.next_seq == 0 {
            self.next_seq = 1;
        }
        seq
    }

    /// Mints a new generation for `id`, superseding any earlier in-flight post with the same `id`.
    /// When at capacity, evicts the oldest tracked generation so memory usage stays bounded.
    pub(crate) fn post(&mut self, id: &str) -> u64 {
        if self.cap == 0 {
            return 0;
        }
        let seq = self.alloc_seq();
        let key: Arc<str> = Arc::from(id);
        if let Some(old_seq) = self.by_id.insert(Arc::clone(&key), seq) {
            self.by_seq.remove(&old_seq);
        }
        self.by_seq.insert(seq, key);
        while self.by_id.len() > self.cap {
            let Some((_, oldest_id)) = self.by_seq.pop_first() else {
                break;
            };
            self.by_id.remove(&oldest_id);
        }
        seq
    }

    /// Invalidates any in-flight post for `id` so its completion callback will skip submission.
    pub(crate) fn remove(&mut self, id: &str) {
        if let Some(old_seq) = self.by_id.remove(id) {
            self.by_seq.remove(&old_seq);
        }
    }

    /// Returns `true` when `seq` is still the active in-flight generation for `id`.
    pub(crate) fn is_current(&self, id: &str, seq: u64) -> bool {
        seq != 0 && self.by_id.get(id) == Some(&seq)
    }

    /// Consumes `(id, seq)` if it is still the active generation, returning `true` when the
    /// callback should proceed to submit the notification and `false` when it was cancelled by
    /// `remove(id)`, superseded by a newer `post(id)`, or evicted.
    pub(crate) fn complete(&mut self, id: &str, seq: u64) -> bool {
        if !self.is_current(id, seq) {
            return false;
        }
        self.by_id.remove(id);
        self.by_seq.remove(&seq);
        true
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        debug_assert_eq!(self.by_id.len(), self.by_seq.len());
        self.by_id.len()
    }
}

#[cfg(any(target_os = "macos", test))]
impl Default for PendingGenerations {
    fn default() -> Self {
        Self::new(PENDING_GENERATIONS_MAX)
    }
}
