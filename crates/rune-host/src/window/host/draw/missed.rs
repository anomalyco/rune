//! Missed-drawable, GPU-slot pressure, and covered-frame handling for [`Host`].

use super::Host;
use crate::time::Instant;
use crate::window::DriverBridge;
use crate::window::state::Cover;
#[cfg(target_os = "macos")]
use crate::window::surface::TIMEOUT_RETRY;
use crate::window::surface::{Backoff, BackoffEffect, BackoffEvent, Missed, Presented, SurfaceRetries};

/// The first frame the swap chain called occluded (a window DXGI won't present, as on a desktop
/// no one sees): the window then waits `OCCLUDED_RETRY` before it tries again.
static FIRST_OCCLUDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Window-neutral miss state passed to [`apply_missed_core`] by [`Host::missed_frame`] and
/// unit tests.
#[doc(hidden)] pub struct MissState<'a> {
    #[doc(hidden)] pub app: &'a mut dyn super::super::WindowApp,
    #[doc(hidden)] pub clipboard: &'a dyn crate::overlay::runtime_hooks::shell_presenters::ClipboardClient,
    #[doc(hidden)] pub reports: &'a mut crate::frame::encoded::FrameReports,
    #[doc(hidden)] pub presented: &'a mut Option<Presented>,
    #[doc(hidden)] pub backoff: &'a mut Backoff,
    #[doc(hidden)] pub surface_ok: &'a mut bool,
}

/// Window-neutral miss accounting shared by [`Host::missed_frame`] and unit tests: clears the
/// cached presented frame, marks the surface unconfigured when needed, advances backoff, steps
/// `covered_wake` iff this frame has not already stepped, flushes the clipboard, and reports a
/// skipped frame.
#[doc(hidden)] pub fn apply_missed_core(
    state: MissState<'_>,
    missed: Missed,
    paced: bool,
    stepped: bool,
    now: Instant,
) -> crate::machine::Effects<BackoffEffect> {
    if missed == Missed::Unconfigured {
        *state.surface_ok = false;
    }
    *state.presented = None;
    let effects = state
        .backoff
        .step(BackoffEvent::Missed { missed, paced, now });
    // What this frame would have run still runs, without drawing (`covered_step`). Misses
    // come at the retry's pace, not the display's.
    if !stepped {
        state.app.covered_wake();
    }
    state.clipboard.flush_core(state.app.rt_mut());
    crate::haptics::flush_live(state.app.rt_mut(), false);
    state
        .reports
        .skipped(crate::frame::encoded::skip_from_missed(missed));
    effects
}

/// Outcome of settling a frame whose GPU device was lost during submission or presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LostPresent {
    Retry,
    GiveUp,
}

/// Window-neutral accounting when `gpu.is_lost()` is already true after `submit_and_present`:
/// invalidates the surface and cached presentation, marks the host idle, reports a skipped frame,
/// and either arms a bounded backoff retry or reports `GiveUp` once `SurfaceRetries` is exhausted.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn apply_lost_present_core(
    surface_retries: &mut SurfaceRetries,
    policy: crate::gpu::fallback::Policy,
    software_available: bool,
    surface_ok: &mut bool,
    presented: &mut Option<Presented>,
    backoff: &mut Backoff,
    reports: &mut crate::frame::encoded::FrameReports,
    idle: &mut bool,
    now: Instant,
) -> LostPresent {
    surface_retries.note_lost();
    *surface_ok = false;
    *presented = None;
    *idle = true;
    reports.skipped(crate::FrameSkip::Surface);
    match surface_retries.loss_retry(now, policy, software_available) {
        Some(at) => {
            let _ = backoff.step(BackoffEvent::At(at));
            LostPresent::Retry
        }
        None => LostPresent::GiveUp,
    }
}

