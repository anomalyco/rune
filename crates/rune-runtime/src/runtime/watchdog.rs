//! Lock-free atomic UI-thread turn/phase slot and programmatic commit-budget storage.
//!
//! This module lives in `rune-runtime` so runtime passes (`View`, `Poll`, `Handler`, `Update`,
//! `Layout`, and `Paint` via `rune-runtime-paint`) can publish their current phase without
//! spawning threads or taking locks. The native watchdog thread that observes this slot lives in
//! `rune-host::watchdog`.
//!
//! Cost when no watchdog is active: one relaxed atomic load of [`WATCH_GEN`] (returning `0`
//! immediately without touching thread-local storage).

#![forbid(unsafe_code)]

use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(not(target_arch = "wasm32"))]
use rune_core::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use rune_core::time::{Instant, now};

use crate::frame::profile::Phase;

/// Low 4 bits of the packed turn word store [`UiPhase`]; the upper 60 bits store the monotonic
/// turn sequence number (`>= 1` while armed).
#[cfg(not(target_arch = "wasm32"))]
const PHASE_MASK: u64 = 0xF;
#[cfg(not(target_arch = "wasm32"))]
const PHASE_SHIFT: u32 = 4;
#[cfg(not(target_arch = "wasm32"))]
const SEQ_MASK: u64 = (1u64 << (64 - PHASE_SHIFT)) - 1;

/// Which UI-thread phase is currently running, read atomically by the native stall watchdog.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub enum UiPhase {
    /// UI thread is idle / outside any armed event-loop or frame turn.
    #[default]
    Idle = 0,
    /// Inside an armed event-loop or host turn, outside a narrower phase span.
    Turn = 1,
    /// Building the element tree (`AppSpec::view`).
    View = 2,
    /// Running `AppSpec::poll`.
    Poll = 3,
    /// Running an element or window event handler.
    Handler = 4,
    /// Running an `AppHandle::update` / `Runtime::update` callback.
    Update = 5,
    /// Computing layout.
    Layout = 6,
    /// Painting the committed tree into draw instances.
    Paint = 7,
    /// Presenting a rendered frame.
    Present = 8,
}

impl UiPhase {
    /// Stable lowercase phase label emitted in `UiStalled` and `UiResumed` diagnostics.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Turn => "turn",
            Self::View => "view",
            Self::Poll => "poll",
            Self::Handler => "handler",
            Self::Update => "update",
            Self::Layout => "layout",
            Self::Paint => "paint",
            Self::Present => "present",
        }
    }

    /// Decodes a raw 4-bit tag from the packed turn word.
    #[inline]
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Idle,
            1 => Self::Turn,
            2 => Self::View,
            3 => Self::Poll,
            4 => Self::Handler,
            5 => Self::Update,
            6 => Self::Layout,
            7 => Self::Paint,
            8 => Self::Present,
            _ => Self::Turn,
        }
    }

    /// Maps a runtime `frame::profile::Phase` to its watchdog phase, returning `None` for
    /// enclosing/nested sub-phases (`Commit`, `Text`, `Apply`) so the active phase stays intact.
    #[inline(always)]
    pub const fn from_profile(phase: Phase) -> Option<Self> {
        match phase {
            Phase::View => Some(Self::View),
            Phase::Layout => Some(Self::Layout),
            Phase::Paint => Some(Self::Paint),
            Phase::Commit | Phase::Text | Phase::Apply => None,
        }
    }
}

/// Programmatic commit budget configured via `App::commit_budget`, stored in nanoseconds (`0` = off).
#[cfg(not(target_arch = "wasm32"))]
static COMMIT_BUDGET_NS: AtomicU64 = AtomicU64::new(0);

