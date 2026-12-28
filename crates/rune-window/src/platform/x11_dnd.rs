//! Cross-platform in-process registry and synchronized feedback/coordinate helpers for X11 XDND v5
//! `within_app()` promised-file drags.
//!
//! Kept cross-platform (and `#![forbid(unsafe_code)]`) so the public `X11PromisedDragGuard` API,
//! strict drop-acceptance rules, mutex-serialized generation-gated feedback & `(source, count)`
//! deferred status replies, replacement `XdndEnter` cleanup planning, and packed root-coordinate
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

/// Accumulated deferred `XdndStatus` replies bound to a single source window and generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingStatus {
    pub(crate) source: u32,
    pub(crate) count: u32,
    pub(crate) generation: u64,
}

/// XDND action atom sent in `XdndStatus` and `XdndFinished` when a drop target accepts a drag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum X11DndAction {
    /// Fallback (`XdndActionPrivate`) when no concrete operation was supplied.
    #[default]
    Private,
    /// `XdndActionCopy`.
    Copy,
    /// `XdndActionMove`.
    Move,
    /// `XdndActionLink`.
    Link,
    /// `XdndActionAsk`.
    Ask,
}

#[derive(Debug, Default)]
struct X11DndFeedbackInner {
    generation: u64,
    feedback: u8,
    action: X11DndAction,
    pending: Option<PendingStatus>,
}

/// Reply decision produced by [`X11DndFeedbackState::on_position`] for the current `XdndPosition`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PositionDecision {
    /// Reply immediately with `XdndStatus(accepted)` `count` times to `source`.
    Reply { source: u32, count: u32, accepted: bool },
    /// Wait until host feedback arrives; caller should request a redraw and wake the event loop.
    Defer,
}

/// Combined result of [`X11DndFeedbackState::on_position`], returned after releasing the lock so
/// callers never hold the mutex across XCB I/O.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PositionOutcome {
    /// Prior `(source, count)` displaced when a different source took over; flush with `Rejected`.
    pub(crate) displaced: Option<(u32, u32)>,
    pub(crate) decision: PositionDecision,
}

/// Per-window synchronized X11 XDND feedback state and accumulated deferred `XdndStatus` reply.
///
/// Checking `generation`, writing `feedback`, and claiming `pending` happen under one `Mutex` so a
/// concurrent position update can never slip between a generation check and draining its deferred
/// reply. `generation_cache` allows lock-free reads of the latest generation on idle turns.
#[derive(Debug, Default)]
pub(crate) struct X11DndFeedbackState {
    generation_cache: AtomicU64,
    inner: Mutex<X11DndFeedbackInner>,
}

