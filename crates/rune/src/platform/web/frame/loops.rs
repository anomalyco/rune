//! Web loop-only step helper (`loop_step`), visible `Rest` trims (`10 s` idle / `30 s` sustained),
//! `FrameCap` redraw gating, pre-rAF `resting_wake` timer polling, and host frame request commits.

use winit::{platform::web::WindowExtWebSys, window::Window};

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
    rt.set_renderer_kind(crate::RendererKind::Cpu);
    app.frame(0.0);
    if !in_canvas.manager.is_empty() {
        in_canvas.manager.for_each_rt_mut(|c| {
            if c.renderer_kind() != crate::RendererKind::Cpu {
                crate::window::cpu_takes_atlases_back(c);
                c.set_renderer_kind(crate::RendererKind::Cpu);
            }
        });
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
    has_comp: bool,
    drawn: &mut bool,
    cpu_blocked_on_gpu: &mut bool,
) {
    restore_cpu_if_flip_deferred(flip_synced_gpu, app, in_canvas);
    let cap_boot = cpu.boot_cap() && !in_canvas.manager.has_visible();
    *drawn = cpu.paint(app.rt_mut(), size, cap_boot, has_comp, false).is_ok();
    if *drawn {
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

    /// Visible `Rest` idle-trim deadline in seconds since `rt.wall_start` (suppressed while rAF is
    /// actively `Armed`, 1-second quantized when `Idle`).
    pub(in crate::platform::web) fn rest_wake_deadline_s(&self, now: Instant) -> Option<f64> {
        let wall_start = self.app.rt().wall_start?;
        let paced = matches!(self.raf_wake, web_math::raf_wake::WebRafState::Armed);
        self.rest
            .wake_deadline(paced, now)
            .map(|at| at.saturating_duration_since(wall_start).as_secs_f64())
    }

    /// Advances [`Self::rest`] and executes any resulting trim or visible idle give-back.
    /// Returns `true` when a visible `on_rest` / `on_active_trim` callback or cache eviction
    /// dirtied the view and requires a redraw.
    pub(in crate::platform::web) fn step_rest(&mut self, event: RestEvent) -> bool {
        let mut needs_redraw = false;
        for effect in crate::window::rest::step(&mut self.rest, event) {
            needs_redraw |= match effect {
                RestEffect::TrimUnused => self.trim_unused(),
                RestEffect::GiveBackUnused => self.give_back_visible(false),
                RestEffect::GiveBackAll => self.give_back_visible(true),
            };
        }
        needs_redraw
    }

    /// Periodic soft trim during sustained continuous drawing (`30 s`, `RestEffect::TrimUnused`).
    fn trim_unused(&mut self) -> bool {
        self.app.rt_mut().trim_unused();
        let mut needs_redraw = self.app.run_on_active_trim();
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
        needs_redraw
    }

    /// Visible idle rest (`10 s`, `all == false`) or unseen give-back (`all == true`).
    fn give_back_visible(&mut self, all: bool) -> bool {
        if all {
            self.last_presented = None;
            self.app.rt_mut().drop_images();
        }
        self.app.rt_mut().rest();
        let stale = self.app.run_on_rest();
        let mut needs_redraw = !all && stale;
        if needs_redraw {
            self.frame_touch.mark_full();
            self.last_presented = None;
        }
        if let Some(cpu) = self.draw.cpu_mut()
            && cpu.give_back(all, &mut self.app.rt_mut().text.atlas.resident_caches)
        {
            self.app.rt_mut().invalidate();
            self.last_presented = None;
            needs_redraw |= !all;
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
            let _ = side
                .renderer
                .give_back(all, &mut rt.text.atlas.resident_caches, &rt.images);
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
            }
        }
        needs_redraw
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
        let rest_needs_redraw = self.step_rest(RestEvent::Woke { now });
        let cap_due = self.frame_cap.take_due(now);
        let runtime_due = self.app.rt().wall_start.is_some_and(|start| {
            let elapsed = now.saturating_duration_since(start).as_secs_f64();
            self.merged_wake_deadline()
                .is_some_and(|d| d <= elapsed + 1e-4)
        });
        let mut should_end = false;
        let mut urgent = false;
        let resting_poll = if !cap_due
            && !rest_needs_redraw
            && runtime_due
            && self.raf_wake == web_math::raf_wake::WebRafState::Idle
            && !self.app.compositor_animating()
            && !self.in_canvas.wants_redraw()
            && self.app.rt().rests()
        {
            match self.app.resting_wake() {
                Some(stale) => {
                    self.commit_requests(window);
                    should_end = self.app.rt_mut().shell_request.take().is_some();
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
            cap_due,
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

    pub(in crate::platform::web) fn sync_web_images(&mut self) {
        self.web_images
            .sync(&self.input.handle, self.app.rt().web_images());
    }

    pub(in crate::platform::web) fn sync_native_views(&mut self) {
        let (draws, scale, doc_y) = {
            let rt = self.app.rt();
            let (draws, scale) = crate::native_view::present_draws(rt);
            let doc_y = if self.document {
                f64::from(rt.page_offset()) * f64::from(rt.zoom())
            } else {
                0.0
            };
            (draws, scale, doc_y)
        };
        self.native_views.sync(draws, scale, doc_y);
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
        self.sync_prewarm_shaders();
        self.clipboard.flush_core(self.app.rt_mut());
    }

    /// Drains runtime `Tx::prewarm_shader` requests, merges them into this canvas's retained
    /// prewarm list, and drives compilation on the active GPU renderer so views waiting on
    /// `Cx::shader_status` settle to `Ready` or `Failed` on web.
    pub(in crate::platform::web) fn sync_prewarm_shaders(&mut self) {
        let rt = self.app.rt_mut();
        let incoming = rt.take_prewarm_shaders();
        if !incoming.is_empty() {
            rune_render::element_shader::merge_prewarm_specs(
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
            && let Some(canvas) = window.canvas()
        {
            canvas
                .style()
                .set_property("height", super::super::page::fmt_px(h).as_str())
                .ok();
        }
    }
}