/// Sets the process-wide programmatic commit budget (`Duration::ZERO` disables it).
///
/// Overridden by `RUNE_COMMIT_BUDGET_MS` when that environment variable is set to a positive value.
#[inline]
#[doc(hidden)]
pub fn set_commit_budget(budget: Duration) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let ns = budget.as_nanos().min(u64::MAX as u128) as u64;
        COMMIT_BUDGET_NS.store(ns, Ordering::Relaxed);
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = budget;
    }
}

/// Returns the configured programmatic commit budget in milliseconds, or `None` when disabled.
#[inline(always)]
#[doc(hidden)]
pub fn commit_budget_ms() -> Option<f64> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let ns = COMMIT_BUDGET_NS.load(Ordering::Relaxed);
        (ns != 0).then(|| ns as f64 / 1_000_000.0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// Bit 0 of `WATCH_GEN` marks an exclusive in-flight update to the shared turn/window slots.
/// Bit 1 marks a deferred detach requested while a `SlotGuard` held `BUSY_BIT`; the holder clears
/// shared state and resets `WATCH_GEN` to `0` on drop. Active generation IDs are always non-zero
/// multiples of `GEN_STEP` (`4, 8, 12, ...`); `TRANSITION_GEN` (`1`) marks an attach resetting
/// shared state before publishing a generation.
#[cfg(not(target_arch = "wasm32"))]
const BUSY_BIT: u64 = 1;
#[cfg(not(target_arch = "wasm32"))]
const DETACH_BIT: u64 = 1 << 1;
#[cfg(not(target_arch = "wasm32"))]
const GEN_FLAGS_MASK: u64 = BUSY_BIT | DETACH_BIT;
#[cfg(not(target_arch = "wasm32"))]
const TRANSITION_GEN: u64 = BUSY_BIT;
#[cfg(not(target_arch = "wasm32"))]
const GEN_STEP: u64 = 1 << 2;
/// Default maximum wait for an in-flight `BUSY_BIT` writer during detachment or slot contention.
#[cfg(not(target_arch = "wasm32"))]
const DETACH_TIMEOUT: Duration = Duration::from_millis(250);

#[cfg(not(target_arch = "wasm32"))]
static WATCH_GEN: AtomicU64 = AtomicU64::new(0);
#[cfg(not(target_arch = "wasm32"))]
static NEXT_GEN: AtomicU64 = AtomicU64::new(GEN_STEP);
#[cfg(not(target_arch = "wasm32"))]
static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);
#[cfg(not(target_arch = "wasm32"))]
static PACKED: AtomicU64 = AtomicU64::new(0);
#[cfg(not(target_arch = "wasm32"))]
static START_NS: AtomicU64 = AtomicU64::new(0);
#[cfg(not(target_arch = "wasm32"))]
static HAS_WINDOW: AtomicBool = AtomicBool::new(false);
#[cfg(not(target_arch = "wasm32"))]
static WINDOW: Mutex<Option<String>> = Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
rune_core::tls::thread_local! {
    static THREAD_GEN: Cell<u64> = const { Cell::new(0) };
    static TURN_DEPTH: Cell<u32> = const { Cell::new(0) };
    static LAST_WINDOW: RefCell<Option<String>> = const { RefCell::new(None) };
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
const fn is_valid_gen(gen_id: u64) -> bool {
    gen_id != 0 && (gen_id & GEN_FLAGS_MASK) == 0
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
const fn decode_active_gen(raw: u64) -> u64 {
    if (raw & DETACH_BIT) != 0 {
        0
    } else {
        raw & !GEN_FLAGS_MASK
    }
}

/// Spins briefly, yields, and then sleeps in short increments until `timeout` elapses, returning
/// `false` once the budget is exhausted so contended waiters never spin indefinitely.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn wait_for_slot(spins: &mut u32, start: &mut Option<Instant>, timeout: Duration) -> bool {
    if *spins < 64 {
        *spins += 1;
        std::hint::spin_loop();
        return true;
    }
    let elapsed = start.get_or_insert_with(now).elapsed();
    let Some(remaining) = timeout.checked_sub(elapsed) else {
        return false;
    };
    if remaining.is_zero() {
        return false;
    }
    if *spins < 128 {
        *spins += 1;
        std::thread::yield_now();
    } else {
        std::thread::sleep(remaining.min(Duration::from_millis(1)));
    }
    true
}

/// Atomically transitions `WATCH_GEN` from `gen_id` to `target`, waiting up to `timeout` if an
/// in-flight update on the same `gen_id` currently holds `BUSY_BIT`. Returns `false` if `gen_id`
/// is invalid, transitioning/detaching, replaced by another generation, or still contended past
/// `timeout`.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn claim_generation(gen_id: u64, target: u64, timeout: Duration) -> bool {
    if !is_valid_gen(gen_id) {
        return false;
    }
    let busy = gen_id | BUSY_BIT;
    let mut spins = 0u32;
    let mut start = None;
    loop {
        match WATCH_GEN.compare_exchange_weak(gen_id, target, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(cur) if cur == gen_id || cur == busy => {
                if !wait_for_slot(&mut spins, &mut start, timeout) {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
}

/// Pins `gen_id` with `BUSY_BIT` so `detach_generation` cannot release the slot or admit a new
/// watchdog generation while a guard is updating `PACKED`, `START_NS`, `HAS_WINDOW`, or `WINDOW`.
#[cfg(not(target_arch = "wasm32"))]
struct SlotGuard(u64);

#[cfg(not(target_arch = "wasm32"))]
impl SlotGuard {
    #[inline]
    fn try_lock(gen_id: u64) -> Option<Self> {
        claim_generation(gen_id, gen_id | BUSY_BIT, DETACH_TIMEOUT).then(|| Self(gen_id))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for SlotGuard {
    #[inline]
    fn drop(&mut self) {
        let busy = self.0 | BUSY_BIT;
        match WATCH_GEN.compare_exchange(busy, self.0, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {}
            Err(cur) if cur == (busy | DETACH_BIT) => finish_deferred_detach(self.0),
            Err(_) => {}
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn clear_shared_state() {
    PACKED.store(0, Ordering::SeqCst);
    START_NS.store(0, Ordering::Relaxed);
    HAS_WINDOW.store(false, Ordering::Release);
    *WINDOW.lock() = None;
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn next_turn_seq() -> u64 {
    loop {
        let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed) & SEQ_MASK;
        if seq != 0 {
            return seq;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn decrement_turn_depth_for(gen_id: u64) {
    let _updated = THREAD_GEN
        .try_with(|tgen| {
            if tgen.get() == gen_id {
                let _d = TURN_DEPTH
                    .try_with(|cell| {
                        let depth = cell.get();
                        if depth > 0 {
                            cell.set(depth - 1);
                        }
                    })
                    .is_ok();
            }
        })
        .is_ok();
}

/// Packs `(seq, phase)` into the atomic watchdog word.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub const fn pack(seq: u64, phase: UiPhase) -> u64 {
    ((seq & SEQ_MASK) << PHASE_SHIFT) | (phase as u64)
}

/// Unpacks `(seq, phase)` from the atomic watchdog word.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub const fn unpack(raw: u64) -> (u64, UiPhase) {
    (raw >> PHASE_SHIFT, UiPhase::from_u8((raw & PHASE_MASK) as u8))
}

/// Shared monotonic epoch for `START_NS`.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(now)
}

/// Current monotonic timestamp in nanoseconds since [`epoch`] plus `1` (never `0`).
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn now_ns() -> u64 {
    epoch().elapsed().as_nanos().min((u64::MAX - 1) as u128) as u64 + 1
}

/// Returns the active watchdog generation ID, or `0` when no watchdog is running (or while an
/// attach/detach is in progress).
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn active_gen() -> u64 {
    decode_active_gen(WATCH_GEN.load(Ordering::Relaxed))
}

/// Returns `true` while `gen_id` is still the active watchdog generation (ignoring `BUSY_BIT`).
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn is_generation_active(gen_id: u64) -> bool {
    is_valid_gen(gen_id) && decode_active_gen(WATCH_GEN.load(Ordering::Acquire)) == gen_id
}

/// Returns `true` when the calling thread owns generation `gen_id`.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn is_watched_thread(gen_id: u64) -> bool {
    is_valid_gen(gen_id) && THREAD_GEN.get() == gen_id
}

#[cfg(not(target_arch = "wasm32"))]
fn clear_thread_state_for(gen_id: u64) {
    if !is_valid_gen(gen_id) {
        return;
    }
    let _cleared = THREAD_GEN
        .try_with(|cell| {
            if cell.get() == gen_id {
                cell.set(0);
                let _d = TURN_DEPTH.try_with(|d| d.set(0)).is_ok();
                let _w = LAST_WINDOW
                    .try_with(|w| {
                        if let Ok(mut slot) = w.try_borrow_mut() {
                            *slot = None;
                        }
                    })
                    .is_ok();
            }
        })
        .is_ok();
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn finish_deferred_detach(gen_id: u64) {
    clear_shared_state();
    clear_thread_state_for(gen_id);
    WATCH_GEN.store(0, Ordering::SeqCst);
}

/// Claims the global atomic slot for the calling (UI) thread. Returns `None` if a watchdog is
/// already active or transitioning.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn attach_current_thread() -> Option<u64> {
    let mut gen_id = NEXT_GEN.fetch_add(GEN_STEP, Ordering::Relaxed);
    if gen_id == 0 {
        gen_id = NEXT_GEN.fetch_add(GEN_STEP, Ordering::Relaxed);
    }
    let _ = epoch();
    WATCH_GEN
        .compare_exchange(0, TRANSITION_GEN, Ordering::AcqRel, Ordering::Acquire)
        .ok()?;
    clear_shared_state();
    THREAD_GEN.set(gen_id);
    TURN_DEPTH.set(0);
    LAST_WINDOW.with_borrow_mut(|slot| *slot = None);
    WATCH_GEN.store(gen_id, Ordering::SeqCst);
    Some(gen_id)
}

/// Completes or marks a detach without waiting for `BUSY_BIT` to clear once the bounded wait
/// deadline expires, retrying only on concurrent `WATCH_GEN` changes so `gen_id` is never left
/// active without `DETACH_BIT`.
#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn finalize_detach_nonblocking(gen_id: u64) -> bool {
    let busy = gen_id | BUSY_BIT;
    let detaching = busy | DETACH_BIT;
    let mut cur = WATCH_GEN.load(Ordering::Acquire);
    loop {
        if (cur & !GEN_FLAGS_MASK) != gen_id {
            return true;
        }
        if cur == detaching {
            return false;
        }
        // `cur` is `gen_id`, `gen_id | DETACH_BIT`, or `gen_id | BUSY_BIT`.
        // Transition to `detaching` (`gen_id | BUSY_BIT | DETACH_BIT`): if unbusy we own cleanup
        // now; if busy we defer cleanup to the holder's `SlotGuard::drop`.
        match WATCH_GEN.compare_exchange(cur, detaching, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) if cur == busy => return false,
            Ok(_) => {
                finish_deferred_detach(gen_id);
                return true;
            }
            Err(next) => cur = next,
        }
        std::hint::spin_loop();
    }
}

/// Clears shared state and releases the global atomic slot if `gen_id` is still active, waiting
/// up to `timeout` for any in-flight `BUSY_BIT` writer to finish.
///
/// Returns `true` when `gen_id` is detached and cleared (or was already inactive), or `false` if
/// `gen_id` is invalid or remained contended past `timeout` (in which case `DETACH_BIT` defers
/// cleanup to that writer's `SlotGuard` drop without overwriting live shared state).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn detach_generation_within(gen_id: u64, timeout: Duration) -> bool {
    if !is_valid_gen(gen_id) {
        return false;
    }
    let busy = gen_id | BUSY_BIT;
    let detaching = busy | DETACH_BIT;
    let mut spins = 0u32;
    let mut start = None;
    let mut cur = gen_id;
    let detached = loop {
        if (cur & !GEN_FLAGS_MASK) != gen_id {
            break true;
        }
        if cur == detaching {
            if !wait_for_slot(&mut spins, &mut start, timeout) {
                break finalize_detach_nonblocking(gen_id);
            }
            cur = WATCH_GEN.load(Ordering::Acquire);
            continue;
        }
        match WATCH_GEN.compare_exchange_weak(cur, detaching, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) if cur == busy => {
                cur = detaching;
                continue;
            }
            Ok(_) => {
                finish_deferred_detach(gen_id);
                break true;
            }
            Err(next) => cur = next,
        }
        if (cur & !GEN_FLAGS_MASK) != gen_id {
            break true;
        }
        if !wait_for_slot(&mut spins, &mut start, timeout) {
            break finalize_detach_nonblocking(gen_id);
        }
    };
    clear_thread_state_for(gen_id);
    detached
}

/// Clears shared state and releases the global atomic slot if `gen_id` is still active, waiting
/// up to the default `250 ms` timeout for any in-flight `BUSY_BIT` writer to finish.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn detach_generation(gen_id: u64) -> bool {
    detach_generation_within(gen_id, DETACH_TIMEOUT)
}

/// Outcome of calling [`arm_turn`] on the current thread.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ArmOutcome {
    /// Calling thread is not the watched UI thread.
    Unwatched,
    /// Already inside an enclosing turn on the watched UI thread.
    Nested,
    /// Entered the outermost turn with monotonic sequence `seq >= 1`.
    Armed(u64),
}

/// Begins a turn on the watched UI thread.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn arm_turn(gen_id: u64) -> ArmOutcome {
    if !is_watched_thread(gen_id) {
        return ArmOutcome::Unwatched;
    }
    let depth = TURN_DEPTH.get();
    if depth > 0 {
        if !is_generation_active(gen_id) {
            return ArmOutcome::Unwatched;
        }
        TURN_DEPTH.set(depth + 1);
        return ArmOutcome::Nested;
    }
    let start_ns = now_ns();
    let Some(_slot) = SlotGuard::try_lock(gen_id) else {
        return ArmOutcome::Unwatched;
    };
    let seq = next_turn_seq();
    TURN_DEPTH.set(1);
    START_NS.store(start_ns, Ordering::Relaxed);
    HAS_WINDOW.store(false, Ordering::Release);
    PACKED.store(pack(seq, UiPhase::Turn), Ordering::SeqCst);
    ArmOutcome::Armed(seq)
}

/// Leaves a nested turn belonging to `gen_id` without disarming the outermost turn.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn leave_nested_turn(gen_id: u64) {
    if gen_id == 0 {
        return;
    }
    decrement_turn_depth_for(gen_id);
}

