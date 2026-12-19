//! Cross-platform in-process registry and atomic feedback/coordinate helpers for X11 XDND v5
//! `within_app()` promised-file drags.
//!
//! Kept cross-platform (and `#![forbid(unsafe_code)]`) so the public `X11PromisedDragGuard` API,
//! strict drop-acceptance rules, generation-gated Dekker-ordered feedback handoff, packed
//! `(source, count)` deferred status replies, replacement `XdndEnter` cleanup planning, and packed
//! root-coordinate encoding compile and run unit tests on every host OS.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_os = "redox",
        )),
        feature = "x11",
    )),
    allow(dead_code)
)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::FxHashMap;

/// No hovered `DropFeedback` has been delivered for the active X11 XDND position yet.
pub(crate) const DND_FEEDBACK_UNKNOWN: u8 = 0;
/// The hovered window rejected the active X11 XDND position (`DropFeedback::none()` or hidden).
pub(crate) const DND_FEEDBACK_REJECTED: u8 = 1;
/// The hovered window accepted the active X11 XDND position.
pub(crate) const DND_FEEDBACK_ACCEPTED: u8 = 2;

/// Non-zero sentinel bit distinguishing a latched `(0, 0)` root position from an empty slot (`0`).
const DND_DROP_ROOT_SET: u64 = 1u64 << 32;
/// Mask for the 62-bit monotonic generation stored in bits `2..64` of `dnd_feedback_state`.
const DND_FEEDBACK_GEN_MASK: u64 = (1u64 << 62) - 1;

struct X11PromisedDrag {
    hover_paths: Arc<[PathBuf]>,
    drop_released: Arc<AtomicBool>,
}

static X11_PROMISED_DRAGS: OnceLock<Mutex<FxHashMap<u32, X11PromisedDrag>>> = OnceLock::new();

fn promised_drags() -> &'static Mutex<FxHashMap<u32, X11PromisedDrag>> {
    X11_PROMISED_DRAGS.get_or_init(|| Mutex::new(FxHashMap::default()))
}

/// Process-scoped RAII registration of an active X11 `within_app()` promised-file drag source.
///
/// Keyed by the drag source's X11 window XID (which the receiver also validates against the X
/// server's live `XdndSelection` owner before trusting an entry). Drop this guard before
/// destroying the source window so a recycled XID can never inherit an entry from an ended drag.
#[derive(Debug)]
pub struct X11PromisedDragGuard {
    source_window: u32,
    drop_released: Arc<AtomicBool>,
}

impl X11PromisedDragGuard {
    /// Registers `hover_paths` for `source_window` until this guard is dropped.
    pub fn register(source_window: u32, hover_paths: Arc<[PathBuf]>) -> Self {
        let drop_released = Arc::new(AtomicBool::new(false));
        promised_drags().lock().unwrap_or_else(|e| e.into_inner()).insert(
            source_window,
            X11PromisedDrag { hover_paths, drop_released: Arc::clone(&drop_released) },
        );
        Self { source_window, drop_released }
    }

    /// Marks that the user released pointer button 1 for this drag, allowing an incoming
    /// `XdndDrop` on an accepting in-process window to invoke `ConvertSelection`.
    #[inline]
    pub fn mark_drop_released(&self) {
        self.drop_released.store(true, Ordering::Release);
    }

    /// Returns the registered source window XID.
    #[inline]
    pub fn source_window(&self) -> u32 {
        self.source_window
    }
}

impl Drop for X11PromisedDragGuard {
    fn drop(&mut self) {
        let mut map = promised_drags().lock().unwrap_or_else(|e| e.into_inner());
        if map
            .get(&self.source_window)
            .is_some_and(|entry| Arc::ptr_eq(&entry.drop_released, &self.drop_released))
        {
            map.remove(&self.source_window);
        }
    }
}

/// Looks up the active promised-file drag registered for `source_window`.
pub(crate) fn lookup_x11_promised_drag(
    source_window: u32,
) -> Option<(Vec<PathBuf>, Arc<AtomicBool>)> {
    let map = X11_PROMISED_DRAGS.get()?;
    let guard = map.lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard.get(&source_window)?;
    Some((entry.hover_paths.to_vec(), Arc::clone(&entry.drop_released)))
}

