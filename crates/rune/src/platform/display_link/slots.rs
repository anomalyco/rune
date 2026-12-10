use std::sync::Arc;

use winit::window::Window;

use super::{DisplayLink, Opportunity};
use crate::time::Instant;

impl DisplayLink {
    /// Updates the display binding on move/resize/scale changes, or rebuilds if a sleep/wake or
    /// screen-parameter notification marked the link stale. Clears `*slot` on failure.
    pub(crate) fn update_slot(slot: &mut Option<Self>, window: &Window) {
        let Some(pacing) = slot.as_mut() else {
            return;
        };
        pacing.update_display(window);
        if pacing.is_broken() {
            *slot = None;
        }
    }

    /// Unconditionally rebuilds an existing link on uncover / `WindowEvent::Occluded(false)` (even
    /// when `CGDirectDisplayID` and `NSView*` are unchanged), or creates a new link if missing.
    pub(crate) fn rebuild_or_create_slot(
        slot: &mut Option<Self>,
        window: &Window,
        wake: &crate::runtime::Waker,
        configure: impl FnOnce(Self) -> Self,
    ) {
        if let Some(pacing) = slot.as_mut() {
            if !pacing.rebuild(window) {
                *slot = None;
            }
        } else {
            *slot = Self::new(window, Arc::clone(wake)).map(configure);
        }
    }

    /// Rebuilds the link if a sleep/wake or screen-parameter notification marked it stale. Clears
    /// `*slot` on failure and returns `true` when a previously active link broke so the host draws
    /// a fallback turn and arms `TIMER_FRAME` backoff.
    pub(crate) fn refresh_stale_slot(slot: &mut Option<Self>, window: &Window) -> bool {
        let Some(pacing) = slot.as_mut() else {
            return false;
        };
        if !pacing.wake_signal.take_stale() {
            return false;
        }
        let was_active = pacing.core.paced();
        if !pacing.rebuild(window) {
            *slot = None;
            return was_active;
        }
        false
    }

    /// Refreshes if stale, invokes `before_claim`, claims the next display opportunity, and clears
    /// `*slot` to `None` if `CVDisplayLinkStart` fails so `DisplayLink::retry` recovers it.
    pub(crate) fn next_frame_slot(
        slot: &mut Option<Self>,
        window: &Window,
        before_claim: impl FnOnce(&mut Self),
    ) -> Opportunity {
        Self::next_frame_slot_with_retry(slot, window, None, before_claim)
    }

    /// Like [`Self::next_frame_slot`], also supporting re-admission of a contended GPU-slot retry
    /// woken by `MetalSurface`'s off-thread completion callback before the next display-link tick.
    pub(crate) fn next_frame_slot_with_retry(
        slot: &mut Option<Self>,
        window: &Window,
        slot_retry: Option<(Option<Instant>, bool)>,
        before_claim: impl FnOnce(&mut Self),
    ) -> Opportunity {
        let Some(pacing) = slot.as_mut() else {
            return Opportunity::Now;
        };
        if pacing.wake_signal.take_stale() && !pacing.rebuild(window) {
            *slot = None;
            return Opportunity::Now;
        }
        before_claim(pacing);
        let opp = pacing.next_frame_with_retry(slot_retry);
        if pacing.is_broken() {
            *slot = None;
        }
        opp
    }

    /// Starts a previously deferred quiet-timer frame's link, clearing `*slot` on failure.
    pub(crate) fn start_deferred_slot(slot: &mut Option<Self>, window: &Window) {
        let _ = Self::next_frame_slot(slot, window, |_| {});
    }

    /// Refreshes if stale and starts/resumes the link, clearing `*slot` on failure.
    pub(crate) fn start_slot(slot: &mut Option<Self>, window: &Window) -> bool {
        let Some(pacing) = slot.as_mut() else {
            return false;
        };
        if pacing.wake_signal.take_stale() && !pacing.rebuild(window) {
            *slot = None;
            return false;
        }
        if pacing.start() {
            true
        } else {
            if pacing.is_broken() {
                *slot = None;
            }
            false
        }
    }
}