/// Disarms the outermost turn `(gen_id, seq)` if `gen_id` is still active and `PACKED` still holds
/// `seq`, so stale turn guards cannot erase a newly attached watchdog's active turn.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn disarm_turn(gen_id: u64, seq: u64) {
    if gen_id == 0 {
        return;
    }
    let Some(slot) = SlotGuard::try_lock(gen_id) else {
        decrement_turn_depth_for(gen_id);
        return;
    };
    let mut cleared = false;
    let mut cur = PACKED.load(Ordering::Acquire);
    loop {
        let (cur_seq, phase) = unpack(cur);
        if phase == UiPhase::Idle || cur_seq != seq {
            break;
        }
        match PACKED.compare_exchange_weak(cur, 0, Ordering::SeqCst, Ordering::Acquire) {
            Ok(_) => {
                START_NS.store(0, Ordering::Relaxed);
                HAS_WINDOW.store(false, Ordering::Release);
                cleared = true;
                break;
            }
            Err(next) => cur = next,
        }
    }
    drop(slot);
    if cleared {
        decrement_turn_depth_for(gen_id);
    }
}

/// Reads the packed `(seq, phase)` word with `SeqCst` ordering.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn read_packed_seqcst() -> u64 {
    PACKED.load(Ordering::SeqCst)
}