/// Decodes `XdndPosition` `data[2]` (`((x as u16) << 16) | (y as u16)`) into signed root coords.
#[inline]
pub(crate) const fn decode_xdnd_position_root(packed: u32) -> (i16, i16) {
    ((packed >> 16) as u16 as i16, packed as u16 as i16)
}

/// Packs signed 16-bit X11 root coordinates into a non-zero `AtomicU64` value (`0` means unset).
#[inline]
pub(crate) const fn pack_dnd_drop_root(x: i16, y: i16) -> u64 {
    DND_DROP_ROOT_SET | ((x as u16 as u64) << 16) | (y as u16 as u64)
}

/// Unpacks a latched `AtomicU64` root position back into `(root_x, root_y)`, or `None` when `0`.
#[inline]
pub(crate) const fn unpack_dnd_drop_root(packed: u64) -> Option<(i32, i32)> {
    if packed == 0 {
        return None;
    }
    let x = ((packed >> 16) & 0xFFFF) as u16 as i16 as i32;
    let y = (packed & 0xFFFF) as u16 as i16 as i32;
    Some((x, y))
}

/// Packs a deferred `XdndStatus` `(source, count)` into `AtomicU64` (`0` means none).
#[inline]
pub(crate) const fn pack_pending_status(source: u32, count: u32) -> u64 {
    if source == 0 || count == 0 {
        0
    } else {
        (source as u64) << 32 | (count as u64)
    }
}

/// Unpacks a deferred `XdndStatus` `(source, count)` from `AtomicU64`, or `None` when empty.
#[inline]
pub(crate) const fn unpack_pending_status(packed: u64) -> Option<(u32, u32)> {
    if packed == 0 {
        return None;
    }
    let source = (packed >> 32) as u32;
    let count = packed as u32;
    if source == 0 || count == 0 { None } else { Some((source, count)) }
}

/// Extracts the 2-bit feedback state (`UNKNOWN` / `REJECTED` / `ACCEPTED`) from packed state.
#[inline]
pub(crate) const fn unpack_dnd_feedback(state: u64) -> u8 {
    (state & 0b11) as u8
}

/// Extracts the 62-bit monotonic position generation from packed `dnd_feedback_state`.
#[inline]
pub(crate) const fn unpack_dnd_feedback_gen(state: u64) -> u64 {
    state >> 2
}

/// Atomically bumps the monotonic generation and resets feedback to `DND_FEEDBACK_UNKNOWN`.
pub(crate) fn advance_feedback_gen(state: &AtomicU64) -> u64 {
    let mut cur = state.load(Ordering::SeqCst);
    loop {
        let next_gen = ((cur >> 2).wrapping_add(1) & DND_FEEDBACK_GEN_MASK).max(1);
        let next = (next_gen << 2) | u64::from(DND_FEEDBACK_UNKNOWN);
        match state.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return next_gen,
            Err(actual) => cur = actual,
        }
    }
}

/// Immediate `XdndStatus` decision for a promised-file `XdndPosition` on a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromisedPositionStatus {
    Accept,
    Reject,
    Defer,
}

/// Decides whether `XdndPosition` for a promised drag should reply immediately or defer until the
/// host reports its `DropFeedback` for the current position.
#[inline]
pub(crate) const fn x11_promised_position_status(
    feedback: u8,
    managed: bool,
) -> PromisedPositionStatus {
    match feedback {
        DND_FEEDBACK_ACCEPTED => PromisedPositionStatus::Accept,
        DND_FEEDBACK_REJECTED => PromisedPositionStatus::Reject,
        _ if managed => PromisedPositionStatus::Defer,
        _ => PromisedPositionStatus::Accept,
    }
}

/// Returns `true` only when a promised-file `XdndDrop` may invoke `ConvertSelection`.
///
/// Requires a genuine button-1 release recorded by the drag source, and either explicit host
/// acceptance for the latest position or an unmanaged window (so a 0 ms drop while `UNKNOWN` on a
/// managed window—including immediately after moving—rejects cleanly without invoking writers).
#[inline]
pub(crate) const fn x11_promised_drop_accepted(
    drop_released: bool,
    feedback: u8,
    managed: bool,
) -> bool {
    drop_released && (feedback == DND_FEEDBACK_ACCEPTED || !managed)
}

/// Reply action after arming `pending_dnd_status` and re-checking `dnd_feedback_state`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeferAction {
    /// No feedback arrived yet; caller should request a redraw and wake the event loop.
    Deferred,
    /// Feedback arrived concurrently before deferral completed and this call claimed the reply.
    SendNow { source: u32, count: u32, accepted: bool },
    /// Feedback arrived concurrently and `store_feedback_for_gen` already claimed the reply.
    AlreadySent,
}

