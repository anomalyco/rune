//! Pure-Rust hash-capacity helper, thread-local rest/trim hook registries, and monotonic window
//! request ordering shared between `rune-core` and `rune`.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

crate::tls::thread_local! {
    /// Thread-shared font-independent rest callbacks; fired only once every live runtime rests.
    static REST_HOOKS: RefCell<Vec<fn()>> = const { RefCell::new(Vec::new()) };
    /// Thread-shared font-independent soft-trim callbacks; fired on active `trim_unused` and
    /// when a resting runtime leaves another sibling runtime active on this thread.
    static TRIM_HOOKS: RefCell<Vec<fn()>> = const { RefCell::new(Vec::new()) };
    /// Re-entrancy guard preventing nested `run_thread_trim_hooks` calls from re-invoking
    /// earlier hooks from index 0.
    static IN_TRIM_HOOKS: Cell<bool> = const { Cell::new(false) };
}

static HAS_GLOBAL_REST_HOOKS: AtomicBool = AtomicBool::new(false);
static GLOBAL_REST_HOOKS: OnceLock<Mutex<Vec<fn()>>> = OnceLock::new();
static HAS_GLOBAL_TRIM_HOOKS: AtomicBool = AtomicBool::new(false);
static GLOBAL_TRIM_HOOKS: OnceLock<Mutex<Vec<fn()>>> = OnceLock::new();

fn register_global_hook(has: &AtomicBool, hooks: &OnceLock<Mutex<Vec<fn()>>>, hook: fn()) {
    let mut list = hooks
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !list.iter().any(|&f| std::ptr::fn_addr_eq(f, hook)) {
        list.push(hook);
        has.store(true, Ordering::Release);
    }
}

fn run_global_hooks(has: &AtomicBool, hooks: &OnceLock<Mutex<Vec<fn()>>>) {
    if !has.load(Ordering::Acquire) {
        return;
    }
    let Some(mutex) = hooks.get() else {
        return;
    };
    let snapshot = mutex.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for f in snapshot {
        f();
    }
}

/// Registers a process-global cache rest callback invoked after thread-local rest hooks on any
/// thread (for example GPU pools created on a background handover worker thread that has exited).
#[doc(hidden)]
pub fn register_global_rest_hook(hook: fn()) {
    register_global_hook(&HAS_GLOBAL_REST_HOOKS, &GLOBAL_REST_HOOKS, hook);
}

/// Registers a process-global cache trim callback invoked after thread-local trim hooks on any
/// thread (for example GPU pools created on a background handover worker thread that has exited).
#[doc(hidden)]
pub fn register_global_trim_hook(hook: fn()) {
    register_global_hook(&HAS_GLOBAL_TRIM_HOOKS, &GLOBAL_TRIM_HOOKS, hook);
}

/// Usable element capacity `hashbrown` allocates for `shrink_to(cap)` (`HashMap` / `HashSet`).
///
/// For `1..=14`, `hashbrown` uses up to 16 buckets (`14` usable entries) on 16-byte SIMD groups
/// (x86_64 SSE2 / aarch64 NEON) for small entries (`size_of::<T>() <= 8`); for `>= 15`,
/// `buckets = (cap * 8 / 7).next_power_of_two()` with `7/8` load factor. Gating
/// `m.shrink_to(cap)` on `m.capacity() > hash_usable_cap(cap)` keeps repeated idle trims
/// idempotent with zero reallocations across all entry sizes and architectures.
#[inline]
#[doc(hidden)]
pub const fn hash_usable_cap(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    if cap <= 14 {
        return 14;
    }
    let Some(scaled) = cap.checked_mul(8) else {
        return usize::MAX;
    };
    let Some(buckets) = (scaled / 7).checked_next_power_of_two() else {
        return usize::MAX;
    };
    (buckets / 8) * 7
}