/// Reads the packed `(seq, phase)` word with `Acquire` ordering.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn read_packed_acquire() -> u64 {
    PACKED.load(Ordering::Acquire)
}

/// Reads the current armed turn's start timestamp (`0` when unset).
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn read_start_ns() -> u64 {
    START_NS.load(Ordering::Acquire)
}

/// Clones the active window key for diagnostic reporting (called only on stall emission).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn snapshot_window() -> Option<String> {
    if !HAS_WINDOW.load(Ordering::Acquire) {
        return None;
    }
    WINDOW.lock().clone()
}

#[cfg(not(target_arch = "wasm32"))]
fn sync_window_str(key: &str) {
    let changed = LAST_WINDOW.with_borrow_mut(|cached| match cached {
        Some(buf) if buf == key => false,
        Some(buf) => {
            buf.clear();
            buf.push_str(key);
            true
        }
        None => {
            *cached = Some(key.to_owned());
            true
        }
    });
    if changed {
        let mut shared = WINDOW.lock();
        match shared.as_mut() {
            Some(buf) => {
                buf.clear();
                buf.push_str(key);
            }
            None => *shared = Some(key.to_owned()),
        }
    }
}

/// RAII guard restoring the previous active window key on drop.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
#[doc(hidden)]
pub struct WindowGuard {
    gen_id: u64,
    seq: u64,
    prev_had: bool,
    prev_key: Option<String>,
    _not_send: PhantomData<*const ()>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WindowGuard {
    const fn inactive() -> Self {
        Self {
            gen_id: 0,
            seq: 0,
            prev_had: false,
            prev_key: None,
            _not_send: PhantomData,
        }
    }
}

/// Publishes `key` as the active window key for the current turn without locking in steady state.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn push_window(gen_id: u64, key: &str) -> WindowGuard {
    if !is_watched_thread(gen_id) || key.is_empty() {
        return WindowGuard::inactive();
    }
    let Some(_slot) = SlotGuard::try_lock(gen_id) else {
        return WindowGuard::inactive();
    };
    let (seq, phase) = unpack(PACKED.load(Ordering::Relaxed));
    if phase == UiPhase::Idle || seq == 0 {
        return WindowGuard::inactive();
    }
    let prev_had = HAS_WINDOW.load(Ordering::Relaxed);
    let prev_key = if prev_had {
        LAST_WINDOW.with_borrow(|cached| {
            cached
                .as_deref()
                .filter(|prev| *prev != key)
                .map(str::to_owned)
        })
    } else {
        None
    };
    sync_window_str(key);
    HAS_WINDOW.store(true, Ordering::Release);
    WindowGuard {
        gen_id,
        seq,
        prev_had,
        prev_key,
        _not_send: PhantomData,
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WindowGuard {
    #[inline]
    fn drop(&mut self) {
        if self.gen_id == 0 {
            return;
        }
        let Some(_slot) = SlotGuard::try_lock(self.gen_id) else {
            return;
        };
        let (cur_seq, phase) = unpack(PACKED.load(Ordering::Relaxed));
        if phase == UiPhase::Idle || cur_seq != self.seq {
            return;
        }
        if let Some(prev) = self.prev_key.as_deref() {
            sync_window_str(prev);
        }
        HAS_WINDOW.store(self.prev_had, Ordering::Release);
    }
}

/// RAII guard restoring the previous [`UiPhase`] on drop.
#[must_use]
#[doc(hidden)]
pub struct PhaseGuard {
    #[cfg(not(target_arch = "wasm32"))]
    gen_id: u64,
    #[cfg(not(target_arch = "wasm32"))]
    seq: u64,
    #[cfg(not(target_arch = "wasm32"))]
    prev: u8,
    _not_send: PhantomData<*const ()>,
}

impl PhaseGuard {
    #[inline(always)]
    const fn inactive() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            gen_id: 0,
            #[cfg(not(target_arch = "wasm32"))]
            seq: 0,
            #[cfg(not(target_arch = "wasm32"))]
            prev: 0,
            _not_send: PhantomData,
        }
    }
}