/// Combined result of [`defer_pending_status`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeferOutcome {
    /// Prior `(source, count)` displaced when a different source deferred over it (must be
    /// flushed with `XdndStatus(Rejected)` `count` times).
    pub(crate) displaced: Option<(u32, u32)>,
    pub(crate) action: DeferAction,
}

/// Records `accepted` in `state` when `expected_gen` is `None` or matches the current generation,
/// and atomically claims any accumulated `(source, count)` deferred `XdndStatus` replies.
///
/// Uses `SeqCst` ordering paired with [`defer_pending_status`] (Dekker pattern) so neither thread
/// can miss the other's write across store buffers.
pub(crate) fn store_feedback_for_gen(
    state: &AtomicU64,
    pending: &AtomicU64,
    accepted: bool,
    expected_gen: Option<u64>,
) -> Option<(u32, u32)> {
    let fb = if accepted { DND_FEEDBACK_ACCEPTED } else { DND_FEEDBACK_REJECTED };
    let updated = state.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
        let current_gen = cur >> 2;
        if expected_gen.is_some_and(|expected| expected != current_gen) {
            None
        } else {
            Some((current_gen << 2) | u64::from(fb))
        }
    });
    if updated.is_err() {
        return None;
    }
    unpack_pending_status(pending.swap(0, Ordering::SeqCst))
}

/// Accumulates one deferred `XdndStatus` reply for `source` (displacing any different prior
/// source's count so it can be rejected) and re-checks `state` under `SeqCst` ordering.
pub(crate) fn defer_pending_status(
    state: &AtomicU64,
    pending: &AtomicU64,
    source: u32,
) -> DeferOutcome {
    let mut displaced = None;
    if source != 0 {
        let mut cur = pending.load(Ordering::SeqCst);
        loop {
            let (next, old_displaced) = match unpack_pending_status(cur) {
                None => (pack_pending_status(source, 1), None),
                Some((old_source, old_count)) if old_source == source => {
                    (pack_pending_status(source, old_count.saturating_add(1)), None)
                }
                Some((old_source, old_count)) => {
                    (pack_pending_status(source, 1), Some((old_source, old_count)))
                }
            };
            match pending.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => {
                    displaced = old_displaced;
                    break;
                }
                Err(actual) => cur = actual,
            }
        }
    }
    let refreshed = unpack_dnd_feedback(state.load(Ordering::SeqCst));
    let accepted = match x11_promised_position_status(refreshed, true) {
        PromisedPositionStatus::Accept => true,
        PromisedPositionStatus::Reject => false,
        PromisedPositionStatus::Defer => {
            return DeferOutcome { displaced, action: DeferAction::Deferred };
        }
    };
    let action = match unpack_pending_status(pending.swap(0, Ordering::SeqCst)) {
        Some((reply_source, count)) => {
            DeferAction::SendNow { source: reply_source, count, accepted }
        }
        None => DeferAction::AlreadySent,
    };
    DeferOutcome { displaced, action }
}

/// Cleanup actions emitted when a replacement `XdndEnter` arrives without an intervening
/// `XdndLeave`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DndEnterCleanup {
    /// `(requestor, source)` that must receive `XdndFinished(Rejected)` for a displaced drop.
    pub(crate) reject_finished: Option<(u32, u32)>,
    /// Prior target window XID that must receive `WindowEvent::HoveredFileCancelled`.
    pub(crate) cancel_hover_window: Option<u32>,
}

/// Computes cleanup actions for a replacement `XdndEnter` given any in-flight `for_drop`
/// `(requestor, source)` request and the prior session's target window and hover flag.
#[inline]
pub(crate) const fn plan_dnd_enter_cleanup(
    pending_drop: Option<(u32, u32)>,
    prev_target: Option<u32>,
    prev_hover_emitted: bool,
) -> DndEnterCleanup {
    let reject_finished = match pending_drop {
        Some((requestor, source)) if source != 0 => Some((requestor, source)),
        _ => None,
    };
    let cancel_hover_window = if prev_hover_emitted { prev_target } else { None };
    DndEnterCleanup { reject_finished, cancel_hover_window }
}

#[cfg(test)]
#[path = "x11_dnd_tests.rs"]
mod tests;
