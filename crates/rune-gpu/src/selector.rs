//! Process-wide startup GPU adapter selector and policy invalidation epoch.
//!
//! Lets apps inspect candidate [`crate::AdapterInfo`] entries and pick a preferred adapter index
//! without mutating `WGPU_ADAPTER_NAME`, while preserving user `WGPU_ADAPTER_NAME` overrides and
//! falling back cleanly to Rune's automatic selection when the selector returns `None` or an
//! out-of-bounds/incompatible index.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Process-wide callback that chooses a candidate GPU adapter index from Rune's enumerated
/// [`crate::AdapterInfo`] list.
pub type AdapterSelector = Arc<dyn Fn(&[crate::AdapterInfo]) -> Option<usize> + Send + Sync>;

static SELECTOR: Mutex<Option<AdapterSelector>> = Mutex::new(None);
static POLICY_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Installs `select` as the process-wide startup GPU adapter selector for adapters chosen from
/// now on.
pub fn set(select: impl Fn(&[crate::AdapterInfo]) -> Option<usize> + Send + Sync + 'static) {
    let previous = SELECTOR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(Arc::new(select));
    drop(previous);
}

/// Clears any installed process-wide startup GPU adapter selector.
///
/// Returns `true` when a selector was previously installed, so callers with a prewarmed or parked
/// GPU can restart or discard it.
pub fn clear() -> bool {
    let previous = SELECTOR.lock().unwrap_or_else(|e| e.into_inner()).take();
    let had = previous.is_some();
    drop(previous);
    had
}

/// Returns a clone of the currently installed selector, releasing the lock before invoking it.
pub fn current() -> Option<AdapterSelector> {
    SELECTOR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Whether a process-wide startup GPU adapter selector is currently installed.
pub fn is_set() -> bool {
    SELECTOR.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Current monotonic GPU selection/creation policy epoch.
pub fn policy_epoch() -> u64 {
    POLICY_EPOCH.load(Ordering::Acquire)
}

/// Advances the monotonic GPU selection/creation policy epoch so parked or cached GPUs created
/// under an older policy are discarded instead of reused.
pub fn bump_policy_epoch() -> u64 {
    POLICY_EPOCH.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
}

/// Whether a parked GPU stamped at `(parked_epoch, gpu_epoch)` is stale under `current_epoch`.
pub const fn is_policy_epoch_stale(parked_epoch: u64, gpu_epoch: u64, current_epoch: u64) -> bool {
    parked_epoch != current_epoch || gpu_epoch != current_epoch
}