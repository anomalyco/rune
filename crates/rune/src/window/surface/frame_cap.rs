//! Host redraw gating and `Win` helpers over `rune_present::pacing::frame_cap`.

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
))]
use crate::time::Instant;

#[cfg(any(
    test,
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
))]
pub(crate) use rune_present::pacing::frame_cap::*;

/// Applies `Redraw::step` and defers newly requested frames when `cap` holds the window back.
/// Duplicate asks while a paint is already queued (`Redraw::Asked`) and Windows starvation paints
/// (`RedrawEffect::PaintNow`) pass through untouched.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(
        test,
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ),
    ),
))]
pub(in crate::window) fn gate_redraw(
    current: super::Redraw,
    event: super::RedrawEvent,
    cap: &mut FrameCap,
) -> (super::Redraw, super::RedrawEffect) {
    let (next, effect) = current.step(event);
    if effect != super::RedrawEffect::Request || matches!(current, super::Redraw::Asked { .. }) {
        return (next, effect);
    }
    let now = match event {
        super::RedrawEvent::Ask(now) | super::RedrawEvent::TurnEnds { now, .. } => now,
        _ => return (next, effect),
    };
    match cap.request_at(now) {
        FrameCapDecision::Allow => (next, effect),
        FrameCapDecision::Defer { .. } => (super::Redraw::Idle, super::RedrawEffect::None),
    }
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
))]
impl super::Win {
    pub(in crate::window) fn set_frame_cap(&self, cap: FrameCap) {
        self.native.frame_cap.set(cap);
    }

    pub(in crate::window) fn frame_cap_enabled(&self) -> bool {
        self.native.frame_cap.get().enabled()
    }

    pub(in crate::window) fn frame_cap_would_defer(&self, now: Instant) -> bool {
        self.native.frame_cap.get().next_allowed_at(now).is_some()
    }

    pub(in crate::window) fn frame_cap_deadline(&self, now: Instant) -> Option<Instant> {
        #[cfg(target_os = "windows")]
        let cpu = self.cpu_pace_deadline();
        #[cfg(not(target_os = "windows"))]
        let cpu = None;
        self.native
            .frame_cap
            .get()
            .deadline(now)
            .into_iter()
            .chain(self.native.settle_pace.get().deadline())
            .chain(cpu)
            .min()
    }

    pub(in crate::window) fn clear_frame_cap_deferred(&self) {
        let mut cap = self.native.frame_cap.get();
        cap.clear_deferred();
        self.native.frame_cap.set(cap);
        self.note_settle_pace_idle();
    }

    pub(in crate::window) fn reset_frame_cap(&self) {
        let mut cap = self.native.frame_cap.get();
        cap.reset_timing();
        self.native.frame_cap.set(cap);
        self.on_settle_pace_display_changed();
    }

    pub(in crate::window) fn note_settle_pace_idle(&self) {
        let mut pace = self.native.settle_pace.get();
        pace.on_idle();
        self.native.settle_pace.set(pace);
    }

    pub(in crate::window) fn on_settle_pace_display_changed(&self) {
        let mut pace = self.native.settle_pace.get();
        pace.on_display_changed();
        self.native.settle_pace.set(pace);
    }

    #[cfg(target_os = "windows")]
    pub(in crate::window) fn note_settle_pace_compositor_wait(&self, submitted: Instant) {
        let mut pace = self.native.settle_pace.get();
        pace.on_compositor_wait(submitted);
        self.native.settle_pace.set(pace);
    }

    /// Exits `Unpaced` mode immediately when an authoritative compositor callback or presentation
    /// signal arrives (Wayland presentation feedback or Windows DXGI wait), returning `true` when
    /// a deferred self-redraw deadline was cancelled so the caller should request a redraw now.
    pub(in crate::window) fn note_settle_pace_compositor_feedback(&self) -> bool {
        let mut pace = self.native.settle_pace.get();
        let was_deferred = pace.on_compositor_feedback();
        self.native.settle_pace.set(pace);
        was_deferred
    }

