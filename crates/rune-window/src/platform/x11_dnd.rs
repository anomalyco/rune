//! Cross-platform in-process registry and atomic feedback/coordinate helpers for X11 XDND v5
//! `within_app()` promised-file drags.
//!
//! Kept cross-platform (and `#![forbid(unsafe_code)]`) so the public `X11PromisedDragGuard` API,
//! strict drop-acceptance rules, Dekker-ordered feedback handoff, and packed root-coordinate
//! encoding compile and run unit tests on every host OS.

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
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::FxHashMap;

/// No hovered `DropFeedback` has been delivered for the active X11 XDND session yet.
pub(crate) const DND_FEEDBACK_UNKNOWN: u8 = 0;
/// The hovered window rejected the active X11 XDND session (`DropFeedback::none()` or hidden).
pub(crate) const DND_FEEDBACK_REJECTED: u8 = 1;
/// The hovered window accepted the active X11 XDND session.
pub(crate) const DND_FEEDBACK_ACCEPTED: u8 = 2;

/// Non-zero sentinel bit distinguishing a latched `(0, 0)` root position from an empty slot (`0`).
const DND_DROP_ROOT_SET: u64 = 1u64 << 32;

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

/// Immediate `XdndStatus` decision for a promised-file `XdndPosition` on a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromisedPositionStatus {
    Accept,
    Reject,
    Defer,
}

/// Decides whether `XdndPosition` for a promised drag should reply immediately or defer until the
/// host reports its first `DropFeedback`.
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
/// acceptance or an unmanaged window (so a 0 ms drop while `UNKNOWN` on a managed window rejects
/// cleanly without invoking promise writers).
#[inline]
pub(crate) const fn x11_promised_drop_accepted(
    drop_released: bool,
    feedback: u8,
    managed: bool,
) -> bool {
    drop_released && (feedback == DND_FEEDBACK_ACCEPTED || !managed)
}

/// Result of arming `pending_dnd_status_source` and re-checking `dnd_feedback`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeferOutcome {
    /// No feedback arrived yet; caller should request a redraw and wake the event loop.
    Deferred,
    /// Feedback arrived concurrently before deferral completed and this thread claimed the reply.
    SendNow(bool),
    /// Feedback arrived concurrently and `store_feedback_and_take_pending` already claimed it.
    AlreadySent,
}

/// Records `accepted` in `feedback` and atomically claims any deferred `XdndStatus` source XID.
///
/// Uses `SeqCst` ordering paired with [`defer_pending_status`] (Dekker pattern) so neither thread
/// can miss the other's write across store buffers.
pub(crate) fn store_feedback_and_take_pending(
    feedback: &AtomicU8,
    pending_source: &AtomicU32,
    accepted: bool,
) -> Option<u32> {
    let value = if accepted { DND_FEEDBACK_ACCEPTED } else { DND_FEEDBACK_REJECTED };
    feedback.store(value, Ordering::SeqCst);
    let source = pending_source.swap(0, Ordering::SeqCst);
    (source != 0).then_some(source)
}

/// Arms `pending_source` with `source` and re-checks `feedback` so a concurrent
/// [`store_feedback_and_take_pending`] call cannot be lost or emit duplicate `XdndStatus` replies.
pub(crate) fn defer_pending_status(
    feedback: &AtomicU8,
    pending_source: &AtomicU32,
    source: u32,
) -> DeferOutcome {
    pending_source.store(source, Ordering::SeqCst);
    let refreshed = feedback.load(Ordering::SeqCst);
    let accepted = match x11_promised_position_status(refreshed, true) {
        PromisedPositionStatus::Accept => true,
        PromisedPositionStatus::Reject => false,
        PromisedPositionStatus::Defer => return DeferOutcome::Deferred,
    };
    if pending_source.swap(0, Ordering::SeqCst) != 0 {
        DeferOutcome::SendNow(accepted)
    } else {
        DeferOutcome::AlreadySent
    }
}

#[cfg(test)]
#[path = "x11_dnd_tests.rs"]
mod tests;
