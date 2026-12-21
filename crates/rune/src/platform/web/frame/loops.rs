//! Web loop-only step helper (`loop_step`), visible `Rest` trims (`10 s` idle / `30 s` sustained),
//! `FrameCap` redraw gating, pre-rAF `resting_wake` timer polling, and host frame request commits.

use crate::platform::web::app::WebAppExt as _;
use rune_window::{platform::web::WindowExtWebSys, window::Window};

use crate::frame::clock::FrameClock;
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::{RestEffect, RestEvent};

use super::super::{Running, gpu::Draw, web_math};

/// Restores `RendererKind::Cpu` and CPU atlas backing (primary + live in-canvas children) if a
/// `ReadyToFlip` frame synced GPU mode before stepping and then deferred or failed presentation.
pub(super) fn restore_cpu_if_flip_deferred(
    flip_synced_gpu: &mut bool,
    app: &mut dyn super::super::app::WebApp,
    in_canvas: &mut super::super::windows::WebWindows,
) {
    if !std::mem::replace(flip_synced_gpu, false) {
        return;
    }
    let rt = app.rt_mut();
    crate::window::cpu_takes_atlases_back(rt);
    super::super::draw::sync_rt_cpu(rt, None);
    app.frame(0.0);
    in_canvas.set_cpu_render_tier(None);
    if !in_canvas.manager.is_empty() {
        in_canvas.manager.for_each_rt_mut(|c| {
            if c.renderer_kind() != crate::RendererKind::Cpu {
                crate::window::cpu_takes_atlases_back(c);
                super::super::draw::sync_rt_cpu(c, None);
            }
        });
        in_canvas.manager.sync_window_gpu_adapter_info(None, |_| false);
        let _ = in_canvas.step(0.0);
    }
}

