//! Thread-local scratch pooling for word-range diffing and line pairing.
//!
//! Keeps all pooled buffers strictly `'static` and clears them before use and on return. Active
//! trim hooks cap retained capacity at [`ACTIVE_TRIM_CAP`]; thread rest hooks drop the parked
//! scratch to `None` (zero retained scratch-buffer capacity, excluding Android's boxed TLS slot
//! storage).

use std::cell::{Cell, RefCell};

use rune::tls::thread_local;
use rune::{register_thread_rest_hook, register_thread_trim_hook};

use super::model::Line;
use super::words::WordDiffScratch;

/// Maximum element capacity kept warm per pooled vector after an active thread trim hook fires.
pub(super) const ACTIVE_TRIM_CAP: usize = 128;
/// Maximum element capacity kept warm per pooled vector between calls in steady state.
pub(super) const MAX_RETAINED_CAP: usize = 512;

/// Reusable `'static` scratch buffers shared across `word_diff`, `word_diff_ranges`, and
/// `pair_lines`.
#[derive(Default)]
pub(super) struct PooledDiffScratch {
    pub(super) word: WordDiffScratch,
    pub(super) run_old: Vec<Line>,
    pub(super) run_new: Vec<Line>,
}

/// Clears `vec` and shrinks its backing allocation to at most `max_cap`, falling back to
/// `Vec::new()` if the allocator retains more capacity than requested. Returns the retained
/// capacity.
#[inline]
pub(super) fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) -> usize {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap {
            *vec = Vec::new();
        }
    }
    vec.capacity()
}

impl PooledDiffScratch {
    fn clear_and_cap(&mut self, cap: usize) -> bool {
        let kept = self.word.clear_and_cap(cap)
            | clear_and_cap_vec(&mut self.run_old, cap)
            | clear_and_cap_vec(&mut self.run_new, cap);
        kept > 0
    }
}

thread_local! {
    pub(super) static DIFF_SCRATCH: RefCell<Option<PooledDiffScratch>> =
        const { RefCell::new(None) };
    pub(super) static REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    pub(super) static HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn take_parked_scratch() -> Option<PooledDiffScratch> {
    DIFF_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

fn park_scratch(scratch: PooledDiffScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    DIFF_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

pub(super) fn trim_diff_scratch() {
    let epoch = REST_EPOCH
        .try_with(|e| {
            let next = e.get().wrapping_add(1);
            e.set(next);
            next
        })
        .ok();
    let Some(mut scratch) = take_parked_scratch() else {
        return;
    };
    if let Some(epoch) = epoch
        && scratch.clear_and_cap(ACTIVE_TRIM_CAP)
    {
        park_scratch(scratch, epoch);
    }
}

pub(super) fn release_diff_scratch() {
    REST_EPOCH
        .try_with(|e| e.set(e.get().wrapping_add(1)))
        .ok();
    drop(take_parked_scratch());
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_diff_scratch);
    register_thread_rest_hook(release_diff_scratch);
}

/// RAII checkout guard carrying the per-checkout rest `epoch` so buffers taken before a trim or
/// rest are discarded on drop instead of repopulating the slot.
pub(super) struct DiffScratchGuard {
    pub(super) scratch: PooledDiffScratch,
    epoch: u64,
}

impl DiffScratchGuard {
    pub(super) fn checkout() -> Self {
        if !HOOKS_REGISTERED
            .try_with(|flag| flag.replace(true))
            .unwrap_or(true)
        {
            register_hooks();
        }
        let epoch = REST_EPOCH.try_with(Cell::get).unwrap_or(0);
        let scratch = match take_parked_scratch() {
            Some(mut parked) => {
                parked.clear_and_cap(usize::MAX);
                parked
            }
            None => PooledDiffScratch::default(),
        };
        Self { scratch, epoch }
    }
}

impl Drop for DiffScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let stale = self.epoch.wrapping_add(1);
        if REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(MAX_RETAINED_CAP) {
            park_scratch(scratch, self.epoch);
        }
    }
}

/// Runs `f` with a cleared [`PooledDiffScratch`] taken from TLS, or a fresh fallback on re-entry,
/// borrow contention, or TLS teardown.
pub(super) fn with_diff_scratch<R>(f: impl FnOnce(&mut PooledDiffScratch) -> R) -> R {
    let mut guard = DiffScratchGuard::checkout();
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}