impl Host {
    /// A shown frame with no drawable. Asking for a redraw here would turn the loop at once, for
    /// as long as the window is occluded or its displays sleep, so it waits out a backoff
    /// (`Backoff`), with its display link stopped so no tick redraws sooner. `stepped` when this
    /// frame already ran the runtime.
    #[doc(hidden)] pub fn missed_frame(&mut self, missed: Missed, stepped: bool) {
        self.missed_frame_with_log(missed, stepped, true);
    }

    #[cfg_attr(not(feature = "frame-profile"), allow(unused_variables))]
    #[doc(hidden)] pub fn missed_frame_with_log(
        &mut self,
        missed: Missed,
        stepped: bool,
        log_missed: bool,
    ) {
        self.revoke_stall_present();
        if self.poll_device_for_terminal_loss() {
            return;
        }
        #[cfg(feature = "frame-profile")]
        if log_missed {
            crate::frame::live_log::missed(match missed {
                Missed::Occluded => 0,
                Missed::Timeout => 1,
                Missed::Outdated => 2,
                Missed::Unconfigured => 3,
            });
        }
        let Some(l) = self.win.as_mut() else { return };
        l.timer_frame.no_longer_quiet();
        l.timer_frame.drawn();
        let now = crate::time::now();
        let occluded = missed == Missed::Occluded;
        if occluded {
            crate::marks::mark_once(&FIRST_OCCLUDED, "frame.occluded");
            // Covered or asleep with no notification yet: rest as if one came, and look
            // again when the backoff is up.
            self.life.cover(Cover::Surface, true);
            l.first_frame.skipped(now);
            #[cfg(target_os = "macos")]
            l.set_live_resize(false);
            self.secure_input.set(false);
            self.idle = true;
        }
        let paced = l.paced();
        let effects = apply_missed_core(
            MissState {
                app: &mut *self.app,
                clipboard: &self.clipboard,
                reports: &mut self.frame_reports,
                presented: &mut l.presented,
                backoff: &mut l.backoff,
                surface_ok: &mut l.surface_ok,
            },
            missed,
            paced,
            stepped,
            now,
        );
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            let rt = self.app.rt();
            let publish =
                crate::window::chrome::platform_sync::should_publish_drop_feedback(rt.files_held());
            if !publish {
                #[cfg(feature = "x11")]
                let has_x11 = l.native.x11_drag_window.is_some();
                #[cfg(not(feature = "x11"))]
                let has_x11 = false;
                if l.native.drop_target.is_some() || has_x11 {
                    l.request_redraw();
                }
            } else {
                let fb = rt.drop_feedback();
                if l.native.drop_target.is_some() {
                    crate::platform::wayland::drop::set_feedback(&l.window, fb);
                }
                #[cfg(feature = "x11")]
                if l.native.x11_drag_window.is_some() && let Some(fb) = fb {
                    use winit::platform::x11::WindowExtX11;
                    l.window.set_x11_dnd_feedback_action_for_gen(
                        crate::window::chrome::platform_sync::x11_dnd_action_from_feedback(fb),
                        l.native.x11_dnd_gen.get(),
                    );
                }
            }
        }
        for effect in effects {
            match effect {
                BackoffEffect::StopPacing => l.stop_pacing(),
            }
        }
        self.meter.set_pacing(l.pacing_state(!occluded));
        if occluded {
            self.app.set_live_visible(false);
            #[cfg(target_os = "macos")]
            {
                self.shrink_macos_unseen_drawable();
            }
        }
    }

    /// Handles expected native Metal GPU-slot backpressure (`TimeoutCause::SlotBusy`) without
    /// counting it as a generic missed-frame timeout or stepping `Backoff` into `StopPacing`:
    /// leaves any active or coasting display link running, arms only a fallback `TIMEOUT_RETRY`
    /// deadline (`BackoffEvent::At`) when unpaced, and records the generation-scoped slot-wake
    /// retry so the frame draws as soon as the in-flight GPU slot retires.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn handle_macos_slot_pressure(
        &mut self,
        target: Option<Instant>,
        urgent: bool,
        stepped: bool,
    ) {
        if self.poll_device_for_terminal_loss() {
            return;
        }
        let Some(l) = self.win.as_mut() else { return };
        l.timer_frame.no_longer_quiet();
        l.timer_frame.drawn();
        l.presented = None;
        if !l.paced() {
            let now = crate::time::now();
            drop(l.backoff.step(BackoffEvent::At(now + TIMEOUT_RETRY)));
        }
        l.native.slot_wake.note_slot_busy(target, urgent);
        if stepped {
            self.clipboard.flush_core(self.app.rt_mut());
            crate::haptics::flush_live(self.app.rt_mut(), false);
        }
        self.frame_reports.skipped(crate::FrameSkip::Timeout);
        self.meter.set_pacing(l.pacing_state(true));
    }

    /// A frame for a window that's hidden, covered, asleep or minimised: while shown, what it
    /// would have run runs without drawing (`covered_step`). It isn't live: a minimize X11
    /// reports with no event lands here first, and the frame that next draws settles.
    #[doc(hidden)] pub fn covered_frame(&mut self) {
        self.revoke_stall_present();
        self.reset_frame_hold();
        #[cfg(target_os = "macos")]
        self.drain_momentum_pace();
        let Some(l) = self.win.as_mut() else { return };
        l.timer_frame.no_longer_quiet();
        l.timer_frame.drawn();
        l.presented = None;
        l.stop_pacing();
        let shown = self.life.shown();
        l.first_frame.skipped(crate::time::now());
        // Covered by other windows, it still draws what changed, later (`CoveredDraw`).
        // While the Windows session is inactive or OS-notified system occlusion is active, retain
        // repaint intent as `Deferred` without re-arming a wake timer until recovery.
        #[cfg(target_os = "windows")]
        let draws_covered = if shown && self.life.covered() && !l.minimized() {
            let defer = crate::window::win32::look::covered_draw_deferred(self.life, l);
            l.covered_draw = crate::window::win32::look::step_covered_draw_asked(
                l.covered_draw,
                defer,
                crate::time::now(),
            );
            crate::window::win32::look::draws_while_covered(self.life, false, defer)
        } else {
            false
        };
        self.land_frame();
        self.land_opacity_if_occluded();
        if shown {
            self.app.set_live_visible(false);
            #[cfg(target_os = "windows")]
            self.app.rt_mut().set_draws_while_covered(draws_covered);
            self.app.covered_wake();
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if let Some(l) = self.win.as_ref() {
                let rt = self.app.rt();
                if crate::window::chrome::platform_sync::should_publish_drop_feedback(
                    rt.files_held(),
                ) {
                    let fb = rt.drop_feedback();
                    if l.native.drop_target.is_some() {
                        crate::platform::wayland::drop::set_feedback(&l.window, fb);
                    }
                    #[cfg(feature = "x11")]
                    if l.native.x11_drag_window.is_some() && let Some(fb) = fb {
                        use winit::platform::x11::WindowExtX11;
                        l.window.set_x11_dnd_feedback_action_for_gen(
                            crate::window::chrome::platform_sync::x11_dnd_action_from_feedback(fb),
                            l.native.x11_dnd_gen.get(),
                        );
                    }
                }
            }
            let _ = self.app.rt_mut().take_hold_frame();
            self.clipboard.flush_core(self.app.rt_mut());
            self.frame_reports.skipped(crate::FrameSkip::Covered);
        }
        crate::haptics::flush_live(self.app.rt_mut(), false);
        #[cfg(target_os = "macos")]
        {
            let shrink_at = self
                .win
                .as_ref()
                .and_then(|l| l.native.system_cover_shrink_at);
            if crate::window::surface::hidden_drawable::should_shrink_on_covered_frame(
                self.life,
                self.is_minimized_now(),
                shrink_at,
                crate::time::now(),
            ) {
                if let Some(l) = self.win.as_mut() {
                    l.native.system_cover_shrink_at = None;
                }
                self.shrink_macos_unseen_drawable();
            }
        }
        self.apply_post_frame_cold_trim();
    }
}