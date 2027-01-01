//! Thread-local storage backing [`DragImage::el`](rune_transfer::drag_out::DragImage::el).
//!
//! `El` is `!Send + !Sync`, while `DragImage` and `DragItem` live in `rune-transfer` and stay
//! `Send + Sync`. Storing detached `El` trees in a per-thread table keyed by a refcounted
//! [`DeferredDragImage`] token keeps everything in safe Rust with no wrapper duplication.

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::ThreadId;

use rune_transfer::drag_out::{DeferredDragImage, DragImageEl};

use crate::El;

/// Upper bound on queued cross-thread release IDs in case an owning thread exits before a handle
/// sent to another thread is dropped.
const MAX_STALE_IDS: usize = 4096;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static HAS_STALE: AtomicBool = AtomicBool::new(false);
static STALE_IDS: Mutex<Vec<(ThreadId, u64)>> = Mutex::new(Vec::new());

struct Store {
    owner: Option<ThreadId>,
    entries: Vec<(u64, El)>,
}

impl Store {
    const fn new() -> Self {
        Self { owner: None, entries: Vec::new() }
    }

    fn reap_stale(&mut self) {
        if !HAS_STALE.load(Ordering::Acquire) {
            return;
        }
        let me = *self.owner.get_or_insert_with(|| std::thread::current().id());
        let mut stale = STALE_IDS.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < stale.len() {
            if stale[i].0 == me {
                let (_, id) = stale.swap_remove(i);
                if let Some(pos) = self.entries.iter().position(|(k, _)| *k == id) {
                    self.entries.swap_remove(pos);
                }
            } else {
                i += 1;
            }
        }
        if stale.is_empty() {
            HAS_STALE.store(false, Ordering::Release);
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Some(me) = self.owner
            && HAS_STALE.load(Ordering::Acquire)
        {
            let mut stale = STALE_IDS.lock().unwrap_or_else(|e| e.into_inner());
            stale.retain(|(t, _)| *t != me);
            if stale.is_empty() {
                HAS_STALE.store(false, Ordering::Release);
            }
        }
    }
}

rune_core::tls::thread_local! {
    static PENDING_ELS: RefCell<Store> = const { RefCell::new(Store::new()) };
}

fn push_stale(owner: ThreadId, id: u64) {
    let mut stale = STALE_IDS.lock().unwrap_or_else(|e| e.into_inner());
    if stale.len() < MAX_STALE_IDS {
        stale.push((owner, id));
        HAS_STALE.store(true, Ordering::Release);
    }
}

fn release(id: u64, owner: ThreadId) {
    let handled = PENDING_ELS.try_with(|cell| {
        if let Ok(mut store) = cell.try_borrow_mut() {
            if let Some(pos) = store.entries.iter().position(|(k, _)| *k == id) {
                store.entries.swap_remove(pos);
                return true;
            }
            // If we are on the owning thread and the entry is already absent, nothing to queue.
            return store.owner == Some(owner);
        }
        false
    });
    match handled {
        Ok(true) => {}
        Ok(false) => push_stale(owner, id),
        // TLS is already being torn down on this thread; if it owned the entry, `Store::drop`
        // already released the `El`.
        Err(_) => {}
    }
}

impl DragImageEl for El {
    fn into_deferred_drag_image(self) -> DeferredDragImage {
        crate::el::used::mark_subtree_capture();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        PENDING_ELS.with(|cell| {
            let mut store = cell.borrow_mut();
            store.owner.get_or_insert_with(|| std::thread::current().id());
            store.reap_stale();
            store.entries.push((id, self));
        });
        DeferredDragImage::new(id, release)
    }
}

/// Removes and returns the deferred [`El`] when `handle` is the sole remaining clone, or clones it
/// when other handles still reference the same tree. Returns `None` if called from a different
/// thread than the one that created `handle` or if the entry was already consumed.
pub fn take_or_clone(handle: &DeferredDragImage) -> Option<El> {
    PENDING_ELS
        .try_with(|cell| {
            let mut store = cell.try_borrow_mut().ok()?;
            store.reap_stale();
            let pos = store.entries.iter().position(|(k, _)| *k == handle.id())?;
            if handle.is_unique() {
                handle.mark_taken();
                Some(store.entries.swap_remove(pos).1)
            } else {
                Some(store.entries[pos].1.clone())
            }
        })
        .ok()
        .flatten()
}

/// Reaps any cross-thread releases for the current thread and returns the number of deferred
/// `El` trees still stored on it (for tests).
#[doc(hidden)]
pub fn pending_count_for_test() -> usize {
    PENDING_ELS
        .try_with(|cell| {
            let mut store = cell.borrow_mut();
            store.reap_stale();
            store.entries.len()
        })
        .unwrap_or(0)
}