/// Marks `phase` as the active UI-thread phase while the returned guard is held.
#[inline(always)]
#[doc(hidden)]
pub fn enter_phase(phase: UiPhase) -> PhaseGuard {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let gen_id = active_gen();
        if gen_id == 0 {
            return PhaseGuard::inactive();
        }
        enter_phase_slow(gen_id, phase)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = phase;
        PhaseGuard::inactive()
    }
}

/// Enters the watchdog phase corresponding to a `frame::profile::Phase`, if mapped.
#[inline(always)]
#[doc(hidden)]
pub fn enter_profile_phase(phase: Phase) -> PhaseGuard {
    match UiPhase::from_profile(phase) {
        Some(ui_phase) => enter_phase(ui_phase),
        None => PhaseGuard::inactive(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn enter_phase_slow(gen_id: u64, phase: UiPhase) -> PhaseGuard {
    if !is_watched_thread(gen_id) {
        return PhaseGuard::inactive();
    }
    let Some(_slot) = SlotGuard::try_lock(gen_id) else {
        return PhaseGuard::inactive();
    };
    let (seq, prev_phase) = unpack(PACKED.load(Ordering::Relaxed));
    if prev_phase == UiPhase::Idle || seq == 0 || prev_phase == phase {
        return PhaseGuard::inactive();
    }
    PACKED.store(pack(seq, phase), Ordering::Release);
    PhaseGuard {
        gen_id,
        seq,
        prev: prev_phase as u8,
        _not_send: PhantomData,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn exit_phase_slow(gen_id: u64, seq: u64, prev: u8) {
    let Some(_slot) = SlotGuard::try_lock(gen_id) else {
        return;
    };
    let (cur_seq, cur_phase) = unpack(PACKED.load(Ordering::Relaxed));
    if cur_phase == UiPhase::Idle || cur_seq != seq {
        return;
    }
    PACKED.store(pack(seq, UiPhase::from_u8(prev)), Ordering::Release);
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PhaseGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if self.gen_id != 0 {
            exit_phase_slow(self.gen_id, self.seq, self.prev);
        }
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::*;

    static SLOT_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn failed_slot_lock_does_not_overwrite_active_or_idle_generation() {
        let _lock = SLOT_TEST_LOCK.lock();
        let gen1 = attach_current_thread().expect("attach gen1");
        let stale = gen1.wrapping_add(GEN_STEP);
        assert!(SlotGuard::try_lock(stale).is_none());
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), gen1);

        assert!(detach_generation(gen1));
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), 0);
        assert!(SlotGuard::try_lock(gen1).is_none());
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), 0);
    }

    #[test]
    fn detach_times_out_when_busy_and_defers_cleanup_to_slot_drop() {
        let _lock = SLOT_TEST_LOCK.lock();
        let gen_id = attach_current_thread().expect("attach gen");
        let seq = match arm_turn(gen_id) {
            ArmOutcome::Armed(seq) => seq,
            other => panic!("expected Armed turn, got {other:?}"),
        };
        assert_ne!(seq, 0);
        let guard = SlotGuard::try_lock(gen_id).expect("lock slot");

        let started = now();
        assert!(!detach_generation_within(gen_id, Duration::from_millis(5)));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(
            WATCH_GEN.load(Ordering::Acquire),
            gen_id | BUSY_BIT | DETACH_BIT
        );
        assert_eq!(active_gen(), 0);
        assert!(!is_generation_active(gen_id));
        assert_eq!(unpack(PACKED.load(Ordering::Acquire)).0, seq);

        drop(guard);
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), 0);
        assert_eq!(PACKED.load(Ordering::Acquire), 0);
        assert!(!is_watched_thread(gen_id));

        let next_gen = attach_current_thread().expect("re-attach after deferred detach");
        assert_ne!(next_gen, gen_id);
        assert!(detach_generation(next_gen));
    }

    #[test]
    fn finalize_detach_handles_all_generation_bitmasks() {
        let _lock = SLOT_TEST_LOCK.lock();
        let gen_id = attach_current_thread().expect("attach gen");
        let stale = gen_id.wrapping_add(GEN_STEP);

        // Different generation is left untouched.
        assert!(finalize_detach_nonblocking(stale));
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), gen_id);

        // Unbusy generation is cleared and released to `0`.
        assert!(matches!(arm_turn(gen_id), ArmOutcome::Armed(_)));
        assert!(finalize_detach_nonblocking(gen_id));
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), 0);
        assert_eq!(PACKED.load(Ordering::Acquire), 0);

        // Idle slot (`0`) is already detached.
        assert!(finalize_detach_nonblocking(gen_id));
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), 0);

        // Unbusy generation with `DETACH_BIT` is cleared and released to `0`.
        let gen_detach_only = attach_current_thread().expect("attach detach-only gen");
        assert!(matches!(arm_turn(gen_detach_only), ArmOutcome::Armed(_)));
        WATCH_GEN.store(gen_detach_only | DETACH_BIT, Ordering::Release);
        assert!(finalize_detach_nonblocking(gen_detach_only));
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), 0);
        assert_eq!(PACKED.load(Ordering::Acquire), 0);

        // Busy generation gains `DETACH_BIT`; already-detaching stays deferred until drop.
        let gen_busy = attach_current_thread().expect("attach busy gen");
        let busy_detaching = gen_busy | BUSY_BIT | DETACH_BIT;
        let guard = SlotGuard::try_lock(gen_busy).expect("lock busy slot");
        assert!(!finalize_detach_nonblocking(gen_busy));
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), busy_detaching);
        assert!(!finalize_detach_nonblocking(gen_busy));
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), busy_detaching);
        drop(guard);
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), 0);

        // Zero-timeout detach clears an unbusy `DETACH_BIT` slot immediately.
        let gen_zero = attach_current_thread().expect("attach zero-timeout gen");
        WATCH_GEN.store(gen_zero | DETACH_BIT, Ordering::Release);
        assert!(detach_generation_within(gen_zero, Duration::ZERO));
        assert_eq!(WATCH_GEN.load(Ordering::Acquire), 0);
    }

    #[test]
    fn detach_zero_timeout_under_contention_never_leaves_gen_active() {
        let _lock = SLOT_TEST_LOCK.lock();
        for _ in 0..16 {
            let gen_id = attach_current_thread().expect("attach gen");
            let detaching = gen_id | BUSY_BIT | DETACH_BIT;
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let worker_stop = std::sync::Arc::clone(&stop);
            let worker = std::thread::spawn(move || {
                while !worker_stop.load(Ordering::Relaxed) {
                    let guard = SlotGuard::try_lock(gen_id);
                    std::hint::spin_loop();
                    drop(guard);
                }
            });
            let detached = detach_generation_within(gen_id, Duration::ZERO);
            let observed = WATCH_GEN.load(Ordering::Acquire);
            let active = is_generation_active(gen_id);
            stop.store(true, Ordering::Release);
            worker.join().expect("join slot worker");
            assert!(!active);
            if detached {
                assert_eq!(observed, 0);
            } else {
                assert!(observed == 0 || observed == detaching);
            }
            assert_eq!(WATCH_GEN.load(Ordering::Acquire), 0);
        }
    }
}
