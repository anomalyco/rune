//! Draining landed frame-presented timestamps, and resetting the in-flight tracking a
//! replaced surface, hide, release or device loss leaves orphaned.

use super::Host;
use crate::time::Instant;
use crate::window::state::Life;
use crate::window::surface::Win;

impl Host {
    /// Drains any landed presentation timestamps on the active platform without blocking.
    pub(in crate::window) fn drain_frame_presented(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let mut comps = Vec::new();
            self.frame_presented.drain_with(|seq, at| {
                comps.push((seq, crate::frame::present_time::metal_drawable_outcome(at)));
            });
            self.apply_drawable_after_presented(&comps);
            if self.after_presented.has_pending_drawable() && !self.frame_presented.has_pending() {
                self.drain_macos_after_presented_only();
            }
        }
        #[cfg(target_os = "windows")]
        self.poll_dxgi_present();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.poll_wayland_present();
        self.poll_window_after_presented_next_turn();
    }

    /// Drains landed completions, then drops orphaned in-flight presentation tracking after a
    /// surface replacement, hide, release, or device loss.
    pub(in crate::window) fn reset_frame_presented(&mut self) {
        self.drain_frame_presented();
        self.frame_presented.reset();
        #[cfg(target_os = "windows")]
        if let Some(w) = self.win.as_mut() {
            w.native.dxgi_present.reset();
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(wp) = self.win.as_mut().and_then(|w| w.native.wayland_present.as_mut()) {
            wp.reset();
        }
    }

    #[cfg(target_os = "windows")]
    pub(in crate::window) fn poll_dxgi_present(&mut self) {
        if !self.frame_presented.has_pending() && !self.after_presented.has_pending_drawable() {
            if let Some(w) = self.win.as_mut() { w.native.dxgi_present.clear_waiting(); }
            return;
        }
        let Some(w) = self.win.as_mut() else { return };
        let Some(surface) = w.surface.as_ref() else { return };
        let hz = crate::window::host::draw::display_hz(w);
        let mut after_comps = Vec::new();
        let stopped = w.native.dxgi_present.poll_surface(surface, &mut self.frame_presented, &self.after_presented, crate::time::now(), hz, &mut after_comps);
        let outcomes: Vec<_> = after_comps.into_iter().map(|(seq, at)| (seq, crate::PresentedOutcome::Presented(at))).collect();
        self.apply_drawable_after_presented(&outcomes);
        if stopped { self.resolve_dxgi_after_presented_without_clock(); }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(in crate::window) fn poll_wayland_present(&mut self) {
        if !self.wayland || (!self.frame_presented.wanted() && !self.after_presented.has_pending_wayland_presentation()) { return; }
        let Some(wp) = self.win.as_mut().and_then(|w| w.native.wayland_present.as_mut()) else { return };
        let mut outcomes = Vec::new();
        wp.poll_outcomes(&mut outcomes);
        if !outcomes.is_empty() {
            self.frame_presented.apply_completions(outcomes.iter().map(|&(seq, o)| (seq, o.presented_at())));
            self.apply_wayland_after_presented(&outcomes);
        }
    }
}

/// When a covered window looks again whether it's still covered (`look`).
pub(in crate::window) fn look_deadline(win: Option<&Win>, life: Life) -> Option<Instant> {
    #[cfg(target_os = "windows")]
    return win.and_then(|w| w.native.look.deadline(life));
    #[cfg(not(target_os = "windows"))]
    { let _ = (win, life); None }
}

/// When a Wayland window's lazy `wl_data_device` teardown grace timer expires.
pub(in crate::window) fn wayland_drop_deadline(win: Option<&Win>) -> Option<Instant> {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return win.and_then(|w| w.native.drop_binding.deadline());
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    { let _ = win; None }
}

/// When a Wayland window's in-flight `xdg_activation_token_v1` request times out.
pub(in crate::window) fn wayland_activation_deadline(win: Option<&Win>) -> Option<Instant> {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return win.and_then(|w| w.native.activator.deadline());
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    { let _ = win; None }
}

/// When a Windows window polls DXGI `GetFrameStatistics` for an in-flight `on_frame_presented` frame.
pub(in crate::window) fn dxgi_present_deadline(win: Option<&Win>, has_pending: bool) -> Option<Instant> {
    #[cfg(target_os = "windows")]
    return has_pending.then(|| win.and_then(|w| w.native.dxgi_present.next_deadline())).flatten();
    #[cfg(not(target_os = "windows"))]
    { let _ = (win, has_pending); None }
}
