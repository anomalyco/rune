//! Strictly lazy native window host integration for [`crate::present::PresentBridge`].
//!
//! Connects real swap-chain configure generations, display refresh rate, `FrameEncoded::presents_at()`
//! predicted deadlines, and platform scanout confirmations / explicit compositor discards (macOS
//! Metal, Windows DXGI, Linux Wayland) into the window's lazy presenter. When a window has zero
//! retained layers (`rt.paint.present.is_none()`), every entry point returns on one null check
//! with zero allocations, zero background threads, zero platform feedback probes, and zero wakes.

use super::Host;
use crate::PresentedOutcome;
use crate::time::Instant;

impl Host {
    /// Synchronizes display refresh rate, swap-chain surface generation, coalesced background
    /// waker, and any fresher `PresentedFrame` emitted by a background `ThreadedPresenter` right
    /// before GPU resource upload and damage planning.
    #[inline]
    pub(in crate::window) fn sync_retained_present_before_render(&mut self) {
        if !self.app.rt().paint.has_presenter() {
            return;
        }
        let (hz, swap_gen) = match self.win.as_ref() {
            Some(l) => (
                super::draw::display_hz(l),
                l.surface
                    .as_ref()
                    .map(crate::window::surface::configure::generation),
            ),
            None => (None, None),
        };
        let wake = self.wake.clone();
        {
            let rt = self.app.rt_mut();
            if let Some(bridge) = rt.paint.present.as_deref_mut() {
                bridge.attach_host_waker(&wake);
                if let Some(hz) = hz {
                    bridge.set_refresh_hz(hz);
                }
                if let Some(sg) = swap_gen {
                    bridge.sync_surface_swap_gen(sg);
                }
            }
        }
        let _ = self.app.rt_mut().sync_retained_present_for_upload();
    }

    /// Stamps predicted scanout deadline (`FrameEncoded::presents_at()`) and records
    /// `(frame_seq, drawable_seq)` correlation for the just-submitted window frame.
    #[inline]
    pub(in crate::window) fn note_retained_frame_encoded(
        &mut self,
        frame_seq: Option<u64>,
        drawable_seq: Option<u64>,
        presents_at: Option<Instant>,
    ) {
        let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() else {
            return;
        };
        bridge.note_host_frame_encoded(frame_seq, drawable_seq, presents_at);
    }

    /// Applies completed platform scanout / discard outcomes (macOS Metal, Windows DXGI, or
    /// Linux Wayland `wp_presentation_feedback`) to correlated presenter `FrameId`s.
    #[inline]
    #[cfg_attr(
        not(any(
            target_os = "macos",
            target_os = "windows",
            all(unix, not(target_os = "ios"), not(target_os = "android"))
        )),
        allow(dead_code)
    )]
    pub(in crate::window) fn apply_retained_present_outcomes(
        &mut self,
        outcomes: &[(u64, PresentedOutcome)],
    ) {
        if outcomes.is_empty() {
            return;
        }
        let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() else {
            return;
        };
        for &(drawable_seq, outcome) in outcomes {
            let _ = bridge.apply_drawable_outcome(drawable_seq, outcome);
        }
    }

    /// Copies waiting retained drawable sequences for Windows DXGI `GetFrameStatistics` polling.
    #[cfg(target_os = "windows")]
    #[inline]
    pub(in crate::window) fn collect_waiting_retained_drawables(&self, out: &mut Vec<u64>) {
        out.clear();
        if let Some(bridge) = self.app.rt().paint.present.as_deref() {
            bridge.extend_waiting_drawables(out);
        }
    }

    /// Clears orphaned in-flight drawable correlations when the surface resets, hides, or DXGI
    /// stops reporting scanout statistics (`DXGI_ERROR_UNSUPPORTED`).
    #[inline]
    pub(in crate::window) fn clear_retained_present_pending(&mut self) {
        if let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() {
            bridge.clear_pending_confirmations();
        }
    }

    /// Notifies the lazy presenter of graphics device loss so stale-device hit-test frames are
    /// invalidated and an authoritative snapshot is requested upon recovery.
    #[inline]
    pub(in crate::window) fn note_retained_present_device_lost(&mut self) {
        if let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() {
            bridge.notify_device_lost();
        }
    }

    /// Next required wake deadline from `InlinePresenter`, or `None` when unused or settled.
    #[inline]
    pub(in crate::window) fn retained_present_wake_deadline(&self) -> Option<Instant> {
        self.app.rt().retained_present_wake_deadline()
    }

    /// Shuts down and drops any active lazy presenter (joining any native worker thread cleanly).
    #[inline]
    pub(in crate::window) fn shutdown_retained_present(&mut self) {
        if let Some(mut bridge) = self.app.rt_mut().paint.present.take() {
            bridge.shutdown();
        }
    }
}
