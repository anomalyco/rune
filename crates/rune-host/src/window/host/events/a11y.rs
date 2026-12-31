//! The window accessibility adapter: what an assistive client asked, and the tree changes it sends.

use super::*;

/// Per-turn accessibility gating and `FrameStage::A11y` attribution state on [`Host`].
///
/// Tracks whether the current event-loop turn rendered a `Drawn` frame, only an `Unchanged` frame,
/// or received an explicit `WakeEvent::A11y` so `about_to_wait` skips redundant flushes on
/// `FrameOutcome::Unchanged` frames and never attributes unrelated background `a11y` work onto a
/// stale drawn frame.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct A11yTurnState {
    #[doc(hidden)] pub drawn: bool,
    #[doc(hidden)] pub drawn_seq: Option<u64>,
    #[doc(hidden)] pub unchanged_only: bool,
    #[doc(hidden)] pub a11y_wake: bool,
}

impl A11yTurnState {
    #[inline]
    #[doc(hidden)] pub fn note_drawn(&mut self, seq: Option<u64>) {
        self.drawn = true;
        self.drawn_seq = seq;
        self.unchanged_only = false;
    }

    #[inline]
    #[doc(hidden)] pub fn note_unchanged(&mut self) {
        if !self.drawn {
            self.unchanged_only = true;
        }
    }

    #[cfg_attr(
        not(any(test, feature = "test-hooks", all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn note_wake(&mut self) {
        self.a11y_wake = true;
    }

    /// Whether `Host::a11y_turn` should sync this turn. Skips `FrameOutcome::Unchanged`-only turns
    /// unless an explicit `WakeEvent::A11y`, a due `sync_deadline`, an urgent semantic-only change
    /// (or settled deferred motion flush via `a11y_urgent`), or deferred Linux adapter creation
    /// requires it.
    #[cfg_attr(
        not(any(test, feature = "test-hooks", all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn should_run(
        self,
        sync_deadline: Option<crate::time::Instant>,
        now: crate::time::Instant,
        a11y_owed: bool,
        a11y_urgent: bool,
    ) -> bool {
        if a11y_owed || self.drawn || self.a11y_wake || a11y_urgent {
            return true;
        }
        if sync_deadline.is_some_and(|due| due <= now) {
            return true;
        }
        !self.unchanged_only
    }

    /// Stage-scope sequence for `FrameStage::A11y`: attaches to the drawn frame when `self.drawn`
    /// is true and emits `None` on off-frame wakes or deadline flushes so perf-monitor accounting
    /// still records the `A11y` stage instead of leaving an unmeasured inter-frame blackout.
    #[cfg_attr(
        not(any(test, feature = "test-hooks", all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn stage_seq(self, last_seq: Option<u64>) -> Option<u64> {
        self.drawn.then(|| self.drawn_seq.or(last_seq)).flatten()
    }
}

/// Combines app-driven window motion with active OS live window-border resize so geometry-only
/// accessibility updates defer smoothly while resizing without altering `Host::window_motion_moving`.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
    allow(dead_code)
)]
#[inline]
#[doc(hidden)] pub const fn a11y_window_moving(host_motion_moving: bool, os_live_resize: bool) -> bool {
    host_motion_moving || os_live_resize
}

/// Follow-up work [`Host::a11y_receive`] performs after draining the accessibility inbox.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum A11yReceiveAction {
    None,
    CoveredFrame,
    ImmediateDispatchOrRedraw,
    RequestRedraw,
}

/// Chooses how [`Host::a11y_receive`] delivers queued accessibility work without draining
/// unrelated batched input on stale-activation, preference-change, or screen-reader-only
/// refreshes.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
    allow(dead_code)
)]
#[inline]
#[doc(hidden)] pub const fn a11y_receive_action(
    needs_redraw: bool,
    action_queued: bool,
    covered: bool,
    sr_covered_dirty: bool,
    sr_view_dirty: bool,
) -> A11yReceiveAction {
    if !needs_redraw && !action_queued && !sr_covered_dirty && !sr_view_dirty {
        A11yReceiveAction::None
    } else if covered {
        A11yReceiveAction::CoveredFrame
    } else if action_queued {
        A11yReceiveAction::ImmediateDispatchOrRedraw
    } else {
        A11yReceiveAction::RequestRedraw
    }
}

