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

#[cfg(not(target_arch = "wasm32"))]
static WATCH_GEN: AtomicU64 = AtomicU64::new(0);
#[cfg(not(target_arch = "wasm32"))]
static NEXT_GEN: AtomicU64 = AtomicU64::new(1);
#[cfg(not(target_arch = "wasm32"))]
static PACKED: AtomicU64 = AtomicU64::new(0);
#[cfg(not(target_arch = "wasm32"))]
static START_NS: AtomicU64 = AtomicU64::new(0);
#[cfg(not(target_arch = "wasm32"))]
static HAS_WINDOW: AtomicBool = AtomicBool::new(false);
#[cfg(not(target_arch = "wasm32"))]
static WINDOW: Mutex<Option<String>> = Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static THREAD_GEN: Cell<u64> = const { Cell::new(0) };
    static TURN_DEPTH: Cell<u32> = const { Cell::new(0) };
    static LAST_SEQ: Cell<u64> = const { Cell::new(0) };
    static LAST_WINDOW: RefCell<Option<String>> = const { RefCell::new(None) };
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

/// Returns the active watchdog generation ID, or `0` when no watchdog is running.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn active_gen() -> u64 {
    WATCH_GEN.load(Ordering::Relaxed)
}

/// Returns `true` when the calling thread owns generation `gen_id`.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn is_watched_thread(gen_id: u64) -> bool {
    gen_id != 0 && THREAD_GEN.get() == gen_id
}

/// Claims the global atomic slot for the calling (UI) thread. Returns `None` if a watchdog is
/// already active.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn attach_current_thread() -> Option<u64> {
    let mut gen_id = NEXT_GEN.fetch_add(1, Ordering::Relaxed);
    if gen_id == 0 {
        gen_id = NEXT_GEN.fetch_add(1, Ordering::Relaxed);
    }
    WATCH_GEN
        .compare_exchange(0, gen_id, Ordering::AcqRel, Ordering::Acquire)
        .ok()?;
    let _ = epoch();
    PACKED.store(0, Ordering::SeqCst);
    START_NS.store(0, Ordering::Relaxed);
    HAS_WINDOW.store(false, Ordering::Release);
    *WINDOW.lock() = None;
    THREAD_GEN.set(gen_id);
    TURN_DEPTH.set(0);
    LAST_SEQ.set(0);
    LAST_WINDOW.with_borrow_mut(|slot| *slot = None);
    Some(gen_id)
}

/// Releases the global atomic slot if `gen_id` is still active.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn detach_generation(gen_id: u64) {
    if WATCH_GEN
        .compare_exchange(gen_id, 0, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
    {
        PACKED.store(0, Ordering::SeqCst);
        START_NS.store(0, Ordering::Relaxed);
        HAS_WINDOW.store(false, Ordering::Release);
        *WINDOW.lock() = None;
    }
    let _cleared = THREAD_GEN
        .try_with(|cell| {
            if cell.get() == gen_id {
                cell.set(0);
                let _d = TURN_DEPTH.try_with(|d| d.set(0)).is_ok();
                let _w = LAST_WINDOW.try_with(|w| *w.borrow_mut() = None).is_ok();
            }
        })
        .is_ok();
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
    TURN_DEPTH.set(depth + 1);
    if depth > 0 {
        return ArmOutcome::Nested;
    }
    let next = (LAST_SEQ.get().wrapping_add(1)) & SEQ_MASK;
    let seq = if next == 0 { 1 } else { next };
    LAST_SEQ.set(seq);
    START_NS.store(now_ns(), Ordering::Relaxed);
    HAS_WINDOW.store(false, Ordering::Release);
    PACKED.store(pack(seq, UiPhase::Turn), Ordering::SeqCst);
    ArmOutcome::Armed(seq)
}

/// Leaves a nested turn without disarming the outermost turn.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn leave_nested_turn() {
    let _updated = TURN_DEPTH
        .try_with(|cell| {
            let depth = cell.get();
            if depth > 0 {
                cell.set(depth - 1);
            }
        })
        .is_ok();
}

/// Disarms the outermost turn on the watched UI thread.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn disarm_turn() {
    let _updated = TURN_DEPTH
        .try_with(|cell| {
            let depth = cell.get();
            if depth > 0 {
                cell.set(depth - 1);
            }
        })
        .is_ok();
    PACKED.store(0, Ordering::SeqCst);
    START_NS.store(0, Ordering::Relaxed);
    HAS_WINDOW.store(false, Ordering::Release);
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
    active: bool,
    prev_had: bool,
    prev_key: Option<String>,
    _not_send: PhantomData<*const ()>,
}

/// Publishes `key` as the active window key for the current turn without locking in steady state.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn push_window(gen_id: u64, key: &str) -> WindowGuard {
    if !is_watched_thread(gen_id) || key.is_empty() {
        return WindowGuard {
            active: false,
            prev_had: false,
            prev_key: None,
            _not_send: PhantomData,
        };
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
        active: true,
        prev_had,
        prev_key,
        _not_send: PhantomData,
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WindowGuard {
    #[inline]
    fn drop(&mut self) {
        if !self.active {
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
    prev: u8,
    #[cfg(not(target_arch = "wasm32"))]
    active: bool,
    _not_send: PhantomData<*const ()>,
}

impl PhaseGuard {
    #[inline(always)]
    const fn inactive() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            prev: 0,
            #[cfg(not(target_arch = "wasm32"))]
            active: false,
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
        let gen_id = WATCH_GEN.load(Ordering::Relaxed);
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
    let cur = PACKED.load(Ordering::Relaxed);
    let prev = (cur & PHASE_MASK) as u8;
    if prev == UiPhase::Idle as u8 || prev == phase as u8 {
        return PhaseGuard::inactive();
    }
    let seq = cur >> PHASE_SHIFT;
    PACKED.store(pack(seq, phase), Ordering::Release);
    PhaseGuard {
        prev,
        active: true,
        _not_send: PhantomData,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn exit_phase_slow(prev: u8) {
    let cur = PACKED.load(Ordering::Relaxed);
    if (cur & PHASE_MASK) as u8 == UiPhase::Idle as u8 {
        return;
    }
    let seq = cur >> PHASE_SHIFT;
    PACKED.store(pack(seq, UiPhase::from_u8(prev)), Ordering::Release);
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PhaseGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if self.active {
            exit_phase_slow(self.prev);
        }
    }
}