/// Registers a thread-local cache rest callback for companion crates and applications.
///
/// Registrations are deduplicated by function pointer. Unlike per-runtime `rest` callbacks bound
/// via `runtime_slot` or `runtime_slot_with_trim`, thread rest hooks only fire once every
/// live `Runtime` on this thread is at rest—so resting one window never evicts thread-shared
/// caches still serving an active sibling window.
///
/// # Re-entrancy
///
/// Hooks run on the UI thread alongside other companion rest callbacks. Guard any thread-local
/// `RefCell` accesses inside `hook` with [`RefCell::try_borrow_mut`] so overlapping or re-entrant
/// borrows skip cleanly instead of panicking.
pub fn register_thread_rest_hook(hook: fn()) {
    REST_HOOKS
        .try_with(|hooks| {
            if let Ok(mut list) = hooks.try_borrow_mut()
                && !list.iter().any(|&f| std::ptr::fn_addr_eq(f, hook))
            {
                list.push(hook);
            }
        })
        .ok();
}

/// Runs every registered thread-local cache rest callback in registration order.
#[doc(hidden)]
pub fn run_thread_rest_hooks() {
    let mut i = 0;
    loop {
        let hook = REST_HOOKS
            .try_with(|hooks| {
                hooks
                    .try_borrow()
                    .ok()
                    .and_then(|list| list.get(i).copied())
            })
            .ok()
            .flatten();
        let Some(f) = hook else { break };
        f();
        i += 1;
    }
    run_global_hooks(&HAS_GLOBAL_REST_HOOKS, &GLOBAL_REST_HOOKS);
}

/// Registers a thread-local cache soft-trim callback for companion crates and applications.
///
/// Registrations are deduplicated by function pointer. Thread trim hooks run on periodic active
/// `trim_unused` passes and when a `Runtime` rests while a sibling `Runtime` on this thread
/// remains active (when every live runtime rests, [`register_thread_rest_hook`] callbacks run
/// instead).
///
/// # Sibling isolation and re-entrancy
///
/// Callbacks must preserve live entries belonging to active sibling runtimes (for example via
/// `is_live_commit`) rather than draining thread-shared caches wholesale. Guard any
/// thread-local `RefCell` accesses inside `hook` with [`RefCell::try_borrow_mut`] so overlapping
/// borrows never panic. Nested trim-hook passes on the same thread are guarded so each registered
/// hook runs at most once per pass.
pub fn register_thread_trim_hook(hook: fn()) {
    TRIM_HOOKS
        .try_with(|hooks| {
            if let Ok(mut list) = hooks.try_borrow_mut()
                && !list.iter().any(|&f| std::ptr::fn_addr_eq(f, hook))
            {
                list.push(hook);
            }
        })
        .ok();
}

/// Runs every registered thread-local cache soft-trim callback once (guarded against re-entry).
#[doc(hidden)]
pub fn run_thread_trim_hooks() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            IN_TRIM_HOOKS.try_with(|flag| flag.set(false)).ok();
        }
    }
    let entered = IN_TRIM_HOOKS
        .try_with(|flag| {
            if flag.get() {
                false
            } else {
                flag.set(true);
                true
            }
        })
        .unwrap_or(false);
    if !entered {
        return;
    }
    let _reset = Reset;
    let mut i = 0;
    loop {
        let hook = TRIM_HOOKS
            .try_with(|hooks| {
                hooks
                    .try_borrow()
                    .ok()
                    .and_then(|list| list.get(i).copied())
            })
            .ok()
            .flatten();
        let Some(f) = hook else { break };
        f();
        i += 1;
    }
    run_global_hooks(&HAS_GLOBAL_TRIM_HOOKS, &GLOBAL_TRIM_HOOKS);
}

/// Compare a Tx call on the UI thread with a handle request published under the queue lock.
/// The counter carries no request data; only its modification order is shared.
#[doc(hidden)]
pub fn window_request_order() -> NonZeroU64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NonZeroU64::new(NEXT.fetch_add(1, Ordering::Relaxed)).expect("window request order exhausted")
}