    pub(in crate::window) fn arm_frame_cap_urgent(&self) {
        let mut cap = self.native.frame_cap.get();
        cap.arm_urgent();
        self.native.frame_cap.set(cap);
    }

    pub(in crate::window) fn admit_frame_cap_once(&mut self) {
        let mut cap = self.native.frame_cap.get();
        let wake = cap.admit_once();
        self.native.frame_cap.set(cap);
        if wake {
            let now = crate::time::now();
            self.refresh_stalled_timer_frame(now);
            self.redraw_step(super::RedrawEvent::Ask(now));
        }
    }

    pub(in crate::window) fn note_frame_cap_input(&mut self, at: Instant) {
        let mut cap = self.native.frame_cap.get();
        if !cap.enabled() {
            return;
        }
        let wake = cap.note_input(at);
        self.native.frame_cap.set(cap);
        if wake {
            self.refresh_stalled_timer_frame(at);
            self.redraw_step(super::RedrawEvent::Ask(at));
        }
    }

    pub(in crate::window) fn set_frame_cap_focused(&mut self, focused: bool) {
        let mut cap = self.native.frame_cap.get();
        let wake = cap.set_focused(focused);
        self.native.frame_cap.set(cap);
        if wake {
            let now = crate::time::now();
            self.refresh_stalled_timer_frame(now);
            self.redraw_step(super::RedrawEvent::Ask(now));
        }
    }

    pub(in crate::window) fn advance_redraw_capped(
        &self,
        event: super::RedrawEvent,
    ) -> (super::Redraw, super::RedrawEffect) {
        let mut cap = self.native.frame_cap.get();
        let out = gate_redraw(self.redraw.get(), event, &mut cap);
        self.native.frame_cap.set(cap);
        out
    }

    pub(in crate::window) fn note_desktop_frame_presented(
        &self,
        frame_start: Instant,
        submitted: Instant,
    ) {
        let mut cap = self.native.frame_cap.get();
        cap.note_presented(frame_start, submitted);
        self.native.frame_cap.set(cap);
    }

    pub(in crate::window) fn flush_due_frame_cap(&mut self, now: Instant) {
        let mut cap = self.native.frame_cap.get();
        let cap_due = cap.take_due(now);
        self.native.frame_cap.set(cap);
        let mut pace = self.native.settle_pace.get();
        let pace_due = !self.backing_off(now) && pace.take_due(now);
        self.native.settle_pace.set(pace);
        #[cfg(target_os = "windows")]
        let cpu_due = self.take_cpu_pace_due(now);
        #[cfg(not(target_os = "windows"))]
        let cpu_due = false;
        if !cap_due && !pace_due && !cpu_due {
            return;
        }
        self.refresh_stalled_timer_frame(now);
        self.redraw_step(super::RedrawEvent::Ask(now));
    }

    pub(in crate::window) fn paced_poll_deadline(
        &self,
        rt: &crate::runtime::RuntimeCore,
        active: bool,
        now: Instant,
    ) -> Option<Instant> {
        if !active {
            return super::timer_deadline_core(rt);
        }
        let cap = self.native.frame_cap.get();
        if !cap.enabled() {
            return self.native.poll_pace.deadline_for(rt, true);
        }
        cap.clamp_runtime_deadline(
            now,
            super::poll_wake_wall_core(rt),
            self.native.poll_pace.poll_only_deadline(rt),
            super::motion_wake_wall_core(rt),
            super::TIMER_FRAME,
        )
    }

    fn refresh_stalled_timer_frame(&mut self, now: Instant) {
        // A quiet timer whose redraw was deferred longer than `TIMER_FRAME_STALL` (e.g.
        // `unfocused_fps(1.0)`) is only now submitting to the OS; renew its stall timestamp so
        // `new_events` does not immediately treat it as a stalled frame and run `covered_wake`.
        if self.timer_frame.stalled(now) {
            self.timer_frame.stalled_again(now);
        }
    }
}

#[cfg(test)]
#[path = "frame_cap_tests.rs"]
mod tests;