pub(super) fn capture_cpu_frames(
    cpu: &super::super::cpu_canvas::CpuCanvas,
    rt: &mut RuntimeCore,
    frame_capture: &crate::frame::capture::CaptureClient,
) {
    let captures = rt.take_frame_captures();
    let (w, h) = cpu.size();
    if captures.is_empty() || w == 0 || h == 0 {
        return;
    }
    crate::frame::capture::capture_cpu_buffer(
        cpu.pixels(),
        (w, h),
        w as usize * 4,
        cpu.scale(),
        captures,
        &mut |id, res| frame_capture.send(id, res),
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_handover_cpu(
    flip_synced_gpu: &mut bool,
    cpu: &mut super::super::cpu_canvas::CpuCanvas,
    app: &mut dyn super::super::app::WebApp,
    in_canvas: &mut super::super::windows::WebWindows,
    size: (u32, u32),
    drawn: &mut bool,
    cpu_blocked_on_gpu: &mut bool,
) {
    restore_cpu_if_flip_deferred(flip_synced_gpu, app, in_canvas);
    let cap = cpu.cap().effective(!in_canvas.manager.has_visible());
    *drawn = cpu.paint(app, size, cap, false, 0.0, 0.0).is_ok();
    if *drawn {
        in_canvas.set_cpu_render_tier(app.rt().render_tier());
        cpu.paint_in_canvas(in_canvas, size);
        *cpu_blocked_on_gpu = false;
    }
}

/// A loop-only step for the frame presented at `at` (`RuntimeCore::loop_step`): returns the
/// patched instance indices and elapsed seconds, or why the frame falls back to a full frame.
/// Mirrors native `window/host/draw/quiet.rs::loop_step`.
pub(super) fn loop_step(
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    at: Instant,
) -> Result<(Vec<u32>, f64), &'static str> {
    let dt = at.saturating_duration_since(clock.last()).as_secs_f64();
    let patched = rt.loop_step(dt)?;
    clock.frame_step(at, true);
    rt.frame.set_frame_target(at);
    Ok((patched, dt))
}

impl Running {
    /// Requests a browser rAF redraw gated by [`Self::frame_cap`] (`App::ambient_fps` /
    /// `App::unfocused_fps`). When deferred, leaves `raf_wake` `Idle` so `about_to_wait` arms
    /// `ControlFlow::WaitUntil` until the cap deadline.
    pub(in crate::platform::web) fn request_redraw_capped(&mut self, window: &Window, now: Instant) {
        use web_math::raf_wake::{WebRafEffect, request_web_redraw_capped};
        if request_web_redraw_capped(&mut self.raf_wake, &mut self.frame_cap, now)
            .into_iter()
            .any(|e| e == WebRafEffect::RequestRedraw)
        {
            window.request_redraw();
        }
    }

    /// Requests a browser rAF redraw immediately without consulting `FrameCap` (used when a
    /// deferred cap deadline arrived, on urgent/resize/reveal frames, or for startup).
    #[inline]
    pub(in crate::platform::web) fn request_redraw_uncapped(&mut self, window: &Window) {
        self.frame_cap.clear_deferred();
        if self.note_redraw_requested() {
            window.request_redraw();
        }
    }

    /// Records live user input on [`Self::frame_cap`] and releases any deferred redraw immediately.
    pub(in crate::platform::web) fn note_frame_cap_input(&mut self, window: &Window, at: Instant) {
        if self.frame_cap.note_input(at) {
            self.request_redraw_uncapped(window);
        }
    }

    /// Deferred `FrameCap` deadline in seconds since `rt.wall_start`, if any.
    pub(in crate::platform::web) fn frame_cap_deadline_s(&self, now: Instant) -> Option<f64> {
        let wall_start = self.app.rt().wall_start?;
        self.frame_cap
            .deadline(now)
            .map(|at| at.saturating_duration_since(wall_start).as_secs_f64())
    }

    /// Earliest instant strictly after `now` permitted by `FrameCap`, in seconds since `wall_start`.
    pub(in crate::platform::web) fn frame_cap_next_allowed_s(&self, now: Instant) -> Option<f64> {
        let wall_start = self.app.rt().wall_start?;
        self.frame_cap
            .next_allowed_at(now)
            .map(|at| at.saturating_duration_since(wall_start).as_secs_f64())
    }

    /// Visible `Rest` idle-trim deadline in seconds since `rt.wall_start` across the primary app
    /// and all visible in-canvas secondary windows (suppressed while rAF is actively `Armed`,
    /// exact when settled idle, 1-second quantized when unpaced and active).
    pub(in crate::platform::web) fn rest_wake_deadline_s(&self, now: Instant) -> Option<f64> {
        let wall_start = self.app.rt().wall_start?;
        let paced = self.raf_wake.is_armed();
        let idle = !paced && self.frame_cap.deadline(now).is_none();
        let primary = self.rest.wake_deadline(paced, idle, now);
        let in_canvas = self.in_canvas.manager.rest_wake_deadline(paced, idle, now);
        let idle_surface = self.idle_surface_wake_deadline(paced, idle, now);
        [primary, in_canvas, idle_surface]
            .into_iter()
            .flatten()
            .min()
            .map(|at| at.saturating_duration_since(wall_start).as_secs_f64())
    }

    /// Armed 30 s covered-wake sustained-trim deadline in seconds since `rt.wall_start`, if any.
    pub(in crate::platform::web) fn covered_trim_deadline_s(&self) -> Option<f64> {
        let wall_start = self.app.rt().wall_start?;
        self.raf_wake
            .covered_trim
            .deadline()
            .map(|at| at.saturating_duration_since(wall_start).as_secs_f64())
    }

    /// Clears any armed covered-wake sustained-trim timer once the canvas returns to visible drawing.
    #[inline]
    pub(in crate::platform::web) fn reset_covered_trim(&mut self) {
        let _ = web_math::raf_wake::step_covered_trim(
            &mut self.raf_wake.covered_trim,
            web_math::raf_wake::CoveredTrimEvent::Visible,
        );
    }

    /// Records covered-wake activity at `now` while hidden, occluded, or suspended, arming a 30 s
    /// sustained-trim timer (or running one soft trim immediately if `now >= due`). Returns `true`
    /// when a covered trim ran.
    pub(in crate::platform::web) fn note_covered_trim_wake(&mut self, now: Instant) -> bool {
        let _island = self.panic_target.enter();
        let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Update);
        let mut trimmed = false;
        for effect in web_math::raf_wake::step_covered_trim(
            &mut self.raf_wake.covered_trim,
            web_math::raf_wake::CoveredTrimEvent::CoveredWake { now },
        ) {
            if effect == web_math::raf_wake::CoveredTrimEffect::TrimUnused {
                self.trim_unused_covered();
                trimmed = true;
            }
        }
        trimmed
    }

    /// Advances [`web_math::raf_wake::CoveredTrim`] on a covered timer wake or `about_to_wait`
    /// turn at `now`. When the 30 s deadline arrived, runs [`Self::trim_unused_covered`] without
    /// waking `rAF` or touching the GPU and returns `true`.
    pub(in crate::platform::web) fn step_covered_trim_tick(&mut self, now: Instant) -> bool {
        let _island = self.panic_target.enter();
        let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Update);
        let mut trimmed = false;
        for effect in web_math::raf_wake::step_covered_trim(
            &mut self.raf_wake.covered_trim,
            web_math::raf_wake::CoveredTrimEvent::Tick { now },
        ) {
            if effect == web_math::raf_wake::CoveredTrimEffect::TrimUnused {
                self.trim_unused_covered();
                trimmed = true;
            }
        }
        trimmed
    }

    /// Earliest pending runtime/in-canvas poll timer deadline while covered (hidden, occluded, or
    /// suspended), excluding retained `InlinePresenter` and motion/loop ticks that do not advance
    /// without drawing.
    pub(in crate::platform::web) fn covered_wake_deadline(&self) -> Option<f64> {
        let rt = self.app.rt();
        let wall_start = rt.wall_start?;
        let child = self.in_canvas.manager.earliest_covered_deadline_s(wall_start);
        [rt.poll_wake_deadline(), child]
            .into_iter()
            .flatten()
            .min_by(f64::total_cmp)
    }

    /// Whether the primary runtime's own poll timer deadline is currently due on a covered canvas.
    pub(in crate::platform::web) fn covered_primary_timer_due(&self, now: Instant) -> bool {
        let rt = self.app.rt();
        let Some(wall_start) = rt.wall_start else { return false };
        let elapsed = now.saturating_duration_since(wall_start).as_secs_f64();
        rt.poll_wake_deadline().is_some_and(|deadline| {
            web_math::web_hidden_timer_target(deadline, rt.polled_at()) <= elapsed + 1e-4
        })
    }

    /// Runs primary `App::on_rest` once if DOM-first hiding (`commit_hidden`) transitioned `Rest`
    /// to `Rest::Rested` without invoking `on_rest`. Returns `true` if `on_rest` requested quit.
    pub(in crate::platform::web) fn flush_pending_unseen_rest(&mut self, window: &Window) -> bool {
        let _island = self.panic_target.enter();
        let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Update);
        if !web_math::raf_wake::take_pending_unseen_rest(&mut self.raf_wake, self.rest) {
            return false;
        }
        let stale = self.app.run_on_rest();
        self.app.rt_mut().schedule_pending_wakes();
        if stale {
            self.last_presented = None;
            self.note_covered_dirty();
        }
        self.commit_requests(window);
        self.take_quit_or_consent()
    }

    /// Handles `WindowEvent::Occluded(occluded)` for both the primary canvas and sibling islands.
    ///
    /// On `Occluded(true)`: steps `RestEvent::Unseen` (`GiveBackAll`, running `on_rest` and
    /// releasing caches for primary and in-canvas windows), flushes any pending DOM-first unseen
    /// `on_rest`, and marks the occluded state dirty whenever a deferred frame, image drop, cache
    /// eviction, or `on_rest` mutation requires a catch-up redraw on reveal.
    /// Returns `(reveal_redraw, should_end)`.
    pub(in crate::platform::web) fn handle_occluded(
        &mut self,
        occluded: bool,
        hidden: bool,
        window: &Window,
    ) -> (bool, bool) {
        let _island = self.panic_target.enter();
        let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Update);
        let outcome = web_math::raf_wake::step_web_occluded(
            &mut self.raf_wake,
            &mut self.frame_cap,
            &mut self.rest,
            occluded,
            hidden,
            self.suspended,
        );
        if occluded {
            // Clear motion/caret wakes directly; keep live_visible() for apply_visibility's latch.
            let paused_motion = web_math::in_canvas::machine::pause_motion_wake(self.app.rt_mut());
            let mut dirty_from_rest = false;
            for effect in outcome.rest_effects {
                if effect == RestEffect::GiveBackAll {
                    dirty_from_rest |= self.give_back_visible(true).1;
                }
            }
            if self.unconfigure_webgpu_surface() {
                dirty_from_rest = true;
            }
            let mut should_end = self.flush_pending_unseen_rest(window);
            if self.in_canvas.step_rest_unseen() {
                self.last_presented = None;
                dirty_from_rest = true;
            }
            if paused_motion
                || self.draw.cpu_mut().is_some_and(|cpu| cpu.size() == (0, 0))
                || self.draw.gpu().is_some_and(super::super::gpu::is_unconfigured)
            {
                self.frame_touch.mark_full();
                self.last_presented = None;
                dirty_from_rest = true;
            }
            if dirty_from_rest {
                self.note_covered_dirty();
            }
            self.commit_requests(window);
            should_end |= self.take_quit_or_consent();
            (false, should_end)
        } else {
            let unsuspended = !hidden && self.resume_if_laid_out(window);
            let resume_motion = !hidden && !self.suspended
                && (web_math::in_canvas::machine::needs_motion_reveal_redraw(self.app.rt())
                    || self.in_canvas.manager.any_needs_motion_reveal());
            let was_gpu_unconfigured = self.draw.gpu().is_some_and(super::super::gpu::is_unconfigured);
            let gpu_reveal = web_math::gpu_reveal_needs_redraw_for(
                outcome.reveal_redraw || unsuspended || resume_motion, was_gpu_unconfigured, self.presented, hidden, self.suspended,
            );
            let reveal_redraw = self.draw.cpu_mut().map_or(gpu_reveal, |cpu| {
                web_math::cpu_canvas::cpu_reveal_needs_redraw(
                    gpu_reveal,
                    cpu.size(),
                    hidden,
                    self.suspended,
                )
            });
            if !hidden && !self.suspended && was_gpu_unconfigured {
                self.reconfigure_webgpu_surface();
            }
            if reveal_redraw && !outcome.reveal_redraw {
                self.frame_touch.mark_full();
                self.last_presented = None;
            }
            (reveal_redraw, false)
        }
    }

    /// Finishes a covered `ResumeTimeReached` turn after any due primary `covered_wake` ran:
    /// advances due in-canvas child timers without drawing, arms/steps `CoveredTrim`, and flushes
    /// CPU-only requests. Returns `true` if the canvas asked to quit/unmount.
    pub(in crate::platform::web) fn finish_covered_timer_wake(
        &mut self,
        window: &Window,
        now: Instant,
        primary_ran: bool,
    ) -> bool {
        let _island = self.panic_target.enter();
        let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Poll);
        let child_due = self.in_canvas.manager.any_covered_timer_due(now);
        let child_dirty = child_due && self.in_canvas.covered_wake_due(now);
        let mut should_end = false;
        if primary_ran || child_due {
            if child_dirty || self.app.rt().needs_commit() || self.app.rt().live_pending() {
                self.note_covered_dirty();
            }
            let _ = self.note_covered_trim_wake(now);
            self.commit_requests(window);
            should_end |= self.take_quit_or_consent();
        }
        if !should_end && self.step_covered_trim_tick(now) {
            self.commit_requests(window);
            should_end |= self.take_quit_or_consent();
        }
        should_end
    }

    /// Handles a `ResumeTimeReached` wake on a covered island canvas without waking `rAF` or GPU.
    pub(in crate::platform::web) fn handle_covered_timer_wake(
        &mut self,
        window: &Window,
        now: Instant,
    ) -> bool {
        let _island = self.panic_target.enter();
        let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Poll);
        let primary_due = self.covered_primary_timer_due(now);
        if primary_due && self.app.covered_wake() {
            self.note_covered_dirty();
        }
        self.finish_covered_timer_wake(window, now, primary_due)
    }

    /// Advances [`Self::rest`] (and visible in-canvas secondary windows) and executes any
    /// resulting trim or visible idle give-back. Returns `true` when a visible `on_rest` /
    /// `on_active_trim` callback or cache eviction dirtied the view and requires a redraw.
    pub(in crate::platform::web) fn step_rest(&mut self, event: RestEvent) -> bool {
        let _island = self.panic_target.enter();
        let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Update);
        web_math::raf_wake::note_web_rest_event(&mut self.raf_wake, event);
        let mut needs_redraw = false;
        for effect in crate::window::rest::step_with_delay(&mut self.rest, event, self.rest_after) {
            needs_redraw |= match effect {
                RestEffect::TrimUnused => self.trim_unused(),
                RestEffect::GiveBackUnused => self.give_back_visible(false).0,
                RestEffect::GiveBackAll => self.give_back_visible(true).0,
            };
        }
        if self.in_canvas.step_rest(event) {
            self.frame_touch.mark_full();
            self.last_presented = None;
            needs_redraw = true;
        }
        needs_redraw
    }

    /// Periodic 30 s soft cache sweep across sustained background-tab / occluded wakes: trims
    /// runtime caches and runs `App::on_active_trim` (plus started in-canvas secondary windows)
    /// without touching GPU renderers or requesting `rAF`.
    fn trim_unused_covered(&mut self) {
        self.app.rt_mut().trim_unused();
        let stale = self.app.run_on_active_trim();
        let _ = self.app.trim_compositor_caches(crate::compose::CacheTrim::Active);
        self.app.rt_mut().schedule_pending_wakes();
        let in_canvas_dirty = self.in_canvas.trim_unused_covered();
        if stale || in_canvas_dirty || self.app.rt().stale() || self.app.rt().needs_commit() {
            self.last_presented = None;
            self.note_covered_dirty();
        }
    }

    /// Periodic soft trim during sustained continuous drawing (`30 s`, `RestEffect::TrimUnused`).
    fn trim_unused(&mut self) -> bool {
        self.app.rt_mut().trim_unused();
        let mut needs_redraw = self.app.run_on_active_trim();
        let _ = self.app.trim_compositor_caches(crate::compose::CacheTrim::Active);
        if !needs_redraw {
            self.app.rt_mut().schedule_pending_wakes();
        } else {
            self.frame_touch.mark_full();
        }
        if let Some(side) = self.draw.gpu_mut() {
            let caches_before = self.app.rt().text.atlas.resident_caches.len();
            let tiles_before = self.app.rt().text.atlas.resident_cache_tiles.len();
            let rt = self.app.rt_mut();
            side.renderer
                .core
                .sync_outline_used_rows(rt.text.atlas.outlines.rows());
            side.renderer
                .trim_unused(&mut rt.text.atlas.resident_caches, &rt.images);
            let atlas = &mut rt.text.atlas;
            let resident = &atlas.resident_caches;
            atlas
                .resident_cache_tiles
                .retain(|node, _| resident.contains_key(node));
            if atlas.resident_caches.len() != caches_before
                || atlas.resident_cache_tiles.len() != tiles_before
            {
                rt.invalidate();
                self.last_presented = None;
                needs_redraw = true;
            }
        }
        self.publish_gpu_snapshots();
        needs_redraw
    }

    /// Visible idle rest (`10 s`, `all == false`) or unseen give-back (`all == true`).
    /// Returns `(needs_redraw, invalidated)`.
    fn give_back_visible(&mut self, all: bool) -> (bool, bool) {
        let mut invalidated = false;
        if all {
            self.raf_wake.unseen_rest_hook = web_math::raf_wake::UnseenRestHook::Rested;
            self.last_presented = None;
            self.clear_retained_present_pending();
            self.shutdown_retained_present();
            let had_images = !self.app.rt().images.pages.is_empty();
            self.app.rt_mut().drop_images();
            if had_images {
                self.app.rt_mut().invalidate();
                invalidated = true;
            }
        }
        self.app.rt_mut().rest();
        let stale = self.app.run_on_rest();
        let _ = self.app.trim_compositor_caches(crate::compose::CacheTrim::Rest { all });
        let mut needs_redraw = !all && stale;
        if needs_redraw {
            self.frame_touch.mark_full();
            self.last_presented = None;
        } else {
            self.app.rt_mut().schedule_pending_wakes();
        }
        if stale {
            invalidated = true;
        }
        if let Some(cpu) = self.draw.cpu_mut() {
            let outcome = cpu.give_back(all, &mut self.app.rt_mut().text.atlas.resident_caches);
            if outcome.evicted_caches {
                self.app.rt_mut().invalidate();
                self.last_presented = None;
                needs_redraw |= !all;
                invalidated = true;
            }
            if outcome.cleared_backing {
                self.frame_touch.mark_full();
                self.last_presented = None;
                invalidated = true;
            }
        }
        if let Some(side) = self.draw.gpu_mut() {
            if all {
                side.damage.reset();
            }
            let caches_before = self.app.rt().text.atlas.resident_caches.len();
            let tiles_before = self.app.rt().text.atlas.resident_cache_tiles.len();
            let rt = self.app.rt_mut();
            side.renderer
                .core
                .sync_outline_used_rows(rt.text.atlas.outlines.rows());
            if side.renderer.give_back(all, &mut rt.text.atlas.resident_caches, &rt.images) { side.damage.reset(); }
            let _ = side.renderer.core.shrink_empty_glyph_atlas(&rt.text.atlas);
            side.renderer.trim_uploads();
            let atlas = &mut rt.text.atlas;
            let resident = &atlas.resident_caches;
            atlas
                .resident_cache_tiles
                .retain(|node, _| resident.contains_key(node));
            if atlas.resident_caches.len() != caches_before
                || atlas.resident_cache_tiles.len() != tiles_before
            {
                rt.invalidate();
                self.last_presented = None;
                needs_redraw |= !all;
                invalidated = true;
            }
            if all && super::super::gpu::unconfigure_surface(side) {
                self.frame_touch.mark_full();
                self.last_presented = None;
                self.reset_idle_surface();
                invalidated = true;
            }
        }
        self.publish_gpu_snapshots();
        (needs_redraw, invalidated)
    }

    /// Handles a `ResumeTimeReached` wake on a visible, unoccluded canvas: steps `Rest`, drains
    /// any due `FrameCap` deferral, and runs pre-rAF `RuntimeCore::resting_wake` (`poll_alone`) on
    /// resting canvases before requesting a browser rAF redraw. Returns `true` if the app asked to
    /// quit/unmount.
    pub(in crate::platform::web) fn handle_visible_timer_wake(
        &mut self,
        window: &Window,
        now: Instant,
    ) -> bool {
        let _island = self.panic_target.enter();
        let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Poll);
        self.reset_covered_trim();
        let rest_needs_redraw = self.step_rest(RestEvent::Woke { now });
        let idle_reclaim_redraw = self.step_idle_surface_tick(now);
        let cap_due = self.frame_cap.take_due(now);
        let runtime_due = self.app.rt().wall_start.is_some_and(|start| {
            let elapsed = now.saturating_duration_since(start).as_secs_f64();
            self.merged_wake_deadline()
                .is_some_and(|d| d <= elapsed + 1e-4)
        });
        let mut should_end = false;
        let mut urgent = false;
        let resting_poll = if !cap_due
            && !idle_reclaim_redraw
            && !rest_needs_redraw
            && runtime_due
            && self.raf_wake.is_idle()
            && !self.app.compositor_animating()
            && !self.in_canvas.wants_redraw()
            && self.app.rt().rests()
        {
            match self.app.resting_wake() {
                Some(stale) => {
                    self.commit_requests(window);
                    should_end = self.take_quit_or_consent();
                    urgent = self.app.rt_mut().take_urgent_frame();
                    let wants_frame = !should_end && (stale || urgent || self.app.rt().stale());
                    self.app.rt_mut().resting_wake_frame(wants_frame);
                    Some(wants_frame)
                }
                None => None,
            }
        } else {
            None
        };
        if should_end {
            return true;
        }
        if urgent || self.app.rt_mut().take_urgent_frame() {
            self.frame_cap.arm_urgent();
        }
        match web_math::raf_wake::decide_web_timer_wake(
            cap_due || idle_reclaim_redraw,
            rest_needs_redraw,
            runtime_due,
            resting_poll,
        ) {
            web_math::raf_wake::WebTimerWakeAction::NoRedraw => {}
            web_math::raf_wake::WebTimerWakeAction::RequestRedrawUncapped => {
                self.request_redraw_uncapped(window);
            }
            web_math::raf_wake::WebTimerWakeAction::RequestRedrawCapped => {
                self.request_redraw_capped(window, now);
            }
        }
        false
    }

    /// Drains queued `AppHandle::overlay` builders, global `open_window` specs (on the primary
    /// host), `WindowHandle` requests, per-window `AppHandle` requests/updates, and cross-window
    /// focus changes. Returns `(changed, should_quit)`.
    pub(in crate::platform::web) fn drain_in_canvas(&mut self) -> (bool, bool) {
        let mut added_overlay = false;
        let builders = self.shared.take_web_overlays();
        for build in builders {
            let pending = build(&self.in_canvas.overlay_defaults);
            self.in_canvas.manager.add_overlay(pending);
            added_overlay = true;
        }
        let primary_focus_req = self.app.rt_mut().host.pending_focus_window.take();
        if !self.in_canvas.owns_global_opened
            && self.in_canvas.manager.is_empty()
            && primary_focus_req.is_none()
        {
            return (added_overlay, false);
        }
        if self.in_canvas.owns_global_opened && self.in_canvas.manager.drain_opened() {
            added_overlay = true;
        }
        let res = self.in_canvas.manager.drain_all(primary_focus_req);
        if !res.removed_slots.is_empty() {
            self.in_canvas.drop_slot_caches(&res.removed_slots);
            self.input.invalidate_copy_stamp();
        }
        let hidden = self.in_canvas.manager.take_hidden_slots();
        if !hidden.is_empty() {
            self.in_canvas.give_back_slots(&hidden);
        } else {
            self.in_canvas.refresh_deadline();
        }
        if res.focus_changed {
            self.app.set_window_focus(res.primary_focused);
            self.input.mirror.invalidate();
            self.input.invalidate_copy_stamp();
        }
        if added_overlay || res.changed {
            self.last_presented = None;
            self.frame_touch.mark_full();
        }
        (added_overlay || res.changed, res.should_quit)
    }

    /// Runs a catch-up drain + `step(0.0)` right after primary stepped so windows/overlays opened
    /// inside this frame's handlers render on the same frame without a one-frame flash.
    pub(in crate::platform::web) fn drain_and_catch_up_in_canvas(&mut self) -> bool {
        let (changed, quit) = self.drain_in_canvas();
        if changed && self.in_canvas.manager.has_visible() {
            let _ = self.in_canvas.step(0.0);
        }
        quit
    }

    /// Notifies newly presented in-canvas windows/overlays and schedules their `on_ready` hooks.
    pub(in crate::platform::web) fn finish_in_canvas_present(&mut self) {
        let ready = self.in_canvas.manager.mark_presented();
        for (handle, mut cb) in ready {
            let target = self.panic_target.clone();
            super::super::after(std::time::Duration::ZERO, move || {
                let _island = target.enter();
                let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Update);
                cb(&handle);
            });
        }
    }

    pub(in crate::platform::web) fn sync_web_images(&mut self) {
        self.web_images
            .sync(&self.input.handle, self.app.rt().web_images());
    }

    pub(in crate::platform::web) fn sync_native_views(&mut self) {
        let (draws, scale, doc_y, allow_under, layer_size) =
            super::super::draw::web_native_view_sync_args(
                self.app.rt(),
                &self.draw,
                self.size,
                self.document,
            );
        self.native_views
            .sync(draws, scale, doc_y, allow_under, layer_size);
        if let Some(cmd) = self.app.rt_mut().take_native_view_focus_command() {
            self.native_views.schedule_focus(cmd);
        }
    }

    pub(in crate::platform::web) fn drain_native_view_focus(&mut self) -> bool {
        let events = self.native_views.take_focus_events();
        if events.is_empty() {
            return false;
        }
        let changed = self.app.apply_native_view_focus_events(events);
        if let Some(cmd) = self.app.rt_mut().take_native_view_focus_command() {
            self.native_views.schedule_focus(cmd);
        }
        changed
    }

    /// Applies the window and host requests a frame owes, then flushes the clipboard work they
    /// queued. Every path that lands a frame's requests goes through here.
    pub(in crate::platform::web) fn commit_requests(&mut self, window: &Window) {
        self.apply_frame_requests(window);
        self.apply_gpu_resource_requests(window);
        if !web_math::raf_wake::web_timer_wake_covered(
            self.raf_wake,
            !self.shared.is_visible(),
            self.suspended,
        ) {
            self.sync_prewarm_shaders();
        }
        self.clipboard.flush_core(self.app.rt_mut());
    }

    /// Drains runtime `Tx::prewarm_shader` requests, merges them into this canvas's retained
    /// prewarm list, and drives compilation on the active GPU renderer so views waiting on
    /// `Cx::shader_status` settle to `Ready` or `Failed` on web.
    pub(in crate::platform::web) fn sync_prewarm_shaders(&mut self) {
        let rt = self.app.rt_mut();
        let incoming = rt.take_prewarm_shaders();
        if !incoming.is_empty() {
            rune_render_core::element_shader::merge_prewarm_specs(
                &mut self.prewarm_shaders,
                incoming.iter().cloned(),
            );
        }
        if let Draw::Gpu(side) = &mut self.draw {
            if !self.prewarm_shaders.is_empty()
                && side.renderer.prewarm_shaders() != self.prewarm_shaders.as_slice()
            {
                side.renderer
                    .set_prewarm_shaders(self.prewarm_shaders.iter().cloned());
            }
            if !self.prewarm_shaders.is_empty() {
                side.renderer.set_frame_wake(rt.live_wake());
                side.renderer.warm_element_shaders(&side.gpu.device);
                for spec in &incoming {
                    side.renderer.prewarm_shader(&side.gpu.device, spec);
                }
                crate::frame::host_step::watch_element_shaders(&mut side.renderer, &side.gpu, rt);
            }
        }
    }

    fn apply_frame_requests(&mut self, window: &Window) {
        let rt = self.app.rt_mut();
        super::super::file_dialog::flush(rt, &self.input.handle);
        rt.refuse_user_presence();
        if rt.share_requested() {
            let shared = self.shared.clone();
            if let Some(shown) = rt.take_share(std::sync::Arc::new(move || shared.wake_app())) {
                crate::share::web::show(shown);
            }
        }
        crate::haptics::flush_live(rt, false);
        let _ = rt.host.window_color_scheme.take();
        let _ = rt.host.window_backdrop_request.take();
        let _ = rt.host.window_size_limits.take();
        let _ = rt.host.window_aspect_ratio.take();
        if let Some(keep_awake) = rt.host.window_keep_awake.take() {
            super::super::input::sync_keep_awake(&self.input.handle, keep_awake);
        }
        if let Some(inhibit) = rt.host.window_inhibit_shortcuts.take() {
            super::super::input::sync_inhibit_shortcuts(&self.input.handle, inhibit);
        }
        super::super::fullscreen::flush(rt, &self.input.handle);
        let _ = rt.host.represented_file.take_change();
        let _ = rt.host.document_edited.take_change();
        let _ = rt.host.system_chrome.take_change();
        if let Some(&confirm) = rt.host.confirm_leave.take_change() {
            self.lifecycle.set_confirm_leave(confirm);
        }
        rt.host.window_opacity = None;
        if !self.embedded
            && !self.input.click_through.is_enabled()
            && let Some(title) = rt.host.window_title.take_change()
            && let Some(doc) = web_sys::window().and_then(|w| w.document())
        {
            doc.set_title(title);
        }
        // A page's height is the mirror's, which `sync_input` keeps; the canvas stays the band.
        if self.document {
            rt.host.window_frame = None;
        } else if let Some(req) = rt.host.window_frame.take()
            && let Some((_, h)) = req.size
            && let Some(canvas) = window.html_canvas()
        {
            canvas
                .style()
                .set_property("height", super::super::page::fmt_px(h).as_str())
                .ok();
        }
    }
}
