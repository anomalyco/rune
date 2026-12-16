//! Demand-only modal size-move loop tick policy for Windows.
//!
//! While Windows runs its modal size-move loop (`WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE`), winit's
//! `about_to_wait` and `new_events` callbacks do not run. Continuous animations, stepped loops
//! (such as `Spinner` cycles), scheduled timers, and `ResizeSync` DComp priming report their
//! demand to `platform::win32::dpi_drag` so a single `WM_TIMER` keeps frames moving during held
//! moves and resizes while idle windows arm zero timers.

use crate::platform::win32::{ModalDemand, hwnd, set_modal_tick_demand, set_pending_surface_resize};
use crate::time::Instant;
use crate::window::host::Host;
use crate::window::surface::Redraw;

/// Inputs deciding what modal-loop `WM_TIMER` cadence a Windows window wants during
/// `WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) struct ModalDemandInputs {
    /// Window is shown, uncovered, not minimized, and GPU has not terminally failed.
    pub drawable: bool,
    /// `ResizeSync` is actively dragging and waiting for DWM to compose two frames before
    /// detaching DirectComposition.
    pub resize_sync_priming: bool,
    /// Active continuous motion, compositor animation, pending live values, stale view, pending
    /// input, an active counted trace, or an unpaced pending surface resize.
    pub active_motion: bool,
    /// A redraw was already requested (`Redraw::Wants`, `Redraw::PaintingAgain`, or `Redraw::Asked`).
    pub redraw_pending: bool,
    /// Earliest scheduled wake deadline (runtime `poll_deadline` including stepped `Cycle` loops,
    /// `Tx::wake_after`, `backoff.deadline()`, or `video_layers.opaque_deadline()`).
    pub next_deadline: Option<Instant>,
}

/// Pure policy mapping window state to its modal size-move loop tick demand.
///
/// Never arms a timer for non-drawable or completely idle windows.
pub(in crate::window) fn compute_modal_demand(inputs: ModalDemandInputs) -> ModalDemand {
    if !inputs.drawable {
        return ModalDemand::Idle;
    }
    if inputs.resize_sync_priming || inputs.active_motion || inputs.redraw_pending {
        return ModalDemand::Continuous;
    }
    match inputs.next_deadline {
        Some(deadline) => ModalDemand::At(deadline),
        None => ModalDemand::Idle,
    }
}

/// Whether a stale layout or pending surface resize requires `MODAL_TICK_TIMER`.
///
/// Staging a resize updates the runtime viewport and marks `rt.stale()` even when the
/// compositor/vblank clock or DXGI waitable `Slot` already owns the next wake. Suppress the
/// redundant `8 ms` modal timer while a pending resize's wake is already owned, keeping the timer
/// for unpaced/fallback systems and non-resize stale or animating work.
#[inline]
pub(super) const fn needs_modal_resize_or_stale_tick(
    stale: bool,
    pending_resize: bool,
    wake_owned: bool,
) -> bool {
    (stale || pending_resize) && !(pending_resize && wake_owned)
}

impl Host {
    /// Current modal size-move tick demand for this window.
    pub(in crate::window) fn modal_tick_demand(&self) -> ModalDemand {
        let Some(w) = self.win.as_ref() else {
            return ModalDemand::Idle;
        };
        let drawable = !self.gpu_loss_failed()
            && self.life.shown()
            && self.life.uncovered()
            && !w.minimized();
        if !drawable {
            return ModalDemand::Idle;
        }
        let rt = self.app.rt();
        let resize_sync_priming =
            w.native.resize_sync.is_dragging() && w.native.resize_sync.is_priming();
        let wake_owned = w.paced() || w.waits_for_slot();
        let pending_resize = w.has_pending_surface_resize();
        let active_motion = !self.idle
            || rt.animating
            || self.app.compositor_animating()
            || needs_modal_resize_or_stale_tick(rt.stale(), pending_resize, wake_owned)
            || rt.live_pending()
            || rt.text.async_fallbacks_ready()
            || rt.has_pending_input()
            || self.has_trace_frames();
        let redraw_pending = matches!(
            w.redraw.get(),
            Redraw::Wants | Redraw::PaintingAgain | Redraw::Asked { .. }
        );
        let next_deadline = self
            .poll_deadline()
            .into_iter()
            .chain(w.frame_cap_deadline(crate::time::now()))
            .chain(w.backoff.deadline())
            .chain({
                #[cfg(feature = "media")]
                { w.native.video_layers.opaque_deadline() }
                #[cfg(not(feature = "media"))]
                { None }
            })
            .chain(w.native.under_alpha.opaque_deadline())
            .min();
        compute_modal_demand(ModalDemandInputs {
            drawable,
            resize_sync_priming,
            active_motion,
            redraw_pending,
            next_deadline,
        })
    }

    /// Pushes this window's latest modal size-move tick demand into `dpi_drag`.
    ///
    /// Outside `WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE`, this updates in-memory state only with zero
    /// Win32 calls. Inside the modal loop, it arms, updates, or disarms `WM_TIMER` on state edges.
    pub(in crate::window) fn sync_modal_tick(&self) {
        let Some(w) = self.win.as_ref() else { return };
        let Some(hwnd) = hwnd(&w.window) else { return };
        set_pending_surface_resize(hwnd, w.has_pending_surface_resize());
        set_modal_tick_demand(hwnd, self.modal_tick_demand());
    }
}

#[cfg(test)]
#[path = "modal_tick_tests.rs"]
mod tests;