impl Host {
    /// Runs what assistive clients asked; queued actions dispatch immediately (so they cannot
    /// stall behind a withheld compositor frame callback, such as Wayland `wl_surface.frame`),
    /// while activation or screen-reader refreshes request a redraw.
    #[doc(hidden)] pub fn a11y_receive(&mut self, event_loop: &ActiveEventLoop) {
        if crate::a11y::env_a11y_disabled() {
            return;
        }
        #[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            self.a11y_turn.note_wake();
            if self.poll_gpu_loss() { return; }
            let Some(w) = self.win.as_mut() else { return };
            let Some(adapter) = w.a11y.as_mut() else { return };
            let was_screen_reader = self.app.rt().host.system_screen_reader;
            let screen_reader = crate::a11y_host::system_screen_reader_active();
            self.app.rt_mut().set_system_screen_reader(screen_reader);
            #[cfg(target_os = "windows")]
            self.app.rt_mut().set_a11y_expand_static_text_runs(
                screen_reader || adapter.is_text_pattern_requested(),
            );
            let received = adapter.receive_outcome_core(self.app.rt_mut(), &self.geometry.title);
            let covered = self.life.shown() && (self.life.covered() || w.minimized());
            let sr_covered_dirty = !was_screen_reader
                && screen_reader
                && covered
                && self.app.rt().a11y_active()
                && self.app.rt().needs_commit();
            let sr_view_dirty = was_screen_reader != screen_reader
                && self.life.shown()
                && !covered
                && self.app.rt().system_screen_reader_read();
            match a11y_receive_action(
                received.needs_redraw,
                received.action_queued,
                covered,
                sr_covered_dirty,
                sr_view_dirty,
            ) {
                A11yReceiveAction::None => {}
                A11yReceiveAction::CoveredFrame => {
                    self.covered_frame();
                    self.shell(event_loop);
                }
                A11yReceiveAction::ImmediateDispatchOrRedraw => {
                    if !self.run_immediate_dispatch(event_loop) {
                        if !self.gpu_loss_failed() && let Some(w) = self.win.as_ref() {
                            w.request_redraw();
                        }
                        self.reset_frame_hold();
                    }
                }
                A11yReceiveAction::RequestRedraw => {
                    w.request_redraw();
                    self.reset_frame_hold();
                }
            }
        }
        #[cfg(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux"))))]
        {
            let _ = event_loop;
        }
    }

    /// Sends the tree's changes at the end of the turn, after its frames. Linux first makes the
    /// adapter the window opened without, in the turn after its first frame, so the tree is
    /// ready the moment a client asks for it.
    #[doc(hidden)] pub fn a11y_turn(&mut self) {
        if crate::a11y::env_a11y_disabled() {
            self.a11y_turn = A11yTurnState::default();
            return;
        }
        #[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            let turn = std::mem::take(&mut self.a11y_turn);
            #[cfg(target_os = "linux")]
            let a11y_owed = self.a11y_owed();
            #[cfg(not(target_os = "linux"))]
            let a11y_owed = false;
            #[cfg(target_os = "windows")]
            let os_live_resize = self
                .win
                .as_ref()
                .is_some_and(|w| crate::platform::win32::in_size_move(&w.window));
            #[cfg(target_os = "macos")]
            let os_live_resize = self
                .win
                .as_ref()
                .is_some_and(|w| crate::platform::macos::in_live_resize(&w.window));
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            let os_live_resize = false;
            let window_moving = a11y_window_moving(self.window_motion_moving(), os_live_resize);
            self.app.rt_mut().host.window_motion_moving = window_moving;
            let sync_deadline = self
                .win
                .as_ref()
                .and_then(|w| w.a11y.as_ref().and_then(crate::a11y_host::Adapter::sync_deadline));
            let deferred_motion_settled = self
                .win
                .as_ref()
                .is_some_and(|w| w.a11y.as_ref().is_some_and(crate::a11y_host::Adapter::is_deferred))
                && !self.app.rt().a11y_non_streaming_motion_active();
            let a11y_urgent = turn.unchanged_only
                && !turn.drawn
                && !turn.a11y_wake
                && !a11y_owed
                && (deferred_motion_settled || self.app.rt().a11y_urgent());
            let popup_owns_focus = self.app.rt().shared_popup_owns_focus();
            if let Some(adapter) = self.win.as_mut().and_then(|w| w.a11y.as_mut()) {
                adapter.set_focus_suppressed(popup_owns_focus);
            }
            let now = crate::time::now();
            if !turn.should_run(sync_deadline, now, a11y_owed, a11y_urgent) {
                return;
            }
            let sync_deadline_due = sync_deadline.is_some_and(|due| due <= now);
            let a11y_active = self.app.rt().a11y_active();
            // Skip opening a stage scope on no-op drawn turns while accessibility is inactive.
            let trace_a11y = a11y_active
                || a11y_owed
                || turn.a11y_wake
                || a11y_urgent
                || sync_deadline_due;
            // Keep separate bindings so `_a11y` drops before `_stages` (reverse declaration order).
            let _stages = trace_a11y.then(|| {
                self.observability
                    .scope_stages(turn.stage_seq(self.frame_reports.last_seq()))
            });
            let _a11y = trace_a11y.then(|| {
                crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::A11y)
            });
            #[cfg(target_os = "linux")]
            self.a11y_after_frame();
            if a11y_active || a11y_owed || turn.a11y_wake {
                let was_screen_reader = self.app.rt().host.system_screen_reader;
                let screen_reader = crate::a11y_host::system_screen_reader_active();
                self.app.rt_mut().set_system_screen_reader(screen_reader);
                #[cfg(target_os = "windows")]
                let text_pattern = self
                    .win
                    .as_ref()
                    .and_then(|w| w.a11y.as_ref())
                    .is_some_and(crate::a11y_host::Adapter::is_text_pattern_requested);
                #[cfg(target_os = "windows")]
                self.app.rt_mut().set_a11y_expand_static_text_runs(screen_reader || text_pattern);
                if was_screen_reader != screen_reader
                    && self.app.rt().system_screen_reader_read()
                    && self.life.shown()
                    && !self.life.covered()
                    && let Some(w) = self.win.as_mut()
                    && !w.minimized()
                {
                    w.request_redraw();
                }
            }
            let Some(adapter) = self.win.as_mut().and_then(|w| w.a11y.as_mut()) else { return };
            adapter.sync_core(self.app.rt_mut());
        }
        #[cfg(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux"))))]
        {
            self.a11y_turn = A11yTurnState::default();
        }
    }

    /// The window's focus and place, which the accessibility adapter reports.
    #[doc(hidden)] pub fn a11y_window_event(&mut self, event: &WindowEvent) {
        let Some(w) = self.win.as_mut() else { return };
        let Some(adapter) = w.a11y.as_mut() else { return };
        match event {
            WindowEvent::Focused(focused) => adapter.focus(*focused),
            WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                let rect = |p: winit::dpi::PhysicalPosition<i32>, s: winit::dpi::PhysicalSize<u32>| [f64::from(p.x), f64::from(p.y), f64::from(s.width), f64::from(s.height)];
                let (Ok(outer), Ok(inner)) = (w.window.outer_position(), w.window.inner_position()) else { return };
                adapter.bounds(rect(outer, w.window.outer_size()), rect(inner, w.window.inner_size()));
            }
            _ => {}
        }
    }
}