impl X11DndFeedbackState {
    #[inline]
    fn lock(&self) -> std::sync::MutexGuard<'_, X11DndFeedbackInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    fn bump_generation(&self, inner: &mut X11DndFeedbackInner) -> u64 {
        inner.generation = inner.generation.wrapping_add(1).max(1);
        self.generation_cache.store(inner.generation, Ordering::Release);
        inner.generation
    }

    /// Returns the latest monotonic position/session generation without acquiring the mutex.
    #[inline]
    pub(crate) fn generation(&self) -> u64 {
        self.generation_cache.load(Ordering::Acquire)
    }

    /// Records `accepted` when `expected_gen` is `None` or matches the current generation, and
    /// atomically claims any deferred `XdndStatus` whose generation matches.
    #[cfg(test)]
    pub(crate) fn set_feedback_for_gen(
        &self,
        expected_gen: Option<u64>,
        accepted: bool,
    ) -> Option<(u32, u32, bool)> {
        self.set_feedback_action_for_gen(expected_gen, accepted.then_some(X11DndAction::Private))
            .map(|(source, count, action)| (source, count, action.is_some()))
    }

    /// Records `action` (`None` rejects, `Some` accepts with that XDND action) when `expected_gen`
    /// is `None` or matches the current generation, and atomically claims any deferred
    /// `XdndStatus` whose generation matches.
    pub(crate) fn set_feedback_action_for_gen(
        &self,
        expected_gen: Option<u64>,
        action: Option<X11DndAction>,
    ) -> Option<(u32, u32, Option<X11DndAction>)> {
        let mut inner = self.lock();
        if expected_gen.is_some_and(|expected| inner.generation != expected) {
            return None;
        }
        match action {
            Some(act) => {
                inner.feedback = DND_FEEDBACK_ACCEPTED;
                inner.action = act;
            }
            None => {
                inner.feedback = DND_FEEDBACK_REJECTED;
                inner.action = X11DndAction::Private;
            }
        }
        let current_gen = inner.generation;
        if inner.pending.is_some_and(|p| p.generation == current_gen) {
            inner.pending.take().map(|p| (p.source, p.count, action))
        } else {
            None
        }
    }

    /// Returns the currently stored accepted XDND action (defaults to [`X11DndAction::Private`]).
    #[inline]
    pub(crate) fn action(&self) -> X11DndAction {
        self.lock().action
    }

    /// Returns `None` when feedback is still unknown, `Some(None)` when explicitly rejected, and
    /// `Some(Some(action))` when explicitly accepted with `action`.
    #[inline]
    pub(crate) fn explicit_action(&self) -> Option<Option<X11DndAction>> {
        let inner = self.lock();
        match inner.feedback {
            DND_FEEDBACK_ACCEPTED => Some(Some(inner.action)),
            DND_FEEDBACK_REJECTED => Some(None),
            _ => None,
        }
    }

    /// Processes a promised-file `XdndPosition` for `source`.
    ///
    /// When `!same_pos`, bumps `generation`, resets `feedback` to `UNKNOWN`, displaces any
    /// different prior source's pending replies, and rebinds any accumulated replies for the same
    /// `source` to the new generation so a stale `set_feedback_for_gen` cannot drain them.
    pub(crate) fn on_position(
        &self,
        source: u32,
        same_pos: bool,
        managed: bool,
    ) -> PositionOutcome {
        let mut inner = self.lock();
        let mut displaced = None;
        if !same_pos {
            let next_gen = self.bump_generation(&mut inner);
            inner.feedback = DND_FEEDBACK_UNKNOWN;
            inner.action = X11DndAction::Private;
            if let Some(old) = inner.pending.take() {
                if old.source == source && source != 0 {
                    inner.pending =
                        Some(PendingStatus { source, count: old.count, generation: next_gen });
                } else {
                    displaced = Some((old.source, old.count));
                }
            }
        }
        match x11_promised_position_status(inner.feedback, managed) {
            PromisedPositionStatus::Accept => {
                let extra = inner.pending.take().map_or(0, |old| {
                    if old.source == source {
                        old.count
                    } else {
                        if displaced.is_none() {
                            displaced = Some((old.source, old.count));
                        }
                        0
                    }
                });
                PositionOutcome {
                    displaced,
                    decision: PositionDecision::Reply {
                        source,
                        count: extra.saturating_add(1),
                        accepted: true,
                    },
                }
            }
            PromisedPositionStatus::Reject => {
                let extra = inner.pending.take().map_or(0, |old| {
                    if old.source == source {
                        old.count
                    } else {
                        if displaced.is_none() {
                            displaced = Some((old.source, old.count));
                        }
                        0
                    }
                });
                PositionOutcome {
                    displaced,
                    decision: PositionDecision::Reply {
                        source,
                        count: extra.saturating_add(1),
                        accepted: false,
                    },
                }
            }
            PromisedPositionStatus::Defer => {
                if source != 0 {
                    let current_gen = inner.generation;
                    match inner.pending.as_mut() {
                        Some(existing) if existing.source == source => {
                            existing.count = existing.count.saturating_add(1);
                            existing.generation = current_gen;
                        }
                        Some(existing) => {
                            let old = *existing;
                            *existing =
                                PendingStatus { source, count: 1, generation: current_gen };
                            if displaced.is_none() {
                                displaced = Some((old.source, old.count));
                            }
                        }
                        None => {
                            inner.pending =
                                Some(PendingStatus { source, count: 1, generation: current_gen });
                        }
                    }
                }
                PositionOutcome { displaced, decision: PositionDecision::Defer }
            }
        }
    }

    /// Checks whether a promised-file `XdndDrop` may proceed; when accepted, clears any pending
    /// deferred status under the same lock.
    pub(crate) fn accept_drop(&self, drop_released: bool, managed: bool) -> bool {
        let mut inner = self.lock();
        if x11_promised_drop_accepted(drop_released, inner.feedback, managed) {
            inner.pending = None;
            true
        } else {
            false
        }
    }

    /// Advances `generation`, resets `feedback` to `UNKNOWN`, and returns any pending
    /// `(source, count)` to reject on session end or replacement.
    pub(crate) fn clear_session(&self) -> Option<(u32, u32)> {
        let mut inner = self.lock();
        self.bump_generation(&mut inner);
        inner.feedback = DND_FEEDBACK_UNKNOWN;
        inner.action = X11DndAction::Private;
        inner.pending.take().map(|p| (p.source, p.count))
    }

    /// Takes any pending `(source, count)` without changing `generation` or `feedback`.
    pub(crate) fn take_pending(&self) -> Option<(u32, u32)> {
        self.lock().pending.take().map(|p| (p.source, p.count))
    }

    #[cfg(test)]
    pub(crate) fn feedback(&self) -> u8 {
        self.lock().feedback
    }

    #[cfg(test)]
    pub(crate) fn pending(&self) -> Option<PendingStatus> {
        self.lock().pending
    }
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

mod offer;
pub use offer::{X11_DND_READ_IDLE_TIMEOUT, X11DndOfferEvent, X11DndReadError};
pub(crate) use offer::{
    ActiveX11Read, ActiveX11ReadPhase, OpenX11Offer, X11_DND_MAX_MIME_LEN,
    X11_DND_MAX_OFFER_MIMES, X11_DND_MAX_PREVIEW_BYTES, X11_DND_PREVIEW_IDLE_TIMEOUT,
    X11DndOfferChannel, X11IncrReceiver, X11IncrStep,
    matches_x11_offer_notify, x11_dnd_long_length,
};

#[cfg(test)]
#[path = "x11_dnd_tests.rs"]
mod tests;
