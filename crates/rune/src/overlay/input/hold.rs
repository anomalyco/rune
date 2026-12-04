//! An overlay's frame hold: whether a frame may be held and the redraws arming, releasing and
//! ticking one asks for.

use super::*;

impl OverlayCore {
    pub(in crate::overlay) fn can_hold_frame(&self, app: &dyn OverlayApp, now: Instant) -> bool {
        #[cfg(target_os = "macos")]
        let paced = self.surface.live().and_then(|l| l.pacing.as_ref()).is_some_and(|p| p.paced());
        #[cfg(not(target_os = "macos"))]
        let paced = false;
        crate::window::HoldFacts {
            drawable: !self.closed && !self.gpu_loss_failed() && !self.frameless() && !self.presence.fading(),
            waiting: self.backing_off(now) || self.waits_for_slot() || self.wayland_resize.is_pending(),
            paced,
            animating: app.rt().animating || app.compositor_animating(),
            window_frame_pending: false,
            idle: self.idle,
            already_holding: self.frame_hold.is_holding(),
        }
        .can_hold()
    }

    pub(in crate::overlay) fn arm_frame_hold(&mut self, asked: Option<Duration>, can_hold: bool, now: Instant) {
        for effect in crate::window::frame_hold::step(
            &mut self.frame_hold,
            crate::window::FrameHoldEvent::Arm { asked, can_hold, now },
        ) {
            match effect {
                crate::window::FrameHoldEffect::RequestRedraw => self.dirty = true,
            }
        }
    }

    /// Marks the overlay for a new frame and releases any frame hold, so a change made outside
    /// the frame loop (a handle request, an accessibility action, a drop) is never swallowed.
    pub(in crate::overlay) fn mark_dirty(&mut self) {
        self.dirty = true;
        self.release_frame_hold();
    }

    pub(in crate::overlay) fn release_frame_hold(&mut self) {
        for effect in crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Release) {
            match effect {
                crate::window::FrameHoldEffect::RequestRedraw => self.dirty = true,
            }
        }
    }

    pub(in crate::overlay) fn reset_frame_hold(&mut self) {
        let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
    }

    pub(in crate::overlay) fn tick_frame_hold(&mut self, now: Instant) {
        for effect in crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Tick { now }) {
            match effect {
                crate::window::FrameHoldEffect::RequestRedraw => self.dirty = true,
            }
        }
    }
}
